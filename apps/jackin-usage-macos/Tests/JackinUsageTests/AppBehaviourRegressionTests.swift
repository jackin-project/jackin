// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI
import XCTest
import os
@testable import JackinUsage

@MainActor
final class AppBehaviourRegressionTests: QuietWindowTestCase {
    func testRefreshLoopCacheTTLAndFooterCountdownHonorSelectedRefreshInterval() async throws {
        useAccessibilityTree()
        for interval in RefreshInterval.allCases {
            let defaults = isolatedDefaults()
            let baseNow = Date()
            let clock = ManualTimerClock(baseNow)
            let account = Account(kind: .codex, label: "Work")
            let descriptor = account.provider.percent("session", "Session")
            let tick = OSAllocatedUnfairLock<Int>(initialState: 0)

            let container = AppContainer(
                source: StubUsageSource(
                    accountList: [account],
                    descriptorsByAccount: { _ in [descriptor] },
                    snapshotForAccount: { _ in
                        let generation = tick.withLock { value in
                            value += 1
                            return value
                        }
                        return .success(ProviderSnapshot(
                            provider: account.provider,
                            plan: "Pro",
                            lines: [.percent("Session", Double(min(generation * 10, 100)))],
                            refreshedAt: clock.now
                        ))
                    }
                ),
                defaults: defaults,
                now: { clock.now },
                sleep: { duration in try await clock.sleep(for: duration) }
            )
            container.jackin.refreshInterval = interval
            container.startRefreshing()
            try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }
            XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                           .progress(label: "Session", used: 10, limit: 100, format: .percent))

            let footer = PopoverFooter(screen: .dashboard)
                .frame(width: PanelMetrics.width)
                .jackinUsageEnvironment(container)
            let (window, host) = show(footer)
            defer { window.close() }
            let expectedMinutes = interval.rawValue
            try await waitUntil {
                self.accessibilityTexts(in: host).contains { $0 == "Next update in \(expectedMinutes)m" }
            }

