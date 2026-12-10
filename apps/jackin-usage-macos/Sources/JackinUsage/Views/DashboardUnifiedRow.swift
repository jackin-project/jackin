// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct DashboardUnifiedRow: View {
    let line: DashboardLine
    var resets: (String) -> ResetInventory = { _ in ResetInventory() }
    var onToggleMeterStyle: (() -> Void)?
    var onToggleResetDisplay: (() -> Void)?

    @State private var hover = HoverPopoverState()

    var body: some View {
        TimelineView(.periodic(from: .now, by: 30)) { context in
            DashboardMetricRow(
                model: line.data.dashboardRow(now: context.date),
                onToggleMeterStyle: line.data.hasMeterStyleToggle ? onToggleMeterStyle : nil,
                onToggleResetDisplay: onToggleResetDisplay,
                valueTooltip: line.data.meterStyleTooltip,
                resetTooltip: line.data.resetTooltip(now: context.date)
            )
        }
        .contentShape(Rectangle())
        .onTapGesture { hover.openDetails() }
        .hoverHighlight(hover.overInline || hover.isPresented)
        .accessibilityAddTraits(.isButton)
        .accessibilityHint("Show each account")
        .hoverDetail(hover) {
            if line.data.showsResetExpiries {
                UnifiedResetsDetail(line: line, resets: resets)
            } else {
                UnifiedLimitDetail(line: line)
            }
        }
        .onDisappear { hover.dismiss() }
    }
}

struct UnifiedLimitDetail: View {
    let line: DashboardLine

    var body: some View {
        TimelineView(.periodic(from: .now, by: 30)) { context in
            VStack(alignment: .leading, spacing: 0) {
                HStack(alignment: .firstTextBaseline, spacing: DashboardGrid.columnGap) {
                    Text(line.data.title)
                        .font(.system(size: 13, weight: .semibold))
                    Spacer(minLength: 0)
                    Text("^[\(line.members.count) Account](inflect: true)")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
                .padding(.bottom, 4)
                ForEach(line.members) { member in
                    DashboardMetricRow(model: row(of: member, now: context.date), account: member.provider)
                }
            }
            .padding(14)
            .frame(width: 310)
        }
    }

    private func row(of member: DashboardLine.Member, now: Date) -> DashboardRowModel {
        var row = member.line.data.dashboardRow(now: now)
        row.label = member.provider.accountName
        return row
    }
}

struct UnifiedResetsDetail: View {
    let line: DashboardLine
    var resets: (String) -> ResetInventory = { _ in ResetInventory() }
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(line.members) { member in
                Text(member.provider.accountName)
                    .font(DashboardGrid.captionFont)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .accountNameStyle(of: member.provider)
                    .padding(.horizontal, 14)
                    .padding(.top, 12)
                    .padding(.bottom, 8)
                let inventory = resets(member.provider.id)
                RateLimitResetsDetail(data: member.line.data, grants: inventory.grants, onRedeem: inventory.onRedeem)
            }
        }
        .padding(.bottom, 14)
        .fixedSize(horizontal: false, vertical: true)
    }
}
