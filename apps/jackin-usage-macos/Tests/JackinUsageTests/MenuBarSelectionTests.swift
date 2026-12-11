// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class MenuBarSelectionTests: QuietWindowTestCase {
    func testTheDefaultReadingIsTheShortestWindowThatHasALimitElseTheFirstBalance() {
        func readings(_ kind: ProviderKind, _ lines: [MetricLine]) -> [String] {
            let account = Account(kind: kind, label: kind.displayName)
            let provider = account.provider
            let descriptors = [
                provider.percent("session", "Session"), provider.percent("weekly", "Weekly"),
                provider.percent("monthly", "Monthly"), provider.percent("sonnet", "Sonnet"),
                provider.percent("fable", "Fable"),
                provider.metric("balance", "Balance", export: .init("balance", kind: .balance, unit: "usd", source: .value(kind: .dollars))),
                provider.metric("keyLimit", "Key Limit", limit: 10)
            ]
            let registry = WidgetRegistry(providers: [provider], descriptors: descriptors)
            let defaults = isolatedDefaults()
            let layout = LayoutStore(registry: registry, defaults: defaults)
            let data = WidgetDataStore.forTesting([], registry: registry, defaults: defaults)
            data.snapshots[provider.id] = ProviderSnapshot(provider: provider, plan: nil, lines: lines)
            return data.concealed.menuBarItems(using: layout).map(\.label)
        }

        let session = MetricLine.percent("Session", 100, periodMs: MetricPeriod.sessionMs)
        let weekly = MetricLine.percent("Weekly", 0, periodMs: MetricPeriod.weekMs)
        let monthly = MetricLine.percent("Monthly", 50, periodMs: MetricPeriod.monthMs)
        for kind in [ProviderKind.claude, .codex, .muse, .zai, .opencode, .other] {
            XCTAssertEqual(readings(kind, [weekly, session]), ["Session"], kind.displayName)
            XCTAssertEqual(readings(kind, [monthly, weekly]), ["Weekly"], kind.displayName)
        }
        XCTAssertEqual(readings(.claude, [.percent("Session", 100), .percent("Weekly", 0)]), ["Session"], "no window anywhere: the first limit")
        XCTAssertEqual(readings(.claude, [.percent("Session", 100), weekly]), ["Weekly"], "a limit with a window beats one without")
        XCTAssertEqual(readings(.claude, [.percent("Sonnet", 10), .percent("Fable", 80)]), ["Sonnet"])

        let zero = [MetricValue(number: 0, kind: .dollars)]
        let keyLimit = MetricLine.progress(label: "Key Limit", used: 5, limit: 10, format: .dollars)
        XCTAssertEqual(readings(.openrouter, [.values(label: "Balance", values: zero)]), ["Balance"])
        XCTAssertEqual(readings(.openrouter, [.values(label: "Balance", values: zero), keyLimit]), ["Key Limit"], "a limit beats a balance")
    }

    func testDefaultsFollowThePlanAndManualChoicesSurviveRelaunchAndRefresh() {
        let defaults = isolatedDefaults()
        let layout = LayoutStore(registry: .mock, defaults: defaults)
        let data = WidgetDataStore.forTesting([], registry: .mock, defaults: defaults)
        func ids(_ layout: LayoutStore) -> [String] { data.concealed.menuBarItems(using: layout).map(\.id) }
        XCTAssertEqual(ids(layout), [])
        data.snapshots["claude"] = ProviderSnapshot(provider: MockData.claude, plan: nil, lines: [.percent("Weekly", 20)])
        data.snapshots["codex"] = ProviderSnapshot(provider: MockData.codex, plan: nil, lines: [.percent("Session", 90), .percent("Weekly", 10)])
        data.snapshots["grok"] = ProviderSnapshot(provider: MockData.grok, plan: nil, lines: [
            .values(label: "Credits", values: [MetricValue(number: 18, kind: .dollars)])
        ])
        XCTAssertEqual(ids(layout), ["claude.weekly", "codex.session", "grok.credits"])
        data.snapshots["claude"]?.lines = [.percent("Session", 100), .percent("Weekly", 20)]
        XCTAssertEqual(ids(layout), ["claude.session", "codex.session", "grok.credits"])
        data.snapshots["claude"]?.lines = [.percent("Weekly", 20)]
        XCTAssertEqual(ids(layout), ["claude.weekly", "codex.session", "grok.credits"])
        XCTAssertTrue(layout.state.menuBarSelections.isEmpty)
        let cards = data.concealed.accounts(in: layout.displayGroups)
        XCTAssertTrue(layout.setMenuBar(["codex.session", "claude.weekly", "grok.credits"], shown: false, in: cards))
        XCTAssertEqual(ids(layout), [])
        XCTAssertEqual(data.concealed.priorityBoard(in: layout.displayGroups, now: Date()).attention.map(\.id), ["codex.session"])

        XCTAssertTrue(layout.setMenuBar(["codex.weekly"], shown: true, in: cards))
        XCTAssertEqual(ids(layout), ["codex.weekly"])
        XCTAssertTrue(layout.setMenuBar(["codex.weekly"], shown: false, in: cards))
        data.snapshots["claude"] = ProviderSnapshot(provider: MockData.claude, plan: nil, lines: [.percent("Session", 99)])
        XCTAssertEqual(ids(LayoutStore(registry: .mock, defaults: defaults)), [], "an empty selection stays empty")
        XCTAssertTrue(layout.undo())
        XCTAssertEqual(ids(layout), ["codex.weekly"])
    }

    func testDraggingChangesOrderWithoutChangingMembershipOrPriorityRanking() {
        let defaults = isolatedDefaults()
        let layout = LayoutStore(registry: .mock, defaults: defaults)
        let data = WidgetDataStore.forTesting([], registry: .mock, defaults: defaults)
        data.snapshots["claude"] = ProviderSnapshot(provider: MockData.claude, plan: nil, lines: [.percent("Session", 91), .percent("Weekly", 95)])
        data.snapshots["codex"] = ProviderSnapshot(provider: MockData.codex, plan: nil, lines: [.percent("Weekly", 5)])
        XCTAssertTrue(layout.setMenuBar(["claude.weekly"], shown: true, in: data.concealed.accounts(in: layout.displayGroups)))
        XCTAssertTrue(layout.reorderMetric(dragged: "claude.weekly", target: "claude.session", in: "claude"))
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).map(\.id), ["claude.weekly", "claude.session", "codex.weekly"])
        XCTAssertTrue(layout.reorderFamily(dragged: "codex", target: "claude"))
        let restored = LayoutStore(registry: .mock, defaults: defaults)
        XCTAssertEqual(data.concealed.menuBarItems(using: restored).map(\.id), ["codex.weekly", "claude.weekly", "claude.session"])
        XCTAssertEqual(data.concealed.priorityBoard(in: restored.displayGroups, now: Date()).attention.map(\.id), ["claude.weekly", "claude.session"])
    }

    private func unifiedClaude(defaults: UserDefaults) -> (LayoutStore, WidgetDataStore) {
        let providers = ["personal", "work"].map { Provider(id: $0, kind: .claude) }
        let registry = WidgetRegistry(providers: providers, descriptors: providers.flatMap { provider in
            [provider.percent("session", "Session"),
             provider.percent("weekly", "Weekly")]
        })
        let layout = LayoutStore(registry: registry, defaults: defaults)
        let data = WidgetDataStore.forTesting([], registry: registry, defaults: defaults)
        data.snapshots["personal"] = ProviderSnapshot(provider: providers[0], plan: nil, lines: [.percent("Weekly", 20)])
        data.snapshots["work"] = ProviderSnapshot(provider: providers[1], plan: nil, lines: [.percent("Session", 5), .percent("Weekly", 40)])
        layout.setUnifiesAccounts(true, of: .claude)
        return (layout, data)
    }

    func testCombinedCardEditsBothAccountsAndRemembersItsOrderWithoutReorderingSeparateCards() throws {
        let defaults = isolatedDefaults()
        let (layout, data) = unifiedClaude(defaults: defaults)
        let card = try XCTUnwrap(data.concealed.accounts(in: layout.displayGroups).first)
        let weekly = try XCTUnwrap(card.lines.first { $0.descriptor.key == "weekly" })
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).map(\.label), ["Session", "Weekly"])
        XCTAssertTrue(layout.setMenuBar(weekly.metricIDs, shown: false, in: [card]))
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).map(\.label), ["Session"])
        XCTAssertTrue(layout.undo())
        XCTAssertTrue(layout.reorderMetric(dragged: weekly.id, target: "claude.unified.session", in: card))
        let restored = LayoutStore(registry: layout.registry, defaults: defaults)
        XCTAssertEqual(data.concealed.accounts(in: restored.displayGroups).first?.lines.map(\.data.title), ["Weekly", "Session"])
        XCTAssertEqual(data.concealed.menuBarItems(using: restored).map(\.label), ["Weekly", "Session"])
        restored.menuBarPriorityOnly = true
        XCTAssertTrue(data.concealed.menuBarItems(using: restored).isEmpty)
        data.snapshots["personal"]?.lines = [.percent("Weekly", 100)]
        XCTAssertEqual(data.concealed.menuBarItems(using: restored).map(\.id), [weekly.id])
        restored.setUnifiesAccounts(false, of: .claude)
        XCTAssertEqual(data.concealed.accounts(in: restored.displayGroups).last?.lines.map(\.data.title), ["Session", "Weekly"])
    }

    func testAHiddenCopyCannotKeepAUnifiedReadingChecked() throws {
        let (layout, data) = unifiedClaude(defaults: isolatedDefaults())
        func card() throws -> DashboardAccount { try XCTUnwrap(data.concealed.menuBarFamilies(using: layout).first?.accounts.first) }
        let both = try card()
        let weekly = try XCTUnwrap(both.lines.first { $0.descriptor.key == "weekly" })
        XCTAssertTrue(layout.setMenuBar(weekly.metricIDs, shown: true, in: [both]))
        XCTAssertTrue(layout.setMetric("personal.weekly", shown: false))
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).map(\.label), ["Session", "Weekly"])

        let unified = try card()
        let row = try XCTUnwrap(unified.lines.first { $0.id == weekly.id })
        XCTAssertTrue(layout.setMenuBar(row.metricIDs, shown: false, in: [unified]))
        XCTAssertFalse(row.isSelected(in: layout.menuBarIDs(for: unified)))
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).map(\.label), ["Session"])
        XCTAssertFalse(layout.setMenuBar(row.metricIDs, shown: false, in: [unified]))

        layout.setUnifiesAccounts(false, of: .claude)
        layout.setMetric("personal.weekly", shown: true)
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).map(\.id), ["personal.weekly", "work.session"])
    }

    func testRemovingAnAccountRemovesItsSelections() async throws {
        let personal = Account(kind: .claude, label: "Personal")
        let work = Account(kind: .claude, label: "Work")
        let source = StubUsageSource.percentLimits(accounts: [personal, work])
        let container = makeContainer(source: source)
        await container.syncAccounts()
        let layout = container.layout
        let cards = container.dataStore.concealed.accounts(in: layout.displayGroups)
        XCTAssertTrue(layout.setMenuBar(["\(personal.cardID).session", "\(work.cardID).session"], shown: true, in: cards))

        source.accountList = [work]
        await container.syncAccounts()

        XCTAssertNil(layout.provider(id: personal.cardID))
        XCTAssertEqual(layout.state.menuBarSelections, [work.cardID: ["\(work.cardID).session"]])
    }
}
