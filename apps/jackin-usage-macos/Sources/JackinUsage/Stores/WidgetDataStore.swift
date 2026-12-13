// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation
import Observation

@MainActor
@Observable
final class WidgetDataStore {
    @ObservationIgnored private var registry: WidgetRegistry
    @ObservationIgnored private(set) var providersByID: [String: ProviderRuntime]
    private let cache: ProviderSnapshotCache
    private let defaults: UserDefaults
    private let now: () -> Date
    @ObservationIgnored private let currentConcealment: @MainActor () -> AccountConcealment
    @ObservationIgnored private let refreshInterval: @MainActor () -> TimeInterval

    private static let meterStyleKey = "meterStyle"
    private static let resetDisplayModeKey = "resetDisplayMode"
    private static let priorityWarningKey = "priorityWarning"
    private static let priorityCriticalKey = "priorityCritical"
    private static let priorityBurningFastKey = "priorityBurningFast"
    private static let paceMarksKey = "paceMarks"
    static let spendLeadHoursKey = "jackinusage.alerts.spendLeadHours"
    static let defaultSpendLeadHours = 24
    static let spendLeadOptions = [6, 12, 24, 48, 72]

    var snapshots: [String: ProviderSnapshot] = [:] {
        didSet { latchBurningFast() }
    }
    private var inFlight: [String: Task<Result<ProviderSnapshot, RefreshFailure>, Never>] = [:]
    private var scopedInFlight: Set<String> = []
    var refreshingProviderIDs: Set<String> { Set(inFlight.keys).union(scopedInFlight) }
    var lastRefreshAt: Date?
    var spendFirst = SpendFirst.empty
    var accountHealth: [String: AccountHealth] = [:] {
        didSet { trackBrowserSkips() }
    }
    @ObservationIgnored private var browserSkipSince: [String: Date] = [:]

    private var failures: [String: RefreshFailure] = [:]

    var meterStyle: WidgetDisplayMode {
        didSet { defaults.set(meterStyle.rawValue, forKey: Self.meterStyleKey) }
    }

    var resetDisplayMode: ResetDisplayMode {
        didSet { defaults.set(resetDisplayMode.rawValue, forKey: Self.resetDisplayModeKey) }
    }

    var priorityLimits: PriorityLimits {
        didSet {
            defaults.set(priorityLimits.warning, forKey: Self.priorityWarningKey)
            defaults.set(priorityLimits.critical, forKey: Self.priorityCriticalKey)
        }
    }

    var showsBurningFast: Bool {
        didSet { defaults.set(showsBurningFast, forKey: Self.priorityBurningFastKey) }
    }

    var spendLeadHours: Int {
        didSet { defaults.set(spendLeadHours, forKey: Self.spendLeadHoursKey) }
    }

    var spendLead: TimeInterval { TimeInterval(spendLeadHours) * 3600 }

    var showsPaceMarks: Bool {
        didSet { defaults.set(showsPaceMarks, forKey: Self.paceMarksKey) }
    }

    private(set) var burningFastWindows: [String: Date] = [:]

    var burningFast: BurningFast? {
        showsBurningFast ? BurningFast(latched: burningFastWindows) : nil
    }

