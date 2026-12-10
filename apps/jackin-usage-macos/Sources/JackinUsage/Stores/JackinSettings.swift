// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Observation

enum RefreshInterval: Int, CaseIterable, Sendable {
    case minutes6 = 6
    case minutes10 = 10
    case minutes15 = 15
    case minutes30 = 30

    static let standard = RefreshInterval.minutes6

    var interval: TimeInterval { TimeInterval(rawValue) * 60 }

    var label: String { String(localized: "\(rawValue) min") }
}

@MainActor
@Observable
final class JackinSettings {
    static let binaryPathKey = "jackinusage.jackin.binaryPath"
    static let configDirectoryKey = "jackinusage.jackin.configDirectory"
    static let refreshMinutesKey = "jackinusage.jackin.refreshMinutes"

    var binaryPath: String? {
        didSet { Self.persist(binaryPath, forKey: Self.binaryPathKey, in: defaults) }
    }

    var configDirectory: String? {
        didSet { Self.persist(configDirectory, forKey: Self.configDirectoryKey, in: defaults) }
    }

    var refreshInterval: RefreshInterval {
        didSet { defaults.set(refreshInterval.rawValue, forKey: Self.refreshMinutesKey) }
    }

    var connection: JackinConnectionSettings {
        JackinConnectionSettings(
            binaryPath: Self.trimmed(binaryPath),
            configDirectory: Self.trimmed(configDirectory)
        )
    }

    @ObservationIgnored private let defaults: UserDefaults

    init(defaults: UserDefaults) {
        self.defaults = defaults
        binaryPath = ValidatedJackinConnection.absolutePath(defaults.string(forKey: Self.binaryPathKey))
        configDirectory = ValidatedJackinConnection.absolutePath(defaults.string(forKey: Self.configDirectoryKey))
        refreshInterval = (defaults.object(forKey: Self.refreshMinutesKey) as? Int).flatMap(RefreshInterval.init(rawValue:)) ?? .standard
    }

    private static func trimmed(_ text: String?) -> String? {
        guard let text = text?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else { return nil }
        return text
    }

    /// Only a usable path is saved, and a blank entry saves "Automatic". Anything else, such as a half-typed path, leaves
    /// the last saved value alone, so an edit in progress never erases a setting that worked.
    private static func persist(_ text: String?, forKey key: String, in defaults: UserDefaults) {
        guard let text = trimmed(text) else { return defaults.removeObject(forKey: key) }
        if ValidatedJackinConnection.absolutePath(text) != nil { defaults.set(text, forKey: key) }
    }
}
