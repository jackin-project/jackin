// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation
import Observation

@MainActor
@Observable
final class AppContainer {
    let layout: LayoutStore
    let dataStore: WidgetDataStore
    let popover = PopoverState()
    let hideFromScreenShare: HideFromScreenShareSetting
    private(set) var accounts: [Account] = []
    private(set) var isRefreshingNow = false
    @ObservationIgnored private let source: any UsageSource
    @ObservationIgnored private var refreshTask: Task<Void, Never>?

    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let quotaNotifications = QuotaNotificationEvaluator()
    @ObservationIgnored private var runtimeSignature: [String] = []

    init(source: any UsageSource = EmptyUsageSource(), defaults: UserDefaults = .standard) {
        self.source = source
        self.defaults = defaults
        self.hideFromScreenShare = HideFromScreenShareSetting(defaults: defaults)
        let registry = WidgetRegistry.from([])
        self.layout = LayoutStore(registry: registry, defaults: defaults)
        self.dataStore = WidgetDataStore(registry: registry, providers: [], defaults: defaults)
    }

    deinit {
        refreshTask?.cancel()
    }

    func refreshNow() async {
        guard !isRefreshingNow else { return }
        isRefreshingNow = true
        defer { isRefreshingNow = false }
        await syncAccounts()
        await dataStore.refreshAll(force: true)
    }

    func startRefreshing() {
        guard refreshTask == nil else { return }
        refreshTask = Task { [weak self] in
            while !Task.isCancelled {
                await self?.refreshPass()
                guard self != nil else { return }
                try? await Task.sleep(for: .seconds(RefreshSetting.interval))
            }
        }
    }

    private func refreshPass() async {
        await syncAccounts()
        await dataStore.refreshAll()
        await quotaNotifications.evaluate(
            layout.visibleDescriptors,
            data: dataStore.data(for:),
            isOn: { [defaults] in defaults.bool(forKey: $0.settingKey) },
            now: Date(),
            providerName: { [layout] id in layout.provider(id: id)?.fullName ?? id }
        )
    }

    func syncAccounts() async {
        let current = await source.accounts()
        var runtimes: [SourceRuntime] = []
        for account in current {
            let descriptors = await source.descriptors(for: account)
            runtimes.append(SourceRuntime(account: account, descriptors: descriptors, source: source))
        }
        let signature = runtimes.flatMap { runtime in
            [runtime.provider.id] + runtime.widgetDescriptors.map(\.id)
        }
        guard signature != runtimeSignature else { return }
        runtimeSignature = signature
        accounts = current
        let previous = dataStore.providersByID
        let registry = WidgetRegistry.from(runtimes)
        layout.apply(registry: registry)
        if let id = popover.customizeProviderID, registry.provider(id: id) == nil {
            popover.customizeProviderID = nil
        }
        dataStore.apply(providers: runtimes, registry: registry)
        for runtime in runtimes where previous[runtime.provider.id] == nil {
            Task { await dataStore.refresh(providerID: runtime.provider.id, force: true) }
        }
    }
}
