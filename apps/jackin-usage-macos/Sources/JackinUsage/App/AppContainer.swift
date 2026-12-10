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
    let details: AccountDetailsStore
    let terminalRunner: TerminalActionRunner
    let hideFromScreenShare: HideFromScreenShareSetting
    let jackin: JackinSettings
    let connection: JackinConnectionStatus
    private(set) var accounts: [Account] = []
    private(set) var isRefreshingNow = false
    @ObservationIgnored private let source: any UsageSource
    @ObservationIgnored private var refreshTask: Task<Void, Never>?

    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let quotaNotifications = QuotaNotificationEvaluator()
    @ObservationIgnored private var runtimesByID: [String: SourceRuntime] = [:]
    @ObservationIgnored private var syncTail: Task<Void, Never>?

    init(
        source: any UsageSource = EmptyUsageSource(),
        scripts: any TerminalScriptProviding = NoTerminalScripts(),
        detailsSource: any AccountDetailsProviding = NoAccountDetails(),
        connection: any JackinConnectionProviding = NoJackinConnection(),
        defaults: UserDefaults = .standard
    ) {
        self.source = source
        self.defaults = defaults
        self.details = AccountDetailsStore(source: detailsSource)
        self.hideFromScreenShare = HideFromScreenShareSetting(defaults: defaults)
        self.jackin = JackinSettings(defaults: defaults)
        self.connection = JackinConnectionStatus(provider: connection)
        let registry = WidgetRegistry.from([])
        self.layout = LayoutStore(registry: registry, defaults: defaults)
        self.dataStore = WidgetDataStore(registry: registry, providers: [], defaults: defaults)
        let runner = TerminalActionRunner.live(scripts: scripts, accountID: { _ in nil })
        self.terminalRunner = runner
        popover.terminalRunner = runner
        runner.accountID = { [weak self] cardID in self?.account(cardID: cardID)?.id }
        runner.didOpen = { [weak self] action in
            guard let self, let cardID = action.providerID, let account = self.account(cardID: cardID) else { return }
            self.details.invalidate(account.id)
        }
    }

    func account(cardID: String) -> Account? {
        accounts.first { $0.cardID == cardID }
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
        await connection.refresh(with: jackin.connection)
        let concealment = hideFromScreenShare.concealment
        let scrubber = self.scrubber(under: concealment)
        await syncAccounts()
        await dataStore.refreshAll()
        await quotaNotifications.evaluate(
            layout.visibleDescriptors,
            data: dataStore.data(for:),
            isOn: { [defaults] in defaults.bool(forKey: $0.settingKey) },
            now: Date(),
            providerName: { [layout, concealment] id in layout.provider(id: id)?.accessibleName(under: concealment) ?? id },
            scrubber: scrubber
        )
        await quotaNotifications.evaluateSpend(
            dataStore.spendFirst, lead: dataStore.spendLead,
            isOn: defaults.bool(forKey: PaceMilestone.useItOrLoseIt.settingKey), now: Date(),
            scrubber: scrubber
        )
    }

    /// Prose that may name an account reads through this: every label the app knows, under `concealment`.
    func scrubber(under concealment: AccountConcealment) -> AccountScrubber {
        concealment.scrubber(labels: accounts.compactMap(\.label))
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
        details.prune(keeping: Set(current.map(\.id)))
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
