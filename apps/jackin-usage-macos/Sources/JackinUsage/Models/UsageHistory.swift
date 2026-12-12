// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum UsageMeasure: String, CaseIterable, Codable, CodingKeyRepresentable, Sendable {
    case spend
    case byokSpend
    case usageValue
    case credits
    case usageEvents
    case requests
    case turns
    case tokens
    case inputTokens
    case cacheReadTokens
    case cacheWriteTokens
    case outputTokens
    case reasoningTokens

    static let tokenParts: [(measure: UsageMeasure, title: String)] = [
        (.inputTokens, String(localized: "Input")), (.cacheReadTokens, String(localized: "Cache Read")),
        (.cacheWriteTokens, String(localized: "Cache Write")), (.outputTokens, String(localized: "Output")),
        (.reasoningTokens, String(localized: "Reasoning")),
    ]

    func metricValue(_ number: Double) -> MetricValue {
        switch self {
        case .spend, .usageValue: MetricValue(number: number, kind: .dollars)
        case .byokSpend: MetricValue(number: number, kind: .dollars, label: "BYOK")
        case .credits: MetricValue(number: number, kind: .count, label: "credits")
        case .usageEvents: MetricValue(number: number, kind: .count, label: "events")
        case .requests: MetricValue(number: number, kind: .count, label: "requests")
        case .turns: MetricValue(number: number, kind: .count, label: "turns")
        case .tokens, .inputTokens, .cacheReadTokens, .cacheWriteTokens, .outputTokens, .reasoningTokens:
            MetricValue(number: number, kind: .count, label: "tokens")
        }
    }
}

struct UsageTotals: Codable, Hashable, Sendable {
    var values: [UsageMeasure: Double] = [:]

    static func zero(_ measures: [UsageMeasure]) -> UsageTotals {
        UsageTotals(values: Dictionary(uniqueKeysWithValues: measures.map { ($0, 0) }))
    }

    subscript(_ measure: UsageMeasure) -> Double? { values[measure] }

    func adding(_ other: UsageTotals) -> UsageTotals {
        UsageTotals(values: values.merging(other.values, uniquingKeysWith: +))
    }
}

struct UsageDay: Hashable, Sendable {
    var totals: UsageTotals
    var byModel: [String: UsageTotals]?

    mutating func add(_ other: UsageDay) {
        totals = totals.adding(other.totals)
        if let models = other.byModel { byModel = (byModel ?? [:]).merging(models) { $0.adding($1) } }
    }
}

enum UsageWindow: Codable, Hashable, Sendable {
    case today
    case yesterday
    case lastDays(Int)
    case priorDays(Int)
    case thisWeek
    case thisMonth

    var title: LocalizedStringResource {
        switch self {
        case .today: "Today"
        case .yesterday: "Yesterday"
        case .lastDays(let count): "Last \(count) Days"
        case .priorDays(let count): "Prior \(count) Days"
        case .thisWeek: "This Week"
        case .thisMonth: "This Month"
        }
    }

    var phrase: LocalizedStringResource {
        switch self {
        case .today: "today"
        case .yesterday: "yesterday"
        case .lastDays(let count): "in \(count) days"
        case .priorDays(let count): "in prior \(count) days"
        case .thisWeek: "this week"
        case .thisMonth: "this month"
        }
    }

    var dayOffsets: ClosedRange<Int>? {
        switch self {
        case .today: 0...0
        case .yesterday: 1...1
        case .lastDays(let count): 0...(count - 1)
        case .priorDays(let count): 1...count
        case .thisWeek, .thisMonth: nil
        }
    }
}

extension Calendar {
    static let utc: Calendar = {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = .gmt
        return calendar
    }()

