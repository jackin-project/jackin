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
}
