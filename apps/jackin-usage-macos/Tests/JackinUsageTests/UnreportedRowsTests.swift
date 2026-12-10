// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class UnreportedRowsTests: XCTestCase {
    private func rangeDescriptors(_ provider: Provider) -> [WidgetDescriptor] {
        let spends = provider.kind == .grok
        func row(_ window: UsageWindow) -> HistoryRow {
            spends ? .window(window, .spend, then: .tokens) : .window(window, .tokens)
        }
        return [
            provider.history("today", row(.today)),
            provider.history("yesterday", row(.yesterday)),
            provider.history("last30", row(.lastDays(30)))
        ]
    }

    private func refreshed(_ kind: ProviderKind, lines: [MetricLine] = []) async -> (WidgetDataStore, StubRuntime) {
        let account = Account(kind: kind, label: kind.displayName)
        let provider = account.provider
        let runtime = StubRuntime(provider: provider, descriptors: rangeDescriptors(provider), lines: lines)
        let store = WidgetDataStore.forTesting([runtime], defaults: isolatedDefaults())
        await store.refreshAll()
        return (store, runtime)
    }

    func testEveryRangeRowReadsZeroInItsUnitWhenTheProviderReportsNothing() async {
        var shown: [String: String] = [:]
        for kind in [ProviderKind.codex, .grok] {
            let (store, runtime) = await refreshed(kind)
            for descriptor in runtime.widgetDescriptors {
                guard case .window = descriptor.historyRow else { continue }
                let data = store.concealed.data(for: descriptor)
                XCTAssertTrue(data.hasData, descriptor.kindScopedKey)
                shown[descriptor.kindScopedKey] = data.unboundedDetail
            }
        }
        XCTAssertEqual(shown, [
            "codex.today": "0 tokens", "codex.yesterday": "0 tokens", "codex.last30": "0 tokens",
            "grok.today": "$0 · 0 tokens", "grok.yesterday": "$0 · 0 tokens", "grok.last30": "$0 · 0 tokens",
        ])
    }

    func testAnEmptyRangeIsListedOnTheAccountPageShownUntilSwitchedOffAndCanAppearInTheMenuBar() async throws {
        let (store, runtime) = await refreshed(.codex)
        let layout = LayoutStore(registry: .from([runtime]), defaults: isolatedDefaults())
        let id = runtime.provider.id
        let today = try XCTUnwrap(runtime.widgetDescriptors.first { $0.key == "today" })
        func dashboardKeys() -> [String] { store.concealed.accounts(in: layout.displayGroups).flatMap(\.lines).map(\.descriptor.key) }

        XCTAssertTrue(Set(layout.orderedSupportedMetrics(for: id).map(\.key)).isSuperset(of: ["today", "yesterday", "last30"]))
        XCTAssertTrue(layout.isMetricShown(today.id), "on by default")
        XCTAssertEqual(dashboardKeys(), ["today", "yesterday", "last30"])

        XCTAssertTrue(store.concealed.menuBarItems(using: layout).isEmpty, "history rows are opt-in")
        XCTAssertTrue(layout.setMenuBar([today.id], shown: true, in: store.concealed.accounts(in: layout.displayGroups)))
        XCTAssertEqual(store.concealed.menuBarItems(using: layout).map(\.id), [today.id])
        XCTAssertEqual(store.concealed.data(for: today).unboundedDetail, "0 tokens")

        XCTAssertTrue(layout.setMetric(today.id, shown: false))
        XCTAssertEqual(dashboardKeys(), ["yesterday", "last30"], "the switch is the only way a range row leaves")
        XCTAssertTrue(layout.orderedSupportedMetrics(for: id).contains { $0.id == today.id })
    }

}
