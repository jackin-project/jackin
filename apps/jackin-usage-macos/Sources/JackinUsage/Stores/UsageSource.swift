// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct UsageSourceRefresh: Equatable, Sendable {
    let hasAccounts: Bool
    let hasUsage: Bool
    let hasFailures: Bool
    let summary: JackinRefreshSummary?
    let failure: JackinConnectionFailure?

    init(
        hasAccounts: Bool,
        hasUsage: Bool,
        hasFailures: Bool = false,
        summary: JackinRefreshSummary?,
        failure: JackinConnectionFailure?
    ) {
        self.hasAccounts = hasAccounts
        self.hasUsage = hasUsage
        self.hasFailures = hasFailures
        self.summary = summary
        self.failure = failure
    }
}

protocol UsageSource: Sendable {
    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async -> UsageSourceRefresh?
    func cancelRefresh() async
    func latestSnapshots(using connection: ValidatedJackinConnection) async -> [String: ProviderSnapshot]?
    func accounts(using connection: ValidatedJackinConnection) async -> [Account]
    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor]
    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure>
    func snapshot(for account: Account, using connection: ValidatedJackinConnection, force: Bool) async -> Result<ProviderSnapshot, RefreshFailure>
    func spendFirst(using connection: ValidatedJackinConnection) async -> SpendFirst?
    func accountHealth(using connection: ValidatedJackinConnection) async -> [String: AccountHealth]?
}

extension UsageSource {
    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async -> UsageSourceRefresh? {
        _ = connection
        _ = force
        return nil
    }
    func cancelRefresh() async {}
    func latestSnapshots(using _: ValidatedJackinConnection) async -> [String: ProviderSnapshot]? { nil }
    func snapshot(for account: Account, using connection: ValidatedJackinConnection, force: Bool) async -> Result<ProviderSnapshot, RefreshFailure> {
        _ = force
        return await snapshot(for: account, using: connection)
    }
    func spendFirst(using _: ValidatedJackinConnection) async -> SpendFirst? { nil }
    func accountHealth(using _: ValidatedJackinConnection) async -> [String: AccountHealth]? { nil }
}

struct EmptyUsageSource: UsageSource {
    func accounts(using connection: ValidatedJackinConnection) async -> [Account] { [] }
    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor] { [] }
    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure> {
        .failure(RefreshFailure("No usage source is connected."))
    }
}

@MainActor
protocol ProviderRuntime: AnyObject {
    var provider: Provider { get }
    var widgetDescriptors: [WidgetDescriptor] { get }

    func refresh() async -> Result<ProviderSnapshot, RefreshFailure>
    func refresh(force: Bool) async -> Result<ProviderSnapshot, RefreshFailure>
    func accountHealth() async -> AccountHealth?
}

extension ProviderRuntime {
    func refresh(force: Bool) async -> Result<ProviderSnapshot, RefreshFailure> {
        _ = force
        return await refresh()
    }
    func accountHealth() async -> AccountHealth? { nil }
}

@MainActor
final class SourceRuntime: ProviderRuntime {
    let provider: Provider
    let widgetDescriptors: [WidgetDescriptor]
    let account: Account
    private let source: any UsageSource
    private let connection: CurrentJackinConnection
    private var lastHealth: AccountHealth?

    init(account: Account, descriptors: [WidgetDescriptor], source: any UsageSource, connection: @escaping CurrentJackinConnection) {
        self.provider = account.provider
        self.widgetDescriptors = descriptors
        self.account = account
        self.source = source
        self.connection = connection
    }

    func refresh() async -> Result<ProviderSnapshot, RefreshFailure> {
        await refresh(force: false)
    }

    func refresh(force: Bool) async -> Result<ProviderSnapshot, RefreshFailure> {
        switch connection() {
        case .success(let connection):
            let result = await source.snapshot(for: account, using: connection, force: force)
            lastHealth = await source.accountHealth(using: connection)?[account.cardID]
            return result
        case .failure(let failure):
            lastHealth = nil
            return .failure(RefreshFailure(message: failure.message, logMessage: "jackin settings are invalid"))
        }
    }

    func accountHealth() async -> AccountHealth? { lastHealth }
}
