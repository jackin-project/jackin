// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct PriorityDashboardView: View {
    @Environment(LayoutStore.self) private var layout
    @Environment(WidgetDataStore.self) private var dataStore
    @Environment(PopoverState.self) private var popover
    @Environment(\.concealsAccountNames) private var concealsAccountNames

    var body: some View {
        TimelineView(.periodic(from: .now, by: 30)) { context in
            PriorityBoardList(
                board: dataStore.priorityBoard(in: layout.displayGroups, now: context.date, concealingAccounts: concealsAccountNames),
                now: context.date,
                onToggleMeterStyle: { dataStore.meterStyle.toggle() },
                onToggleResetDisplay: { dataStore.resetDisplayMode.toggle() },
                onShowAllUsage: { popover.dashboardTab = .allUsage },
                runner: popover.terminalRunner,
                onRefresh: { providerID in Task { await dataStore.refresh(providerID: providerID, force: true) } },
                onHide: { layout.setMetrics($0, shown: false) }
            )
        }
    }
}

struct PriorityBoardList: View {
    let board: PriorityBoard
    let now: Date
    var onToggleMeterStyle: (() -> Void)?
    var onToggleResetDisplay: (() -> Void)?
    var onShowAllUsage: (() -> Void)?
    var runner: (any TerminalActionRunning)?
    var onRefresh: ((String) -> Void)?
    var onHide: (([String]) -> Void)?
    @Environment(\.concealsAccountNames) private var concealsAccountNames

    @State private var expandedSpend: Set<String> = []

    private static let green = Color(nsColor: .systemGreen)
    private static let gaugeSide: CGFloat = 32

    var body: some View {
        VStack(alignment: .leading, spacing: PanelMetrics.margin) {
            summary
            if !board.waiting.isEmpty { waitingSection }
            if !board.notes.isEmpty { notesSection }
            if !board.usedUp.isEmpty { section("Used Up", board.usedUp, row: usedUpRow).opacity(0.5) }
        }
    }

