// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import XCTest
@testable import JackinUsage

final class ProcessUsageSourceTests: XCTestCase {
    private func makeScriptDirectory() throws -> URL {
        let dir = FileManager.default.temporaryDirectory.appending(path: "jackin-proc-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        return dir
    }

    private func writeExecutable(_ script: String, in dir: URL, name: String = "jackin") throws -> URL {
        let url = dir.appending(path: name, directoryHint: .notDirectory)
        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
        return url
    }

    func testDecodesExitCodeFourAndRejectsSchemaOrExitErrors() throws {
        let exitFourEmpty = JackinProcessResult(
            status: 4,
            stdout: Data(#"{"schema":3,"generated_at":1797041087,"providers":[],"accounts":[],"spend_priority":[]}"#.utf8),
            stderr: Data()
        )
        let mappedEmpty = try ProcessUsageSource.decodeOverviewResult(exitFourEmpty).get()
        XCTAssertTrue(mappedEmpty.accounts.isEmpty)

        let newerSchema = JackinProcessResult(status: 0, stdout: Data(#"{"schema":99}"#.utf8), stderr: Data())
        guard case .failure(let updateApp) = ProcessUsageSource.decodeOverviewResult(newerSchema) else {
            return XCTFail("Expected schema 99 rejection")
        }
        XCTAssertTrue(updateApp.message.contains("Update Jackin Usage"))

        let olderSchema = JackinProcessResult(status: 0, stdout: Data(#"{"schema":2}"#.utf8), stderr: Data())
        guard case .failure(let updateCLI) = ProcessUsageSource.decodeOverviewResult(olderSchema) else {
            return XCTFail("Expected schema 2 rejection")
        }
        XCTAssertTrue(updateCLI.message.contains("Update jackin"))

        let nonZero = JackinProcessResult(status: 2, stdout: Data(), stderr: Data("temporary database busy\n".utf8))
        guard case .failure(let cliFailure) = ProcessUsageSource.decodeOverviewResult(nonZero) else {
            return XCTFail("Expected non-zero exit rejection")
        }
        XCTAssertTrue(cliFailure.message.contains("temporary database busy"))
    }

    func testRejectsOversizedOutput() async throws {
        let dir = try makeScriptDirectory()
        let noisy = try writeExecutable("""
        #!/bin/sh
        head -c 2097152 /dev/zero | tr '\\0' 'a'
        """, in: dir, name: "noisy-stdout")
        let noisyConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: noisy.path)).get()
        let runner = JackinProcessRunner(maxOutputBytes: 1024)
        do {
            _ = try await runner.run(executable: noisyConn.binaryPath!, arguments: [], environment: [:], timeout: .seconds(5))
            XCTFail("Expected output cap error")
        } catch JackinProcessError.outputLimitExceeded {
        } catch {
            XCTFail("Expected outputLimitExceeded, got \(error)")
        }
    }

    func testTimeoutCancelInheritedFDAndLoginProbe() async throws {
        let dir = try makeScriptDirectory()
        let sleeper = try writeExecutable("""
        #!/bin/sh
        sleep 10
        """, in: dir, name: "jackin-sleep")
        let runner = JackinProcessRunner()

        do {
            _ = try await runner.run(executable: sleeper.path, arguments: [], environment: [:], timeout: .milliseconds(80))
            XCTFail("Expected timeout error")
        } catch let error as JackinProcessError {
            guard case .timedOut = error else { return XCTFail("Expected timedOut, got \(error)") }
        }

        let cancelledTask = Task {
            try await runner.run(executable: sleeper.path, arguments: [], environment: [:], timeout: .seconds(5))
        }
        cancelledTask.cancel()
        do {
            _ = try await cancelledTask.value
            XCTFail("Expected CancellationError")
        } catch is CancellationError {
            XCTAssertTrue(cancelledTask.isCancelled)
        }

        let inherited = try writeExecutable("""
        #!/bin/sh
        (sleep 2) &
        echo "done"
        exit 0
        """, in: dir, name: "jackin-fd")
        let started = ContinuousClock.now
        let fdResult = try await runner.run(executable: inherited.path, arguments: [], environment: [:], timeout: .seconds(5))
        XCTAssertEqual(fdResult.status, 0)
        XCTAssertEqual(String(decoding: fdResult.stdout, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines), "done")
        XCTAssertLessThan(ContinuousClock.now - started, .seconds(2))

        let noisyProbe = """
        welcome banner line
        jackin_path=/usr/local/bin/jackin
        xdg_config=/Users/example/.config
        xdg_cache=relative/cache
        jackin_probe=end
        """
        let parsed = JackinLocator.parseLoginProbe(noisyProbe)
        XCTAssertEqual(parsed?.binaryPath, "/usr/local/bin/jackin")
        XCTAssertEqual(parsed?.xdgConfigHome, "/Users/example/.config")
        XCTAssertNil(parsed?.xdgCacheHome)
        XCTAssertNil(JackinLocator.parseLoginProbe("jackin_path=/usr/local/bin/jackin\n"))
    }

    func testLocatorSkipsGroupWritableCandidateBinaryInSearchPath() async throws {
        let root = try makeScriptDirectory()
        let firstDir = root.appending(path: ".local/bin", directoryHint: .isDirectory)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
        try FileManager.default.createDirectory(at: firstDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        let markerFile = root.appending(path: "bad-binary-ran")
        let groupWritable = try writeExecutable("""
        #!/bin/sh
        echo "ran" > "\(markerFile.path)"
        exit 0
        """, in: firstDir)
        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: groupWritable.path)

        let locator = JackinLocator(trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]))
        let located = try? await locator.locate(
            using: .automatic,
            baseEnvironment: [
                "HOME": root.path,
                "PATH": firstDir.path,
                "SHELL": "/nonexistent-shell",
            ]
        ).get()
        XCTAssertNotEqual(located?.executablePath, firstDir.resolvingSymlinksInPath().appending(path: "jackin").path)
        XCTAssertFalse(FileManager.default.fileExists(atPath: markerFile.path))
    }

    func testLocatorNeverExecutesUntrustedShellWhenProbingEnvironment() async throws {
        let root = try makeScriptDirectory()
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
        let binDir = root.appending(path: "bin", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        let markerFile = root.appending(path: "shell-ran")
        let badShell = try writeExecutable("""
        #!/bin/sh
        echo "ran" > "\(markerFile.path)"
        echo "jackin_probe=end"
        exit 0
        """, in: binDir, name: "zsh")
        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: badShell.path)

        let locator = JackinLocator(trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]))
        let located = try? await locator.locate(
            using: .automatic,
            baseEnvironment: [
                "HOME": root.path,
                "PATH": binDir.path,
                "SHELL": badShell.path,
            ]
        ).get()
        XCTAssertNotEqual(located?.executablePath.hasPrefix(binDir.resolvingSymlinksInPath().path), true)
        XCTAssertFalse(FileManager.default.fileExists(atPath: markerFile.path))
    }

