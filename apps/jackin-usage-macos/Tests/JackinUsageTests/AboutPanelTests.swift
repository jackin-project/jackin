// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class AboutPanelTests: XCTestCase {
    func testTheAboutTextCarriesTheDerivationNoticeOnce() {
        let about = AboutPanel.text(info: nil, appVersion: "1.2.3")
        XCTAssertEqual(about.title, "Jackin Usage")
        XCTAssertEqual(about.appVersion, "1.2.3")
        let notice = AboutPanel.derivationNotice
        XCTAssertTrue(about.notices.contains(notice))
        XCTAssertEqual(about.credits.components(separatedBy: notice).count - 1, 1)
        XCTAssertEqual(notice.count, 139)
        XCTAssertTrue(notice.hasPrefix("Jackin Usage is derived from "))
        XCTAssertTrue(notice.contains(" by Robin Ebers (MIT). It is not the official "))
        XCTAssertTrue(notice.hasSuffix(" and is not affiliated with or endorsed by it."))
    }

    func testTheAboutTextCreditsKeyboardShortcuts() {
        let credits = AboutPanel.text(info: nil).credits
        XCTAssertTrue(credits.contains("KeyboardShortcuts"))
        XCTAssertTrue(credits.contains("Sindre Sorhus"))
        XCTAssertTrue(credits.contains("MIT"))
    }

    func testTheAboutTextShowsTheDetectedJackinVersionAndSchema() {
        let about = AboutPanel.text(info: JackinConnectionInfo(version: "0.9.0", schema: 3))
        XCTAssertEqual(about.jackinLine, "jackin 0.9.0 · schema 3")
        XCTAssertTrue(about.credits.hasPrefix("jackin 0.9.0 · schema 3"))
    }

    func testTheAboutTextSaysSoWhenJackinIsNotDetected() {
        XCTAssertEqual(AboutPanel.text(info: nil).jackinLine, "jackin not detected")
    }
}
