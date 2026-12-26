// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class QuotaNotificationEvaluatorTests: XCTestCase {
    private let day: TimeInterval = 24 * 60 * 60
    private let start = Date(timeIntervalSince1970: 1_700_000_000)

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
        XCTAssertTrue(posts.contains { $0.subtitle == "Grok Session" })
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

    private let spendNow = SpendFirstFixture.generatedAt
    private var spendLead: TimeInterval { day }
    private var rankOne: SpendFirstRow { SpendFirstFixture.rows[0] }
    private let spendAccount = UUID()

    private func spendRow(
        rank: Int = 1, deadlineIn seconds: TimeInterval, account: UUID? = nil, label: String = "user6@example.com",
        spendable: String = "Weekly 45% used"
    ) -> SpendFirstRow {
        SpendFirstRow(
            rank: rank, parallelCount: 1, account: account ?? spendAccount, providerName: "Claude", accountLabel: label, spendable: spendable,
            deadline: "in 15h 28m · 23:59", deadlineAt: spendNow.addingTimeInterval(seconds), run: "now", recommendation: "1. Burn weekly first"
        )
    }

    private func spend(_ rows: SpendFirstRow..., at now: Date? = nil, isOn: Bool = true, lead: TimeInterval? = nil) async {
        await evaluator.evaluateSpend({ SpendFirst(rows) }, lead: lead ?? spendLead, isOn: isOn, now: now ?? spendNow)
    }

    func testASpendEntryAlreadyInsideTheWindowIsSilentAtLaunch() async {
        await spend(spendRow(deadlineIn: 3600))
        await spend(spendRow(deadlineIn: 3600))
        XCTAssertTrue(posts.isEmpty)
    }

    func testSpendAlertFiresWhenTheDeadlineEntersTheLeadWindow() async {
        let row = spendRow(deadlineIn: 90_000)
        await spend(row)
        XCTAssertTrue(posts.isEmpty)

        await spend(row, at: row.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.count, 1)
        XCTAssertEqual(posts.first?.idPrefix, "spend.\(row.account.uuidString)")
        XCTAssertEqual(posts.first?.title, "Use It or Lose It")
        XCTAssertEqual(posts.first?.subtitle, "Claude user6@example.com")
        XCTAssertEqual(posts.first?.body, "Weekly 45% used · in 15h 28m · 23:59")
    }

    func testADeadlineFromAnAnnouncedResetIsCalledExpectedAlsoWithHiddenNames() async {
        var row = spendRow(deadlineIn: 90_000)
        row.isExpected = true
        let hidden = SpendFirst([row]).concealing(AccountConcealment.accounts.scrubber(labels: [row.accountLabel]))
        await spend(row)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.map(\.body), ["Weekly 45% used · expected in 15h 28m · 23:59"])
        XCTAssertEqual(hidden.rows.map(\.deadlineText), ["expected in 15h 28m · 23:59"])
    }

    func testPrivacyModeKeepsEveryAccountLabelOutOfTheSpendNotification() async {
        let tail = "in 15h 28m · 23:59"
        for (label, spendable, body) in [
            ("user6@example.com", "200 USD · user6@example.com · user6", "200 USD · ••• · ••• · \(tail)"),
            ("Work", "200 USD · Work", "200 USD · ••• · \(tail)"),
            ("work", "Weekly 10% used · network · WORK", "Weekly 10% used · network · ••• · \(tail)"),
            ("1", "Weekly 10% used · 1", "Weekly 10% used · ••• · \(tail)"),
            ("me@x.com", "Time left · me@x.com", "Time left · ••• · \(tail)"),
            ("Work", "failed for müller@x.com", "failed for ••• · \(tail)"),
        ] {
            posts.removeAll()
            let evaluator = QuotaNotificationEvaluator { [unowned self] idPrefix, compose in
                guard let text = compose() else { return false }
                self.posts.append((idPrefix, text.title, text.subtitle, text.body))
                return true
            }
            let row = spendRow(deadlineIn: 90_000, label: label, spendable: spendable)
            let scrubber = AccountConcealment.accounts.scrubber(labels: [label])
            await evaluator.evaluateSpend({ SpendFirst([row]).concealing(scrubber) }, lead: spendLead, isOn: true, now: spendNow)
            await evaluator.evaluateSpend(
                { SpendFirst([row]).concealing(scrubber) }, lead: spendLead, isOn: true, now: row.deadlineAt.addingTimeInterval(-day)
            )
            XCTAssertEqual(posts.count, 1, label)
            XCTAssertEqual(posts.first?.subtitle, "Claude", label)
            XCTAssertEqual(posts.first?.body, body, label)
        }
    }

    func testTheSpendBoundaryIsInclusive() async {
        let row = spendRow(deadlineIn: 200_000)
        await spend(row)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-day - 1))
        XCTAssertTrue(posts.isEmpty)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.count, 1)
    }

    func testTheAlertFollowsTheItemsOwnDeadlineAndNotItsRank() async {
        let monthly = spendRow(rank: 1, deadlineIn: 96 * 3600, account: UUID(), spendable: "Monthly 0% used")
        let weekly = spendRow(rank: 2, deadlineIn: 26 * 3600, account: UUID(), spendable: "Weekly 90% used")
        await spend(monthly, weekly)
        XCTAssertTrue(posts.isEmpty)

        await spend(monthly, weekly, at: weekly.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.map(\.idPrefix), ["spend.\(weekly.account.uuidString)"])
        XCTAssertEqual(posts.first?.body, "Weekly 90% used · in 15h 28m · 23:59")

        await spend(monthly, weekly, at: weekly.deadlineAt.addingTimeInterval(-3600))
        XCTAssertEqual(posts.count, 1, "an item notifies once at its boundary")
    }

    func testAnItemWithNoDeadlineInsideTheLeadNeverFiresWhateverItsRank() async {
        let first = spendRow(rank: 1, deadlineIn: 96 * 3600, account: UUID())
        let second = spendRow(rank: 2, deadlineIn: 200_000, account: UUID())
        await spend(first, second)
        await spend(first, second, at: spendNow.addingTimeInterval(3600))
        XCTAssertTrue(posts.isEmpty)
    }

    func testEveryItemWhoseDeadlineEntersTheLeadFiresOnceEvenBehindARankOneRow() async {
        let first = spendRow(rank: 1, deadlineIn: 200_000, account: UUID())
        let second = spendRow(rank: 2, deadlineIn: 200_000, account: UUID())
        await spend(first, second)
        await spend(first, second, at: first.deadlineAt.addingTimeInterval(-3600))
        XCTAssertEqual(
            Set(posts.map(\.idPrefix)),
            ["spend.\(first.account.uuidString)", "spend.\(second.account.uuidString)"]
        )
        XCTAssertEqual(posts.count, 2)
    }

    func testASpendWindowFiresOnceAndAgainForANewDeadline() async {
        let account = UUID()
        let row = spendRow(deadlineIn: 200_000, account: account)
        await spend(row)
        let inside = row.deadlineAt.addingTimeInterval(-3600)
        await spend(row, at: inside)
        await spend(row, at: inside.addingTimeInterval(60))
        XCTAssertEqual(posts.count, 1)

        let next = spendRow(deadlineIn: 200_000 + 7 * day, account: account)
        await spend(next, at: inside.addingTimeInterval(120))
        XCTAssertEqual(posts.count, 1, "outside the window")
        await spend(next, at: next.deadlineAt.addingTimeInterval(-3600))
        XCTAssertEqual(posts.count, 2)
    }

    func testASwitchedOffSpendAlertIsNotConsumed() async {
        let row = spendRow(deadlineIn: 200_000)
        await spend(row)
        let inside = row.deadlineAt.addingTimeInterval(-3600)
        await spend(row, at: inside, isOn: false)
        XCTAssertTrue(posts.isEmpty)
        await spend(row, at: inside, isOn: true)
        XCTAssertEqual(posts.count, 1)
    }

    func testAnUndeliveredSpendAlertRetriesNextPass() async {
        let row = spendRow(deadlineIn: 200_000)
        await spend(row)
        delivers = false
        let inside = row.deadlineAt.addingTimeInterval(-3600)
        await spend(row, at: inside)
        await spend(row, at: inside)
        XCTAssertEqual(posts.count, 2)
        delivers = true
        await spend(row, at: inside)
        await spend(row, at: inside)
        XCTAssertEqual(posts.count, 3)
    }

    func testASpareStepsDeadlineInsideTheStepsNeverSetsTheAlert() async {
        let spare = SpendFirstRow.Step(
            spendable: "1 ready session reset", deadline: "in 2h · 23:37", deadlineAt: spendNow.addingTimeInterval(7200),
            recommendation: "2. Spare reset; claim only at cap, before Today 23:37"
        )
        var row = spendRow(deadlineIn: 5 * 86_400, spendable: "Weekly 20% used")
        row.steps = [spare]
        await spend(row)
        await spend(row, at: spendNow.addingTimeInterval(3600))
        XCTAssertTrue(posts.isEmpty, "a spare reset's deadline is not a spend deadline")

        await spend(row, at: row.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.count, 1)
        XCTAssertEqual(posts.first?.body, "Weekly 20% used · in 15h 28m · 23:59")
    }

    func testAMandatoryClaimDeadlineEarlierThanTheBurnSetsTheAlert() async {
        var row = spendRow(deadlineIn: 2 * 86_400, spendable: "Weekly 20% used")
        row.steps = [
            SpendFirstRow.Step(
                spendable: "Weekly 20% used", deadline: "in 5d 0h", deadlineAt: spendNow.addingTimeInterval(5 * 86_400),
                recommendation: "1. Burn weekly to the cap"
            ),
            SpendFirstRow.Step(
                spendable: "1 ready weekly reset", deadline: "in 2d 0h", deadlineAt: row.deadlineAt,
                recommendation: "2. Claim by Fri 12:00, then burn again (~24h)"
            ),
        ]
        await spend(row)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-day - 1))
        XCTAssertTrue(posts.isEmpty)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.count, 1)
    }

    func testARowOfSpareResetsOnlyNeverAlerts() async {
        var row = spendRow(deadlineIn: 200_000, spendable: "1 ready session reset")
        row.spare = true
        await spend(row)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-3600))
        XCTAssertTrue(posts.isEmpty)
    }

    func testAnItemAbsentForOnePassDoesNotFireAgainOnReturn() async {
        let row = spendRow(deadlineIn: 200_000, account: UUID())
        let other = spendRow(deadlineIn: 400_000, account: UUID())
        await spend(row, other)
        let inside = row.deadlineAt.addingTimeInterval(-3600)
        await spend(row, other, at: inside)
        XCTAssertEqual(posts.count, 1)
        await spend(other, at: inside.addingTimeInterval(60))
        await spend(row, other, at: inside.addingTimeInterval(120))
        XCTAssertEqual(posts.count, 1)
    }

    func testAPastSpendDeadlineNeverFires() async {
        let row = spendRow(deadlineIn: 200_000)
        await spend(row)
        await spend(row, at: row.deadlineAt.addingTimeInterval(1))
        XCTAssertTrue(posts.isEmpty)
    }

    func testTheSpendLeadFollowsTheSetting() async {
        let row = spendRow(deadlineIn: 13 * 3600)
        await spend(row, lead: 6 * 3600)
        await spend(row, lead: 6 * 3600)
        XCTAssertTrue(posts.isEmpty)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-5 * 3600), lead: 6 * 3600)
        XCTAssertEqual(posts.count, 1)
    }

    func testASpendAlertReadsPrivacyModeWhenItIsPostedNotWhenThePassStarted() async {
        let row = spendRow(deadlineIn: 90_000, label: "Work", spendable: "200 USD · Work")
        var concealment = AccountConcealment.off
        func current() -> SpendFirst { SpendFirst([row]).concealing(concealment.scrubber(labels: [])) }
        await evaluator.evaluateSpend(current, lead: spendLead, isOn: true, now: spendNow)
        beforeCompose = { concealment = .accounts }
        await evaluator.evaluateSpend(current, lead: spendLead, isOn: true, now: row.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.map(\.subtitle), ["Claude"])
        XCTAssertEqual(posts.map(\.body), ["200 USD · \(AccountConcealment.mask) · in 15h 28m · 23:59"])
    }

    func testAnEmptyFirstPassDoesNotConsumeTheLaunchBaseline() async {
        await evaluator.evaluateSpend({ .empty }, lead: spendLead, isOn: true, now: spendNow)
        await spend(spendRow(deadlineIn: 3600))
        await spend(spendRow(deadlineIn: 3600))
        XCTAssertTrue(posts.isEmpty, "the first entries seen prime silently")
    }

    func testTheSpendLeadDefaultsToADayAndSurvivesARelaunch() {
        let defaults = isolatedDefaults()
        let store = WidgetDataStore.forTesting([], defaults: defaults)
        XCTAssertEqual(store.spendLead, day)
        store.spendLeadHours = 6
        XCTAssertEqual(WidgetDataStore.forTesting([], defaults: defaults).spendLead, 6 * 3600)
    }

    func testTheFixtureLeadRowFiresAtTheDefaultThreshold() async {
        let row = rankOne
        XCTAssertEqual(row.deadlineAt.timeIntervalSince(spendNow), 50_247)
        await spend(row, at: row.deadlineAt.addingTimeInterval(-2 * day))
        await spend(row, at: row.deadlineAt.addingTimeInterval(-day))
        XCTAssertEqual(posts.count, 1)
        XCTAssertEqual(posts.first?.subtitle, "Claude user6@example.com")
        XCTAssertEqual(posts.first?.body, "Weekly 53% used · in 13h 57m · 23:59")
    }
}
