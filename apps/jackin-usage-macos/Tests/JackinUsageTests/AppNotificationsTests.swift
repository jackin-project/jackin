// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import UserNotifications
import XCTest
@testable import JackinUsage

@MainActor
final class AppNotificationsTests: XCTestCase {
    func testPostSkipsAuthorizationAndDeliveryUnderTests() async {
        let notifications = AppNotifications(authorizationStatus: {
            XCTFail("Posting under XCTest must skip the system permission check")
            return .denied
        })
        let delivered = await notifications.post(idPrefix: "claude.session.healthyToClose") {
            NotificationText(title: "Cutting It Close", subtitle: "Claude Session", body: "x")
        }
        XCTAssertFalse(delivered)
    }

    func testAPermissionRevokedAfterAGrantReadsAsDenied() async {
        var status = UNAuthorizationStatus.authorized
        let notifications = AppNotifications(authorizationStatus: { status })
        let granted = await notifications.requestAuthorization()
        XCTAssertTrue(granted)

        status = .denied
        let afterRevoke = await notifications.requestAuthorization()
        XCTAssertFalse(afterRevoke, "a permission revoked in System Settings still reads as granted")
    }
}
