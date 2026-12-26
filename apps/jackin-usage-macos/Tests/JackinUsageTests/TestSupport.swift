// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import Vision
import XCTest
import os
@testable import JackinUsage

final class TestClock: @unchecked Sendable {
    private let lock = OSAllocatedUnfairLock(initialState: Date.distantPast)

    init(_ value: Date) { set(value) }

    var now: Date { lock.withLock { $0 } }

    func set(_ value: Date) { lock.withLock { $0 = value } }
}

final class TestSwitch<Value: Sendable>: @unchecked Sendable {
    private let lock: OSAllocatedUnfairLock<Value>

    init(_ value: Value) { lock = OSAllocatedUnfairLock(initialState: value) }

    var value: Value {
        get { lock.withLock { $0 } }
        set { lock.withLock { $0 = newValue } }
    }
}

@MainActor
final class StubRuntime: ProviderRuntime {
    let provider: Provider
    let widgetDescriptors: [WidgetDescriptor]
    var answer: @MainActor (Int) async -> Result<ProviderSnapshot, RefreshFailure>
    private(set) var refreshCount = 0

    init(provider: Provider, descriptors: [WidgetDescriptor], answer: @escaping @MainActor (Int) async -> Result<ProviderSnapshot, RefreshFailure>) {
        self.provider = provider
        self.widgetDescriptors = descriptors
        self.answer = answer
    }

    convenience init(provider: Provider, descriptors: [WidgetDescriptor], snapshot: ProviderSnapshot) {
        self.init(provider: provider, descriptors: descriptors) { _ in .success(snapshot) }
    }

    convenience init(provider: Provider, descriptors: [WidgetDescriptor], lines: [MetricLine]) {
        self.init(provider: provider, descriptors: descriptors, snapshot: ProviderSnapshot(provider: provider, plan: nil, lines: lines))
    }

    convenience init(provider: Provider, descriptors: [WidgetDescriptor], failure: RefreshFailure) {
        self.init(provider: provider, descriptors: descriptors) { _ in .failure(failure) }
    }

    convenience init(provider: Provider, descriptors: [WidgetDescriptor], results: [Result<ProviderSnapshot, RefreshFailure>]) {
        self.init(provider: provider, descriptors: descriptors) { results[min($0, results.count - 1)] }
    }

    func refresh() async -> Result<ProviderSnapshot, RefreshFailure> {
        defer { refreshCount += 1 }
        return await answer(refreshCount)
    }
}

extension Result where Success == ProviderSnapshot, Failure == RefreshFailure {
    var failure: RefreshFailure? {
        if case .failure(let failure) = self { failure } else { nil }
    }
}

struct StubConnection: JackinConnectionProviding {
    let resultBox: TestSwitch<Result<JackinConnectionInfo, JackinConnectionFailure>>

    var result: Result<JackinConnectionInfo, JackinConnectionFailure> {
        get { resultBox.value }
        nonmutating set { resultBox.value = newValue }
    }

    init(_ result: Result<JackinConnectionInfo, JackinConnectionFailure> = .success(JackinConnectionInfo(version: "0.1.0", schema: JackinWire.supportedSchema))) {
        self.resultBox = TestSwitch(result)
    }

    func detected(_ connection: ValidatedJackinConnection) async -> JackinConnectionInfo? {
        try? result.get()
    }

    func test(_ connection: ValidatedJackinConnection) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        result
    }
}

struct StubUsageSource: UsageSource {
    let accountBox: TestSwitch<[Account]>
    var descriptorsByAccount: @Sendable (Account) -> [WidgetDescriptor]
    var snapshotForAccount: @Sendable (Account) -> Result<ProviderSnapshot, RefreshFailure>
    var onBeginRefresh: (@Sendable (ValidatedJackinConnection, Bool) async -> UsageSourceRefresh?)?
    var onBeginRefreshMode: (@Sendable (ValidatedJackinConnection, UsageRefreshMode) async -> UsageSourceRefresh?)?
    var onLatestSnapshots: (@Sendable (ValidatedJackinConnection) async -> [String: ProviderSnapshot]?)?
    var onSpendFirst: (@Sendable (ValidatedJackinConnection) async -> SpendFirst?)?
    var onAccountHealth: (@Sendable (ValidatedJackinConnection) async -> [String: AccountHealth]?)?

