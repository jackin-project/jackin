// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import XCTest
import os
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
            stdout: Data(#"{"schema":4,"generated_at":1797041087,"providers":[],"accounts":[],"spend_priority":[]}"#.utf8),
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

        let schemaThree = JackinProcessResult(status: 0, stdout: Data(#"{"schema":3}"#.utf8), stderr: Data())
        guard case .failure(let updateForSpendStart) = ProcessUsageSource.decodeOverviewResult(schemaThree) else {
            return XCTFail("Expected schema 3 rejection")
        }
        XCTAssertTrue(updateForSpendStart.message.contains("Update jackin"))

        let nonZero = JackinProcessResult(status: 2, stdout: Data(), stderr: Data("temporary database busy\n".utf8))
        guard case .failure(let cliFailure) = ProcessUsageSource.decodeOverviewResult(nonZero) else {
            return XCTFail("Expected non-zero exit rejection")
        }
        XCTAssertTrue(cliFailure.message.contains("temporary database busy"))

        let exitOneWithSummary = JackinProcessResult(
            status: 1,
            stdout: Data(#"{"schema":4,"generated_at":1797041090,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"mystery-ai","label":"lab"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041090,"outcome":{"state":"failed","kind":"rate_limited","message":"rate limited","recovery":"retry_or_wait"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":25,"limit":100}}}}],"spend_priority":[],"summary":{"total":3,"refreshed":1,"skipped":1,"failed":1,"hubs_failed":2}}"#.utf8),
            stderr: Data()
        )
        let mappedExitOne = try ProcessUsageSource.decodeOverviewResult(
            exitOneWithSummary,
            fallbackProviderNames: ["mystery-ai": "Mystery AI"]
        ).get()
        XCTAssertEqual(mappedExitOne.summary, JackinRefreshSummary(total: 3, refreshed: 1, skipped: 1, failed: 1, hubsFailed: 2))
        XCTAssertTrue(mappedExitOne.hasUsage)
        XCTAssertEqual(mappedExitOne.accounts.first?.customProviderName, "Mystery AI")

        let neverReadExitFour = JackinProcessResult(
            status: 4,
            stdout: Data(#"{"schema":4,"generated_at":1797041087,"providers":[{"id":"mystery-ai","name":"Mystery AI","status":"connected","account_count":1}],"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"mystery-ai","label":"lab"},"acquisition":"polled_api","freshness":"never_read","stale":true,"outcome":{"state":"ok"},"usage":null}],"spend_priority":[]}"#.utf8),
            stderr: Data()
        )
        let mappedNeverRead = try ProcessUsageSource.decodeOverviewResult(neverReadExitFour).get()
        XCTAssertFalse(mappedNeverRead.accounts.isEmpty)
        XCTAssertFalse(mappedNeverRead.hasUsage)
        XCTAssertFalse(mappedNeverRead.hasFailures)

        let emptyStderrExitOne = JackinProcessResult(status: 1, stdout: Data(), stderr: Data("database locked\n".utf8))
        guard case .failure(let stderrFailure) = ProcessUsageSource.decodeOverviewResult(emptyStderrExitOne) else {
            return XCTFail("Expected empty exit 1 stderr failure")
        }
        XCTAssertEqual(stderrFailure.message, "database locked")

        let quietExitOne = JackinProcessResult(status: 1, stdout: Data(), stderr: Data())
        guard case .failure(let quietFailure) = ProcessUsageSource.decodeOverviewResult(quietExitOne) else {
            return XCTFail("Expected quiet exit 1 failure")
        }
        XCTAssertEqual(quietFailure.message, "jackin exited with code 1.")

        let noisySecretStderr = JackinProcessResult(
            status: 2,
            stdout: Data(),
            stderr: Data(("HTTP 401 Authorization: Bearer opaque-secret-marker-999\n" + String(repeating: "z", count: 2000)).utf8)
        )
        guard case .failure(let secretFailure) = ProcessUsageSource.decodeOverviewResult(noisySecretStderr) else {
            return XCTFail("Expected redacted stderr failure")
        }
        XCTAssertFalse(secretFailure.message.contains("opaque-secret-marker-999"))
        XCTAssertTrue(secretFailure.message.contains("[REDACTED]"))
        XCTAssertLessThanOrEqual(secretFailure.message.unicodeScalars.count, 260)

        let opaque40 = ["9876543210", "zyxwvutSRQ", "PONMLKJIHG", "FEDCBA1234"].joined()
        let authEqualsStderr = JackinProcessResult(
            status: 2,
            stdout: Data(),
            stderr: Data("HTTP 401 Authorization=Bearer \(opaque40)\n".utf8)
        )
        guard case .failure(let authEqualsFailure) = ProcessUsageSource.decodeOverviewResult(authEqualsStderr) else {
            return XCTFail("Expected redacted Authorization= failure")
        }
        XCTAssertFalse(authEqualsFailure.message.contains(opaque40))
        XCTAssertEqual(authEqualsFailure.message, "HTTP 401 Authorization=[REDACTED]")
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

        let pidFile = dir.appending(path: "sleep.pid")
        let startedMarker = dir.appending(path: "sleep.started")
        let recordedSleep = try writeExecutable("""
        #!/bin/sh
        echo $$ > "\(pidFile.path)"
        touch "\(startedMarker.path)"
        exec sleep 30
        """, in: dir, name: "sleep-pid")
        let cancelStart = ContinuousClock.now
        let pidCancelledTask = Task {
            try await runner.run(executable: recordedSleep.path, arguments: [], environment: [:], timeout: .seconds(30))
        }
        try await waitForMarker(startedMarker)
        let childPID = Int32(try String(contentsOf: pidFile, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines))
        pidCancelledTask.cancel()
        do {
            _ = try await pidCancelledTask.value
            XCTFail("Expected CancellationError")
        } catch is CancellationError {
            XCTAssertLessThan(ContinuousClock.now - cancelStart, .seconds(3))
        }
        if let childPID {
            var exited = false
            for _ in 0..<50 {
                if Darwin.kill(childPID, 0) != 0 {
                    exited = true
                    break
                }
                try await Task.sleep(for: .milliseconds(20))
            }
            XCTAssertTrue(exited, "cancelled OS sleep child must terminate")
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
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let slowExecutable = try writeExecutable("""
        #!/bin/sh
        sleep 0.2
        exit 2
        """, in: dir, name: "jackin")
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: slowExecutable.path, configDirectory: configDir.path)
        ).get()
        let source = ProcessUsageSource(
            systemDirectories: [],
            baseEnvironment: [
                "HOME": dir.path,
                "PATH": "/usr/bin:/bin",
                "SHELL": "/nonexistent",
                "XDG_CONFIG_HOME": configDir.path,
                "XDG_CACHE_HOME": dir.path,
            ]
        )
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

    private func waitUntilCondition(timeout: Duration = .seconds(2), _ condition: () -> Bool) async throws {
        let deadline = ContinuousClock.now + timeout
        while !condition() {
            guard ContinuousClock.now < deadline else {
                XCTFail("Timed out waiting")
                return
            }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    private func makeIsolatedEnvironment(dir: URL, configDir: URL) -> [String: String] {
        [
            "HOME": dir.path,
            "PATH": "/usr/bin:/bin",
            "SHELL": "/nonexistent",
            "XDG_CONFIG_HOME": configDir.path,
            "XDG_CACHE_HOME": dir.path,
        ]
    }

    func test_refreshSingleFlight() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let dummyBinary = try writeExecutable("", in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: dummyBinary.path, configDirectory: configDir.path)
        ).get()

        let readPayload = #"{"schema":4,"generated_at":1797041080,"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":1}],"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"work@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041080,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"session":{"kind":"consumption","unit":"percent","used":11,"limit":100}}}}],"spend_priority":[]}"#
        let refreshPayload = #"{"schema":4,"generated_at":1797041087,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"work@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041087,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"session":{"kind":"consumption","unit":"percent","used":44,"limit":100}}}}],"spend_priority":[],"summary":{"total":1,"refreshed":1,"skipped":0,"failed":0,"hubs_failed":0}}"#

        final class FlightState: @unchecked Sendable {
            private let lock = OSAllocatedUnfairLock(initialState: (
                holdRefresh: true,
                refreshWaiter: Optional<CheckedContinuation<Void, Never>>.none,
                holdRead: false,
                readWaiter: Optional<CheckedContinuation<Void, Never>>.none,
                refreshCalls: 0,
                readInFlight: false,
                overlapped: false
            ))

            func enterRefresh() async {
                await withCheckedContinuation { continuation in
                    let shouldResumeImmediately = lock.withLock { s -> Bool in
                        if s.readInFlight { s.overlapped = true }
                        s.refreshCalls += 1
                        if s.holdRefresh {
                            s.refreshWaiter = continuation
                            return false
                        }
                        return true
                    }
                    if shouldResumeImmediately {
                        continuation.resume()
                    }
                }
            }

            func enterRead() async {
                await withCheckedContinuation { continuation in
                    let shouldResumeImmediately = lock.withLock { s -> Bool in
                        s.readInFlight = true
                        if s.holdRead {
                            s.readWaiter = continuation
                            return false
                        }
                        return true
                    }
                    if shouldResumeImmediately {
                        continuation.resume()
                    }
                }
                lock.withLock { $0.readInFlight = false }
            }

            func isRefreshPaused() -> Bool { lock.withLock { $0.refreshWaiter != nil } }
            func isReadPaused() -> Bool { lock.withLock { $0.readWaiter != nil } }
            func refreshCallCount() -> Int { lock.withLock { $0.refreshCalls } }
            func didOverlap() -> Bool { lock.withLock { $0.overlapped } }

            func releaseRefresh() {
                let waiter = lock.withLock { s -> CheckedContinuation<Void, Never>? in
                    s.holdRefresh = false
                    let w = s.refreshWaiter
                    s.refreshWaiter = nil
                    return w
                }
                waiter?.resume()
            }

            func holdNextRead() {
                lock.withLock { $0.holdRead = true }
            }

            func releaseRead() {
                let waiter = lock.withLock { s -> CheckedContinuation<Void, Never>? in
                    s.holdRead = false
                    let w = s.readWaiter
                    s.readWaiter = nil
                    return w
                }
                waiter?.resume()
            }
        }

        let flight = FlightState()
        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0 (50a6115a)\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--json"] {
                await flight.enterRefresh()
                return JackinProcessResult(status: 0, stdout: Data(refreshPayload.utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                await flight.enterRead()
                return JackinProcessResult(status: 0, stdout: Data(readPayload.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data())
        }

        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )
        let first = Task { await source.beginRefresh(using: connection, force: true) }
        try await waitUntilCondition { flight.isRefreshPaused() }
        let second = Task { await source.beginRefresh(using: connection, force: true) }
        await Task.yield()
        flight.releaseRefresh()

        let firstResult = await first.value
        let secondResult = await second.value
        XCTAssertEqual(firstResult, secondResult)
        XCTAssertEqual(firstResult?.summary, JackinRefreshSummary(total: 1, refreshed: 1, skipped: 0, failed: 0, hubsFailed: 0))
        XCTAssertEqual(firstResult?.hasAccounts, true)
        XCTAssertEqual(firstResult?.hasUsage, true)
        XCTAssertEqual(flight.refreshCallCount(), 1)
        let snapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(snapshots?["claude@10000001-0000-4000-8000-000000000001"]?.line(label: "Session"),
                       .progress(label: "Session", used: 44, limit: 100, format: .percent))

        flight.holdNextRead()
        let secondSource = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )
        let readTask = Task { await secondSource.beginRefresh(using: connection, force: false) }
        try await waitUntilCondition { flight.isReadPaused() }
        let forcedTask = Task { await secondSource.beginRefresh(using: connection, force: true) }
        await Task.yield()
        flight.releaseRead()

        let readOutcome = await readTask.value
        let forcedOutcome = await forcedTask.value
        XCTAssertNil(readOutcome?.summary)
        XCTAssertEqual(forcedOutcome?.summary, JackinRefreshSummary(total: 1, refreshed: 1, skipped: 0, failed: 0, hubsFailed: 0))
        XCTAssertFalse(flight.didOverlap())
        let secondSnapshots = await secondSource.latestSnapshots(using: connection)
        XCTAssertEqual(secondSnapshots?["claude@10000001-0000-4000-8000-000000000001"]?.line(label: "Session"),
                       .progress(label: "Session", used: 44, limit: 100, format: .percent))
    }

    func testActiveRefreshPreservesProviderNamesAcrossRefresh() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let dummyBinary = try writeExecutable("", in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: dummyBinary.path, configDirectory: configDir.path)
        ).get()

        let readJSON = #"{"schema":4,"generated_at":1797041080,"providers":[{"id":"mystery-ai","name":"Mystery AI","status":"connected","account_count":1}],"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"mystery-ai","label":"lab"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041080,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":10,"limit":100}}}}],"spend_priority":[]}"#
        let refreshJSON = #"{"schema":4,"generated_at":1797041090,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"mystery-ai","label":"lab"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041090,"outcome":{"state":"failed","kind":"rate_limited","message":"rate limited","recovery":"retry_or_wait"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":25,"limit":100}}}}],"spend_priority":[],"summary":{"total":3,"refreshed":1,"skipped":1,"failed":1,"hubs_failed":2}}"#

        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0 (50a6115a)\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--json"] {
                return JackinProcessResult(status: 1, stdout: Data(refreshJSON.utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                return JackinProcessResult(status: 0, stdout: Data(readJSON.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data())
        }
        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )

        let readResult = await source.beginRefresh(using: connection, force: false)
        XCTAssertNil(readResult?.failure)
        XCTAssertEqual(readResult?.hasAccounts, true)
        XCTAssertEqual(readResult?.hasUsage, true)
        XCTAssertEqual(readResult?.hasFailures, false)

        let refreshResult = await source.beginRefresh(using: connection, force: true)
        XCTAssertNil(refreshResult?.failure)
        XCTAssertEqual(refreshResult?.hasFailures, true)
        XCTAssertEqual(refreshResult?.summary, JackinRefreshSummary(total: 3, refreshed: 1, skipped: 1, failed: 1, hubsFailed: 2))
        let accounts = await source.accounts(using: connection)
        XCTAssertEqual(accounts.first?.customProviderName, "Mystery AI")
        XCTAssertEqual(accounts.first?.provider.displayName, "Mystery AI")
    }

    func testCancelRefreshPreservesLastSuccessAndLeavesReadFlightRunning() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let dummyBinary = try writeExecutable("", in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: dummyBinary.path, configDirectory: configDir.path)
        ).get()

        let readInitialJSON = #"{"schema":4,"generated_at":1797041080,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"keep@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041080,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"weekly":{"kind":"consumption","unit":"percent","used":33,"limit":100}}}}],"spend_priority":[]}"#
        let readLaterJSON = #"{"schema":4,"generated_at":1797041095,"accounts":[{"account":{"id":"10000001-0000-4000-8000-000000000001","provider":"claude","label":"keep@example.invalid"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041095,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"weekly":{"kind":"consumption","unit":"percent","used":41,"limit":100}}}}],"spend_priority":[]}"#

        final class CancelState: @unchecked Sendable {
            private let lock = OSAllocatedUnfairLock(initialState: (
                failReads: false,
                refreshWaiter: Optional<CheckedContinuation<JackinProcessResult, any Error>>.none,
                holdRead: false,
                readWaiter: Optional<CheckedContinuation<Void, Never>>.none
            ))

            func shouldFailReads() -> Bool { lock.withLock { $0.failReads } }
            func setFailReads(_ value: Bool) { lock.withLock { $0.failReads = value } }
            func isRefreshPaused() -> Bool { lock.withLock { $0.refreshWaiter != nil } }
            func isReadPaused() -> Bool { lock.withLock { $0.readWaiter != nil } }

            func suspendRefresh() async throws -> JackinProcessResult {
                try await withTaskCancellationHandler {
                    try await withCheckedThrowingContinuation { continuation in
                        lock.withLock {
                            if Task.isCancelled {
                                continuation.resume(throwing: CancellationError())
                            } else {
                                $0.refreshWaiter = continuation
                            }
                        }
                    }
                } onCancel: {
                    let waiter = lock.withLock { s -> CheckedContinuation<JackinProcessResult, any Error>? in
                        let w = s.refreshWaiter
                        s.refreshWaiter = nil
                        return w
                    }
                    waiter?.resume(throwing: CancellationError())
                }
            }

            func holdNextRead() { lock.withLock { $0.holdRead = true } }

            func pauseReadIfRequested() async {
                let shouldPause = lock.withLock { s -> Bool in
                    guard s.holdRead else { return false }
                    s.holdRead = false
                    return true
                }
                guard shouldPause else { return }
                await withCheckedContinuation { continuation in
                    lock.withLock { $0.readWaiter = continuation }
                }
            }

            func releaseRead() {
                let waiter = lock.withLock { s -> CheckedContinuation<Void, Never>? in
                    let w = s.readWaiter
                    s.readWaiter = nil
                    return w
                }
                waiter?.resume()
            }
        }

        let cancelState = CancelState()
        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0 (50a6115a)\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--json"] {
                return try await cancelState.suspendRefresh()
            }
            if arguments == ["usage", "--json"] {
                await cancelState.pauseReadIfRequested()
                if cancelState.shouldFailReads() {
                    return JackinProcessResult(status: 2, stdout: Data(), stderr: Data("offline\n".utf8))
                }
                return JackinProcessResult(status: 0, stdout: Data(readInitialJSON.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data())
        }

        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )
        let initial = await source.beginRefresh(using: connection, force: false)
        XCTAssertNil(initial?.failure)
        let initialAccounts = await source.accounts(using: connection)
        let savedAccount = try XCTUnwrap(initialAccounts.first)
        XCTAssertEqual(savedAccount.label, "keep@example.invalid")

        await source.cancelRefresh()
        let afterIdleCancel = await source.accounts(using: connection)
        XCTAssertEqual(afterIdleCancel.map(\.cardID), [savedAccount.cardID])

        cancelState.setFailReads(true)
        let inFlightTask = Task { await source.beginRefresh(using: connection, force: true) }
        try await waitUntilCondition { cancelState.isRefreshPaused() }
        await source.cancelRefresh()
        let cancelledOutcome = await inFlightTask.value
        XCTAssertNil(cancelledOutcome?.summary)
        XCTAssertNotNil(cancelledOutcome?.failure)

        let preservedAccounts = await source.accounts(using: connection)
        XCTAssertEqual(preservedAccounts.map(\.cardID), [savedAccount.cardID])
        let preservedSnapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(preservedSnapshots?[savedAccount.cardID]?.line(label: "Weekly"),
                       .progress(label: "Weekly", used: 33, limit: 100, format: .percent))

        let readRunner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0 (50a6115a)\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                await cancelState.pauseReadIfRequested()
                return JackinProcessResult(status: 0, stdout: Data(readLaterJSON.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data())
        }
        let readSource = ProcessUsageSource(
            runner: readRunner,
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )
        cancelState.holdNextRead()
        let readTask = Task { await readSource.beginRefresh(using: connection, force: false) }
        try await waitUntilCondition { cancelState.isReadPaused() }
        await readSource.cancelRefresh()
        cancelState.releaseRead()
        let readResult = await readTask.value
        XCTAssertNil(readResult?.failure)
    }

    func testScheduledManualAndScopedRefreshesUpdateSnapshotsAndRecomputeGlobalSpendPriority() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let executable = try writeExecutable("#!/bin/sh\nexit 0\n", in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: executable.path, configDirectory: configDir.path)
        ).get()

        let claudeID = UUID(uuidString: "10000001-0000-4000-8000-000000000001")!
        let claudeSecondID = UUID(uuidString: "10000001-0000-4000-8000-000000000002")!
        let codexID = UUID(uuidString: "20000001-0000-4000-8000-000000000001")!

        struct OverviewState {
            let claudeID: UUID
            let claudeSecondID: UUID
            let codexID: UUID
            var claudeAUsed = 10
            var claudeBUsed = 20
            var codexUsed = 30
            var spendJSON: [String]

            init(claudeID: UUID, claudeSecondID: UUID, codexID: UUID) {
                self.claudeID = claudeID
                self.claudeSecondID = claudeSecondID
                self.codexID = codexID
                self.spendJSON = [
                    """
                    {"rank":1,"parallel_count":1,"account_id":"\(codexID.uuidString.lowercased())","kind":"quota","provider":"codex","account":"Codex A","spendable":"70%","deadline":"1h","deadline_at":1800003600,"run":"codex","start":"now","start_by":1800000000,"available_at":1800000000,"recommendation":"Use Codex first"}
                    """,
                    """
                    {"rank":2,"parallel_count":1,"account_id":"\(claudeID.uuidString.lowercased())","kind":"quota","provider":"claude","account":"Claude A","spendable":"90%","deadline":"2h","deadline_at":1800007200,"run":"claude","start":"now","start_by":1800000000,"available_at":1800000000,"recommendation":"Use Claude next"}
                    """,
                ]
            }

            func fullJSON(generatedAt: Int, refreshedCount: Int? = nil) -> String {
                let summaryField = refreshedCount.map {
                    #","summary":{"total":3,"refreshed":\#($0),"skipped":0,"failed":0,"hubs_failed":0}"#
                } ?? ""
                return """
                {"schema":4,"generated_at":\(generatedAt),"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":2},{"id":"codex","name":"Codex","status":"connected","account_count":1}],"accounts":[{"account":{"id":"\(claudeID.uuidString.lowercased())","provider":"claude","label":"Claude A"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":\(generatedAt),"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":\(claudeAUsed),"limit":100}}}},{"account":{"id":"\(claudeSecondID.uuidString.lowercased())","provider":"claude","label":"Claude B"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":\(generatedAt),"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":\(claudeBUsed),"limit":100}}}},{"account":{"id":"\(codexID.uuidString.lowercased())","provider":"codex","label":"Codex A"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":\(generatedAt),"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":\(codexUsed),"limit":100}}}}],"spend_priority":[\(spendJSON.joined(separator: ","))]\(summaryField)}
                """
            }
        }
        let state = OSAllocatedUnfairLock(initialState: OverviewState(claudeID: claudeID, claudeSecondID: claudeSecondID, codexID: codexID))

        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                let body = state.withLock { $0.fullJSON(generatedAt: 1800000000) }
                return JackinProcessResult(status: 0, stdout: Data(body.utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--scheduled", "--json"] {
                let body = state.withLock { s in
                    s.claudeAUsed = 15
                    return s.fullJSON(generatedAt: 1800000010, refreshedCount: 1)
                }
                return JackinProcessResult(status: 0, stdout: Data(body.utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--json"] {
                let body = state.withLock { s in
                    s.claudeAUsed = 25
                    return s.fullJSON(generatedAt: 1800000020, refreshedCount: 2)
                }
                return JackinProcessResult(status: 0, stdout: Data(body.utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--account", claudeID.uuidString.lowercased(), "--json"] {
                state.withLock { s in
                    s.claudeAUsed = 45
                    s.spendJSON = [
                        """
                        {"rank":1,"parallel_count":1,"account_id":"\(claudeID.uuidString.lowercased())","kind":"quota","provider":"claude","account":"Claude A","spendable":"55%","deadline":"30m","deadline_at":1800001800,"run":"claude","start":"now","start_by":1800000000,"available_at":1800000000,"recommendation":"Use Claude first"}
                        """,
                        """
                        {"rank":2,"parallel_count":1,"account_id":"\(codexID.uuidString.lowercased())","kind":"quota","provider":"codex","account":"Codex A","spendable":"70%","deadline":"1h","deadline_at":1800003600,"run":"codex","start":"now","start_by":1800000000,"available_at":1800000000,"recommendation":"Use Codex next"}
                        """,
                    ]
                }
                let scoped = """
                {"schema":4,"generated_at":1800000100,"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":1}],"accounts":[{"account":{"id":"\(claudeID.uuidString.lowercased())","provider":"claude","label":"Claude A"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1800000100,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":45,"limit":100}}}}],"spend_priority":[{"rank":1,"parallel_count":1,"account_id":"\(claudeID.uuidString.lowercased())","kind":"quota","provider":"claude","account":"Claude A","spendable":"55%","deadline":"30m","deadline_at":1800001800,"run":"claude","start":"now","start_by":1800000000,"available_at":1800000000,"recommendation":"Use Claude first"}]}
                """
                return JackinProcessResult(status: 0, stdout: Data(scoped.utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--provider", "claude", "--json"] {
                state.withLock { s in
                    s.claudeAUsed = 55
                    s.claudeBUsed = 65
                    s.spendJSON = [
                        """
                        {"rank":1,"parallel_count":1,"account_id":"\(codexID.uuidString.lowercased())","kind":"quota","provider":"codex","account":"Codex A","spendable":"70%","deadline":"1h","deadline_at":1800003600,"run":"codex","start":"now","start_by":1800000000,"available_at":1800000000,"recommendation":"Use Codex first"}
                        """,
                    ]
                }
                let scoped = """
                {"schema":4,"generated_at":1800000200,"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":2}],"accounts":[{"account":{"id":"\(claudeID.uuidString.lowercased())","provider":"claude","label":"Claude A"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1800000200,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":55,"limit":100}}}},{"account":{"id":"\(claudeSecondID.uuidString.lowercased())","provider":"claude","label":"Claude B"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1800000200,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":65,"limit":100}}}}],"spend_priority":[]}
                """
                return JackinProcessResult(status: 0, stdout: Data(scoped.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data("unexpected args".utf8))
        }

        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )

        _ = await source.beginRefresh(using: connection, mode: .readCached)
        let cachedSnapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(cachedSnapshots?["claude@\(claudeID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 10, limit: 100, format: .percent))

        let scheduledRefresh = await source.beginRefresh(using: connection, mode: .scheduled)
        XCTAssertEqual(scheduledRefresh?.summary?.refreshed, 1)
        let scheduledSnapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(scheduledSnapshots?["claude@\(claudeID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 15, limit: 100, format: .percent))

        let manualRefresh = await source.beginRefresh(using: connection, mode: .manual)
        XCTAssertEqual(manualRefresh?.summary?.refreshed, 2)
        let manualSnapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(manualSnapshots?["claude@\(claudeID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 25, limit: 100, format: .percent))

        _ = await source.beginRefresh(using: connection, mode: .account(claudeID))
        let afterAccountAccounts = await source.accounts(using: connection)
        XCTAssertEqual(afterAccountAccounts.map(\.id), [claudeID, claudeSecondID, codexID])
        XCTAssertEqual(afterAccountAccounts.map(\.rawProviderSlug), ["claude", "claude", "codex"])
        let afterAccountSnapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(afterAccountSnapshots?["claude@\(claudeID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 45, limit: 100, format: .percent))
        XCTAssertEqual(afterAccountSnapshots?["claude@\(claudeSecondID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 20, limit: 100, format: .percent))
        XCTAssertEqual(afterAccountSnapshots?["codex@\(codexID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 30, limit: 100, format: .percent))
        let spendAfterAccount = await source.spendFirst(using: connection)
        XCTAssertEqual(spendAfterAccount?.rows.map(\.account), [claudeID, codexID])
        XCTAssertEqual(spendAfterAccount?.rows.map(\.rank), [1, 2])
        XCTAssertEqual(spendAfterAccount?.rows.map(\.spendable), ["55%", "70%"])

        _ = await source.beginRefresh(using: connection, mode: .provider("claude"))
        let afterProviderSnapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(afterProviderSnapshots?["claude@\(claudeID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 55, limit: 100, format: .percent))
        XCTAssertEqual(afterProviderSnapshots?["claude@\(claudeSecondID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 65, limit: 100, format: .percent))
        XCTAssertEqual(afterProviderSnapshots?["codex@\(codexID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 30, limit: 100, format: .percent))
        let spendAfterProvider = await source.spendFirst(using: connection)
        XCTAssertEqual(spendAfterProvider?.rows.map(\.account), [codexID])
        XCTAssertEqual(spendAfterProvider?.rows.map(\.rank), [1])
        XCTAssertEqual(spendAfterProvider?.rows.map(\.spendable), ["70%"])
    }

    func testLocatorCachesVersionProbeUntilBinaryAttributesChange() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let executable = try writeExecutable("#!/bin/sh\necho 'jackin 0.1.0'\n", in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: executable.path, configDirectory: configDir.path)
        ).get()

        let versionProbeCount = OSAllocatedUnfairLock<Int>(initialState: 0)
        let reportedVersion = OSAllocatedUnfairLock<String>(initialState: "jackin 0.1.0\n")
        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                versionProbeCount.withLock { $0 += 1 }
                return JackinProcessResult(status: 0, stdout: Data(reportedVersion.withLock { $0 }.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data())
        }
        let locator = JackinLocator(
            runner: runner,
            systemDirectories: [],
            defaultEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )

        let first = try await locator.locate(using: connection).get()
        let second = try await locator.locate(using: connection).get()
        XCTAssertEqual(first.version, "0.1.0")
        XCTAssertEqual(second.version, "0.1.0")
        XCTAssertEqual(versionProbeCount.withLock { $0 }, 1)

        reportedVersion.withLock { $0 = "jackin 0.2.0\n" }
        try Data("#!/bin/sh\necho 'jackin 0.2.0'\n".utf8).write(to: executable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)

        let third = try await locator.locate(using: connection).get()
        XCTAssertEqual(third.version, "0.2.0")
        XCTAssertEqual(versionProbeCount.withLock { $0 }, 2)
    }

    func testColdStartScopedRefreshHydratesFullOverviewWithoutDroppingOtherAccounts() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let executable = try writeExecutable("#!/bin/sh\nexit 0\n", in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: executable.path, configDirectory: configDir.path)
        ).get()

        let claudeID = UUID(uuidString: "10000001-0000-4000-8000-000000000001")!
        let codexID = UUID(uuidString: "20000001-0000-4000-8000-000000000001")!

        let fullOverviewJSON = """
        {"schema":4,"generated_at":1800000000,"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":1},{"id":"codex","name":"Codex","status":"connected","account_count":1}],"accounts":[{"account":{"id":"\(claudeID.uuidString.lowercased())","provider":"claude","label":"Claude A"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1800000000,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":10,"limit":100}}}},{"account":{"id":"\(codexID.uuidString.lowercased())","provider":"codex","label":"Codex A"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1800000000,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":30,"limit":100}}}}],"spend_priority":[{"rank":1,"parallel_count":1,"account_id":"\(codexID.uuidString.lowercased())","kind":"quota","provider":"codex","account":"Codex A","spendable":"70%","deadline":"1h","deadline_at":1800003600,"run":"codex","start":"now","start_by":1800000000,"available_at":1800000000,"recommendation":"Use Codex first"}]}
        """
        let accountScopedJSON = """
        {"schema":4,"generated_at":1800000100,"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":1}],"accounts":[{"account":{"id":"\(claudeID.uuidString.lowercased())","provider":"claude","label":"Claude A"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1800000100,"outcome":{"state":"ok"},"usage":{"resources":{"session":{"kind":"consumption","unit":"percent","used":45,"limit":100}}}}],"spend_priority":[]}
        """

        let runner = JackinProcessRunner { _, arguments, _, _ in
            if arguments == ["--version"] {
                return JackinProcessResult(status: 0, stdout: Data("jackin 0.1.0\n".utf8), stderr: Data())
            }
            if arguments == ["usage", "--json"] {
                return JackinProcessResult(status: 0, stdout: Data(fullOverviewJSON.utf8), stderr: Data())
            }
            if arguments == ["usage", "refresh", "--account", claudeID.uuidString.lowercased(), "--json"] {
                return JackinProcessResult(status: 0, stdout: Data(accountScopedJSON.utf8), stderr: Data())
            }
            return JackinProcessResult(status: 2, stdout: Data(), stderr: Data("unexpected args".utf8))
        }

        let source = ProcessUsageSource(
            runner: runner,
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )

        _ = await source.beginRefresh(using: connection, mode: .account(claudeID))
        let accounts = await source.accounts(using: connection)
        XCTAssertEqual(accounts.map(\.id), [claudeID, codexID])
        let snapshots = await source.latestSnapshots(using: connection)
        XCTAssertEqual(snapshots?["claude@\(claudeID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 45, limit: 100, format: .percent))
        XCTAssertEqual(snapshots?["codex@\(codexID.uuidString.lowercased())"]?.line(label: "Session"),
                       .progress(label: "Session", used: 30, limit: 100, format: .percent))
        let spend = await source.spendFirst(using: connection)
        XCTAssertEqual(spend?.rows.count, 1)
    }

    func testFailedFetchLogsBoundedRedactedStderrWithPrivatePrivacy() async throws {
        let dir = try makeScriptDirectory()
        let configDir = dir.appending(path: "config", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: configDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let marker = ["opaque", "log", "secret", "777"].joined(separator: "-")
        let padding = String(repeating: "q", count: 600)
        let fakeBinary = try writeExecutable("""
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0 (50a6115a)"
          exit 0
        fi
        printf 'Authorization=Bearer %s\\n%s\\n' '\(marker)' '\(padding)' >&2
        exit 2
        """, in: dir)
        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: fakeBinary.path, configDirectory: configDir.path)
        ).get()

        let source = ProcessUsageSource(
            runner: JackinProcessRunner(),
            systemDirectories: [],
            baseEnvironment: makeIsolatedEnvironment(dir: dir, configDir: configDir)
        )

        var refresh: UsageSourceRefresh?
        let logs = await AppLog.captureLogs {
            refresh = await source.beginRefresh(using: connection, force: true)
        }
        XCTAssertNotNil(refresh?.failure)
        let entry = try XCTUnwrap(logs.first { $0.tag == LogTag.refresh.rawValue && $0.text.contains("jackin usage fetch failed:") })
        XCTAssertEqual(entry.privacy, .private)
        XCTAssertFalse(entry.text.contains(marker))
        XCTAssertTrue(entry.text.contains("[REDACTED]"))
        XCTAssertLessThanOrEqual(entry.text.unicodeScalars.count, 320)
    }
}