            clock.advance(by: interval.interval - 1)
            await Task.yield()
            XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow, "loop must not fire before \(interval.label)")
            let cachedOutcome = await container.dataStore.refresh(providerID: account.cardID)
            XCTAssertEqual(cachedOutcome, .cacheHit, "still within \(interval.label) TTL")
            XCTAssertEqual(tick.withLock { $0 }, 1)
            XCTAssertNil(container.dataStore.concealed.stalenessHint(for: account.cardID))

            clock.advance(by: 1)
            try await waitUntil { container.dataStore.lastRefreshAt == baseNow.addingTimeInterval(interval.interval) }
            XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                           .progress(label: "Session", used: 20, limit: 100, format: .percent))

            let ttlStoreCalls = OSAllocatedUnfairLock<Int>(initialState: 0)
            let ttlContainer = AppContainer(
                source: StubUsageSource(
                    accountList: [account],
                    descriptorsByAccount: { _ in [descriptor] },
                    snapshotForAccount: { _ in
                        ttlStoreCalls.withLock { $0 += 1 }
                        return .success(ProviderSnapshot(
                            provider: account.provider,
                            plan: "Pro",
                            lines: [.percent("Session", 30)],
                            refreshedAt: clock.now
                        ))
                    }
                ),
                defaults: isolatedDefaults(),
                now: { clock.now }
            )
            ttlContainer.jackin.refreshInterval = interval
            await ttlContainer.refreshNow()
            let ttlBase = clock.now
            let callsAfterInit = ttlStoreCalls.withLock { $0 }

            clock.advance(by: interval.interval + 1)
            XCTAssertNil(
                ttlContainer.dataStore.concealed.stalenessHint(for: account.cardID),
                "not stale before 2x \(interval.label)"
            )
            let expiredOutcome = await ttlContainer.dataStore.refresh(providerID: account.cardID)
            XCTAssertEqual(expiredOutcome, .refreshed, "expired after \(interval.label) TTL")
            XCTAssertEqual(ttlStoreCalls.withLock { $0 }, callsAfterInit + 1)

            let refreshedAt = clock.now
            XCTAssertGreaterThan(refreshedAt, ttlBase)
            clock.advance(by: interval.interval * 2 - 1)
            XCTAssertNil(ttlContainer.dataStore.concealed.stalenessHint(for: account.cardID))
            clock.advance(by: 1)
            XCTAssertNotNil(ttlContainer.dataStore.concealed.stalenessHint(for: account.cardID))
        }
    }

    func testChangingRefreshIntervalRestartsActiveRefreshLoopWithNewDuration() async throws {
        let defaults = isolatedDefaults()
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("weekly", "Weekly")
        let tick = OSAllocatedUnfairLock<Int>(initialState: 0)

        let container = AppContainer(
            source: StubUsageSource(
                accountList: [account],
                descriptorsByAccount: { _ in [descriptor] },
                snapshotForAccount: { _ in
                    let count = tick.withLock { value in
                        value += 1
                        return value
                    }
                    return .success(ProviderSnapshot(
                        provider: account.provider,
                        plan: "Ultra",
                        lines: [.percent("Weekly", Double(min(count * 10, 100)))],
                        refreshedAt: clock.now
                    ))
                }
            ),
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }

        clock.advance(by: 300)
        container.jackin.refreshInterval = .minutes30
        try await waitUntil { clock.waiterCount == 1 }

        clock.advance(by: 1_499)
        await Task.yield()
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow, "must wait full 30m deadline from last refresh")

        clock.advance(by: 1)
        let secondRefresh = baseNow.addingTimeInterval(1_800)
        try await waitUntil { container.dataStore.lastRefreshAt == secondRefresh && clock.waiterCount == 1 }
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Weekly"),
                       .progress(label: "Weekly", used: 20, limit: 100, format: .percent))

        clock.advance(by: 700)
        container.jackin.refreshInterval = .minutes10
        let thirdRefresh = secondRefresh.addingTimeInterval(700)
        try await waitUntil { container.dataStore.lastRefreshAt == thirdRefresh && clock.waiterCount == 1 }
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Weekly"),
                       .progress(label: "Weekly", used: 30, limit: 100, format: .percent))

        clock.advance(by: 599)
        await Task.yield()
        XCTAssertEqual(container.dataStore.lastRefreshAt, thirdRefresh)

        clock.advance(by: 1)
        let fourthRefresh = thirdRefresh.addingTimeInterval(600)
        try await waitUntil { container.dataStore.lastRefreshAt == fourthRefresh }
    }

    func testCachedSnapshotsAreRestoredWhenAccountsAreDiscoveredAfterRestart() async throws {
        let defaults = isolatedDefaults()
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let accountA = Account(kind: .claude, label: "alice@example.invalid")
        let accountB = Account(kind: .codex, label: "bob@example.invalid")

        let cachedA = ProviderSnapshot(
            provider: accountA.provider,
            plan: "Ultra",
            lines: [.percent("Session", 25)],
            refreshedAt: now.addingTimeInterval(-600)
        )
        let cachedB = ProviderSnapshot(
            provider: accountB.provider,
            plan: "Pro",
            lines: [.percent("Weekly", 40)],
            refreshedAt: now.addingTimeInterval(-600)
        )
        ProviderSnapshotCache(userDefaults: defaults).save([
            accountA.cardID: cachedA,
            accountB.cardID: cachedB
        ])

        let freshB = ProviderSnapshot(
            provider: accountB.provider,
            plan: "Pro",
            lines: [.percent("Weekly", 55)],
            refreshedAt: now
        )
        let source = StubUsageSource(
            accountList: [accountA, accountB],
            descriptorsByAccount: { account in
                [account.provider.percent("session", "Session"), account.provider.percent("weekly", "Weekly")]
            },
            snapshotForAccount: { account in
                if account.id == accountA.id {
                    return .failure(RefreshFailure("Temporary outage"))
                }
                return .success(freshB)
            }
        )

        let container = AppContainer(source: source, defaults: defaults, now: { now })
        await container.refreshNow()

        XCTAssertEqual(container.dataStore.snapshots[accountA.cardID], cachedA, "last-good reading must survive initial refresh failure")
        XCTAssertEqual(container.dataStore.snapshots[accountB.cardID], freshB)

        let persisted = ProviderSnapshotCache(userDefaults: defaults).load()
        XCTAssertEqual(persisted[accountA.cardID], cachedA, "cache must not be overwritten without A")
        XCTAssertEqual(persisted[accountB.cardID], freshB)
    }

    func testExpiredResetGrantDisablesRedemptionVisuallyAndInAccessibilityWhenReopened() async throws {
        useAccessibilityTree()
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = TestClock(now)
        let grant = ResetGrantRow.rows(
            from: [
                ResetGrantInput(
                    number: 1,
                    kind: "weekly",
                    expiresAt: now.addingTimeInterval(60),
                    usable: true,
                    remaining: 1,
                    clears: ["weekly"],
                    givesBackWeekly: false
                )
            ],
            now: now
        )
        var redeemed: [Int] = []
        let data = WidgetData(title: "Rate Limit Resets", kind: .dollars, used: 0, limit: nil, showsResetExpiries: true)

        func makeView() -> RateLimitResetsDetail {
            RateLimitResetsDetail(
                data: data,
                grants: grant,
                onRedeem: { redeemed.append($0) },
                now: { clock.now }
            )
        }

        let (initialWindow, initialHost) = show(makeView())
        try await waitUntil { self.customActions(in: initialHost).contains { $0.name == "Redeem in Terminal" } }
        let initialContent = RateLimitResetsDetail.content(count: 1, expiries: [], grants: grant, now: clock.now)
        XCTAssertEqual(initialContent.entries.first?.trailing(canRedeem: true), .redeem(1))
        let initialLines = try renderedLines(of: makeView())
        XCTAssertTrue(initialLines.contains { $0.contains("Redeem in Terminal") }, "initial OCR: \(initialLines)")
        initialWindow.close()

        clock.set(now.addingTimeInterval(61))

        let (reopenedWindow, reopenedHost) = show(makeView())
        defer { reopenedWindow.close() }
        try await waitUntil { self.accessibilityTexts(in: reopenedHost).contains { $0.contains("Expired") } }

        let reopenedContent = RateLimitResetsDetail.content(count: 1, expiries: [], grants: grant, now: clock.now)
        XCTAssertEqual(reopenedContent.entries.first?.trailing(canRedeem: true), .text("Expired"))
        let reopenedLines = try renderedLines(of: makeView())
        XCTAssertFalse(reopenedLines.contains { $0.contains("Redeem in Terminal") }, "reopened OCR: \(reopenedLines)")
        XCTAssertTrue(reopenedLines.contains { $0.contains("Expired") }, "reopened OCR: \(reopenedLines)")
        XCTAssertFalse(customActions(in: reopenedHost).contains { $0.name == "Redeem in Terminal" })
        XCTAssertTrue(redeemed.isEmpty)
    }

    private func renderedLines<V: View>(of view: V) throws -> [String] {
        let renderer = ImageRenderer(
            content: view
                .padding(8)
                .background(Color.white)
                .environment(\.colorScheme, .light)
        )
        renderer.scale = 2
        let cgImage = try XCTUnwrap(renderer.cgImage)
        return try recognizedLines(in: cgImage)
    }

    private func customActions(in view: NSView) -> [NSAccessibilityCustomAction] {
        accessibilityNodes(in: view).flatMap { node in
            guard node.responds(to: NSSelectorFromString("accessibilityCustomActions")),
                  let actions = node.value(forKey: "accessibilityCustomActions") as? [NSAccessibilityCustomAction]
            else { return [NSAccessibilityCustomAction]() }
            return actions
        }
    }

    private func accessibilityTexts(in view: NSView) -> [String] {
        accessibilityNodes(in: view).compactMap { node in
            node.value(forKey: "accessibilityValue") as? String
                ?? node.value(forKey: "accessibilityLabel") as? String
                ?? node.value(forKey: "accessibilityTitle") as? String
        }
    }
}

