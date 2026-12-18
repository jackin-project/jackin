// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class PriorityBoardTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_800_000_000)
    private let hour: TimeInterval = 3600
    private let day: TimeInterval = 24 * 3600
    private var week: TimeInterval { 7 * day }

    private let chatGPT = Provider(id: "codex@1", kind: .codex, accountLabel: "ChatGPT")
    private let personal = Provider(id: "claude@1", kind: .claude, accountLabel: "Personal")
    private let work = Provider(id: "claude@2", kind: .claude, accountLabel: "Work")

    private func paced(_ title: String, used: Double, left: TimeInterval, period: TimeInterval? = nil) -> WidgetData {
        var data = WidgetData(title: title, kind: .percent, used: used, limit: 100)
        data.resetsAt = now.addingTimeInterval(left)
        data.periodDurationMs = Int((period ?? week) * 1000)
        return data
    }

    private func unpaced(_ title: String, used: Double, limit: Double = 100) -> WidgetData {
        WidgetData(title: title, kind: .dollars, used: used, limit: limit)
    }

    private func board(_ accounts: DashboardAccount...) -> PriorityBoard {
        PriorityBoard.make(accounts: accounts, now: now)
    }

    func testALimitIsListedAt30PercentLeftHoweverSlowOrFastItIsBurning() {
        let result = board(
            DashboardAccount(personal,
                    paced("At 30%, Nearly Reset", used: 70, left: hour),
                    paced("At 30%, Fresh", used: 70, left: 6.9 * day),
                    paced("More Than 30%, Burning Fast", used: 69, left: 6.9 * day))
        )

        XCTAssertEqual(Set(result.attention.map(\.id)), ["claude@1.At 30%, Nearly Reset", "claude@1.At 30%, Fresh"])
    }

    func testTheClockNeverChangesWhatIsListed() {
        let accounts = [DashboardAccount(personal, paced("Weekly", used: 75, left: 4 * day), paced("Fable", used: 40, left: 4 * day))]
        for later in [0, hour, day, 3 * day] {
            let result = PriorityBoard.make(accounts: accounts, now: now.addingTimeInterval(later))
            XCTAssertEqual(result.attention.map(\.id), ["claude@1.Weekly"], "\(later) seconds later")
        }
    }

    func testOrangeAt30PercentLeftAndRedAtATenthLeft() {
        func severity(_ used: Double) -> WidgetData.MeterSeverity? {
            board(DashboardAccount(personal, unpaced("Credits", used: used))).attention.first?.reason.severity
        }
        XCTAssertNil(severity(69))
        XCTAssertEqual(severity(70), .warning)
        XCTAssertEqual(severity(89), .warning)
        XCTAssertEqual(severity(90), .critical)
    }

    func testTheSoonestToRunOutComesFirstWhateverIsLeft() {
        let result = board(DashboardAccount(personal,
                                   paced("Weekly", used: 75, left: 3.5 * day),
                                   paced("Session", used: 75, left: 2.5 * hour, period: 5 * hour),
                                   unpaced("Extra Usage", used: 95)))

        XCTAssertEqual(result.attention.map(\.id), ["claude@1.Session", "claude@1.Weekly", "claude@1.Extra Usage"],
                       "a limit with no pace to tell by follows the ones that have one")
    }

    func testEqualRanksKeepTheSavedOrder() {
        let limit = paced("Weekly", used: 75, left: 3.5 * day)
        XCTAssertEqual(board(DashboardAccount(personal, limit), DashboardAccount(work, limit)).attention.map(\.id), ["claude@1.Weekly", "claude@2.Weekly"])
        XCTAssertEqual(board(DashboardAccount(work, limit), DashboardAccount(personal, limit)).attention.map(\.id), ["claude@2.Weekly", "claude@1.Weekly"])

        let level = unpaced("Credits", used: 80)
        XCTAssertEqual(board(DashboardAccount(work, level), DashboardAccount(personal, level)).attention.map(\.id), ["claude@2.Credits", "claude@1.Credits"])
    }

    func testLimitsWithNoPaceFollowThePacedOnesLeastLeftFirst() {
        let result = board(
            DashboardAccount(personal, unpaced("Warning", used: 80), unpaced("Critical", used: 95), unpaced("Fine", used: 40)),
            DashboardAccount(work, unpaced("Warned More", used: 170, limit: 200), paced("Paced", used: 75, left: 3.5 * day))
        )

        XCTAssertEqual(result.attention.map(\.id), ["claude@2.Paced", "claude@1.Critical", "claude@2.Warned More", "claude@1.Warning"])
        XCTAssertEqual(result.attention.map(\.reason.severity), [.warning, .critical, .warning, .warning])
    }

    func testTheLevelOrderIgnoresTheUsedOrLeftSetting() {
        var most = unpaced("Most", used: 95)
        var least = unpaced("Least", used: 80)
        most.displayMode = .remaining
        least.displayMode = .remaining
        XCTAssertEqual(board(DashboardAccount(personal, least, most)).attention.map(\.id), ["claude@1.Most", "claude@1.Least"])
    }

    func testUsedUpLimitsSortBySoonestResetWithNoResetLastAndNeverNeedAttention() {
        let result = board(
            DashboardAccount(personal, unpaced("No Reset", used: 100), paced("Later", used: 100, left: 2 * day)),
            DashboardAccount(work, paced("Sooner", used: 100, left: 3 * hour), paced("Running Out", used: 75, left: 3.5 * day))
        )

        XCTAssertEqual(result.usedUp.map(\.id), ["claude@2.Sooner", "claude@1.Later", "claude@1.No Reset"])
        XCTAssertEqual(result.attention.map(\.id), ["claude@2.Running Out"])
        XCTAssertEqual(result.usedUp[1].reason, .usedUp(resetsAt: now.addingTimeInterval(2 * day)))
    }

    func testHealthyQuietUnreportedAndUnboundedLinesAreNotListed() {
        var unreported = paced("Unreported", used: 60, left: 3.5 * day)
        unreported.hasData = false
        var balance = WidgetData(title: "Balance", kind: .dollars, used: 0, limit: nil)
        balance.values = [MetricValue(number: 12, kind: .dollars, label: nil)]

        let result = board(DashboardAccount(personal, paced("Healthy", used: 20, left: 3.5 * day), unpaced("Quiet", used: 10), unreported, balance))

        XCTAssertTrue(result.attention.isEmpty)
        XCTAssertTrue(result.usedUp.isEmpty)
    }

    private func realLine(_ kind: ProviderKind, _ key: String, values: [MetricValue], expiries: [Date] = []) -> DashboardLine {
        let descriptor = realDescriptor(kind, key)
        var data = descriptor.sample
        data.values = values
        data.expiriesAt = expiries
        data.limit = nil
        return DashboardLine(descriptor: descriptor, data: data)
    }

    private func realDescriptor(_ kind: ProviderKind, _ key: String) -> WidgetDescriptor {
        let provider = Account(kind: kind, label: kind.displayName).provider
        switch key {
        case "credits" where kind == .codex:
            return provider.metric("credits", "Extra Usage", metricLabel: "Credits",
                                   export: .init("credits", kind: .balance, unit: "credits", source: .value(kind: .count, label: "credits")))
        case "credits":
            return provider.metric("credits", "Credits", valueWord: "left",
                                   export: .init("credits", kind: .balance, unit: "usd", source: .value(kind: .dollars)))
        case "balance":
            return provider.metric("balance", "Balance",
                                   export: .init("balance", kind: .balance, unit: "usd", source: .value(kind: .dollars)))
        case "today": return provider.metric("today", "Today")
        case "last30": return provider.history("last30", .window(.lastDays(30), .spend, then: .tokens))
        case "extra": return provider.metric("extra", "Extra Usage", kind: .count)
        default: return provider.rateLimitResets
        }
    }

    private func zero(_ kind: MetricKind, label: String? = nil) -> MetricValue {
        MetricValue(number: 0, kind: kind, englishLabel: label)
    }

    func testAnOpenBalanceAtZeroIsUsedUpAndShowsItsAmountInsteadOfATime() throws {
        let grok = realLine(.grok, "credits", values: [zero(.dollars)])
        let codex = realLine(.codex, "credits", values: [zero(.dollars), zero(.count, label: "credits")])
        let result = PriorityBoard.make(accounts: [
            DashboardAccount(provider: personal, lines: [grok]),
            DashboardAccount(provider: chatGPT, lines: [codex]),
        ], now: now)

        XCTAssertTrue(result.attention.isEmpty, "a balance has no pace or limit to run toward")
        XCTAssertEqual(result.usedUp.map(\.id), [grok.id, codex.id])
        XCTAssertEqual(result.usedUp.map { $0.usedUpNote(now: now) }, ["$0 left", "$0"])
        XCTAssertEqual(result.usedUp.map(\.reason.severity), [.critical, .critical])
        XCTAssertEqual(result.summary, .listed)
    }

    func testAnEmptyBalanceRanksAfterEveryLimitWithAReset() throws {
        let balance = realLine(.openrouter, "balance", values: [zero(.dollars)])
        let result = PriorityBoard.make(accounts: [
            DashboardAccount(provider: personal, lines: [balance]),
            DashboardAccount(work, paced("Later", used: 100, left: 20 * day), paced("Sooner", used: 100, left: hour)),
        ], now: now)

        XCTAssertEqual(result.usedUp.map(\.id), ["claude@2.Sooner", "claude@2.Later", balance.id])
    }

    func testOnlyActionableReadingsCanBeCopiedFromPriority() {
        let healthy = DashboardAccount(work, paced("Weekly", used: 10, left: day))
        XCTAssertFalse(PriorityBoard.make(accounts: [healthy], now: now).hasRows)
        let low = DashboardAccount(personal, unpaced("Session", used: 99))
        let result = PriorityBoard.make(accounts: [healthy, low], now: now)
        XCTAssertEqual(result.attention.map(\.id), ["claude@1.Session"])
        XCTAssertTrue(result.hasRows)
    }

    func testABalanceWithAnythingLeftIsNotListed() throws {
        let cents = realLine(.grok, "credits", values: [MetricValue(number: 0.01, kind: .dollars)])
        let credits = realLine(.codex, "credits", values: [MetricValue(number: 0.04, kind: .dollars), MetricValue(number: 1, kind: .count, label: "credits")])
        let result = PriorityBoard.make(accounts: [DashboardAccount(provider: personal, lines: [cents, credits])], now: now)

        XCTAssertTrue(result.attention.isEmpty)
        XCTAssertTrue(result.usedUp.isEmpty)
    }

    func testABalanceMeasuredAgainstALimitFollowsTheLimitRules() throws {
        let descriptor = realDescriptor(.grok, "credits")
        var low = unpaced("Credits", used: 90)
        low.values = [zero(.dollars)]
        let result = PriorityBoard.make(accounts: [DashboardAccount(provider: personal, lines: [DashboardLine(descriptor: descriptor, data: low)])], now: now)

        XCTAssertEqual(result.attention.map(\.reason), [.low(.critical, remaining: 0.1, runway: nil)])
        XCTAssertTrue(result.usedUp.isEmpty)
    }

    func testSpendTotalsAndLimitResetsAtZeroAreNotUsedUp() throws {
        let lines = [
            realLine(.openrouter, "today", values: [zero(.dollars)]),
            realLine(.grok, "last30", values: [zero(.dollars), zero(.count, label: "tokens")]),
            realLine(.claude, "extra", values: [zero(.count)]),
            realLine(.claude, "rateLimitResets", values: [zero(.count, label: "available")]),
            realLine(.codex, "rateLimitResets", values: [zero(.count, label: "available")], expiries: [now.addingTimeInterval(day)]),
        ]
        XCTAssertNotNil(lines.first { $0.descriptor.limitResource?.kind == .balance }, "Limit Resets export as a balance and still don't count")

        let result = PriorityBoard.make(accounts: [DashboardAccount(provider: personal, lines: lines)], now: now)

        XCTAssertTrue(result.usedUp.isEmpty)
        XCTAssertTrue(result.attention.isEmpty)
    }

    func testAUsedUpLimitsNoteIsTheBareTimeUntilItResets() {
        var limit = paced("Weekly", used: 100, left: 22 * hour + 10 * 60)
        var result = board(DashboardAccount(personal, limit))
        XCTAssertEqual(result.usedUp[0].usedUpNote(now: now), "22h 10m")

        limit.resetDisplayMode = .absolute
        result = board(DashboardAccount(personal, limit))
        XCTAssertEqual(result.usedUp[0].usedUpNote(now: now), Formatters.compactClock(now.addingTimeInterval(22 * hour + 10 * 60), now: now))

        limit.resetDisplayMode = .relative
        limit.resetsAt = now.addingTimeInterval(-1)
        limit.periodDurationMs = nil
        result = board(DashboardAccount(personal, limit))
        XCTAssertEqual(result.usedUp[0].usedUpNote(now: now), "soon")

        XCTAssertNil(board(DashboardAccount(personal, unpaced("Credits", used: 100))).usedUp[0].usedUpNote(now: now))
    }

    func testTheSummarySaysWhetherThereIsAnythingToReport() {
        var unreported = paced("Unreported", used: 60, left: 3.5 * day)
        unreported.hasData = false
        var balance = WidgetData(title: "Balance", kind: .dollars, used: 0, limit: nil)
        balance.values = [MetricValue(number: 12, kind: .dollars, label: nil)]

        XCTAssertEqual(board().summary, .waitingForUsage)
        XCTAssertEqual(board(DashboardAccount(personal)).summary, .waitingForUsage)
        XCTAssertEqual(board(DashboardAccount(personal, unreported, balance)).summary, .noReportedLimits)
        XCTAssertEqual(board(DashboardAccount(personal, unpaced("Quiet", used: 10))).summary, .allClear)
        XCTAssertEqual(board(DashboardAccount(personal, unpaced("Spent", used: 100))).summary, .listed)
        XCTAssertEqual(board(DashboardAccount(personal, unpaced("Warning", used: 80))).summary, .listed)
    }

    func testAReportedAccountDoesNotWaitForALimitItWillNeverHave() throws {
        let provider = Account(kind: .claude, label: "Acme").provider
        let group = ProviderMetrics(provider: provider, metrics: [provider.metric("orgSpend", "Org Spend")])
        let clock = TestClock(now)
        let store = WidgetDataStore.forTesting([], defaults: isolatedDefaults(), now: { clock.now })
        func summary() -> PriorityBoard.Summary { store.concealed.priorityBoard(in: [group], now: clock.now).summary }

        XCTAssertEqual(summary(), .waitingForUsage)
        store.snapshots[provider.id] = ProviderSnapshot(provider: provider, plan: nil, lines: [], refreshedAt: now)
        XCTAssertEqual(summary(), .noReportedLimits)
        store.snapshots[provider.id]?.lines = [.values(label: "Org Spend", values: [MetricValue(number: 25, kind: .dollars)])]
        XCTAssertEqual(summary(), .noReportedLimits)
        clock.set(now.addingTimeInterval(RefreshSetting.stalenessThreshold + 1))
        XCTAssertEqual(summary(), .noReportedLimits, "old values still waiting for their next read are not a problem")
    }

    func testFailedRefreshIsVisibleBesideOtherAlertsAndSharesWithoutAccountDetails() async throws {
        let email = "private@example.com"
        let provider = Provider(id: "claude@1", kind: .claude, accountLabel: email)
        let weekly = provider.percent("weekly", "Weekly")
        let other = work.percent("weekly", "Weekly")
        let failure = RefreshFailure("Replace the token for \(email).")
        let runtime = StubRuntime(provider: provider, descriptors: [weekly], failure: failure)
        let store = WidgetDataStore.forTesting([runtime], defaults: isolatedDefaults(), now: { self.now })
        let groups = [ProviderMetrics(provider: provider, metrics: [weekly]), ProviderMetrics(provider: work, metrics: [other])]
        _ = await store.refresh(providerID: provider.id, force: true)
        XCTAssertEqual(store.concealed.priorityBoard(in: [groups[0]], now: now).summary, .unavailable)

        store.snapshots[provider.id] = ProviderSnapshot(provider: provider, plan: nil, lines: [.percent("Weekly", 15)], refreshedAt: now)
        store.snapshots[work.id] = ProviderSnapshot(provider: work, plan: nil, lines: [.percent("Weekly", 75)], refreshedAt: now)
        let live = store.concealed.priorityBoard(in: groups, now: now)
        XCTAssertEqual(live.summary, .listed)
        XCTAssertEqual(live.attention.map(\.id), [other.id])
        XCTAssertEqual(live.needsAttention.map(\.attention.message), [failure.message])
        XCTAssertFalse(live.showsClearRow)
        let shared = store.concealed(under: .emails).priorityBoard(in: groups, now: now)
        let notice = try XCTUnwrap(shared.needsAttention.first)
        XCTAssertFalse(notice.provider.fullName.contains(email))
        XCTAssertFalse(try XCTUnwrap(notice.attention.message).contains(email))
        XCTAssertEqual(notice.attention.message, "Replace the token for \(AccountConcealment.mask).")
        let privacy = try XCTUnwrap(store.concealed(under: .accounts).priorityBoard(in: groups, now: now).needsAttention.first)
        XCTAssertEqual(
            privacy.attention.lines(now: now), ["Replace the token for \(AccountConcealment.mask)."], "Needs Attention scrubs the failure text in Privacy Mode"
        )
    }

    func testEachAccountWithoutAReadingWaitsInItsOwnRowBesideWhatHasReported() {
        let firstLaunch = board(DashboardAccount(personal), DashboardAccount(chatGPT))
        XCTAssertEqual(firstLaunch.waiting.map(\.id), [personal.id, chatGPT.id])
        XCTAssertEqual(firstLaunch.summary, .waitingForUsage)
        XCTAssertFalse(firstLaunch.showsClearRow)

        let mixed = board(DashboardAccount(personal, unpaced("Warning", used: 80)), DashboardAccount(chatGPT))
        XCTAssertEqual(mixed.attention.map(\.id), ["claude@1.Warning"])
        XCTAssertEqual(mixed.waiting.map(\.id), [chatGPT.id], "a pending account still shows while another is running out")
        let quiet = board(DashboardAccount(personal, unpaced("Quiet", used: 10)), DashboardAccount(chatGPT))
        XCTAssertEqual(quiet.waiting.map(\.id), [chatGPT.id])
        XCTAssertFalse(quiet.showsClearRow, "All Clear can't speak for an account that hasn't reported")

        let reported = board(DashboardAccount(personal, unpaced("Warning", used: 80)), DashboardAccount(chatGPT, unpaced("Quiet", used: 10)))
        XCTAssertTrue(reported.waiting.isEmpty)
        XCTAssertEqual(reported.summary, .listed)
    }

    func testAnAccountIsASkeletonOnBothTabsUntilItsFirstReadingAndAFailureIsNot() async {
        let session = personal.percent("session", "Session")
        let weekly = personal.percent("weekly", "Weekly")
        let codex = chatGPT.percent("weekly", "Weekly")
        let broken = work.percent("weekly", "Weekly")
        let failure = RefreshFailure("Replace the token.")
        let runtime = StubRuntime(provider: work, descriptors: [broken], failure: failure)
        let store = WidgetDataStore.forTesting([runtime], defaults: isolatedDefaults(), now: { self.now })
        let groups = [
            ProviderMetrics(provider: personal, metrics: [session, weekly]),
            ProviderMetrics(provider: chatGPT, metrics: [codex]),
            ProviderMetrics(provider: work, metrics: [broken]),
        ]
        _ = await store.refresh(providerID: work.id, force: true)
        func skeletons() -> [[String]] { store.concealed.accounts(in: groups).map(\.waitingMetricIDs) }

        let firstLaunch = store.concealed.priorityBoard(in: groups, now: now)
        XCTAssertEqual(firstLaunch.waiting.map(\.id), [personal.id, chatGPT.id])
        XCTAssertEqual(firstLaunch.needsAttention.map(\.provider.id), [work.id])
        XCTAssertEqual(skeletons(), [[session.id, weekly.id], [], [codex.id]], "Work shares Claude's card, ahead of ChatGPT")

        store.snapshots[personal.id] = ProviderSnapshot(provider: personal, plan: nil, lines: [.percent("Weekly", 80)], refreshedAt: now)
        let mixed = store.concealed.priorityBoard(in: groups, now: now)
        XCTAssertEqual(mixed.attention.map(\.id), [weekly.id])
        XCTAssertEqual(mixed.waiting.map(\.id), [chatGPT.id])
        XCTAssertEqual(skeletons(), [[], [], [codex.id]])

        store.snapshots[chatGPT.id] = ProviderSnapshot(provider: chatGPT, plan: nil, lines: [.percent("Weekly", 10)], refreshedAt: now)
        XCTAssertTrue(store.concealed.priorityBoard(in: groups, now: now).waiting.isEmpty)
        XCTAssertEqual(skeletons(), [[], [], []])
    }

    private func spendRow(rank: Int, deadlineIn seconds: TimeInterval, account: String, spendable: String = "Weekly 10% used") -> SpendFirstRow {
        SpendFirstRow(
            rank: rank, parallelCount: 1, account: UUID(uuidString: "00000000-0000-4000-8000-0000000000\(account)")!,
            providerName: "Claude", accountLabel: "user\(account)@example.com", spendable: spendable, deadline: "soon",
            deadlineAt: now.addingTimeInterval(seconds), run: "now", recommendation: "\(rank). Burn"
        )
    }

    func testSpendFirstIsOrderedByRankAndKeepsTheJsonOrderWithinARank() {
        let reversed = Array(SpendFirstFixture.rows.reversed())
        let ordered = SpendFirst(reversed)

        XCTAssertEqual(ordered.rows.map(\.rank), SpendFirstFixture.rows.map(\.rank).sorted())
        for rank in Set(SpendFirstFixture.rows.map(\.rank)) {
            XCTAssertEqual(
                ordered.rows.filter { $0.rank == rank }.map(\.id),
                reversed.filter { $0.rank == rank }.map(\.id),
                "rank \(rank) keeps the order jackin printed, never a re-sort by deadline"
            )
        }
        XCTAssertEqual(SpendFirst(SpendFirstFixture.rows).rows, SpendFirstFixture.rows)
    }

    func testARowWithTheBetterRankAndALaterDeadlineComesFirst() {
        let rankOne = spendRow(rank: 1, deadlineIn: 7200, account: "31")
        let rankTwo = spendRow(rank: 2, deadlineIn: 3600, account: "32")
        XCTAssertEqual(SpendFirst([rankOne, rankTwo]).rows.map(\.rank), [1, 2])
        XCTAssertEqual(SpendFirst([rankTwo, rankOne]).rows.map(\.rank), [1, 2])
    }

    func testRowsOfOneRankKeepTheirInputOrderWhateverTheirDeadlinesAndAccounts() {
        let low = spendRow(rank: 3, deadlineIn: 3600, account: "33")
        let late = spendRow(rank: 2, deadlineIn: 7200, account: "35")
        let early = spendRow(rank: 2, deadlineIn: 3600, account: "34")
        XCTAssertEqual(SpendFirst([low, late, early]).rows.map { String($0.account.uuidString.suffix(2)) }, ["35", "34", "33"])
        XCTAssertEqual(SpendFirst([low, early, late]).rows.map { String($0.account.uuidString.suffix(2)) }, ["34", "35", "33"])

        let poolB = spendRow(rank: 2, deadlineIn: 3600, account: "36", spendable: "Weekly 20% used")
        let poolBTick = spendRow(rank: 2, deadlineIn: 3600, account: "36", spendable: "Weekly 21% used")
        let poolA = spendRow(rank: 2, deadlineIn: 3600, account: "36", spendable: "Claude Weekly 10% used")
        XCTAssertEqual(SpendFirst([poolB, poolA]).rows.map(\.spendable), ["Weekly 20% used", "Claude Weekly 10% used"])
        XCTAssertEqual(SpendFirst([poolA, poolB]).rows.map(\.spendable), ["Claude Weekly 10% used", "Weekly 20% used"])
        XCTAssertNotEqual(poolA.id, poolB.id)
        XCTAssertEqual(poolB.id, poolBTick.id)
    }

    func testResetFirstRowsForDistinctPoolsHaveDistinctAndStableIds() {
        let account = UUID(uuidString: "00000000-0000-4000-8000-000000000037")!
        let deadline = now.addingTimeInterval(3600)
        func row(deadlineText: String = "soon", recommendation: String = "1. Burn", steps: [SpendFirstRow.Step]) -> SpendFirstRow {
            SpendFirstRow(
                rank: 2, parallelCount: 2, account: account, providerName: "Antigravity",
                accountLabel: "user37@example.com", spendable: "1 ready full reset", deadline: deadlineText,
                deadlineAt: deadline, run: "parallel (2)", recommendation: recommendation, steps: steps
            )
        }
        let resetStep = SpendFirstRow.Step(
            spendable: "1 ready full reset", deadline: "soon", deadlineAt: deadline, recommendation: "Redeem at cap"
        )
        let weeklyRow = row(steps: [
            resetStep,
            SpendFirstRow.Step(
                spendable: "Weekly 100% used", deadline: "later", deadlineAt: now.addingTimeInterval(7200), recommendation: "Wait"
            ),
        ])
        let claudeWeeklyRow = row(steps: [
            resetStep,
            SpendFirstRow.Step(
                spendable: "Claude Weekly 100% used", deadline: "later", deadlineAt: now.addingTimeInterval(7200), recommendation: "Wait"
            ),
        ])
        let weeklyTickedRow = row(
            deadlineText: "in 59m",
            recommendation: "2. Burn",
            steps: [
                resetStep,
                SpendFirstRow.Step(
                    spendable: "Weekly 21% used", deadline: "later", deadlineAt: now.addingTimeInterval(7200), recommendation: "Burn"
                ),
            ]
        )
        let unbackedRow = row(steps: [])
        let unbackedChangedTextRow = row(deadlineText: "in 59m", recommendation: "2. Burn", steps: [])

        XCTAssertNotEqual(weeklyRow.id, claudeWeeklyRow.id)
        XCTAssertEqual(weeklyRow.id, weeklyTickedRow.id)
        XCTAssertNotEqual(unbackedRow.id, weeklyRow.id)
        XCTAssertNotEqual(unbackedRow.id, claudeWeeklyRow.id)
        XCTAssertEqual(unbackedRow.id, unbackedChangedTextRow.id)
    }

    func testOnlyRowsWithSeveralStepsCarryThem() throws {
        let rows = SpendFirst(SpendFirstFixture.rows).rows
        let burn = try XCTUnwrap(rows.first { $0.account.uuidString.hasSuffix("19") })
        XCTAssertEqual(burn.steps.map(\.recommendation), ["1. Burn weekly first", "2. Spend 200 USD before Tue 00:00"])
        let mimo = try XCTUnwrap(rows.first { $0.account.uuidString.hasSuffix("13") })
        XCTAssertTrue(mimo.steps.isEmpty)
        XCTAssertEqual(mimo.recommendation, "Burn weekly; needs ~24h")
    }

    func testABoardWithOnlySpendFirstRowsIsListedNotAllClear() {
        let healthy = DashboardAccount(personal, unpaced("Quiet", used: 10))
        let spend = SpendFirst(SpendFirstFixture.rows)
        let listed = PriorityBoard.make(accounts: [healthy], spendFirst: spend, now: now)
        XCTAssertEqual(listed.summary, .listed)
        XCTAssertTrue(listed.hasRows)
        XCTAssertTrue(listed.showsClearRow, "nothing is running out")
        XCTAssertEqual(listed.spendFirst.rows.count, 17)
        XCTAssertEqual(PriorityBoard.make(accounts: [healthy], now: now).summary, .allClear)
        XCTAssertEqual(PriorityBoard.make(accounts: [], spendFirst: spend, now: now).summary, .listed)
    }

    func testAFailedOrStaleAccountKeepsItsLastGoodReadingsDimmed() {
        let accounts = [DashboardAccount(personal, unpaced("Credits", used: 80)), DashboardAccount(work, unpaced("Credits", used: 80))]
        let broken = AccountHealth(providerID: personal.id, outcome: .failed(message: "Sign in again.", recovery: .reconnect, retryAt: nil))
        let result = PriorityBoard.make(accounts: accounts, health: [broken], now: now)
        XCTAssertEqual(result.attention.map(\.id), ["claude@1.Credits", "claude@2.Credits"])
        XCTAssertEqual(result.attention.map(\.isDimmed), [true, false])
        XCTAssertEqual(result.needsAttention.map(\.provider.id), [personal.id])
        XCTAssertFalse(result.showsClearRow)

        let stale = AccountHealth(providerID: work.id, outcome: .ok, isStale: true)
        let dimmed = PriorityBoard.make(accounts: accounts, health: [stale], now: now)
        XCTAssertEqual(dimmed.attention.map(\.isDimmed), [false, true])
        XCTAssertTrue(dimmed.needsAttention.isEmpty)
    }

    func testAPooledReadingDimsOnlyWhenEveryAccountBehindItIsDim() {
        let weekly = paced("Weekly", used: 75, left: 3.5 * day)
        let family = DashboardAccount.unifying([DashboardAccount(personal, weekly), DashboardAccount(work, weekly)])
        func dims(_ ids: [String]) -> Bool? {
            let health = ids.map { AccountHealth(providerID: $0, outcome: .ok, isStale: true) }
            return PriorityBoard.make(accounts: [family], health: health, now: now).attention.first?.isDimmed
        }
        XCTAssertEqual(dims([personal.id]), false)
        XCTAssertEqual(dims([personal.id, work.id]), true)
    }

    func testAFailedAccountIsNotAWaitingSkeletonButAPushFeedOneStillIs() {
        let accounts = [DashboardAccount(personal), DashboardAccount(work), DashboardAccount(chatGPT)]
        let health = [
            AccountHealth(providerID: personal.id, outcome: .failed(message: "No.", recovery: .retryOrWait, retryAt: nil)),
            AccountHealth(providerID: work.id, outcome: .skipped(.pushFeedOnly, retryAt: nil)),
        ]
        let result = PriorityBoard.make(accounts: accounts, health: health, now: now)
        XCTAssertEqual(result.waiting.map(\.id), [work.id, chatGPT.id])
        XCTAssertEqual(result.needsAttention.map(\.provider.id), [personal.id])
        XCTAssertEqual(result.notes.map(\.provider.id), [work.id])
        XCTAssertEqual(result.summary, .unavailable)
    }

    func testAPushFeedAccountWithNoReadingYetStillYieldsItsNoteWhileWaitingForUsage() {
        let health = [AccountHealth(providerID: work.id, outcome: .skipped(.pushFeedOnly, retryAt: nil))]
        let result = PriorityBoard.make(accounts: [DashboardAccount(work)], health: health, now: now)
        XCTAssertEqual(result.summary, .waitingForUsage)
        XCTAssertEqual(result.waiting.map(\.id), [work.id])
        XCTAssertEqual(result.notes.map(\.provider.id), [work.id])
        XCTAssertTrue(result.needsAttention.isEmpty)
    }

    func testARolledOverWindowIsNeverListedAsLowOrUsedUp() {
        var rolled = unpaced("Credits", used: 100)
        rolled.isRolledOver = true
        var low = unpaced("Weekly", used: 95)
        low.isRolledOver = true
        let result = board(DashboardAccount(personal, rolled, low))
        XCTAssertTrue(result.attention.isEmpty)
        XCTAssertTrue(result.usedUp.isEmpty)

        low.isRolledOver = false
        XCTAssertEqual(board(DashboardAccount(personal, low)).attention.map(\.id), ["claude@1.Weekly"])
    }

    func testARolledOverReadingFadesWithAClockInsteadOfLookingUsedUp() {
        var data = unpaced("Credits", used: 100)
        XCTAssertFalse(data.dashboardRow().isRolledOver)
        data.isRolledOver = true
        let row = data.dashboardRow()
        XCTAssertTrue(row.isRolledOver)
        XCTAssertTrue(row.isFaded)
        XCTAssertEqual(WidgetData.rolledOverTooltip, "This window reset after the last read; refresh to update")
    }
}
