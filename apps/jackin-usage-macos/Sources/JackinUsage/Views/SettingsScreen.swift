// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import KeyboardShortcuts
import SwiftUI

struct SettingsScreen: View {
    var openURL: (URL) -> Void = { _ = NSWorkspace.shared.open($0) }
    var notifications = AppNotifications.shared

    @Environment(AppContainer.self) private var container
    @Environment(PopoverState.self) private var popover
    @Environment(WidgetDataStore.self) private var dataStore
    @Environment(LayoutStore.self) private var layout
    @AppStorage(AppearanceSetting.key) private var appearance = AppearanceSetting.system
    @AppStorage(TimeFormatSetting.key) private var timeFormat = TimeFormatSetting.auto
    @AppStorage(DashboardTab.defaultKey) private var defaultTab = DashboardTab.priority
    @AppStorage(PaceMilestone.critical.settingKey) private var criticalAlert = false
    @AppStorage(PaceMilestone.warning.settingKey) private var warningAlert = false
    @AppStorage(PaceMilestone.burningFast.settingKey) private var burningFastAlert = false
    @AppStorage(PaceMilestone.useItOrLoseIt.settingKey) private var useItOrLoseIt = false
    @AppStorage(LogLevelSetting.key) private var logLevel = LogLevelSetting.info
    @State private var launchAtLogin = LaunchAtLoginSetting()
    @State private var notificationsDenied = false
    @State private var scrollPosition = ScrollPosition(edge: .top)

    private static let formRowInset: CGFloat = 20
    private static let alertColumnWidth: CGFloat = 56

    var body: some View {
        Form {
            switch popover.settingsTab {
            case .general: generalTab
            case .display: displayTab
            case .alerts: alertsTab
            case .advanced: advancedTab
            }
        }
        .formStyle(.grouped)
        .scrollContentBackground(.hidden)
        .scrollIndicators(.never)
        .contentMargins(.horizontal, PanelMetrics.margin - Self.formRowInset, for: .scrollContent)
        .contentMargins(.top, DashboardContentView.barGap - Self.formRowInset, for: .scrollContent)
        .contentMargins(.bottom, PanelMetrics.margin - Self.formRowInset, for: .scrollContent)
        .scrollPosition($scrollPosition)
        .onChange(of: popover.settingsTab) { scrollPosition.scrollTo(edge: .top) }
        .onChange(of: popover.screen, initial: true) { _, screen in
            if screen == .settings {
                scrollPosition.scrollTo(edge: .top)
                launchAtLogin.refreshStatus()
                Task { await container.connection.refresh(with: container.jackin.connection) }
                if criticalAlert || warningAlert || burningFastAlert || useItOrLoseIt { checkNotificationPermission() }
            }
        }
    }

    @ViewBuilder
    private var generalTab: some View {
        Section {
            Toggle("Launch at Login", isOn: Binding(
                get: { launchAtLogin.isEnabled },
                set: { launchAtLogin.update(to: $0) }
            ))
            picker("Default Tab", selection: $defaultTab, options: DashboardTab.allCases.map { ($0, $0.label) })
            LabeledContent("Global Shortcut") {
                KeyboardShortcuts.Recorder(for: .togglePopover)
                    .disabled(popover.screen != .settings)
            }
        } footer: {
            if let errorMessage = launchAtLogin.errorMessage {
                SettingsNote(errorMessage)
            }
        }
        .onChange(of: defaultTab) { _, newValue in popover.dashboardTab = newValue }
        Section("Appearance") {
            picker("Theme", selection: $appearance, options: AppearanceSetting.allCases.map { ($0, $0.label) })
                .onChange(of: appearance) { AppearanceSetting.applyCurrent() }
            picker("Time Format", selection: $timeFormat, options: TimeFormatSetting.allCases.map { ($0, $0.label) })
        }
        JackinSettingsSection()
    }

