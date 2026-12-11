// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import Foundation
import UserNotifications

@MainActor
final class AppNotifications: NSObject, UNUserNotificationCenterDelegate {
    static let shared = AppNotifications()

    private var onTap: (() -> Void)?
    private let authorizationStatus: () async -> UNAuthorizationStatus

    init(authorizationStatus: @escaping () async -> UNAuthorizationStatus = {
        await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
    }) {
        self.authorizationStatus = authorizationStatus
    }

    static var isRunningUnderTests: Bool {
        NSClassFromString("XCTestCase") != nil
    }

    func registerAsDelegate(onTap: @escaping () -> Void) {
        self.onTap = onTap
        UNUserNotificationCenter.current().delegate = self
    }

    func post(idPrefix: String, compose: @MainActor () -> NotificationText?) async -> Bool {
        guard !Self.isRunningUnderTests else { return false }
        guard await requestAuthorization() else {
            AppLog.debug(.notifications, "skip \(idPrefix): not authorized")
            return false
        }
        guard let text = compose() else { return false }
        let content = UNMutableNotificationContent()
        content.title = text.title
        content.subtitle = text.subtitle
        content.body = text.body
        content.threadIdentifier = "jackinusage"
        content.sound = .default
        let id = "jackinusage-\(idPrefix)-\(UUID().uuidString)"
        let request = UNNotificationRequest(identifier: id, content: content, trigger: nil)
        do {
            try await UNUserNotificationCenter.current().add(request)
            if compose() != text {
                UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: [id])
                AppLog.info(.notifications, "withdrew \(idPrefix): its wording changed while it was posted")
                return false
            }
            AppLog.info(.notifications, "posted \(idPrefix)")
            return true
        } catch {
            AppLog.error(.notifications, "post \(idPrefix) failed: \(error.logDescription)")
            return false
        }
    }

    func removeDelivered() {
        guard !Self.isRunningUnderTests else { return }
        UNUserNotificationCenter.current().removeAllDeliveredNotifications()
        AppLog.info(.notifications, "removed delivered notifications")
    }

    func requestAuthorization() async -> Bool {
        switch await authorizationStatus() {
        case .authorized, .provisional, .ephemeral:
            return true
        case .denied:
            AppLog.debug(.notifications, "authorization denied")
            return false
        case .notDetermined:
            do {
                let granted = try await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound])
                AppLog.info(.notifications, "authorization \(granted ? "granted" : "refused")")
                return granted
            } catch {
                AppLog.error(.notifications, "authorization request failed: \(error.logDescription)")
                return false
            }
        @unknown default:
            return false
        }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .sound])
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
              response.notification.request.content.threadIdentifier == "jackinusage"
        else {
            completionHandler()
            return
        }
        Task { @MainActor in
            AppLog.info(.notifications, "notification tapped; opening popover")
            self.onTap?()
        }
        completionHandler()
    }
}
