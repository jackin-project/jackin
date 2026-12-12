// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import Foundation
import XCTest
@testable import JackinUsage

struct ExternalJackinCLI {
    let rootDir: URL
    let homeDir: URL
    let configDir: URL
    let cacheDir: URL
    let stateDir: URL
    let binaryURL: URL
    let refreshLogURL: URL
    let refreshStartedMarker: URL
    let sleepModeMarker: URL
    let pauseNextReadMarker: URL
    let readPausedMarker: URL
    let pauseNextRefreshMarker: URL
    let refreshPausedMarker: URL
    let failureFileURL: URL

    init(prefix: String = "jackin-cli") throws {
        rootDir = FileManager.default.temporaryDirectory.appending(path: "\(prefix)-\(UUID().uuidString)", directoryHint: .isDirectory)
        homeDir = rootDir.appending(path: "home", directoryHint: .isDirectory)
        configDir = rootDir.appending(path: "config", directoryHint: .isDirectory)
        cacheDir = rootDir.appending(path: "cache", directoryHint: .isDirectory)
        stateDir = rootDir.appending(path: "state", directoryHint: .isDirectory)
        let localBin = homeDir.appending(path: ".local/bin", directoryHint: .isDirectory)
        binaryURL = localBin.appending(path: "jackin", directoryHint: .notDirectory)
        refreshLogURL = stateDir.appending(path: "refresh.log", directoryHint: .notDirectory)
        refreshStartedMarker = stateDir.appending(path: "refresh_started", directoryHint: .notDirectory)
        sleepModeMarker = stateDir.appending(path: "sleep_mode", directoryHint: .notDirectory)
        pauseNextReadMarker = stateDir.appending(path: "pause_next_read", directoryHint: .notDirectory)
        readPausedMarker = stateDir.appending(path: "read_paused", directoryHint: .notDirectory)
        pauseNextRefreshMarker = stateDir.appending(path: "pause_next_refresh", directoryHint: .notDirectory)
        refreshPausedMarker = stateDir.appending(path: "refresh_paused", directoryHint: .notDirectory)
        failureFileURL = stateDir.appending(path: "failure.txt", directoryHint: .notDirectory)

        try FileManager.default.createDirectory(at: rootDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: homeDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: homeDir.appending(path: ".local", directoryHint: .isDirectory), withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.createDirectory(at: cacheDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.createDirectory(at: stateDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: localBin, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
    }

    var environment: [String: String] {
        [
            "HOME": homeDir.path,
            "PATH": "/usr/bin:/bin",
            "SHELL": "/nonexistent",
            "XDG_CONFIG_HOME": configDir.path,
            "XDG_CACHE_HOME": cacheDir.path,
        ]
    }

    func writeReadStdout(_ json: String) throws {
        try Data(json.utf8).write(to: stateDir.appending(path: "read.stdout"))
    }

    func writeRefreshStdout(_ json: String) throws {
        try Data(json.utf8).write(to: stateDir.appending(path: "refresh.stdout"))
    }

    func setFailure(_ message: String) throws {
        try Data(message.utf8).write(to: failureFileURL)
    }

    func clearFailure() throws {
        if FileManager.default.fileExists(atPath: failureFileURL.path) {
            try FileManager.default.removeItem(at: failureFileURL)
        }
    }

    func setSleepOnRefresh(_ enabled: Bool) throws {
        if enabled {
            FileManager.default.createFile(atPath: sleepModeMarker.path, contents: nil)
        } else if FileManager.default.fileExists(atPath: sleepModeMarker.path) {
            try FileManager.default.removeItem(at: sleepModeMarker)
        }
    }

    func setPauseNextRead(_ enabled: Bool) throws {
        if enabled {
            FileManager.default.createFile(atPath: pauseNextReadMarker.path, contents: nil)
        } else if FileManager.default.fileExists(atPath: pauseNextReadMarker.path) {
            try FileManager.default.removeItem(at: pauseNextReadMarker)
        }
    }

    func resumeRead() throws {
        if FileManager.default.fileExists(atPath: readPausedMarker.path) {
            try FileManager.default.removeItem(at: readPausedMarker)
        }
    }

    func setPauseNextRefresh(_ enabled: Bool) throws {
        if enabled {
            FileManager.default.createFile(atPath: pauseNextRefreshMarker.path, contents: nil)
        } else if FileManager.default.fileExists(atPath: pauseNextRefreshMarker.path) {
            try FileManager.default.removeItem(at: pauseNextRefreshMarker)
        }
    }

    func resumeRefresh() throws {
        if FileManager.default.fileExists(atPath: refreshPausedMarker.path) {
            try FileManager.default.removeItem(at: refreshPausedMarker)
        }
    }

    func refreshInvocationCount() -> Int {
        guard let text = try? String(contentsOf: refreshLogURL, encoding: .utf8) else { return 0 }
        return text.split(whereSeparator: \.isNewline).count
    }

    func installBinary() throws {
        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "refresh" ] && [ "$3" = "--json" ]; then
          echo "refresh" >> "\(refreshLogURL.path)"
          if [ -f "\(sleepModeMarker.path)" ]; then
            touch "\(refreshStartedMarker.path)"
            exec sleep 30
          fi
          if [ -f "\(pauseNextRefreshMarker.path)" ]; then
            rm -f "\(pauseNextRefreshMarker.path)"
            touch "\(refreshPausedMarker.path)"
            while [ -f "\(refreshPausedMarker.path)" ]; do
              sleep 0.02
            done
          fi
          if [ -f "\(failureFileURL.path)" ]; then
            cat "\(failureFileURL.path)" >&2
            exit 1
          fi
          cat "\(stateDir.appending(path: "refresh.stdout").path)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
          if [ -f "\(pauseNextReadMarker.path)" ]; then
            rm -f "\(pauseNextReadMarker.path)"
            touch "\(readPausedMarker.path)"
            while [ -f "\(readPausedMarker.path)" ]; do
              sleep 0.02
            done
          fi
          if [ -f "\(failureFileURL.path)" ]; then
            cat "\(failureFileURL.path)" >&2
            exit 1
          fi
          cat "\(stateDir.appending(path: "read.stdout").path)"
          exit 0
        fi
        exit 2
        """
        try Data(script.utf8).write(to: binaryURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: binaryURL.path)
    }
}

@MainActor
extension QuietWindowTestCase {
    func makeExternalJackinCLI(
        prefix: String = "jackin-cli",
        installScript: Bool = false,
        readStdout: String = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#,
        refreshStdout: String = #"{"schema":3,"generated_at":1800000000,"accounts":[],"spend_priority":[]}"#
    ) throws -> ExternalJackinCLI {
        let cli = try ExternalJackinCLI(prefix: prefix)
        addTeardownBlock { try? FileManager.default.removeItem(at: cli.rootDir) }
        try cli.writeReadStdout(readStdout)
        try cli.writeRefreshStdout(refreshStdout)
        if installScript {
            try cli.installBinary()
        }
        return cli
    }

    func makeConfiguredProcessContainer(
        cli: ExternalJackinCLI,
        commitBinary: Bool = true,
        defaults: UserDefaults,
        now: @escaping () -> Date = Date.init,
        sourceNow: @escaping @Sendable () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) },
        workspaceNotifications: NotificationCenter = NSWorkspace.shared.notificationCenter,
        applicationNotifications: NotificationCenter = .default
    ) throws -> AppContainer {
        let source = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: cli.environment,
            now: sourceNow
        )
        if commitBinary {
            let setup = JackinSettings(defaults: defaults)
            try setup.commitBinaryPath(cli.binaryURL.path)
            try setup.commitConfigDirectory(cli.configDir.path)
        }
        return AppContainer(
            source: source,
            detailsSource: source,
            connection: source,
            defaults: defaults,
            now: now,
            sleep: sleep,
            workspaceNotifications: workspaceNotifications,
            applicationNotifications: applicationNotifications
        )
    }

    func accessibilityAttribute(_ key: String, on node: NSObject) -> String? {
        guard node.responds(to: NSSelectorFromString(key)) else { return nil }
        return node.value(forKey: key) as? String
    }

    func accessibilityTexts(in view: NSView) -> [String] {
        accessibilityNodes(in: view).compactMap { node in
            accessibilityAttribute("accessibilityValue", on: node)
                ?? accessibilityAttribute("accessibilityLabel", on: node)
                ?? accessibilityAttribute("accessibilityTitle", on: node)
        }
    }
}