    init(
        registry: WidgetRegistry,
        providers: [ProviderRuntime],
        defaults: UserDefaults,
        now: @escaping () -> Date = Date.init,
        concealment: @escaping @MainActor () -> AccountConcealment = { .off },
        refreshInterval: @escaping @MainActor () -> TimeInterval = { RefreshSetting.interval }
    ) {
        self.currentConcealment = concealment
        self.refreshInterval = refreshInterval
        self.registry = registry
        self.providersByID = Dictionary(uniqueKeysWithValues: providers.map { ($0.provider.id, $0) })
        self.cache = ProviderSnapshotCache(userDefaults: defaults)
        self.defaults = defaults
        self.now = now
        self.meterStyle = defaults.enumValue(forKey: Self.meterStyleKey, default: .remaining)
        self.resetDisplayMode = defaults.enumValue(forKey: Self.resetDisplayModeKey, default: .relative)
        self.priorityLimits = PriorityLimits(
            warning: defaults.object(forKey: Self.priorityWarningKey) as? Int ?? PriorityLimits.standard.warning,
            critical: defaults.object(forKey: Self.priorityCriticalKey) as? Int ?? PriorityLimits.standard.critical
        )
        self.showsBurningFast = defaults.bool(forKey: Self.priorityBurningFastKey, default: true)
        self.showsPaceMarks = defaults.bool(forKey: Self.paceMarksKey, default: false)
        self.spendLeadHours = defaults.object(forKey: Self.spendLeadHoursKey) as? Int ?? Self.defaultSpendLeadHours
        self.snapshots = cache.load(for: registry.providers)
    }

    func apply(providers: [ProviderRuntime], registry: WidgetRegistry) {
        self.registry = registry
        let previous = providersByID
        providersByID = Dictionary(uniqueKeysWithValues: providers.map { ($0.provider.id, $0) })
        let ids = Set(providersByID.keys)
        for (id, task) in inFlight where providersByID[id] !== previous[id] { task.cancel() }
        inFlight = inFlight.filter { providersByID[$0.key] === previous[$0.key] }
        scopedInFlight.formIntersection(ids)
        let persisted = cache.load(for: registry.providers)
        let retained = snapshots.filter { ids.contains($0.key) }
        let removed = retained.count < snapshots.count
        let next = persisted.merging(retained) { _, live in live }
        snapshots = next
        if removed { cache.save(next) }
        failures = failures.filter { ids.contains($0.key) }
        accountHealth = accountHealth.filter { ids.contains($0.key) }
    }

    func mergeSnapshots(_ incoming: [String: ProviderSnapshot]) {
        var changed = false
        for (id, snapshot) in incoming where providersByID[id] != nil {
            failures[id] = nil
            if snapshots[id] != snapshot {
                snapshots[id] = snapshot
                changed = true
            }
        }
        if changed {
            cache.save(snapshots)
        }
    }

    func clearFailures(for providerIDs: [String]) {
        for id in providerIDs {
            failures[id] = nil
        }
    }

    func setScopedRefreshing(_ providerIDs: Set<String>, active: Bool) {
        if active {
            scopedInFlight.formUnion(providerIDs)
        } else {
            scopedInFlight.subtract(providerIDs)
        }
    }

    func refreshAll(force: Bool = false) async {
        await refreshPass(registry.providers.map(\.id), force: force)
    }

    private func refreshPass(_ providerIDs: [String], force: Bool) async {
        let start = ProcessInfo.processInfo.systemUptime
        AppLog.notice(.refresh, "batch start (\(providerIDs.count) providers, force=\(force))")
        let outcomes = await refresh(providerIDs: providerIDs, force: force, forceSource: false)
        lastRefreshAt = now()
        let durationMs = durationMilliseconds(since: start)
        let refreshed = outcomes.count { $0 == .refreshed }
        let failed = outcomes.count { $0 == .failed }
        let cached = outcomes.count { $0 == .cacheHit }
        AppLog.notice(.refresh, "batch end (\(durationMs)ms, \(refreshed) ok / \(failed) failed / \(cached) cached)")
    }

    @discardableResult
    func refresh(providerIDs: [String], force: Bool) async -> [RefreshOutcome] {
        await refresh(providerIDs: providerIDs, force: force, forceSource: force)
    }

    private func refresh(providerIDs: [String], force: Bool, forceSource: Bool) async -> [RefreshOutcome] {
        let tasks = providerIDs.map { providerID in
            Task { await self.refresh(providerID: providerID, force: force, forceSource: forceSource) }
        }
        var outcomes: [RefreshOutcome] = []
        outcomes.reserveCapacity(tasks.count)
        for task in tasks {
            outcomes.append(await task.value)
        }
        return outcomes
    }

