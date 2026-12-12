// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import Foundation

@MainActor
final class TerminalActionRunner: TerminalActionRunning {
    struct Environment {
        var directory: URL
        var open: @MainActor (URL) async throws -> Void
        var copy: @MainActor (String) -> Void
        var now: () -> Date
    }

    static let privateMode: mode_t = 0o700
    static let staleAfter: TimeInterval = 3600
    static let fileExtension = "command"
    static let runDirectoryPrefix = "run-"

    private let scripts: any TerminalScriptProviding
    private let connection: CurrentJackinConnection
    var accountID: (String) -> UUID?
    var didOpen: (TerminalAction) -> Void = { _ in }
    private let environment: Environment

    init(
        scripts: any TerminalScriptProviding, connection: @escaping CurrentJackinConnection,
        accountID: @escaping (String) -> UUID?, environment: Environment
    ) {
        self.scripts = scripts
        self.connection = connection
        self.accountID = accountID
        self.environment = environment
    }

    static func live(
        scripts: any TerminalScriptProviding,
        connection: @escaping CurrentJackinConnection,
        accountID: @escaping (String) -> UUID?,
        pasteboard: NSPasteboard = .general
    ) -> TerminalActionRunner {
        TerminalActionRunner(
            scripts: scripts,
            connection: connection,
            accountID: accountID,
            environment: Environment(
                directory: FileManager.default.temporaryDirectory.appending(path: "jackin-usage-actions", directoryHint: .isDirectory),
                open: { url in
                    let workspace = NSWorkspace.shared
                    let configuration = NSWorkspace.OpenConfiguration()
                    if let terminal = workspace.urlForApplication(withBundleIdentifier: "com.apple.Terminal") {
                        _ = try await workspace.open([url], withApplicationAt: terminal, configuration: configuration)
                    } else {
                        _ = try await workspace.open(url, configuration: configuration)
                    }
                },
                copy: { text in
                    pasteboard.clearContents()
                    pasteboard.setString(text, forType: .string)
                },
                now: Date.init
            )
        )
    }

    var isAvailable: Bool { scripts.isAvailable }

    func run(_ action: TerminalAction) async throws(TerminalActionFailure) {
        let script = try await makePreparedScript(for: action)
        let name = try Self.validatedFileName(script.fileName)
        try prepareDirectory()
        let runDirectory = try makeRunDirectory()
        let url = runDirectory.appending(path: name, directoryHint: .notDirectory)
        do throws(TerminalActionFailure) {
            try write(script.contents, to: url)
            do {
                try await environment.open(url)
            } catch {
                throw .open(error.localizedDescription)
            }
        } catch {
            try? FileManager.default.removeItem(at: runDirectory)
            throw error
        }
        didOpen(action)
    }

    func copyCommand(for action: TerminalAction) throws(TerminalActionFailure) {
        environment.copy(try makeScript(for: action).displayCommand)
    }

