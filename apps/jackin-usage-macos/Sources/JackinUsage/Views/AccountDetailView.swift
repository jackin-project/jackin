// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct AccountDetailView: View {
    @Environment(LayoutStore.self) private var layout
    @Environment(WidgetDataStore.self) private var dataStore
    let providerID: String
    @Binding var reorderLift: ReorderLift?
    let frameStore: ReorderFrameStore

    var body: some View {
        if layout.provider(id: providerID) != nil {
            VStack(alignment: .leading, spacing: PanelMetrics.sectionSpacing) {
                if let problem = dataStore.concealed.problem(for: providerID) {
                    ProblemCard(message: problem)
                }
                metricsCard
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } else {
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
            title: metric.title,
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
                    title: metric.title,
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
    let message: String

    var body: some View {
        Label {
            Text(message)
                .fixedSize(horizontal: false, vertical: true)
        } icon: {
            Image(systemName: "exclamationmark.triangle.fill")
                .foregroundStyle(Theme.notice)
        }
        .font(.system(size: 13))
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