    func testConcurrentForcedRefreshesCoalesceWithoutCancelling() async throws {
        let dir = try makeScriptDirectory()
        let slowExecutable = try writeExecutable("""
        #!/bin/sh
        sleep 0.2
        exit 2
        """, in: dir, name: "jackin")
        let connection = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: slowExecutable.path)).get()
        let source = ProcessUsageSource()
        let first = Account(kind: .claude, label: "first@example.com")
        let second = Account(kind: .codex, label: "second@example.com")

        let firstTask = Task { await source.snapshot(for: first, using: connection, force: true) }
        try await Task.sleep(for: .milliseconds(40))
        let secondTask = Task { await source.snapshot(for: second, using: connection, force: true) }

        let (firstResult, secondResult) = await (firstTask.value, secondTask.value)
        guard case .failure(let firstFailure) = firstResult,
              case .failure(let secondFailure) = secondResult else {
            return XCTFail("Expected both concurrent refreshes to observe the process failure")
        }
        XCTAssertEqual(firstFailure, secondFailure)
        XCTAssertTrue(firstFailure.message.contains("did not report a valid jackin version"))
        XCTAssertTrue(secondFailure.message.contains("did not report a valid jackin version"))
    }

    func testRunnerDrainsStderrPastRetentionCapWithoutBlocking() async throws {
        let dir = try makeScriptDirectory()
        let script = try writeExecutable("""
        #!/bin/sh
        yes error_line | head -n 140000 >&2
        echo "done-stdout"
        """, in: dir, name: "noisy")

        let runner = JackinProcessRunner()
        let output = try await runner.run(
            executable: script.path,
            arguments: [],
            environment: [:],
            timeout: .seconds(5)
        )
        XCTAssertEqual(output.status, 0)
        XCTAssertEqual(String(decoding: output.stdout, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines), "done-stdout")
        XCTAssertLessThanOrEqual(output.stderr.count, runner.maxStderrBytes)
    }

    @MainActor
    func testSkippedOrFailedAccountHealthSurfacesActiveProcessFailure() async throws {
        let account = Account(kind: .claude, label: "skip@example.com")
        let runtime = SourceRuntime(account: account, descriptors: [], source: ProcessUsageSource()) {
            .failure(JackinConnectionFailure(message: "temporary failure"))
        }
        let store = WidgetDataStore(
            registry: WidgetRegistry.from([runtime]),
            providers: [runtime],
            defaults: isolatedDefaults()
        )
        store.accountHealth = [
            account.cardID: AccountHealth(
                providerID: account.cardID,
                outcome: .skipped(.withinPollCooldown, retryAt: nil),
                acquisition: .polledApi
            )
        ]
        await store.refresh(providerID: account.cardID, force: true)
        let health = store.concealed.health(for: account.cardID)
        guard case .failed(let message, _, _) = health?.outcome else {
            return XCTFail("Expected skipped account health to surface active process failure")
        }
        XCTAssertEqual(message, "temporary failure")
        XCTAssertEqual(health?.acquisition, .polledApi)

        store.accountHealth[account.cardID] = AccountHealth(
            providerID: account.cardID,
            outcome: .failed(message: "stale failure", recovery: .reconnect, retryAt: Date(timeIntervalSince1970: 1_797_041_500)),
            acquisition: .polledApi
        )
        await store.refresh(providerID: account.cardID, force: true)
        let replacedHealth = store.concealed.health(for: account.cardID)
        guard case .failed(let replacedMessage, let replacedRecovery, let replacedRetryAt) = replacedHealth?.outcome else {
            return XCTFail("Expected newer process failure to replace stale failed health message")
        }
        XCTAssertEqual(replacedMessage, "temporary failure")
        XCTAssertEqual(replacedRecovery, .retryOrWait)
        XCTAssertNil(replacedRetryAt)

        let expectedRetryAt = Date(timeIntervalSince1970: 1_797_042_000)
        store.accountHealth[account.cardID] = AccountHealth(
            providerID: account.cardID,
            outcome: .failed(message: "temporary failure", recovery: .reconnect, retryAt: expectedRetryAt),
            acquisition: .polledApi
        )
        let preservedHealth = store.concealed.health(for: account.cardID)
        guard case .failed(let preservedMessage, let preservedRecovery, let preservedRetryAt) = preservedHealth?.outcome else {
            return XCTFail("Expected matching failure message to preserve account recovery metadata")
        }
        XCTAssertEqual(preservedMessage, "temporary failure")
        XCTAssertEqual(preservedRecovery, .reconnect)
        XCTAssertEqual(preservedRetryAt, expectedRetryAt)
    }
}
