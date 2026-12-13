// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import os

struct LocatedJackin: Equatable, Sendable {
    let executablePath: String
    let version: String
    let environment: [String: String]
}

struct LoginShellProbe: Equatable, Sendable {
    let binaryPath: String?
    let xdgConfigHome: String?
    let xdgCacheHome: String?
}

actor JackinLocator {
    private static let unsupportedShells: Set<String> = ["csh", "tcsh"]
    private static let endMarker = "jackin_probe=end"
    static let defaultSystemDirectories = ["/opt/homebrew/bin", "/usr/local/bin"]

    private struct CachedLocation: Sendable {
        var probe: LoginShellProbe?
        var binaryPath: String?
    }

    private struct ProbeCacheKey: Hashable {
        let shell: String
        let path: String?
        let xdgConfig: String?
        let xdgCache: String?
    }

    private struct VersionCacheKey: Hashable {
        let path: String
        let modificationDate: Date?
        let fileSize: UInt64?
    }

    let trust: FileTrust
    let runner: JackinProcessRunner
    let systemDirectories: [String]
    let defaultEnvironment: [String: String]
    private var cachedProbe: [ProbeCacheKey: LoginShellProbe] = [:]
    private var cachedVersion: [VersionCacheKey: String] = [:]
    private let cachedLocationStorage = OSAllocatedUnfairLock<CachedLocation>(initialState: CachedLocation())

    init(
        trust: FileTrust = .current,
        runner: JackinProcessRunner = JackinProcessRunner(),
        systemDirectories: [String] = defaultSystemDirectories,
        defaultEnvironment: [String: String] = ProcessInfo.processInfo.environment
    ) {
        self.trust = trust
        self.runner = runner
        self.systemDirectories = systemDirectories
        self.defaultEnvironment = defaultEnvironment
    }

    nonisolated func cachedLocation() -> (probe: LoginShellProbe?, binaryPath: String?) {
        cachedLocationStorage.withLock { ($0.probe, $0.binaryPath) }
    }

    static func parseLoginProbe(_ stdout: String) -> LoginShellProbe? {
        var binaryPath: String?
        var xdgConfig: String?
        var xdgCache: String?
        var complete = false

        for rawLine in stdout.split(whereSeparator: \.isNewline) {
            let line = String(rawLine).trimmingCharacters(in: .whitespacesAndNewlines)
            if line == endMarker {
                complete = true
            } else if let value = line.stripPrefix("xdg_config="), let valid = absolutePath(value) {
                xdgConfig = valid
            } else if let value = line.stripPrefix("xdg_cache="), let valid = absolutePath(value) {
                xdgCache = valid
            } else if let value = line.stripPrefix("jackin_path="), binaryPath == nil,
                      let valid = absolutePath(value), URL(fileURLWithPath: valid).lastPathComponent == "jackin" {
                binaryPath = valid
            }
        }
        guard complete else { return nil }
        return LoginShellProbe(binaryPath: binaryPath, xdgConfigHome: xdgConfig, xdgCacheHome: xdgCache)
    }

    func locate(
        using connection: ValidatedJackinConnection,
        baseEnvironment: [String: String]? = nil
    ) async -> Result<LocatedJackin, JackinConnectionFailure> {
        let baseEnv = baseEnvironment ?? defaultEnvironment
        var env = baseEnv
        if let configDir = connection.configDirectory {
            env["XDG_CONFIG_HOME"] = configDir
        }

        let needsXDGConfig = connection.configDirectory == nil && Self.isUnset(baseEnv["XDG_CONFIG_HOME"])
        let needsXDGCache = Self.isUnset(baseEnv["XDG_CACHE_HOME"])
        var probeResult: LoginShellProbe?
        var attemptedProbe = false
        if needsXDGConfig || needsXDGCache {
            attemptedProbe = true
            probeResult = await probeLoginShell(in: baseEnv)
            if let probeResult {
                env = Self.merging(probe: probeResult, into: env, connection: connection)
            }
        }

        if let overridePath = connection.binaryPath {
            do throws(JackinConnectionFailure) {
                let checked = try ValidatedJackinConnection.binaryPath(overridePath, trust: trust)
                let version = try await probeVersion(at: checked, environment: env)
                return .success(LocatedJackin(executablePath: checked, version: version, environment: env))
            } catch {
                return .failure(error)
            }
        }

        var searched = Set<String>()
        for dir in Self.searchDirectories(in: env, systemDirectories: systemDirectories) {
            let candidate = URL(fileURLWithPath: dir).appending(path: "jackin", directoryHint: .notDirectory).path
            guard searched.insert(candidate).inserted else { continue }
            guard let trusted = try? ValidatedJackinConnection.binaryPath(candidate, trust: trust) else { continue }
            if let version = try? await probeVersion(at: trusted, environment: env) {
                cachedLocationStorage.withLock { $0.binaryPath = trusted }
                return .success(LocatedJackin(executablePath: trusted, version: version, environment: env))
            }
        }

        if !attemptedProbe {
            probeResult = await probeLoginShell(in: baseEnv)
            if let probeResult {
                env = Self.merging(probe: probeResult, into: env, connection: connection)
            }
        }
        if let path = probeResult?.binaryPath,
           let trusted = try? ValidatedJackinConnection.binaryPath(path, trust: trust),
           let version = try? await probeVersion(at: trusted, environment: env) {
            cachedLocationStorage.withLock { $0.binaryPath = trusted }
            return .success(LocatedJackin(executablePath: trusted, version: version, environment: env))
        }

        if connection.binaryPath == nil {
            cachedLocationStorage.withLock { $0.binaryPath = nil }
        }
        return .failure(JackinConnectionFailure(kind: .notInstalled, message: String(localized: "jackin binary not found.")))
    }

    private static func absolutePath(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("/") else { return nil }
        return trimmed
    }

    static func searchDirectories(
        in env: [String: String],
        systemDirectories: [String] = defaultSystemDirectories
    ) -> [String] {
        var dirs: [String] = []
        let home = env["HOME"] ?? NSHomeDirectory()
        dirs.append("\(home)/.local/bin")
        dirs.append("\(home)/.cargo/bin")
        dirs.append(contentsOf: systemDirectories)
        if let pathEnv = env["PATH"] {
            for entry in pathEnv.split(separator: ":").map(String.init) where entry.hasPrefix("/") {
                dirs.append(entry)
            }
        }
        return dirs
    }

    private static func merging(
        probe: LoginShellProbe,
        into base: [String: String],
        connection: ValidatedJackinConnection
    ) -> [String: String] {
        var updated = base
        if connection.configDirectory == nil,
           Self.isUnset(updated["XDG_CONFIG_HOME"]),
           let cfg = probe.xdgConfigHome {
            updated["XDG_CONFIG_HOME"] = cfg
        }
        if Self.isUnset(updated["XDG_CACHE_HOME"]),
           let cache = probe.xdgCacheHome {
            updated["XDG_CACHE_HOME"] = cache
        }
        return updated
    }

    private static func isUnset(_ value: String?) -> Bool {
        value?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true
    }

    private func probeVersion(at path: String, environment: [String: String]) async throws(JackinConnectionFailure) -> String {
        let versionKey: VersionCacheKey? = (try? FileManager.default.attributesOfItem(atPath: path)).map { attrs in
            VersionCacheKey(
                path: path,
                modificationDate: attrs[.modificationDate] as? Date,
                fileSize: (attrs[.size] as? NSNumber)?.uint64Value
            )
        }
        if let versionKey, let cached = cachedVersion[versionKey] {
            return cached
        }
        do {
            let result = try await runner.run(
                executable: path,
                arguments: ["--version"],
                environment: environment,
                timeout: .seconds(5)
            )
            let stdout = String(decoding: result.stdout, as: UTF8.self)
            guard result.status == 0, let version = JackinWire.parseVersion(stdout) else {
                throw JackinConnectionFailure(message: String(localized: "\(path) did not report a valid jackin version."))
            }
            if let versionKey {
                cachedVersion[versionKey] = version
            }
            return version
        } catch let failure as JackinConnectionFailure {
            throw failure
        } catch {
            throw JackinConnectionFailure(message: error.localizedDescription)
        }
    }

    private func probeLoginShell(in env: [String: String]) async -> LoginShellProbe? {
        guard let shell = env["SHELL"],
              let trustedShell = try? ValidatedJackinConnection.binaryPath(shell, trust: trust) else {
            return nil
        }
        let shellName = URL(fileURLWithPath: trustedShell).lastPathComponent
        guard !Self.unsupportedShells.contains(shellName) else {
            return nil
        }
        let key = ProbeCacheKey(
            shell: trustedShell,
            path: env["PATH"],
            xdgConfig: env["XDG_CONFIG_HOME"],
            xdgCache: env["XDG_CACHE_HOME"]
        )
        if let cached = cachedProbe[key] {
            cachedLocationStorage.withLock { $0.probe = cached }
            return cached
        }
        let script = #"echo "jackin_path=$(command -v jackin 2>/dev/null || true)"; echo "xdg_config=${XDG_CONFIG_HOME:-}"; echo "xdg_cache=${XDG_CACHE_HOME:-}"; echo jackin_probe=end"#
        guard let output = try? await runner.run(
            executable: trustedShell,
            arguments: ["-lc", script],
            environment: env,
            timeout: .seconds(3)
        ), output.status == 0 else {
            return nil
        }
        let text = String(decoding: output.stdout, as: UTF8.self)
        guard let parsed = Self.parseLoginProbe(text) else { return nil }
        cachedProbe[key] = parsed
        cachedLocationStorage.withLock { $0.probe = parsed }
        return parsed
    }
}

private extension String {
    func stripPrefix(_ prefix: String) -> String? {
        guard hasPrefix(prefix) else { return nil }
        return String(dropFirst(prefix.count))
    }
}
