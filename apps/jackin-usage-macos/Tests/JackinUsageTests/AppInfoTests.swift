// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class AppInfoTests: XCTestCase {
    func testPrefersDisplayVersionOverBundleShortVersion() {
        let dict: [String: Any] = [
            "CFBundleShortVersionString": "0.1.0",
            "JackinUsageDisplayVersion": "0.1.0-dev (50a6115a)",
        ]
        XCTAssertEqual(AppInfo.version(from: dict), "0.1.0-dev (50a6115a)")
        let about = AboutPanel.text(info: nil, appVersion: AppInfo.version(from: dict))
        XCTAssertEqual(about.appVersion, "0.1.0-dev (50a6115a)")
    }

    func testFallsBackToBundleShortVersionWhenDisplayVersionBlankOrAbsent() {
        XCTAssertEqual(AppInfo.version(from: ["CFBundleShortVersionString": "0.1.0"]), "0.1.0")
        XCTAssertEqual(
            AppInfo.version(from: [
                "CFBundleShortVersionString": "0.1.0",
                "JackinUsageDisplayVersion": "   ",
            ]),
            "0.1.0"
        )
    }

    func testFallsBackToDevWhenMissing() {
        XCTAssertEqual(AppInfo.version(from: nil), "dev")
        XCTAssertEqual(AppInfo.version(from: [:]), "dev")
    }
}
