// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct LocatedJackin: Equatable, Sendable {
    let executablePath: String
    let version: String
    let environment: [String: String]
}

struct JackinLocator: Sendable {
    let trust: FileTrust
    let runner: JackinProcessRunner

    init(trust: FileTrust = .current, runner: JackinProcessRunner = JackinProcessRunner()) {
        self.trust = trust
        self.runner = runner
    }

    func locate(using connection: ValidatedJackinConnection) async -> Result<LocatedJackin, JackinConnectionFailure> {
        var env = ProcessInfo.processInfo.environment
        if let configDir = connection.configDirectory {
            env["XDG_CONFIG_HOME"] = configDir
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
        for dir in Self.searchDirectories(in: env) {
            let candidate = URL(fileURLWithPath: dir).appending(path: "jackin", directoryHint: .notDirectory).path
            guard searched.insert(candidate).inserted else { continue }
            guard let trusted = try? ValidatedJackinConnection.binaryPath(candidate, trust: trust) else { continue }
            if let version = try? await probeVersion(at: trusted, environment: env) {
                return .success(LocatedJackin(executablePath: trusted, version: version, environment: env))
            }
        }

        if let shellResult = await probeLoginShell(in: env) {
            env = Self.merging(shellEnv: shellResult.env, into: env, connection: connection)
            if let path = shellResult.path,
               let trusted = try? ValidatedJackinConnection.binaryPath(path, trust: trust),
               let version = try? await probeVersion(at: trusted, environment: env) {
                return .success(LocatedJackin(executablePath: trusted, version: version, environment: env))
            }
        }

        return .failure(JackinConnectionFailure(message: String(localized: "jackin binary not found.")))
    }

    private static func searchDirectories(in env: [String: String]) -> [String] {
        var dirs: [String] = []
        let home = env["HOME"] ?? NSHomeDirectory()
        dirs.append("\(home)/.local/bin")
        dirs.append("\(home)/.cargo/bin")
        dirs.append("/opt/homebrew/bin")
        dirs.append("/usr/local/bin")
        if let pathEnv = env["PATH"] {
            for entry in pathEnv.split(separator: ":").map(String.init) where entry.hasPrefix("/") {
                dirs.append(entry)
            }
        }
        return dirs
    }

    private static func merging(
        shellEnv: (xdgConfig: String?, xdgCache: String?),
        into base: [String: String],
        connection: ValidatedJackinConnection
    ) -> [String: String] {
        var updated = base
        if connection.configDirectory == nil, let cfg = shellEnv.xdgConfig, !cfg.isEmpty {
            updated["XDG_CONFIG_HOME"] = cfg
        }
        if updated["XDG_CACHE_HOME"] == nil, let cache = shellEnv.xdgCache, !cache.isEmpty {
            updated["XDG_CACHE_HOME"] = cache
        }
        return updated
    }

    private func probeVersion(at path: String, environment: [String: String]) async throws(JackinConnectionFailure) -> String {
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
            return version
        } catch let failure as JackinConnectionFailure {
            throw failure
        } catch {
            throw JackinConnectionFailure(message: error.localizedDescription)
        }
    }

    private func probeLoginShell(
        in env: [String: String]
    ) async -> (path: String?, env: (xdgConfig: String?, xdgCache: String?))? {
        guard let shell = env["SHELL"], shell.hasPrefix("/"),
              FileManager.default.isExecutableFile(atPath: shell) else {
            return nil
        }
        let script = "command -v jackin || true; printf '\\n%s\\n%s\\n' \"${XDG_CONFIG_HOME:-}\" \"${XDG_CACHE_HOME:-}\""
        guard let output = try? await runner.run(
            executable: shell,
            arguments: ["-lc", script],
            environment: env,
            timeout: .seconds(3)
        ), output.status == 0 else {
            return nil
        }
        let text = String(decoding: output.stdout, as: UTF8.self)
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false).map {
            String($0).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        let binaryPath = lines.first.flatMap { $0.hasPrefix("/") ? $0 : nil }
        let xdgConfig = lines.count > 1 && !lines[1].isEmpty ? lines[1] : nil
        let xdgCache = lines.count > 2 && !lines[2].isEmpty ? lines[2] : nil
        return (binaryPath, (xdgConfig, xdgCache))
    }
}
