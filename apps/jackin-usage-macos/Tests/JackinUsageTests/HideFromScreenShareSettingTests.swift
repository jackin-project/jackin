// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class HideFromScreenShareSettingTests: XCTestCase {
    func testUsageIsConcealedOnlyWhileTheSettingIsOn() {
        let setting = HideFromScreenShareSetting(defaults: isolatedDefaults())
        XCTAssertFalse(setting.isEnabled, "off by default")
        XCTAssertFalse(setting.isConcealing)

        setting.isEnabled = true
        XCTAssertTrue(setting.isConcealing)

        setting.isEnabled = false
        XCTAssertFalse(setting.isConcealing, "turning it off shows usage at once")
    }

    func testTheSettingReadsAndWritesItsSavedKey() {
        let defaults = isolatedDefaults()
        defaults.set(true, forKey: "hideUsageWhileScreenSharing")
        let setting = HideFromScreenShareSetting(defaults: defaults)
        XCTAssertTrue(setting.isEnabled)
        XCTAssertTrue(setting.isConcealing, "a saved setting conceals from launch")

        setting.isEnabled = false
        XCTAssertEqual(defaults.object(forKey: "hideUsageWhileScreenSharing") as? Bool, false)
    }

    func testTurningPrivacyModeOnWithdrawsWhatWasAlreadyShown() {
        var withdrawals = 0
        let setting = HideFromScreenShareSetting(defaults: isolatedDefaults()) { withdrawals += 1 }
        setting.isEnabled = true
        setting.isEnabled = true
        XCTAssertEqual(withdrawals, 1)
        setting.isEnabled = false
        XCTAssertEqual(withdrawals, 1, "turning it off shows nothing new to withdraw")
        setting.isEnabled = true
        XCTAssertEqual(withdrawals, 2)
    }

    func testLaunchingWithPrivacyModeAlreadyOnWithdrawsNotificationsDeliveredBefore() {
        let defaults = isolatedDefaults()
        var withdrawals = 0
        _ = HideFromScreenShareSetting(defaults: defaults) { withdrawals += 1 }
        XCTAssertEqual(withdrawals, 0, "off at launch leaves delivered notifications alone")

        defaults.set(true, forKey: HideFromScreenShareSetting.key)
        _ = HideFromScreenShareSetting(defaults: defaults) { withdrawals += 1 }
        XCTAssertEqual(withdrawals, 1)
    }
}