    @ViewBuilder
    private var displayTab: some View {
        @Bindable var dataStore = dataStore
        @Bindable var layout = layout
        Section("Usage") {
            picker("Show Usage As", selection: $dataStore.meterStyle, options: WidgetDisplayMode.allCases.map { ($0, $0.label) })
            picker("Reset Times", selection: $dataStore.resetDisplayMode, options: ResetDisplayMode.allCases.map { ($0, $0.label) })
            Toggle(isOn: $dataStore.showsPaceMarks) {
                titled("Pace Marks", info: "Where usage would be at an even pace")
            }
        }
        Section("Menu Bar") {
            picker("Max Accounts Shown", selection: $layout.menuBarLimit, options: MenuBarLimit.allCases.map { ($0, $0.label) })
            Toggle("Show Priority Only", isOn: $layout.menuBarPriorityOnly)
        }
        Section {
            ForEach(layout.unifiableKinds, id: \.self) { kind in
                Toggle(isOn: Binding(
                    get: { layout.unifiesAccounts(of: kind) },
                    set: { unifies in withAnimation(Motion.spring) { _ = layout.setUnifiesAccounts(unifies, of: kind) } }
                )) {
                    HStack(spacing: 8) {
                        ProviderIcon(id: kind.rawValue, side: 16, inset: 0.04)
                        Text(kind.displayName)
                    }
                }
            }
        } header: {
            titled("Unify Accounts", info: "Show usage limits as if all accounts were one")
        }
    }

    @ViewBuilder
    private var alertsTab: some View {
        @Bindable var dataStore = dataStore
        Section("Thresholds") {
            levelPicker("Warning", severity: .warning, selection: $dataStore.priorityLimits.warning, options: PriorityLimits.warningOptions)
            levelPicker("Critical", severity: .critical, selection: $dataStore.priorityLimits.critical, options: PriorityLimits.criticalOptions)
            spendLeadPicker(selection: $dataStore.spendLeadHours)
        }
        Section {
            alertRow("Warning", info: "When a limit turns into a priority", priority: nil, notify: $warningAlert) {
                severityDot(.warning)
            }
            alertRow("Critical", info: "When a limit turns critically low", priority: nil, notify: $criticalAlert) {
                severityDot(.critical)
            }
            alertRow("Burning Fast", info: "Will run out before it resets", priority: $dataStore.showsBurningFast, notify: $burningFastAlert) {
                Image(systemName: "flame.fill")
                    .font(.system(size: 9))
                    .foregroundStyle(Theme.severityColor(.warning))
            }
            alertRow("Use It or Lose It", info: "A spend deadline is close", priority: nil, notify: $useItOrLoseIt) {
                Image(systemName: "hourglass.tophalf.filled")
                    .font(.system(size: 9))
                    .foregroundStyle(Theme.severityColor(.normal))
            }
        } header: {
            HStack {
                Text("Alerts")
                Spacer()
                ForEach([String(localized: "Priority"), String(localized: "Notify")], id: \.self) {
                    Text($0)
                        .fontWeight(.regular)
                        .foregroundStyle(.secondary)
                        .frame(width: Self.alertColumnWidth)
                }
            }
        } footer: {
            if notificationsDenied {
                notificationSettingsButton
            }
        }
    }

    static func notificationSettingsURL(bundleIdentifier: String?) -> URL? {
        var components = URLComponents()
        components.scheme = "x-apple.systempreferences"
        components.path = "com.apple.Notifications-Settings.extension"
        components.queryItems = [URLQueryItem(name: "id", value: bundleIdentifier ?? AppLog.subsystem)]
        return components.url
    }

