// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Observation
import SwiftUI

enum PopoverScreen: Hashable, Sendable {
    case dashboard
    case accounts
    case settings

    var slideRank: Int {
        switch self {
        case .dashboard: 0
        case .accounts: 1
        case .settings: 2
        }
    }
}

enum AccountsPage: Hashable, Sendable {
    case list
    case account(String)
}

enum SettingsTab: Hashable, Sendable, CaseIterable {
    case general, display, alerts, advanced

    var title: String {
        switch self {
        case .general: String(localized: "General")
        case .display: String(localized: "Display")
        case .alerts: String(localized: "Alerts")
        case .advanced: String(localized: "Advanced")
        }
    }

    var symbol: String {
        switch self {
        case .general: "gearshape"
        case .display: "macwindow"
        case .alerts: "bell"
        case .advanced: "terminal"
        }
    }
}

@MainActor
@Observable
final class PopoverState {
    var screen = PopoverScreen.dashboard {
        didSet {
            guard screen != oldValue else { return }
            screenSlideFrom = oldValue
            screenSlideID += 1
            isCustomizingMenuBar = false
            clearTerminalFailure()
            if screen != .accounts {
                customizeProviderID = nil
            }
        }
    }
    private(set) var screenSlideFrom = PopoverScreen.dashboard
    private(set) var screenSlideID = 0
    var customizeProviderID: String?
    var accountsPage: AccountsPage {
        if let customizeProviderID { return .account(customizeProviderID) }
        return .list
    }
    var dashboardTab = DashboardTab.priority {
        didSet {
            if dashboardTab != .allUsage { isCustomizingMenuBar = false }
            if dashboardTab != oldValue { clearTerminalFailure() }
        }
    }
    var isCustomizingMenuBar = false
    var showsConnectSheet = false

    var settingsTab = SettingsTab.general
    var popoverShown = false

    let shareNotice = TransientNotice(timeout: .seconds(2.5))
    let upToDateNotice = TransientNotice(timeout: .seconds(2.5))
    var terminalFailure: String?
    @ObservationIgnored private var terminalAttempt: UInt64 = 0
    @ObservationIgnored var terminalRunner: any TerminalActionRunning = UnavailableTerminalRunner()

    @discardableResult
    func back() -> Bool {
        if isCustomizingMenuBar {
            isCustomizingMenuBar = false
            return true
        }
        if customizeProviderID != nil {
            customizeProviderID = nil
            return true
        }
        guard screen != .dashboard else { return false }
        withAnimation(Motion.modeSwitch) { screen = .dashboard }
        return true
    }

    func toggle(_ target: PopoverScreen) {
        withAnimation(Motion.modeSwitch) { screen = screen == target ? .dashboard : target }
    }

    func openAccounts(_ providerID: String?) {
        withAnimation(Motion.modeSwitch) {
            customizeProviderID = providerID
            screen = .accounts
        }
    }

    func showDashboard(on tab: DashboardTab) {
        isCustomizingMenuBar = false
        dashboardTab = tab
        withAnimation(Motion.modeSwitch) { screen = .dashboard }
    }

    func show(dashboardTab: DashboardTab) {
        self.dashboardTab = dashboardTab
        popoverShown = true
    }

    func reset() {
        isCustomizingMenuBar = false
        showsConnectSheet = false
        if screen != .dashboard { screen = .dashboard }
        settingsTab = .general
        shareNotice.clear()
        upToDateNotice.clear()
        clearTerminalFailure()
    }

    func clearTerminalFailure() {
        terminalAttempt &+= 1
        terminalFailure = nil
    }

    func startTerminalAction(_ action: TerminalAction) {
        terminalAttempt &+= 1
        let attempt = terminalAttempt
        terminalFailure = nil
        terminalRunner.start(action) { [weak self] failure in
            guard let self, self.terminalAttempt == attempt else { return }
            self.terminalFailure = failure.message
        }
    }
}
