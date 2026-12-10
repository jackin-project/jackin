// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class AccountNameConcealmentTests: XCTestCase {
    func testSpokenNameLeavesTheAccountOutWhilePrivacyModeIsOn() {
        let provider = Provider(id: "p", kind: .claude, accountLabel: "robin@example.com")
        XCTAssertEqual(provider.accessibleName(concealing: false), "Claude · robin@example.com")
        XCTAssertEqual(provider.accessibleName(concealing: true), "Claude")
    }
}