    var accountList: [Account] {
        get { accountBox.value }
        nonmutating set { accountBox.value = newValue }
    }

    init(
        accountList: [Account] = [],
        descriptorsByAccount: @escaping @Sendable (Account) -> [WidgetDescriptor] = { _ in [] },
        snapshotForAccount: @escaping @Sendable (Account) -> Result<ProviderSnapshot, RefreshFailure> = { _ in
            .failure(RefreshFailure("No usage."))
        },
        onBeginRefresh: (@Sendable (ValidatedJackinConnection, Bool) async -> UsageSourceRefresh?)? = nil,
        onBeginRefreshMode: (@Sendable (ValidatedJackinConnection, UsageRefreshMode) async -> UsageSourceRefresh?)? = nil,
        onLatestSnapshots: (@Sendable (ValidatedJackinConnection) async -> [String: ProviderSnapshot]?)? = nil,
        onSpendFirst: (@Sendable (ValidatedJackinConnection) async -> SpendFirst?)? = nil,
        onAccountHealth: (@Sendable (ValidatedJackinConnection) async -> [String: AccountHealth]?)? = nil
    ) {
        self.accountBox = TestSwitch(accountList)
        self.descriptorsByAccount = descriptorsByAccount
        self.snapshotForAccount = snapshotForAccount
        self.onBeginRefresh = onBeginRefresh
        self.onBeginRefreshMode = onBeginRefreshMode
        self.onLatestSnapshots = onLatestSnapshots
        self.onSpendFirst = onSpendFirst
        self.onAccountHealth = onAccountHealth
    }

    static func percentLimits(
        accounts: [Account] = [], used: Double = 30, plan: String? = "Ultra"
    ) -> StubUsageSource {
        StubUsageSource(
            accountList: accounts,
            descriptorsByAccount: { account in
                ["Session", "Weekly"].map { title in
                    WidgetDescriptor(
                        provider: account.provider, key: title.lowercased(), metricLabel: title,
                        sample: WidgetData(title: title, kind: .percent, used: 0, limit: 100)
                    )
                }
            },
            snapshotForAccount: { account in
                .success(ProviderSnapshot(
                    providerID: account.cardID, displayName: account.provider.displayName, plan: plan,
                    lines: ["Session", "Weekly"].map {
                        .progress(label: $0, used: used, limit: 100, format: .percent, resetsAt: Date().addingTimeInterval(3600), periodDurationMs: 5 * 3_600_000)
                    }
                ))
            }
        )
    }

    func beginRefresh(using connection: ValidatedJackinConnection, force: Bool) async -> UsageSourceRefresh? {
        await onBeginRefresh?(connection, force)
    }
    func beginRefresh(using connection: ValidatedJackinConnection, mode: UsageRefreshMode) async -> UsageSourceRefresh? {
        if let onBeginRefreshMode {
            return await onBeginRefreshMode(connection, mode)
        }
        return await onBeginRefresh?(connection, mode.isWriteRefresh)
    }
    func latestSnapshots(using connection: ValidatedJackinConnection) async -> [String: ProviderSnapshot]? {
        await onLatestSnapshots?(connection)
    }
    func spendFirst(using connection: ValidatedJackinConnection) async -> SpendFirst? {
        await onSpendFirst?(connection)
    }
    func accountHealth(using connection: ValidatedJackinConnection) async -> [String: AccountHealth]? {
        await onAccountHealth?(connection)
    }
    func accounts(using connection: ValidatedJackinConnection) async -> [Account] { accountList }
    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor] {
        descriptorsByAccount(account)
    }
    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure> {
        snapshotForAccount(account)
    }
}

extension AppContainer {
    static func forTesting(source: any UsageSource = EmptyUsageSource(), defaults: UserDefaults) -> AppContainer {
        AppContainer(source: source, defaults: defaults)
    }
}

extension WidgetDataStore {
    static func forTesting(
        _ runtimes: [ProviderRuntime],
        registry: WidgetRegistry? = nil,
        defaults: UserDefaults,
        now: @escaping () -> Date = Date.init
    ) -> WidgetDataStore {
        WidgetDataStore(
            registry: registry ?? .from(runtimes),
            providers: runtimes,
            defaults: defaults,
            now: now
        )
    }
}