    enum RefreshOutcome: Sendable { case refreshed, failed, cacheHit, skipped }

    @discardableResult
    func refresh(providerID: String, force: Bool = false) async -> RefreshOutcome {
        await refresh(providerID: providerID, force: force, forceSource: force)
    }

    private func refresh(providerID: String, force: Bool, forceSource: Bool) async -> RefreshOutcome {
        if !force, let shown = snapshots[providerID],
           (0..<refreshInterval()).contains(now().timeIntervalSince(shown.refreshedAt)) {
            AppLog.debug(.refresh, "cache hit \(providerID)")
            return .cacheHit
        }
        if !force { AppLog.debug(.refresh, "cache miss \(providerID)") }

        if let running = inFlight[providerID] {
            guard force else {
                AppLog.debug(.refresh, "cache skip \(providerID) (already in flight)")
                return .skipped
            }
            _ = await running.value
            if let next = inFlight[providerID], next != running {
                return await refresh(providerID: providerID, force: force, forceSource: forceSource)
            }
        }
        guard let provider = providersByID[providerID] else { return .skipped }
        let start = ProcessInfo.processInfo.systemUptime
        let work = Task {
            guard !Task.isCancelled else { return Result<ProviderSnapshot, RefreshFailure>.failure(RefreshFailure("Refresh cancelled.")) }
            return await provider.refresh(force: forceSource)
        }
        inFlight[providerID] = work
        defer { if inFlight[providerID] == work { inFlight[providerID] = nil } }
        let result = await work.value
        guard providersByID[providerID] === provider else {
            AppLog.debug(.refresh, "dropped \(providerID) refresh; the account was removed")
            return .skipped
        }
        guard !Task.isCancelled else {
            AppLog.debug(.refresh, "cancelled \(providerID) refresh; keeping last-good snapshot")
            return .skipped
        }
        let latestHealth = await provider.accountHealth()
        let durationMs = durationMilliseconds(since: start)
        let snapshot: ProviderSnapshot
        switch result {
        case .failure(let failure):
            if let latestHealth { accountHealth[providerID] = latestHealth }
            return recordFailure(failure, providerID: providerID)
        case .success(let refreshed):
            snapshot = refreshed
        }
        store(snapshot, for: providerID, health: latestHealth)
        AppLog.info(.refresh, "\(providerID) ok (\(durationMs)ms)")
        return .refreshed
    }

    private func recordFailure(_ failure: RefreshFailure, providerID: String) -> RefreshOutcome {
        failures[providerID] = failure
        AppLog.warn(.refresh, "\(providerID) failed: \(LogRedaction.boundedSummary(failure.logMessage))", privacy: .private)
        return .failed
    }

    private func durationMilliseconds(since start: TimeInterval) -> Int {
        max(0, Int((ProcessInfo.processInfo.systemUptime - start) * 1000))
    }

    private func store(_ snapshot: ProviderSnapshot, for providerID: String, health: AccountHealth? = nil) {
        failures[providerID] = nil
        if let health {
            accountHealth[providerID] = health
        } else if var existing = accountHealth[providerID] {
            if case .failed = existing.outcome {
                existing.outcome = .ok
            }
            existing.notice = snapshot.notice
            accountHealth[providerID] = existing
        }
        snapshots[providerID] = snapshot
        cache.save(snapshots)
    }

    private func latchBurningFast() {
        let at = now()
        let previous = BurningFast(latched: burningFastWindows)
        var burning: [String: Date] = [:]
        for descriptor in registry.providers.flatMap({ registry.descriptors(for: $0.id) }) {
            let data = data(for: descriptor)
            guard let reset = data.resetsAt,
                  BurningFast.isBurning(data, now: at, wasBurning: previous.wasBurning(descriptor.id, data, now: at)) else { continue }
            burning[descriptor.id] = reset
        }
        if burning != burningFastWindows { burningFastWindows = burning }
    }

