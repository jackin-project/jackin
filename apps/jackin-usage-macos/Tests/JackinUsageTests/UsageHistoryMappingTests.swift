// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class UsageHistoryMappingTests: XCTestCase {
    private let asOf = Date(timeIntervalSince1970: 1_796_866_262)
    private let utc = Calendar.utc

    private let codexRanges = HistoryInput(
        today: HistoryRangeInput(observedDays: 1),
        yesterday: HistoryRangeInput(
            observedDays: 1,
            totals: ["cacheReadTokens": 2_044_179_328, "inputTokens": 25_237_223, "outputTokens": 3_164_420, "tokens": 2_072_580_971, "turns": 35],
            byModel: ["gpt-5.6-luna": ["turns": 1], "gpt-5.6-sol": ["turns": 2], "gpt-6.1-sol": ["turns": 3], "gpt-6.2-sol": ["turns": 29]]
        ),
        last30: HistoryRangeInput(
            observedDays: 30,
            totals: ["cacheReadTokens": 38_588_384_128, "inputTokens": 772_216_333, "outputTokens": 95_760_989, "tokens": 39_456_361_450, "turns": 3512],
            byModel: [
                "gpt-5.6-luna": ["turns": 47], "gpt-5.6-sol": ["turns": 1111], "gpt-6-astra": ["turns": 11],
                "gpt-6-chat-pro": ["turns": 294], "gpt-6-luna": ["turns": 144], "gpt-6.1-sol": ["turns": 949],
                "gpt-6.1-terra": ["turns": 168], "gpt-6.2-sol": ["turns": 788],
            ]
        )
    )

    private func history(
        _ ranges: HistoryInput? = nil, activity: ActivityInput? = nil, spend: PeriodSpendInput? = nil,
        at date: Date? = nil, calendar: Calendar? = nil
    ) throws -> UsageHistory {
        try XCTUnwrap(JackinHistoryMapper.history(
            ranges: ranges, activity: activity, periodSpend: spend, asOf: date ?? asOf, calendar: calendar ?? utc
        ))
    }

    func testCodexRangesMapToTokensAndTurnsWithoutSpend() throws {
        let history = try history(codexRanges)

        XCTAssertEqual(history.reported[.lastDays(30)]?[.tokens], 39_456_361_450)
        XCTAssertEqual(history.reported[.lastDays(30)]?[.turns], 3512)
        XCTAssertEqual(history.reported[.yesterday]?[.tokens], 2_072_580_971)
        XCTAssertEqual(history.reported[.yesterday]?[.turns], 35)
        for totals in history.reported.values {
            XCTAssertNil(totals[.spend])
        }
    }

    func testSpendReportedInARangeIsNeverShown() throws {
        let ranges = HistoryInput(last30: HistoryRangeInput(observedDays: 30, totals: ["tokens": 10, "spend": 4, "usageValue": 2], byModel: ["m": ["turns": 1, "spend": 4]]))
        let history = try history(ranges)

        XCTAssertNil(history.reported[.lastDays(30)]?[.spend])
        XCTAssertNil(history.reported[.lastDays(30)]?[.usageValue])
        XCTAssertNil(history.reportedModels[.lastDays(30)]?["m"]?[.spend])
        XCTAssertEqual(history.reportedModels[.lastDays(30)]?["m"]?[.turns], 1)
    }

    func testAnObservedEmptyDayIsReportedZeroNotUnread() throws {
        let history = try history(codexRanges)

        XCTAssertEqual(history.reported[.today]?[.tokens], 0)
        XCTAssertEqual(history.reported[.today]?[.turns], 0)
        let today = UsageBreakdown(.today, in: history)
        XCTAssertTrue(today.isEmpty)
        XCTAssertEqual(history.summary(over: .today).unread, 0)
    }

    func testModelsComeFromTheReportedModelsAndRankByShare() throws {
        let breakdown = UsageBreakdown(.lastDays(30), in: try history(codexRanges))
        let models = breakdown.models(by: .share)

        XCTAssertEqual(breakdown.modelFigures, [.share])
        XCTAssertEqual(models.count, 6)
        XCTAssertEqual(models.first?.name, "gpt-5.6-sol")
        XCTAssertEqual(try XCTUnwrap(models.first?.share), 1111.0 / 3512.0, accuracy: 1e-9)
        XCTAssertEqual(models.last?.name, "Other")
    }

    func testPeriodSpendMapsExactDecimalStrings() throws {
        let spend = PeriodSpendInput(
            today: ["spend": "0", "byokSpend": "0"],
            thisWeek: ["spend": "0", "byokSpend": "0"],
            thisMonth: ["spend": "0.00000176", "byokSpend": "0"]
        )
        let history = try history(spend: spend)

        XCTAssertEqual(try XCTUnwrap(history.summary(over: .thisMonth).usage.totals[.spend]), 0.00000176, accuracy: 1e-12)
        XCTAssertEqual(history.summary(over: .thisWeek).usage.totals[.spend], 0)
        XCTAssertEqual(history.summary(over: .today).usage.totals[.spend], 0)
        XCTAssertFalse(UsageBreakdown(.thisMonth, in: history).figures.contains { $0.contains("BYOK") })
    }

    func testUnknownMeasuresAndMissingRangesAreIgnored() throws {
        let ranges = HistoryInput(yesterday: HistoryRangeInput(observedDays: 1, totals: ["new_measure": 9, "turns": 4]))
        let history = try history(ranges)

        XCTAssertEqual(history.reported[.yesterday]?.values, [.turns: 4])
        XCTAssertNil(history.reported[.lastDays(30)])
        XCTAssertNil(history.reported[.today])
        XCTAssertNil(JackinHistoryMapper.history(ranges: nil, periodSpend: nil, asOf: asOf, calendar: utc))
        XCTAssertNil(JackinHistoryMapper.history(
            ranges: HistoryInput(today: HistoryRangeInput(totals: ["new_measure": 1])), periodSpend: nil, asOf: asOf, calendar: utc
        ))
    }

    func testDescriptorsExistOnlyForProvidersWithHistory() throws {
        let codex = Provider(id: "codex@00000001", kind: .codex)
        let openrouter = Provider(id: "openrouter@00000014", kind: .openrouter)
        let spend = PeriodSpendInput(today: ["spend": "0"], thisWeek: ["spend": "0"], thisMonth: ["spend": "0.00000176"])

        XCTAssertEqual(JackinHistoryMapper.descriptors(for: codex, history: try history(codexRanges)).map(\.key),
                       ["history/today", "history/yesterday", "history/last30"])
        XCTAssertEqual(JackinHistoryMapper.descriptors(for: openrouter, history: try history(spend: spend)).map(\.key),
                       ["history/spendToday", "history/spendWeek", "history/spendMonth"])
        let openrouterActivity = ActivityInput(
            asOf: Calendar.utcDay(from: "2026-12-10"),
            expectedDays: 30,
            observedDays: 1,
            days: [Calendar.utcDay(from: "2026-12-09")!: HistoryRangeInput(totals: ["spend": 0.85, "tokens": 31_000])],
            yesterday: HistoryRangeInput(observedDays: 1, totals: ["spend": 0.85, "tokens": 31_000]),
            prior30Days: ["spend": 1.95, "tokens": 73_000]
        )
        XCTAssertEqual(
            JackinHistoryMapper.descriptors(for: openrouter, history: try history(activity: openrouterActivity, spend: spend)).map(\.key),
            ["history/spendToday", "history/yesterday", "history/spendWeek", "history/spendMonth", "history/prior30"]
        )
        XCTAssertEqual(JackinHistoryMapper.descriptors(for: codex, history: UsageHistory(calendar: utc, asOf: asOf)), [])
    }

    func testActivityPreservesSpendAndModelsWhilePeriodSpendDoesNotLeakWeekOrMonthDays() throws {
        let utcMorning = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-12T02:00:00Z"))
        var losAngeles = Calendar(identifier: .gregorian)
        losAngeles.timeZone = try XCTUnwrap(TimeZone(identifier: "America/Los_Angeles"))

        let activity = ActivityInput(
            asOf: Calendar.utcDay(from: "2026-12-12"),
            expectedDays: 30,
            observedDays: 2,
            days: [
                Calendar.utcDay(from: "2026-12-10")!: HistoryRangeInput(
                    totals: ["spend": 1.10, "byokSpend": 0.15, "tokens": 42_000],
                    byModel: ["anthropic/claude-sonnet-4.5": ["spend": 1.10, "byokSpend": 0.15, "tokens": 42_000]]
                ),
                Calendar.utcDay(from: "2026-12-11")!: HistoryRangeInput(
                    totals: ["spend": 0.85, "byokSpend": 0.10, "tokens": 31_000],
                    byModel: ["openai/gpt-5.4": ["spend": 0.85, "byokSpend": 0.10, "tokens": 31_000]]
                ),
                Calendar.utcDay(from: "2026-12-12")!: HistoryRangeInput(
                    totals: ["spend": 50.0, "tokens": 50_000],
                    byModel: ["future/today-model": ["spend": 50.0, "tokens": 50_000]]
                ),
            ],
            yesterday: HistoryRangeInput(
                observedDays: 1,
                totals: ["spend": 0.85, "byokSpend": 0.10, "tokens": 31_000],
                byModel: ["openai/gpt-5.4": ["spend": 0.85, "byokSpend": 0.10, "tokens": 31_000]]
            ),
            prior30Days: ["spend": 1.95, "byokSpend": 0.25, "tokens": 73_000]
        )
        let spend = PeriodSpendInput(
            today: ["spend": "0.45", "byokSpend": "0"],
            thisWeek: ["spend": "4.20", "byokSpend": "0"],
            thisMonth: ["spend": "18.75", "byokSpend": "0.50"]
        )
        let mapped = try history(activity: activity, spend: spend, at: utcMorning, calendar: losAngeles)

        XCTAssertEqual(mapped.reported[.yesterday]?[.spend], 0.85)
        XCTAssertEqual(mapped.reported[.yesterday]?[.byokSpend], 0.10)
        XCTAssertEqual(mapped.reported[.priorDays(30)]?[.spend], 1.95)
        XCTAssertEqual(mapped.reported[.priorDays(30)]?[.byokSpend], 0.25)

        let yesterdayBreakdown = UsageBreakdown(.yesterday, in: mapped)
        XCTAssertNil(yesterdayBreakdown.archivedTitle(at: utcMorning))
        XCTAssertEqual(yesterdayBreakdown.modelFigures, [.cost, .tokens])
        XCTAssertEqual(yesterdayBreakdown.figures, ["$0.85", "31K tokens", "$0.10 BYOK"])

        let priorBreakdown = UsageBreakdown(.priorDays(30), in: mapped)
        XCTAssertNil(priorBreakdown.archivedTitle(at: utcMorning))
        XCTAssertEqual(priorBreakdown.modelFigures, [.cost, .tokens])
        XCTAssertEqual(priorBreakdown.figures, ["$1.95", "73K tokens", "$0.25 BYOK"])
        XCTAssertEqual(priorBreakdown.models(by: .cost).map(\.name), ["anthropic/claude-sonnet-4.5", "openai/gpt-5.4"])

        for window in [UsageWindow.today, .thisWeek, .thisMonth] {
            let summary = mapped.summary(over: window)
            XCTAssertNil(summary.usage.totals[.tokens])
            XCTAssertNil(summary.usage.byModel)
            let breakdown = UsageBreakdown(window, in: mapped)
            XCTAssertNil(breakdown.totals[.tokens])
            XCTAssertTrue(breakdown.tokenParts.isEmpty)
            XCTAssertTrue(breakdown.modelFigures.isEmpty)
        }

        let noByok = ActivityInput(
            asOf: Calendar.utcDay(from: "2026-12-12"),
            expectedDays: 30,
            observedDays: 1,
            days: [Calendar.utcDay(from: "2026-12-11")!: HistoryRangeInput(totals: ["spend": 0.85, "byokSpend": 0, "tokens": 31_000])],
            prior30Days: ["spend": 0.85, "byokSpend": 0, "tokens": 31_000]
        )
        let zeroByokHistory = try history(activity: noByok, at: utcMorning, calendar: utc)
        XCTAssertFalse(UsageBreakdown(.priorDays(30), in: zeroByokHistory).figures.contains { $0.contains("BYOK") })

        XCTAssertNil(JackinHistoryMapper.history(
            ranges: nil,
            activity: ActivityInput(asOf: Calendar.utcDay(from: "2026-12-12"), prior30Days: ["unknown_measure": 42]),
            periodSpend: nil,
            asOf: utcMorning,
            calendar: utc
        ))
    }

    func testRowsCarryTheValuesAndBreakdowns() throws {
        let provider = Provider(id: "codex@00000001", kind: .codex)
        let rows = JackinHistoryMapper.rows(for: provider, history: try history(codexRanges))

        XCTAssertEqual(rows.map(\.line.descriptor.key), ["history/today", "history/yesterday", "history/last30"])
        XCTAssertEqual(rows.last?.line.data.values, [
            MetricValue(number: 39_456_361_450, kind: .count, label: "tokens"), MetricValue(number: 3512, kind: .count, label: "turns"),
        ])
        XCTAssertTrue(rows.allSatisfy { $0.breakdown != nil })
    }

    func testDetailsKeepTheLinesVerbatimAndGrantsInWireOrder() {
        let grants = [
            ResetGrantInput(number: 1, kind: "weekly", expiresAt: asOf.addingTimeInterval(3600), usable: true, remaining: 1, clears: ["seven_day"], givesBackWeekly: false),
            ResetGrantInput(number: 2, kind: "fable", expiresAt: asOf.addingTimeInterval(7200), usable: true, remaining: 1, clears: [], givesBackWeekly: true),
        ]
        let details = JackinDetails.make(
            JackinDetailsInput(account: UUID(), lines: ["Plan · Pro 200", "Weekly · 100%"], resets: grants, history: nil, periodSpend: nil),
            now: asOf, calendar: utc
        )

        XCTAssertEqual(details.lines, ["Plan · Pro 200", "Weekly · 100%"])
        XCTAssertEqual(details.resets.map(\.number), [1, 2])
        XCTAssertNil(details.history)
    }
}
