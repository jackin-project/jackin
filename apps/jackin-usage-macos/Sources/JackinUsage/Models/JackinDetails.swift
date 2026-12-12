// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct HistoryRangeInput: Equatable, Sendable {
    var observedDays: Int?
    var totals: [String: Double]
    var byModel: [String: [String: Double]]

    init(observedDays: Int? = nil, totals: [String: Double] = [:], byModel: [String: [String: Double]] = [:]) {
        self.observedDays = observedDays
        self.totals = totals
        self.byModel = byModel
    }
}

struct HistoryInput: Equatable, Sendable {
    var today: HistoryRangeInput?
    var yesterday: HistoryRangeInput?
    var last30: HistoryRangeInput?
}

struct PeriodSpendInput: Equatable, Sendable {
    var today: [String: String]?
    var thisWeek: [String: String]?
    var thisMonth: [String: String]?
}

struct ExtraUsageCapInput: Equatable, Sendable {
    var limit: Double
    var unit: String?
}

struct JackinDetailsInput: Equatable, Sendable {
    var account: UUID
    var lines: [String]
    var resets: [ResetGrantInput]
    var history: HistoryInput?
    var periodSpend: PeriodSpendInput?
    var notice: String? = nil
    var extraUsageCap: ExtraUsageCapInput? = nil
}

struct AccountHistoryRow: Identifiable {
    let line: DashboardLine
    let breakdown: UsageBreakdown?

    var id: String { line.id }
}

struct JackinDetails: Equatable, Sendable {
    let account: UUID
    let lines: [String]
    let resets: [ResetGrantRow]
    let history: UsageHistory?
    let notice: String?
    let extraUsageCap: String?

    static func make(_ input: JackinDetailsInput, now: Date, calendar: Calendar = .current) -> JackinDetails {
        JackinDetails(
            account: input.account,
            lines: input.lines,
            resets: ResetGrantRow.rows(from: input.resets, now: now),
            history: JackinHistoryMapper.history(ranges: input.history, periodSpend: input.periodSpend, asOf: now, calendar: calendar),
            notice: input.notice?.trimmedNonEmpty,
            extraUsageCap: input.extraUsageCap.flatMap { formatCapLimit(limit: $0.limit, unit: $0.unit) }
        )
    }

    static func formatCapLimit(limit: Double, unit: String?) -> String? {
        guard limit.isFinite, limit >= 0 else { return nil }
        if let currency = unit.flatMap(JackinMapper.currencyCode) {
            return MetricFormatter.number(limit, kind: .dollars, style: .row, currencyCode: currency)
        }
        return MetricFormatter.number(limit, kind: .count, style: .row)
    }
}

enum JackinHistoryMapper {
    private static let excludedFromRanges: Set<UsageMeasure> = [.spend, .byokSpend, .usageValue]
    private static let observedMeasures: [UsageMeasure] = [.tokens, .turns]

    private static let tokenRows: [(key: String, window: UsageWindow)] = [
        ("history/today", .today), ("history/yesterday", .yesterday), ("history/last30", .lastDays(30)),
    ]
    private static let spendRows: [(key: String, window: UsageWindow)] = [
        ("history/spendToday", .today), ("history/spendWeek", .thisWeek), ("history/spendMonth", .thisMonth),
    ]

    static func history(ranges: HistoryInput?, periodSpend: PeriodSpendInput?, asOf: Date, calendar: Calendar) -> UsageHistory? {
        var history = UsageHistory(calendar: calendar, asOf: asOf)
        for (window, range) in [
            (UsageWindow.today, ranges?.today), (.yesterday, ranges?.yesterday), (.lastDays(30), ranges?.last30),
        ] {
            guard let range else { continue }
            var totals = measures(range.totals)
            if totals.values.isEmpty, (range.observedDays ?? 0) > 0 { totals = .zero(observedMeasures) }
            guard !totals.values.isEmpty else { continue }
            history.reported[window] = totals
            history.reportedModels[window] = range.byModel.mapValues(measures)
        }
        for (window, amounts) in [
            (UsageWindow.today, periodSpend?.today), (.thisWeek, periodSpend?.thisWeek), (.thisMonth, periodSpend?.thisMonth),
        ] {
            guard let amounts else { continue }
            var totals = UsageTotals()
            for (name, text) in amounts {
                guard let measure = UsageMeasure(rawValue: name), measure == .spend || measure == .byokSpend,
                      let amount = Decimal(string: text, locale: Locale(identifier: "en_US_POSIX")) else { continue }
                totals.values[measure] = NSDecimalNumber(decimal: amount).doubleValue
            }
            if !totals.values.isEmpty { history.reported[window] = (history.reported[window] ?? UsageTotals()).adding(totals) }
        }
        return history.reported.isEmpty ? nil : history
    }

    static func descriptors(for provider: Provider, history: UsageHistory) -> [WidgetDescriptor] {
        func has(_ window: UsageWindow, _ measures: [UsageMeasure]) -> Bool {
            measures.contains { history.reported[window]?[$0] != nil }
        }
        let tokens = tokenRows.filter { has($0.window, observedMeasures) }.map {
            descriptor(provider, key: $0.key, row: .window($0.window, .tokens, then: .turns), kind: .count)
        }
        let spend = spendRows.filter { has($0.window, [.spend]) }.map {
            descriptor(provider, key: $0.key, row: .window($0.window, .spend), kind: .dollars)
        }
        return tokens + spend
    }

    static func rows(for provider: Provider, history: UsageHistory) -> [AccountHistoryRow] {
        descriptors(for: provider, history: history).compactMap { descriptor in
            guard let row = descriptor.historyRow else { return nil }
            let reading = row.reading(label: descriptor.metricLabel, in: history)
            guard case .values(_, let values, _)? = reading.line else { return nil }
            return AccountHistoryRow(
                line: DashboardLine(descriptor: descriptor, data: descriptor.sample.reading(values: values)),
                breakdown: reading.breakdown
            )
        }
    }

    private static func measures(_ values: [String: Double]) -> UsageTotals {
        UsageTotals(values: Dictionary(uniqueKeysWithValues: values.compactMap { name, number in
            guard let measure = UsageMeasure(rawValue: name), !excludedFromRanges.contains(measure) else { return nil }
            return (measure, number)
        }))
    }

    private static func descriptor(_ provider: Provider, key: String, row: HistoryRow, kind: MetricKind) -> WidgetDescriptor {
        let title = String(localized: row.window.title)
        var descriptor = WidgetDescriptor(
            provider: provider, key: key, metricLabel: title,
            sample: WidgetData(title: title, kind: kind, used: 0)
        )
        descriptor.historyRow = row
        return descriptor
    }
}
