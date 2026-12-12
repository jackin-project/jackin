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
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"), !trimmed.split(separator: "/").contains("..") else {
            throw .binaryNotExecutable
        }
        return try vetBinary(trimmed, trust: trust)
    }

    static func configDirectory(_ text: String) throws(JackinConnectionFailure) -> String {
        guard let url = resolvedConfig(text), (try? url.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory == true else {
            throw .configNotADirectory
        }
        return url.path
    }

    private static func resolvedConfig(_ text: String) -> URL? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/"), !trimmed.split(separator: "/").contains("..") else { return nil }
        return URL(fileURLWithPath: trimmed).standardizedFileURL.resolvingSymlinksInPath()
    }

    private enum PathEntryKind {
        case file, directory, symlink, other
    }

    private struct PathEntry {
        let kind: PathEntryKind
        let uid: uid_t
        let gid: gid_t
        let mode: mode_t
    }

    private static let maxSymlinkHops = 40

    private static func vetBinary(_ path: String, trust: FileTrust) throws(JackinConnectionFailure) -> String {
        let rootEntry = try statEntry("/", missing: .binaryNotExecutable)
        guard rootEntry.kind == .directory else { throw .binaryNotExecutable }
        if !isTrustedDirectoryEntry(rootEntry, by: trust) {
            throw .binaryNotTrusted(at: "/")
        }

        var current = "/"
        var stack: [String] = []
        pushComponents(from: path, onto: &stack)
        var hops = 0

        while let name = stack.popLast() {
            if name == ".." {
                if current != "/" {
                    let parent = URL(fileURLWithPath: current).deletingLastPathComponent().path
                    current = parent.isEmpty ? "/" : parent
                }
                continue
            }
            let next = current == "/" ? "/\(name)" : "\(current)/\(name)"
            let entry = try statEntry(next, missing: .binaryNotExecutable)
            switch entry.kind {
            case .symlink:
                hops += 1
                guard hops <= maxSymlinkHops else { throw .binaryNotExecutable }
                guard entry.uid == trust.ownerUID || entry.uid == 0 else {
                    throw .binaryNotTrusted(at: normalizedPath(next))
                }
                guard let target = try? FileManager.default.destinationOfSymbolicLink(atPath: next) else {
                    throw .binaryNotExecutable
                }
                if target.hasPrefix("/") {
                    current = "/"
                }
                pushComponents(from: target, onto: &stack)
            case .directory where !stack.isEmpty:
                guard isTrustedDirectoryEntry(entry, by: trust) else {
                    throw .binaryNotTrusted(at: normalizedPath(next))
                }
                current = next
            case .file where stack.isEmpty:
                guard FileManager.default.isExecutableFile(atPath: next) else {
                    throw .binaryNotExecutable
                }
                guard entry.uid == trust.ownerUID || entry.uid == 0,
                      entry.mode & (S_IWGRP | S_IWOTH) == 0
                else {
                    throw .binaryNotTrusted(at: normalizedPath(next))
                }
                return normalizedPath(next)
            case .file, .directory, .other:
                throw .binaryNotExecutable
            }
        }
        throw .binaryNotExecutable
    }

    private static func normalizedPath(_ path: String) -> String {
        URL(fileURLWithPath: path).standardizedFileURL.resolvingSymlinksInPath().path
    }

    private static func pushComponents(from path: String, onto stack: inout [String]) {
        let parts = path.split(separator: "/").compactMap { part -> String? in
            let component = String(part)
            return component == "." ? nil : component
        }
        for component in parts.reversed() {
            stack.append(component)
        }
    }

    private static func statEntry(_ path: String, missing: JackinConnectionFailure) throws(JackinConnectionFailure) -> PathEntry {
        var info = stat()
        guard lstat(path, &info) == 0 else {
            if errno == EACCES || errno == EPERM {
                throw .binaryNotTrusted(at: path)
            }
            throw missing
        }
        let kind: PathEntryKind = switch info.st_mode & S_IFMT {
        case S_IFREG: .file
        case S_IFDIR: .directory
        case S_IFLNK: .symlink
        default: .other
        }
        return PathEntry(kind: kind, uid: info.st_uid, gid: info.st_gid, mode: info.st_mode)
    }

    private static func isTrustedDirectoryEntry(_ entry: PathEntry, by trust: FileTrust) -> Bool {
        guard entry.uid == trust.ownerUID || entry.uid == 0 else { return false }
        if entry.mode & S_ISVTX != 0 {
            return true
        }
        guard entry.mode & S_IWOTH == 0 else { return false }
        return entry.mode & S_IWGRP == 0 || trust.groups.contains(entry.gid)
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