    var notificationSettingsButton: some View {
        Button {
            if let url = Self.notificationSettingsURL(bundleIdentifier: Bundle.main.bundleIdentifier) { openURL(url) }
            (NSApp.keyWindow as? MenuBarPanel)?.onDismiss?()
        } label: {
            Text("Notifications are off for Jackin Usage in \(Text("System Settings").foregroundColor(.accentColor)).")
                .font(.system(size: 11))
                .foregroundStyle(Theme.notice)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder
    private var advancedTab: some View {
        @Bindable var hideFromScreenShare = container.hideFromScreenShare
        Section {
            Toggle(isOn: $hideFromScreenShare.isEnabled) {
                titled("Privacy Mode", info: "Hide usage and account names")
            }
        } header: {
            Text("Privacy")
        }
        Section {
            Picker(selection: $logLevel) {
                ForEach(LogLevelSetting.allCases, id: \.self) { Text($0.label).tag($0) }
            } label: {
                titled("Log Level", info: "How much detail Jackin Usage writes to the macOS log. Choose Debug while you reproduce a problem.")
            }
        } header: {
            Text("Debug")
        }
    }

    private func picker<Value: Hashable>(_ label: LocalizedStringKey, selection: Binding<Value>, options: [(Value, String)]) -> some View {
        Picker(label, selection: selection) {
            ForEach(options, id: \.0) { Text($0.1).tag($0.0) }
        }
    }

    private func levelPicker(_ title: LocalizedStringKey, severity: WidgetData.MeterSeverity, selection: Binding<Int>, options: [Int]) -> some View {
        Picker(selection: selection) {
            ForEach(options, id: \.self) { Text("\($0)% left").tag($0) }
        } label: {
            HStack(spacing: 8) {
                severityDot(severity)
                Text(title)
            }
        }
    }

    private func spendLeadPicker(selection: Binding<Int>) -> some View {
        Picker(selection: selection) {
            ForEach(WidgetDataStore.spendLeadOptions, id: \.self) { Text("\($0) h before deadline").tag($0) }
        } label: {
            HStack(spacing: 8) {
                Image(systemName: "hourglass.tophalf.filled")
                    .font(.system(size: 9))
                    .foregroundStyle(Theme.severityColor(.normal))
                    .frame(width: 8)
                titled("Spend First", info: "How long before a spend deadline it counts as close")
            }
        }
    }

    private func severityDot(_ severity: WidgetData.MeterSeverity) -> some View {
        Circle().fill(Theme.severityColor(severity)).frame(width: 8, height: 8)
    }

    private func alertRow(
        _ title: LocalizedStringResource, info: LocalizedStringResource, priority: Binding<Bool>?, notify: Binding<Bool>, @ViewBuilder mark: () -> some View
    ) -> some View {
        HStack {
            HStack(spacing: 8) {
                mark().frame(width: 8)
                titled(title, info: info)
            }
            Spacer()
            Toggle(String(localized: "\(String(localized: title)) in Priority"), isOn: priority ?? .constant(true))
                .disabled(priority == nil)
                .frame(width: Self.alertColumnWidth)
            Toggle(String(localized: "Notify About \(String(localized: title))"), isOn: notify)
                .frame(width: Self.alertColumnWidth)
                .onChange(of: notify.wrappedValue) { _, enabled in
                    if enabled { checkNotificationPermission() }
                }
        }
        .toggleStyle(.switch)
        .labelsHidden()
    }

    private func titled(_ title: LocalizedStringResource, info: LocalizedStringResource) -> some View {
        SettingsTitle(title, info: info)
    }

    private func checkNotificationPermission() {
        Task { notificationsDenied = await !notifications.requestAuthorization() }
    }
}

struct SettingsTitle: View {
    let title: LocalizedStringResource
    let info: LocalizedStringResource

    init(_ title: LocalizedStringResource, info: LocalizedStringResource) {
        self.title = title
        self.info = info
    }

    var body: some View {
        HStack(spacing: 4) {
            Text(title)
            Image(systemName: "info.circle")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .hoverTooltip(String(localized: info))
        }
    }
}

private struct SettingsNote: View {
    let text: String

    init(_ text: String) {
        self.text = text
    }

    var body: some View {
        Text(text)
            .font(.system(size: 11))
            .foregroundStyle(Theme.notice)
            .fixedSize(horizontal: false, vertical: true)
    }
}