    var concealment: AccountConcealment { currentConcealment() }

    var concealed: ConcealedUsage { concealed(under: concealment) }

    var concealedForSharing: ConcealedUsage { concealed(under: concealment.sharing) }

    func concealed(under concealment: AccountConcealment) -> ConcealedUsage {
        ConcealedUsage(scrubber: concealment.scrubber(labels: providersByID.values.compactMap { $0.provider.accountLabel }), store: self)
    }

    fileprivate func notice(for providerID: String) -> String? {
        if let failure = failures[providerID] { return failure.message }
        if case .failed(let message, _, _) = accountHealth[providerID]?.outcome { return message }
        return snapshots[providerID]?.notice?.localized.trimmedNonEmpty
    }

    fileprivate func usageBreakdown(for descriptor: WidgetDescriptor) -> UsageBreakdown? {
        snapshots[descriptor.providerID]?.usageBreakdowns?[descriptor.key]
    }

    fileprivate func data(for descriptor: WidgetDescriptor) -> WidgetData {
        var result: WidgetData
        if let snapshot = snapshots[descriptor.providerID],
           let line = snapshot.line(label: descriptor.metricLabel)
               ?? descriptor.unreportedValues.map({ .values(label: descriptor.metricLabel, values: $0) }) {
            result = resolve(line, descriptor: descriptor)
            result.title = snapshot.lineTitles?[descriptor.metricLabel]?.localized ?? result.title
        } else {
            result = descriptor.sample
            result.hasData = false
        }

        result.displayMode = meterStyle
        result.priorityLimits = priorityLimits
        result.resetDisplayMode = resetDisplayMode
        result.showsPaceMarks = showsPaceMarks
        return result
    }

    fileprivate func plan(for providerID: String) -> String? {
        snapshots[providerID]?.plan
    }

    fileprivate func problem(for providerID: String) -> String? {
        notice(for: providerID) ?? (failures[providerID] == nil ? nil : stalenessHint(for: providerID))
    }

    fileprivate func health(for providerID: String) -> AccountHealth? {
        let snapshotNotice = snapshots[providerID]?.notice?.localized.trimmedNonEmpty
        if var reported = accountHealth[providerID] {
            reported.unconnectedSince = browserSkipSince[providerID]
            if reported.notice == nil {
                reported.notice = snapshotNotice
            }
            if let activeFailure = failures[providerID] {
                if case .failed(let existingMessage, _, _) = reported.outcome,
                   existingMessage == activeFailure.message {
                    return reported
                }
                reported.outcome = .failed(message: activeFailure.message, recovery: .retryOrWait, retryAt: nil)
            }
            return reported
        }
        if let activeFailure = failures[providerID] {
            return AccountHealth(providerID: providerID, outcome: .failed(message: activeFailure.message, recovery: .retryOrWait, retryAt: nil))
        }
        if let snapshotNotice {
            return AccountHealth(providerID: providerID, outcome: .ok, notice: snapshotNotice)
        }
        return nil
    }

    func hasAccountProblem(for providerID: String, now currentNow: Date) -> Bool {
        if problem(for: providerID) != nil { return true }
        guard let reported = health(for: providerID) else { return false }
        return AccountAttention.make(reported, now: currentNow)?.countsAsAttention == true
    }

    private func trackBrowserSkips() {
        let seenAt = now()
        browserSkipSince = accountHealth.filter(\.value.isBrowserSkip).reduce(into: [:]) { result, entry in
            result[entry.key] = browserSkipSince[entry.key] ?? seenAt
        }
    }

    fileprivate func stalenessHint(for providerID: String) -> String? {
        let date = now()
        if let snapshot = snapshots[providerID], snapshot.isStale(at: date, threshold: refreshInterval() * 2),
           let duration = Formatters.duration(from: snapshot.refreshedAt, to: date) {
            return String(localized: "Last updated \(duration) ago")
        }
        return nil
    }

