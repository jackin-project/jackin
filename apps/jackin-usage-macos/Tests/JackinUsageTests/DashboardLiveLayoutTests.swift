// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class DashboardLiveLayoutTests: QuietWindowTestCase {
    private func hostList(
        _ container: AppContainer, editingMenuBar: Bool = false, pasteboard: NSPasteboard = .withUniqueName()
    ) -> (window: NSWindow, host: NSView, frames: ReorderFrames) {
        addTeardownBlock { pasteboard.releaseGlobally() }
        let frames = ReorderFrames()
        let view = WidgetGroupedListView(reorderLift: .constant(nil), editingMenuBar: editingMenuBar, sharePasteboard: pasteboard)
            .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
            .padding(.horizontal, PanelMetrics.margin)
            .coordinateSpace(name: ReorderSpace.name)
            .onPreferenceChange(ReorderFramePreferenceKey.self) { frames.byID = $0 }
            .jackinUsageEnvironment(container)
            .environment(\.colorScheme, .light)
        let (window, host) = editingMenuBar ? show(view.animationReduction(true), in: .titled) : show(view)
        return (window, host, frames)
    }

    private func windowOpenedFromNowOn() -> @MainActor () -> NSWindow? {
        let shown = Set(NSApp.windows.filter(\.isVisible).map(ObjectIdentifier.init))
        return { NSApp.windows.first { $0.isVisible && !shown.contains(ObjectIdentifier($0)) } }
    }

    func testCachedHistoryFigureOpensAndUpdatesItsPopoverWhenDetailsArrive() async throws {
        let defaults = isolatedDefaults()
        let account = Account(kind: .codex, label: "Personal")
        let snapshot = ProviderSnapshot(
            providerID: account.cardID, displayName: "ChatGPT",
            lines: [.values(label: "Yesterday", values: [MetricValue(number: 766_600_000, kind: .count, label: "tokens")])]
        )
        ProviderSnapshotCache(userDefaults: defaults).save([account.cardID: snapshot])
        let now = snapshot.refreshedAt
        let calendar = Calendar.utc
        let yesterday = try XCTUnwrap(UsageHistory.dayStarts([1], now: now, calendar: calendar).first)
        let day = UsageDay(
            totals: UsageTotals(values: [.tokens: 766_600_000, .inputTokens: 700_000_000, .outputTokens: 66_600_000, .turns: 100]),
            byModel: ["gpt-6-astra": UsageTotals(values: [.turns: 60]), "gpt-6.1-sol": UsageTotals(values: [.turns: 40])]
        )
        var refreshed = snapshot
        let history = UsageHistory(calendar: calendar, asOf: now, days: [yesterday: day])
        refreshed.usageBreakdowns = ["yesterday": try XCTUnwrap(UsageBreakdown(.yesterday, in: history))]

        let container = await containerWith(
            accounts: [account],
            descriptors: { [$0.provider.history("yesterday", .window(.yesterday, .tokens))] },
            snapshots: [account.cardID: snapshot], defaults: defaults
        )
        let outcome = await container.dataStore.refresh(providerID: account.cardID)
        XCTAssertEqual(outcome, .cacheHit)
        let (window, host, frames) = hostList(container)
        defer { HoverPopoverState.dismissAll() }
        let rowID = "\(account.cardID).yesterday"
        try await waitUntil { frames.byID[rowID] != nil }
        let row = try XCTUnwrap(frames.byID[rowID])
        let detail = windowOpenedFromNowOn()

        try await hover(CGPoint(x: row.maxX - 12, y: row.midY), window, host) { detail() != nil }
        let opened = try XCTUnwrap(detail())
        let savedHeight = opened.frame.height
        container.dataStore.snapshots[account.cardID] = refreshed
        try await waitUntil { opened.frame.height > savedHeight + 10 }
        XCTAssertTrue(opened.isVisible)
    }

    func testDefaultNamedSiblingAccountsCanBeReorderedByTheirCaptions() async throws {
        let defaults = isolatedDefaults()
        let personal = Account(kind: .claude, label: "Claude")
        let work = Account(kind: .claude, label: "Work")
        let weekly = [personal, work].map { account in
            (account.cardID, ProviderSnapshot(providerID: account.cardID, displayName: "Claude", lines: [.percent("Weekly", 30)]))
        }
        let container = await containerWith(
            accounts: [personal, work], snapshots: Dictionary(uniqueKeysWithValues: weekly), defaults: defaults
        )
        let (window, host, frames) = hostList(container)
        let firstRowID = "\(personal.cardID).weekly"
        try await waitUntil { frames.byID[firstRowID] != nil && frames.byID[work.cardID] != nil }
        let first = try XCTUnwrap(frames.byID[personal.cardID])
        let row = try XCTUnwrap(frames.byID[firstRowID])
        let target = try XCTUnwrap(frames.byID[work.cardID])
        XCTAssertGreaterThan(row.minY, first.minY, "There is no caption to drag")
        let start = CGPoint(x: first.minX + 10, y: (first.minY + row.minY) / 2)
        let end = CGPoint(x: target.minX + 10, y: target.midY)
        send(.leftMouseDown, at: start, window, host)
        send(.leftMouseDragged, at: CGPoint(x: start.x + 6, y: start.y), window, host)
        send(.leftMouseDragged, at: end, window, host)
        send(.leftMouseUp, at: end, window, host)
        try await waitUntil { container.layout.orderedProviderIDs() == [work.cardID, personal.cardID] }
    }

    func testTheProviderHeaderCopiesTheDashboardCardAsPNG() async throws {
        let defaults = isolatedDefaults()
        let account = Account(kind: .claude, label: "Personal")
        let container = await containerWith(
            accounts: [account],
            snapshots: [account.cardID: ProviderSnapshot(providerID: account.cardID, displayName: "Claude", lines: [.percent("Weekly", 30)])],
            defaults: defaults
        )
        let pasteboard = NSPasteboard.withUniqueName()
        let (window, host, frames) = hostList(container, pasteboard: pasteboard)
        let rowID = "\(account.cardID).weekly"
        try await waitUntil { frames.byID[rowID] != nil }
        let row = try XCTUnwrap(frames.byID[rowID])
        let button = CGPoint(x: row.maxX - 1.5 * DashboardGrid.iconSize - 6,
                             y: DashboardGrid.headerHeight / 2)
        container.popover.popoverShown = true
        let original = try pixels(of: host)
        try await hover(CGPoint(x: row.minX + 20, y: row.midY), window, host) {
            guard let image = try? self.pixels(of: host) else { return false }
            return image != original
        }

        click(button, window, host)
        try await waitUntil { container.popover.shareNotice.id != nil }
        let data = try XCTUnwrap(pasteboard.data(forType: .png))
        let image = try XCTUnwrap(NSBitmapImageRep(data: data))
        XCTAssertGreaterThan(image.pixelsWide, 0)
        XCTAssertEqual(image.pixelsWide % Int(ShareCardView.width), 0)

        container.popover.popoverShown = false
        try await waitUntil(timeout: .seconds(4)) { (try? self.pixels(of: host)) == original }
    }

    func testTheResetsPopoverStaysOpenWhenARefreshChangesTheExpiries() async throws {
        let provider = Provider(id: "claude", kind: .claude)
        var data = WidgetData(title: "Limit Resets", kind: .count, used: 2, limit: nil)
        data.showsResetExpiries = true
        data.values = [MetricValue(number: 2, kind: .count, label: "available")]
        data.expiriesAt = [Date().addingTimeInterval(86_400), Date().addingTimeInterval(7 * 86_400)]
        let descriptor = WidgetDescriptor(provider: provider, key: "resets", metricLabel: data.title, sample: data)
        let live = LiveLine(DashboardLine(descriptor: descriptor, data: data))
        let view = ResetRow(live: live).frame(width: PanelMetrics.width - 2 * PanelMetrics.margin).animationReduction(true)
        let (window, host) = show(view)
        let detail = windowOpenedFromNowOn()
        defer {
            HoverPopoverState.dismissAll()
            ReducedMotionPopoverController.dismissAll()
        }

        try await hover(CGPoint(x: host.bounds.maxX - 12, y: host.bounds.midY), window, host) { detail() != nil }
        let opened = try XCTUnwrap(detail())
        let oldHeight = opened.frame.height
        data.expiriesAt.removeFirst()
        data.values = [MetricValue(number: 1, kind: .count, label: "available")]
        live.line = DashboardLine(descriptor: descriptor, data: data)
        try await waitUntil { opened.frame.height < oldHeight }
        XCTAssertTrue(opened.isVisible, "A refresh after a claim dismissed the reset list")
    }

    func testARowsDetailKeepsPrivacyModeWithAndWithoutReduceMotion() async throws {
        for reduceMotion in [false, true] {
            let hover = HoverPopoverState()
            let probe = PrivacyProbe()
            let row = Color.clear.frame(width: 40, height: 20)
                .hoverDetail(hover) { ProbedDetail(probe: probe) }
                .environment(\.accountConcealment, .accounts)
                .animationReduction(reduceMotion)
            let window = show(row).window
            hover.openDetails()
            try await waitUntil { probe.concealment != nil }
            XCTAssertEqual(probe.concealment, .accounts, "Reduce Motion \(reduceMotion ? "on" : "off")")
            hover.dismiss()
            ReducedMotionPopoverController.dismissAll()
            window.close()
        }
    }
}

