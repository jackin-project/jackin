// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class WidgetDataStoreTests: XCTestCase {
    func testAFinishedAccountShowsAndPersistsWithoutWaitingForThePass() async {
        let fast = makeRuntime("fast")
        let slowProvider = Provider(id: "slow", kind: .codex)
        let slowSnapshot = ProviderSnapshot(providerID: slowProvider.id, displayName: slowProvider.displayName, lines: [])
        let slow = SuspendedProviderRuntime(provider: slowProvider, snapshot: slowSnapshot)
        let defaults = isolatedDefaults()
        let store = WidgetDataStore.forTesting(
            [fast.1, slow],
            defaults: defaults
        )
        let refreshTask = Task { await store.refreshAll() }

        for _ in 0..<1_000 where !slow.didStart { await Task.yield() }
        for _ in 0..<1_000 where store.snapshots[fast.0.id] == nil { await Task.yield() }
        XCTAssertTrue(slow.didStart)
        XCTAssertNotNil(store.snapshots[fast.0.id], "a finished account shows without waiting for the pass")
        XCTAssertNotNil(ProviderSnapshotCache(userDefaults: defaults).load()[fast.0.id], "and its snapshot is on disk")

        slow.complete()
        await refreshTask.value
    }

    func testABrowserSkipClockStartsAtFirstSightingAndResetsWhenTheReasonClears() {
        var clock = Date(timeIntervalSince1970: 1_000_000)
        let store = WidgetDataStore.forTesting([], defaults: isolatedDefaults(), now: { clock })
        let skipped = AccountHealth(providerID: "claude@1", outcome: .skipped(.browserNotConnected, retryAt: nil))
        func counts() -> Bool? {
            store.concealed.health(for: "claude@1").flatMap { AccountAttention.make($0, now: clock) }?.countsAsAttention
        }

        store.accountHealth["claude@1"] = skipped
        XCTAssertEqual(counts(), false)
        clock.addTimeInterval(24 * 3600 - 60)
        store.accountHealth["claude@1"] = skipped
        XCTAssertEqual(counts(), false, "23h59m")
        clock.addTimeInterval(60)
        XCTAssertEqual(counts(), true, "24h since the first sighting")

        store.accountHealth["claude@1"] = AccountHealth(providerID: "claude@1", outcome: .ok)
        store.accountHealth["claude@1"] = skipped
        XCTAssertEqual(counts(), false, "the clock restarted")
    }

    func testRefreshingSeveralAccountsStartsThemAllBeforeAnyFinishes() async {
        let providers = ["first", "second"].map { Provider(id: $0, kind: .codex) }
        let runtimes = providers.map {
            SuspendedProviderRuntime(provider: $0, snapshot: ProviderSnapshot(providerID: $0.id, displayName: $0.displayName, lines: []))
        }
        let defaults = isolatedDefaults()
        let store = WidgetDataStore.forTesting(
            runtimes,
            defaults: defaults
        )

        let refreshTask = Task { await store.refresh(providerIDs: providers.map(\.id), force: true) }
        for _ in 0..<1_000 where runtimes.contains(where: { !$0.didStart }) { await Task.yield() }

        XCTAssertTrue(runtimes.allSatisfy(\.didStart), "both accounts are in flight before either completes")
        XCTAssertEqual(store.refreshingProviderIDs, ["first", "second"])

        for runtime in runtimes { runtime.complete() }
        let outcomes = await refreshTask.value
        XCTAssertEqual(outcomes, [.refreshed, .refreshed])
        XCTAssertTrue(store.refreshingProviderIDs.isEmpty)
    }

    func testCreditsRenderTheProviderReportedBalanceInEitherMeterStyle() async {
        let codex = Provider(id: "codex", kind: .codex)
        let grok = Provider(id: "grok", kind: .grok)
        let cases: [(provider: Provider, descriptor: WidgetDescriptor, values: [MetricValue], detail: String)] = [
            (codex, codex.metric("credits", "Extra Usage", metricLabel: "Credits"),
             [MetricValue(number: 40, kind: .dollars)], "$40"),
            (grok, grok.metric("credits", "Credits", valueWord: "left"),
             [MetricValue(number: 7_909.64, kind: .dollars)], "$7.9K left")
        ]
        for (provider, descriptor, values, detail) in cases {
            let store = await refreshedStore(provider, [descriptor], lines: [.values(label: "Credits", values: values)])

            store.meterStyle = .remaining
            let remaining = store.concealed.data(for: descriptor)
            XCTAssertFalse(remaining.isBounded, detail)
            XCTAssertEqual(remaining.unboundedDetail, detail)
            XCTAssertEqual(remaining.dashboardRow().mark, .value(detail))

            store.meterStyle = .used
            let used = store.concealed.data(for: descriptor)
            XCTAssertEqual(used.unboundedDetail, remaining.unboundedDetail, detail)
            XCTAssertEqual(used.dashboardRow(), remaining.dashboardRow(), detail)
        }
    }

    func testRateLimitResetsShowTheAvailableCountAndAtZeroStillFlagTheResetPopover() async {
        let provider = Provider(id: "codex", kind: .codex)
        for (available, showsResetExpiries) in [(1.0, false), (0, true)] {
            let descriptor = provider.metric("rateLimitResets", "Rate Limit Resets", showsResetExpiries: showsResetExpiries)
            let store = await refreshedStore(provider, [descriptor], lines: [
                .values(label: "Rate Limit Resets", values: [MetricValue(number: available, kind: .count, label: "available")])
            ])

            let data = store.concealed.data(for: descriptor)
            let detail = "\(Int(available)) available"
            XCTAssertEqual(data.showsResetExpiries, showsResetExpiries, detail)
            XCTAssertTrue(data.hasData, detail)
            XCTAssertFalse(data.isBounded, detail)
            XCTAssertTrue(data.expiriesAt.isEmpty, detail)
            XCTAssertEqual(data.resetCreditCount, Int(available))
            XCTAssertEqual(data.unboundedDetail, detail)
            XCTAssertEqual(data.dashboardRow().mark, .value(detail))
        }
    }

    func testBoundedDollarAndCountTrayValuesHonorMeterStyleWithoutPercentConversion() async {
        let provider = Provider(id: "example", kind: .grok)
        let budget = provider.metric("budget", "Budget", limit: 100)
        let requests = provider.metric("requests", "Requests", kind: .count, limit: 500, periodDurationMs: 30 * 24 * 3_600_000)
        let store = await refreshedStore(provider, [budget, requests], lines: [
            .progress(label: "Budget", used: 12.48, limit: 20, format: .dollars),
            .progress(label: "Requests", used: 412, limit: 500, format: .count(suffix: "requests"))
        ])

        store.meterStyle = .used
        XCTAssertEqual(store.concealed.data(for: budget).menuBarValue, "$12")
        XCTAssertEqual(store.concealed.data(for: requests).menuBarValue, "412")

        store.meterStyle = .remaining
        XCTAssertEqual(store.concealed.data(for: budget).menuBarValue, "$8")
        XCTAssertEqual(store.concealed.data(for: requests).menuBarValue, "88")
    }

    func testAnAccountWithNoFiveHourWindowHasNoSessionRow() async {
        let account = Account(kind: .claude, label: "Ultra")
        let provider = account.provider
        let session = provider.percent("session", "Session")
        let weekly = provider.percent("weekly", "Weekly")
        for lines in [[MetricLine.percent("Weekly", 40)], [MetricLine.percent("Weekly", 40), .values(label: "Extra", values: [])]] {
            let runtime = StubRuntime(provider: provider, descriptors: [session, weekly],
                                      snapshot: ProviderSnapshot(provider: provider, plan: "Ultra", lines: lines))
            let store = WidgetDataStore.forTesting([runtime], defaults: isolatedDefaults())
            await store.refreshAll()

            XCTAssertFalse(store.concealed.data(for: session).hasData)
            XCTAssertTrue(store.concealed.data(for: weekly).hasData)
        }
    }

    private func makeRuntime(_ id: String) -> (Provider, StubRuntime) {
        let provider = Provider(id: id, kind: .codex)
        return (
            provider,
            StubRuntime(
                provider: provider, descriptors: [],
                lines: [.progress(label: "Session", used: 1, limit: 100, format: .percent)]
            )
        )
    }
}

@MainActor
private final class SuspendedProviderRuntime: ProviderRuntime {
    let provider: Provider
    let widgetDescriptors: [WidgetDescriptor] = []
    private let snapshot: ProviderSnapshot
    private(set) var didStart = false
    private var continuation: CheckedContinuation<Result<ProviderSnapshot, RefreshFailure>, Never>?

    init(provider: Provider, snapshot: ProviderSnapshot) {
        self.provider = provider
        self.snapshot = snapshot
    }

    func refresh() async -> Result<ProviderSnapshot, RefreshFailure> {
        didStart = true
        return await withCheckedContinuation { continuation in
            self.continuation = continuation
        }
    }

    func complete() {
        continuation?.resume(returning: .success(snapshot))
        continuation = nil
    }
}
