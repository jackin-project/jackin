// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

private struct ScenarioFixture: Sendable {
    let exitCode: Int32
    let stderr: String
    let delayMs: Int
    let version: String?
    let overviewData: Data?
    let detailsData: Data?
}

final class QAScenariosTests: XCTestCase {
    private func scenarioURL(_ name: String) -> URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appending(path: "tools", directoryHint: .isDirectory)
            .appending(path: "scenarios", directoryHint: .isDirectory)
            .appending(path: "\(name).json", directoryHint: .notDirectory)
    }

    private func loadScenario(_ name: String) throws -> ScenarioFixture {
        let rawData = try Data(contentsOf: scenarioURL(name))
        let object = try XCTUnwrap(try JSONSerialization.jsonObject(with: rawData) as? [String: Any])
        let exitCode = Int32(try XCTUnwrap(object["exit_code"] as? Int))
        let stderr = try XCTUnwrap(object["stderr"] as? String)
        let delayMs = try XCTUnwrap(object["delay_ms"] as? Int)
        let version = object["version"] as? String
        let overviewData: Data? = if let overview = object["overview"], !(overview is NSNull) {
            try JSONSerialization.data(withJSONObject: overview)
        } else {
            nil
        }
        let detailsData: Data? = if let details = object["details"], !(details is NSNull) {
            try JSONSerialization.data(withJSONObject: details)
        } else {
            nil
        }
        return ScenarioFixture(
            exitCode: exitCode,
            stderr: stderr,
            delayMs: delayMs,
            version: version,
            overviewData: overviewData,
            detailsData: detailsData
        )
    }

    private func makeScriptDirectory() throws -> URL {
        let dir = FileManager.default.temporaryDirectory.appending(path: "jackin-qa-\(UUID().uuidString)", directoryHint: .isDirectory)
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

    private func makeScenarioBinary(
        for fixture: ScenarioFixture,
        in dir: URL,
        name: String = "jackin",
        acceptedAccountIDs: [String] = []
    ) throws -> URL {
        let overviewFile = dir.appending(path: "\(name)-overview.json", directoryHint: .notDirectory)
        if let overviewData = fixture.overviewData {
            try overviewData.write(to: overviewFile)
        }
        let detailsFile = dir.appending(path: "\(name)-details.json", directoryHint: .notDirectory)
        if let detailsData = fixture.detailsData {
            try detailsData.write(to: detailsFile)
        }
        let stderrFile = dir.appending(path: "\(name)-stderr.txt", directoryHint: .notDirectory)
        if !fixture.stderr.isEmpty {
            try Data(fixture.stderr.utf8).write(to: stderrFile)
        }
        let versionFile = dir.appending(path: "\(name)-version.txt", directoryHint: .notDirectory)
        if let version = fixture.version {
            try Data("\(version)\n".utf8).write(to: versionFile)
        }

        let accountGate: String
        if acceptedAccountIDs.isEmpty {
            accountGate = ""
        } else {
            let quotedIDs = acceptedAccountIDs.map { "'\($0.lowercased())'" }.joined(separator: " ")
            accountGate = """
                matched=0
                for known in \(quotedIDs); do
                    for arg in "$@"; do
                        [ "$arg" = "$known" ] && matched=1
                    done
                done
                if [ "$matched" -eq 0 ]; then
                    printf '%s\\n' 'error: no matching usage account' >&2
                    exit 2
                fi
            """
        }

        let script = """
        #!/bin/sh
        if [ "$1" = "--version" ]; then
            if [ -f "\(versionFile.path)" ]; then
                cat "\(versionFile.path)"
                exit 0
            fi
            [ -f "\(stderrFile.path)" ] && cat "\(stderrFile.path)" >&2
            exit \(fixture.exitCode)
        fi
        if [ "$1" = "usage" ] && [ "$2" = "details" ]; then
        \(accountGate)
            [ -f "\(stderrFile.path)" ] && cat "\(stderrFile.path)" >&2
            [ -f "\(detailsFile.path)" ] && cat "\(detailsFile.path)"
            exit \(fixture.exitCode)
        fi
        if [ "$1" = "usage" ]; then
            [ -f "\(stderrFile.path)" ] && cat "\(stderrFile.path)" >&2
            [ -f "\(overviewFile.path)" ] && cat "\(overviewFile.path)"
            exit \(fixture.exitCode)
        fi
        exit 2
        """
        return try writeExecutable(script, in: dir, name: name)
    }

    func testAllProvidersAndOwnerShapeScenarios() throws {
        let allProviders = try loadScenario("all-providers")
        let allOverview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(allProviders.overviewData))
        let allMapped = JackinMapper.mapOverview(allOverview)

        let connectableKinds = Set(ProviderKind.connectable)
        XCTAssertEqual(connectableKinds.count, 13)
        XCTAssertFalse(connectableKinds.contains(.other))
        XCTAssertEqual(allMapped.accounts.count, 13)
        XCTAssertEqual(Set(allMapped.accounts.map(\.kind)), connectableKinds)
        for account in allMapped.accounts {
            XCTAssertFalse(allMapped.descriptors(for: account).isEmpty, account.label)
            _ = try allMapped.snapshot(for: account).get()
        }

        let ownerShape = try loadScenario("owner-shape")
        let ownerOverview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(ownerShape.overviewData))
        let ownerMapped = JackinMapper.mapOverview(ownerOverview)

        XCTAssertEqual(ownerMapped.accounts.count, 20)
        XCTAssertEqual(ownerMapped.snapshotsByCardID.count, 20)
        var counts: [ProviderKind: Int] = [:]
        for account in ownerMapped.accounts {
            counts[account.kind, default: 0] += 1
        }
        XCTAssertEqual(counts[.claude], 4)
        XCTAssertEqual(counts[.codex], 3)
        XCTAssertEqual(counts[.openaiPlatform], 3)
        for kind in connectableKinds.subtracting([.claude, .codex, .openaiPlatform]) {
            XCTAssertEqual(counts[kind], 1, "\(kind)")
        }

        XCTAssertFalse(ownerMapped.spendFirst.rows.isEmpty)
        let steppedRows = ownerMapped.spendFirst.rows.filter { !$0.steps.isEmpty }
        XCTAssertEqual(steppedRows.count, 2)
        XCTAssertEqual(ownerMapped.spendFirst.rows.first { $0.rank == 1 }?.steps.count, 2)
        XCTAssertEqual(ownerMapped.spendFirst.rows.first { $0.rank == 2 }?.steps.count, 3)

        XCTAssertEqual(JackinMapper.providerKind("unrecognized-provider"), .other)
        let noSpendJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "providers": [
            { "id": "unrecognized-provider", "name": "Unrecognized AI", "status": "connected", "account_count": 1 }
          ],
          "spend_priority": [],
          "accounts": [
            {
              "account": { "id": "10000001-0000-4000-8000-000000000001", "provider": "unrecognized-provider", "label": "test" },
              "outcome": { "state": "ok" },
              "usage": { "resources": {} }
            }
          ]
        }
        """
        let negativeOverview = try JSONDecoder().decode(JackinWireOverview.self, from: Data(noSpendJSON.utf8))
        let negativeMapped = JackinMapper.mapOverview(negativeOverview)
        XCTAssertEqual(negativeMapped.accounts.first?.kind, .other)
        XCTAssertTrue(negativeMapped.spendFirst.rows.isEmpty)
    }

    func testFailedAuthScenario() async throws {
        let failedAuth = try loadScenario("failed-auth")
        let dir = try makeScriptDirectory()
        let binary = try makeScenarioBinary(for: failedAuth, in: dir)
        let connection = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: binary.path)).get()
        let source = ProcessUsageSource()

        let accounts = await source.accounts(using: connection)
        XCTAssertEqual(accounts.count, 2)
        let rawHealthMap = await source.accountHealth(using: connection)
        let healthMap = try XCTUnwrap(rawHealthMap)
        let mapped = JackinMapper.mapOverview(
            try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(failedAuth.overviewData))
        )

        let cachedAccount = try XCTUnwrap(accounts.first { $0.kind == .claude })
        let cachedSnap = try await source.snapshot(for: cachedAccount, using: connection).get()
        XCTAssertEqual(cachedSnap.plan, "Ultra")
        XCTAssertNotNil(cachedSnap.line(label: "Weekly"))
        let cachedHealth = try XCTUnwrap(healthMap[cachedAccount.cardID])
        XCTAssertTrue(cachedHealth.dimsReadings)
        let cachedAttention = try XCTUnwrap(AccountAttention.make(cachedHealth, now: mapped.generatedAt))
        XCTAssertEqual(cachedAttention.note, .reconnect)
        XCTAssertEqual(cachedAttention.action, .terminal(.reconnect(providerID: cachedAccount.cardID)))
        XCTAssertEqual(cachedAttention.actionTitle, "Fix")

        let emptyAccount = try XCTUnwrap(accounts.first { $0.kind == .codex })
        let emptyResult = await source.snapshot(for: emptyAccount, using: connection)
        guard case .failure(let failure) = emptyResult else {
            return XCTFail("Expected RefreshFailure for failed account with null usage")
        }
        XCTAssertEqual(failure.message, "OAuth refresh token revoked. Reconnect required.")
        let emptyHealth = try XCTUnwrap(healthMap[emptyAccount.cardID])
        XCTAssertTrue(emptyHealth.dimsReadings)
        let emptyAttention = try XCTUnwrap(AccountAttention.make(emptyHealth, now: mapped.generatedAt))
        XCTAssertEqual(emptyAttention.action, .terminal(.reconnect(providerID: emptyAccount.cardID)))

        let allProviders = try loadScenario("all-providers")
        let allOverview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(allProviders.overviewData))
        let allMapped = JackinMapper.mapOverview(allOverview)
        for account in allMapped.accounts {
            let health = try XCTUnwrap(allMapped.healthByCardID[account.cardID])
            XCTAssertEqual(health.outcome, .ok)
            XCTAssertFalse(health.dimsReadings)
            XCTAssertNil(AccountAttention.make(health, now: allMapped.generatedAt))
        }
    }

    func testBrowserNotConnectedAndRecaptureScenarios() throws {
        let fixture = try loadScenario("browser-not-connected")
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(fixture.overviewData))
        let mapped = JackinMapper.mapOverview(overview)

        XCTAssertEqual(mapped.accounts.count, 2)
        let skippedAccount = try XCTUnwrap(mapped.accounts.first { $0.kind == .openaiPlatform })
        let skippedHealth = try XCTUnwrap(mapped.healthByCardID[skippedAccount.cardID])
        XCTAssertEqual(skippedHealth.acquisition, .browserCapture)
        XCTAssertTrue(skippedHealth.isBrowserSkip)
        XCTAssertTrue(skippedHealth.isStale)
        XCTAssertTrue(skippedHealth.dimsReadings)
        if case .skipped(let reason, _) = skippedHealth.outcome {
            XCTAssertEqual(reason, .browserNotConnected)
            XCTAssertNotEqual(reason, .withinPollCooldown)
        } else {
            XCTFail("Expected skipped outcome for browser_not_connected")
        }
        let skippedAttention = try XCTUnwrap(AccountAttention.make(skippedHealth, now: mapped.generatedAt))
        XCTAssertEqual(skippedAttention.note, .openExtension)
        XCTAssertNil(skippedAttention.action)
        XCTAssertNotEqual(skippedAttention.note, .reconnect)

        let recaptureAccount = try XCTUnwrap(mapped.accounts.first { $0.kind == .googleCloudBilling })
        let recaptureHealth = try XCTUnwrap(mapped.healthByCardID[recaptureAccount.cardID])
        XCTAssertEqual(recaptureHealth.acquisition, .browserCapture)
        XCTAssertFalse(recaptureHealth.isBrowserSkip)
        XCTAssertTrue(recaptureHealth.dimsReadings)
        if case .skipped(.withinPollCooldown, _) = recaptureHealth.outcome {
            XCTFail("Unexpected withinPollCooldown outcome on recapture account")
        }
        let recaptureAttention = try XCTUnwrap(AccountAttention.make(recaptureHealth, now: mapped.generatedAt))
        XCTAssertEqual(recaptureAttention.note, .recapture)
        XCTAssertEqual(recaptureAttention.action, .refresh(providerID: recaptureAccount.cardID))
        XCTAssertEqual(recaptureAttention.actionTitle, "Refresh")
        XCTAssertNotEqual(recaptureAttention.note, .reconnect)
    }

    func testNeverReadAndExitFourScenariosThroughProcessUsageSource() async throws {
        let dir = try makeScriptDirectory()

        let neverRead = try loadScenario("never-read")
        XCTAssertEqual(neverRead.exitCode, 4)
        let neverReadBin = try makeScenarioBinary(for: neverRead, in: dir, name: "jackin-never-read")
        let neverReadConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: neverReadBin.path)).get()
        let neverReadSource = ProcessUsageSource()

        let neverReadAccounts = await neverReadSource.accounts(using: neverReadConn)
        XCTAssertEqual(neverReadAccounts.map(\.kind), [.claude, .codex])
        for account in neverReadAccounts {
            let descriptors = await neverReadSource.descriptors(for: account, using: neverReadConn)
            XCTAssertTrue(descriptors.isEmpty)
            let snap = try await neverReadSource.snapshot(for: account, using: neverReadConn).get()
            XCTAssertTrue(snap.lines.isEmpty)
            XCTAssertNil(snap.plan)
        }

        let exitFour = try loadScenario("exit-4")
        XCTAssertEqual(exitFour.exitCode, 4)
        let exitFourOverview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(exitFour.overviewData))
        XCTAssertEqual(exitFourOverview.providers.count, 13)
        XCTAssertTrue(exitFourOverview.providers.allSatisfy { $0.status == "not_connected" && $0.accountCount == 0 })

        let exitFourBin = try makeScenarioBinary(for: exitFour, in: dir, name: "jackin-exit-4")
        let exitFourConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: exitFourBin.path)).get()
        let exitFourSource = ProcessUsageSource()
        let exitFourAccounts = await exitFourSource.accounts(using: exitFourConn)
        XCTAssertTrue(exitFourAccounts.isEmpty)
        let exitFourSpend = await exitFourSource.spendFirst(using: exitFourConn)
        XCTAssertEqual(exitFourSpend?.rows, [])

        let failedNullUsageJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "providers": [
            { "id": "claude", "name": "Claude", "status": "connected", "account_count": 1 }
          ],
          "spend_priority": [],
          "accounts": [
            {
              "account": { "id": "10000001-0000-4000-8000-000000000001", "provider": "claude", "email": "fail@example.invalid", "label": "" },
              "outcome": { "state": "failed", "kind": "auth", "message": "token revoked", "recovery": "reconnect" },
              "usage": null
            }
          ]
        }
        """
        let failedNullMapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(status: 4, stdout: Data(failedNullUsageJSON.utf8), stderr: Data())
        ).get()
        let failedNullAccount = try XCTUnwrap(failedNullMapped.accounts.first)
        guard case .failure(let nullFailure) = failedNullMapped.snapshot(for: failedNullAccount) else {
            return XCTFail("Expected RefreshFailure for failed status-4 entry with null usage")
        }
        XCTAssertEqual(nullFailure.message, "token revoked")

        if case .success = ProcessUsageSource.decodeOverviewResult(JackinProcessResult(status: 4, stdout: Data(), stderr: Data())) {
            XCTFail("Expected empty status-4 stdout to fail decode")
        }
        if case .success = ProcessUsageSource.decodeOverviewResult(JackinProcessResult(status: 4, stdout: Data("{corrupt".utf8), stderr: Data())) {
            XCTFail("Expected corrupt status-4 stdout to fail decode")
        }
    }

    func testSchemaMismatchDetailsAndMissingBinaryScenarios() async throws {
        let dir = try makeScriptDirectory()
        let probeAccount = Account(
            id: try XCTUnwrap(UUID(uuidString: "10000001-0000-4000-8000-000000000001")),
            kind: .claude,
            label: "probe@example.invalid"
        )

        let schema2 = try loadScenario("schema-2")
        let bin2 = try makeScenarioBinary(for: schema2, in: dir, name: "jackin-schema-2")
        let conn2 = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: bin2.path)).get()
        let source2 = ProcessUsageSource()
        guard case .failure(let snap2Failure) = await source2.snapshot(for: probeAccount, using: conn2) else {
            return XCTFail("Expected schema-2 overview rejection")
        }
        XCTAssertTrue(snap2Failure.message.contains("Update jackin"), snap2Failure.message)
        do {
            _ = try await source2.details(for: probeAccount.id, using: conn2)
            XCTFail("Expected schema-2 details rejection")
        } catch let failure as JackinConnectionFailure {
            XCTAssertTrue(failure.message.contains("Update jackin"), failure.message)
        }

        let schema4 = try loadScenario("schema-4")
        let bin4 = try makeScenarioBinary(for: schema4, in: dir, name: "jackin-schema-4")
        let conn4 = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: bin4.path)).get()
        let source4 = ProcessUsageSource()
        guard case .failure(let snap4Failure) = await source4.snapshot(for: probeAccount, using: conn4) else {
            return XCTFail("Expected schema-4 overview rejection")
        }
        XCTAssertTrue(snap4Failure.message.contains("Update Jackin Usage"), snap4Failure.message)
        do {
            _ = try await source4.details(for: probeAccount.id, using: conn4)
            XCTFail("Expected schema-4 details rejection")
        } catch let failure as JackinConnectionFailure {
            XCTAssertTrue(failure.message.contains("Update Jackin Usage"), failure.message)
        }

        let schema3 = try loadScenario("rolled-over")
        let bin3 = try makeScenarioBinary(for: schema3, in: dir, name: "jackin-schema-3")
        let conn3 = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: bin3.path)).get()
        let source3 = ProcessUsageSource()
        let schema3Accounts = await source3.accounts(using: conn3)
        let schema3Account = try XCTUnwrap(schema3Accounts.first)
        _ = try await source3.snapshot(for: schema3Account, using: conn3).get()
        let schema3Details = try await source3.details(for: schema3Account.id, using: conn3)
        XCTAssertEqual(schema3Details.account, schema3Account.id)

        let nonexistentPath = dir.appending(path: "does-not-exist", directoryHint: .notDirectory).path
        XCTAssertEqual(
            ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: nonexistentPath)),
            .failure(.binaryNotExecutable)
        )

        let missingFixture = try loadScenario("jackin-missing")
        let missingBin = try makeScenarioBinary(for: missingFixture, in: dir, name: "jackin-missing")
        let missingConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: missingBin.path)).get()
        let missingSource = ProcessUsageSource()
        guard case .failure(let versionFailure) = await missingSource.snapshot(for: probeAccount, using: missingConn) else {
            return XCTFail("Expected version probe failure for jackin-missing")
        }
        XCTAssertTrue(versionFailure.message.contains("did not report a valid jackin version."), versionFailure.message)

        let missingUsageFixture = ScenarioFixture(
            exitCode: missingFixture.exitCode,
            stderr: missingFixture.stderr,
            delayMs: missingFixture.delayMs,
            version: "jackin 0.1.0 (50a6115a)",
            overviewData: nil,
            detailsData: nil
        )
        let missingUsageBin = try makeScenarioBinary(for: missingUsageFixture, in: dir, name: "jackin-missing-usage")
        let missingUsageConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: missingUsageBin.path)).get()
        let missingUsageSource = ProcessUsageSource()
        guard case .failure(let usageFailure) = await missingUsageSource.snapshot(for: probeAccount, using: missingUsageConn) else {
            return XCTFail("Expected usage exit 127 failure")
        }
        let expectedStderr = missingFixture.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
        XCTAssertEqual(usageFailure.message, expectedStderr)

        guard case .failure(let decodedMissing) = ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(status: missingFixture.exitCode, stdout: Data(), stderr: Data(missingFixture.stderr.utf8))
        ) else {
            return XCTFail("Expected decodeOverviewResult failure for exit 127")
        }
        XCTAssertEqual(decodedMissing.message, expectedStderr)
    }

    func testHugeDetailsScenarioThroughProcessUsageSource() async throws {
        let fixture = try loadScenario("huge-details")
        let detailsData = try XCTUnwrap(fixture.detailsData)
        XCTAssertGreaterThan(detailsData.count, 250_000)
        XCTAssertLessThan(detailsData.count, JackinProcessRunner.defaultMaxOutputBytes)

        let overview = JackinMapper.mapOverview(
            try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(fixture.overviewData))
        )
        let rangesUUID = try XCTUnwrap(UUID(uuidString: "10000001-0000-4000-8000-000000000001"))
        let activityUUID = try XCTUnwrap(UUID(uuidString: "10000002-0000-4000-8000-000000000002"))

        let dir = try makeScriptDirectory()
        let binary = try makeScenarioBinary(
            for: fixture,
            in: dir,
            acceptedAccountIDs: [rangesUUID.uuidString.lowercased(), activityUUID.uuidString.lowercased()]
        )
        let connection = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: binary.path)).get()
        let source = ProcessUsageSource()

        let rangesInput = try await source.details(for: rangesUUID, using: connection)
        let rangesDetails = JackinDetails.make(rangesInput, now: overview.generatedAt, calendar: .utc)
        XCTAssertEqual(rangesDetails.account, rangesUUID)
        XCTAssertEqual(rangesDetails.resets.count, 2)
        XCTAssertEqual(rangesDetails.lines.count, 368)
        XCTAssertEqual(rangesDetails.history?.reported[.today]?[.tokens], 1_034_000)
        XCTAssertEqual(rangesDetails.history?.reported[.yesterday]?[.tokens], 1_055_000)
        XCTAssertEqual(rangesDetails.history?.reported[.lastDays(30)]?[.tokens], 33_350_000)
        XCTAssertEqual(rangesDetails.history?.reportedModels[.lastDays(30)]?.count, 6)

        let activityInput = try await source.details(for: activityUUID, using: connection)
        let activityDetails = JackinDetails.make(activityInput, now: overview.generatedAt, calendar: .utc)
        XCTAssertEqual(activityDetails.account, activityUUID)
        XCTAssertTrue(activityDetails.resets.isEmpty)
        XCTAssertEqual(activityDetails.lines.count, 368)
        XCTAssertTrue(activityDetails.lines.contains("Pay-as-you-go cap: $100"))
        XCTAssertEqual(activityDetails.history?.reported[.today]?[.spend], 1.15)
        XCTAssertEqual(activityDetails.history?.reported[.thisWeek]?[.spend], 8.40)
        XCTAssertEqual(activityDetails.history?.reported[.thisMonth]?[.spend], 34.25)
        XCTAssertEqual(activityDetails.history?.reported[.yesterday]?[.tokens], 499_800)
        XCTAssertEqual(activityDetails.history?.reported[.lastDays(30)]?[.tokens], 15_240_000)
        XCTAssertEqual(activityDetails.history?.reportedModels[.lastDays(30)]?.count, 6)

        let unknownUUID = try XCTUnwrap(UUID(uuidString: "10000099-0000-4000-8000-000000000099"))
        do {
            _ = try await source.details(for: unknownUUID, using: connection)
            XCTFail("Expected nonZeroExit(status: 2) for missing usage account")
        } catch JackinProcessError.nonZeroExit(let status, let stderr) {
            XCTAssertEqual(status, 2)
            XCTAssertTrue(stderr.contains("no matching usage account"), stderr)
        }

        let decodedDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: detailsData)
        do {
            _ = try JackinMapper.mapDetails(decodedDoc, for: unknownUUID)
            XCTFail("Expected AccountDetailsUnavailable for omitted UUID")
        } catch is AccountDetailsUnavailable {
        }
    }

    @MainActor
    func testRolledOverAndUnknownProviderKindScenarios() throws {
        let rolledFixture = try loadScenario("rolled-over")
        let rolledOverview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(rolledFixture.overviewData))
        let rolledMapped = JackinMapper.mapOverview(rolledOverview)

        let rolledAccount = try XCTUnwrap(rolledMapped.accounts.first)
        let rolledDescriptors = rolledMapped.descriptors(for: rolledAccount)
        let rolledSnapshot = try rolledMapped.snapshot(for: rolledAccount).get()
        if case .progress(_, let used, _, _, _, _, let isRolledOver)? = rolledSnapshot.line(label: "Session") {
            XCTAssertEqual(used, 0)
            XCTAssertTrue(isRolledOver)
        } else {
            XCTFail("Expected Session progress line in rolled-over")
        }

        let source = ProcessUsageSource()
        let runtime = SourceRuntime(account: rolledAccount, descriptors: rolledDescriptors, source: source) { .success(.automatic) }
        let store = WidgetDataStore(registry: WidgetRegistry.from([runtime]), providers: [runtime], defaults: isolatedDefaults())
        store.snapshots[rolledAccount.cardID] = rolledSnapshot

        let sessionDesc = try XCTUnwrap(rolledDescriptors.first { $0.key == "session" })
        let sessionData = store.concealed.data(for: sessionDesc)
        XCTAssertEqual(sessionData.used, 0)
        XCTAssertTrue(sessionData.isRolledOver)
        let sessionRow = sessionData.dashboardRow(now: rolledMapped.generatedAt)
        XCTAssertTrue(sessionRow.isRolledOver)
        XCTAssertTrue(sessionRow.isFaded)

        let weeklyDesc = try XCTUnwrap(rolledDescriptors.first { $0.key == "weekly" })
        let weeklyData = store.concealed.data(for: weeklyDesc)
        XCTAssertEqual(weeklyData.used, 25)
        XCTAssertFalse(weeklyData.isRolledOver)
        let weeklyRow = weeklyData.dashboardRow(now: rolledMapped.generatedAt)
        XCTAssertFalse(weeklyRow.isRolledOver)
        XCTAssertFalse(weeklyRow.isFaded)

        let unknownFixture = try loadScenario("unknown-provider-kind")
        let unknownOverview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(unknownFixture.overviewData))
        let unknownMapped = JackinMapper.mapOverview(unknownOverview)
        XCTAssertEqual(unknownMapped.accounts.count, 3)

        let quantum = try XCTUnwrap(unknownMapped.accounts.first { $0.label.contains("Quantum Lab") })
        XCTAssertEqual(quantum.kind, .other)
        XCTAssertEqual(quantum.provider.displayName, "Quantum AI")
        let quantumSnap = try unknownMapped.snapshot(for: quantum).get()
        guard case .badge(_, let badgeText)? = quantumSnap.line(label: "Quantum pulse") else {
            return XCTFail("Expected quantum_burst resource to map to badge")
        }
        XCTAssertEqual(badgeText, "Burst quota")
        let quantumHealth = try XCTUnwrap(unknownMapped.healthByCardID[quantum.cardID])
        XCTAssertEqual(quantumHealth.acquisition, .unknown)
        XCTAssertNil(quantumHealth.acquisition?.symbol)
        XCTAssertEqual(quantumHealth.outcome, .ok)
        XCTAssertFalse(quantumHealth.dimsReadings)

        let solarSkip = try XCTUnwrap(unknownMapped.accounts.first { $0.kind == .claude })
        let skipHealth = try XCTUnwrap(unknownMapped.healthByCardID[solarSkip.cardID])
        XCTAssertEqual(skipHealth.outcome, .skipped(.unknown, retryAt: nil))
        XCTAssertNil(AccountAttention.make(skipHealth, now: unknownMapped.generatedAt))

        let telepathyFail = try XCTUnwrap(unknownMapped.accounts.first { $0.kind == .grok })
        let failHealth = try XCTUnwrap(unknownMapped.healthByCardID[telepathyFail.cardID])
        guard case .failed(_, let recovery, _) = failHealth.outcome else {
            return XCTFail("Expected failed outcome for telepathy account")
        }
        XCTAssertEqual(recovery, .unknown)
        let failAttention = try XCTUnwrap(AccountAttention.make(failHealth, now: unknownMapped.generatedAt))
        XCTAssertEqual(failAttention.note, .retry)
        XCTAssertEqual(failAttention.action, .refresh(providerID: telepathyFail.cardID))
        XCTAssertEqual(failAttention.actionTitle, "Retry")
    }

    @MainActor
    func testLongEmailsAt340PtWidthFitAndPreservePlan() async throws {
        let fixture = try loadScenario("long-emails-340pt")
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(fixture.overviewData))
        let mapped = JackinMapper.mapOverview(overview)
        XCTAssertEqual(mapped.accounts.count, 7)
        XCTAssertEqual(mapped.snapshotsByCardID.count, 7)

        let cardInnerWidth = PanelMetrics.width - 2 * PanelMetrics.margin - 2 * DashboardGrid.cardPadding
        let scale: CGFloat = 2

        var snapshotsByCardID: [String: ProviderSnapshot] = [:]
        var plansSeen: [String?] = []

        for account in mapped.accounts {
            let snap = try mapped.snapshot(for: account).get()
            let plan = snap.plan
            plansSeen.append(plan)
            snapshotsByCardID[account.cardID] = snap

            let caption = DashboardAccountCaption(account: DashboardAccount(provider: account.provider, lines: []), plan: plan)
                .environment(\.colorScheme, .light)
            let renderer = ImageRenderer(content: caption)
            renderer.proposedSize = ProposedViewSize(width: cardInnerWidth, height: nil)
            renderer.scale = scale
            let cgImage = try XCTUnwrap(renderer.cgImage)
            XCTAssertEqual(cgImage.width, Int(cardInnerWidth * scale), account.label)

            if let plan {
                let planTextWidth = NSHostingView(rootView: Text(plan).font(DashboardGrid.planFont).fixedSize()).fittingSize.width
                func planInk(for provider: Provider) throws -> Int {
                    let view = DashboardAccountCaption(account: DashboardAccount(provider: provider, lines: []), plan: plan)
                        .padding(.leading, 8)
                    let map = try InkMap(rendering: view, width: cardInnerWidth + 8, scale: scale)
                    let right = cardInnerWidth + 8 - DashboardGrid.planPadding
                    return map.count(x: (right - ceil(planTextWidth))..<right, y: 0..<CGFloat(map.height) / map.scale)
                }

                let baselineProvider = Provider(id: "baseline-\(account.kind.rawValue)", kind: account.kind, accountLabel: "Work")
                let baselineInk = try planInk(for: baselineProvider)
                XCTAssertGreaterThan(baselineInk, 0, account.label)
                XCTAssertEqual(try planInk(for: account.provider), baselineInk, account.label)
            } else {
                let view = DashboardAccountCaption(account: DashboardAccount(provider: account.provider, lines: []), plan: nil)
                    .padding(.leading, 8)
                let map = try InkMap(rendering: view, width: cardInnerWidth + 8, scale: scale)
                XCTAssertEqual(map.width, Int((cardInnerWidth + 8) * scale), account.label)
                let labelInk = map.count(x: 8..<(cardInnerWidth + 8), y: 0..<CGFloat(map.height) / map.scale)
                XCTAssertGreaterThan(labelInk, 0, account.label)
            }
        }

        XCTAssertEqual(plansSeen.compactMap { $0 }, ["Enterprise", "SuperGrok Heavy", "Google AI Ultra", "Pro 200"])
        XCTAssertEqual(plansSeen.count { $0 == nil }, 3)

        let container = await containerWith(
            accounts: mapped.accounts,
            descriptors: { mapped.descriptors(for: $0) },
            snapshots: snapshotsByCardID
        )
        XCTAssertEqual(container.accounts.count, 7)

        let listWidth = PanelMetrics.width - 2 * PanelMetrics.margin
        let listView = WidgetGroupedListView(reorderLift: .constant(nil))
            .frame(width: listWidth, alignment: .leading)
            .jackinUsageEnvironment(container)
            .environment(\.drawsLevelsAsShapes, true)
            .environment(\.colorScheme, .light)
        let listRenderer = ImageRenderer(content: listView)
        listRenderer.proposedSize = ProposedViewSize(width: listWidth, height: nil)
        listRenderer.scale = scale
        let listImage = try XCTUnwrap(listRenderer.cgImage)
        XCTAssertLessThanOrEqual(listImage.width, Int(listWidth * scale))
        XCTAssertGreaterThan(listImage.height, 0)
    }

    func testRefreshTimeoutScenarioExceedsProcessTimeout() async throws {
        let fixture = try loadScenario("refresh-timeout")
        XCTAssertGreaterThan(fixture.delayMs, 15_000)

        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(fixture.overviewData))
        XCTAssertEqual(overview.schema, JackinWire.supportedSchema)
        let mapped = JackinMapper.mapOverview(overview)
        XCTAssertEqual(mapped.accounts.count, 1)

        let dir = try makeScriptDirectory()
        let sleepSeconds = max(1, (fixture.delayMs + 999) / 1000)
        let sleeper = try writeExecutable("""
        #!/bin/sh
        sleep \(sleepSeconds)
        """, in: dir, name: "jackin-timeout")
        let runner = JackinProcessRunner()

        do {
            _ = try await runner.run(
                executable: sleeper.path,
                arguments: ["usage", "--json"],
                environment: [:],
                timeout: .milliseconds(80)
            )
            XCTFail("Expected JackinProcessError.timedOut")
        } catch let error as JackinProcessError {
            guard case .timedOut = error else {
                return XCTFail("Expected timedOut, got \(error)")
            }
            XCTAssertEqual(error.errorDescription, "The jackin command timed out.")
        }
    }
}
