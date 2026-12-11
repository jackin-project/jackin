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
            let clock = TestClock(baseNow)
            let account = Account(kind: .codex, label: "Work")
            let descriptor = account.provider.percent("session", "Session")
            let recordedSleeps = OSAllocatedUnfairLock<[Duration]>(initialState: [])
            let snapshotCalls = OSAllocatedUnfairLock<Int>(initialState: 0)

            let container = AppContainer(
                source: StubUsageSource(
                    accountList: [account],
                    descriptorsByAccount: { _ in [descriptor] },
                    snapshotForAccount: { _ in
                        snapshotCalls.withLock { $0 += 1 }
                        return .success(ProviderSnapshot(
                            provider: account.provider,
                            plan: "Pro",
                            lines: [.percent("Session", 42)],
                            refreshedAt: clock.now
                        ))
                    }
                ),
                defaults: defaults,
                now: { clock.now },
                sleep: { duration in
                    recordedSleeps.withLock { $0.append(duration) }
                    try await Task.sleep(for: .seconds(60))
                }
            )
            container.jackin.refreshInterval = interval
            container.startRefreshing()
            try await waitUntil { recordedSleeps.withLock { !$0.isEmpty } }
            let firstSleep = recordedSleeps.withLock { $0.first }
            XCTAssertEqual(firstSleep, .seconds(interval.interval), "refresh loop sleep for \(interval.label)")

            await container.refreshNow()
            let baselineCalls = snapshotCalls.withLock { $0 }

            let footer = PopoverFooter(screen: .dashboard)
                .frame(width: PanelMetrics.width)
                .jackinUsageEnvironment(container)
            let (window, host) = show(footer)
            defer { window.close() }
            let expectedMinutes = interval.rawValue
            try await waitUntil {
                self.accessibilityTexts(in: host).contains { $0 == "Next update in \(expectedMinutes)m" }
            }

            clock.set(baseNow.addingTimeInterval(interval.interval - 1))
            let cachedOutcome = await container.dataStore.refresh(providerID: account.cardID)
            XCTAssertEqual(cachedOutcome, .cacheHit, "still within \(interval.label) TTL")
            XCTAssertEqual(snapshotCalls.withLock { $0 }, baselineCalls)
            XCTAssertNil(container.dataStore.concealed.stalenessHint(for: account.cardID))

            clock.set(baseNow.addingTimeInterval(interval.interval + 1))
            XCTAssertNil(
                container.dataStore.concealed.stalenessHint(for: account.cardID),
                "not stale before 2x \(interval.label)"
            )
            let expiredOutcome = await container.dataStore.refresh(providerID: account.cardID)
            XCTAssertEqual(expiredOutcome, .refreshed, "expired after \(interval.label) TTL")
            XCTAssertEqual(snapshotCalls.withLock { $0 }, baselineCalls + 1)

            let refreshedAt = clock.now
            clock.set(refreshedAt.addingTimeInterval(interval.interval * 2 - 1))
            XCTAssertNil(container.dataStore.concealed.stalenessHint(for: account.cardID))
            clock.set(refreshedAt.addingTimeInterval(interval.interval * 2))
            XCTAssertNotNil(container.dataStore.concealed.stalenessHint(for: account.cardID))
        }
    }

    func testChangingRefreshIntervalRestartsActiveRefreshLoopWithNewDuration() async throws {
        let defaults = isolatedDefaults()
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = TestClock(baseNow)
        let recordedSleeps = OSAllocatedUnfairLock<[Duration]>(initialState: [])
        let container = AppContainer(
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in
                recordedSleeps.withLock { $0.append(duration) }
                try await Task.sleep(for: .seconds(60))
            }
        )
        container.startRefreshing()
        try await waitUntil { recordedSleeps.withLock { $0.count == 1 } }
        XCTAssertEqual(recordedSleeps.withLock { $0.first }, .seconds(RefreshInterval.minutes6.interval))

        clock.set(baseNow.addingTimeInterval(300))
        container.jackin.refreshInterval = .minutes30
        try await waitUntil { recordedSleeps.withLock { $0.count >= 2 } }
        XCTAssertEqual(recordedSleeps.withLock { $0.last }, .seconds(1_500))

        clock.set(baseNow.addingTimeInterval(700))
        container.jackin.refreshInterval = .minutes10
        try await waitUntil { recordedSleeps.withLock { $0.count >= 3 } }
        XCTAssertEqual(recordedSleeps.withLock { $0.last }, .seconds(RefreshInterval.minutes10.interval))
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