extension DashboardLiveLayoutTests {
    private func menuBarFixture() async throws -> (AppContainer, personal: String, work: String, other: String) {
        NSApplication.shared.setValue(true, forKey: "accessibilityEnhancedUserInterface")
        addTeardownBlock { @MainActor in NSApp.setValue(false, forKey: "accessibilityEnhancedUserInterface") }
        let defaults = isolatedDefaults()
        let personal = Account(kind: .claude, label: "Personal")
        let work = Account(kind: .claude, label: "Work")
        let other = Account(kind: .grok, label: "Balance")
        var snapshots: [String: ProviderSnapshot] = [:]
        for account in [personal, work] {
            snapshots[account.cardID] = ProviderSnapshot(
                providerID: account.cardID, displayName: account.label,
                lines: [.percent("Session", 91), .percent("Weekly", 30)]
            )
        }
        snapshots[other.cardID] = ProviderSnapshot(providerID: other.cardID, displayName: other.label, lines: [
            .values(label: "Credits", values: [MetricValue(number: 18.40, kind: .dollars)])
        ])
        let app = await containerWith(
            accounts: [personal, work, other],
            descriptors: { account in
                account.kind == .grok
                    ? [account.provider.metric("credits", "Credits", export: .init("credits", kind: .balance, unit: "usd", source: .value(kind: .dollars)))]
                    : [account.provider.percent("session", "Session"), account.provider.percent("weekly", "Weekly")]
            },
            snapshots: snapshots, defaults: defaults
        )
        app.popover.dashboardTab = .allUsage
        app.layout.setMenuBar(
            [personal.cardID + ".weekly", work.cardID + ".weekly"], shown: true, in: app.dataStore.concealed.accounts(in: app.layout.displayGroups)
        )
        return (app, personal.cardID, work.cardID, other.cardID)
    }

