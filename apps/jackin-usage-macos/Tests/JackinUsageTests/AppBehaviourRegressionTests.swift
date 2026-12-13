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
                .animationReduction(true)
            let (window, host) = show(footer)
            let expectedMinutes = interval.rawValue
            try await waitUntil {
                self.accessibilityTexts(in: host).contains { $0 == "Next update in \(expectedMinutes)m" }
            }
            window.close()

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

        func makeView() -> some View {
            RateLimitResetsDetail(
                data: data,
                grants: grant,
                onRedeem: { redeemed.append($0) },
                now: { clock.now }
            )
            .animationReduction(true)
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

    private func makeLifecycleSource(
        account: Account,
        descriptors: [WidgetDescriptor],
        clock: ManualTimerClock,
        initialUsed: Double,
        fixedTimestamp: Date? = nil,
        summary: JackinRefreshSummary? = nil
    ) -> (
        source: StubUsageSource,
        state: OSAllocatedUnfairLock<(
            readUsed: Double,
            activeUsed: Double,
            failure: JackinConnectionFailure?,
            summary: JackinRefreshSummary?,
            noUsageYet: Bool,
            hasSucceeded: Bool,
            hasRefreshed: Bool,
            forceRefreshCount: Int,
            latest: [String: ProviderSnapshot]
        )>
    ) {
        let state = OSAllocatedUnfairLock(initialState: (
            readUsed: initialUsed,
            activeUsed: initialUsed,
            failure: Optional<JackinConnectionFailure>.none,
            summary: summary,
            noUsageYet: false,
            hasSucceeded: false,
            hasRefreshed: false,
            forceRefreshCount: 0,
            latest: [String: ProviderSnapshot]()
        ))
        let source = StubUsageSource(
            accountList: [account],
            descriptorsByAccount: { _ in
                state.withLock { $0.noUsageYet ? [] : descriptors }
            },
            snapshotForAccount: { _ in
                state.withLock { s in
                    if let failure = s.failure {
                        return .failure(RefreshFailure(message: failure.message, logMessage: failure.message))
                    }
                    if let snap = s.latest[account.cardID] {
                        return .success(snap)
                    }
                    return .success(ProviderSnapshot(
                        provider: account.provider,
                        plan: "Ultra",
                        lines: [.percent("Session", s.activeUsed)],
                        refreshedAt: fixedTimestamp ?? clock.now
                    ))
                }
            },
            onBeginRefresh: { _, force in
                state.withLock { s in
                    if force {
                        s.forceRefreshCount += 1
                        s.hasRefreshed = true
                    }
                    if let failure = s.failure {
                        return UsageSourceRefresh(
                            hasAccounts: s.hasSucceeded,
                            hasUsage: s.hasSucceeded && !s.noUsageYet,
                            summary: nil,
                            failure: failure
                        )
                    }
                    s.hasSucceeded = true
                    let timestamp = fixedTimestamp ?? (s.hasRefreshed ? clock.now : clock.now.addingTimeInterval(-361))
                    if s.noUsageYet {
                        s.latest = [account.cardID: ProviderSnapshot(provider: account.provider, plan: nil, lines: [], refreshedAt: timestamp)]
                        return UsageSourceRefresh(hasAccounts: true, hasUsage: false, summary: force ? s.summary : nil, failure: nil)
                    }
                    let used = force ? s.activeUsed : s.readUsed
                    let snap = ProviderSnapshot(
                        provider: account.provider,
                        plan: "Ultra",
                        lines: [.percent("Session", used)],
                        refreshedAt: timestamp
                    )
                    s.latest = [account.cardID: snap]
                    return UsageSourceRefresh(hasAccounts: true, hasUsage: true, summary: force ? s.summary : nil, failure: nil)
                }
            },
            onLatestSnapshots: { _ in
                state.withLock { $0.hasSucceeded ? $0.latest : nil }
            },
            onAccountHealth: { _ in
                state.withLock { s in
                    guard s.hasSucceeded else { return nil }
                    return [
                        account.cardID: AccountHealth(
                            providerID: account.cardID,
                            outcome: .ok,
                            acquisition: .polledApi
                        )
                    ]
                }
            }
        )
        return (source, state)
    }

    func testReadUsageRunsEverySixtySecondsWithoutMovingRefreshCountdown() async throws {
        let defaults = isolatedDefaults()
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let lifecycle = makeLifecycleSource(account: account, descriptors: [descriptor], clock: clock, initialUsed: 10)

        let container = AppContainer(
            source: lifecycle.source,
            connection: StubConnection(),
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 10, limit: 100, format: .percent))

        lifecycle.state.withLock {
            $0.readUsed = 25
            $0.activeUsed = 80
        }
        clock.advance(by: 59)
        await Task.yield()
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 10, limit: 100, format: .percent))

        clock.advance(by: 1)
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 25, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        clock.advance(by: 300)
        try await waitUntil {
            container.dataStore.lastRefreshAt == baseNow.addingTimeInterval(360)
                && container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 80, limit: 100, format: .percent)
        }
    }

    func testWakeActiveAndPanelOpenTriggerReadUsageAndWillSleepCancelsActiveRefresh() async throws {
        let defaults = isolatedDefaults()
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let workspaceCenter = NotificationCenter()
        let appCenter = NotificationCenter()
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let lifecycle = makeLifecycleSource(account: account, descriptors: [descriptor], clock: clock, initialUsed: 15)

        let container = AppContainer(
            source: lifecycle.source,
            connection: StubConnection(),
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) },
            workspaceNotifications: workspaceCenter,
            applicationNotifications: appCenter
        )
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }

        let (window, _) = show(DashboardView().jackinUsageEnvironment(container).animationReduction(true))

        lifecycle.state.withLock { $0.readUsed = 22 }
        workspaceCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 22, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        lifecycle.state.withLock { $0.readUsed = 33 }
        appCenter.post(name: NSApplication.didBecomeActiveNotification, object: nil)
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 33, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        lifecycle.state.withLock { $0.readUsed = 44 }
        container.popover.popoverShown = true
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 44, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        lifecycle.state.withLock { $0.readUsed = 48 }
        container.popover.popoverShown = false
        await Task.yield()
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 44, limit: 100, format: .percent))

        workspaceCenter.post(name: NSWorkspace.willSleepNotification, object: nil)
        await Task.yield()
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)
        XCTAssertEqual(container.connectionState, .ready)
        window.close()

        let sleepAccount = Account(kind: .claude, label: "sleep@example.invalid")
        let sleepDescriptor = sleepAccount.provider.percent("session", "Session")
        let sleepGate = OSAllocatedUnfairLock(initialState: (
            pauseForced: false,
            started: false,
            waiter: Optional<CheckedContinuation<Bool, Never>>.none
        ))
        let sleepWorkspace = NotificationCenter()
        let sleepApp = NotificationCenter()
        let sleepSource = StubUsageSource(
            accountList: [sleepAccount],
            descriptorsByAccount: { _ in [sleepDescriptor] },
            snapshotForAccount: { _ in
                .success(ProviderSnapshot(provider: sleepAccount.provider, plan: "Ultra", lines: [.percent("Session", 55)], refreshedAt: clock.now))
            },
            onBeginRefresh: { _, force in
                if force {
                    let shouldPause = sleepGate.withLock { $0.pauseForced }
                    if shouldPause {
                        let cancelled = await withTaskCancellationHandler {
                            await withCheckedContinuation { continuation in
                                sleepGate.withLock {
                                    if Task.isCancelled {
                                        continuation.resume(returning: true)
                                    } else {
                                        $0.started = true
                                        $0.waiter = continuation
                                    }
                                }
                            }
                        } onCancel: {
                            let waiter = sleepGate.withLock { s -> CheckedContinuation<Bool, Never>? in
                                let w = s.waiter
                                s.waiter = nil
                                return w
                            }
                            waiter?.resume(returning: true)
                        }
                        if cancelled {
                            return UsageSourceRefresh(
                                hasAccounts: true,
                                hasUsage: true,
                                summary: nil,
                                failure: JackinConnectionFailure(message: "Refresh cancelled.")
                            )
                        }
                    }
                }
                return UsageSourceRefresh(
                    hasAccounts: true,
                    hasUsage: true,
                    summary: force ? JackinRefreshSummary(total: 1, refreshed: 1, skipped: 0, failed: 0, hubsFailed: 0) : nil,
                    failure: nil
                )
            }
        )
        let sleepContainer = AppContainer(
            source: sleepSource,
            connection: StubConnection(),
            defaults: isolatedDefaults(),
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) },
            workspaceNotifications: sleepWorkspace,
            applicationNotifications: sleepApp
        )
        await sleepContainer.refreshNow()
        let initialRefreshAt = try XCTUnwrap(sleepContainer.dataStore.lastRefreshAt)
        XCTAssertEqual(sleepContainer.dataStore.snapshots[sleepAccount.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 55, limit: 100, format: .percent))

        sleepGate.withLock { $0.pauseForced = true }
        let pendingRefresh = Task { await sleepContainer.refreshNow() }
        try await waitUntil { sleepGate.withLock { $0.started } && sleepContainer.isRefreshingNow }

        await sleepContainer.readUsageNow()
        sleepWorkspace.post(name: NSWorkspace.didWakeNotification, object: nil)
        XCTAssertTrue(sleepContainer.isRefreshingNow)

        sleepWorkspace.post(name: NSWorkspace.willSleepNotification, object: nil)
        await pendingRefresh.value
        XCTAssertFalse(sleepContainer.isRefreshingNow)
        XCTAssertNil(sleepContainer.popover.upToDateNotice.id)
        XCTAssertEqual(sleepContainer.dataStore.lastRefreshAt, initialRefreshAt)
        XCTAssertEqual(sleepContainer.dataStore.snapshots[sleepAccount.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 55, limit: 100, format: .percent))
    }

    func testConnectionRetriesEveryThirtySecondsOnlyWhenMissingOrFailing() async throws {
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")

        for initialFailure in [
            JackinConnectionFailure(kind: .notInstalled, message: "jackin binary not found."),
            JackinConnectionFailure(kind: .other, message: "temporary outage"),
        ] {
            let clock = ManualTimerClock(baseNow)
            let connection = StubConnection(.failure(initialFailure))
            let lifecycle = makeLifecycleSource(account: account, descriptors: [descriptor], clock: clock, initialUsed: 30)
            lifecycle.state.withLock { $0.failure = initialFailure }
            lifecycle.source.accountBox.value = []

            let container = AppContainer(
                source: lifecycle.source,
                connection: connection,
                defaults: isolatedDefaults(),
                now: { clock.now },
                sleep: { duration in try await clock.sleep(for: duration) }
            )
            container.startRefreshing()
            let expectedState: JackinConnectionState = initialFailure.kind == .notInstalled ? .notInstalled : .failing(message: initialFailure.message)
            try await waitUntil { container.connectionState == expectedState && clock.waiterCount == 1 }

            connection.result = .success(JackinConnectionInfo(version: "0.1.0", schema: JackinWire.supportedSchema))
            lifecycle.state.withLock { $0.failure = nil }
            lifecycle.source.accountList = [account]

            clock.advance(by: 29)
            await Task.yield()
            XCTAssertEqual(container.connectionState, expectedState)
            XCTAssertTrue(container.accounts.isEmpty)

            clock.advance(by: 1)
            try await waitUntil { container.connectionState == .ready && container.accounts == [account] }
            XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                           .progress(label: "Session", used: 30, limit: 100, format: .percent))
        }

        let mismatchClock = ManualTimerClock(baseNow)
        let mismatchFailure = JackinConnectionFailure(kind: .schemaMismatch(found: 2, expected: 3), message: "Update jackin")
        let mismatchConnection = StubConnection(.failure(mismatchFailure))
        let mismatchLifecycle = makeLifecycleSource(account: account, descriptors: [descriptor], clock: mismatchClock, initialUsed: 10)
        mismatchLifecycle.state.withLock { $0.failure = mismatchFailure }
        let mismatchContainer = AppContainer(
            source: mismatchLifecycle.source,
            connection: mismatchConnection,
            defaults: isolatedDefaults(),
            now: { mismatchClock.now },
            sleep: { duration in try await mismatchClock.sleep(for: duration) }
        )
        mismatchContainer.startRefreshing()
        try await waitUntil {
            mismatchContainer.connectionState == .schemaMismatch(found: 2, expected: 3) && mismatchClock.waiterCount == 1
        }
        mismatchConnection.result = .success(JackinConnectionInfo(version: "0.1.0", schema: JackinWire.supportedSchema))
        mismatchLifecycle.state.withLock { $0.failure = nil }
        mismatchClock.advance(by: 30)
        await Task.yield()
        try await Task.sleep(for: .milliseconds(20))
        XCTAssertEqual(mismatchContainer.connectionState, .schemaMismatch(found: 2, expected: 3))

        let noUsageClock = ManualTimerClock(baseNow)
        let noUsageLifecycle = makeLifecycleSource(account: account, descriptors: [descriptor], clock: noUsageClock, initialUsed: 0)
        noUsageLifecycle.state.withLock { $0.noUsageYet = true }
        let noUsageContainer = AppContainer(
            source: noUsageLifecycle.source,
            connection: StubConnection(),
            defaults: isolatedDefaults(),
            now: { noUsageClock.now },
            sleep: { duration in try await noUsageClock.sleep(for: duration) }
        )
        noUsageContainer.startRefreshing()
        try await waitUntil { noUsageContainer.connectionState == .noUsageYet && noUsageClock.waiterCount == 1 }
        noUsageLifecycle.state.withLock { $0.noUsageYet = false }
        noUsageClock.advance(by: 30)
        await Task.yield()
        try await Task.sleep(for: .milliseconds(20))
        XCTAssertEqual(noUsageContainer.connectionState, .noUsageYet)
    }

    func testManualRefreshShowsAlreadyUpToDateNoticeOnlyWhenAllAccountsSkippedWithoutFailures() async throws {
        useAccessibilityTree()
        let defaults = isolatedDefaults()
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let upToDateSummary = JackinRefreshSummary(total: 2, refreshed: 0, skipped: 2, failed: 0, hubsFailed: 0)
        let lifecycle = makeLifecycleSource(
            account: account,
            descriptors: [descriptor],
            clock: clock,
            initialUsed: 20,
            summary: upToDateSummary
        )
        let container = AppContainer(
            source: lifecycle.source,
            connection: StubConnection(),
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        await container.refreshNow()
        XCTAssertNotNil(container.popover.upToDateNotice.id)

        let footer = PopoverFooter(screen: .dashboard)
            .frame(width: PanelMetrics.width)
            .jackinUsageEnvironment(container)
            .animationReduction(true)
        let (window, host) = show(footer)
        try await waitUntil { self.accessibilityTexts(in: host).contains("Already up to date") }
        window.close()

        let nonUpToDateCases = [
            JackinRefreshSummary(total: 2, refreshed: 1, skipped: 1, failed: 0, hubsFailed: 0),
            JackinRefreshSummary(total: 2, refreshed: 0, skipped: 1, failed: 1, hubsFailed: 0),
            JackinRefreshSummary(total: 2, refreshed: 0, skipped: 2, failed: 0, hubsFailed: 1),
            JackinRefreshSummary(total: 0, refreshed: 0, skipped: 0, failed: 0, hubsFailed: 0),
        ]
        for summary in nonUpToDateCases {
            container.popover.upToDateNotice.clear()
            lifecycle.state.withLock { $0.summary = summary }
            await container.refreshNow()
            XCTAssertNil(container.popover.upToDateNotice.id)
        }

        container.popover.upToDateNotice.clear()
        lifecycle.state.withLock { $0.summary = upToDateSummary }
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }
        XCTAssertNil(container.popover.upToDateNotice.id)

        clock.advance(by: 360)
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow.addingTimeInterval(360) }
        XCTAssertNil(container.popover.upToDateNotice.id)
    }

    func testMergeSnapshotsClearsStaleFailureWhenSnapshotUnchangedAndRefreshNowReschedulesRetry() async throws {
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let lifecycle = makeLifecycleSource(
            account: account,
            descriptors: [descriptor],
            clock: clock,
            initialUsed: 30,
            fixedTimestamp: baseNow
        )
        let connection = StubConnection()
        let container = AppContainer(
            source: lifecycle.source,
            connection: connection,
            defaults: isolatedDefaults(),
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.connectionState == .ready && clock.waiterCount == 1 }
        let cachedSnap = try XCTUnwrap(container.dataStore.snapshots[account.cardID])

        let transient = JackinConnectionFailure(kind: .other, message: "transient error")
        connection.result = .failure(transient)
        lifecycle.state.withLock { $0.failure = transient }
        await container.refreshNow()
        try await waitUntil { clock.waiterCount == 1 }
        XCTAssertEqual(container.connectionState, .failing(message: "transient error"))
        if case .failed(let message, _, _) = container.dataStore.concealed.health(for: account.cardID)?.outcome {
            XCTAssertEqual(message, "transient error")
        } else {
            XCTFail("Expected failed outcome after refreshNow error")
        }

        clock.advance(by: 6)
        await container.readUsageNow()
        try await waitUntil { clock.waiterCount == 1 }
        XCTAssertEqual(container.connectionState, .failing(message: "transient error"))
        if case .failed(let message, _, _) = container.dataStore.concealed.health(for: account.cardID)?.outcome {
            XCTAssertEqual(message, "transient error")
        } else {
            XCTFail("Expected failed outcome to remain after failing readUsageNow")
        }

        connection.result = .success(JackinConnectionInfo(version: "0.1.0", schema: JackinWire.supportedSchema))
        lifecycle.state.withLock { $0.failure = nil }
        clock.advance(by: 29)
        await Task.yield()
        XCTAssertEqual(container.connectionState, .failing(message: "transient error"))

        clock.advance(by: 1)
        try await waitUntil {
            container.connectionState == .ready
                && container.dataStore.concealed.health(for: account.cardID)?.outcome == .ok
        }
        XCTAssertEqual(container.dataStore.snapshots[account.cardID], cachedSnap)
        XCTAssertEqual(container.dataStore.concealed.health(for: account.cardID)?.outcome, .ok)
    }

    func testReadUsageNowDuringInitialSchedulerReadDoesNotCancelInitialRefresh() async throws {
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let readGate = OSAllocatedUnfairLock(initialState: (
            shouldPause: true,
            paused: false,
            waiter: Optional<CheckedContinuation<Void, Never>>.none,
            forceCount: 0
        ))
        let source = StubUsageSource(
            accountList: [account],
            descriptorsByAccount: { _ in [descriptor] },
            snapshotForAccount: { _ in
                .success(ProviderSnapshot(provider: account.provider, plan: "Ultra", lines: [.percent("Session", 12)], refreshedAt: clock.now))
            },
            onBeginRefresh: { _, force in
                if force {
                    readGate.withLock { $0.forceCount += 1 }
                } else {
                    let pause = readGate.withLock { s -> Bool in
                        guard s.shouldPause else { return false }
                        s.shouldPause = false
                        return true
                    }
                    if pause {
                        await withCheckedContinuation { continuation in
                            readGate.withLock {
                                $0.paused = true
                                $0.waiter = continuation
                            }
                        }
                    }
                }
                return UsageSourceRefresh(hasAccounts: true, hasUsage: true, summary: nil, failure: nil)
            }
        )
        let container = AppContainer(
            source: source,
            connection: StubConnection(),
            defaults: isolatedDefaults(),
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { readGate.withLock { $0.paused } }

        let readTask = Task { await container.readUsageNow() }
        await Task.yield()
        let waiter = readGate.withLock { s -> CheckedContinuation<Void, Never>? in
            let w = s.waiter
            s.waiter = nil
            return w
        }
        waiter?.resume()

        await readTask.value
        try await waitUntil {
            readGate.withLock { $0.forceCount >= 1 }
                && container.dataStore.lastRefreshAt == baseNow
                && clock.waiterCount == 1
        }
    }

    func testSchedulerReleasesContainerWhileSleeping() async throws {
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let lifecycle = makeLifecycleSource(account: account, descriptors: [descriptor], clock: clock, initialUsed: 15)
        weak var weakContainer: AppContainer?
        do {
            let container = AppContainer(
                source: lifecycle.source,
                connection: StubConnection(),
                defaults: isolatedDefaults(),
                now: { clock.now },
                sleep: { duration in try await clock.sleep(for: duration) }
            )
            weakContainer = container
            container.startRefreshing()
            try await waitUntil { container.connectionState == .ready && clock.waiterCount == 1 }
        }
        try await waitUntil { weakContainer == nil && clock.waiterCount == 0 }
    }

    func testSupersededConnectionSettingsDiscardInFlightRefreshOutcome() async throws {
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let tempDir = FileManager.default.temporaryDirectory.appending(path: "jackin-superseded-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        addTeardownBlock { try? FileManager.default.removeItem(at: tempDir) }
        let dummyBinary = tempDir.appending(path: "dummy-path", directoryHint: .notDirectory)
        try Data().write(to: dummyBinary)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dummyBinary.path)

        let oldAccount = Account(kind: .claude, label: "old@example.invalid")
        let newAccount = Account(kind: .claude, label: "new@example.invalid")
        let oldDescriptor = oldAccount.provider.percent("session", "Session")
        let newDescriptor = newAccount.provider.percent("session", "Session")
        let switchState = OSAllocatedUnfairLock(initialState: (
            switched: false,
            started: false,
            waiter: Optional<CheckedContinuation<Bool, Never>>.none
        ))
        let source = StubUsageSource(
            accountList: [oldAccount],
            descriptorsByAccount: { _ in switchState.withLock { $0.switched } ? [newDescriptor] : [oldDescriptor] },
            snapshotForAccount: { _ in
                let used: Double = switchState.withLock { $0.switched } ? 75 : 10
                let acct = switchState.withLock { $0.switched } ? newAccount : oldAccount
                return .success(ProviderSnapshot(provider: acct.provider, plan: "Ultra", lines: [.percent("Session", used)], refreshedAt: clock.now))
            },
            onBeginRefresh: { _, force in
                if force, !switchState.withLock({ $0.switched }) {
                    let cancelled = await withTaskCancellationHandler {
                        await withCheckedContinuation { continuation in
                            switchState.withLock {
                                if Task.isCancelled {
                                    continuation.resume(returning: true)
                                } else {
                                    $0.started = true
                                    $0.waiter = continuation
                                }
                            }
                        }
                    } onCancel: {
                        let waiter = switchState.withLock { s -> CheckedContinuation<Bool, Never>? in
                            let w = s.waiter
                            s.waiter = nil
                            return w
                        }
                        waiter?.resume(returning: true)
                    }
                    if cancelled {
                        return UsageSourceRefresh(
                            hasAccounts: true,
                            hasUsage: true,
                            summary: nil,
                            failure: JackinConnectionFailure(message: "Refresh cancelled.")
                        )
                    }
                    return UsageSourceRefresh(
                        hasAccounts: true,
                        hasUsage: true,
                        summary: nil,
                        failure: nil
                    )
                }
                return UsageSourceRefresh(hasAccounts: true, hasUsage: true, summary: nil, failure: nil)
            },
            onLatestSnapshots: { _ in
                guard switchState.withLock({ $0.switched }) else { return nil }
                return [
                    newAccount.cardID: ProviderSnapshot(
                        provider: newAccount.provider,
                        plan: "Ultra",
                        lines: [.percent("Session", 75)],
                        refreshedAt: clock.now
                    )
                ]
            }
        )
        let container = AppContainer(
            source: source,
            connection: StubConnection(),
            defaults: isolatedDefaults(),
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        let refreshTask = Task { await container.refreshNow() }
        try await waitUntil { switchState.withLock { $0.started } && container.isRefreshingNow }

        switchState.withLock { $0.switched = true }
        source.accountList = [newAccount]
        try container.jackin.commitBinaryPath(dummyBinary.path)
        try await waitUntil {
            container.connectionState == .ready
                && container.accounts.map(\.label) == ["new@example.invalid"]
        }

        let waiter = switchState.withLock { s -> CheckedContinuation<Bool, Never>? in
            let w = s.waiter
            s.waiter = nil
            return w
        }
        waiter?.resume(returning: false)
        await refreshTask.value
        XCTAssertEqual(container.connectionState, .ready)
        XCTAssertEqual(container.accounts.map(\.label), ["new@example.invalid"])
        XCTAssertEqual(container.dataStore.snapshots[newAccount.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 75, limit: 100, format: .percent))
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

extension AppBehaviourRegressionTests {
    private func makeProcessConnectionFixture(
        defaults: UserDefaults
    ) throws -> (sourceDirectory: URL, baseEnvironment: [String: String]) {
        let dir = FileManager.default.temporaryDirectory
            .appending(path: "jackin-app-test-\(UUID().uuidString)", directoryHint: .isDirectory)
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(
            at: configDir,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }

        let executable = dir.appending(path: "jackin", directoryHint: .notDirectory)
        try Data("#!/bin/sh\nexit 0\n".utf8).write(to: executable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)

        defaults.set(executable.path, forKey: JackinSettings.binaryPathKey)
        defaults.set(configDir.path, forKey: JackinSettings.configDirectoryKey)

        let env = [
            "HOME": dir.path,
            "PATH": dir.path,
            "XDG_CONFIG_HOME": configDir.path,
        ]
        return (dir, env)
    }

    nonisolated private static func overviewPayload(
        generatedAt: Int,
        accounts: [(id: UUID, provider: String, label: String, acquisition: String, fetchedAt: Int, used: Double)]
    ) -> Data {
        let accountObjects: [[String: Any]] = accounts.map { account in
            [
                "account": [
                    "id": account.id.uuidString.lowercased(),
                    "provider": account.provider,
                    "label": account.label,
                ],
                "acquisition": account.acquisition,
                "freshness": "fresh",
                "stale": false,
                "fetched_at": account.fetchedAt,
                "outcome": ["state": "ok"],
                "usage": [
                    "resources": [
                        "session": [
                            "kind": "consumption",
                            "unit": "percent",
                            "used": account.used,
                            "limit": 100,
                        ]
                    ]
                ],
            ]
        }
        let payload: [String: Any] = [
            "schema": 3,
            "generated_at": generatedAt,
            "providers": [],
            "accounts": accountObjects,
            "spend_priority": [],
        ]
        return (try? JSONSerialization.data(withJSONObject: payload)) ?? Data()
    }

    func testBackgroundSchedulerInvokesScheduledRefreshAndManualRefreshNowUsesManual() async throws {
        let defaults = isolatedDefaults()
        let fixture = try makeProcessConnectionFixture(defaults: defaults)
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let accountID = UUID(uuidString: "10000001-0000-4000-8000-000000000010")!
        let cardID = "claude@\(accountID.uuidString.lowercased())"
        let baseUnix = Int(baseNow.timeIntervalSince1970)
        let cachedData = Self.overviewPayload(
            generatedAt: baseUnix - 400,
            accounts: [(accountID, "claude", "Primary", "polled_api", baseUnix - 400, 20)]
        )
        let scheduledData = Self.overviewPayload(
            generatedAt: baseUnix,
            accounts: [(accountID, "claude", "Primary", "polled_api", baseUnix, 35)]
        )
        let manualData = Self.overviewPayload(
            generatedAt: baseUnix,
            accounts: [(accountID, "claude", "Primary", "polled_api", baseUnix, 55)]
        )

        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                return JackinProcessResult(status: 0, stdout: cachedData, stderr: Data())
            }
            if arguments == ["usage", "refresh", "--scheduled", "--json"] {
                return JackinProcessResult(status: 0, stdout: scheduledData, stderr: Data())
            }
            if arguments == ["usage", "refresh", "--json"] {
                return JackinProcessResult(status: 0, stdout: manualData, stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data("unexpected args".utf8))
        }

        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: fixture.baseEnvironment
        )
        let container = AppContainer(
            source: source,
            connection: source,
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil {
            container.dataStore.lastRefreshAt == baseNow
                && container.dataStore.snapshots[cardID]?.line(label: "Session")
                    == .progress(label: "Session", used: 35, limit: 100, format: .percent)
                && clock.waiterCount == 1
        }

        await container.refreshNow()
        XCTAssertEqual(
            container.dataStore.snapshots[cardID]?.line(label: "Session"),
            .progress(label: "Session", used: 55, limit: 100, format: .percent)
        )
        XCTAssertEqual(container.scheduledRefreshAt, baseNow.addingTimeInterval(360))
    }

    func testLaunchWithFreshPolledApiSnapshotsDefersRefreshToOldestPlusIntervalAndIgnoresNonPolled() async throws {
        let defaults = isolatedDefaults()
        let fixture = try makeProcessConnectionFixture(defaults: defaults)
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let polledNewerID = UUID(uuidString: "10000001-0000-4000-8000-000000000011")!
        let polledOlderID = UUID(uuidString: "20000001-0000-4000-8000-000000000012")!
        let browserID = UUID(uuidString: "30000001-0000-4000-8000-000000000013")!
        let pushID = UUID(uuidString: "40000001-0000-4000-8000-000000000014")!
        let polledOlderCardID = "codex@\(polledOlderID.uuidString.lowercased())"
        let baseUnix = Int(baseNow.timeIntervalSince1970)
        let cachedData = Self.overviewPayload(
            generatedAt: baseUnix,
            accounts: [
                (polledNewerID, "claude", "Newer", "polled_api", baseUnix - 60, 10),
                (polledOlderID, "codex", "Older", "polled_api", baseUnix - 120, 20),
                (browserID, "grok", "Browser", "browser_capture", baseUnix - 86_400, 30),
                (pushID, "antigravity", "Push", "push_status_line", baseUnix - 3_600, 40),
            ]
        )
        let scheduledData = Self.overviewPayload(
            generatedAt: baseUnix + 240,
            accounts: [
                (polledNewerID, "claude", "Newer", "polled_api", baseUnix + 240, 10),
                (polledOlderID, "codex", "Older", "polled_api", baseUnix + 240, 25),
                (browserID, "grok", "Browser", "browser_capture", baseUnix - 86_400, 30),
                (pushID, "antigravity", "Push", "push_status_line", baseUnix - 3_600, 40),
            ]
        )

        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                return JackinProcessResult(status: 0, stdout: cachedData, stderr: Data())
            }
            if arguments == ["usage", "refresh", "--scheduled", "--json"] {
                return JackinProcessResult(status: 0, stdout: scheduledData, stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data("unexpected args".utf8))
        }

        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: fixture.baseEnvironment
        )
        let container = AppContainer(
            source: source,
            connection: source,
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.accounts.count == 4 && clock.waiterCount == 1 }

        XCTAssertNil(container.dataStore.lastRefreshAt)
        XCTAssertEqual(container.scheduledRefreshAt, baseNow.addingTimeInterval(240))
        XCTAssertEqual(
            container.dataStore.snapshots[polledOlderCardID]?.line(label: "Session"),
            .progress(label: "Session", used: 20, limit: 100, format: .percent)
        )

        clock.advance(by: 239)
        await Task.yield()
        XCTAssertNil(container.dataStore.lastRefreshAt)

        clock.advance(by: 1)
        try await waitUntil {
            container.dataStore.snapshots[polledOlderCardID]?.line(label: "Session")
                == .progress(label: "Session", used: 25, limit: 100, format: .percent)
        }
    }

    func testScopedAccountAndProviderRefreshesExposeInFlightStateAndResetCountdown() async throws {
        let defaults = isolatedDefaults()
        let fixture = try makeProcessConnectionFixture(defaults: defaults)
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let claudeID = UUID(uuidString: "10000001-0000-4000-8000-000000000021")!
        let codexID = UUID(uuidString: "20000001-0000-4000-8000-000000000022")!
        let claudeCardID = "claude@\(claudeID.uuidString.lowercased())"
        let codexCardID = "codex@\(codexID.uuidString.lowercased())"
        let baseUnix = Int(baseNow.timeIntervalSince1970)

        struct PauseState {
            var started = false
            var continuation: CheckedContinuation<Void, Never>?
            var claudeUsed = 10.0
            var codexUsed = 20.0
        }
        let pause = OSAllocatedUnfairLock(initialState: PauseState())

        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                let (claudeUsed, codexUsed) = pause.withLock { ($0.claudeUsed, $0.codexUsed) }
                let data = Self.overviewPayload(
                    generatedAt: baseUnix - 60,
                    accounts: [
                        (claudeID, "claude", "Claude A", "polled_api", baseUnix - 60, claudeUsed),
                        (codexID, "codex", "Codex A", "polled_api", baseUnix - 60, codexUsed),
                    ]
                )
                return JackinProcessResult(status: 0, stdout: data, stderr: Data())
            }
            if arguments == ["usage", "refresh", "--account", claudeID.uuidString.lowercased(), "--json"] {
                await withCheckedContinuation { continuation in
                    pause.withLock { state in
                        state.started = true
                        state.continuation = continuation
                    }
                }
                pause.withLock { $0.claudeUsed = 45 }
                let data = Self.overviewPayload(
                    generatedAt: baseUnix + 30,
                    accounts: [
                        (claudeID, "claude", "Claude A", "polled_api", baseUnix + 30, 45),
                    ]
                )
                return JackinProcessResult(status: 0, stdout: data, stderr: Data())
            }
            if arguments == ["usage", "refresh", "--provider", "codex", "--json"] {
                pause.withLock { $0.codexUsed = 65 }
                let data = Self.overviewPayload(
                    generatedAt: baseUnix + 40,
                    accounts: [
                        (codexID, "codex", "Codex A", "polled_api", baseUnix + 40, 65),
                    ]
                )
                return JackinProcessResult(status: 0, stdout: data, stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data("unexpected args".utf8))
        }

        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: fixture.baseEnvironment
        )
        let container = AppContainer(
            source: source,
            connection: source,
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.accounts.count == 2 && clock.waiterCount == 1 }

        clock.advance(by: 30)
        let accountTask = Task { await container.refreshAccount(cardID: claudeCardID) }
        try await waitUntil { pause.withLock { $0.started } && container.isRefreshingNow }

        XCTAssertTrue(container.isRefreshingNow)
        XCTAssertEqual(container.dataStore.refreshingProviderIDs, [claudeCardID])

        await container.refreshNow()

        let resumeAccount = pause.withLock { state -> CheckedContinuation<Void, Never>? in
            let continuation = state.continuation
            state.continuation = nil
            return continuation
        }
        resumeAccount?.resume()
        await accountTask.value

        XCTAssertFalse(container.isRefreshingNow)
        XCTAssertTrue(container.dataStore.refreshingProviderIDs.isEmpty)
        XCTAssertEqual(
            container.dataStore.snapshots[claudeCardID]?.line(label: "Session"),
            .progress(label: "Session", used: 45, limit: 100, format: .percent)
        )
        XCTAssertEqual(
            container.dataStore.snapshots[codexCardID]?.line(label: "Session"),
            .progress(label: "Session", used: 20, limit: 100, format: .percent)
        )
        XCTAssertEqual(container.scheduledRefreshAt, baseNow.addingTimeInterval(390))

        clock.advance(by: 10)
        await container.refreshProvider(slug: "codex")
        XCTAssertFalse(container.isRefreshingNow)
        XCTAssertTrue(container.dataStore.refreshingProviderIDs.isEmpty)
        XCTAssertEqual(
            container.dataStore.snapshots[codexCardID]?.line(label: "Session"),
            .progress(label: "Session", used: 65, limit: 100, format: .percent)
        )
        XCTAssertEqual(container.scheduledRefreshAt, baseNow.addingTimeInterval(400))
    }
}
