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

    func testReadUsageRunsEverySixtySecondsWithoutMovingRefreshCountdown() async throws {
        let defaults = isolatedDefaults()
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let source = ControlledUsageSource(
            account: account,
            descriptors: [descriptor],
            initialUsed: 10,
            clock: clock
        )

        let container = AppContainer(
            source: source,
            connection: ControlledConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 10, limit: 100, format: .percent))

        source.setSnapshotUsed(25, activeOnlyUsed: 80)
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
        let source = ControlledUsageSource(
            account: account,
            descriptors: [descriptor],
            initialUsed: 15,
            clock: clock
        )

        let container = AppContainer(
            source: source,
            connection: ControlledConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) },
            workspaceNotifications: workspaceCenter,
            applicationNotifications: appCenter
        )
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }

        let (window, _) = show(DashboardView().jackinUsageEnvironment(container))
        defer { window.close() }

        source.setSnapshotUsed(22)
        workspaceCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 22, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        source.setSnapshotUsed(33)
        appCenter.post(name: NSApplication.didBecomeActiveNotification, object: nil)
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 33, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        source.setSnapshotUsed(44)
        container.popover.popoverShown = true
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 44, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        source.setSnapshotUsed(48)
        container.popover.popoverShown = false
        await Task.yield()
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 44, limit: 100, format: .percent))

        workspaceCenter.post(name: NSWorkspace.willSleepNotification, object: nil)
        await Task.yield()
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)
        XCTAssertEqual(container.connectionState, .ready)

        let tempDir = FileManager.default.temporaryDirectory.appending(path: "jackin-sleep-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        let configDir = tempDir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        addTeardownBlock { try? FileManager.default.removeItem(at: tempDir) }

        let startedMarker = tempDir.appending(path: "started")
        let sleepMode = tempDir.appending(path: "sleep_mode")
        let scriptURL = tempDir.appending(path: "jackin", directoryHint: .notDirectory)
        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "refresh" ] && [ "$3" = "--json" ] && [ -f "\(sleepMode.path)" ]; then
          touch "\(startedMarker.path)"
          exec sleep 30
        fi
        echo '{"schema":3,"generated_at":1797041080,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"sleep@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041080,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"session":{"kind":"consumption","unit":"percent","used":55,"limit":100}}}}],"spend_priority":[],"summary":{"total":1,"refreshed":1,"skipped":0,"failed":0,"hubs_failed":0}}'
        exit 0
        """
        try Data(script.utf8).write(to: scriptURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: scriptURL.path)

        let sleepDefaults = isolatedDefaults()
        let sleepWorkspace = NotificationCenter()
        let sleepApp = NotificationCenter()
        let sleepSource = ProcessUsageSource()
        let sleepContainer = AppContainer(
            source: sleepSource,
            detailsSource: sleepSource,
            connection: sleepSource,
            defaults: sleepDefaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) },
            workspaceNotifications: sleepWorkspace,
            applicationNotifications: sleepApp
        )
        try sleepContainer.jackin.commitBinaryPath(scriptURL.path)
        try sleepContainer.jackin.commitConfigDirectory(configDir.path)

        await sleepContainer.refreshNow()
        let initialRefreshAt = try XCTUnwrap(sleepContainer.dataStore.lastRefreshAt)
        let savedAccount = try XCTUnwrap(sleepContainer.accounts.first)
        XCTAssertEqual(sleepContainer.dataStore.snapshots[savedAccount.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 55, limit: 100, format: .percent))

        FileManager.default.createFile(atPath: sleepMode.path, contents: nil)
        let pendingRefresh = Task { await sleepContainer.refreshNow() }
        try await waitUntil { FileManager.default.fileExists(atPath: startedMarker.path) && sleepContainer.isRefreshingNow }

        await sleepContainer.readUsageNow()
        sleepWorkspace.post(name: NSWorkspace.didWakeNotification, object: nil)
        XCTAssertTrue(sleepContainer.isRefreshingNow)

        sleepWorkspace.post(name: NSWorkspace.willSleepNotification, object: nil)
        await pendingRefresh.value
        XCTAssertFalse(sleepContainer.isRefreshingNow)
        XCTAssertNil(sleepContainer.popover.upToDateNotice.id)
        XCTAssertEqual(sleepContainer.dataStore.lastRefreshAt, initialRefreshAt)
        XCTAssertEqual(sleepContainer.dataStore.snapshots[savedAccount.cardID]?.line(label: "Session"),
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
            let connection = ControlledConnection(info: nil)
            let source = ControlledUsageSource(account: account, descriptors: [descriptor], initialUsed: 30, clock: clock)
            source.setFailure(initialFailure)

            let container = AppContainer(
                source: source,
                connection: connection,
                defaults: isolatedDefaults(),
                now: { clock.now },
                sleep: { duration in try await clock.sleep(for: duration) }
            )
            container.startRefreshing()
            let expectedState: JackinConnectionState = initialFailure.kind == .notInstalled ? .notInstalled : .failing(message: initialFailure.message)
            try await waitUntil { container.connectionState == expectedState && clock.waiterCount == 1 }

            connection.setInfo(JackinConnectionInfo(version: "0.1.0", schema: 3))
            source.setFailure(nil)

            clock.advance(by: 29)
            await Task.yield()
            XCTAssertEqual(container.connectionState, expectedState)
            XCTAssertTrue(container.accounts.isEmpty)

            clock.advance(by: 1)
            try await waitUntil { container.connectionState == .ready && container.accounts == [account] }
            XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                           .progress(label: "Session", used: 30, limit: 100, format: .percent))
        }

        for nonRetryingFailure in [
            JackinConnectionFailure(kind: .schemaMismatch(found: 2, expected: 3), message: "Update jackin"),
        ] {
            let clock = ManualTimerClock(baseNow)
            let connection = ControlledConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3))
            let source = ControlledUsageSource(account: account, descriptors: [descriptor], initialUsed: 10, clock: clock)
            source.setFailure(nonRetryingFailure)

            let container = AppContainer(
                source: source,
                connection: connection,
                defaults: isolatedDefaults(),
                now: { clock.now },
                sleep: { duration in try await clock.sleep(for: duration) }
            )
            container.startRefreshing()
            try await waitUntil {
                container.connectionState == .schemaMismatch(found: 2, expected: 3) && clock.waiterCount == 1
            }

            source.setFailure(nil)
            clock.advance(by: 30)
            await Task.yield()
            try await Task.sleep(for: .milliseconds(20))
            XCTAssertEqual(container.connectionState, .schemaMismatch(found: 2, expected: 3))
        }

        let noUsageClock = ManualTimerClock(baseNow)
        let noUsageSource = ControlledUsageSource(account: account, descriptors: [], initialUsed: 0, clock: noUsageClock)
        noUsageSource.setNoUsageYet(true)
        let noUsageContainer = AppContainer(
            source: noUsageSource,
            connection: ControlledConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
            defaults: isolatedDefaults(),
            now: { noUsageClock.now },
            sleep: { duration in try await noUsageClock.sleep(for: duration) }
        )
        noUsageContainer.startRefreshing()
        try await waitUntil { noUsageContainer.connectionState == .noUsageYet && noUsageClock.waiterCount == 1 }
        noUsageSource.setNoUsageYet(false)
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
        let source = ControlledUsageSource(account: account, descriptors: [descriptor], initialUsed: 20, clock: clock)
        source.setSummary(JackinRefreshSummary(total: 2, refreshed: 0, skipped: 2, failed: 0, hubsFailed: 0))

        let container = AppContainer(
            source: source,
            connection: ControlledConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        await container.refreshNow()
        XCTAssertNotNil(container.popover.upToDateNotice.id)

        let footer = PopoverFooter(screen: .dashboard)
            .frame(width: PanelMetrics.width)
            .jackinUsageEnvironment(container)
        let (window, host) = show(footer)
        defer { window.close() }
        try await waitUntil { self.accessibilityTexts(in: host).contains("Already up to date") }

        let nonUpToDateCases = [
            JackinRefreshSummary(total: 2, refreshed: 1, skipped: 1, failed: 0, hubsFailed: 0),
            JackinRefreshSummary(total: 2, refreshed: 0, skipped: 1, failed: 1, hubsFailed: 0),
            JackinRefreshSummary(total: 2, refreshed: 0, skipped: 2, failed: 0, hubsFailed: 1),
            JackinRefreshSummary(total: 0, refreshed: 0, skipped: 0, failed: 0, hubsFailed: 0),
        ]
        for summary in nonUpToDateCases {
            container.popover.upToDateNotice.clear()
            source.setSummary(summary)
            await container.refreshNow()
            XCTAssertNil(container.popover.upToDateNotice.id)
        }

        container.popover.upToDateNotice.clear()
        source.setSummary(JackinRefreshSummary(total: 2, refreshed: 0, skipped: 2, failed: 0, hubsFailed: 0))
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
        let source = ControlledUsageSource(account: account, descriptors: [descriptor], initialUsed: 30, clock: clock)
        source.setFixedTimestamp(baseNow)
        let connection = ControlledConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3))

        let container = AppContainer(
            source: source,
            connection: connection,
            defaults: isolatedDefaults(),
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.connectionState == .ready && clock.waiterCount == 1 }
        let cachedSnap = try XCTUnwrap(container.dataStore.snapshots[account.cardID])

        source.setFailure(JackinConnectionFailure(kind: .other, message: "transient error"))
        await container.refreshNow()
        try await waitUntil { clock.waiterCount == 1 }
        XCTAssertEqual(container.connectionState, .failing(message: "transient error"))
        XCTAssertNotNil(container.dataStore.concealed.health(for: account.cardID))

        await container.readUsageNow()
        try await waitUntil { clock.waiterCount == 1 }
        XCTAssertEqual(container.connectionState, .failing(message: "transient error"))
        XCTAssertNotNil(container.dataStore.concealed.health(for: account.cardID))

        source.setFailure(nil)
        clock.advance(by: 29)
        await Task.yield()
        XCTAssertEqual(container.connectionState, .failing(message: "transient error"))

        clock.advance(by: 1)
        try await waitUntil { container.connectionState == .ready && container.dataStore.concealed.health(for: account.cardID) == nil }
        XCTAssertEqual(container.dataStore.snapshots[account.cardID], cachedSnap)
        XCTAssertNil(container.dataStore.concealed.health(for: account.cardID))
    }

    func testReadUsageNowDuringInitialSchedulerReadDoesNotCancelInitialRefresh() async throws {
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let account = Account(kind: .claude, label: "Primary")
        let descriptor = account.provider.percent("session", "Session")
        let source = ControlledUsageSource(account: account, descriptors: [descriptor], initialUsed: 12, clock: clock)
        source.pauseFirstRead()

        let container = AppContainer(
            source: source,
            connection: ControlledConnection(info: JackinConnectionInfo(version: "0.1.0", schema: 3)),
            defaults: isolatedDefaults(),
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { source.isFirstReadPaused }

        let readTask = Task { await container.readUsageNow() }
        await Task.yield()
        source.resumeFirstRead()

        await readTask.value
        try await waitUntil {
            source.forceRefreshCount >= 1
                && container.dataStore.lastRefreshAt == baseNow
                && clock.waiterCount == 1
        }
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

private final class ControlledConnection: JackinConnectionProviding, @unchecked Sendable {
    private let infoLock: OSAllocatedUnfairLock<JackinConnectionInfo?>

    init(info: JackinConnectionInfo?) {
        self.infoLock = OSAllocatedUnfairLock(initialState: info)
    }

    func setInfo(_ info: JackinConnectionInfo?) {
        infoLock.withLock { $0 = info }
    }

    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? {
        infoLock.withLock { $0 }
    }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        guard let info = infoLock.withLock({ $0 }) else {
            return .failure(JackinConnectionFailure(kind: .notInstalled, message: "jackin not found"))
        }
        return .success(info)
    }
}

private final class ControlledUsageSource: UsageSource, @unchecked Sendable {
    private struct State {
        var readUsed: Double
        var activeUsed: Double
        var failure: JackinConnectionFailure?
        var summary: JackinRefreshSummary?
        var noUsageYet = false
        var hasSucceeded = false
        var fixedTimestamp: Date?
        var shouldPauseFirstRead = false
        var firstReadWaiter: CheckedContinuation<Void, Never>?
        var forceRefreshCount = 0
        var latest: [String: ProviderSnapshot] = [:]
    }

    private let account: Account
    private let descriptors: [WidgetDescriptor]
    private let clock: ManualTimerClock
    private let state: OSAllocatedUnfairLock<State>

    init(account: Account, descriptors: [WidgetDescriptor], initialUsed: Double, clock: ManualTimerClock) {
        self.account = account
        self.descriptors = descriptors
        self.clock = clock
        self.state = OSAllocatedUnfairLock(initialState: State(readUsed: initialUsed, activeUsed: initialUsed))
    }

    func setSnapshotUsed(_ readUsed: Double, activeOnlyUsed: Double? = nil) {
        state.withLock {
            $0.readUsed = readUsed
            $0.activeUsed = activeOnlyUsed ?? readUsed
        }
    }

    func setFailure(_ failure: JackinConnectionFailure?) {
        state.withLock { $0.failure = failure }
    }

    func setSummary(_ summary: JackinRefreshSummary?) {
        state.withLock { $0.summary = summary }
    }

    func setNoUsageYet(_ value: Bool) {
        state.withLock { $0.noUsageYet = value }
    }

    func setFixedTimestamp(_ timestamp: Date?) {
        state.withLock { $0.fixedTimestamp = timestamp }
    }

    func pauseFirstRead() {
        state.withLock { $0.shouldPauseFirstRead = true }
    }

    var isFirstReadPaused: Bool {
        state.withLock { $0.firstReadWaiter != nil }
    }

    var forceRefreshCount: Int {
        state.withLock { $0.forceRefreshCount }
    }

    func resumeFirstRead() {
        let waiter = state.withLock { s -> CheckedContinuation<Void, Never>? in
            let current = s.firstReadWaiter
            s.firstReadWaiter = nil
            return current
        }
        waiter?.resume()
    }

    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async -> UsageSourceRefresh? {
        let shouldPause = !force && state.withLock { s -> Bool in
            guard s.shouldPauseFirstRead else { return false }
            s.shouldPauseFirstRead = false
            return true
        }
        if shouldPause {
            await withCheckedContinuation { continuation in
                state.withLock { $0.firstReadWaiter = continuation }
            }
        }
        return state.withLock { s in
            if force {
                s.forceRefreshCount += 1
            }
            if let failure = s.failure {
                return UsageSourceRefresh(hasAccounts: s.hasSucceeded, hasUsage: s.hasSucceeded && !s.noUsageYet, summary: nil, failure: failure)
            }
            s.hasSucceeded = true
            let timestamp = s.fixedTimestamp ?? clock.now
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
    }

    func latestSnapshots(using connection: ValidatedJackinConnection) async -> [String: ProviderSnapshot]? {
        state.withLock { s in
            s.hasSucceeded ? s.latest : nil
        }
    }

    func accounts(using connection: ValidatedJackinConnection) async -> [Account] {
        state.withLock { s in
            (s.hasSucceeded || s.failure == nil) ? [account] : []
        }
    }

    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor] {
        state.withLock { s in
            ((s.hasSucceeded || s.failure == nil) && !s.noUsageYet) ? descriptors : []
        }
    }

    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure> {
        state.withLock { s in
            if let failure = s.failure {
                return .failure(RefreshFailure(message: failure.message, logMessage: failure.message))
            }
            if let snap = s.latest[account.cardID] {
                return .success(snap)
            }
            return .success(ProviderSnapshot(provider: account.provider, plan: "Ultra", lines: [.percent("Session", s.activeUsed)], refreshedAt: clock.now))
        }
    }
}
