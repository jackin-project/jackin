// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class LayoutStoreTests: XCTestCase {
    func testUndoWalksBackMultipleSteps() {
        let store = makeStore()
        let metricsBefore = store.orderedSupportedMetrics(for: "claude").map(\.id)
        let providersBefore = store.orderedProviders().map(\.id)
        XCTAssertTrue(store.reorderMetric(dragged: "claude.today", target: "claude.session", in: "claude"))
        let metricsAfter = store.orderedSupportedMetrics(for: "claude").map(\.id)
        XCTAssertNotEqual(metricsAfter, metricsBefore)
        XCTAssertTrue(store.reorderProvider(dragged: "grok", target: "claude"))
        XCTAssertNotEqual(store.orderedProviders().map(\.id), providersBefore)

        XCTAssertTrue(store.undo())
        XCTAssertEqual(store.orderedProviders().map(\.id), providersBefore)
        XCTAssertEqual(store.orderedSupportedMetrics(for: "claude").map(\.id), metricsAfter)

        XCTAssertTrue(store.undo())
        XCTAssertEqual(store.orderedSupportedMetrics(for: "claude").map(\.id), metricsBefore)

        XCTAssertFalse(store.canUndo)
        XCTAssertFalse(store.undo())
    }

    func testAnAccountChangeThatKeepsEveryCardKeepsUndo() {
        let store = makeStore()
        let orderBefore = store.orderedSupportedMetrics(for: "grok").map(\.id)
        XCTAssertTrue(store.reorderMetric(dragged: "grok.today", target: "grok.usage", in: "grok"))

        store.apply(registry: store.registry)

        XCTAssertTrue(store.undo(), "renaming an account keeps the layout's undo history")
        XCTAssertEqual(store.orderedSupportedMetrics(for: "grok").map(\.id), orderBefore)
    }

    func testAnAccountChangeThatKeepsEveryCardReadsNoSavedLayout() throws {
        let suite = "\(type(of: self)).\(UUID().uuidString)"
        let defaults = try XCTUnwrap(LayoutReadCountingDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let store = makeStore(defaults)
        XCTAssertTrue(store.setMetric("claude.session", shown: false))
        defaults.layoutReads = 0

        var renamed = MockData.providers
        renamed[0].accountLabel = "Work"
        store.apply(registry: WidgetRegistry(providers: renamed, descriptors: MockData.descriptors))

        XCTAssertEqual(defaults.layoutReads, 0, "a rename changes no id, and the saved layout goes by id")
        XCTAssertEqual(store.provider(id: "claude")?.accountLabel, "Work")
        XCTAssertFalse(store.isMetricShown("claude.session"))

        store.apply(registry: WidgetRegistry(providers: renamed, descriptors: MockData.descriptors.dropLast()))
        XCTAssertEqual(defaults.layoutReads, 1, "a metric that went away is read out of the layout")
        store.apply(registry: WidgetRegistry(providers: renamed.dropLast(), descriptors: MockData.descriptors.dropLast()))
        XCTAssertEqual(defaults.layoutReads, 2, "and so is an account")
    }

    func testUndoStackIsCappedAtMaxDepth() {
        let store = makeStore()
        for _ in 0..<(LayoutStore.maxUndoDepth + 10) {
            XCTAssertTrue(store.reorderMetric(dragged: "claude.weekly", target: "claude.session", in: "claude"))
        }
        var steps = 0
        while store.undo() { steps += 1 }
        XCTAssertEqual(steps, LayoutStore.maxUndoDepth)
    }

    func testNoOpActionDoesNotRecordUndoStep() {
        let store = makeStore()
        store.reorderMetric(dragged: "claude.weekly", target: "claude.weekly", in: "claude")

        XCTAssertFalse(store.canUndo)
        XCTAssertFalse(store.undo())
    }

    func testHidingAllSupportedMetricsStillRemovesAccountFromDisplayGroups() {
        let defaults = isolatedDefaults()
        let account = Account(kind: .claude, label: "Work")
        let metric = account.provider.percent("weekly", "Weekly")
        let registry = WidgetRegistry(providers: [account.provider], descriptors: [metric])
        let layout = LayoutStore(registry: registry, defaults: defaults)
        XCTAssertEqual(layout.displayGroups.map(\.id), [account.cardID])
        XCTAssertTrue(layout.setMetric(metric.id, shown: false))
        XCTAssertTrue(layout.displayGroups.isEmpty)
    }

    private func makeStore(_ defaults: UserDefaults? = nil, registry: WidgetRegistry = .mock) -> LayoutStore {
        LayoutStore(registry: registry, defaults: defaults ?? isolatedDefaults())
    }
}

private final class LayoutReadCountingDefaults: UserDefaults {
    var layoutReads = 0

    override func data(forKey defaultName: String) -> Data? {
        if defaultName == "jackinusage.layout.v3" { layoutReads += 1 }
        return super.data(forKey: defaultName)
    }
}
