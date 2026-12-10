// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct DashboardRowModel: Equatable {
    enum Mark: Equatable {
        case bar(fill: Double, severity: WidgetData.MeterSeverity, value: String, reset: String?, isUsedUp: Bool = false)
        case value(String, detail: String? = nil, severity: WidgetData.MeterSeverity = .normal)
    }

    var label: String
    let mark: Mark
    var showsClockTimes = false
    var paceMark: Double?
    var isRolledOver = false

    var isFaded: Bool {
        guard case .bar(let fill, _, _, _, let isUsedUp) = mark else { return false }
        return isRolledOver || (isUsedUp && fill == 0)
    }
}

extension WidgetData {
    func dashboardRow(now: Date = Date()) -> DashboardRowModel {
        guard hasData, isBounded else {
            let figures = unboundedFigures
            let detail = figures.count > 1 ? figures.dropFirst().joined(separator: " · ") : nil
            return DashboardRowModel(label: title, mark: .value(figures[0], detail: detail, severity: expirySeverity(now: now)))
        }
        return DashboardRowModel(
            label: title,
            mark: .bar(
                fill: fraction,
                severity: severity,
                value: valueText,
                reset: compactResetText(now: now),
                isUsedUp: isSpent
            ),
            showsClockTimes: resetDisplayMode == .absolute,
            paceMark: paceMark(now: now),
            isRolledOver: isRolledOver
        )
    }

    var amountText: String {
        hasMeterStyleToggle ? "\(valueText) \(displayMode.label.lowercased())" : valueText
    }

    func compactResetText(now: Date) -> String? {
        guard hasData, let resetsAt, !isFreshSessionWindow else { return nil }
        guard resetsAt.timeIntervalSince(now) > 0 else { return Formatters.imminent }
        return Self.resetReading(resetsAt, as: resetDisplayMode, now: now)
    }

    func resetTooltip(now: Date) -> String? {
        guard hasData, let resetsAt, !isFreshSessionWindow, resetsAt.timeIntervalSince(now) > 0 else { return nil }
        return Self.resetReading(resetsAt, as: resetDisplayMode == .relative ? .absolute : .relative, now: now)
    }

    private static func resetReading(_ resetsAt: Date, as mode: ResetDisplayMode, now: Date) -> String? {
        switch mode {
        case .relative: Formatters.duration(from: now, to: resetsAt)
        case .absolute: Formatters.compactClock(resetsAt, now: now)
        }
    }

    var meterStyleTooltip: String? {
        guard hasMeterStyleToggle, let limit else { return nil }
        let other = displayMode == .remaining ? used : max(0, limit - used)
        let word = (displayMode == .remaining ? WidgetDisplayMode.used : .remaining).label.lowercased()
        return "\(MetricFormatter.number(other, kind: kind, style: .row, currencyCode: currencyCode)) \(word)"
    }
}
