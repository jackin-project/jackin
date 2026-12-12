// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

actor ProcessUsageSource: UsageSource, AccountDetailsProviding, JackinConnectionProviding {
    private let runner: JackinProcessRunner
    let locator: JackinLocator
    private let clock = ContinuousClock()
    private let batchCacheWindow: Duration = .seconds(5)

    private var cachedConnection: ValidatedJackinConnection?
    private var cachedAt: ContinuousClock.Instant?
    private var cachedOutcome: Result<JackinMappedOverview, JackinConnectionFailure>?
    private var lastSuccess: (connection: ValidatedJackinConnection, overview: JackinMappedOverview)?
    private var nextFlightID: UInt64 = 0
    private var inFlight: (id: UInt64, connection: ValidatedJackinConnection, task: Task<Result<JackinMappedOverview, JackinConnectionFailure>, Never>)?

    init(
        trust: FileTrust = .current,
        runner: JackinProcessRunner = JackinProcessRunner(),
        systemDirectories: [String] = JackinLocator.defaultSystemDirectories
    ) {
        self.runner = runner
        self.locator = JackinLocator(trust: trust, runner: runner, systemDirectories: systemDirectories)
    }

    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async {
        _ = await fetchOverview(using: connection, force: force)
    }

    func accounts(using connection: ValidatedJackinConnection) async -> [Account] {
        switch await currentOverview(using: connection) {
        case .success(let mapped):
            return mapped.accounts
        case .failure:
            return lastSuccess?.connection == connection ? lastSuccess?.overview.accounts ?? [] : []
        }
    }

    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor] {
        switch await currentOverview(using: connection) {
        case .success(let mapped):
            return mapped.descriptors(for: account)
        case .failure:
            return lastSuccess?.connection == connection ? lastSuccess?.overview.descriptors(for: account) ?? [] : []
        }
    }

    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure> {
        await snapshot(for: account, using: connection, force: false)
    }

    func snapshot(for account: Account, using connection: ValidatedJackinConnection, force: Bool) async -> Result<ProviderSnapshot, RefreshFailure> {
        switch await fetchOverview(using: connection, force: force) {
        case .success(let mapped):
            return mapped.snapshot(for: account)
        case .failure(let failure):
            return .failure(RefreshFailure(message: failure.message, logMessage: failure.message))
        }
    }

    func spendFirst(using connection: ValidatedJackinConnection) async -> SpendFirst? {
        switch await currentOverview(using: connection) {
        case .success(let mapped):
            return mapped.spendFirst
        case .failure:
            return lastSuccess?.connection == connection ? lastSuccess?.overview.spendFirst : nil
        }
    }

    func accountHealth(using connection: ValidatedJackinConnection) async -> [String: AccountHealth]? {
        switch await currentOverview(using: connection) {
        case .success(let mapped):
            return mapped.healthByCardID
        case .failure:
            return lastSuccess?.connection == connection ? lastSuccess?.overview.healthByCardID : nil
        }
    }

    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? {
        switch await locator.locate(using: connection) {
        case .success(let located):
            return JackinConnectionInfo(version: located.version, schema: JackinWire.supportedSchema)
        case .failure:
            return nil
        }
    }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        let located: LocatedJackin
        switch await locator.locate(using: connection) {
        case .success(let found):
            located = found
        case .failure(let failure):
            return .failure(failure)
        }
        switch await invokeOverview(located: located) {
        case .success:
            return .success(JackinConnectionInfo(version: located.version, schema: JackinWire.supportedSchema))
        case .failure(let failure):
            return .failure(failure)
        }
    }

    func details(for account: UUID, using connection: ValidatedJackinConnection) async throws -> JackinDetailsInput {
        let located: LocatedJackin
        switch await locator.locate(using: connection) {
        case .success(let found):
            located = found
        case .failure(let failure):
            throw failure
        }
        let trustedExecutable = try ValidatedJackinConnection.binaryPath(located.executablePath, trust: locator.trust)
        let result = try await runner.run(
            executable: trustedExecutable,
            arguments: ["usage", "details", "--json", "--account", account.uuidString.lowercased()],
            environment: located.environment,
            timeout: .seconds(20)
        )
        return try Self.decodeDetailsResult(result, for: account)
    }

    static func decodeDetailsResult(_ result: JackinProcessResult, for account: UUID) throws -> JackinDetailsInput {
        guard result.status == 0 || result.status == 4 else {
            throw JackinProcessError.nonZeroExit(
                status: result.status,
                stderr: String(decoding: result.stderr, as: UTF8.self)
            )
        }
        let probe = try JSONDecoder().decode(WireSchemaProbe.self, from: result.stdout)
        try Self.validateSchema(probe.schema)
        let decoded = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: result.stdout)
        return try JackinMapper.mapDetails(decoded, for: account)
    }

    private func currentOverview(
        using connection: ValidatedJackinConnection
    ) async -> Result<JackinMappedOverview, JackinConnectionFailure> {
        await fetchOverview(using: connection, force: false)
    }

    private func fetchOverview(
        using connection: ValidatedJackinConnection,
        force: Bool
    ) async -> Result<JackinMappedOverview, JackinConnectionFailure> {
        if let existing = inFlight, existing.connection == connection {
            return await existing.task.value
        }
        if force {
            if cachedConnection == connection {
                cachedConnection = nil
                cachedAt = nil
                cachedOutcome = nil
            }
        } else if cachedConnection == connection,
                  let cachedOutcome,
                  let cachedAt,
                  clock.now - cachedAt < batchCacheWindow {
            return cachedOutcome
        }

        nextFlightID += 1
        let flightID = nextFlightID
        let task = Task<Result<JackinMappedOverview, JackinConnectionFailure>, Never> {
            switch await locator.locate(using: connection) {
            case .success(let located):
                return await invokeOverview(located: located)
            case .failure(let failure):
                return .failure(failure)
            }
        }
        inFlight = (flightID, connection, task)
        let result = await task.value
        guard inFlight?.id == flightID else {
            return result
        }
        inFlight = nil
        switch result {
        case .success(let mapped):
            lastSuccess = (connection, mapped)
        case .failure(let failure):
            AppLog.error(.refresh, "jackin usage fetch failed: \(failure.message)")
        }
        cachedConnection = connection
        cachedAt = clock.now
        cachedOutcome = result
        return result
    }

    private func invokeOverview(
        located: LocatedJackin
    ) async -> Result<JackinMappedOverview, JackinConnectionFailure> {
        do {
            let trustedExecutable = try ValidatedJackinConnection.binaryPath(located.executablePath, trust: locator.trust)
            let result = try await runner.run(
                executable: trustedExecutable,
                arguments: ["usage", "--json"],
                environment: located.environment,
                timeout: .seconds(15)
            )
            return Self.decodeOverviewResult(result)
        } catch let failure as JackinConnectionFailure {
            return .failure(failure)
        } catch {
            return .failure(JackinConnectionFailure(message: error.localizedDescription))
        }
    }

    static func decodeOverviewResult(_ result: JackinProcessResult) -> Result<JackinMappedOverview, JackinConnectionFailure> {
        guard result.status == 0 || result.status == 4 else {
            let err = String(decoding: result.stderr, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            let msg = err.isEmpty ? String(localized: "jackin exited with code \(result.status).") : err
            return .failure(JackinConnectionFailure(message: msg))
        }
        do {
            let probe = try JSONDecoder().decode(WireSchemaProbe.self, from: result.stdout)
            try validateSchema(probe.schema)
            let overview = try JSONDecoder().decode(JackinWireOverview.self, from: result.stdout)
            return .success(JackinMapper.mapOverview(overview))
        } catch let failure as JackinConnectionFailure {
            return .failure(failure)
        } catch {
            return .failure(JackinConnectionFailure(message: error.localizedDescription))
        }
    }

    private static func validateSchema(_ found: UInt32) throws(JackinConnectionFailure) {
        guard found != JackinWire.supportedSchema else { return }
        if found > JackinWire.supportedSchema {
            throw JackinConnectionFailure(
                message: String(localized: "Update Jackin Usage (jackin schema \(found), app expects \(JackinWire.supportedSchema)).")
            )
        }
        throw JackinConnectionFailure(
            message: String(localized: "Update jackin (found schema \(found), app expects \(JackinWire.supportedSchema)).")
        )
    }
}
