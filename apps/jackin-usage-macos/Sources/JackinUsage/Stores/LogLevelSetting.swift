// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum LogLevelSetting: String, Hashable, Sendable, CaseIterable {
    case error
    case warn
    case info
    case debug

    static let key = "logLevel"

    static var current: LogLevelSetting { UserDefaults.standard.enumValue(forKey: key, default: .info) }

    var label: String {
        switch self {
        case .error: String(localized: "Error")
        case .warn: String(localized: "Warning")
        case .info: String(localized: "Info")
        case .debug: String(localized: "Debug")
        }
    }

    func includes(_ line: LogLevelSetting) -> Bool {
        Self.allCases.firstIndex(of: line)! <= Self.allCases.firstIndex(of: self)!
    }
}
