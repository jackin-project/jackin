// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

protocol UsageSource: Sendable {
    func accounts() async -> [Account]
    func descriptors(for account: Account) async -> [WidgetDescriptor]
    func snapshot(for account: Account) async -> Result<ProviderSnapshot, RefreshFailure>
}

struct EmptyUsageSource: UsageSource {
    func accounts() async -> [Account] { [] }
    func descriptors(for account: Account) async -> [WidgetDescriptor] { [] }
    func snapshot(for account: Account) async -> Result<ProviderSnapshot, RefreshFailure> {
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
    private let account: Account
    private let source: any UsageSource

    init(account: Account, descriptors: [WidgetDescriptor], source: any UsageSource) {
        self.provider = account.provider
        self.widgetDescriptors = descriptors
        self.account = account
        self.source = source
    }

    func refresh() async -> Result<ProviderSnapshot, RefreshFailure> {
        await source.snapshot(for: account)
    }
}
