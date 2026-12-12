// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum AppInfo {
    static let displayVersionKey = "JackinUsageDisplayVersion"

    static var version: String {
        version(from: Bundle.main.infoDictionary)
    }

    static func version(from infoDictionary: [String: Any]?) -> String {
        if let display = nonEmptyString(infoDictionary?[displayVersionKey]) {
            return display
        }
        if let short = nonEmptyString(infoDictionary?["CFBundleShortVersionString"]) {
            return short
        }
        return "dev"
    }

    private static func nonEmptyString(_ raw: Any?) -> String? {
        guard let text = raw as? String else { return nil }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }
}
