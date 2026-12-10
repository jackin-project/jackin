// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class DefaultTabTests: XCTestCase {
    func testColdLaunchAndReopenUseTheDefaultEvenAfterAnotherTabWasSelected() {
        let defaults = isolatedDefaults()
        let popover = PopoverState()

        popover.show(dashboardTab: .allUsage)
        popover.show(dashboardTab: .preferred(in: defaults))
        XCTAssertEqual(popover.dashboardTab, .priority)

        defaults.set(DashboardTab.allUsage.rawValue, forKey: DashboardTab.defaultKey)
        popover.dashboardTab = .priority
        popover.show(dashboardTab: .preferred(in: defaults))
        XCTAssertEqual(popover.dashboardTab, .allUsage)
    }

    func testClosingThePanelReturnsSettingsToItsFirstTab() {
        let popover = PopoverState()
        popover.settingsTab = .alerts
        popover.reset()
        XCTAssertEqual(popover.settingsTab, .general)
    }

    func testBackGoesFromAnAccountToTheAccountsList() {
        let popover = PopoverState()
        popover.openAccounts(nil)
        popover.customizeProviderID = "claude@1"

        XCTAssertTrue(popover.back())
        XCTAssertNil(popover.customizeProviderID)
        XCTAssertEqual(popover.screen, .accounts)

        popover.openAccounts("claude@1")
        XCTAssertEqual(popover.customizeProviderID, "claude@1")
        popover.screen = .dashboard
        XCTAssertNil(popover.customizeProviderID, "leaving Accounts forgets the account")
    }
}