    @ViewBuilder
    private var summary: some View {
        switch board.summary {
        case .waitingForUsage:
            EmptyView()
        case .noReportedLimits:
            VStack(spacing: 4) {
                Text("No Reported Limits")
                    .font(.system(size: 13, weight: .medium))
                allUsageButton
            }
            .frame(maxWidth: .infinity, minHeight: 46)
        case .unavailable:
            if !board.needsAttention.isEmpty { accountNotices }
        case .allClear, .listed:
            VStack(alignment: .leading, spacing: PanelMetrics.margin) {
                if !board.spendFirst.isEmpty { spendFirstSection }
                if !board.attention.isEmpty || board.showsClearRow {
                    section("Running Out", board.attention, showsClearRow: board.attention.isEmpty, row: limitRow)
                }
                if !board.needsAttention.isEmpty { accountNotices }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder
    private var allUsageButton: some View {
        if let onShowAllUsage {
            Button("View All Usage", action: onShowAllUsage)
                .buttonStyle(.link)
                .font(.system(size: 12))
        }
    }

    private var spendFirstSection: some View {
        VStack(alignment: .leading, spacing: 0) {
            sectionLabel("Spend First")
            ForEach(board.spendFirst.rows) { row in
                spendRow(row)
                    .padding(.horizontal, 4)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func spendRow(_ row: SpendFirstRow) -> some View {
        let isExpanded = expandedSpend.contains(row.id)
        let owner = Provider(id: row.id, kind: .other, accountLabel: row.accountLabel)
        return VStack(alignment: .leading, spacing: 0) {
            toggling(onToggleSpend(row.id)) {
                HStack(spacing: 10) {
                    Text("\(row.rank)")
                        .font(.system(size: 13, weight: .medium))
                        .monospacedDigit()
                        .frame(width: Self.gaugeSide, height: Self.gaugeSide)
                        .background(Theme.controlFill, in: Circle())
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(row.spendable)
                            .font(.system(size: 13, weight: .medium))
                        HStack(spacing: 4) {
                            Text(row.providerName)
                            if !row.accountLabel.isEmpty {
                                Text("·")
                                Text(row.accountLabel)
                                    .accountNameStyle(of: owner)
                            }
                        }
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                    }
                    .lineLimit(1)
                    Spacer(minLength: 0)
                    VStack(alignment: .trailing, spacing: 1) {
                        Text(row.run)
                            .font(.system(size: 13, weight: .medium))
                        Text(row.deadline)
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .monospacedDigit()
                    }
                    .lineLimit(1)
                    .fixedSize()
                }
                .frame(height: 46)
                .contentShape(Rectangle())
            }
            if isExpanded { spendDetail(row) }
        }
    }

    private func onToggleSpend(_ id: String) -> () -> Void {
        {
            withAnimation(Motion.spring) {
                if expandedSpend.contains(id) { expandedSpend.remove(id) } else { expandedSpend.insert(id) }
            }
        }
    }

    private func spendDetail(_ row: SpendFirstRow) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(row.recommendation)
                .font(.system(size: 13))
            if row.steps.count > 1 {
                ForEach(row.steps.indices, id: \.self) { index in
                    let step = row.steps[index]
                    VStack(alignment: .leading, spacing: 1) {
                        Text(step.recommendation)
                            .font(.system(size: 13))
                        Text("\(step.spendable) · \(step.deadline)")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
        .padding(.leading, Self.gaugeSide + 10)
        .padding(.bottom, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var accountNotices: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 2) {
                sectionLabel("Needs Attention")
                Image(systemName: "exclamationmark.triangle.fill")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(Theme.notice)
                    .padding(.bottom, 2)
                    .accessibilityHidden(true)
            }
            ForEach(board.needsAttention) { entry in
                noticeRow(entry)
                    .padding(.horizontal, 4)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var notesSection: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(board.notes) { entry in
                noticeRow(entry)
                    .padding(.horizontal, 4)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func noticeRow(_ entry: PriorityBoard.AccountEntry) -> some View {
        let (provider, attention) = (entry.provider, entry.attention)
        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 8) {
                ProviderIcon(id: provider.icon, side: 15, inset: 0.04)
                    .frame(width: 16)
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(provider.displayName)
                        .font(.system(size: 13, weight: .semibold))
                    if let account = provider.labelBesideName {
                        Text(account)
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .accountNameStyle(of: provider)
                    }
                }
                .lineLimit(1)
                Spacer(minLength: 0)
                actionButton(attention)
            }
            .frame(minHeight: 28)
            ForEach(attention.lines(now: now), id: \.self) { line in
                Text(line)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.leading, 24)
            }
        }
        .padding(.bottom, 4)
    }

    @ViewBuilder
    private func actionButton(_ attention: AccountAttention) -> some View {
        if let title = attention.actionTitle {
            switch attention.action {
            case .terminal(let action)?:
                if let runner {
                    Button(title) { perform(action, on: runner) }
                        .controlSize(.small)
                        .disabled(!runner.isAvailable)
                }
            case .refresh(let providerID)?:
                if let onRefresh {
                    Button(title) { onRefresh(providerID) }
                        .controlSize(.small)
                }
            case nil:
                EmptyView()
            }
        }
    }

    private func perform(_ action: TerminalAction, on runner: any TerminalActionRunning) {
        Task { @MainActor in
            do {
                try await runner.run(action)
            } catch {
                AppLog.warn(.lifecycle, "terminal action failed: \(error)")
            }
        }
    }

    private func section(
        _ title: LocalizedStringKey, _ items: [PriorityItem], showsClearRow: Bool = false, row: @escaping (PriorityItem) -> some View
    ) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            sectionLabel(title)
            if showsClearRow { clearRow }
            ForEach(items) { item in
                row(item)
                    .opacity(item.isDimmed ? 0.5 : 1)
                    .padding(.horizontal, 4)
                    .contentShape(Rectangle())
                    .contextMenu { metricMenu(item.line.metricIDs) }
            }
        }
    }

    @ViewBuilder
    private func metricMenu(_ metricIDs: [String]) -> some View {
        if let onHide {
            Button { onHide(metricIDs) } label: {
                Label("Hide", systemImage: "eye.slash")
            }
        }
    }

    private func sectionLabel(_ title: LocalizedStringKey) -> some View {
        Text(title)
            .font(.system(size: 11, weight: .semibold))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 4)
            .padding(.bottom, 2)
            .accessibilityAddTraits(.isHeader)
    }

    @ViewBuilder
    private func toggling(_ action: (() -> Void)?, @ViewBuilder label: () -> some View) -> some View {
        if let action {
            Button(action: action, label: label)
                .buttonStyle(.plain)
        } else {
            label()
        }
    }

    private func callout(_ item: PriorityItem) -> (text: String, color: Color)? {
        item.runOutText(now: now).map { ($0, Theme.severityTextColor(.warning)) }
    }

    private func limitRow(_ item: PriorityItem) -> some View {
        let (provider, data) = (item.provider, item.data)
        return HStack(spacing: 10) {
            PriorityGauge(fraction: data.fraction, severity: item.reason.severity, icon: provider.icon, paceMark: data.paceMark(now: now))
            VStack(alignment: .leading, spacing: 1) {
                Text(data.title)
                    .font(.system(size: 13, weight: .medium))
                accountSubtitle(provider)
            }
            .lineLimit(1)
            Spacer(minLength: 0)
            VStack(alignment: .trailing, spacing: 1) {
                toggling(data.hasMeterStyleToggle ? onToggleMeterStyle : nil) {
                    Text(data.amountText)
                        .font(.system(size: 13, weight: .medium))
                        .monospacedDigit()
                }
                if let callout = callout(item) {
                    Text(callout.text)
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(callout.color)
                        .monospacedDigit()
                } else if let reset = data.compactResetText(now: now) {
                    toggling(onToggleResetDisplay) {
                        Text(reset)
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .monospacedDigit()
                    }
                }
            }
            .lineLimit(1)
            .fixedSize()
        }
        .frame(height: 46)
    }

    private func accountSubtitle(_ provider: Provider) -> some View {
        Text(provider.accountName)
            .accessibilityLabel(provider.accessibleName(concealing: concealsAccountNames))
            .font(.system(size: 11))
            .foregroundStyle(.secondary)
            .accountNameStyle(of: provider)
    }

    private func usedUpRow(_ item: PriorityItem) -> some View {
        HStack(spacing: 8) {
            ProviderIcon(id: item.provider.icon, side: 15, inset: 0.04)
                .frame(width: 16)
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(item.data.title)
                    .font(.system(size: 13))
                accountSubtitle(item.provider)
            }
            .lineLimit(1)
            Spacer(minLength: 0)
            if let note = item.usedUpNote(now: now) {
                toggling(item.data.resetsAt == nil ? nil : onToggleResetDisplay) {
                    Text(note)
                        .font(.system(size: 12))
                        .monospacedDigit()
                        .lineLimit(1)
                        .fixedSize()
                }
            }
        }
        .frame(height: 28)
    }

    private var clearRow: some View {
        HStack(spacing: 10) {
            Image(systemName: "checkmark")
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(Self.green)
                .frame(width: Self.gaugeSide, height: Self.gaugeSide)
                .background(Self.green.opacity(0.16), in: Circle())
            VStack(alignment: .leading, spacing: 1) {
                Text("All Clear")
                    .font(.system(size: 13, weight: .medium))
                Text("Nothing is running out.")
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            }
            Spacer(minLength: 0)
        }
        .frame(height: 46)
        .padding(.horizontal, 4)
        .accessibilityElement(children: .combine)
    }

    private var waitingSection: some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(board.waiting) { provider in
                HStack(spacing: 10) {
                    Circle()
                        .frame(width: Self.gaugeSide, height: Self.gaugeSide)
                    VStack(alignment: .leading, spacing: 6) {
                        Capsule().frame(width: 84, height: 9)
                        Capsule().frame(width: 56, height: 7)
                    }
                    Spacer(minLength: 0)
                    VStack(alignment: .trailing, spacing: 6) {
                        Capsule().frame(width: 48, height: 9)
                        Capsule().frame(width: 32, height: 7)
                    }
                }
                .skeleton()
                .frame(height: 46)
                .padding(.horizontal, 4)
                .accessibilityElement()
                .accessibilityLabel("Waiting for Usage")
                .accessibilityValue(provider.accessibleName(concealing: concealsAccountNames))
            }
        }
    }
}

