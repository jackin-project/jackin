// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct JackinConnectionInfo: Equatable, Sendable {
    let version: String
    let schema: UInt32
}

/// What the user typed; nothing that runs jackin accepts it. `ValidatedJackinConnection.validate` turns it into
/// something that can.
struct JackinConnectionSettings: Equatable, Sendable {
    var binaryPath: String?
    var configDirectory: String?
}

struct JackinConnectionFailure: Error, Equatable, Sendable {
    let message: String
}

/// Connection settings that passed validation. `validate` is the only way to make one, so a function that takes
/// this type cannot be handed a relative path, a missing binary or a `..` that was never checked.
struct ValidatedJackinConnection: Equatable, Sendable {
    /// The executable regular file that was checked, symlinks resolved; nil searches the usual locations.
    let binaryPath: String?
    /// Absolute and standardized; nil uses jackin's default.
    let configDirectory: String?

    private init(binaryPath: String?, configDirectory: String?) {
        self.binaryPath = binaryPath
        self.configDirectory = configDirectory
    }

    static func validate(
        _ settings: JackinConnectionSettings,
        resolveExecutable: (String) -> String? = ValidatedJackinConnection.resolveExecutable
    ) -> Result<ValidatedJackinConnection, JackinConnectionFailure> {
        var binary: String?
        if let text = settings.binaryPath {
            guard let path = absolutePath(text), let resolved = resolveExecutable(path) else {
                return .failure(JackinConnectionFailure(message: String(localized: "The jackin binary must be an absolute path to an executable file.")))
            }
            binary = resolved
        }
        var config: String?
        if let text = settings.configDirectory {
            guard let path = absolutePath(text) else {
                return .failure(JackinConnectionFailure(message: String(localized: "The config directory must be an absolute path without “..”.")))
            }
            config = path
        }
        return .success(ValidatedJackinConnection(binaryPath: binary, configDirectory: config))
    }

    /// The trimmed text as an absolute, standardized path; nil when it is blank, relative or climbs with `..`.
    static func absolutePath(_ text: String?) -> String? {
        guard let trimmed = text?.trimmingCharacters(in: .whitespacesAndNewlines), trimmed.hasPrefix("/"),
              !trimmed.split(separator: "/").contains("..")
        else { return nil }
        return URL(fileURLWithPath: trimmed).standardizedFileURL.path
    }

    /// The real path of an executable regular file, or nil.
    static func resolveExecutable(_ path: String) -> String? {
        let url = URL(fileURLWithPath: path).resolvingSymlinksInPath()
        guard (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true,
              FileManager.default.isExecutableFile(atPath: url.path)
        else { return nil }
        return url.path
    }
}

protocol JackinConnectionProviding: Sendable {
    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo?
    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure>
}

struct NoJackinConnection: JackinConnectionProviding {
    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? { nil }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        .failure(JackinConnectionFailure(message: String(localized: "jackin is not connected.")))
    }
}
