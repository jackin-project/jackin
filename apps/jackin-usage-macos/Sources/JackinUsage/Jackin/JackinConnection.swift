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
    static func binaryNotTrusted(at path: String) -> JackinConnectionFailure {
        JackinConnectionFailure(
            message: String(localized: "\(path) must be owned by you or root and must not be writable by other users.")
        )
    }
    static let configNotADirectory = JackinConnectionFailure(
        message: String(localized: "The config directory must be an absolute path to an existing folder, without “..”.")
    )
}

struct FileTrust: Equatable, Sendable {
    var ownerUID: uid_t
    var groups: Set<gid_t>

    static var current: FileTrust { FileTrust(ownerUID: getuid(), groups: [0, 80]) }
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

    static func validate(_ settings: JackinConnectionSettings, trust: FileTrust = .current) -> Result<ValidatedJackinConnection, JackinConnectionFailure> {
        do throws(JackinConnectionFailure) {
            var binary: String?
            if let text = settings.binaryPath { binary = try binaryPath(text, trust: trust) }
            var config: String?
            if let text = settings.configDirectory { config = try configDirectory(text) }
            return .success(ValidatedJackinConnection(binaryPath: binary, configDirectory: config))
        } catch {
            return .failure(error)
        }
    }

    static func binaryPath(_ text: String, trust: FileTrust = .current) throws(JackinConnectionFailure) -> String {
        guard let unresolved = unresolved(text) else { throw .binaryNotExecutable }
        let url = unresolved.resolvingSymlinksInPath()
        guard (try? url.resourceValues(forKeys: [.isRegularFileKey]))?.isRegularFile == true,
              FileManager.default.isExecutableFile(atPath: url.path)
        else { throw .binaryNotExecutable }
        if let untrusted = untrustedComponent(unresolved: unresolved, resolved: url, by: trust) {
            throw .binaryNotTrusted(at: untrusted.path)
        }
        return url.path
    }

    static func configDirectory(_ text: String) throws(JackinConnectionFailure) -> String {
        guard let url = resolved(text), (try? url.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory == true else {
            throw .configNotADirectory
        }
        return url.path
    }

    private static func unresolved(_ text: String) -> URL? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"), !trimmed.split(separator: "/").contains("..") else { return nil }
        return URL(fileURLWithPath: trimmed).standardizedFileURL
    }

    private static func resolved(_ text: String) -> URL? {
        unresolved(text)?.resolvingSymlinksInPath()
    }

    private static func untrustedComponent(unresolved: URL, resolved: URL, by trust: FileTrust) -> URL? {
        if unresolved.path != resolved.path, !isTrustedOwnedEntry(unresolved, by: trust) {
            return unresolved
        }
        if !isTrustedExecutableFile(resolved, by: trust) {
            return resolved
        }
        if let bad = firstUntrustedAncestor(startingAt: unresolved.deletingLastPathComponent(), by: trust, followSymlinks: false) {
            return bad
        }
        return firstUntrustedAncestor(startingAt: resolved.deletingLastPathComponent(), by: trust, followSymlinks: true)
    }

    private static func isTrustedOwnedEntry(_ url: URL, by trust: FileTrust) -> Bool {
        var info = stat()
        guard lstat(url.path, &info) == 0 else { return false }
        return info.st_uid == trust.ownerUID || info.st_uid == 0
    }

    private static func firstUntrustedAncestor(startingAt directory: URL, by trust: FileTrust, followSymlinks: Bool) -> URL? {
        var current = directory.standardizedFileURL
        while true {
            if followSymlinks {
                if !isTrustedDirectory(current, by: trust) { return current }
            } else if !isTrustedLinkOrDirectory(current, by: trust) {
                return current
            }
            if current.path == "/" {
                return nil
            }
            let parent = current.deletingLastPathComponent().standardizedFileURL
            if parent.path == current.path {
                return nil
            }
            current = parent
        }
    }

    private static func isTrustedExecutableFile(_ url: URL, by trust: FileTrust) -> Bool {
        var info = stat()
        guard lstat(url.path, &info) == 0,
              (info.st_mode & S_IFMT) == S_IFREG,
              info.st_uid == trust.ownerUID || info.st_uid == 0
        else { return false }
        return info.st_mode & (S_IWGRP | S_IWOTH) == 0
    }

    private static func isTrustedLinkOrDirectory(_ url: URL, by trust: FileTrust) -> Bool {
        var info = stat()
        guard lstat(url.path, &info) == 0, info.st_uid == trust.ownerUID || info.st_uid == 0 else { return false }
        if (info.st_mode & S_IFMT) == S_IFLNK {
            return true
        }
        return (info.st_mode & S_IFMT) == S_IFDIR && isTrustedDirectoryMode(info, by: trust)
    }

    private static func isTrustedDirectory(_ url: URL, by trust: FileTrust) -> Bool {
        var info = stat()
        guard stat(url.path, &info) == 0,
              (info.st_mode & S_IFMT) == S_IFDIR,
              info.st_uid == trust.ownerUID || info.st_uid == 0
        else { return false }
        return isTrustedDirectoryMode(info, by: trust)
    }

    private static func isTrustedDirectoryMode(_ info: stat, by trust: FileTrust) -> Bool {
        if info.st_mode & S_ISVTX != 0 {
            return true
        }
        guard info.st_mode & S_IWOTH == 0 else { return false }
        return info.st_mode & S_IWGRP == 0 || trust.groups.contains(info.st_gid)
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