    func sweep() {
        let directory = environment.directory
        guard (try? Self.verifyDirectory(directory)) != nil,
              let names = try? FileManager.default.contentsOfDirectory(atPath: directory.path) else { return }
        let cutoff = environment.now().addingTimeInterval(-Self.staleAfter)
        for name in names where name.hasPrefix(Self.runDirectoryPrefix) {
            let url = directory.appending(path: name, directoryHint: .isDirectory)
            guard let attributes = try? FileManager.default.attributesOfItem(atPath: url.path),
                  attributes[.type] as? FileAttributeType == .typeDirectory,
                  (attributes[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
                  let modified = attributes[.modificationDate] as? Date, modified < cutoff else { continue }
            try? FileManager.default.removeItem(at: url)
        }
    }

    private func makePreparedScript(for action: TerminalAction) async throws(TerminalActionFailure) -> TerminalScript {
        let (scriptRequest, validated) = try resolveScriptTarget(for: action)
        await scripts.prepare(using: validated)
        return try scripts.script(for: scriptRequest, using: validated)
    }

    private func makeScript(for action: TerminalAction) throws(TerminalActionFailure) -> TerminalScript {
        let (scriptRequest, validated) = try resolveScriptTarget(for: action)
        return try scripts.script(for: scriptRequest, using: validated)
    }

    private func resolveScriptTarget(for action: TerminalAction) throws(TerminalActionFailure) -> (TerminalScriptRequest, ValidatedJackinConnection) {
        if case .rename(_, let label) = action { AppLog.conceal(labels: [label]) }
        let scriptRequest = try request(for: action)
        switch connection() {
        case .success(let validated): return (scriptRequest, validated)
        case .failure(let failure): throw .script(failure.message)
        }
    }

    private func request(for action: TerminalAction) throws(TerminalActionFailure) -> TerminalScriptRequest {
        func account(_ providerID: String) throws(TerminalActionFailure) -> UUID {
            guard let id = accountID(providerID) else { throw .script(String(localized: "This account is no longer connected.")) }
            return id
        }
        switch action {
        case .connect(let kind):
            guard let id = kind.jackinID else { throw .script(String(localized: "This provider cannot be connected.")) }
            return .connect(provider: id)
        case .reconnect(let providerID): return .reconnect(account: try account(providerID))
        case .replaceKey(let providerID): return .replaceKey(account: try account(providerID))
        case .rename(let providerID, let label): return .rename(account: try account(providerID), label: label)
        case .remove(let providerID): return .remove(account: try account(providerID))
        case .redeem(let providerID, let reset): return .redeem(account: try account(providerID), reset: reset)
        }
    }

    static func validatedFileName(_ name: String) throws(TerminalActionFailure) -> String {
        let invalid = name.isEmpty
            || name != URL(fileURLWithPath: name).lastPathComponent
            || name.contains("/") || name.contains("\0")
            || name == ".\(fileExtension)"
            || !name.hasSuffix(".\(fileExtension)")
        if invalid { throw .script(String(localized: "jackin returned an unexpected script name.")) }
        return name
    }

    private func prepareDirectory() throws(TerminalActionFailure) {
        let directory = environment.directory
        if !FileManager.default.fileExists(atPath: directory.path) {
            do {
                try FileManager.default.createDirectory(
                    at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: Int(Self.privateMode)]
                )
            } catch {
                throw .write(error.localizedDescription)
            }
        }
        try Self.verifyDirectory(directory, repairing: true)
    }

    private func makeRunDirectory() throws(TerminalActionFailure) -> URL {
        let url = environment.directory.appending(
            path: "\(Self.runDirectoryPrefix)\(UUID().uuidString.lowercased())", directoryHint: .isDirectory
        )
        guard Darwin.mkdir(url.path, Self.privateMode) == 0 else { throw .write(String(cString: strerror(errno))) }
        do throws(TerminalActionFailure) {
            try Self.verifyDirectory(url, repairing: true)
        } catch {
            try? FileManager.default.removeItem(at: url)
            throw error
        }
        return url
    }

    private static func verifyDirectory(_ directory: URL, repairing: Bool = false) throws(TerminalActionFailure) {
        let attributes: [FileAttributeKey: Any]
        do {
            attributes = try FileManager.default.attributesOfItem(atPath: directory.path)
        } catch {
            throw .write(error.localizedDescription)
        }
        guard attributes[.type] as? FileAttributeType == .typeDirectory,
              (attributes[.ownerAccountID] as? NSNumber)?.uint32Value == getuid() else {
            throw .write(String(localized: "The Terminal action folder is not private to this user."))
        }
        var mode = (attributes[.posixPermissions] as? NSNumber)?.uint16Value ?? 0
        if mode != Self.privateMode, repairing {
            guard chmod(directory.path, Self.privateMode) == 0 else {
                throw .write(String(localized: "The Terminal action folder is not private to this user."))
            }
            let repaired = try? FileManager.default.attributesOfItem(atPath: directory.path)
            mode = (repaired?[.posixPermissions] as? NSNumber)?.uint16Value ?? 0
        }
        guard mode == Self.privateMode else {
            throw .write(String(localized: "The Terminal action folder is not private to this user."))
        }
    }

    private func write(_ contents: String, to url: URL) throws(TerminalActionFailure) {
        let path = url.path
        let descriptor = Darwin.open(path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, Self.privateMode)
        guard descriptor >= 0 else { throw .write(String(cString: strerror(errno))) }
        let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        do {
            guard fchmod(descriptor, Self.privateMode) == 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
            try handle.write(contentsOf: Data(contents.utf8))
            try handle.close()
            let attributes = try FileManager.default.attributesOfItem(atPath: path)
            guard attributes[.type] as? FileAttributeType == .typeRegular,
                  (attributes[.posixPermissions] as? NSNumber)?.uint16Value == Self.privateMode else {
                throw POSIXError(.EPERM)
            }
        } catch {
            try? handle.close()
            throw .write(error.localizedDescription)
        }
    }
}
