// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum HistoryRow: Hashable, Sendable {
    case window(UsageWindow, UsageMeasure, then: UsageMeasure? = nil)
    case measure(UsageMeasure, over: UsageWindow)

    var window: UsageWindow {
        switch self {
        case .window(let window, _, _), .measure(_, over: let window): window
        }
    }

    func reading(label: String, in history: UsageHistory) -> (line: MetricLine?, breakdown: UsageBreakdown?) {
        let breakdown: UsageBreakdown? = if case .window = self { UsageBreakdown(window, in: history) } else { nil }
        let totals = breakdown?.totals ?? history.summary(over: window).usage.totals
        let values: [MetricValue] = switch self {
        case .window(_, let first, let then):
            [first, then].compactMap { $0 }.compactMap { measure in totals[measure].map(measure.metricValue) }
        case .measure(let measure, _):
            totals[measure].map { [MetricValue(number: $0, kind: measure.metricValue($0).kind)] } ?? []
        }
        return (values.isEmpty ? nil : .values(label: label, values: values), breakdown)
    }
}
