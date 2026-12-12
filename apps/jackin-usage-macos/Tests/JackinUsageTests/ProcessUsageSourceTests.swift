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

    func testCoalescesSingleProcessInvocationAcrossRefreshPass() async throws {
        let dir = try makeScriptDirectory()
        let counterFile = dir.appending(path: "invocations.log")
        let binary = try writeExecutable("""
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0-dev (abc1234)"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
          echo "called" >> "\(counterFile.path)"
          cat <<'JSON'
        {"schema":3,"generated_at":1797041087,"providers":[{"id":"claude","name":"Claude","status":"connected","account_count":1},{"id":"zai","name":"Z.AI","status":"connected","account_count":1}],"accounts":[{"account":{"id":"00000000-0000-4000-8000-000000000011","provider":"claude","label":"test1@example.com"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041000,"outcome":{"state":"ok"},"usage":{"plan":"Ultra","resources":{"weekly":{"kind":"consumption","unit":"percent","used":30,"limit":100}}}},{"account":{"id":"00000000-0000-4000-8000-000000000012","provider":"zai","label":"default"},"acquisition":"polled_api","freshness":"fresh","stale":false,"fetched_at":1797041000,"outcome":{"state":"failed","kind":"service","message":"upstream 503"},"usage":null}],"spend_priority":[]}
        JSON
          exit 0
        fi
        exit 2
        """, in: dir)

        let conn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: binary.path)).get()
        let source = ProcessUsageSource(trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]))

        await source.beginRefresh(using: conn, force: true)
        let accounts = await source.accounts(using: conn)
        XCTAssertEqual(accounts.count, 2)
        for account in accounts {
            _ = await source.descriptors(for: account, using: conn)
            _ = await source.snapshot(for: account, using: conn)
        }
        let invocations = try String(contentsOf: counterFile, encoding: .utf8).split(separator: "\n").count
        XCTAssertEqual(invocations, 1)

        let info = await source.detected(conn)
        XCTAssertEqual(info?.version, "0.1.0-dev (abc1234)")
        XCTAssertEqual(info?.schema, 3)
    }

    func testAcceptsExitCodeFourEmptySnapshots() async throws {
        let dir = try makeScriptDirectory()
        let binary = try writeExecutable("""
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0-dev"
          exit 0
        fi
        if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
          echo '{"schema":3,"generated_at":1797041087,"providers":[],"accounts":[],"spend_priority":[]}'
          exit 4
        fi
        exit 1
        """, in: dir)

        let conn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: binary.path)).get()
        let source = ProcessUsageSource(trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]))
        await source.beginRefresh(using: conn, force: true)
        let accounts = await source.accounts(using: conn)
        XCTAssertTrue(accounts.isEmpty)
        let testResult = await source.test(conn)
        XCTAssertTrue((try? testResult.get().schema) == 3)
    }

    func testRejectsSchemaMismatchAndOversizedOutput() async throws {
        let dir = try makeScriptDirectory()
        let wrongSchema = try writeExecutable("""
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.2.0"
          exit 0
        fi
        echo '{"schema":99,"accounts":{"unexpected":"shape"}}'
        exit 0
        """, in: dir, name: "jackin-schema")

        let conn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: wrongSchema.path)).get()
        let source = ProcessUsageSource(trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]))
        let result = await source.test(conn)
        guard case .failure(let failure) = result else {
            return XCTFail("Expected schema mismatch failure")
        }
        XCTAssertTrue(failure.message.contains("Update"))

        let noisy = try writeExecutable("""
        #!/bin/sh
        head -c 2097152 /dev/zero | tr '\\0' 'a'
        """, in: dir, name: "jackin-huge")
        let noisyConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: noisy.path)).get()
        let runner = JackinProcessRunner(maxOutputBytes: 1024)
        do {
            _ = try await runner.run(executable: noisyConn.binaryPath!, arguments: ["usage", "--json"], environment: [:], timeout: .seconds(5))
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

    func testTransientOverviewFailurePreservesInventoryAndSurfacesFailure() async throws {
        let dir = try makeScriptDirectory()
        let modeFile = dir.appending(path: "mode")
        try "ok".write(to: modeFile, atomically: true, encoding: .utf8)
        let binary = try writeExecutable("""
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0-dev (abc1234)"
          exit 0
        fi
        mode=$(cat "\(modeFile.path)")
        if [ "$mode" = "ok" ]; then
          echo '{"schema":3,"generated_at":1797041087,"providers":[{"id":"codex","name":"OpenAI","status":"connected","account_count":1}],"accounts":[{"account":{"id":"00000000-0000-4000-8000-000000000033","provider":"codex","label":"work@example.com"},"outcome":{"state":"ok"},"usage":{"plan":"Pro","resources":{"weekly":{"kind":"consumption","unit":"percent","used":20,"limit":100}}}}],"spend_priority":[]}'
          exit 0
        fi
        echo "temporary database busy" >&2
        exit 2
        """, in: dir, name: "jackin-transient")

        let conn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: binary.path)).get()
        let source = ProcessUsageSource(trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]))

        await source.beginRefresh(using: conn, force: true)
        let initial = await source.accounts(using: conn)
        XCTAssertEqual(initial.count, 1)

        try "fail".write(to: modeFile, atomically: true, encoding: .utf8)
        await source.beginRefresh(using: conn, force: true)
        let preserved = await source.accounts(using: conn)
        XCTAssertEqual(preserved, initial)
        let snap = await source.snapshot(for: initial[0], using: conn)
        guard case .failure(let failure) = snap else {
            return XCTFail("Expected failure snapshot while preserving account inventory")
        }
        XCTAssertTrue(failure.message.contains("temporary database busy"))

        let descriptors = await source.descriptors(for: initial[0], using: conn)
        let runtime = await MainActor.run {
            SourceRuntime(account: initial[0], descriptors: descriptors, source: source) { .success(conn) }
        }
        let store = await MainActor.run {
            WidgetDataStore(registry: WidgetRegistry.from([runtime]), providers: [runtime], defaults: UserDefaults(suiteName: "ProcessUsageSourceTests-\(UUID().uuidString)")!)
        }
        await store.refresh(providerID: initial[0].provider.id, force: true)
        let detailHealth = await MainActor.run { store.concealed.health(for: initial[0].provider.id) }
        guard case .failed(let healthMessage, _, _) = detailHealth?.outcome else {
            return XCTFail("Expected WidgetDataStore.health to surface failure alongside preserved acquisition")
        }
        XCTAssertTrue(healthMessage.contains("temporary database busy"))
    }

    func testLocatorSkipsGroupWritableCandidateBinaryInSearchPath() async throws {
        let root = try makeScriptDirectory()
        let firstDir = root.appending(path: ".local/bin", directoryHint: .isDirectory)
        let secondDir = root.appending(path: ".cargo/bin", directoryHint: .isDirectory)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: root.path)
        try FileManager.default.createDirectory(at: firstDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        try FileManager.default.createDirectory(at: secondDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o755])
        let markerFile = root.appending(path: "bad-binary-ran")
        let groupWritable = try writeExecutable("""
        #!/bin/sh
        echo "ran" > "\(markerFile.path)"
        echo "jackin 9.9.9"
        exit 0
        """, in: firstDir)
        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: groupWritable.path)
        _ = try writeExecutable("""
        #!/bin/sh
        if [ "$1" = "--version" ]; then
          echo "jackin 0.1.0-dev (dead1234)"
          exit 0
        fi
        exit 1
        """, in: secondDir)

        let locator = JackinLocator(trust: FileTrust(ownerUID: getuid(), groups: [0, 80, getgid()]))
        let located = try await locator.locate(
            using: .automatic,
            baseEnvironment: [
                "HOME": root.path,
                "PATH": "\(firstDir.path):\(secondDir.path)",
                "SHELL": "/nonexistent-shell",
            ]
        ).get()
        XCTAssertEqual(located.version, "0.1.0-dev (dead1234)")
        XCTAssertEqual(located.executablePath, secondDir.resolvingSymlinksInPath().appending(path: "jackin").path)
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
        let result = await locator.locate(
            using: .automatic,
            baseEnvironment: [
                "HOME": root.path,
                "PATH": binDir.path,
                "SHELL": badShell.path,
            ]
        )
        if case .success = result {
            XCTFail("Expected no jackin binary to be located without a valid binary")
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: markerFile.path))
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

    func testSkippedAccountHealthSurfacesProcessFailureOnSubsequentError() async throws {
        let provider = Provider(id: "claude@1", kind: .claude)
        let runtime = await MainActor.run {
            StubRuntime(
                provider: provider,
                descriptors: [],
                failure: RefreshFailure(message: "temporary failure", logMessage: "temporary failure")
            )
        }
        let store = await MainActor.run {
            let s = WidgetDataStore(
                registry: WidgetRegistry.from([runtime]),
                providers: [runtime],
                defaults: UserDefaults(suiteName: "ProcessUsageSourceTests-skipped-\(UUID().uuidString)")!
            )
            s.accountHealth = [
                provider.id: AccountHealth(
                    providerID: provider.id,
                    outcome: .skipped(.withinPollCooldown, retryAt: nil),
                    acquisition: .polledApi
                )
            ]
            return s
        }
        await store.refresh(providerID: provider.id, force: true)
        let health = await MainActor.run { store.concealed.health(for: provider.id) }
        guard case .failed(let message, _, _) = health?.outcome else {
            return XCTFail("Expected skipped account health to surface active process failure")
        }
        XCTAssertEqual(message, "temporary failure")
        XCTAssertEqual(health?.acquisition, .polledApi)
    }
}
