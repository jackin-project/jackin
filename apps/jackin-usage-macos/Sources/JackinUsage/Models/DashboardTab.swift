// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum DashboardTab: String, Hashable, Sendable, CaseIterable {
    static let defaultKey = "defaultDashboardTab"

    case priority
    case allUsage

    static func preferred(in defaults: UserDefaults = .standard) -> Self {
        defaults.enumValue(forKey: defaultKey, default: .priority)
    }

    var label: String {
        switch self {
        case .priority: String(localized: "Priority")
        case .allUsage: String(localized: "All Usage")
        }
    }
}
