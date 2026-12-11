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

    private(set) var binaryPath: String?
    private(set) var configDirectory: String?

    var refreshInterval: RefreshInterval {
        didSet {
            defaults.set(refreshInterval.rawValue, forKey: Self.refreshMinutesKey)
            if oldValue != refreshInterval { didChangeRefreshInterval(refreshInterval) }
        }
    }

    var connection: JackinConnectionSettings {
        JackinConnectionSettings(binaryPath: binaryPath, configDirectory: configDirectory)
    }

    var validated: Result<ValidatedJackinConnection, JackinConnectionFailure> {
        ValidatedJackinConnection.validate(connection)
    }

    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored var didCommit: @MainActor (JackinConnectionSettings) -> Void = { _ in }
    @ObservationIgnored var didChangeRefreshInterval: @MainActor (RefreshInterval) -> Void = { _ in }

    init(defaults: UserDefaults) {
        self.defaults = defaults
        binaryPath = Self.trimmed(defaults.string(forKey: Self.binaryPathKey))
        configDirectory = Self.trimmed(defaults.string(forKey: Self.configDirectoryKey))
        refreshInterval = (defaults.object(forKey: Self.refreshMinutesKey) as? Int).flatMap(RefreshInterval.init(rawValue:)) ?? .standard
    }

    private static func trimmed(_ text: String?) -> String? {
        guard let text = text?.trimmingCharacters(in: .whitespacesAndNewlines), !text.isEmpty else { return nil }
        return text
    }

    func commitBinaryPath(_ text: String?) throws(JackinConnectionFailure) {
        let value = Self.trimmed(text)
        if let value { _ = try ValidatedJackinConnection.binaryPath(value) }
        commit(value, to: \.binaryPath, key: Self.binaryPathKey)
    }

    func commitConfigDirectory(_ text: String?) throws(JackinConnectionFailure) {
        let value = Self.trimmed(text)
        if let value { _ = try ValidatedJackinConnection.configDirectory(value) }
        commit(value, to: \.configDirectory, key: Self.configDirectoryKey)
    }

    private func commit(_ value: String?, to field: ReferenceWritableKeyPath<JackinSettings, String?>, key: String) {
        guard self[keyPath: field] != value else { return }
        self[keyPath: field] = value
        if let value { defaults.set(value, forKey: key) } else { defaults.removeObject(forKey: key) }
        didCommit(connection)
    }
}
