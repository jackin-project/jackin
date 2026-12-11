// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class EmptyDashboardTests: XCTestCase {
    func testAnEmptyDashboardSaysWhereAccountsComeFrom() {
        let copy = EmptyDashboardView(connectAccount: {}).copy
        XCTAssertEqual(copy.title, "No Accounts")
        XCTAssertEqual(copy.message, "Accounts that jackin tracks show up here once they report usage.")
    }
}