    private func resolve(_ line: MetricLine, descriptor: WidgetDescriptor) -> WidgetData {
        switch line {
        case .progress(_, let used, let limit, let format, let resetsAt, let periodDurationMs, let isRolledOver):
            let normalizedUsed = format == .percent ? NumberParse.clampPercent(used) : used
            var result = WidgetData(
                title: descriptor.sample.title,
                kind: format.metricKind,
                currencyCode: format.currencyCode,
                used: normalizedUsed,
                limit: limit,
                resetsAt: resetsAt,
                periodDurationMs: periodDurationMs
            )
            result.startsOnFirstUse = descriptor.sample.startsOnFirstUse
            result.isRolledOver = isRolledOver
            return result
        case .values(_, let values, let expiriesAt):
            return descriptor.sample.reading(values: values, expiriesAt: expiriesAt)
        case .badge(_, let text):
            var data = descriptor.sample
            data.valueTextOverride = data.unboundedValueWord.map { "\(text) \($0)" } ?? text
            return data
        }
    }

}

@MainActor
struct ConcealedUsage {
    let scrubber: AccountScrubber
    fileprivate let store: WidgetDataStore

    var concealment: AccountConcealment { scrubber.concealment }
    var burningFast: BurningFast? { store.burningFast }
    var spendFirst: SpendFirst { store.spendFirst.concealing(scrubber) }

    func scrub(_ text: String) -> String { scrubber.scrub(text) }

    func actionFailure(
        _ message: String,
        naming typed: [String] = [],
        home: String = NSHomeDirectory(),
        identity: UserIdentity = .current
    ) -> String {
        guard scrubber.concealment != .off else { return message }
        return scrubber.adding(identity.labels + typed).scrub(HomeDirectoryMask.masked(message, home: home))
    }

    func data(for descriptor: WidgetDescriptor) -> WidgetData {
        var data = store.data(for: descriptor)
        data.title = scrub(data.title)
        data.valueTextOverride = data.valueTextOverride.map(scrub)
        data.values = data.values.map { value in
            var value = value
            value.label = value.label.map(scrub)
            return value
        }
        return data
    }

    func notice(for providerID: String) -> String? { store.notice(for: providerID).map(scrub) }

    func problem(for providerID: String) -> String? { store.problem(for: providerID).map(scrub) }

    func plan(for providerID: String) -> String? { store.plan(for: providerID).map(scrub) }

    func health(for providerID: String) -> AccountHealth? { store.health(for: providerID).map { $0.scrubbing(scrubber) } }

    func stalenessHint(for providerID: String) -> String? { store.stalenessHint(for: providerID) }

    func refreshedAt(for providerID: String) -> Date? { store.snapshots[providerID]?.refreshedAt }

    func usageBreakdown(for descriptor: WidgetDescriptor) -> UsageBreakdown? { store.usageBreakdown(for: descriptor) }

    func providerName(_ providerID: String) -> String {
        guard let provider = store.providersByID[providerID]?.provider else { return scrub(providerID) }
        return scrub(concealment.blursNames ? provider.displayName : provider.fullName)
    }

    func notificationSubtitle(for descriptor: WidgetDescriptor) -> String {
        scrub("\(providerName(descriptor.providerID)) \(data(for: descriptor).title)")
    }

    func families(in groups: [ProviderMetrics], keeping selected: Set<String> = []) -> [DashboardFamily] {
        DashboardFamily.make(groups: groups, keeping: selected, isWaiting: { provider in
            refreshedAt(for: provider.id) == nil && store.problem(for: provider.id) == nil
        }) {
            DashboardLine(descriptor: $0, data: data(for: $0))
        }
    }

    func accounts(in groups: [ProviderMetrics]) -> [DashboardAccount] {
        families(in: groups).flatMap(\.accounts)
    }
}
