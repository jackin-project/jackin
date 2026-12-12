// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

private actor Gate {
    private var isOpen = false
    private(set) var waiting = 0
    private var continuations: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        if isOpen { return }
        waiting += 1
        await withCheckedContinuation { continuations.append($0) }
    }

    func open() {
        isOpen = true
        continuations.forEach { $0.resume() }
        continuations = []
    }
}

private func input(
    _ account: UUID,
    lines: [String] = [],
    history: HistoryInput? = nil,
    spend: PeriodSpendInput? = nil,
    extraUsageCap: ExtraUsageCapInput? = nil
) -> JackinDetailsInput {
    JackinDetailsInput(
        account: account,
        lines: lines,
        resets: [],
        history: history,
        periodSpend: spend,
        extraUsageCap: extraUsageCap
    )
}

private struct StubDetails: AccountDetailsProviding {
    let handler: @Sendable (UUID) async throws -> JackinDetailsInput

    func details(for account: UUID, using connection: ValidatedJackinConnection) async throws -> JackinDetailsInput {
        try await handler(account)
    }
}

@MainActor
final class AccountDetailsStoreTests: QuietWindowTestCase {
    private let asOf = Date(timeIntervalSince1970: 1_796_866_262)
    private let account = UUID(uuidString: "00000000-0000-4000-8000-000000000002")!

    private func makeStore(_ handler: @escaping @Sendable (UUID) async throws -> JackinDetailsInput) -> AccountDetailsStore {
        AccountDetailsStore(source: StubDetails(handler: handler), connection: { .success(.automatic) }, now: { [asOf] in asOf })
    }

    private func usage(_ concealment: AccountConcealment, labels: [String] = []) -> ConcealedUsage {
        let runtimes = labels.enumerated().map { index, label in
            StubRuntime(provider: Provider(id: "claude@\(index)", kind: .claude, accountLabel: label), descriptors: []) { _ in
                .failure(RefreshFailure(message: "", logMessage: ""))
            }
        }
        return WidgetDataStore(registry: .from(runtimes), providers: runtimes, defaults: isolatedDefaults()).concealed(under: concealment)
    }

    func testLoadedHistoryAndPeriodSpendReachTheRowsTheAccountPageRenders() async throws {
        let codex = Provider(id: "codex@00000002", kind: .codex)
        let openrouter = Provider(id: "openrouter@00000014", kind: .openrouter)
        let ranges = HistoryInput(
            today: HistoryRangeInput(observedDays: 1),
            yesterday: HistoryRangeInput(observedDays: 1, totals: ["tokens": 2_000, "turns": 7, "spend": 9], byModel: ["gpt-6": ["turns": 7]]),
            last30: HistoryRangeInput(observedDays: 30, totals: ["tokens": 90_000, "turns": 400])
        )
        let spend = PeriodSpendInput(today: ["spend": "0"], thisWeek: ["spend": "0.5"], thisMonth: ["spend": "1.25"])
        let ranged = account
        let store = makeStore { [ranged] id in id == ranged ? input(id, history: ranges) : input(id, spend: spend) }
        let other = UUID()
        XCTAssertEqual(store.historyRows(for: account, provider: codex).count, 0, "nothing renders before the details load")

        await store.load(account)
        await store.load(other)

        let tokenRows = store.historyRows(for: account, provider: codex)
        XCTAssertEqual(tokenRows.map(\.id), ["codex@00000002.history/today", "codex@00000002.history/yesterday", "codex@00000002.history/last30"])
        let last30 = try XCTUnwrap(tokenRows.last)
        XCTAssertEqual(last30.line.data.values.map(\.number), [90_000, 400])
        XCTAssertTrue(last30.line.data.hasData)
        XCTAssertNotNil(last30.breakdown)
        XCTAssertEqual(tokenRows[1].line.data.values.map(\.number), [2_000, 7], "range spend is never shown")

        let spendRows = store.historyRows(for: other, provider: openrouter)
        XCTAssertEqual(spendRows.map(\.line.descriptor.key), ["history/spendToday", "history/spendWeek", "history/spendMonth"])
        XCTAssertEqual(spendRows.map { $0.line.data.values.map(\.number) }, [[0], [0.5], [1.25]])
    }

