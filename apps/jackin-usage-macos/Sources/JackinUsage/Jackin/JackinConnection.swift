// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct JackinConnectionInfo: Equatable, Sendable {
    let version: String
    let schema: UInt32
}

struct JackinConnectionSettings: Equatable, Sendable {
    var binaryPath: String?
    var configDirectory: String?
}

extension JackinConnectionSettings {
    static func absolutePath(_ text: String?) -> String? {
        guard let trimmed = text?.trimmingCharacters(in: .whitespacesAndNewlines), trimmed.hasPrefix("/") else { return nil }
        return trimmed
    }

    static func isExecutableRegularFile(_ path: String) -> Bool {
        let url = URL(fileURLWithPath: path).resolvingSymlinksInPath()
        let isRegular = (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true
        return isRegular && FileManager.default.isExecutableFile(atPath: url.path)
    }

    func validated(
        isExecutableFile: (String) -> Bool = JackinConnectionSettings.isExecutableRegularFile
    ) -> Result<JackinConnectionSettings, JackinConnectionFailure> {
        if let binaryPath {
            guard let path = Self.absolutePath(binaryPath), isExecutableFile(path) else {
                return .failure(JackinConnectionFailure(message: String(localized: "The jackin binary must be an absolute path to an executable file.")))
            }
        }
        if let configDirectory, Self.absolutePath(configDirectory) == nil {
            return .failure(JackinConnectionFailure(message: String(localized: "The config directory must be an absolute path.")))
        }
        return .success(self)
    }
}

struct JackinConnectionFailure: Error, Equatable, Sendable {
    let message: String
}

protocol JackinConnectionProviding: Sendable {
    func detected() async -> JackinConnectionInfo?
    func test(_ settings: JackinConnectionSettings) async -> Result<JackinConnectionInfo, JackinConnectionFailure>
}

struct NoJackinConnection: JackinConnectionProviding {
    func detected() async -> JackinConnectionInfo? { nil }

    func test(_ settings: JackinConnectionSettings) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        .failure(JackinConnectionFailure(message: String(localized: "jackin is not connected.")))
    }
}
