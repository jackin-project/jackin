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
        echo '{"schema":99,"generated_at":1797041087,"providers":[],"accounts":[],"spend_priority":[]}'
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
        head -c 2097152 /dev/zero | tr '\0' 'a'
        """, in: dir, name: "jackin-huge")
        let noisyConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: noisy.path)).get()
        let runner = JackinProcessRunner(maxOutputBytes: 1024)
        do {
            _ = try await runner.run(executable: noisyConn.binaryPath!, arguments: ["usage", "--json"], environment: [:], timeout: .seconds(5))
            XCTFail("Expected output cap error")
        } catch {
            XCTAssertFalse(error.localizedDescription.isEmpty)
        }
    }
}