    func testDetailsWithoutHistoryRenderNoRows() async {
        let store = makeStore { input($0, lines: ["Plan · Pro"]) }
        await store.load(account)
        XCTAssertEqual(store.lines(for: account, in: usage(.off)), ["Plan · Pro"])
        XCTAssertEqual(store.historyRows(for: account, provider: Provider(id: "codex@00000002", kind: .codex)).count, 0)
    }

    func testACancelledLoadReturnsToThePreviousPhaseWithoutAFailureFlash() async {
        let cancels = TestSwitch(false)
        let store = makeStore { id in
            if cancels.value { throw CancellationError() }
            return input(id, lines: ["loaded"])
        }
        let fresh = UUID()

        await store.load(account)
        cancels.value = true
        await store.load(account)
        await store.load(fresh)

        XCTAssertEqual(store.lines(for: account, in: usage(.off)), ["loaded"], "a loaded account keeps its details")
        XCTAssertNil(store.status(for: fresh), "an account that never loaded goes back to no phase, not failed")
    }

    func testAnOrdinaryFailureStillShowsTheMessage() async {
        struct Boom: LocalizedError { var errorDescription: String? { "boom" } }
        let store = makeStore { _ in throw Boom() }
        await store.load(account)
        XCTAssertEqual(store.status(for: account), .failed)
        XCTAssertEqual(store.failure(for: account, in: usage(.off)), "boom")
    }

    func testPrivacyModeScrubsLabelsAndAddressesOutOfTheFailureAndTheDetailLines() async {
        struct Leaky: LocalizedError { var errorDescription: String? { "jackin could not read Müller@x.com (Work) in the network" } }
        let failing = makeStore { _ in throw Leaky() }
        await failing.load(account)
        let privacy = usage(.accounts, labels: ["work"])
        XCTAssertEqual(failing.failure(for: account, in: privacy), "jackin could not read \(AccountConcealment.mask) (\(AccountConcealment.mask)) in the network")
        XCTAssertEqual(failing.failure(for: account, in: usage(.off)), "jackin could not read Müller@x.com (Work) in the network")
        XCTAssertNil(failing.failure(for: UUID(), in: privacy), "an account with no failed load has no error text")

        let loaded = makeStore { id in input(id, lines: ["Signed in as me@x.com", "Work plan"]) }
        await loaded.load(account)
        XCTAssertNil(loaded.failure(for: account, in: privacy))
        XCTAssertEqual(loaded.lines(for: account, in: privacy), ["Signed in as \(AccountConcealment.mask)", "\(AccountConcealment.mask) plan"])
        XCTAssertEqual(loaded.lines(for: account, in: usage(.off)), ["Signed in as me@x.com", "Work plan"])
    }

    func testALoadThatFinishesAfterPruneDoesNotReinsertTheAccount() async {
        let gate = Gate()
        let store = makeStore { id in
            await gate.wait()
            return input(id, lines: ["late"])
        }
        let task = Task { await store.load(account) }
        var waiting = 0
        for _ in 0..<200 where waiting == 0 {
            waiting = await gate.waiting
            if waiting == 0 { try? await Task.sleep(for: .milliseconds(10)) }
        }
        XCTAssertEqual(waiting, 1, "the load is suspended in the source")
        XCTAssertEqual(store.status(for: account), .loading)

        store.prune(keeping: [])
        await gate.open()
        await task.value

        XCTAssertNil(store.status(for: account))
    }

    func testAnInvalidatedAccountReloadsOnceTheNextTimeStaleAccountsAreReloaded() async {
        let calls = TestSwitch(0)
        let store = makeStore { id in
            calls.value += 1
            return input(id, lines: ["call \(calls.value)"])
        }
        await store.load(account)
        await store.reloadStale()
        XCTAssertEqual(calls.value, 1, "nothing is stale after a fresh load")

        store.invalidate(account)
        await store.reloadStale()
        XCTAssertEqual(store.lines(for: account, in: usage(.off)), ["call 2"])
        await store.reloadStale()
        XCTAssertEqual(calls.value, 2, "the reload clears the stale mark")
    }