    private func nodes(in node: NSObject) -> [NSObject] {
        [node] + (node.value(forKey: "accessibilityChildren") as? [NSObject] ?? []).flatMap(nodes)
    }

    private func control(_ name: String, in host: NSView, role: NSAccessibility.Role? = nil) -> NSObject? {
        nodes(in: host).first { node in
            if let role, node.value(forKey: "accessibilityRole") as? String != role.rawValue { return false }
            let text = node.value(forKey: "accessibilityLabel") as? String ?? node.value(forKey: "accessibilityValue") as? String
            if text == name { return true }
            guard name == "Options", node.responds(to: NSSelectorFromString("accessibilityTitle")) else { return false }
            let title = node.value(forKey: "accessibilityTitle")
            return ((title as? NSAttributedString)?.string ?? title as? String) == name
        }
    }

    private func press(_ name: String, in host: NSView, role: NSAccessibility.Role = .checkBox) throws {
        let target = try XCTUnwrap(control(name, in: host, role: role), name)
        XCTAssertEqual((target as AnyObject).accessibilityPerformPress?(), true, name)
    }

    func testCustomizeOnlyAppearsOnAllUsageAndDoneKeepsItsPlace() async throws {
        let (app, _, _, _) = try await menuBarFixture()
        let popover = app.popover
        let footer = PopoverFooter(screen: .dashboard)
            .frame(width: PanelMetrics.width)
            .environment(app).environment(app.layout).environment(popover).environment(app.dataStore)
            .animationReduction(true)
        let (_, host) = show(footer)
        func frame(_ name: String) throws -> NSRect {
            try XCTUnwrap(control(name, in: host)?.value(forKey: "accessibilityFrame") as? NSValue, name).rectValue
        }
        try await waitUntil { self.control("Customize Menu Bar", in: host, role: .button) != nil }
        XCTAssertNil(control("Show Priority Only", in: host))
        let customize = try frame("Customize Menu Bar")
        let gear = try frame("Options")
        XCTAssertLessThan(customize.maxX, gear.minX)
        XCTAssertEqual(customize.midY, gear.midY, accuracy: 1)
        try press("Customize Menu Bar", in: host, role: .button)
        try await waitUntil { self.control("Done", in: host, role: .button) != nil }
        XCTAssertTrue(popover.isCustomizingMenuBar)
        XCTAssertEqual(popover.screen, .dashboard)
        XCTAssertEqual(try frame("Done"), customize)
        XCTAssertEqual(try frame("Options"), gear)
        try press("Done", in: host, role: .button)
        try await waitUntil { !popover.isCustomizingMenuBar && self.control("Customize Menu Bar", in: host) != nil }
        XCTAssertEqual(try frame("Customize Menu Bar"), customize)
        XCTAssertEqual(popover.dashboardTab, .allUsage)

        app.dataStore.spendFirst = SpendFirst(SpendFirstFixture.rows)
        popover.dashboardTab = .priority
        try await waitUntil { self.control("Copy Priority", in: host) != nil }
        XCTAssertNil(control("Customize Menu Bar", in: host))
        XCTAssertNil(control("Done", in: host))
        XCTAssertLessThan(try frame("Copy Priority").maxX, gear.minX)
        popover.dashboardTab = .allUsage
        try await waitUntil { self.control("Customize Menu Bar", in: host) != nil }
        try press("Customize Menu Bar", in: host, role: .button)
        try await waitUntil { popover.isCustomizingMenuBar }
        XCTAssertTrue(popover.back())
        XCTAssertFalse(popover.isCustomizingMenuBar)
        XCTAssertEqual(popover.dashboardTab, .allUsage)
        app.layout.setMetrics(app.layout.visibleDescriptors.map(\.id), shown: false)
        try await waitUntil { self.control("Customize Menu Bar", in: host) == nil && self.control("Done", in: host) == nil }
    }

