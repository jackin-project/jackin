// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Darwin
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
    enum Kind: Equatable, Sendable {
        case notInstalled
        case schemaMismatch(found: UInt32, expected: UInt32)
        case settingsInvalid
        case other
    }

    let kind: Kind
    let message: String

    init(kind: Kind = .other, message: String) {
        self.kind = kind
        self.message = message
    }

    var errorDescription: String? { message }

    static let binaryNotExecutable = JackinConnectionFailure(
        kind: .settingsInvalid,
        message: String(localized: "The jackin binary must be an absolute path to an executable file.")
    )
    static func binaryNotTrusted(at path: String) -> JackinConnectionFailure {
        JackinConnectionFailure(
            kind: .settingsInvalid,
            message: String(localized: "\(path) must be owned by you or root and must not be writable by other users.")
        )
    }
    static let configNotADirectory = JackinConnectionFailure(
        kind: .settingsInvalid,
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
        try verifyExtendedACL(at: "/", kind: .directory, trust: trust, allowedGroups: trust.groups)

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
                    throw .binaryNotTrusted(at: next)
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
                try verifyExtendedACL(at: next, kind: .directory, trust: trust, allowedGroups: trust.groups)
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
                try verifyExtendedACL(at: next, kind: .file, trust: trust, allowedGroups: [])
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

    private static let openExec: Int32 = 0x4000_0000
    private static let mutatingACLRights: UInt64 = UInt64(ACL_WRITE_DATA.rawValue)
        | UInt64(ACL_DELETE.rawValue)
        | UInt64(ACL_APPEND_DATA.rawValue)
        | UInt64(ACL_DELETE_CHILD.rawValue)
        | UInt64(ACL_WRITE_ATTRIBUTES.rawValue)
        | UInt64(ACL_WRITE_EXTATTRIBUTES.rawValue)
        | UInt64(ACL_WRITE_SECURITY.rawValue)
        | UInt64(ACL_CHANGE_OWNER.rawValue)

    private static func verifyExtendedACL(
        at path: String,
        kind: PathEntryKind,
        trust: FileTrust,
        allowedGroups: Set<gid_t>
    ) throws(JackinConnectionFailure) {
        let access: Int32 = kind == .directory ? (openExec | O_DIRECTORY) : openExec
        let flags = access | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC
        let fd = open(path, flags)
        guard fd >= 0 else {
            if errno == ENOENT || errno == ENOTDIR {
                throw .binaryNotExecutable
            }
            throw .binaryNotTrusted(at: normalizedPath(path))
        }
        defer { close(fd) }

        guard let acl = acl_get_fd_np(fd, ACL_TYPE_EXTENDED) else {
            if errno == ENOENT {
                return
            }
            throw .binaryNotTrusted(at: normalizedPath(path))
        }
        defer { acl_free(UnsafeMutableRawPointer(acl)) }

        guard acl_valid(acl) == 0 else {
            throw .binaryNotTrusted(at: normalizedPath(path))
        }

        var index = ACL_FIRST_ENTRY.rawValue
        var trustedPrincipals: Set<UUID>?

        while true {
            var entry: acl_entry_t?
            if acl_get_entry(acl, index, &entry) != 0 {
                if errno == EINVAL {
                    return
                }
                throw .binaryNotTrusted(at: normalizedPath(path))
            }
            index = ACL_NEXT_ENTRY.rawValue
            guard let entry else {
                throw .binaryNotTrusted(at: normalizedPath(path))
            }

            var tag = acl_tag_t(0)
            guard acl_get_tag_type(entry, &tag) == 0 else {
                throw .binaryNotTrusted(at: normalizedPath(path))
            }
            if tag == ACL_EXTENDED_DENY {
                continue
            }
            guard tag == ACL_EXTENDED_ALLOW else {
                throw .binaryNotTrusted(at: normalizedPath(path))
            }

            var mask: acl_permset_mask_t = 0
            guard acl_get_permset_mask_np(entry, &mask) == 0 else {
                throw .binaryNotTrusted(at: normalizedPath(path))
            }
            guard UInt64(mask) & mutatingACLRights != 0 else {
                continue
            }

            guard let rawQualifier = acl_get_qualifier(entry) else {
                throw .binaryNotTrusted(at: normalizedPath(path))
            }
            defer { acl_free(rawQualifier) }
            let qualifier = UUID(uuid: rawQualifier.assumingMemoryBound(to: uuid_t.self).pointee)

            if trustedPrincipals == nil {
                guard let principals = resolvedPrincipals(user: trust.ownerUID, groups: allowedGroups) else {
                    throw .binaryNotTrusted(at: normalizedPath(path))
                }
                trustedPrincipals = principals
            }
            guard trustedPrincipals?.contains(qualifier) == true else {
                throw .binaryNotTrusted(at: normalizedPath(path))
            }
        }
    }

    private static func resolvedPrincipals(user: uid_t, groups: Set<gid_t>) -> Set<UUID>? {
        var principals = Set<UUID>()
        guard let root = principalUUID(id: 0, isGroup: false),
              let owner = principalUUID(id: user, isGroup: false) else {
            return nil
        }
        principals.insert(root)
        principals.insert(owner)
        for group in groups {
            guard let groupUUID = principalUUID(id: group, isGroup: true) else {
                return nil
            }
            principals.insert(groupUUID)
        }
        return principals
    }

    private static func principalUUID(id: UInt32, isGroup: Bool) -> UUID? {
        var raw = [UInt8](repeating: 0, count: 16)
        let status = raw.withUnsafeMutableBufferPointer { buffer in
            if isGroup {
                darwinMbrGidToUUID(id, buffer.baseAddress!)
            } else {
                darwinMbrUidToUUID(id, buffer.baseAddress!)
            }
        }
        guard status == 0 else { return nil }
        return UUID(uuid: (
            raw[0], raw[1], raw[2], raw[3],
            raw[4], raw[5], raw[6], raw[7],
            raw[8], raw[9], raw[10], raw[11],
            raw[12], raw[13], raw[14], raw[15]
        ))
    }

    @_silgen_name("mbr_uid_to_uuid")
    private static func darwinMbrUidToUUID(_ uid: uid_t, _ uu: UnsafeMutablePointer<UInt8>) -> Int32

    @_silgen_name("mbr_gid_to_uuid")
    private static func darwinMbrGidToUUID(_ gid: gid_t, _ uu: UnsafeMutablePointer<UInt8>) -> Int32
}

protocol JackinConnectionProviding: Sendable {
    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo?
    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure>
}

struct NoJackinConnection: JackinConnectionProviding {
    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? { nil }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        .failure(JackinConnectionFailure(kind: .notInstalled, message: String(localized: "jackin is not connected.")))
    }
}