extension XCTestCase {
    @MainActor
    func refreshedStore(_ provider: Provider, _ descriptors: [WidgetDescriptor], lines: [MetricLine]) async -> WidgetDataStore {
        let runtime = StubRuntime(provider: provider, descriptors: descriptors, lines: lines)
        let store = WidgetDataStore.forTesting([runtime], defaults: isolatedDefaults())
        await store.refreshAll()
        return store
    }
}

@MainActor
func scrollViews(in view: NSView) -> [NSScrollView] {
    [view as? NSScrollView].compactMap { $0 } + view.subviews.flatMap(scrollViews)
}

extension Duration {
    static let hangGuard = Duration.seconds(30)
}

final class SlideDial: Sendable {
    private let state = OSAllocatedUnfairLock(initialState: (fraction: 0.0, sampled: -1.0))

    var isSampled: Bool { state.withLock { $0.sampled == $0.fraction } }

    func advance(to fraction: Double) {
        state.withLock { $0.fraction = max($0.fraction, fraction) }
    }

    func sample() -> Double {
        state.withLock {
            $0.sampled = $0.fraction
            return $0.fraction
        }
    }
}

struct SteppedAnimation: CustomAnimation {
    let dial: SlideDial

    static func == (lhs: SteppedAnimation, rhs: SteppedAnimation) -> Bool { lhs.dial === rhs.dial }

    func hash(into hasher: inout Hasher) {
        hasher.combine(ObjectIdentifier(dial))
    }

    func animate<V: VectorArithmetic>(value: V, time _: TimeInterval, context _: inout AnimationContext<V>) -> V? {
        let fraction = dial.sample()
        guard fraction < 1 else { return nil }
        var result = value
        result.scale(by: fraction)
        return result
    }
}

@MainActor
final class ManualSlideClock: SlideClock {
    private(set) var requested: Animation?
    private(set) var sleeps: [Duration] = []
    private var running: [SlideDial] = []
    private var sleepers: [(deadline: Duration, continuation: CheckedContinuation<Void, Never>)] = []
    private var now: Duration = .zero
    private var woken = 0

    func run(_ progress: Binding<CGFloat>, to target: CGFloat, animation: Animation, completion: (@MainActor () -> Void)?) {
        let dial = SlideDial()
        running.append(dial)
        requested = animation
        SystemSlideClock.shared.run(progress, to: target, animation: Animation(SteppedAnimation(dial: dial)), completion: completion)
    }

    func sleep(for duration: Duration) async throws {
        sleeps.append(duration)
        let deadline = now + duration
        await withCheckedContinuation { sleepers.append((deadline, $0)) }
        woken += 1
    }

    func advance(by duration: Duration, file: StaticString = #filePath, line: UInt = #line) async throws {
        now += duration
        let ready = sleepers.filter { $0.deadline <= now }
        sleepers.removeAll { $0.deadline <= now }
        let expected = woken + ready.count
        ready.forEach { $0.continuation.resume() }
        try await wait(for: "an elapsed sleep never returned", file: file, line: line) { woken == expected }
    }

    func releaseSleeps(file: StaticString = #filePath, line: UInt = #line) async throws {
        try await waitForSleep(file: file, line: line)
        resumeSleepers()
        try await wait(for: "a released sleep never returned", file: file, line: line) { woken == sleeps.count }
    }

    func tearDown() {
        resumeSleepers()
        running.forEach { $0.advance(to: 1) }
        running = []
    }

    func forgetRequest() {
        requested = nil
    }

    func waitForSlide(file: StaticString = #filePath, line: UInt = #line) async throws {
        try await wait(for: "no slide started", file: file, line: line) { requested != nil }
    }

    func waitForSleep(file: StaticString = #filePath, line: UInt = #line) async throws {
        try await wait(for: "nothing slept on the clock", file: file, line: line) { !sleeps.isEmpty }
    }

