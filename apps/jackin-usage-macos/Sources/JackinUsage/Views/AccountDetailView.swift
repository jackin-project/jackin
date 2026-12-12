// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct AccountDetailView: View {
    @Environment(AppContainer.self) private var container
    @Environment(LayoutStore.self) private var layout
    @Environment(WidgetDataStore.self) private var dataStore
    @Environment(AccountDetailsStore.self) private var details
    let providerID: String
    @Binding var reorderLift: ReorderLift?
    let frameStore: ReorderFrameStore

    @State private var failure: String?

    private var accountUUID: UUID? { container.account(cardID: providerID)?.id }
    private var usage: ConcealedUsage { dataStore.concealed }

    private var detailAttention: AccountAttention? {
        if let attention = usage.health(for: providerID).flatMap({ AccountAttention.make($0, now: Date()) }) {
            return attention
        }
        guard let detailsNotice = accountUUID.flatMap({ details.notice(for: $0, in: usage) }) else {
            return nil
        }
        return AccountAttention(
            providerID: providerID,
            note: .notice,
            message: detailsNotice,
            countsAsAttention: false
        )
    }

    var body: some View {
        if layout.provider(id: providerID) != nil {
            VStack(alignment: .leading, spacing: PanelMetrics.sectionSpacing) {
                caption
                if let attention = detailAttention {
                    ProblemCard(
                        attention: attention,
                        runner: container.terminalRunner,
                        onRefresh: { id in Task { await dataStore.refresh(providerID: id, force: true) } },
                        onFailure: { failure = $0.message }
                    )
                }
                metricsCard
                historySection
                detailsSection
                AccountActionsCard(providerID: providerID, runner: container.terminalRunner, failure: $failure)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .task(id: providerID) {
                if let accountUUID { await details.load(accountUUID) }
            }
        } else {
            EmptyView()
        }
    }

    @ViewBuilder
    private var caption: some View {
        let status = AccountStatus(acquisition: usage.health(for: providerID)?.acquisition)
        let plan = usage.plan(for: providerID)
        if plan != nil || status.isShowing {
            HStack(spacing: 6) {
                status.acquisitionGlyph
                Spacer(minLength: DashboardGrid.columnGap)
                if let plan { PlanBadge(plan: plan) }
            }
            .frame(height: DashboardGrid.captionHeight)
            .padding(.horizontal, 4)
        }
    }

    @ViewBuilder
    private var historySection: some View {
        let rows = accountUUID.flatMap { id in layout.provider(id: providerID).map { details.historyRows(for: id, provider: $0) } } ?? []
        if !rows.isEmpty {
            VStack(alignment: .leading, spacing: 0) {
                SectionLabel("History")
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(rows) { row in
                        DashboardLiveRow(line: row.line, breakdown: row.breakdown)
                    }
                }
                .padding(.horizontal, DashboardGrid.cardPadding)
                .padding(.top, DashboardGrid.cardTopPadding)
                .padding(.bottom, DashboardGrid.cardBottomPadding)
                .frame(maxWidth: .infinity, alignment: .leading)
                .cardSurface()
            }
        }
    }

    private var detailLines: [String] {
        guard let accountUUID else { return [] }
        var lines = details.lines(for: accountUUID, in: usage)
        if detailAttention?.note != .notice, let noticeLine = details.notice(for: accountUUID, in: usage) {
            lines.append(noticeLine)
        }
        if let keyTypeLine = details.keyType(for: accountUUID, in: usage) {
            lines.append(usage.scrub("Key type: \(keyTypeLine)"))
        }
        if let capLine = details.extraUsageCap(for: accountUUID, in: usage) {
            lines.append(usage.scrub("Pay-as-you-go cap: \(capLine)"))
        }
        return lines
    }

    @ViewBuilder
    private var detailsSection: some View {
        let lines = detailLines
        switch accountUUID.flatMap({ details.status(for: $0) }) {
        case .loaded? where !lines.isEmpty:
            VStack(alignment: .leading, spacing: 0) {
                SectionLabel("Details")
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                        Text(line)
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                .padding(12)
                .cardSurface()
            }
        case .loading?:
            HStack(spacing: 6) {
                SectionLabel("Details")
                MotionAwareProgressView(controlSize: .mini)
            }
        case .failed?:
            Text(accountUUID.flatMap { details.failure(for: $0, in: usage) } ?? "")
                .font(.system(size: 11))
                .foregroundStyle(Theme.notice)
                .padding(.horizontal, 4)
        default:
            EmptyView()
        }
    }

    @ViewBuilder
    private var metricsCard: some View {
        let metrics = layout.orderedSupportedMetrics(for: providerID)
        if !metrics.isEmpty {
            VStack(spacing: 0) {
                ForEach(metrics, id: \.id) { metric in
                    metricRow(metric)
                }
            }
            .cardSurface()
        }
    }

    private func metricRow(_ metric: WidgetDescriptor) -> some View {
        AccountMetricRow(
            title: usage.scrub(usage.data(for: metric).title),
            isShown: Binding(
                get: { layout.isMetricShown(metric.id) },
                set: { layout.setMetric(metric.id, shown: $0) }
            ),
            grip: { ReorderGrip().highPriorityGesture(metricDragGesture(for: metric)) }
        )
        .opacity(reorderLift?.id == metric.id ? 0 : 1)
        .reorderFrame(id: metric.id)
    }

    private func metricDragGesture(for metric: WidgetDescriptor) -> some Gesture {
        reorderDragGesture(
            id: metric.id,
            frameStore: frameStore,
            lift: $reorderLift,
            preview: {
                AccountMetricRow(
                    title: usage.scrub(usage.data(for: metric).title),
                    isShown: .constant(layout.isMetricShown(metric.id))
                ) { ReorderGrip() }
                    .liftedRowSurface()
            },
            orderedIDs: { layout.orderedSupportedMetrics(for: providerID).map(\.id) },
            reorder: { layout.reorderMetric(dragged: metric.id, target: $0, in: providerID) }
        )
    }
}

struct ProblemCard: View {
    let attention: AccountAttention
    var runner: (any TerminalActionRunning)?
    var onRefresh: ((String) -> Void)?
    var onFailure: @MainActor (TerminalActionFailure) -> Void = { _ in }

    var body: some View {
        let lines = attention.lines(now: Date())
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: attention.countsAsAttention ? "exclamationmark.triangle.fill" : "info.circle.fill")
                .foregroundStyle(attention.countsAsAttention ? Theme.notice : AnyShapeStyle(.secondary))
                .font(.system(size: 13))
            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(lines.enumerated()), id: \.offset) { index, line in
                    Text(line)
                        .font(.system(size: index == 0 ? 13 : 11))
                        .foregroundStyle(index == 0 ? Color.primary : Color.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: 8)
            AttentionActionButton(attention: attention, runner: runner, onRefresh: onRefresh, onFailure: onFailure)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .cardSurface()
    }
}

struct AccountMetricRow<Grip: View>: View {
    let title: String
    @Binding var isShown: Bool
    @ViewBuilder var grip: Grip

    var body: some View {
        HStack(spacing: 10) {
            grip
            Text(title)
            Spacer(minLength: 8)
            Toggle(title, isOn: $isShown)
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.small)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, PanelMetrics.controlRowPadding)
    }
}
