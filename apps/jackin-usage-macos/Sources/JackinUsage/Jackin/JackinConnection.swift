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

struct JackinConnectionFailure: Error, LocalizedError, Equatable, Sendable {
    let message: String

    var errorDescription: String? { message }

    static let binaryNotExecutable = JackinConnectionFailure(
        message: String(localized: "The jackin binary must be an absolute path to an executable file.")
    )
    static let binaryWritableByOthers = JackinConnectionFailure(
        message: String(localized: "The jackin binary and its folder must not be writable by other users.")
    )
    static let configNotADirectory = JackinConnectionFailure(
        message: String(localized: "The config directory must be an absolute path to an existing folder, without “..”.")
    )
}

typealias CurrentJackinConnection = @MainActor () -> Result<ValidatedJackinConnection, JackinConnectionFailure>

struct ValidatedJackinConnection: Equatable, Sendable {
    let binaryPath: String?
    let configDirectory: String?

    static let automatic = ValidatedJackinConnection(binaryPath: nil, configDirectory: nil)

    private init(binaryPath: String?, configDirectory: String?) {
        self.binaryPath = binaryPath
        self.configDirectory = configDirectory
    }

    static func validate(_ settings: JackinConnectionSettings) -> Result<ValidatedJackinConnection, JackinConnectionFailure> {
        do throws(JackinConnectionFailure) {
            var binary: String?
            if let text = settings.binaryPath { binary = try binaryPath(text) }
            var config: String?
            if let text = settings.configDirectory { config = try configDirectory(text) }
            return .success(ValidatedJackinConnection(binaryPath: binary, configDirectory: config))
        } catch {
            return .failure(error)
        }
    }

    static func binaryPath(_ text: String) throws(JackinConnectionFailure) -> String {
        guard let url = resolved(text),
              (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true,
              FileManager.default.isExecutableFile(atPath: url.path)
        else { throw .binaryNotExecutable }
        guard !isWritableByOthers(url), !isWritableByOthers(url.deletingLastPathComponent()) else {
            throw .binaryWritableByOthers
        }
        return url.path
    }

    static func configDirectory(_ text: String) throws(JackinConnectionFailure) -> String {
        guard let url = resolved(text), (try? url.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory == true else {
            throw .configNotADirectory
        }
        return url.path
    }

    private static func resolved(_ text: String) -> URL? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"), !trimmed.split(separator: "/").contains("..") else { return nil }
        return URL(fileURLWithPath: trimmed).standardizedFileURL.resolvingSymlinksInPath()
    }

    private static func isWritableByOthers(_ url: URL) -> Bool {
        var info = stat()
        guard stat(url.path, &info) == 0 else { return true }
        return info.st_mode & mode_t(0o022) != 0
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
