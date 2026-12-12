// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

protocol UsageSource: Sendable {
    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async
    func accounts(using connection: ValidatedJackinConnection) async -> [Account]
    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor]
    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure>
    func spendFirst(using connection: ValidatedJackinConnection) async -> SpendFirst?
    func accountHealth(using connection: ValidatedJackinConnection) async -> [String: AccountHealth]?
}

extension UsageSource {
    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async {
        _ = connection
        _ = force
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
}

@MainActor
final class SourceRuntime: ProviderRuntime {
    let provider: Provider
    let widgetDescriptors: [WidgetDescriptor]
    let account: Account
    private let source: any UsageSource
    private let connection: CurrentJackinConnection

    init(account: Account, descriptors: [WidgetDescriptor], source: any UsageSource, connection: @escaping CurrentJackinConnection) {
        self.provider = account.provider
        self.widgetDescriptors = descriptors
        self.account = account
        self.source = source
        self.connection = connection
    }

    func refresh() async -> Result<ProviderSnapshot, RefreshFailure> {
        switch connection() {
        case .success(let connection):
            await source.snapshot(for: account, using: connection)
        case .failure(let failure):
            .failure(RefreshFailure(message: failure.message, logMessage: "jackin settings are invalid"))
        }
    }
}
