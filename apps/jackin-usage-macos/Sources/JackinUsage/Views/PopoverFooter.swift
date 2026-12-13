// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

struct PopoverFooter: View {
    @Environment(AppContainer.self) private var container
    @Environment(PopoverState.self) private var popover
    @Environment(WidgetDataStore.self) private var dataStore
    @Environment(LayoutStore.self) private var layout
    let screen: PopoverScreen

    @ViewBuilder
    var body: some View {
        Group {
            if screen == .dashboard {
                HStack(alignment: .center, spacing: 6) {
                    footerIdentity
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if popover.dashboardTab == .allUsage {
                        if showsDashboardContent { customizeButton }
                    } else if !dataStore.concealed.spendFirst.isEmpty {
                        copyPriorityButton
                    }
                    optionsMenu
                }
            } else if screen == .accounts, popover.accountsPage == .list {
                connectAccountButton
                    .transition(.asymmetric(insertion: .opacity.animation(Motion.navigation), removal: .identity))
            } else {
                EmptyView()
            }
        }
        .frame(minHeight: 26)
        .padding(.horizontal, PanelMetrics.margin)
        .padding(.top, DashboardContentView.barGap)
        .padding(.bottom, PanelMetrics.margin)
        .frame(maxWidth: .infinity)
        .overlay(alignment: .top) {
            if screen == .dashboard {
                if let id = popover.shareNotice.id {
                    noticePill(String(localized: "Copied to clipboard"))
                        .id(id)
                        .transition(.scale(scale: 0.85).combined(with: .opacity))
                        .offset(y: -34)
                } else if let id = popover.upToDateNotice.id {
                    noticePill(String(localized: "Already up to date"))
                        .id(id)
                        .transition(.scale(scale: 0.85).combined(with: .opacity))
                        .offset(y: -34)
                }
            }
        }
        .animation(Motion.spring, value: popover.shareNotice.id)
        .animation(Motion.spring, value: popover.upToDateNotice.id)
    }

    private var connectAccountButton: some View {
        Button { popover.showsConnectSheet = true } label: {
            Text("Connect Account")
                .frame(maxWidth: .infinity)
        }
        .buttonStyle(.borderedProminent)
        .controlSize(.large)
    }

    private var copyPriorityButton: some View {
        Button {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(dataStore.concealed.priorityCopyText, forType: .string)
            popover.shareNotice.present()
        } label: {
            Image(systemName: "doc.on.doc")
                .font(.system(size: 12, weight: .semibold))
                .frame(width: 26, height: 26)
                .background(Theme.controlFill, in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Copy Priority")
    }

    private var customizeButton: some View {
        let editing = popover.isCustomizingMenuBar
        return Button { popover.isCustomizingMenuBar.toggle() } label: {
            ZStack {
                Label("Customize", systemImage: "switch.2")
                    .labelStyle(.titleAndIcon)
                    .opacity(editing ? 0 : 1)
                Text("Done")
                    .foregroundStyle(.white)
                    .opacity(editing ? 1 : 0)
            }
            .font(.system(size: 12, weight: .medium))
            .padding(.horizontal, 8)
            .frame(height: 26)
            .background(editing ? Color.accentColor : Theme.controlFill, in: Capsule())
            .contentShape(Capsule())
            .animation(Motion.modeSwitch, value: editing)
        }
        .buttonStyle(.plain)
        .fixedSize()
        .accessibilityLabel(editing ? Text("Done") : Text("Customize Menu Bar"))
    }

    private var optionsMenu: some View {
        Menu {
            Button { popover.toggle(.accounts) } label: {
                Label("Accounts", systemImage: "person.crop.circle")
            }
            .keyboardShortcut(.return, modifiers: [])

            Button { popover.toggle(.settings) } label: {
                Label("Settings", systemImage: "gearshape")
            }
            .keyboardShortcut(",")

            Divider()

            Link(destination: URL(string: "https://github.com/jackin-project/jackin/issues/new/choose")!) {
                Label("Report an Issue…", systemImage: "ladybug")
            }

            Button { AboutPanel.present(info: container.connection.info) } label: {
                Label("About Jackin Usage", systemImage: "info.circle")
            }
            Button(role: .destructive) { NSApplication.shared.terminate(nil) } label: {
                Label("Quit Jackin Usage", systemImage: "power")
            }
            .keyboardShortcut("q")
        } label: {
            Image(systemName: "gearshape")
                .font(.system(size: 13, weight: .semibold))
                .frame(width: 26, height: 26)
                .background(Theme.controlFill, in: Circle())
                .contentShape(Circle())
        }
        .menuStyle(.button)
        .buttonStyle(.plain)
        .menuIndicator(.hidden)
        .fixedSize()
        .accessibilityLabel("Options")
    }

    private func noticePill(_ text: String) -> some View {
        HStack(spacing: 5) {
            Image(systemName: "checkmark.circle.fill")
                .font(.system(size: 11, weight: .semibold))
            Text(text)
                .font(.system(size: 12, weight: .semibold))
        }
        .foregroundStyle(Theme.positive)
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(.regularMaterial, in: Capsule())
        .overlay(Capsule().strokeBorder(.separator, lineWidth: 0.5))
        .shadow(color: .black.opacity(0.12), radius: 6, y: 2)
    }

    private var showsDashboardContent: Bool {
        !layout.displayGroups.isEmpty && (container.connectionState != .noUsageYet || container.hasAccountProblems)
    }

    private var footerIdentity: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Jackin Usage \(AppInfo.version)")
            if showsDashboardContent { nextUpdateButton }
        }
        .lineLimit(1)
        .minimumScaleFactor(0.85)
        .font(.caption2)
        .foregroundStyle(.secondary)
    }

    private var nextUpdateButton: some View {
        Button {
            refreshNow()
        } label: {
            TimelineView(.periodic(from: .now, by: 1)) { context in
                HStack(spacing: 5) {
                    Text(updateStatusText(now: context.date))
                        .monospacedDigit()
                        .contentTransition(.numericText())
                    if isUpdating {
                        MotionAwareProgressView(controlSize: .mini)
                    }
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .keyboardShortcut("r", modifiers: .command)
        .hoverTooltip(String(localized: "Refresh now (⌘R)"))
        .disabled(isUpdating)
    }

    private var isUpdating: Bool {
        container.isRefreshingNow || !dataStore.refreshingProviderIDs.isEmpty
    }

    private func refreshNow() {
        guard !isUpdating else { return }
        Task { await container.refreshNow() }
    }

    private func updateStatusText(now: Date) -> String {
        Self.updateStatusText(
            now: now,
            lastRefreshAt: dataStore.lastRefreshAt,
            interval: container.jackin.refreshInterval.interval,
            isUpdating: isUpdating
        )
    }

    nonisolated static func updateStatusText(
        now: Date,
        lastRefreshAt: Date?,
        interval: TimeInterval,
        isUpdating: Bool
    ) -> String {
        if isUpdating { return String(localized: "Updating…") }
        let base = lastRefreshAt ?? now
        let remaining = max(0, base.addingTimeInterval(interval).timeIntervalSince(now))
        let totalSeconds = Int(remaining.rounded(.up))
        if totalSeconds >= 60 {
            let minutes = Int((Double(totalSeconds) / 60).rounded(.up))
            return String(localized: "Next update in \(minutes)m")
        }
        return String(localized: "Next update in \(totalSeconds)s")
    }
}
