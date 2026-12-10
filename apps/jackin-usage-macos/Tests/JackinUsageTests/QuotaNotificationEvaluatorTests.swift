// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class QuotaNotificationEvaluatorTests: XCTestCase {
    private let day: TimeInterval = 24 * 60 * 60
    private let start = Date(timeIntervalSince1970: 1_700_000_000)
    private var reset: Date { start.addingTimeInterval(day + 3600) }

    private static let provider = Provider(id: "test", kind: .claude)

    private var posts: [(idPrefix: String, title: String, subtitle: String, body: String)] = []
    private var delivers = true
    private var on = Set(PaceMilestone.allCases)
    private var beforeCompose: () -> Void = {}
    private lazy var evaluator = QuotaNotificationEvaluator { [unowned self] idPrefix, compose in
        self.beforeCompose()
        guard let text = compose() else { return false }
        self.posts.append((idPrefix, text.title, text.subtitle, text.body))
        return self.delivers
    }

    private func limit(_ title: String, used: Double, resetsAt: Date, periodMs: Int? = MetricPeriod.weekMs) -> WidgetData {
        var data = WidgetData(title: title, kind: .percent, used: used, limit: 100)
        data.resetsAt = resetsAt
        data.periodDurationMs = periodMs
        return data
    }

    private func session(used: Double) -> WidgetData {
        limit("Session", used: used, resetsAt: start.addingTimeInterval(0.7 * day))
    }

    private func weekly(used: Double, resetsAt: Date? = nil, periodMs: Int? = MetricPeriod.weekMs) -> WidgetData {
        limit("Weekly", used: used, resetsAt: resetsAt ?? reset, periodMs: periodMs)
    }

    private func evaluate(
        _ readings: [(provider: Provider, data: WidgetData)], at now: Date? = nil, scrubber: AccountScrubber = .off
    ) async {
        await evaluate(readings, at: now) { scrubber }
    }

    private func evaluate(
        _ readings: [(provider: Provider, data: WidgetData)], at now: Date? = nil, scrubbing current: () -> AccountScrubber
    ) async {
        await evaluator.evaluate(
            readings.map { WidgetDescriptor(provider: $0.provider, key: $0.data.title, metricLabel: $0.data.title, sample: $0.data) },
            data: \.sample,
            isOn: on.contains,
            now: now ?? start,
            subtitle: { descriptor in
                let name = readings.first { $0.provider.id == descriptor.providerID }?.provider.fullName ?? descriptor.providerID
                return current().scrub("\(name) \(descriptor.sample.title)")
            }
        )
    }

    private func evaluate(_ data: WidgetData, at now: Date? = nil) async {
        await evaluate([(Self.provider, data)], at: now)
    }

    func testTwoAccountsOfOneProviderNameThemselvesInTheSubtitle() async {
        let providers = [("claude@aaaa", "Personal"), ("claude@bbbb", "Work")].map {
            Provider(id: $0.0, kind: .claude, accountLabel: $0.1)
        }
        await evaluate(providers.map { ($0, session(used: 40)) })
        XCTAssertTrue(posts.isEmpty, "more than half left should not fire")

        await evaluate(providers.map { ($0, session(used: 75)) })

        XCTAssertEqual(posts.map(\.subtitle), ["Claude · Personal Session", "Claude · Work Session"])
    }

    func testPrivacyModeScrubsEveryAccountLabelOutOfTheQuotaSubtitle() async {
        let provider = Provider(id: "claude@aaaa", kind: .claude, accountLabel: "Work")
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Work"])
        await evaluate([(provider, session(used: 40))], scrubber: scrubber)
        await evaluate([(provider, session(used: 75))], scrubber: scrubber)
        XCTAssertEqual(posts.map(\.subtitle), ["Claude · \(AccountConcealment.mask) Session"])
    }

    func testEachNotificationReadsPrivacyModeWhenItIsPostedNotWhenThePassStarted() async {
        let providers = [("claude@aaaa", "Personal"), ("claude@bbbb", "Work")].map {
            Provider(id: $0.0, kind: .claude, accountLabel: $0.1)
        }
        var concealment = AccountConcealment.off
        await evaluate(providers.map { ($0, session(used: 40)) }) { concealment.scrubber(labels: ["Personal", "Work"]) }
        beforeCompose = { concealment = .accounts }
        await evaluate(providers.map { ($0, session(used: 75)) }) { concealment.scrubber(labels: ["Personal", "Work"]) }

        XCTAssertEqual(posts.map(\.subtitle), ["Claude · \(AccountConcealment.mask) Session", "Claude · \(AccountConcealment.mask) Session"])
    }

    func testUnderThirtyPercentFiresOnce() async {
        await evaluate(session(used: 40))
        XCTAssertTrue(posts.isEmpty, "more than half left should not fire")

        await evaluate(session(used: 75))
        XCTAssertEqual(posts.count, 1)
        XCTAssertEqual(posts.first?.idPrefix, "test.healthyToClose")
        XCTAssertEqual(posts.first?.title, "Warning")
        XCTAssertEqual(posts.first?.body, "30% or less left for this window.")

        await evaluate(session(used: 75))
        XCTAssertEqual(posts.count, 1)
    }

    func testBurningFastFires() async {
        let grok = Provider(id: "test", kind: .grok)
        await evaluate([(grok, session(used: 87))])
        XCTAssertTrue(posts.isEmpty, "first launch primes the baseline without firing")

        await evaluate([(grok, session(used: 95))])
        XCTAssertTrue(posts.contains { $0.idPrefix == "test.closeToRunningOut" })
        XCTAssertTrue(posts.contains { $0.title == "Burning Fast" })
        XCTAssertEqual(PaceMilestone.burningFast.settingKey, "jackinusage.notifications.closeToRunningOut", "a saved switch keeps its key through the rename")
        XCTAssertTrue(posts.contains { $0.body == "May run out before the limit resets." })
        XCTAssertTrue(posts.contains { $0.subtitle == "Grok Build Session" })
    }

    func testAnOffTriggerDoesNotConsumeTheEdge() async {
        on = [.burningFast]
        await evaluate(session(used: 40))
        await evaluate(session(used: 75))
        XCTAssertTrue(posts.isEmpty)

        on.insert(.warning)
        await evaluate(session(used: 75))
        XCTAssertEqual(posts.map(\.idPrefix), ["test.healthyToClose"])
    }

    func testPerTriggerOffSuppressesThatMilestoneOnly() async {
        on.remove(.warning)
        await evaluate(session(used: 40))
        await evaluate(session(used: 75))
        XCTAssertFalse(posts.contains { $0.idPrefix == "test.healthyToClose" })
        await evaluate(session(used: 95))
        XCTAssertTrue(posts.contains { $0.idPrefix == "test.closeToRunningOut" })
    }

    func testOnlyEnabledHalfAlertStillFiresWhenAReadCrossesBothThresholds() async {
        on = [.warning]
        for used in [40.0, 95.0, 95.0] {
            await evaluate(WidgetData(title: "Weekly", kind: .percent, used: used, limit: 100))
        }
        XCTAssertEqual(posts.map(\.idPrefix), ["test.\(PaceMilestone.warning.rawValue)"])
    }

    func testLowRemainingFiresInUsedDisplayMode() async {
        let descriptor = Self.provider.percent("session", "Session")
        let readings = [80.0, 95].map { used in
            Result<ProviderSnapshot, RefreshFailure>.success(ProviderSnapshot(provider: Self.provider, plan: nil, lines: [
                .progress(label: "Session", used: used, limit: 100, format: .percent,
                          resetsAt: start.addingTimeInterval(0.7 * day), periodDurationMs: MetricPeriod.weekMs)
            ]))
        }
        let runtime = StubRuntime(provider: Self.provider, descriptors: [descriptor], results: readings)
        let store = WidgetDataStore.forTesting([runtime], defaults: isolatedDefaults())
        store.meterStyle = .used
        for _ in readings {
            await store.refreshAll(force: true)
            await evaluate(store.concealed.data(for: descriptor))
        }
        XCTAssertTrue(
            posts.contains { $0.idPrefix == "test.underTenPercent" },
            "Critical must fire on 10% or less remaining even when the meter displays 'used'"
        )
    }

    func testFailedDeliveryRetriesNextTick() async {
        delivers = false
        await evaluate(session(used: 40))
        await evaluate(session(used: 75))
        await evaluate(session(used: 75))
        XCTAssertEqual(posts.count, 2, "failed delivery should retry on the next tick")
    }

    func testFiresAtTwentyFourHoursWithOverHalfLeft() {
        let atLead = reset.addingTimeInterval(-day)
        XCTAssertTrue(PaceNotificationLogic.isUnusedNearReset(weekly(used: 49), now: atLead))
        XCTAssertFalse(PaceNotificationLogic.isUnusedNearReset(weekly(used: 49), now: atLead.addingTimeInterval(-1)),
                       "more than 24 hours before the reset")
        XCTAssertFalse(PaceNotificationLogic.isUnusedNearReset(weekly(used: 50), now: atLead),
                       "exactly half left is not over half")
        XCTAssertFalse(PaceNotificationLogic.isUnusedNearReset(weekly(used: 49), now: reset),
                       "the window already reset")
    }

    func testSkipsSessionAndDailyWindows() {
        let soon = reset.addingTimeInterval(-3600)
        XCTAssertFalse(PaceNotificationLogic.isUnusedNearReset(weekly(used: 10, periodMs: MetricPeriod.sessionMs), now: soon))
        XCTAssertFalse(PaceNotificationLogic.isUnusedNearReset(weekly(used: 10, periodMs: MetricPeriod.dayMs), now: soon))
        XCTAssertFalse(PaceNotificationLogic.isUnusedNearReset(weekly(used: 10, periodMs: nil), now: soon))
        XCTAssertTrue(PaceNotificationLogic.isUnusedNearReset(weekly(used: 10, periodMs: MetricPeriod.monthMs), now: soon))
    }

    func testFiresOncePerWindowAndReArmsOnTheNextWindow() async {
        on = [.useItOrLoseIt]
        await evaluate(weekly(used: 20))
        XCTAssertTrue(posts.isEmpty, "more than 24 hours before the reset")

        await evaluate(weekly(used: 20), at: reset.addingTimeInterval(-day))
        XCTAssertEqual(posts.map(\.idPrefix), ["test.useItOrLoseIt"])
        XCTAssertEqual(posts.first?.title, "Use It or Lose It")
        XCTAssertEqual(posts.first?.subtitle, "Claude Weekly")
        XCTAssertEqual(posts.first?.body, "Over 50% left, resets in under 24 hours.")

        await evaluate(weekly(used: 30), at: reset.addingTimeInterval(-3600))
        XCTAssertEqual(posts.count, 1, "once per reset window")

        let nextReset = reset.addingTimeInterval(7 * day)
        await evaluate(weekly(used: 0, resetsAt: nextReset), at: reset.addingTimeInterval(60))
        XCTAssertEqual(posts.count, 1)
        await evaluate(weekly(used: 40, resetsAt: nextReset), at: nextReset.addingTimeInterval(-3600))
        XCTAssertEqual(posts.count, 2, "a new window re-arms it")
    }

    func testColdStartInsideTheLastDayPrimesWithoutFiring() async {
        on = [.useItOrLoseIt]
        await evaluate(weekly(used: 20), at: reset.addingTimeInterval(-3600))
        await evaluate(weekly(used: 20), at: reset.addingTimeInterval(-1800))
        XCTAssertTrue(posts.isEmpty)
    }
}
