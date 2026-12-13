// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

actor ProcessUsageSource: UsageSource, AccountDetailsProviding, JackinConnectionProviding {
    private let runner: JackinProcessRunner
    let locator: JackinLocator
    private let now: @Sendable () -> TimeInterval
    private let batchCacheWindow: TimeInterval

    private var cachedConnection: ValidatedJackinConnection?
    private var cachedAt: TimeInterval?
    private var cachedOutcome: Result<JackinMappedOverview, JackinConnectionFailure>?
    private var lastSuccess: (connection: ValidatedJackinConnection, overview: JackinMappedOverview)?
    private var nextFlightID: UInt64 = 0
    private var inFlight: (id: UInt64, connection: ValidatedJackinConnection, isForced: Bool, task: Task<Result<JackinMappedOverview, JackinConnectionFailure>, Never>)?

    init(
        trust: FileTrust = .current,
        runner: JackinProcessRunner = JackinProcessRunner(),
        systemDirectories: [String] = JackinLocator.defaultSystemDirectories,
        baseEnvironment: [String: String] = ProcessInfo.processInfo.environment,
        now: @escaping @Sendable () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
        batchCacheWindow: TimeInterval = 5
    ) {
        self.runner = runner
        self.locator = JackinLocator(
            trust: trust,
            runner: runner,
            systemDirectories: systemDirectories,
            defaultEnvironment: baseEnvironment
        )
        self.now = now
        self.batchCacheWindow = batchCacheWindow
    }

    @discardableResult
    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async -> UsageSourceRefresh? {
        switch await fetchOverview(using: connection, force: force) {
        case .success(let mapped):
            return UsageSourceRefresh(
                hasAccounts: !mapped.accounts.isEmpty,
                hasUsage: mapped.hasUsage,
                hasFailures: mapped.hasFailures,
                summary: mapped.summary,
                failure: nil
            )
        case .failure(let failure):
            return UsageSourceRefresh(
                hasAccounts: lastSuccess?.connection == connection && !(lastSuccess?.overview.accounts.isEmpty ?? true),
                hasUsage: lastSuccess?.connection == connection && (lastSuccess?.overview.hasUsage ?? false),
                hasFailures: lastSuccess?.connection == connection && (lastSuccess?.overview.hasFailures ?? false),
                summary: nil,
                failure: failure
            )
        }
    }

    func cancelRefresh() async {
        guard let existing = inFlight, existing.isForced else { return }
        existing.task.cancel()
    }

    func latestSnapshots(using connection: ValidatedJackinConnection) async -> [String: ProviderSnapshot]? {
        guard lastSuccess?.connection == connection else { return nil }
        return lastSuccess?.overview.snapshotsByCardID.compactMapValues { try? $0.get() }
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
        switch await invokeOverview(located: located, force: false) {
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
                stderr: LogRedaction.redactLogMessage(String(decoding: result.stderr, as: UTF8.self))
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
        while let existing = inFlight, existing.connection == connection {
            if !force || existing.isForced {
                return await existing.task.value
            }
            _ = await existing.task.value
        }
        if Task.isCancelled {
            return .failure(JackinConnectionFailure(message: String(localized: "Refresh cancelled.")))
        }
        if let existing = inFlight, existing.connection != connection {
            existing.task.cancel()
            inFlight = nil
        }
        if force {
            if cachedConnection == connection {
                cachedConnection = nil
                cachedAt = nil
                cachedOutcome = nil
            }
        } else if cachedConnection == connection,
                  let cachedOutcome,
                  let cachedAt {
            let age = now() - cachedAt
            if age >= 0, age < batchCacheWindow {
                return cachedOutcome
            }
        }

        let fallbackNames = lastSuccess?.connection == connection ? lastSuccess?.overview.providerNames ?? [:] : [:]
        nextFlightID += 1
        let flightID = nextFlightID
        let task = Task<Result<JackinMappedOverview, JackinConnectionFailure>, Never> {
            let result: Result<JackinMappedOverview, JackinConnectionFailure>
            switch await locator.locate(using: connection) {
            case .success(let located):
                result = await invokeOverview(located: located, force: force, fallbackProviderNames: fallbackNames)
            case .failure(let failure):
                result = .failure(failure)
            }
            finishFlight(
                id: flightID,
                connection: connection,
                result: result,
                wasCancelled: Task.isCancelled
            )
            return result
        }
        inFlight = (flightID, connection, force, task)
        return await task.value
    }

    private func finishFlight(
        id flightID: UInt64,
        connection: ValidatedJackinConnection,
        result: Result<JackinMappedOverview, JackinConnectionFailure>,
        wasCancelled: Bool
    ) {
        guard inFlight?.id == flightID else { return }
        inFlight = nil
        if wasCancelled { return }
        switch result {
        case .success(let mapped):
            lastSuccess = (connection, mapped)
        case .failure(let failure):
            AppLog.error(
                .refresh,
                "jackin usage fetch failed: \(LogRedaction.boundedSummary(failure.message))",
                privacy: .private
            )
        }
        cachedConnection = connection
        cachedAt = now()
        cachedOutcome = result
    }

    private func invokeOverview(
        located: LocatedJackin,
        force: Bool,
        fallbackProviderNames: [String: String] = [:]
    ) async -> Result<JackinMappedOverview, JackinConnectionFailure> {
        do {
            let trustedExecutable = try ValidatedJackinConnection.binaryPath(located.executablePath, trust: locator.trust)
            let arguments = force ? ["usage", "refresh", "--json"] : ["usage", "--json"]
            let timeout: Duration = force ? .seconds(180) : .seconds(15)
            let result = try await runner.run(
                executable: trustedExecutable,
                arguments: arguments,
                environment: located.environment,
                timeout: timeout
            )
            return Self.decodeOverviewResult(result, fallbackProviderNames: fallbackProviderNames)
        } catch let failure as JackinConnectionFailure {
            return .failure(failure)
        } catch is CancellationError {
            return .failure(JackinConnectionFailure(message: String(localized: "Refresh cancelled.")))
        } catch {
            return .failure(JackinConnectionFailure(message: error.localizedDescription))
        }
    }

    static func decodeOverviewResult(
        _ result: JackinProcessResult,
        fallbackProviderNames: [String: String] = [:]
    ) -> Result<JackinMappedOverview, JackinConnectionFailure> {
        let stderr = String(decoding: result.stderr, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard result.status == 0 || result.status == 1 || result.status == 4 else {
            if let probe = try? JSONDecoder().decode(WireSchemaProbe.self, from: result.stdout) {
                do throws(JackinConnectionFailure) {
                    try validateSchema(probe.schema)
                } catch {
                    return .failure(error)
                }
            }
            return .failure(sanitizedStderrFailure(status: result.status, stderr: stderr))
        }
        if result.stdout.isEmpty, result.status != 0 {
            return .failure(sanitizedStderrFailure(status: result.status, stderr: stderr))
        }
        do {
            let probe = try JSONDecoder().decode(WireSchemaProbe.self, from: result.stdout)
            try validateSchema(probe.schema)
            let overview = try JSONDecoder().decode(JackinWireOverview.self, from: result.stdout)
            return .success(JackinMapper.mapOverview(overview, fallbackProviderNames: fallbackProviderNames))
        } catch let failure as JackinConnectionFailure {
            return .failure(failure)
        } catch {
            let summary = LogRedaction.boundedSummary(stderr)
            if result.status == 1, !summary.isEmpty {
                return .failure(JackinConnectionFailure(message: summary))
            }
            return .failure(JackinConnectionFailure(message: LogRedaction.boundedSummary(error.localizedDescription)))
        }
    }

    private static func sanitizedStderrFailure(status: Int32, stderr: String) -> JackinConnectionFailure {
        let summary = LogRedaction.boundedSummary(stderr)
        let message = summary.isEmpty ? String(localized: "jackin exited with code \(status).") : summary
        return JackinConnectionFailure(message: message)
    }

    private static func validateSchema(_ found: UInt32) throws(JackinConnectionFailure) {
        guard found != JackinWire.supportedSchema else { return }
        let kind: JackinConnectionFailure.Kind = .schemaMismatch(found: found, expected: JackinWire.supportedSchema)
        if found > JackinWire.supportedSchema {
            throw JackinConnectionFailure(
                kind: kind,
                message: String(localized: "Update Jackin Usage (jackin schema \(found), app expects \(JackinWire.supportedSchema)).")
            )
        }
        throw JackinConnectionFailure(
            kind: kind,
            message: String(localized: "Update jackin (found schema \(found), app expects \(JackinWire.supportedSchema)).")
        )
    }
}
