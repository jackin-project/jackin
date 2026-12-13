// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import Foundation
import Observation

@MainActor
@Observable
final class AppContainer {
    static let readUsageInterval: TimeInterval = 60
    static let connectionRetryInterval: TimeInterval = 30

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
    private(set) var connectionState: JackinConnectionState = .locating
    var scheduledRefreshAt: Date? { nextRefreshAt }
    @ObservationIgnored private let source: any UsageSource
    @ObservationIgnored private var schedulerTask: Task<Void, Never>?
    @ObservationIgnored private var activeRefreshTask: Task<Void, Never>?
    @ObservationIgnored private var readUsageTail: Task<Bool, Never>?
    @ObservationIgnored private var nextReadAt: Date?
    @ObservationIgnored private var nextRefreshAt: Date?
    @ObservationIgnored private var nextRetryAt: Date?
    @ObservationIgnored private var activeSchedulerTaskID: UUID?
    @ObservationIgnored private var sleepingSchedulerTaskID: UUID?
    @ObservationIgnored private var connectionGeneration: UInt64 = 0
    @ObservationIgnored private var isObservingWakeAndActive = false

    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let now: () -> Date
    @ObservationIgnored private let sleep: @Sendable (Duration) async throws -> Void
    @ObservationIgnored private let workspaceNotifications: NotificationCenter
    @ObservationIgnored private let applicationNotifications: NotificationCenter
    @ObservationIgnored private let observers = NotificationObservers()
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
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) },
        workspaceNotifications: NotificationCenter = NSWorkspace.shared.notificationCenter,
        applicationNotifications: NotificationCenter = .default
    ) {
        self.source = source
        self.defaults = defaults
        self.now = now
        self.sleep = sleep
        self.workspaceNotifications = workspaceNotifications
        self.applicationNotifications = applicationNotifications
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
        jackin.didCommit = { [weak self] settings in
            guard let self else { return }
            self.connectionGeneration &+= 1
            let generation = self.connectionGeneration
            self.cancelActiveRefresh()
            Task { @MainActor [weak self] in
                await self?.connectionSettingsDidChange(settings, generation: generation)
            }
        }
        jackin.didChangeRefreshInterval = { [weak self] _ in
            guard let self, self.schedulerTask != nil else { return }
            self.startScheduler(waitFirst: true, refreshDeadlineMode: .fromLastRefresh)
        }
        let sleepToken = workspaceNotifications.addObserver(
            forName: NSWorkspace.willSleepNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.cancelActiveRefresh()
            }
        }
        observers.add(center: workspaceNotifications, token: sleepToken)
    }

    func account(cardID: String) -> Account? {
        accounts.first { $0.cardID == cardID }
    }

    deinit {
        schedulerTask?.cancel()
        activeRefreshTask?.cancel()
    }

    func refreshNow() async {
        let completed = await runActiveRefresh(mode: .manual, showsUpToDateNotice: true)
        if completed, schedulerTask != nil {
            startScheduler(waitFirst: true, refreshDeadlineMode: .fromNow, resetReadDeadline: true)
        }
    }

    func refreshAccount(cardID: String) async {
        guard let account = account(cardID: cardID),
              case .success(let validated) = jackin.validated else {
            await runScopedRefresh(providerIDs: [cardID]) { [self] in
                await dataStore.refresh(providerID: cardID, force: true)
            }
            return
        }
        await runScopedRefresh(providerIDs: [cardID]) { [self] in
            await performScopedRefresh(mode: .account(account.id), providerIDs: [cardID], validated: validated)
        }
    }

    func refreshProvider(slug: String) async {
        let matchingIDs = accounts.filter { $0.rawProviderSlug == slug }.map(\.cardID)
        guard case .success(let validated) = jackin.validated else {
            await runScopedRefresh(providerIDs: matchingIDs) { [self] in
                await dataStore.refresh(providerIDs: matchingIDs, force: true)
            }
            return
        }
        await runScopedRefresh(providerIDs: matchingIDs) { [self] in
            await performScopedRefresh(mode: .provider(slug), providerIDs: matchingIDs, validated: validated)
        }
    }

    func readUsageNow() async {
        guard !isRefreshingNow else { return }
        let previous = readUsageTail
        let pass = Task { @MainActor [self] () -> Bool in
            _ = await previous?.value
            guard !isRefreshingNow else { return false }
            return await readUsagePass()
        }
        readUsageTail = pass
        let didRead = await pass.value
        guard didRead, !isRefreshingNow, schedulerTask != nil else { return }
        let current = now()
        nextReadAt = current.addingTimeInterval(Self.readUsageInterval)
        nextRetryAt = needsConnectionRetry ? current.addingTimeInterval(Self.connectionRetryInterval) : nil
        if sleepingSchedulerTaskID != nil, sleepingSchedulerTaskID == activeSchedulerTaskID {
            startScheduler(waitFirst: true, refreshDeadlineMode: .preserveExisting, resetReadDeadline: true)
        }
    }

    func cancelActiveRefresh() {
        activeRefreshTask?.cancel()
        Task { [source] in
            await source.cancelRefresh()
        }
    }

    func startRefreshing() {
        guard schedulerTask == nil else { return }
        registerWakeAndActiveObservers()
        startScheduler(waitFirst: false)
    }

    private func registerWakeAndActiveObservers() {
        guard !isObservingWakeAndActive else { return }
        isObservingWakeAndActive = true
        let wakeToken = workspaceNotifications.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                await self?.readUsageNow()
            }
        }
        observers.add(center: workspaceNotifications, token: wakeToken)
        let activeToken = applicationNotifications.addObserver(
            forName: NSApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                await self?.readUsageNow()
            }
        }
        observers.add(center: applicationNotifications, token: activeToken)
    }

    private enum RefreshDeadlineMode {
        case fromLastRefresh
        case fromNow
        case preserveExisting
    }

    private func startScheduler(
        waitFirst: Bool,
        refreshDeadlineMode: RefreshDeadlineMode = .fromLastRefresh,
        resetReadDeadline: Bool = false
    ) {
        schedulerTask?.cancel()
        sleepingSchedulerTaskID = nil
        let taskID = UUID()
        activeSchedulerTaskID = taskID
        let current = now()
        var needsInitialRead = false
        if waitFirst {
            let interval = jackin.refreshInterval.interval
            switch refreshDeadlineMode {
            case .fromLastRefresh:
                let base = dataStore.lastRefreshAt ?? current
                let candidate = base.addingTimeInterval(interval)
                nextRefreshAt = (needsConnectionRetry || isSchemaMismatch)
                    ? max(candidate, current.addingTimeInterval(interval))
                    : candidate
            case .fromNow:
                nextRefreshAt = current.addingTimeInterval(interval)
            case .preserveExisting:
                if nextRefreshAt == nil {
                    nextRefreshAt = (dataStore.lastRefreshAt ?? current).addingTimeInterval(interval)
                }
            }
            if resetReadDeadline || (nextReadAt.map { $0 <= current } ?? true) {
                nextReadAt = current.addingTimeInterval(Self.readUsageInterval)
            }
            if needsConnectionRetry {
                if resetReadDeadline || (nextRetryAt.map { $0 <= current } ?? true) {
                    nextRetryAt = current.addingTimeInterval(Self.connectionRetryInterval)
                }
            } else {
                nextRetryAt = nil
            }
        } else {
            nextRefreshAt = current
            nextReadAt = current
            nextRetryAt = nil
            needsInitialRead = true
        }
        schedulerTask = Task { @MainActor [weak self, sleep, needsInitialRead, taskID] in
            var initialReadPending = needsInitialRead
            while !Task.isCancelled {
                guard let step = await self?.runSchedulerStep(
                    taskID: taskID,
                    initialReadPending: initialReadPending
                ) else {
                    return
                }
                initialReadPending = step.initialReadPending
                guard !Task.isCancelled else { return }
                do {
                    try await sleep(.seconds(step.delay))
                } catch {
                    self?.clearSleepingSchedulerTask(taskID)
                    return
                }
                self?.clearSleepingSchedulerTask(taskID)
            }
        }
    }

    private func runSchedulerStep(
        taskID: UUID,
        initialReadPending: Bool
    ) async -> (delay: TimeInterval, initialReadPending: Bool)? {
        let generation = connectionGeneration
        var pending = initialReadPending
        while !Task.isCancelled {
            if pending {
                pending = false
                let didRead = await readUsagePass()
                guard didRead, !Task.isCancelled, generation == connectionGeneration else { return nil }
                let after = now()
                let interval = jackin.refreshInterval.interval
                if needsConnectionRetry || isSchemaMismatch {
                    nextRefreshAt = after.addingTimeInterval(interval)
                    nextReadAt = after.addingTimeInterval(Self.readUsageInterval)
                    nextRetryAt = needsConnectionRetry ? after.addingTimeInterval(Self.connectionRetryInterval) : nil
                    continue
                }
                if let deferredRefresh = deferredLaunchRefreshDate(now: after, interval: interval) {
                    nextRefreshAt = deferredRefresh
                    nextReadAt = after.addingTimeInterval(Self.readUsageInterval)
                    nextRetryAt = nil
                    continue
                }
            }
            let tick = now()
            if let refreshAt = nextRefreshAt, refreshAt <= tick {
                await refreshPass()
                guard !Task.isCancelled, generation == connectionGeneration else { return nil }
                let after = now()
                nextRefreshAt = after.addingTimeInterval(jackin.refreshInterval.interval)
                nextReadAt = after.addingTimeInterval(Self.readUsageInterval)
                nextRetryAt = needsConnectionRetry ? after.addingTimeInterval(Self.connectionRetryInterval) : nil
                continue
            }
            if let retryAt = nextRetryAt, retryAt <= tick {
                let didRead = await readUsagePass()
                guard didRead, !Task.isCancelled, generation == connectionGeneration else { return nil }
                let after = now()
                nextRetryAt = needsConnectionRetry ? after.addingTimeInterval(Self.connectionRetryInterval) : nil
                nextReadAt = after.addingTimeInterval(Self.readUsageInterval)
                continue
            }
            if let readAt = nextReadAt, readAt <= tick {
                let didRead = await readUsagePass()
                guard didRead, !Task.isCancelled, generation == connectionGeneration else { return nil }
                let after = now()
                nextReadAt = after.addingTimeInterval(Self.readUsageInterval)
                nextRetryAt = needsConnectionRetry ? (nextRetryAt ?? after.addingTimeInterval(Self.connectionRetryInterval)) : nil
                continue
            }
            let candidates = [nextRefreshAt, nextReadAt, nextRetryAt].compactMap { $0 }
            guard let earliest = candidates.min() else { return nil }
            sleepingSchedulerTaskID = taskID
            return (delay: max(0, earliest.timeIntervalSince(tick)), initialReadPending: pending)
        }
        return nil
    }

    private func clearSleepingSchedulerTask(_ taskID: UUID) {
        if sleepingSchedulerTaskID == taskID {
            sleepingSchedulerTaskID = nil
        }
    }

    private var needsConnectionRetry: Bool {
        switch connectionState {
        case .notInstalled, .failing:
            return true
        case .locating, .ready, .schemaMismatch, .noUsageYet:
            return false
        }
    }

    private var isSchemaMismatch: Bool {
        if case .schemaMismatch = connectionState { return true }
        return false
    }

    private func deferredLaunchRefreshDate(now: Date, interval: TimeInterval) -> Date? {
        let polledIDs = accounts.compactMap { account -> String? in
            guard dataStore.accountHealth[account.cardID]?.acquisition == .polledApi else { return nil }
            return account.cardID
        }
        guard !polledIDs.isEmpty else { return nil }
        var oldestFetchedAt: Date?
        for cardID in polledIDs {
            guard let snapshot = dataStore.snapshots[cardID] else { return nil }
            let age = now.timeIntervalSince(snapshot.refreshedAt)
            guard age >= 0, age < interval else { return nil }
            if let currentOldest = oldestFetchedAt {
                if snapshot.refreshedAt < currentOldest {
                    oldestFetchedAt = snapshot.refreshedAt
                }
            } else {
                oldestFetchedAt = snapshot.refreshedAt
            }
        }
        return oldestFetchedAt?.addingTimeInterval(interval)
    }

    private func refreshPass() async {
        _ = await runActiveRefresh(mode: .scheduled, showsUpToDateNotice: false)
    }

    @discardableResult
    private func runActiveRefresh(mode: UsageRefreshMode, showsUpToDateNotice: Bool) async -> Bool {
        guard !isRefreshingNow else { return false }
        isRefreshingNow = true
        let task = Task { @MainActor [self] in
            let summary = await performActiveRefresh(mode: mode)
            if showsUpToDateNotice, !Task.isCancelled, let summary, summary.isAlreadyUpToDate {
                popover.shareNotice.clear()
                popover.upToDateNotice.present()
            }
        }
        activeRefreshTask = task
        await task.value
        let wasCancelled = task.isCancelled
        if activeRefreshTask == task {
            activeRefreshTask = nil
        }
        isRefreshingNow = false
        return !wasCancelled
    }

    private func performActiveRefresh(mode: UsageRefreshMode) async -> JackinRefreshSummary? {
        let generation = connectionGeneration
        await connection.refresh(with: jackin.connection)
        guard !Task.isCancelled, generation == connectionGeneration else { return nil }
        var outcome: UsageSourceRefresh?
        if case .success(let validated) = jackin.validated {
            outcome = await source.beginRefresh(using: validated, mode: mode)
        }
        guard !Task.isCancelled, generation == connectionGeneration else { return nil }
        await syncAccounts(refreshAdded: false)
        guard !Task.isCancelled, generation == connectionGeneration else { return nil }
        await dataStore.refreshAll(force: true)
        guard !Task.isCancelled, generation == connectionGeneration else { return nil }
        updateConnectionState(from: outcome)
        await evaluateNotifications()
        return outcome?.summary
    }

    private func runScopedRefresh(
        providerIDs: [String],
        operation: @escaping @MainActor () async -> Void
    ) async {
        guard !isRefreshingNow else { return }
        isRefreshingNow = true
        let scopedIDs = Set(providerIDs)
        dataStore.setScopedRefreshing(scopedIDs, active: true)
        let task = Task { @MainActor in
            await operation()
        }
        activeRefreshTask = task
        await task.value
        let wasCancelled = task.isCancelled
        if activeRefreshTask == task {
            activeRefreshTask = nil
        }
        dataStore.setScopedRefreshing(scopedIDs, active: false)
        isRefreshingNow = false
        if !wasCancelled, schedulerTask != nil {
            startScheduler(waitFirst: true, refreshDeadlineMode: .fromNow, resetReadDeadline: true)
        }
    }

    private func performScopedRefresh(
        mode: UsageRefreshMode,
        providerIDs: [String],
        validated: ValidatedJackinConnection
    ) async {
        let generation = connectionGeneration
        await connection.refresh(with: jackin.connection)
        guard !Task.isCancelled, generation == connectionGeneration else { return }
        let outcome = await source.beginRefresh(using: validated, mode: mode)
        guard !Task.isCancelled, generation == connectionGeneration else { return }
        if let outcome {
            await syncAccounts(refreshAdded: false)
            guard !Task.isCancelled, generation == connectionGeneration else { return }
            if outcome.failure == nil {
                let snapshots = await source.latestSnapshots(using: validated)
                guard !Task.isCancelled, generation == connectionGeneration else { return }
                if let snapshots {
                    dataStore.mergeSnapshots(snapshots)
                }
                dataStore.clearFailures(for: providerIDs)
                dataStore.lastRefreshAt = now()
            }
            updateConnectionState(from: outcome)
            await evaluateNotifications()
        } else {
            await dataStore.refresh(providerIDs: providerIDs, force: true)
        }
    }

    @discardableResult
    private func readUsagePass() async -> Bool {
        let generation = connectionGeneration
        await connection.refresh(with: jackin.connection)
        guard !Task.isCancelled, generation == connectionGeneration else { return false }
        var outcome: UsageSourceRefresh?
        if case .success(let validated) = jackin.validated {
            outcome = await source.beginRefresh(using: validated, mode: .readCached)
            guard !Task.isCancelled, generation == connectionGeneration else { return false }
            await syncAccounts(refreshAdded: false)
            guard !Task.isCancelled, generation == connectionGeneration else { return false }
            if outcome?.failure == nil {
                let snapshots = await source.latestSnapshots(using: validated)
                guard !Task.isCancelled, generation == connectionGeneration else { return false }
                if let snapshots {
                    dataStore.mergeSnapshots(snapshots)
                }
            }
        }
        updateConnectionState(from: outcome)
        return true
    }

    private func connectionSettingsDidChange(_ settings: JackinConnectionSettings, generation: UInt64) async {
        guard generation == connectionGeneration else { return }
        await connection.refresh(with: settings)
        guard generation == connectionGeneration else { return }
        var outcome: UsageSourceRefresh?
        if case .success(let validated) = jackin.validated {
            outcome = await source.beginRefresh(using: validated, mode: .readCached)
            guard generation == connectionGeneration else { return }
            await syncAccounts(refreshAdded: false)
            guard generation == connectionGeneration else { return }
            if outcome?.failure == nil {
                let snapshots = await source.latestSnapshots(using: validated)
                guard generation == connectionGeneration else { return }
                if let snapshots {
                    dataStore.mergeSnapshots(snapshots)
                }
            }
        } else {
            await syncAccounts(refreshAdded: false)
            guard generation == connectionGeneration else { return }
        }
        updateConnectionState(from: outcome)
        if schedulerTask != nil {
            startScheduler(waitFirst: true, refreshDeadlineMode: .fromLastRefresh, resetReadDeadline: true)
        }
    }

    var hasAccountProblems: Bool {
        let currentNow = now()
        return accounts.contains { dataStore.hasAccountProblem(for: $0.cardID, now: currentNow) }
    }

    private func updateConnectionState(from outcome: UsageSourceRefresh?) {
        if case .failure(let failure) = jackin.validated {
            connectionState = state(for: failure)
            return
        }
        if let outcome {
            if let failure = outcome.failure {
                connectionState = state(for: failure)
                return
            }
            connectionState = (outcome.hasAccounts && !outcome.hasUsage && !outcome.hasFailures && !hasAccountProblems) ? .noUsageYet : .ready
            return
        }
        if !accounts.isEmpty {
            connectionState = .ready
            return
        }
        switch connection.detection {
        case .unknown:
            connectionState = .locating
        case .found:
            connectionState = .ready
        case .notFound:
            connectionState = .notInstalled
        case .settingsInvalid(let message):
            connectionState = .failing(message: message)
        }
    }

    private func state(for failure: JackinConnectionFailure) -> JackinConnectionState {
        switch failure.kind {
        case .notInstalled:
            return .notInstalled
        case .schemaMismatch(let found, let expected):
            return .schemaMismatch(found: found, expected: expected)
        case .settingsInvalid, .other:
            return .failing(message: failure.message)
        }
    }

    private func evaluateNotifications() async {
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
            _ = await previous?.value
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

private final class NotificationObservers: @unchecked Sendable {
    private var entries: [(center: NotificationCenter, token: NSObjectProtocol)] = []

    func add(center: NotificationCenter, token: NSObjectProtocol) {
        entries.append((center, token))
    }

    deinit {
        for entry in entries {
            entry.center.removeObserver(entry.token)
        }
    }
}
