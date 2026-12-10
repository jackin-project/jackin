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
    @ObservationIgnored private var runtimesByID: [String: SourceRuntime] = [:]
    @ObservationIgnored private var syncTail: Task<Void, Never>?

    init(source: any UsageSource = EmptyUsageSource(), defaults: UserDefaults = .standard) {
        self.source = source
        self.defaults = defaults
        let hideFromScreenShare = HideFromScreenShareSetting(defaults: defaults) { AppNotifications.shared.removeDelivered() }
        self.hideFromScreenShare = hideFromScreenShare
        let registry = WidgetRegistry.from([])
        self.layout = LayoutStore(registry: registry, defaults: defaults)
        self.dataStore = WidgetDataStore(
            registry: registry, providers: [], defaults: defaults, concealment: { hideFromScreenShare.concealment }
        )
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
            data: dataStore.concealed.data(for:),
            isOn: { [defaults] in defaults.bool(forKey: $0.settingKey) },
            now: Date(),
            subtitle: { [dataStore] in dataStore.concealed.notificationSubtitle(for: $0) }
        )
        await quotaNotifications.evaluateSpend(
            { [dataStore] in dataStore.concealed.spendFirst }, lead: dataStore.spendLead,
            isOn: defaults.bool(forKey: PaceMilestone.useItOrLoseIt.settingKey), now: Date()
        )
    }

    func syncAccounts() async {
        let previous = syncTail
        let pass = Task { [self] in
            await previous?.value
            await applyAccounts()
        }
        syncTail = pass
        await pass.value
    }

    private func applyAccounts() async {
        let current = await source.accounts()
        var next: [SourceRuntime] = []
        for account in current {
            let descriptors = await source.descriptors(for: account)
            if let existing = runtimesByID[account.cardID],
               existing.account == account, existing.widgetDescriptors.map(\.id) == descriptors.map(\.id) {
                next.append(existing)
            } else {
                next.append(SourceRuntime(account: account, descriptors: descriptors, source: source))
            }
        }
        let previous = dataStore.providersByID
        let unchanged = next.count == previous.count && next.allSatisfy { previous[$0.provider.id] === $0 }
        guard !unchanged || current != accounts else { return }
        accounts = current
        AppLog.conceal(labels: current.map(\.label))
        runtimesByID = Dictionary(uniqueKeysWithValues: next.map { ($0.provider.id, $0) })
        let registry = WidgetRegistry.from(next)
        layout.apply(registry: registry)
        if let id = popover.customizeProviderID, registry.provider(id: id) == nil {
            popover.customizeProviderID = nil
        }
        dataStore.apply(providers: next, registry: registry)
        for runtime in next where previous[runtime.provider.id] !== runtime {
            Task { await dataStore.refresh(providerID: runtime.provider.id, force: true) }
        }
    }
}