    static func utcDay(from text: String) -> Date? {
        let parts = text.split(separator: "-", omittingEmptySubsequences: false)
        guard parts.count == 3,
              parts[0].count == 4, parts[1].count == 2, parts[2].count == 2,
              parts.allSatisfy({ $0.allSatisfy { $0.isASCII && $0.isNumber } }),
              let year = Int(parts[0]), let month = Int(parts[1]), let day = Int(parts[2]) else {
            return nil
        }
        var components = DateComponents()
        components.calendar = utc
        components.timeZone = .gmt
        components.year = year
        components.month = month
        components.day = day
        guard let date = utc.date(from: components) else { return nil }
        let check = utc.dateComponents([.year, .month, .day], from: date)
        guard check.year == year, check.month == month, check.day == day else { return nil }
        return date
    }
}

struct UsageHistory: Hashable, Sendable {
    let calendar: Calendar
    let asOf: Date
    var days: [Date: UsageDay] = [:]
    var reported: [UsageWindow: UsageTotals] = [:]
    var reportedModels: [UsageWindow: [String: UsageTotals]] = [:]

    static func dayStarts(_ offsets: some Sequence<Int>, now: Date, calendar: Calendar) -> [Date] {
        let today = calendar.startOfDay(for: now)
        return offsets.compactMap { calendar.date(byAdding: .day, value: -$0, to: today).map(calendar.startOfDay) }
    }

    func summary(over window: UsageWindow) -> (usage: UsageDay, unread: Int) {
        if let reported = reported[window] {
            return (UsageDay(totals: reported, byModel: reportedModels[window]), 0)
        }
        var usage = UsageDay(totals: UsageTotals())
        var unread = 0
        if let offsets = window.dayOffsets {
            for start in Self.dayStarts(offsets, now: asOf, calendar: calendar) {
                if let day = days[start] { usage.add(day) } else { unread += 1 }
            }
        } else if let interval = calendar.dateInterval(of: window == .thisWeek ? .weekOfYear : .month, for: asOf) {
            for day in days.filter({ interval.contains($0.key) }).values { usage.add(day) }
        }
        if let models = reportedModels[window] { usage.byModel = models }
        return (usage, unread)
    }
}

enum ModelFigure: String, CaseIterable, Codable, CodingKeyRepresentable, Sendable {
    case cost
    case tokens
    case share

    static let key = "usageBreakdownModelFigure"

    var label: String {
        switch self {
        case .cost: String(localized: "Cost")
        case .tokens: String(localized: "Tokens")
        case .share: String(localized: "Share")
        }
    }

    func text(_ number: Double) -> String {
        switch self {
        case .cost: MetricFormatter.number(number, kind: .dollars, style: .row)
        case .tokens: MetricFormatter.number(number, kind: .count, style: .row)
        case .share: number.formatted(.percent.precision(.fractionLength(0)).locale(Locale(identifier: "en_US")))
        }
    }
}

struct UsageBreakdown: Codable, Hashable, Sendable {
    struct Model: Codable, Hashable, Sendable {
        let name: String
        let dollars: Double?
        let tokens: Double?
        let share: Double?

        func number(_ figure: ModelFigure) -> Double? {
            switch figure {
            case .cost: dollars
            case .tokens: tokens
            case .share: share
            }
        }
    }

    struct TokenPart: Hashable, Sendable {
        let title: String
        let number: Double
    }

    static let shownModels = 5
    private static let dollarMeasures: [UsageMeasure] = [.spend, .usageValue]

    let window: UsageWindow
    private let reportingDay: Date
    private let reportingTimeZone: TimeZone
    let totals: UsageTotals
    private let unreadDays: Int
    private let rankings: [ModelFigure: [Model]]
    var modelFigures: [ModelFigure] { ModelFigure.allCases.filter { rankings[$0] != nil } }