    func step(to fraction: Double, file: StaticString = #filePath, line: UInt = #line) async throws {
        XCTAssertFalse(running.isEmpty, "no slide is running", file: file, line: line)
        running.forEach { $0.advance(to: fraction) }
        try await wait(for: "the slide never reached \(fraction)", file: file, line: line) {
            running.allSatisfy(\.isSampled) && (fraction < 1 || PanelHeightModifier.presented.progress == 1)
        }
        await withCheckedContinuation { continuation in DispatchQueue.main.async { continuation.resume() } }
    }

    func finish(file: StaticString = #filePath, line: UInt = #line) async throws {
        try await step(to: 1, file: file, line: line)
        running = []
        requested = nil
    }

    private func resumeSleepers() {
        let released = sleepers
        sleepers = []
        released.forEach { $0.continuation.resume() }
    }

    private func wait(for failure: String, file: StaticString, line: UInt, _ happened: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .hangGuard
        while !happened() {
            guard ContinuousClock.now < deadline else {
                XCTFail(failure, file: file, line: line)
                return
            }
            try await Task.sleep(for: .milliseconds(5))
        }
    }
}

extension XCTestCase {
    @MainActor
    func manualSlideClock() -> ManualSlideClock {
        let clock = ManualSlideClock()
        addTeardownBlock { @MainActor in clock.tearDown() }
        return clock
    }
}

struct HostedPopover {
    let panel: QuietMenuBarPanel
    let host: NSView
    let popover: PopoverState
    let defaults: UserDefaults
    let dataStore: WidgetDataStore
    let container: AppContainer
    let source: StubUsageSource
    @MainActor var accounts: [Account] { container.accounts }

    @MainActor
    func addAccount(_ label: String) async {
        source.accountList += [Account(kind: .claude, label: label)]
        await container.refreshNow()
    }

    @MainActor
    func open() {
        popover.show(dashboardTab: .preferred(in: defaults))
        host.layoutSubtreeIfNeeded()
    }
}

extension QuietWindowTestCase {
    func hostPopover(accounts labels: [String], slideClock: (any SlideClock)? = nil) async throws -> HostedPopover {
        let defaults = isolatedDefaults()
        let accounts = labels.map { Account(kind: .claude, label: $0) }
        let source = StubUsageSource.percentLimits(accounts: accounts, plan: "Ultra")
        let container = AppContainer.forTesting(source: source, defaults: defaults)
        await container.refreshNow()
        XCTAssertEqual(container.layout.displayGroups.count, accounts.count, "the accounts never reached the dashboard")
        defaults.set(DashboardTab.allUsage.rawValue, forKey: DashboardTab.defaultKey)
        let hosting = NSHostingView(rootView: AnyView(
            DashboardView()
                .defaultAppStorage(defaults)
                .environment(\.reduceAnimations, false)
                .environment(\.slideClock, slideClock ?? SystemSlideClock.shared)
                .jackinUsageEnvironment(container)
                .environment(\.colorScheme, .light)
        ))
        let panel = QuietMenuBarPanel(contentRect: NSRect(x: 0, y: 0, width: PanelMetrics.width, height: PanelHeightController.defaultHeight))
        panel.appearance = NSAppearance(named: .aqua)
        panel.host(hosting)
        addTeardownBlock {
            MenuBarPopover.applyHeight = nil
            MenuBarPopover.clampHeight = nil
        }
        QuietTestProcess.show(panel, in: self)
        return HostedPopover(panel: panel, host: hosting, popover: container.popover, defaults: defaults, dataStore: container.dataStore, container: container, source: source)
    }
}

func recognizedLines(in image: CGImage, usesLanguageCorrection: Bool = true) throws -> [String] {
    func read(_ level: VNRequestTextRecognitionLevel) throws -> [String] {
        let request = VNRecognizeTextRequest()
        request.recognitionLevel = level
        request.usesLanguageCorrection = usesLanguageCorrection
        try VNImageRequestHandler(cgImage: image).perform([request])
        return (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }
    }
    do {
        return try read(.accurate)
    } catch {
        return try read(.fast)
    }
}

extension XCTestCase {
    func isolatedDefaults() -> UserDefaults {
        let suite = "\(type(of: self)).\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defaults.removePersistentDomain(forName: suite)
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        return defaults
    }

