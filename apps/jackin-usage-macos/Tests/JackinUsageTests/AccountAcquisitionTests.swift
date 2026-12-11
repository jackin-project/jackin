// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class AccountAcquisitionTests: XCTestCase {
    func testAcquisitionGlyphsAndTooltips() {
        XCTAssertNil(AccountHealth.Acquisition.polledApi.symbol)
        XCTAssertNil(AccountHealth.Acquisition.unknown.symbol)
        XCTAssertEqual(AccountHealth.Acquisition.pushStatusLine.symbol, "antenna.radiowaves.left.and.right")
        XCTAssertEqual(AccountHealth.Acquisition.browserCapture.symbol, "globe")
        XCTAssertEqual(AccountHealth.Acquisition.pushStatusLine.tooltip, "Pushed by the Antigravity status line")
        XCTAssertEqual(AccountHealth.Acquisition.browserCapture.tooltip, "Captured through the browser extension (valid 24 h)")
        XCTAssertEqual(AccountHealth.Acquisition.polledApi.tooltip, "Updated by jackin")
        XCTAssertFalse(AccountStatus(acquisition: .polledApi).isShowing)
        XCTAssertTrue(AccountStatus(acquisition: .browserCapture).isShowing)
    }
}