    func testMenuBarEditsApplyImmediatelyAndCountAccountsInsteadOfReadings() async throws {
        let (app, personal, _, other) = try await menuBarFixture()
        let layout = app.layout
        let (_, host, _) = hostList(app, editingMenuBar: true)
        func ids() -> [String] { app.dataStore.concealed.menuBarItems(using: layout).map(\.id) }
        func checked(_ name: String) -> Bool? {
            control(name, in: host, role: .checkBox)?.value(forKey: "accessibilityValue") as? Bool
        }
        try await waitUntil { checked("Weekly") == true && ids().contains(personal + ".weekly") }
        XCTAssertNil(control("Show Priority Only", in: host))
        XCTAssertNil(control("Pin Weekly", in: host))
        XCTAssertFalse(nodes(in: host).contains {
            let value = $0.value(forKey: "accessibilityValue") as? String ?? ""
            return value.contains("%") || value.contains("18.40")
                || $0.value(forKey: "accessibilityRole") as? String == NSAccessibility.Role.popUpButton.rawValue
        }, "Customize only selects and orders readings.")
        try press("Weekly", in: host)
        try await waitUntil { checked("Weekly") == false && !ids().contains(personal + ".weekly") }
        try press("Weekly", in: host)
        try await waitUntil { checked("Weekly") == true && ids().contains(personal + ".weekly") }
        layout.menuBarLimit = .upToOne
        XCTAssertEqual(ids(), [personal + ".session", personal + ".weekly"])
        XCTAssertEqual(checked("Credits"), true)
        layout.menuBarLimit = .upToThree
        try press("Credits", in: host)
        try await waitUntil { checked("Credits") == false && !ids().contains(other + ".credits") }
        try press("Credits", in: host)
        try await waitUntil { checked("Credits") == true && ids().contains(other + ".credits") }
    }