    @MainActor
    func containerWith(
        accounts: [Account],
        descriptors: (@Sendable (Account) -> [WidgetDescriptor])? = nil,
        snapshots: [String: ProviderSnapshot] = [:],
        defaults: UserDefaults? = nil
    ) async -> AppContainer {
        let base = StubUsageSource.percentLimits(accounts: accounts)
        let source = StubUsageSource(
            accountList: accounts,
            descriptorsByAccount: descriptors ?? base.descriptorsByAccount,
            snapshotForAccount: { account in
                if let snapshot = snapshots[account.cardID] { return .success(snapshot) }
                return base.snapshotForAccount(account)
            }
        )
        let container = AppContainer.forTesting(source: source, defaults: defaults ?? isolatedDefaults())
        await container.syncAccounts()
        await Task.yield()
        try? await waitUntil(timeout: .seconds(5)) { container.dataStore.refreshingProviderIDs.isEmpty }
        for (id, snapshot) in snapshots { container.dataStore.snapshots[id] = snapshot }
        return container
    }

    @MainActor
    func makeContainer(source: any UsageSource = EmptyUsageSource(), defaults: UserDefaults? = nil) -> AppContainer {
        .forTesting(source: source, defaults: defaults ?? isolatedDefaults())
    }
}

@MainActor
extension QuietWindowTestCase {
    func accessibilityAttribute(_ key: String, on node: NSObject) -> String? {
        guard node.responds(to: NSSelectorFromString(key)) else { return nil }
        return node.value(forKey: key) as? String
    }

    func accessibilityTexts(in view: NSView) -> [String] {
        accessibilityNodes(in: view).compactMap { node in
            accessibilityAttribute("accessibilityValue", on: node)
                ?? accessibilityAttribute("accessibilityLabel", on: node)
                ?? accessibilityAttribute("accessibilityTitle", on: node)
        }
    }
}

extension MetricLine {
    static func percent(_ label: String, _ used: Double, resetsAt: Date? = nil, periodMs: Int? = nil) -> MetricLine {
        .progress(label: label, used: used, limit: 100, format: .percent, resetsAt: resetsAt, periodDurationMs: periodMs)
    }
}

extension Provider {
    func percent(
        _ key: String, _ title: LocalizedStringResource, metricLabel: String? = nil, exportKey: String? = nil,
        periodDurationMs: Int? = nil, startsOnFirstUse: Bool = false
    ) -> WidgetDescriptor {
        metric(key, title, metricLabel: metricLabel, kind: .percent, limit: 100, periodDurationMs: periodDurationMs,
               startsOnFirstUse: startsOnFirstUse, export: .init(exportKey ?? key, unit: "percent"))
    }

    func metric(
        _ key: String, _ title: LocalizedStringResource, metricLabel: String? = nil, kind: MetricKind = .dollars,
        limit: Double? = nil, periodDurationMs: Int? = nil, valueWord: LocalizedStringResource? = nil,
        showsResetExpiries: Bool = false, startsOnFirstUse: Bool = false, export: LimitResourceDescriptor? = nil
    ) -> WidgetDescriptor {
        let sample = WidgetData(
            title: String(localized: title), kind: kind, used: 0, limit: limit, showsResetExpiries: showsResetExpiries,
            periodDurationMs: periodDurationMs, unboundedValueWord: valueWord.map { String(localized: $0) },
            startsOnFirstUse: startsOnFirstUse
        )
        return WidgetDescriptor(provider: self, key: key, metricLabel: metricLabel ?? title.english, sample: sample, limitResource: export)
    }

    func history(_ key: String, title: LocalizedStringResource? = nil, _ row: HistoryRow) -> WidgetDescriptor {
        let phrase: LocalizedStringResource? = if case .measure = row { row.window.phrase } else { nil }
        var descriptor = metric(key, title ?? row.window.title, valueWord: phrase)
        descriptor.historyRow = row
        return descriptor
    }

    var rateLimitResets: WidgetDescriptor {
        metric("rateLimitResets", "Limit Resets", metricLabel: "Rate Limit Resets", showsResetExpiries: true,
               export: .init("rateLimitResets", kind: .balance, unit: "resets", source: .value(kind: .count, label: "available")))
    }
}
