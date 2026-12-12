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
        let cli = try makeCLI(
            installScript: true,
            readStdout: Self.overviewJSON(used: 10),
            refreshStdout: Self.overviewJSON(used: 10)
        )
        let source = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: cli.environment,
            now: { clock.now.timeIntervalSince1970 }
        )
        let setup = JackinSettings(defaults: defaults)
        try setup.commitBinaryPath(cli.binaryURL.path)
        try setup.commitConfigDirectory(cli.configDir.path)
        let container = AppContainer(
            source: source,
            detailsSource: source,
            connection: source,
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }
        let account = try XCTUnwrap(container.accounts.first)
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 10, limit: 100, format: .percent))

        try cli.writeReadStdout(Self.overviewJSON(used: 25))
        try cli.writeRefreshStdout(Self.overviewJSON(used: 80))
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
        let cli = try makeCLI(
            installScript: true,
            readStdout: Self.overviewJSON(used: 15),
            refreshStdout: Self.overviewJSON(used: 15)
        )
        let source = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: cli.environment,
            now: { clock.now.timeIntervalSince1970 }
        )

        let setup = JackinSettings(defaults: defaults)
        try setup.commitBinaryPath(cli.binaryURL.path)
        try setup.commitConfigDirectory(cli.configDir.path)
        let container = AppContainer(
            source: source,
            detailsSource: source,
            connection: source,
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) },
            workspaceNotifications: workspaceCenter,
            applicationNotifications: appCenter
        )
        container.startRefreshing()
        try await waitUntil { container.dataStore.lastRefreshAt == baseNow && clock.waiterCount == 1 }
        let account = try XCTUnwrap(container.accounts.first)

        let (window, _) = show(DashboardView().jackinUsageEnvironment(container))
        defer { window.close() }

        clock.advance(by: 6)
        try cli.writeReadStdout(Self.overviewJSON(used: 22))
        workspaceCenter.post(name: NSWorkspace.didWakeNotification, object: nil)
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 22, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        clock.advance(by: 6)
        try cli.writeReadStdout(Self.overviewJSON(used: 33))
        appCenter.post(name: NSApplication.didBecomeActiveNotification, object: nil)
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 33, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        clock.advance(by: 6)
        try cli.writeReadStdout(Self.overviewJSON(used: 44))
        container.popover.popoverShown = true
        try await waitUntil {
            container.dataStore.snapshots[account.cardID]?.line(label: "Session")
                == .progress(label: "Session", used: 44, limit: 100, format: .percent)
        }
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)

        clock.advance(by: 6)
        try cli.writeReadStdout(Self.overviewJSON(used: 48))
        container.popover.popoverShown = false
        await Task.yield()
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(container.dataStore.snapshots[account.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 44, limit: 100, format: .percent))

        workspaceCenter.post(name: NSWorkspace.willSleepNotification, object: nil)
        await Task.yield()
        XCTAssertEqual(container.dataStore.lastRefreshAt, baseNow)
        XCTAssertEqual(container.connectionState, .ready)

        let sleepCLI = try makeCLI(
            installScript: true,
            readStdout: Self.overviewJSON(used: 55, label: "sleep@example.invalid"),
            refreshStdout: Self.overviewJSON(
                used: 55,
                label: "sleep@example.invalid",
                summary: JackinRefreshSummary(total: 1, refreshed: 1, skipped: 0, failed: 0, hubsFailed: 0)
            )
        )
        let sleepWorkspace = NotificationCenter()
        let sleepApp = NotificationCenter()
        let sleepSource = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: sleepCLI.environment,
            now: { clock.now.timeIntervalSince1970 }
        )
        let sleepDefaults = isolatedDefaults()
        let sleepSetup = JackinSettings(defaults: sleepDefaults)
        try sleepSetup.commitBinaryPath(sleepCLI.binaryURL.path)
        try sleepSetup.commitConfigDirectory(sleepCLI.configDir.path)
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

        await sleepContainer.refreshNow()
        let initialRefreshAt = try XCTUnwrap(sleepContainer.dataStore.lastRefreshAt)
        let savedAccount = try XCTUnwrap(sleepContainer.accounts.first)
        XCTAssertEqual(sleepContainer.dataStore.snapshots[savedAccount.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 55, limit: 100, format: .percent))

        try sleepCLI.setSleepOnRefresh(true)
        let pendingRefresh = Task { await sleepContainer.refreshNow() }
        try await waitUntil {
            FileManager.default.fileExists(atPath: sleepCLI.refreshStartedMarker.path)
                && sleepContainer.isRefreshingNow
        }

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

        let missingClock = ManualTimerClock(baseNow)
        let missingCLI = try makeCLI(
            installScript: false,
            readStdout: Self.overviewJSON(used: 30),
            refreshStdout: Self.overviewJSON(used: 30)
        )
        let missingSource = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: missingCLI.environment,
            now: { missingClock.now.timeIntervalSince1970 }
        )
        let missingContainer = AppContainer(
            source: missingSource,
            detailsSource: missingSource,
            connection: missingSource,
            defaults: isolatedDefaults(),
            now: { missingClock.now },
            sleep: { duration in try await missingClock.sleep(for: duration) }
        )
        missingContainer.startRefreshing()
        try await waitUntil { missingContainer.connectionState == .notInstalled && missingClock.waiterCount == 1 }

        try missingCLI.installBinary()
        missingClock.advance(by: 29)
        await Task.yield()
        XCTAssertEqual(missingContainer.connectionState, .notInstalled)
        XCTAssertTrue(missingContainer.accounts.isEmpty)

        missingClock.advance(by: 1)
        try await waitUntil { missingContainer.connectionState == .ready && !missingContainer.accounts.isEmpty }
        let recoveredMissingAccount = try XCTUnwrap(missingContainer.accounts.first)
        XCTAssertEqual(missingContainer.dataStore.snapshots[recoveredMissingAccount.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 30, limit: 100, format: .percent))

        let failingClock = ManualTimerClock(baseNow)
        let failingCLI = try makeCLI(
            installScript: true,
            readStdout: Self.overviewJSON(used: 30),
            refreshStdout: Self.overviewJSON(used: 30)
        )
        try failingCLI.setFailure("temporary outage")
        let failingSource = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: failingCLI.environment,
            now: { failingClock.now.timeIntervalSince1970 }
        )
        let failingContainer = AppContainer(
            source: failingSource,
            detailsSource: failingSource,
            connection: failingSource,
            defaults: isolatedDefaults(),
            now: { failingClock.now },
            sleep: { duration in try await failingClock.sleep(for: duration) }
        )
        failingContainer.startRefreshing()
        try await waitUntil {
            failingContainer.connectionState == .failing(message: "temporary outage") && failingClock.waiterCount == 1
        }

        try failingCLI.clearFailure()
        failingClock.advance(by: 29)
        await Task.yield()
        XCTAssertEqual(failingContainer.connectionState, .failing(message: "temporary outage"))
        XCTAssertTrue(failingContainer.accounts.isEmpty)

        failingClock.advance(by: 1)
        try await waitUntil { failingContainer.connectionState == .ready && !failingContainer.accounts.isEmpty }
        let recoveredFailingAccount = try XCTUnwrap(failingContainer.accounts.first)
        XCTAssertEqual(failingContainer.dataStore.snapshots[recoveredFailingAccount.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 30, limit: 100, format: .percent))

        let mismatchClock = ManualTimerClock(baseNow)
        let mismatchPayload = #"{"schema":2,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#
        let mismatchCLI = try makeCLI(
            installScript: true,
            readStdout: mismatchPayload,
            refreshStdout: mismatchPayload
        )
        let mismatchSource = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: mismatchCLI.environment,
            now: { mismatchClock.now.timeIntervalSince1970 }
        )
        let mismatchContainer = AppContainer(
            source: mismatchSource,
            detailsSource: mismatchSource,
            connection: mismatchSource,
            defaults: isolatedDefaults(),
            now: { mismatchClock.now },
            sleep: { duration in try await mismatchClock.sleep(for: duration) }
        )
        mismatchContainer.startRefreshing()
        try await waitUntil {
            mismatchContainer.connectionState == .schemaMismatch(found: 2, expected: 3) && mismatchClock.waiterCount == 1
        }
        try mismatchCLI.writeReadStdout(Self.overviewJSON(used: 10))
        try mismatchCLI.writeRefreshStdout(Self.overviewJSON(used: 10))
        mismatchClock.advance(by: 30)
        await Task.yield()
        try await Task.sleep(for: .milliseconds(20))
        XCTAssertEqual(mismatchContainer.connectionState, .schemaMismatch(found: 2, expected: 3))

        let noUsageClock = ManualTimerClock(baseNow)
        let noUsagePayload = Self.noUsageJSON()
        let noUsageCLI = try makeCLI(
            installScript: true,
            readStdout: noUsagePayload,
            refreshStdout: noUsagePayload
        )
        let noUsageSource = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: noUsageCLI.environment,
            now: { noUsageClock.now.timeIntervalSince1970 }
        )
        let noUsageContainer = AppContainer(
            source: noUsageSource,
            detailsSource: noUsageSource,
            connection: noUsageSource,
            defaults: isolatedDefaults(),
            now: { noUsageClock.now },
            sleep: { duration in try await noUsageClock.sleep(for: duration) }
        )
        noUsageContainer.startRefreshing()
        try await waitUntil { noUsageContainer.connectionState == .noUsageYet && noUsageClock.waiterCount == 1 }
        try noUsageCLI.writeReadStdout(Self.overviewJSON(used: 10))
        try noUsageCLI.writeRefreshStdout(Self.overviewJSON(used: 10))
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
        let upToDateSummary = JackinRefreshSummary(total: 2, refreshed: 0, skipped: 2, failed: 0, hubsFailed: 0)
        let cli = try makeCLI(
            installScript: true,
            readStdout: Self.overviewJSON(used: 20),
            refreshStdout: Self.overviewJSON(used: 20, summary: upToDateSummary)
        )
        let source = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: cli.environment,
            now: { clock.now.timeIntervalSince1970 }
        )

        let setup = JackinSettings(defaults: defaults)
        try setup.commitBinaryPath(cli.binaryURL.path)
        try setup.commitConfigDirectory(cli.configDir.path)
        let container = AppContainer(
            source: source,
            detailsSource: source,
            connection: source,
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
            try cli.writeRefreshStdout(Self.overviewJSON(used: 20, summary: summary))
            await container.refreshNow()
            XCTAssertNil(container.popover.upToDateNotice.id)
        }

        container.popover.upToDateNotice.clear()
        try cli.writeRefreshStdout(Self.overviewJSON(used: 20, summary: upToDateSummary))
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
        let payload = Self.overviewJSON(used: 30, fetchedAt: 1_800_000_000)
        let cli = try makeCLI(installScript: true, readStdout: payload, refreshStdout: payload)
        let source = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: cli.environment,
            now: { clock.now.timeIntervalSince1970 }
        )

        let mergeDefaults = isolatedDefaults()
        let mergeSetup = JackinSettings(defaults: mergeDefaults)
        try mergeSetup.commitBinaryPath(cli.binaryURL.path)
        try mergeSetup.commitConfigDirectory(cli.configDir.path)
        let container = AppContainer(
            source: source,
            detailsSource: source,
            connection: source,
            defaults: mergeDefaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { container.connectionState == .ready && clock.waiterCount == 1 }
        let account = try XCTUnwrap(container.accounts.first)
        let cachedSnap = try XCTUnwrap(container.dataStore.snapshots[account.cardID])

        try cli.setFailure("transient error")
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

        try cli.clearFailure()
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
        let cli = try makeCLI(
            installScript: true,
            readStdout: Self.overviewJSON(used: 12),
            refreshStdout: Self.overviewJSON(used: 12)
        )
        try cli.setPauseNextRead(true)
        let source = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: cli.environment,
            now: { clock.now.timeIntervalSince1970 }
        )

        let defaults = isolatedDefaults()
        let setup = JackinSettings(defaults: defaults)
        try setup.commitBinaryPath(cli.binaryURL.path)
        try setup.commitConfigDirectory(cli.configDir.path)
        let container = AppContainer(
            source: source,
            detailsSource: source,
            connection: source,
            defaults: defaults,
            now: { clock.now },
            sleep: { duration in try await clock.sleep(for: duration) }
        )
        container.startRefreshing()
        try await waitUntil { FileManager.default.fileExists(atPath: cli.readPausedMarker.path) }

        let readTask = Task { await container.readUsageNow() }
        await Task.yield()
        try cli.resumeRead()

        await readTask.value
        try await waitUntil {
            cli.refreshInvocationCount() >= 1
                && container.dataStore.lastRefreshAt == baseNow
                && clock.waiterCount == 1
        }
    }

    func testSchedulerReleasesContainerWhileSleeping() async throws {
        let baseNow = Date(timeIntervalSince1970: 1_800_000_000)
        let clock = ManualTimerClock(baseNow)
        let cli = try makeCLI(
            installScript: true,
            readStdout: Self.overviewJSON(used: 15),
            refreshStdout: Self.overviewJSON(used: 15)
        )
        weak var weakContainer: AppContainer?
        do {
            let source = ProcessUsageSource(
                systemDirectories: [],
                baseEnvironment: cli.environment,
                now: { clock.now.timeIntervalSince1970 }
            )
            let releaseDefaults = isolatedDefaults()
            let releaseSetup = JackinSettings(defaults: releaseDefaults)
            try releaseSetup.commitBinaryPath(cli.binaryURL.path)
            try releaseSetup.commitConfigDirectory(cli.configDir.path)
            let container = AppContainer(
                source: source,
                detailsSource: source,
                connection: source,
                defaults: releaseDefaults,
                now: { clock.now },
                sleep: { duration in try await clock.sleep(for: duration) }
            )
            weakContainer = container
            container.startRefreshing()
            try await waitUntil { container.connectionState == .ready && clock.waiterCount == 1 }
        }
        try await waitUntil { weakContainer == nil && clock.waiterCount == 0 }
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
            accessibilityAttribute("accessibilityValue", on: node)
                ?? accessibilityAttribute("accessibilityLabel", on: node)
                ?? accessibilityAttribute("accessibilityTitle", on: node)
        }
    }

    private func accessibilityAttribute(_ key: String, on node: NSObject) -> String? {
        guard node.responds(to: NSSelectorFromString(key)) else { return nil }
        return node.value(forKey: key) as? String
    }

    private func makeCLI(
        installScript: Bool = false,
        readStdout: String = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#,
        refreshStdout: String = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#
    ) throws -> RegressionExternalCLI {
        let cli = try RegressionExternalCLI()
        addTeardownBlock { try? FileManager.default.removeItem(at: cli.rootDir) }
        try cli.writeReadStdout(readStdout)
        try cli.writeRefreshStdout(refreshStdout)
        if installScript {
            try cli.installBinary()
        }
        return cli
    }

    private static func overviewJSON(
        used: Double,
        label: String = "primary@example.invalid",
        fetchedAt: Int = 1_800_000_000,
        summary: JackinRefreshSummary? = nil
    ) -> String {
        let summaryClause: String
        if let summary {
            summaryClause = #","summary":{"total":\#(summary.total),"refreshed":\#(summary.refreshed),"skipped":\#(summary.skipped),"failed":\#(summary.failed),"hubs_failed":\#(summary.hubsFailed)}"#
        } else {
            summaryClause = ""
        }
        return #"{"schema":3,"generated_at":\#(fetchedAt),"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"\#(label)"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":\#(fetchedAt),"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"session":{"kind":"consumption","unit":"percent","used":\#(Int(used)),"limit":100}}}}],"spend_priority":[]\#(summaryClause)}"#
    }

    private static func noUsageJSON(label: String = "primary@example.invalid") -> String {
        #"{"schema":3,"generated_at":1800000000,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"\#(label)"},"acquisition":"polled_api","freshness":"stale","stale":true,"outcome":{"state":"ok"},"usage":null}],"spend_priority":[]}"#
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

private struct RegressionExternalCLI {
    let rootDir: URL
    let homeDir: URL
    let configDir: URL
    let cacheDir: URL
    let stateDir: URL
    let binaryURL: URL
    let refreshLogURL: URL
    let refreshStartedMarker: URL
    let sleepModeMarker: URL
    let pauseNextReadMarker: URL
    let readPausedMarker: URL
    let failureFileURL: URL

    init() throws {
        rootDir = FileManager.default.temporaryDirectory.appending(path: "jackin-regression-\(UUID().uuidString)", directoryHint: .isDirectory)
        homeDir = rootDir.appending(path: "home", directoryHint: .isDirectory)
        configDir = rootDir.appending(path: "config", directoryHint: .isDirectory)
        cacheDir = rootDir.appending(path: "cache", directoryHint: .isDirectory)
        stateDir = rootDir.appending(path: "state", directoryHint: .isDirectory)
        let localBin = homeDir.appending(path: ".local/bin", directoryHint: .isDirectory)
        binaryURL = localBin.appending(path: "jackin", directoryHint: .notDirectory)
        refreshLogURL = stateDir.appending(path: "refresh.log", directoryHint: .notDirectory)
        refreshStartedMarker = stateDir.appending(path: "refresh_started", directoryHint: .notDirectory)
        sleepModeMarker = stateDir.appending(path: "sleep_mode", directoryHint: .notDirectory)
        pauseNextReadMarker = stateDir.appending(path: "pause_next_read", directoryHint: .notDirectory)
        readPausedMarker = stateDir.appending(path: "read_paused", directoryHint: .notDirectory)
        failureFileURL = stateDir.appending(path: "failure.txt", directoryHint: .notDirectory)

        try FileManager.default.createDirectory(at: rootDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: homeDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: homeDir.appending(path: ".local", directoryHint: .isDirectory), withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.createDirectory(at: cacheDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.createDirectory(at: stateDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: localBin, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
    }

    var environment: [String: String] {
        [
            "HOME": homeDir.path,
            "PATH": "/usr/bin:/bin",
            "SHELL": "/nonexistent",
            "XDG_CONFIG_HOME": configDir.path,
            "XDG_CACHE_HOME": cacheDir.path,
        ]
    }

    func writeReadStdout(_ json: String) throws {
        try Data(json.utf8).write(to: stateDir.appending(path: "read.stdout"))
    }

    func writeRefreshStdout(_ json: String) throws {
        try Data(json.utf8).write(to: stateDir.appending(path: "refresh.stdout"))
    }

    func setFailure(_ message: String) throws {
        try Data(message.utf8).write(to: failureFileURL)
    }

    func clearFailure() throws {
        if FileManager.default.fileExists(atPath: failureFileURL.path) {
            try FileManager.default.removeItem(at: failureFileURL)
        }
    }

    func setSleepOnRefresh(_ enabled: Bool) throws {
        if enabled {
            FileManager.default.createFile(atPath: sleepModeMarker.path, contents: nil)
        } else if FileManager.default.fileExists(atPath: sleepModeMarker.path) {
            try FileManager.default.removeItem(at: sleepModeMarker)
        }
    }

    func setPauseNextRead(_ enabled: Bool) throws {
        if enabled {
            FileManager.default.createFile(atPath: pauseNextReadMarker.path, contents: nil)
        } else if FileManager.default.fileExists(atPath: pauseNextReadMarker.path) {
            try FileManager.default.removeItem(at: pauseNextReadMarker)
        }
    }

    func resumeRead() throws {
        if FileManager.default.fileExists(atPath: readPausedMarker.path) {
            try FileManager.default.removeItem(at: readPausedMarker)
        }
    }

    func refreshInvocationCount() -> Int {
        guard let text = try? String(contentsOf: refreshLogURL, encoding: .utf8) else { return 0 }
        return text.split(whereSeparator: \.isNewline).count
    }

    func installBinary() throws {
        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "refresh" ] && [ "$3" = "--json" ]; then
          echo "refresh" >> "\(refreshLogURL.path)"
          if [ -f "\(sleepModeMarker.path)" ]; then
            touch "\(refreshStartedMarker.path)"
            exec sleep 30
          fi
          if [ -f "\(failureFileURL.path)" ]; then
            cat "\(failureFileURL.path)" >&2
            exit 1
          fi
          cat "\(stateDir.appending(path: "refresh.stdout").path)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
          if [ -f "\(pauseNextReadMarker.path)" ]; then
            rm -f "\(pauseNextReadMarker.path)"
            touch "\(readPausedMarker.path)"
            while [ -f "\(readPausedMarker.path)" ]; do
              sleep 0.02
            done
          fi
          if [ -f "\(failureFileURL.path)" ]; then
            cat "\(failureFileURL.path)" >&2
            exit 1
          fi
          cat "\(stateDir.appending(path: "read.stdout").path)"
          exit 0
        fi
        exit 2
        """
        try Data(script.utf8).write(to: binaryURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: binaryURL.path)
    }
}