    func testCustomizeCanUncheckASavedReadingBeforeItLoads() async throws {
        let (app, _, _, other) = try await menuBarFixture()
        let layout = app.layout
        let data = app.dataStore
        let credits = other + ".credits"
        layout.setMenuBar([credits], shown: true, in: data.concealed.accounts(in: layout.displayGroups))
        data.snapshots[other] = nil
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).last?.value, "—")
        app.popover.isCustomizingMenuBar = true
        let (_, host, _) = hostList(app, editingMenuBar: true)
        try await waitUntil { self.control("Credits", in: host, role: .checkBox) != nil }
        try press("Credits", in: host)
        try await waitUntil { !data.concealed.menuBarItems(using: layout).contains { $0.id == credits } }
        XCTAssertTrue(layout.undo())
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).last?.id, credits)
        app.popover.reset()
        XCTAssertFalse(app.popover.isCustomizingMenuBar)
        XCTAssertEqual(app.popover.screen, .dashboard)
    }

    func testCustomizeMovesReadingsAccountsAndProvidersWithoutTogglingAnything() async throws {
        let (app, personal, work, other) = try await menuBarFixture()
        let layout = app.layout
        let data = app.dataStore
        let session = personal + ".session"
        let weekly = personal + ".weekly"
        layout.setMenuBar([work + ".weekly"], shown: false, in: data.concealed.accounts(in: layout.displayGroups))
        let choices = layout.state.menuBarSelections
        let (_, host, _) = hostList(app, editingMenuBar: true)
        try await waitUntil { self.control("Weekly", in: host, role: .checkBox) != nil }
        func move(_ name: String, _ direction: String) throws {
            let row = try XCTUnwrap(control(name, in: host), name)
            guard row.responds(to: NSSelectorFromString("accessibilityCustomActions")) else {
                return XCTFail("Missing reorder actions on \(name)")
            }
            let actions = try XCTUnwrap(row.value(forKey: "accessibilityCustomActions") as? [NSAccessibilityCustomAction])
            let action = try XCTUnwrap(actions.first { $0.name == direction }, name)
            XCTAssertEqual(action.handler?(), true)
        }
        try move("Weekly", "Move Up")
        try await waitUntil { layout.metricOrder(for: personal).first == weekly }
        try move("Personal", "Move Down")
        try await waitUntil { layout.orderedProviderIDs().first == work }
        try move("Claude", "Move Down")
        try await waitUntil { layout.orderedProviderIDs().first == other }
        XCTAssertEqual(layout.state.menuBarSelections, choices)
        XCTAssertEqual(data.concealed.menuBarItems(using: layout).map(\.id), [other + ".credits", work + ".session", weekly, session])
        XCTAssertEqual(data.concealed.accounts(in: layout.displayGroups).last?.lines.map(\.id), [weekly, session])
    }
}

@MainActor private final class PrivacyProbe {
    var concealment: AccountConcealment?
}

private struct ProbedDetail: View {
    let probe: PrivacyProbe
    @Environment(\.accountConcealment) private var accountConcealment

    var body: some View {
        let _ = probe.concealment = accountConcealment
        Color.clear.frame(width: 20, height: 20)
    }
}

@MainActor @Observable private final class LiveLine {
    var line: DashboardLine
    init(_ line: DashboardLine) { self.line = line }
}

private struct ResetRow: View {
    let live: LiveLine
    var body: some View { DashboardLiveRow(line: live.line) }
}