private final class ManualTimerClock: @unchecked Sendable {
    private struct State {
        var now: Date
        var nextID: UInt64 = 0
        var waiters: [(id: UInt64, deadline: Date, continuation: CheckedContinuation<Void, any Error>)] = []
    }

    private let state: OSAllocatedUnfairLock<State>

    init(_ start: Date) {
        self.state = OSAllocatedUnfairLock(initialState: State(now: start))
    }

    var now: Date { state.withLock { $0.now } }

    var waiterCount: Int { state.withLock { $0.waiters.count } }

    func advance(by seconds: TimeInterval) {
        let due: [CheckedContinuation<Void, any Error>] = state.withLock { state in
            state.now = state.now.addingTimeInterval(seconds)
            let now = state.now
            var fired: [CheckedContinuation<Void, any Error>] = []
            state.waiters.removeAll { waiter in
                if waiter.deadline <= now {
                    fired.append(waiter.continuation)
                    return true
                }
                return false
            }
            return fired
        }
        for continuation in due {
            continuation.resume()
        }
    }

    func sleep(for duration: Duration) async throws {
        let seconds = TimeInterval(duration.components.seconds) + TimeInterval(duration.components.attoseconds) / 1e18
        let id = state.withLock { state -> UInt64 in
            state.nextID += 1
            return state.nextID
        }
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                enum Action {
                    case resume
                    case cancel
                    case parked
                }
                let action: Action = state.withLock { state in
                    if Task.isCancelled { return .cancel }
                    let deadline = state.now.addingTimeInterval(seconds)
                    if deadline <= state.now { return .resume }
                    state.waiters.append((id: id, deadline: deadline, continuation: continuation))
                    return .parked
                }
                switch action {
                case .resume:
                    continuation.resume()
                case .cancel:
                    continuation.resume(throwing: CancellationError())
                case .parked:
                    break
                }
            }
        } onCancel: {
            let cancelled: CheckedContinuation<Void, any Error>? = state.withLock { state in
                guard let index = state.waiters.firstIndex(where: { $0.id == id }) else { return nil }
                return state.waiters.remove(at: index).continuation
            }
            cancelled?.resume(throwing: CancellationError())
        }
    }
}
