// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct DashboardContentView: View {
    @Environment(AppContainer.self) private var container
    @Environment(LayoutStore.self) private var layout
    @Environment(PopoverState.self) private var popover
    @Environment(WidgetDataStore.self) private var dataStore
    @Binding var reorderLift: ReorderLift?
    @Binding var scrollPosition: ScrollPosition
    var chooseBinary: @MainActor (@escaping @MainActor (URL?) -> Void) -> Void = JackinBinaryPicker.present
    @State private var binaryPickerError: String?

    static let barGap: CGFloat = 7

    var body: some View {
        PopoverScrollView {
            VStack(alignment: .leading, spacing: DashboardGrid.sectionSpacing) {
                if let failure = popover.terminalFailure {
                    terminalFailureBanner(failure)
                }
                widgetContent
            }
            .padding(.horizontal, PanelMetrics.margin)
            .padding(.vertical, Self.barGap)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .scrollPosition($scrollPosition)
        .onChange(of: popover.dashboardTab) { scrollPosition.scrollTo(edge: .top) }
        .onChange(of: container.connectionState) { _, state in
            if state != .notInstalled {
                binaryPickerError = nil
            }
            if state == .noUsageYet {
                popover.isCustomizingMenuBar = false
            }
        }
    }

    private func terminalFailureBanner(_ failure: String) -> some View {
        HStack(alignment: .top, spacing: 6) {
            Text(dataStore.concealed.actionFailure(failure))
                .font(.system(size: 11))
                .foregroundStyle(Theme.notice)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 4)
            Button { popover.clearTerminalFailure() } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 9, weight: .semibold))
                    .foregroundStyle(.secondary)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Dismiss")
        }
        .padding(.horizontal, 4)
        .padding(.bottom, 6)
    }

    @ViewBuilder
    private var widgetContent: some View {
        let bannerState = bannerDisplayState
        if let bannerState {
            bannerCard(for: bannerState)
        }
        if layout.displayGroups.isEmpty {
            if bannerState == nil {
                if container.connectionState == .locating && layout.registry.providers.isEmpty {
                    HStack(spacing: 8) {
                        MotionAwareProgressView(controlSize: .small)
                        Text("Connecting to jackin…")
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 26)
                } else if layout.registry.providers.isEmpty {
                    EmptyDashboardView { popover.showsConnectSheet = true }
                } else {
                    Text("Every metric is hidden. Turn them back on in Accounts.")
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 22)
                }
            }
        } else if bannerState != .noUsageYet || container.hasAccountProblems {
            switch popover.dashboardTab {
            case .priority:
                PriorityDashboardView()
            case .allUsage:
                WidgetGroupedListView(reorderLift: $reorderLift, editingMenuBar: popover.isCustomizingMenuBar)
            }
        }
    }

    private var bannerDisplayState: JackinConnectionState? {
        let state = container.connectionState
        return ConnectionBannerCard.content(for: state) == nil ? nil : state
    }

    private func bannerCard(for state: JackinConnectionState) -> some View {
        let texts = JackinSettingsTexts(scrubber: container.dataStore.concealed.scrubber)
        let scrubbedState: JackinConnectionState = switch state {
        case .failing(let message): .failing(message: texts.failure(message))
        default: state
        }
        return ConnectionBannerCard(
            state: scrubbedState,
            isRefreshing: container.isRefreshingNow,
            detailError: binaryPickerError.map(texts.failure),
            onChooseBinary: pickBinary,
            onOpenSettings: { popover.toggle(.settings) },
            onRefresh: { Task { await container.refreshNow() } }
        )
    }

    private func pickBinary() {
        chooseBinary { url in
            guard let url else { return }
            do throws(JackinConnectionFailure) {
                try container.jackin.commitBinaryPath(url.path)
                binaryPickerError = nil
            } catch {
                binaryPickerError = error.message
            }
        }
    }
}
