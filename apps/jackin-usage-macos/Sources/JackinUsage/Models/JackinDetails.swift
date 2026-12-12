// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct HistoryRangeInput: Equatable, Sendable {
    var observedDays: Int?
    var expectedDays: Int?
    var totals: [String: Double]
    var byModel: [String: [String: Double]]

    init(
        observedDays: Int? = nil,
        expectedDays: Int? = nil,
        totals: [String: Double] = [:],
        byModel: [String: [String: Double]] = [:]
    ) {
        self.observedDays = observedDays
        self.expectedDays = expectedDays
        self.totals = totals
        self.byModel = byModel
    }
}

struct ActivityInput: Equatable, Sendable {
    var asOf: Date?
    var expectedDays: Int?
    var observedDays: Int?
    var days: [Date: HistoryRangeInput]
    var yesterday: HistoryRangeInput?
    var prior30Days: [String: Double]?

    init(
        asOf: Date? = nil,
        expectedDays: Int? = nil,
        observedDays: Int? = nil,
        days: [Date: HistoryRangeInput] = [:],
        yesterday: HistoryRangeInput? = nil,
        prior30Days: [String: Double]? = nil
    ) {
        self.asOf = asOf
        self.expectedDays = expectedDays
        self.observedDays = observedDays
        self.days = days
        self.yesterday = yesterday
        self.prior30Days = prior30Days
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

enum KeyType: String, Equatable, Sendable {
    case management
    case standard

    var label: String {
        switch self {
        case .management: "Management"
        case .standard: "Standard"
        }
    }
}

struct JackinDetailsInput: Equatable, Sendable {
    var account: UUID
    var lines: [String]
    var resets: [ResetGrantInput]
    var history: HistoryInput?
    var activity: ActivityInput? = nil
    var periodSpend: PeriodSpendInput?
    var notice: String? = nil
    var extraUsageCap: ExtraUsageCapInput? = nil
    var keyType: KeyType? = nil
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
    let keyType: KeyType?

    static func make(_ input: JackinDetailsInput, now: Date, calendar: Calendar = .current) -> JackinDetails {
        JackinDetails(
            account: input.account,
            lines: input.lines,
            resets: ResetGrantRow.rows(from: input.resets, now: now),
            history: JackinHistoryMapper.history(
                ranges: input.history,
                activity: input.activity,
                periodSpend: input.periodSpend,
                asOf: now,
                calendar: calendar
            ),
            notice: input.notice?.trimmedNonEmpty,
            extraUsageCap: input.extraUsageCap.flatMap { formatCapLimit(limit: $0.limit, unit: $0.unit) },
            keyType: input.keyType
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
    private static let activityZeroMeasures: [UsageMeasure] = [.spend, .tokens]

    private static let rowSpecs: [(key: String, window: UsageWindow, variants: [(required: [UsageMeasure], row: HistoryRow, kind: MetricKind)])] = [
        ("history/today", .today, [(observedMeasures, .window(.today, .tokens, then: .turns), .count)]),
        ("history/spendToday", .today, [([.spend], .window(.today, .spend), .dollars)]),
        ("history/yesterday", .yesterday, [
            ([.spend], .window(.yesterday, .spend, then: .tokens), .dollars),
            (observedMeasures, .window(.yesterday, .tokens, then: .turns), .count),
        ]),
        ("history/spendWeek", .thisWeek, [([.spend], .window(.thisWeek, .spend), .dollars)]),
        ("history/spendMonth", .thisMonth, [([.spend], .window(.thisMonth, .spend), .dollars)]),
        ("history/last30", .lastDays(30), [(observedMeasures, .window(.lastDays(30), .tokens, then: .turns), .count)]),
        ("history/prior30", .priorDays(30), [
            ([.spend], .window(.priorDays(30), .spend, then: .tokens), .dollars),
            (observedMeasures, .window(.priorDays(30), .tokens, then: .turns), .count),
        ]),
    ]

    static func history(
        ranges: HistoryInput?, activity: ActivityInput? = nil, periodSpend: PeriodSpendInput?, asOf: Date, calendar: Calendar
    ) -> UsageHistory? {
        let historyCalendar = activity != nil ? Calendar.utc : calendar
        let historyAsOf = activity?.asOf ?? asOf
        var history = UsageHistory(calendar: historyCalendar, asOf: historyAsOf)
        for (window, range) in [
            (UsageWindow.today, ranges?.today), (.yesterday, ranges?.yesterday), (.lastDays(30), ranges?.last30),
        ] {
            guard let range, let day = mappedDay(range, excluding: excludedFromRanges, zeroMeasures: observedMeasures),
                  !day.totals.values.isEmpty else { continue }
            history.reported[window] = day.totals
            history.reportedModels[window] = day.byModel ?? [:]
        }
        if let activity {
            mapActivity(activity, into: &history)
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
        rowSpecs.compactMap { spec in
            guard let match = spec.variants.first(where: { variant in
                variant.required.contains { history.reported[spec.window]?[$0] != nil }
            }) else { return nil }
            return descriptor(provider, key: spec.key, row: match.row, kind: match.kind)
        }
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

    private static func mapActivity(_ activity: ActivityInput, into history: inout UsageHistory) {
        for (dayStart, range) in activity.days {
            guard let day = mappedDay(range, excluding: []) else { continue }
            guard !day.totals.values.isEmpty || !(day.byModel ?? [:]).isEmpty else { continue }
            history.days[dayStart] = day
        }

        let yesterdayFallback = history.summary(over: .yesterday).usage
        let priorAggregate = history.summary(over: .priorDays(30)).usage

        if let yesterday = activity.yesterday.flatMap({ mappedDay($0, excluding: [], zeroMeasures: activityZeroMeasures) }),
           !yesterday.totals.values.isEmpty {
            history.reported[.yesterday] = yesterday.totals
            if let models = yesterday.byModel, !models.isEmpty {
                history.reportedModels[.yesterday] = models
            }
        } else if !yesterdayFallback.totals.values.isEmpty {
            history.reported[.yesterday] = yesterdayFallback.totals
            if let models = yesterdayFallback.byModel, !models.isEmpty {
                history.reportedModels[.yesterday] = models
            }
        }

        if let priorTotals = activity.prior30Days.map({
            mappedTotals($0, excluding: [], observedDays: activity.observedDays, zeroMeasures: activityZeroMeasures)
        }), !priorTotals.values.isEmpty {
            history.reported[.priorDays(30)] = priorTotals
        } else if !priorAggregate.totals.values.isEmpty {
            history.reported[.priorDays(30)] = priorAggregate.totals
        }
        if history.reported[.priorDays(30)] != nil,
           let models = priorAggregate.byModel?.filter({ !$0.value.values.isEmpty }),
           !models.isEmpty {
            history.reportedModels[.priorDays(30)] = models
        }
    }

    private static func mappedDay(
        _ range: HistoryRangeInput, excluding excluded: Set<UsageMeasure>, zeroMeasures: [UsageMeasure] = []
    ) -> UsageDay? {
        let totals = mappedTotals(range.totals, excluding: excluded, observedDays: range.observedDays, zeroMeasures: zeroMeasures)
        let models = range.byModel.mapValues { measures($0, excluding: excluded) }.filter { !$0.value.values.isEmpty }
        guard !totals.values.isEmpty || !models.isEmpty else { return nil }
        return UsageDay(totals: totals, byModel: models.isEmpty ? nil : models)
    }

    private static func mappedTotals(
        _ raw: [String: Double], excluding excluded: Set<UsageMeasure>, observedDays: Int?, zeroMeasures: [UsageMeasure]
    ) -> UsageTotals {
        var totals = measures(raw, excluding: excluded)
        if totals.values.isEmpty, (observedDays ?? 0) > 0, !zeroMeasures.isEmpty {
            totals = .zero(zeroMeasures)
        }
        return totals
    }

    private static func measures(_ values: [String: Double], excluding excluded: Set<UsageMeasure>) -> UsageTotals {
        UsageTotals(values: Dictionary(uniqueKeysWithValues: values.compactMap { name, number in
            guard let measure = UsageMeasure(rawValue: name), !excluded.contains(measure) else { return nil }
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
