// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Observation
import ServiceManagement

@MainActor
@Observable
final class LaunchAtLoginSetting {
    static let failureMessage = String(localized: "macOS wouldn't update Launch at Login. Check System Settings → Login Items.")

    private(set) var isEnabled = false
    private(set) var errorMessage: String?

    private let currentStatus: () -> Bool
    private let setSystemEnabled: (Bool) throws -> Void

    init(
        currentStatus: @escaping () -> Bool = { SMAppService.mainApp.status == .enabled },
        setEnabled: @escaping (Bool) throws -> Void = { enabled in
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
        }
    ) {
        self.currentStatus = currentStatus
        self.setSystemEnabled = setEnabled
    }

    func refreshStatus() {
        let enabled = currentStatus()
        guard enabled != isEnabled else { return }
        isEnabled = enabled
        errorMessage = nil
    }

    func update(to enabled: Bool) {
        guard enabled != isEnabled else { return }
        do {
            try setSystemEnabled(enabled)
            isEnabled = currentStatus()
            if isEnabled == enabled {
                errorMessage = nil
            } else {
                AppLog.error(
                    .config,
                    "Launch at Login \(enabled ? "register" : "unregister") did not take effect"
                )
                errorMessage = Self.failureMessage
            }
        } catch {
            AppLog.error(
                .config,
                "Launch at Login \(enabled ? "register" : "unregister") failed: \(error.logDescription)"
            )
            isEnabled = currentStatus()
            errorMessage = Self.failureMessage
        }
    }
}
