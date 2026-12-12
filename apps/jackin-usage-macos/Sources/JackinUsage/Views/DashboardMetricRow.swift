// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct DashboardMetricRow: View {
    let model: DashboardRowModel
    var onToggleMeterStyle: (() -> Void)?
    var onToggleResetDisplay: (() -> Void)?
    var paceTooltip: String?
    var valueTooltip: String?
    var resetTooltip: String?
    var figure: (AnyView) -> AnyView = { $0 }
    var account: Provider?

    static let font: Font = .system(size: 12)
    static let resetFont: Font = .system(size: 11)

    var body: some View {
        Group {
            switch model.mark {
            case .bar(let fill, let severity, let value, let reset, let isUsedUp):
                HStack(spacing: DashboardGrid.columnGap) {
                    HStack(spacing: 3) {
                        label
                        rolledOverGlyph
                    }
                    .frame(width: DashboardGrid.labelWidth, alignment: .leading)
                    LevelIndicator(fill: fill, severity: severity, paceMark: model.paceMark)
                        .frame(height: DashboardGrid.levelHeight)
                        .hoverTooltip(paceTooltip)
                    valueText(value, severity: severity)
                        .frame(width: DashboardGrid.valueWidth, alignment: .trailing)
                    resetText(reset, isUsedUp: isUsedUp)
                        .frame(width: model.showsClockTimes ? DashboardGrid.clockResetWidth : DashboardGrid.resetWidth, alignment: .trailing)
                }
                .opacity(model.isFaded ? 0.5 : 1)
            case .value(let text, let detail, let severity):
                HStack(alignment: .firstTextBaseline, spacing: DashboardGrid.columnGap) {
                    label
                    Spacer(minLength: 0)
                    figure(AnyView(
                        HStack(alignment: .firstTextBaseline, spacing: 0) {
                            Text(text)
                                .foregroundStyle(Self.figureStyle(severity))
                            if let detail {
                                Text(" · \(detail)")
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .monospacedDigit()
                        .lineLimit(1)
                        .contentTransition(.numericText())
                        .fixedSize()
                        .accessibilityValue(Self.expiryAccessibilityValue(severity) ?? Self.valueAccessibilityText(text, detail: detail))
                    ))
                }
            }
        }
        .font(Self.font)
        .frame(maxWidth: .infinity, minHeight: DashboardGrid.rowHeight, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder
    private var label: some View {
        if let account {
            Text(model.label)
                .lineLimit(1)
                .accountNameStyle(of: account)
        } else {
            Text(model.label)
                .lineLimit(1)
                .allowsTightening(true)
                .minimumScaleFactor(0.75)
        }
    }

    @ViewBuilder
    private var rolledOverGlyph: some View {
        if model.isRolledOver {
            Image(systemName: "clock")
                .font(.system(size: 10, weight: .medium))
                .foregroundStyle(.tertiary)
                .hoverTooltip(WidgetData.rolledOverTooltip)
        }
    }

    private static func figureStyle(_ severity: WidgetData.MeterSeverity) -> AnyShapeStyle {
        severity == .normal ? AnyShapeStyle(.primary) : AnyShapeStyle(Theme.severityTextColor(severity))
    }

    private static func amountStyle(_ severity: WidgetData.MeterSeverity) -> AnyShapeStyle {
        severity == .normal ? AnyShapeStyle(.secondary) : AnyShapeStyle(Theme.severityTextColor(severity))
    }

    static func expiryAccessibilityValue(_ severity: WidgetData.MeterSeverity) -> String? {
        switch severity {
        case .normal: nil
        case .warning: String(localized: "a reset expires within 7 days")
        case .critical: String(localized: "a reset expires within 48 hours")
        }
    }

    static func valueAccessibilityText(_ text: String, detail: String?) -> String {
        detail.map { "\(text) · \($0)" } ?? text
    }

    @ViewBuilder
    private func valueText(_ value: String, severity: WidgetData.MeterSeverity) -> some View {
        let text = Text(value)
            .foregroundStyle(Self.amountStyle(severity))
            .monospacedDigit()
            .lineLimit(1)
            .contentTransition(.numericText())
            .fixedSize()
        if let onToggleMeterStyle {
            Button(action: onToggleMeterStyle) { text }
                .buttonStyle(.plain)
                .hoverTooltip(valueTooltip)
        } else {
            text
        }
    }

    @ViewBuilder
    private func resetText(_ reset: String?, isUsedUp: Bool) -> some View {
        let text = Text(reset ?? "")
            .font(Self.resetFont)
            .foregroundStyle(Self.amountStyle(isUsedUp ? .critical : .normal))
            .monospacedDigit()
            .lineLimit(1)
            .fixedSize()
        if reset != nil, let onToggleResetDisplay {
            Button(action: onToggleResetDisplay) { text }
                .buttonStyle(.plain)
                .hoverTooltip(resetTooltip)
        } else {
            text
        }
    }
}
