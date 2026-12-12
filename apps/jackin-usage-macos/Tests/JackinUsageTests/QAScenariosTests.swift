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

    func testFailedAuthScenario() throws {
        let failedAuth = try loadScenario("failed-auth")
        let mapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(
                status: failedAuth.exitCode,
                stdout: try XCTUnwrap(failedAuth.overviewData),
                stderr: Data(failedAuth.stderr.utf8)
            )
        ).get()

        XCTAssertEqual(mapped.accounts.count, 2)
        let cachedAccount = try XCTUnwrap(mapped.accounts.first { $0.kind == .claude })
        let cachedSnap = try mapped.snapshot(for: cachedAccount).get()
        XCTAssertEqual(cachedSnap.plan, "Ultra")
        XCTAssertNotNil(cachedSnap.line(label: "Weekly"))
        let cachedHealth = try XCTUnwrap(mapped.healthByCardID[cachedAccount.cardID])
        XCTAssertTrue(cachedHealth.dimsReadings)
        let cachedAttention = try XCTUnwrap(AccountAttention.make(cachedHealth, now: mapped.generatedAt))
        XCTAssertEqual(cachedAttention.note, .reconnect)
        XCTAssertEqual(cachedAttention.action, .terminal(.reconnect(providerID: cachedAccount.cardID)))
        XCTAssertEqual(cachedAttention.actionTitle, "Fix")

        let emptyAccount = try XCTUnwrap(mapped.accounts.first { $0.kind == .codex })
        guard case .failure(let failure) = mapped.snapshot(for: emptyAccount) else {
            return XCTFail("Expected RefreshFailure for failed account with null usage")
        }
        XCTAssertEqual(failure.message, "OAuth refresh token revoked. Reconnect required.")
        let emptyHealth = try XCTUnwrap(mapped.healthByCardID[emptyAccount.cardID])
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

    func testNeverReadAndExitFourScenariosThroughProcessUsageSource() throws {
        let neverRead = try loadScenario("never-read")
        XCTAssertEqual(neverRead.exitCode, 4)
        let neverReadMapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(
                status: neverRead.exitCode,
                stdout: try XCTUnwrap(neverRead.overviewData),
                stderr: Data(neverRead.stderr.utf8)
            )
        ).get()

        XCTAssertEqual(neverReadMapped.accounts.map(\.kind), [.claude, .codex])
        for account in neverReadMapped.accounts {
            XCTAssertTrue(neverReadMapped.descriptors(for: account).isEmpty)
            let snap = try neverReadMapped.snapshot(for: account).get()
            XCTAssertTrue(snap.lines.isEmpty)
            XCTAssertNil(snap.plan)
        }

        let exitFour = try loadScenario("exit-4")
        XCTAssertEqual(exitFour.exitCode, 4)
        let exitFourStdout = try XCTUnwrap(exitFour.overviewData)
        let exitFourOverview = try JSONDecoder().decode(JackinWireOverview.self, from: exitFourStdout)
        XCTAssertEqual(exitFourOverview.providers.count, 13)
        XCTAssertTrue(exitFourOverview.providers.allSatisfy { $0.status == "not_connected" && $0.accountCount == 0 })

        let exitFourMapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(status: exitFour.exitCode, stdout: exitFourStdout, stderr: Data(exitFour.stderr.utf8))
        ).get()
        XCTAssertTrue(exitFourMapped.accounts.isEmpty)
        XCTAssertTrue(exitFourMapped.spendFirst.rows.isEmpty)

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
              "outcome": { "state": "failed", "kind": "authentication", "message": "token revoked", "recovery": "reconnect" },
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
        let schema2Overview = JackinProcessResult(
            status: schema2.exitCode,
            stdout: try XCTUnwrap(schema2.overviewData),
            stderr: Data(schema2.stderr.utf8)
        )
        guard case .failure(let snap2Failure) = ProcessUsageSource.decodeOverviewResult(schema2Overview) else {
            return XCTFail("Expected schema-2 overview rejection")
        }
        XCTAssertTrue(snap2Failure.message.contains("Update jackin"), snap2Failure.message)
        let schema2Details = JackinProcessResult(
            status: schema2.exitCode,
            stdout: try XCTUnwrap(schema2.detailsData),
            stderr: Data(schema2.stderr.utf8)
        )
        do {
            _ = try ProcessUsageSource.decodeDetailsResult(schema2Details, for: probeAccount.id)
            XCTFail("Expected schema-2 details rejection")
        } catch let failure as JackinConnectionFailure {
            XCTAssertTrue(failure.message.contains("Update jackin"), failure.message)
        }

        let schema4 = try loadScenario("schema-4")
        let schema4Overview = JackinProcessResult(
            status: schema4.exitCode,
            stdout: try XCTUnwrap(schema4.overviewData),
            stderr: Data(schema4.stderr.utf8)
        )
        guard case .failure(let snap4Failure) = ProcessUsageSource.decodeOverviewResult(schema4Overview) else {
            return XCTFail("Expected schema-4 overview rejection")
        }
        XCTAssertTrue(snap4Failure.message.contains("Update Jackin Usage"), snap4Failure.message)
        let schema4Details = JackinProcessResult(
            status: schema4.exitCode,
            stdout: try XCTUnwrap(schema4.detailsData),
            stderr: Data(schema4.stderr.utf8)
        )
        do {
            _ = try ProcessUsageSource.decodeDetailsResult(schema4Details, for: probeAccount.id)
            XCTFail("Expected schema-4 details rejection")
        } catch let failure as JackinConnectionFailure {
            XCTAssertTrue(failure.message.contains("Update Jackin Usage"), failure.message)
        }

        let schema3 = try loadScenario("rolled-over")
        let schema3Mapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(
                status: schema3.exitCode,
                stdout: try XCTUnwrap(schema3.overviewData),
                stderr: Data(schema3.stderr.utf8)
            )
        ).get()
        let schema3Account = try XCTUnwrap(schema3Mapped.accounts.first)
        _ = try schema3Mapped.snapshot(for: schema3Account).get()
        let schema3Details = try ProcessUsageSource.decodeDetailsResult(
            JackinProcessResult(
                status: schema3.exitCode,
                stdout: try XCTUnwrap(schema3.detailsData),
                stderr: Data(schema3.stderr.utf8)
            ),
            for: schema3Account.id
        )
        XCTAssertEqual(schema3Details.account, schema3Account.id)

        let nonexistentPath = dir.appending(path: "does-not-exist", directoryHint: .notDirectory).path
        XCTAssertEqual(
            ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: nonexistentPath)),
            .failure(.binaryNotExecutable)
        )

        let missingFixture = try loadScenario("jackin-missing")
        let noopBin = try writeExecutable("""
        #!/bin/sh
        exit \(missingFixture.exitCode)
        """, in: dir, name: "jackin-noop")
        let missingConn = try ValidatedJackinConnection.validate(JackinConnectionSettings(binaryPath: noopBin.path)).get()
        let missingSource = ProcessUsageSource()
        guard case .failure(let versionFailure) = await missingSource.snapshot(for: probeAccount, using: missingConn) else {
            return XCTFail("Expected version probe failure for exit 127")
        }
        XCTAssertTrue(versionFailure.message.contains("did not report a valid jackin version."), versionFailure.message)

        let expectedStderr = missingFixture.stderr.trimmingCharacters(in: .whitespacesAndNewlines)
        guard case .failure(let decodedMissing) = ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(status: missingFixture.exitCode, stdout: Data(), stderr: Data(missingFixture.stderr.utf8))
        ) else {
            return XCTFail("Expected decodeOverviewResult failure for exit 127")
        }
        XCTAssertEqual(decodedMissing.message, expectedStderr)

        do {
            _ = try ProcessUsageSource.decodeDetailsResult(
                JackinProcessResult(status: missingFixture.exitCode, stdout: Data(), stderr: Data(missingFixture.stderr.utf8)),
                for: probeAccount.id
            )
            XCTFail("Expected nonZeroExit(status: 127) for missing CLI details")
        } catch JackinProcessError.nonZeroExit(let status, let stderr) {
            XCTAssertEqual(status, missingFixture.exitCode)
            XCTAssertEqual(stderr, missingFixture.stderr)
        }
    }

    func testHugeDetailsScenarioThroughProcessUsageSource() throws {
        let fixture = try loadScenario("huge-details")
        let detailsData = try XCTUnwrap(fixture.detailsData)
        XCTAssertGreaterThan(detailsData.count, 280_000)
        XCTAssertLessThan(detailsData.count, JackinProcessRunner.defaultMaxOutputBytes)

        let overview = JackinMapper.mapOverview(
            try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(fixture.overviewData))
        )
        let rangesUUID = try XCTUnwrap(UUID(uuidString: "10000001-0000-4000-8000-000000000001"))
        let activityUUID = try XCTUnwrap(UUID(uuidString: "10000002-0000-4000-8000-000000000002"))
        let detailsResult = JackinProcessResult(
            status: fixture.exitCode,
            stdout: detailsData,
            stderr: Data(fixture.stderr.utf8)
        )

        let rangesInput = try ProcessUsageSource.decodeDetailsResult(detailsResult, for: rangesUUID)
        let rangesDetails = JackinDetails.make(rangesInput, now: overview.generatedAt, calendar: .utc)
        XCTAssertEqual(rangesDetails.account, rangesUUID)
        XCTAssertEqual(rangesDetails.resets.count, 2)
        XCTAssertEqual(rangesDetails.lines.count, 368)
        XCTAssertEqual(rangesDetails.history?.reported[.today]?[.tokens], 1_034_000)
        XCTAssertEqual(rangesDetails.history?.reported[.yesterday]?[.tokens], 1_055_000)
        XCTAssertEqual(rangesDetails.history?.reported[.lastDays(30)]?[.tokens], 33_350_000)
        XCTAssertEqual(rangesDetails.history?.reportedModels[.lastDays(30)]?.count, 6)

        let activityInput = try ProcessUsageSource.decodeDetailsResult(detailsResult, for: activityUUID)
        let activityDetails = JackinDetails.make(activityInput, now: overview.generatedAt, calendar: .utc)
        XCTAssertEqual(activityDetails.account, activityUUID)
        XCTAssertTrue(activityDetails.resets.isEmpty)
        XCTAssertEqual(activityDetails.lines.count, 367)
        XCTAssertEqual(activityDetails.extraUsageCap, "$100")
        XCTAssertEqual(activityDetails.history?.reported[.today]?[.spend], 1.15)
        XCTAssertEqual(activityDetails.history?.reported[.thisWeek]?[.spend], 8.40)
        XCTAssertEqual(activityDetails.history?.reported[.thisMonth]?[.spend], 34.25)
        XCTAssertEqual(activityDetails.history?.reported[.yesterday]?[.spend], 1.08)
        XCTAssertEqual(activityDetails.history?.reported[.yesterday]?[.tokens], 499_800)
        XCTAssertEqual(activityDetails.history?.reported[.priorDays(30)]?[.spend], 34.25)
        XCTAssertEqual(activityDetails.history?.reported[.priorDays(30)]?[.tokens], 15_240_000)
        XCTAssertNil(activityDetails.history?.reported[.lastDays(30)])
        XCTAssertEqual(activityDetails.history?.days.count, 365)
        XCTAssertEqual(activityDetails.history?.reportedModels[.priorDays(30)]?.count, 6)
        let hugeHistory = try XCTUnwrap(activityDetails.history)
        let hugePriorBreakdown = UsageBreakdown(.priorDays(30), in: hugeHistory)
        XCTAssertEqual(hugePriorBreakdown.modelFigures, [.cost, .tokens])
        let hugeCostModels = hugePriorBreakdown.models(by: .cost)
        let hugeTokenModels = hugePriorBreakdown.models(by: .tokens)
        XCTAssertEqual(hugeCostModels.count, 6)
        XCTAssertEqual(hugeTokenModels.count, 6)
        XCTAssertEqual(try XCTUnwrap(hugeCostModels.first?.dollars), 5.775, accuracy: 1e-6)
        XCTAssertEqual(try XCTUnwrap(hugeTokenModels.first?.tokens), 2_716_490, accuracy: 1e-6)
        XCTAssertEqual(UsageBreakdown(.thisWeek, in: hugeHistory).modelFigures, [])
        XCTAssertNil(UsageBreakdown(.thisWeek, in: hugeHistory).totals[.tokens])
        XCTAssertEqual(UsageBreakdown(.thisMonth, in: hugeHistory).modelFigures, [])
        XCTAssertNil(UsageBreakdown(.thisMonth, in: hugeHistory).totals[.tokens])

        let ownerFixture = try loadScenario("owner-shape")
        let ownerOverview = JackinMapper.mapOverview(
            try JSONDecoder().decode(JackinWireOverview.self, from: XCTUnwrap(ownerFixture.overviewData))
        )
        let ownerOpenRouterID = try XCTUnwrap(UUID(uuidString: "10000014-0000-4000-8000-000000000014"))
        let ownerInput = try ProcessUsageSource.decodeDetailsResult(
            JackinProcessResult(
                status: ownerFixture.exitCode,
                stdout: try XCTUnwrap(ownerFixture.detailsData),
                stderr: Data(ownerFixture.stderr.utf8)
            ),
            for: ownerOpenRouterID
        )
        XCTAssertEqual(ownerInput.activity?.expectedDays, 30)
        XCTAssertEqual(ownerInput.activity?.observedDays, 2)
        let ownerDetails = JackinDetails.make(ownerInput, now: ownerOverview.generatedAt, calendar: .utc)
        let ownerHistory = try XCTUnwrap(ownerDetails.history)
        XCTAssertEqual(ownerHistory.reported[.today]?[.spend], 0.45)
        XCTAssertEqual(ownerHistory.reported[.today]?[.byokSpend], 0.05)
        XCTAssertEqual(ownerHistory.reported[.thisWeek]?[.spend], 4.20)
        XCTAssertEqual(ownerHistory.reported[.thisWeek]?[.byokSpend], 0.10)
        XCTAssertEqual(ownerHistory.reported[.thisMonth]?[.spend], 18.75)
        XCTAssertEqual(ownerHistory.reported[.thisMonth]?[.byokSpend], 0.25)
        XCTAssertEqual(ownerHistory.reported[.yesterday]?[.spend], 0.85)
        XCTAssertEqual(ownerHistory.reported[.yesterday]?[.tokens], 31_000)
        XCTAssertEqual(ownerHistory.reported[.priorDays(30)]?[.spend], 1.95)
        XCTAssertEqual(ownerHistory.reported[.priorDays(30)]?[.tokens], 73_000)
        let ownerPrior = UsageBreakdown(.priorDays(30), in: ownerHistory)
        XCTAssertEqual(ownerPrior.modelFigures, [.cost, .tokens])
        XCTAssertEqual(ownerPrior.models(by: .cost).map(\.name), ["anthropic/claude-sonnet-4.5", "openai/gpt-5.4"])
        XCTAssertFalse(ownerPrior.figures.contains { $0.contains("BYOK") })
        XCTAssertTrue(UsageBreakdown(.today, in: ownerHistory).figures.contains { $0.contains("BYOK") })
        XCTAssertTrue(UsageBreakdown(.thisWeek, in: ownerHistory).figures.contains { $0.contains("BYOK") })
        XCTAssertTrue(UsageBreakdown(.thisMonth, in: ownerHistory).figures.contains { $0.contains("BYOK") })

        let unknownUUID = try XCTUnwrap(UUID(uuidString: "10000099-0000-4000-8000-000000000099"))
        do {
            _ = try ProcessUsageSource.decodeDetailsResult(detailsResult, for: unknownUUID)
            XCTFail("Expected AccountDetailsUnavailable for omitted UUID")
        } catch is AccountDetailsUnavailable {
        }

        do {
            _ = try ProcessUsageSource.decodeDetailsResult(
                JackinProcessResult(status: 2, stdout: Data(), stderr: Data("error: no matching usage account\n".utf8)),
                for: unknownUUID
            )
            XCTFail("Expected nonZeroExit(status: 2) for missing usage account")
        } catch JackinProcessError.nonZeroExit(let status, let stderr) {
            XCTAssertEqual(status, 2)
            XCTAssertTrue(stderr.contains("no matching usage account"), stderr)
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
