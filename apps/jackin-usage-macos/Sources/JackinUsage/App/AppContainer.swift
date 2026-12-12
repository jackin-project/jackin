// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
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
    @ObservationIgnored private let now: () -> Date
    @ObservationIgnored private let sleep: @Sendable (Duration) async throws -> Void
    @ObservationIgnored private let quotaNotifications = QuotaNotificationEvaluator()
    @ObservationIgnored private var runtimesByID: [String: SourceRuntime] = [:]
    @ObservationIgnored private var syncTail: Task<Void, Never>?

    init(
        source: any UsageSource = EmptyUsageSource(),
        scripts: any TerminalScriptProviding = NoTerminalScripts(),
        detailsSource: any AccountDetailsProviding = NoAccountDetails(),
        connection: any JackinConnectionProviding = NoJackinConnection(),
        defaults: UserDefaults = .standard,
        pasteboard: NSPasteboard = .general,
        now: @escaping () -> Date = Date.init,
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) {
        self.source = source
        self.defaults = defaults
        self.now = now
        self.sleep = sleep
        let status = JackinConnectionStatus(provider: connection)
        self.connection = status
        let jackin = JackinSettings(defaults: defaults)
        self.jackin = jackin
        let current: CurrentJackinConnection = { jackin.validated }
        self.details = AccountDetailsStore(source: detailsSource, connection: current, now: now)
        let hideFromScreenShare = HideFromScreenShareSetting(defaults: defaults) { AppNotifications.shared.removeDelivered() }
        self.hideFromScreenShare = hideFromScreenShare
        let registry = WidgetRegistry.from([])
        self.layout = LayoutStore(registry: registry, defaults: defaults)
        self.dataStore = WidgetDataStore(
            registry: registry,
            providers: [],
            defaults: defaults,
            now: now,
            concealment: { hideFromScreenShare.concealment },
            refreshInterval: { jackin.refreshInterval.interval }
        )
        let runner = TerminalActionRunner.live(scripts: scripts, connection: current, accountID: { _ in nil }, pasteboard: pasteboard)
        self.terminalRunner = runner
        popover.terminalRunner = runner
        runner.accountID = { [weak self] cardID in self?.account(cardID: cardID)?.id }
        runner.didOpen = { [weak self] action in
            guard let self, let cardID = action.providerID, let account = self.account(cardID: cardID) else { return }
            self.details.invalidate(account.id)
        }
        jackin.didCommit = { [weak self, status] settings in
            Task {
                await status.refresh(with: settings)
                await self?.syncAccounts()
            }
        }
        jackin.didChangeRefreshInterval = { [weak self] _ in
            guard let self, self.refreshTask != nil else { return }
            self.startRefreshLoop(waitFirst: true)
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
        if case .success(let validated) = jackin.validated {
            await source.beginRefresh(using: validated, force: true)
        }
        await syncAccounts(refreshAdded: false)
        await dataStore.refreshAll(force: true)
    }

    func startRefreshing() {
        guard refreshTask == nil else { return }
        startRefreshLoop(waitFirst: false)
    }

    private func startRefreshLoop(waitFirst: Bool) {
        refreshTask?.cancel()
        refreshTask = Task { [weak self, sleep] in
            var shouldWaitFirst = waitFirst
            while !Task.isCancelled {
                if shouldWaitFirst {
                    shouldWaitFirst = false
                    let delay = self?.nextWaitDuration()
                    guard self != nil, !Task.isCancelled else { return }
                    if let delay {
                        try? await sleep(delay)
                        continue
                    }
                }
                await self?.refreshPass()
                guard let interval = self?.jackin.refreshInterval.interval, !Task.isCancelled else { return }
                try? await sleep(.seconds(interval))
            }
        }
    }

    private func nextWaitDuration() -> Duration? {
        let interval = jackin.refreshInterval.interval
        guard let lastRefreshAt = dataStore.lastRefreshAt else { return .seconds(interval) }
        let remaining = lastRefreshAt.addingTimeInterval(interval).timeIntervalSince(now())
        return remaining > 0 ? .seconds(remaining) : nil
    }

    private func refreshPass() async {
        await connection.refresh(with: jackin.connection)
        if case .success(let validated) = jackin.validated {
            await source.beginRefresh(using: validated, force: false)
        }
        await syncAccounts(refreshAdded: false)
        await dataStore.refreshAll()
        await quotaNotifications.evaluate(
            layout.visibleDescriptors,
            data: dataStore.concealed.data(for:),
            isOn: { [defaults] in defaults.bool(forKey: $0.settingKey) },
            now: now(),
            subtitle: { [dataStore] in dataStore.concealed.notificationSubtitle(for: $0) }
        )
        await quotaNotifications.evaluateSpend(
            { [dataStore] in dataStore.concealed.spendFirst }, lead: dataStore.spendLead,
            isOn: defaults.bool(forKey: PaceMilestone.useItOrLoseIt.settingKey), now: now()
        )
    }

    func syncAccounts(refreshAdded: Bool = true) async {
        let previous = syncTail
        let pass = Task { [self] in
            await previous?.value
            await applyAccounts(refreshAdded: refreshAdded)
        }
        syncTail = pass
        await pass.value
    }

    private func applyAccounts(refreshAdded: Bool) async {
        guard case .success(let validated) = jackin.validated else { return }
        let current = await source.accounts(using: validated)
        let spendFirst = await source.spendFirst(using: validated)
        let health = await source.accountHealth(using: validated)
        var next: [SourceRuntime] = []
        for account in current {
            let descriptors = await source.descriptors(for: account, using: validated)
            if let existing = runtimesByID[account.cardID],
               existing.account == account, existing.widgetDescriptors.map(\.id) == descriptors.map(\.id) {
                next.append(existing)
            } else {
                next.append(SourceRuntime(account: account, descriptors: descriptors, source: source) { [jackin] in jackin.validated })
            }
        }
        let previous = dataStore.providersByID
        let unchanged = next.count == previous.count && next.allSatisfy { previous[$0.provider.id] === $0 }
        guard !unchanged || current != accounts else {
            dataStore.spendFirst = spendFirst ?? .empty
            if let health { dataStore.accountHealth = health }
            return
        }
        applyState(
            accounts: current,
            registry: WidgetRegistry.from(next),
            providers: next,
            spendFirst: spendFirst ?? .empty,
            health: health
        )
        if refreshAdded {
            let addedIDs = next.filter { previous[$0.provider.id] !== $0 }.map(\.provider.id)
            if !addedIDs.isEmpty {
                Task { await dataStore.refresh(providerIDs: addedIDs, force: true) }
            }
        }
    }

    func applyOverview(_ mapped: JackinMappedOverview) {
        let providers = mapped.accounts.map { account in
            SourceRuntime(account: account, descriptors: mapped.descriptors(for: account), source: source) { [jackin] in
                jackin.validated
            }
        }
        applyState(
            accounts: mapped.accounts,
            registry: WidgetRegistry.from(providers),
            providers: providers,
            spendFirst: mapped.spendFirst,
            health: mapped.healthByCardID
        )
        dataStore.snapshots = mapped.snapshotsByCardID.compactMapValues { result in
            if case .success(let snapshot) = result { snapshot } else { nil }
        }
    }

    private func applyState(
        accounts current: [Account],
        registry: WidgetRegistry,
        providers: [SourceRuntime],
        spendFirst: SpendFirst,
        health: [String: AccountHealth]?
    ) {
        accounts = current
        AppLog.conceal(labels: current.map(\.label))
        details.prune(keeping: Set(current.map(\.id)))
        runtimesByID = Dictionary(uniqueKeysWithValues: providers.map { ($0.provider.id, $0) })
        layout.apply(registry: registry)
        if let id = popover.customizeProviderID, registry.provider(id: id) == nil {
            popover.customizeProviderID = nil
        }
        dataStore.apply(providers: providers, registry: registry)
        dataStore.spendFirst = spendFirst
        if let health { dataStore.accountHealth = health }
    }
}
