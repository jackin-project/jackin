// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class LayoutPersistenceTests: XCTestCase {
    func testASavedLayoutKeepsItsOrderAndHiddenMetrics() throws {
        let defaults = isolatedDefaults()
        let saved: [String: Any] = [
            "hiddenMetricIDs": ["claude.weekly", "claude.extra"],
            "providerOrder": ["codex", "claude", "grok"],
            "metricOrderByProvider": ["claude": ["claude.today", "claude.session"]],
            "seededProviderIDs": ["claude", "codex", "grok"],
        ]
        defaults.set(try JSONSerialization.data(withJSONObject: saved), forKey: LayoutPersistence.key)

        let store = LayoutStore(registry: .mock, defaults: defaults)

        XCTAssertEqual(store.orderedProviders().map(\.id), ["codex", "claude", "grok"], "the provider order survives")
        XCTAssertEqual(store.orderedSupportedMetrics(for: "claude").prefix(2).map(\.id), ["claude.today", "claude.session"], "the metric order survives")
        XCTAssertEqual(Set(MockData.descriptors.map(\.id)).subtracting(store.visibleDescriptors.map(\.id)), ["claude.weekly", "claude.extra"],
                       "a metric saved as hidden stays hidden")
    }

    func testALayoutSavedWithoutHiddenMetricsStillLoads() throws {
        let defaults = isolatedDefaults()
        let saved: [String: Any] = [
            "providerOrder": ["codex", "claude", "grok"],
            "metricOrderByProvider": ["claude": ["claude.today", "claude.session"]],
            "seededProviderIDs": ["claude", "codex", "grok"],
        ]
        defaults.set(try JSONSerialization.data(withJSONObject: saved), forKey: LayoutPersistence.key)

        let store = LayoutStore(registry: .mock, defaults: defaults)

        XCTAssertEqual(store.orderedProviders().map(\.id), ["codex", "claude", "grok"])
        XCTAssertEqual(store.orderedSupportedMetrics(for: "claude").prefix(2).map(\.id), ["claude.today", "claude.session"])
        XCTAssertEqual(Set(store.visibleDescriptors.map(\.id)), Set(MockData.descriptors.map(\.id)))
    }

    func testASavedLayoutRoundTripsThroughTheStore() throws {
        let defaults = isolatedDefaults()
        let store = LayoutStore(registry: .mock, defaults: defaults)
        XCTAssertTrue(store.setMetric("claude.weekly", shown: false))
        XCTAssertTrue(store.reorderFamily(dragged: "codex", target: "claude"))

        let saved = try XCTUnwrap(defaults.data(forKey: LayoutPersistence.key))
        XCTAssertEqual(try JSONDecoder().decode(LayoutState.self, from: saved), store.state)
        let relaunched = LayoutStore(registry: .mock, defaults: defaults)
        XCTAssertEqual(relaunched.state, store.state)
        XCTAssertFalse(relaunched.isMetricShown("claude.weekly"))
    }

    func testAnEmptySavedLayoutDecodesToTheDefaultLayout() throws {
        let decoded = try JSONDecoder().decode(LayoutState.self, from: Data("{}".utf8))

        XCTAssertEqual(decoded, LayoutState())
    }
}