    init(_ window: UsageWindow, in history: UsageHistory) {
        let (usage, unread) = history.summary(over: window)
        let totals = usage.totals
        let models = usage.byModel ?? [:]
        func isReported(_ measure: UsageMeasure) -> Bool {
            models.values.contains { ($0[measure] ?? 0) > 0 }
        }
        let dollars = Self.dollarMeasures.first(where: isReported)
        let hasTokens = isReported(.tokens)
        let share = [UsageMeasure.credits, .turns].first { (totals[$0] ?? 0) > 0 && isReported($0) }

        self.window = window
        reportingDay = history.calendar.startOfDay(for: history.asOf)
        reportingTimeZone = history.calendar.timeZone
        self.totals = totals
        let everyModel = models.map { name, model in
            let fraction = share.flatMap { measure -> Double? in
                guard let amount = model[measure], let total = totals[measure] else { return nil }
                let contribution = amount / total
                return contribution.isFinite ? contribution : nil
            }
            return Model(
                name: name,
                dollars: dollars.flatMap { model[$0] },
                tokens: hasTokens ? model[.tokens] : nil,
                share: fraction
            )
        }
        let figures: [ModelFigure] = (dollars == nil ? [] : [.cost]) + (hasTokens ? [.tokens] : [])
        let available: [ModelFigure] = figures.isEmpty && share != nil ? [.share] : figures
        unreadDays = unread
        rankings = Dictionary(uniqueKeysWithValues: available.map { ($0, Self.rank(everyModel, by: $0)) })
    }

    func archivedTitle(at now: Date = Date()) -> String? {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = reportingTimeZone
        guard !calendar.isDate(reportingDay, inSameDayAs: now),
              let end = calendar.date(byAdding: .day, value: -(window.dayOffsets?.lowerBound ?? 0), to: reportingDay)
        else { return nil }
        let date = end.formatted(Date.FormatStyle(date: .abbreviated, time: .omitted, timeZone: reportingTimeZone))
        switch window {
        case .today, .yesterday: return date
        case .lastDays(let count), .priorDays(let count): return String(localized: "\(count) Days Ending \(date)")
        case .thisWeek: return String(localized: "Week Through \(date)")
        case .thisMonth: return String(localized: "Month Through \(date)")
        }
    }

    func models(by figure: ModelFigure) -> [Model] { rankings[figure] ?? [] }

    private static func rank(_ models: [Model], by figure: ModelFigure) -> [Model] {
        let ranked = models.filter { $0.number(figure) != nil }.sorted {
            let (left, right) = ($0.number(figure) ?? 0, $1.number(figure) ?? 0)
            return left != right ? left > right : $0.name < $1.name
        }
        let rest = ranked.dropFirst(Self.shownModels)
        guard !rest.isEmpty else { return ranked }
        func sum(_ number: (Model) -> Double?) -> Double? {
            let values = rest.compactMap(number)
            return values.isEmpty ? nil : values.reduce(0, +)
        }
        return ranked.prefix(Self.shownModels) + [Model(name: String(localized: "Other"), dollars: sum(\.dollars), tokens: sum(\.tokens), share: sum(\.share))]
    }

    var isEmpty: Bool {
        (unreadDays == 0 || totals.values.isEmpty) && totals.values.values.allSatisfy { $0 == 0 }
    }

    var figures: [String] {
        let charged = Self.dollarMeasures.first { totals[$0] != nil }
        let shown = [charged, .tokens, .byokSpend].compactMap(\.self).filter { measure in
            guard let number = totals[measure] else { return false }
            return measure != .byokSpend || number > 0
        }
        let measures = shown.isEmpty ? Array(UsageMeasure.allCases.filter { totals[$0] != nil }.prefix(1)) : shown
        return measures.compactMap { measure in
            totals[measure].map { MetricFormatter.string(for: measure.metricValue($0), style: .row) }
        }
    }

    var tokenParts: [TokenPart] {
        UsageMeasure.tokenParts
            .compactMap { part in totals[part.measure].map { TokenPart(title: part.title, number: $0) } }
            .filter { $0.number > 0 }
            .sorted { $0.number > $1.number }
    }

    var tokenPartsFillTotal: Bool {
        guard let total = totals[.tokens], total > 0 else { return false }
        return abs(tokenParts.reduce(0) { $0 + $1.number } - total) < 1
    }
}
