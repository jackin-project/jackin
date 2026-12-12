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

    private func waitForMarker(_ url: URL, timeout: Duration = .seconds(3)) async throws {
        let deadline = ContinuousClock.now + timeout
        while !FileManager.default.fileExists(atPath: url.path) {
            if ContinuousClock.now >= deadline {
                XCTFail("Timed out waiting for marker \(url.lastPathComponent)")
                return
            }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    func test_refreshSingleFlight() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let refreshCalls = dir.appending(path: "refresh_calls")
        let refreshHold = dir.appending(path: "refresh_hold")
        let refreshStarted = dir.appending(path: "refresh_started")
        let refreshRelease = dir.appending(path: "refresh_release")
        let readHold = dir.appending(path: "read_hold")
        let readStarted = dir.appending(path: "read_started")
        let readRelease = dir.appending(path: "read_release")
        let readLock = dir.appending(path: "read_lock")
        let overlapMarker = dir.appending(path: "overlap")

        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "refresh" ] && [ "$3" = "--json" ]; then
          if [ -f "\(readLock.path)" ]; then
            echo overlap > "\(overlapMarker.path)"
          fi
          echo refresh >> "\(refreshCalls.path)"
          touch "\(refreshStarted.path)"
          if [ -f "\(refreshHold.path)" ]; then
            i=0
            while [ ! -f "\(refreshRelease.path)" ] && [ "$i" -lt 600 ]; do
              sleep 0.01
              i=$((i + 1))
            done
          fi
          printf '%s\n' '{"schema":3,"generated_at":1797041087,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"work@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041087,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"session":{"kind":"consumption","unit":"percent","used":44,"limit":100}}}}],"spend_priority":[],"summary":{"total":1,"refreshed":1,"skipped":0,"failed":0,"hubs_failed":0}}'
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
          touch "\(readLock.path)"
          touch "\(readStarted.path)"
          if [ -f "\(readHold.path)" ]; then
            i=0
            while [ ! -f "\(readRelease.path)" ] && [ "$i" -lt 600 ]; do
              sleep 0.01
              i=$((i + 1))
            done
          fi
          rm -f "\(readLock.path)"
          printf '%s\n' '{"schema":3,"generated_at":1797041080,"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":1}],"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"work@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041080,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"session":{"kind":"consumption","unit":"percent","used":11,"limit":100}}}}],"spend_priority":[]}'
          exit 0
        fi
        exit 2
        """
        let executable = try writeExecutable(script, in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: executable.path, configDirectory: configDir.path)
        ).get()

        FileManager.default.createFile(atPath: refreshHold.path, contents: nil)
        let source = ProcessUsageSource()
        let first = Task { await source.beginRefresh(using: connection, force: true) }
        try await waitForMarker(refreshStarted)
        let second = Task { await source.beginRefresh(using: connection, force: true) }
        for _ in 0..<40 { await Task.yield() }
        try await Task.sleep(for: .milliseconds(60))
        FileManager.default.createFile(atPath: refreshRelease.path, contents: nil)

        let firstResult = await first.value
        let secondResult = await second.value
        XCTAssertEqual(firstResult, secondResult)
        XCTAssertEqual(firstResult?.summary, JackinRefreshSummary(total: 1, refreshed: 1, skipped: 0, failed: 0, hubsFailed: 0))
        XCTAssertEqual(firstResult?.hasAccounts, true)
        XCTAssertEqual(firstResult?.hasUsage, true)
        let callLog = try String(contentsOf: refreshCalls, encoding: .utf8)
            .split(whereSeparator: \.isNewline)
        XCTAssertEqual(callLog.count, 1)
        let snapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(snapshots?["claude@10000001-0000-4000-8000-000000000001"]?.line(label: "Session"),
                       .progress(label: "Session", used: 44, limit: 100, format: .percent))

        try? FileManager.default.removeItem(at: refreshHold)
        try? FileManager.default.removeItem(at: refreshStarted)
        try? FileManager.default.removeItem(at: refreshRelease)
        FileManager.default.createFile(atPath: readHold.path, contents: nil)

        let secondSource = ProcessUsageSource()
        let readTask = Task { await secondSource.beginRefresh(using: connection, force: false) }
        try await waitForMarker(readStarted)
        let forcedTask = Task { await secondSource.beginRefresh(using: connection, force: true) }
        for _ in 0..<40 { await Task.yield() }
        try await Task.sleep(for: .milliseconds(60))
        FileManager.default.createFile(atPath: readRelease.path, contents: nil)

        let readOutcome = await readTask.value
        let forcedOutcome = await forcedTask.value
        XCTAssertNil(readOutcome?.summary)
        XCTAssertEqual(forcedOutcome?.summary, JackinRefreshSummary(total: 1, refreshed: 1, skipped: 0, failed: 0, hubsFailed: 0))
        XCTAssertFalse(FileManager.default.fileExists(atPath: overlapMarker.path))
        let secondSnapshots = await secondSource.latestSnapshots(using: connection)
        XCTAssertEqual(secondSnapshots?["claude@10000001-0000-4000-8000-000000000001"]?.line(label: "Session"),
                       .progress(label: "Session", used: 44, limit: 100, format: .percent))
    }

    func testActiveRefreshDecodingAndProviderNameFallback() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let modeFile = dir.appending(path: "mode")

        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        mode=$(cat "\(modeFile.path)" 2>/dev/null || echo normal)
        if [ "$mode" = "empty-exit1-stderr" ]; then
          echo "database locked" >&2
          exit 1
        fi
        if [ "$mode" = "empty-exit1-quiet" ]; then
          exit 1
        fi
        if [ "$mode" = "schema-2" ]; then
          echo '{"schema":2,"generated_at":1797041087,"accounts":[]}'
          exit 0
        fi
        if [ "$mode" = "schema-4" ]; then
          echo '{"schema":4,"generated_at":1797041087,"accounts":[]}'
          exit 0
        fi
        if [ "$mode" = "never-read" ]; then
          echo '{"schema":3,"generated_at":1797041087,"has_usage":false,"providers":[{"id":"mystery-ai","name":"Mystery AI","status":"connected","account_count":1}],"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"mystery-ai","label":"lab"},"acquisition":"polled_api","freshness":"never_read","stale":true,"outcome":{"state":"ok"},"usage":null}],"spend_priority":[]}'
          exit 4
        fi
        if [ "$1" = "usage" ] && [ "$2" = "refresh" ] && [ "$3" = "--json" ]; then
          echo '{"schema":3,"generated_at":1797041090,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"mystery-ai","label":"lab"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041090,"outcome":{"state":"failed","kind":"rate_limited","message":"rate limited","recovery":"retry_or_wait"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":25,"limit":100}}}}],"spend_priority":[],"summary":{"total":3,"refreshed":1,"skipped":1,"failed":1,"hubs_failed":2}}'
          exit 1
        fi
        echo '{"schema":3,"generated_at":1797041080,"providers":[{"id":"mystery-ai","name":"Mystery AI","status":"connected","account_count":1}],"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"mystery-ai","label":"lab"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041080,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":10,"limit":100}}}}],"spend_priority":[]}'
        exit 0
        """
        let executable = try writeExecutable(script, in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: executable.path, configDirectory: configDir.path)
        ).get()
        let source = ProcessUsageSource()

        let readResult = await source.beginRefresh(using: connection, force: false)
        XCTAssertNil(readResult?.failure)
        XCTAssertEqual(readResult?.hasAccounts, true)
        XCTAssertEqual(readResult?.hasUsage, true)

        let refreshResult = await source.beginRefresh(using: connection, force: true)
        XCTAssertNil(refreshResult?.failure)
        XCTAssertEqual(refreshResult?.summary, JackinRefreshSummary(total: 3, refreshed: 1, skipped: 1, failed: 1, hubsFailed: 2))
        let accounts = await source.accounts(using: connection)
        XCTAssertEqual(accounts.first?.customProviderName, "Mystery AI")
        XCTAssertEqual(accounts.first?.provider.displayName, "Mystery AI")

        try "never-read".write(to: modeFile, atomically: true, encoding: .utf8)
        let neverReadSource = ProcessUsageSource()
        let neverRead = await neverReadSource.beginRefresh(using: connection, force: false)
        XCTAssertNil(neverRead?.failure)
        XCTAssertEqual(neverRead?.hasAccounts, true)
        XCTAssertEqual(neverRead?.hasUsage, false)

        try "empty-exit1-stderr".write(to: modeFile, atomically: true, encoding: .utf8)
        let stderrFailure = await ProcessUsageSource().beginRefresh(using: connection, force: true)
        XCTAssertEqual(stderrFailure?.failure?.message, "database locked")

        try "empty-exit1-quiet".write(to: modeFile, atomically: true, encoding: .utf8)
        let quietFailure = await ProcessUsageSource().beginRefresh(using: connection, force: true)
        XCTAssertEqual(quietFailure?.failure?.message, "jackin exited with code 1.")

        try "schema-2".write(to: modeFile, atomically: true, encoding: .utf8)
        let schema2 = await ProcessUsageSource().beginRefresh(using: connection, force: false)
        XCTAssertEqual(schema2?.failure?.kind, .schemaMismatch(found: 2, expected: 3))

        try "schema-4".write(to: modeFile, atomically: true, encoding: .utf8)
        let schema4 = await ProcessUsageSource().beginRefresh(using: connection, force: false)
        XCTAssertEqual(schema4?.failure?.kind, .schemaMismatch(found: 4, expected: 3))
    }

    func testCancelRefreshTerminatesInFlightChildAndPreservesLastSuccess() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let started = dir.appending(path: "started")
        let pidFile = dir.appending(path: "child.pid")
        let failReads = dir.appending(path: "fail_reads")

        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "refresh" ] && [ "$3" = "--json" ]; then
          echo $$ > "\(pidFile.path)"
          touch "\(started.path)"
          exec sleep 30
        fi
        if [ -f "\(failReads.path)" ]; then
          echo "offline" >&2
          exit 2
        fi
        echo '{"schema":3,"generated_at":1797041080,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"keep@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041080,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"weekly":{"kind":"consumption","unit":"percent","used":33,"limit":100}}}}],"spend_priority":[]}'
        exit 0
        """
        let executable = try writeExecutable(script, in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: executable.path, configDirectory: configDir.path)
        ).get()

        let source = ProcessUsageSource()
        let initial = await source.beginRefresh(using: connection, force: false)
        XCTAssertNil(initial?.failure)
        let initialAccounts = await source.accounts(using: connection)
        let savedAccount = try XCTUnwrap(initialAccounts.first)
        XCTAssertEqual(savedAccount.label, "keep@example.invalid")

        await source.cancelRefresh()
        let afterIdleCancel = await source.accounts(using: connection)
        XCTAssertEqual(afterIdleCancel.map(\.cardID), [savedAccount.cardID])

        FileManager.default.createFile(atPath: failReads.path, contents: nil)
        let refreshStart = ContinuousClock.now
        let inFlightTask = Task { await source.beginRefresh(using: connection, force: true) }
        try await waitForMarker(started)
        let childPID = Int32(try String(contentsOf: pidFile, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines))
        await source.cancelRefresh()
        let cancelledOutcome = await inFlightTask.value
        XCTAssertLessThan(ContinuousClock.now - refreshStart, .seconds(3))
        XCTAssertNil(cancelledOutcome?.summary)
        XCTAssertNotNil(cancelledOutcome?.failure)

        if let childPID {
            var exited = false
            for _ in 0..<50 {
                if Darwin.kill(childPID, 0) != 0 {
                    exited = true
                    break
                }
                try await Task.sleep(for: .milliseconds(20))
            }
            XCTAssertTrue(exited, "cancelled child process must terminate")
        }

        let preservedAccounts = await source.accounts(using: connection)
        XCTAssertEqual(preservedAccounts.map(\.cardID), [savedAccount.cardID])
        let preservedSnapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(preservedSnapshots?[savedAccount.cardID]?.line(label: "Weekly"),
                       .progress(label: "Weekly", used: 33, limit: 100, format: .percent))

        try? FileManager.default.removeItem(at: failReads)
        try? FileManager.default.removeItem(at: started)
        let readHold = dir.appending(path: "read_hold")
        let readRelease = dir.appending(path: "read_release")
        let readScript = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
          touch "\(started.path)"
          if [ -f "\(readHold.path)" ]; then
            i=0
            while [ ! -f "\(readRelease.path)" ] && [ "$i" -lt 400 ]; do
              sleep 0.01
              i=$((i + 1))
            done
          fi
          echo '{"schema":3,"generated_at":1797041095,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"keep@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041095,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"weekly":{"kind":"consumption","unit":"percent","used":41,"limit":100}}}}],"spend_priority":[]}'
          exit 0
        fi
        exit 2
        """
        let readExec = try writeExecutable(readScript, in: dir, name: "jackin-read")
        let readConnection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: readExec.path, configDirectory: configDir.path)
        ).get()
        let readSource = ProcessUsageSource()
        FileManager.default.createFile(atPath: readHold.path, contents: nil)
        let readTask = Task { await readSource.beginRefresh(using: readConnection, force: false) }
        try await waitForMarker(started)
        await readSource.cancelRefresh()
        FileManager.default.createFile(atPath: readRelease.path, contents: nil)
        let readResult = await readTask.value
        XCTAssertNil(readResult?.failure)
    }
}