private struct PriorityGauge: View {
    let fraction: Double
    let severity: WidgetData.MeterSeverity
    let icon: String
    let paceMark: Double?

    private static let lineWidth: CGFloat = 3

    var body: some View {
        ZStack {
            Circle()
                .inset(by: Self.lineWidth / 2)
                .stroke(Theme.meterTrack, lineWidth: Self.lineWidth)
            Circle()
                .inset(by: Self.lineWidth / 2)
                .trim(from: 0, to: fraction)
                .stroke(Theme.severityColor(severity), style: StrokeStyle(lineWidth: Self.lineWidth, lineCap: .round))
                .rotationEffect(.degrees(-90))
            if let paceMark {
                PaceTick(mark: paceMark)
                    .stroke(style: StrokeStyle(lineWidth: 3.5, lineCap: .round))
                    .blendMode(.destinationOut)
                PaceTick(mark: paceMark)
                    .stroke(Theme.paceMark, style: StrokeStyle(lineWidth: 1.5, lineCap: .round))
            }
            ProviderIcon(id: icon, side: 16, inset: 0.04)
        }
        .compositingGroup()
        .frame(width: 32, height: 32)
        .accessibilityHidden(true)
    }
}

private struct PaceTick: Shape {
    let mark: Double

    func path(in rect: CGRect) -> Path {
        let angle = mark * 2 * .pi
        func point(_ radius: CGFloat) -> CGPoint {
            CGPoint(x: rect.midX + radius * sin(angle), y: rect.midY - radius * cos(angle))
        }
        var path = Path()
        path.move(to: point(rect.width / 2 - 4.25))
        path.addLine(to: point(rect.width / 2 + 0.75))
        return path
    }
}