    func testAPrunedAccountIsNeverReloaded() async {
        let calls = TestSwitch(0)
        let store = makeStore { id in
            calls.value += 1
            return input(id)
        }
        await store.load(account)
        store.invalidate(account)
        store.prune(keeping: [])
        await store.reloadStale()
        XCTAssertEqual(calls.value, 1)
        XCTAssertNil(store.status(for: account))
    }

    func testStartingATerminalActionMarksThatAccountStaleInTheContainer() async {
        let first = Account(kind: .claude, label: "Personal")
        let second = Account(kind: .codex, label: "Work")
        let calls = TestSwitch<[UUID]>([])
        let container = AppContainer(
            source: StubUsageSource.percentLimits(accounts: [first, second]),
            detailsSource: StubDetails { id in
                calls.value += [id]
                return input(id)
            },
            defaults: isolatedDefaults()
        )
        await container.syncAccounts()
        await container.details.load(first.id)
        await container.details.load(second.id)
        calls.value = []

        container.terminalRunner.didOpen(.connect(.claude))
        await container.details.reloadStale()
        XCTAssertEqual(calls.value, [], "connecting adds an account, it does not change a loaded one")

        container.terminalRunner.didOpen(.redeem(providerID: first.cardID, reset: 1))
        await container.details.reloadStale()
        XCTAssertEqual(calls.value, [first.id])
    }

    func testExtraUsageCapReachesAccountDetailsStoreAndAccountDetailViewOnlyWhenPresent() async throws {
        useAccessibilityTree()

        func renderTexts(lines: [String], cap: ExtraUsageCapInput?) async throws -> [String] {
            let grok = Account(kind: .grok, label: "Personal")
            let container = AppContainer(
                source: StubUsageSource.percentLimits(accounts: [grok]),
                detailsSource: StubDetails { id in input(id, lines: lines, extraUsageCap: cap) },
                defaults: isolatedDefaults()
            )
            await container.syncAccounts()
            XCTAssertNil(container.details.extraUsageCap(for: grok.id))
            let view = AccountDetailView(
                providerID: grok.cardID,
                reorderLift: .constant(nil),
                frameStore: ReorderFrameStore()
            )
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .jackinUsageEnvironment(container)
            let (window, host) = show(view)
            defer { window.close() }
            try await waitUntil { container.details.status(for: grok.id) == .loaded }
            if cap != nil {
                XCTAssertEqual(container.details.extraUsageCap(for: grok.id), "$50")
            } else {
                XCTAssertNil(container.details.extraUsageCap(for: grok.id))
            }
            let expectedAnchor = cap != nil ? "Pay-as-you-go cap: $50" : (lines.first ?? "Weekly")
            try await waitUntil {
                accessibilityNodes(in: host).contains { node in
                    let text = node.value(forKey: "accessibilityValue") as? String
                        ?? node.value(forKey: "accessibilityLabel") as? String
                    return text == expectedAnchor
                }
            }
            return accessibilityNodes(in: host).compactMap { node in
                node.value(forKey: "accessibilityValue") as? String
                    ?? node.value(forKey: "accessibilityLabel") as? String
            }
        }

        let emptyLinesWithCap = try await renderTexts(lines: [], cap: ExtraUsageCapInput(limit: 50, unit: "usd"))
        XCTAssertTrue(emptyLinesWithCap.contains("Pay-as-you-go cap: $50"), "\(emptyLinesWithCap)")

        let mixedWithCap = try await renderTexts(lines: ["Tier: Pro"], cap: ExtraUsageCapInput(limit: 50, unit: "usd"))
        XCTAssertTrue(mixedWithCap.contains("Tier: Pro"), "\(mixedWithCap)")
        XCTAssertTrue(mixedWithCap.contains("Pay-as-you-go cap: $50"), "\(mixedWithCap)")

        let withoutCap = try await renderTexts(lines: ["Tier: Pro"], cap: nil)
        XCTAssertTrue(withoutCap.contains("Tier: Pro"), "\(withoutCap)")
        XCTAssertFalse(withoutCap.contains { $0.localizedCaseInsensitiveContains("Pay-as-you-go cap") }, "\(withoutCap)")
    }
}
