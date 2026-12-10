// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class PriorityDashboardTests: QuietWindowTestCase {
    private struct Hosted {
        let window: NSWindow
        let host: NSView
        let defaults: UserDefaults
        let popover: PopoverState
        let frames: ReorderFrames
        let accounts: [String]
    }

    private func hostDashboard(tab: DashboardTab) async -> Hosted {
        let defaults = isolatedDefaults()
        let created = ["One", "Two", "Three", "Four", "Five", "Six"].map { Account(kind: .claude, label: $0) }
        let accounts = created.map(\.cardID)
        var snapshots: [String: ProviderSnapshot] = [:]
        for id in accounts {
            snapshots[id] = ProviderSnapshot(
                providerID: id, displayName: "Claude", plan: "Ultra",
                lines: ["Session", "Weekly"].map {
                    .progress(label: $0, used: id == accounts.last ? 95 : 10, limit: 100, format: .percent)
                }
            )
        }
        let container = await containerWith(accounts: created, snapshots: snapshots, defaults: defaults)
        container.popover.dashboardTab = tab
        let frames = ReorderFrames()
        let view = DashboardView()
            .defaultAppStorage(defaults)
            .onPreferenceChange(ReorderFramePreferenceKey.self) { frames.byID = $0 }
            .environment(\.reduceAnimations, true)
            .jackinUsageEnvironment(container)
            .environment(\.colorScheme, .light)
        let (window, host) = show(view, in: .titled, size: CGSize(width: PanelMetrics.width, height: 300))
        return Hosted(window: window, host: host, defaults: defaults, popover: container.popover, frames: frames, accounts: accounts)
    }

    func testClickingAnAmountFlipsItAndTheRowItselfDoesNothing() async throws {
        let hosted = await hostDashboard(tab: .priority)
        click(CGPoint(x: hosted.host.bounds.midX, y: 90), hosted.window, hosted.host)
        XCTAssertEqual(hosted.popover.dashboardTab, .priority)
        XCTAssertNil(hosted.defaults.string(forKey: "meterStyle"))

        click(CGPoint(x: hosted.host.bounds.maxX - 40, y: 90), hosted.window, hosted.host)
        try await waitUntil { hosted.defaults.string(forKey: "meterStyle") == WidgetDisplayMode.used.rawValue }
    }

    func testCustomizingKeepsTheSameReadingInView() async throws {
        let hosted = await hostDashboard(tab: .allUsage)
        let reading = hosted.accounts[3] + ".weekly"
        try await waitUntil { hosted.frames.byID[reading] != nil }
        let top = try XCTUnwrap(hosted.frames.byID[reading]).minY
        let scroller = try XCTUnwrap(scrollViews(in: hosted.host).first)
        scroller.contentView.scroll(to: NSPoint(x: 0, y: 120))
        scroller.reflectScrolledClipView(scroller.contentView)
        try await waitUntil { hosted.frames.byID[reading].map { $0.minY < top - 50 } == true }
        let position = try XCTUnwrap(hosted.frames.byID[reading])
        for editing in [true, false] {
            hosted.popover.isCustomizingMenuBar = editing
            try await Task.sleep(for: .milliseconds(250))
            XCTAssertEqual(hosted.frames.byID[reading], position)
        }
    }

    func testPickingATabGoesBackToTheTop() async throws {
        let hosted = await hostDashboard(tab: .allUsage)
        let first = try XCTUnwrap(hosted.accounts.first)
        try await waitUntil { hosted.frames.byID[first] != nil }
        let top = try XCTUnwrap(hosted.frames.byID[first]).minY
        let scroller = try XCTUnwrap(scrollViews(in: hosted.host).first)
        scroller.contentView.scroll(to: NSPoint(x: 0, y: 120))
        scroller.reflectScrolledClipView(scroller.contentView)
        try await waitUntil { hosted.frames.byID[first].map { $0.minY < top - 50 } == true }

        hosted.popover.dashboardTab = .priority
        try await waitUntil { hosted.frames.byID[first] == nil }
        hosted.popover.dashboardTab = .allUsage
        try await waitUntil { hosted.frames.byID[first].map { abs($0.minY - top) < 1 } == true }
    }

    func testRunningOutHasItsHeaderAboveAllClear() throws {
        let provider = Provider(id: "claude@1", kind: .claude, accountLabel: "Personal")
        func line(_ title: String, used: Double) -> DashboardLine {
            let data = WidgetData(title: title, kind: .percent, used: used, limit: 100)
            return DashboardLine(provider, data)
        }
        let session = line("Session", used: 10)
        func render(_ board: PriorityBoard) throws -> (rep: NSBitmapImageRep, scale: CGFloat) {
            let list = PriorityBoardList(board: board, now: Date())
                .frame(width: PanelMetrics.width - 2 * PanelMetrics.margin)
                .background(Color.white)
                .environment(\.colorScheme, .light)
            let (_, host) = show(list, in: .borderless)
            let rep = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
            host.cacheDisplay(in: host.bounds, to: rep)
            return (rep, CGFloat(rep.pixelsWide) / host.bounds.width)
        }
        func inked(_ shot: (rep: NSBitmapImageRep, scale: CGFloat), from top: CGFloat, to bottom: CGFloat) -> Bool {
            stride(from: max(0, top), to: bottom, by: 1).contains { y in
                stride(from: CGFloat(4), to: 120, by: 1).contains { x in
                    let color = shot.rep.colorAt(x: Int(x * shot.scale), y: Int(y * shot.scale))!.usingColorSpace(.deviceRGB)!
                    return color.brightnessComponent < 0.85
                }
            }
        }
        func checkTop(_ shot: (rep: NSBitmapImageRep, scale: CGFloat)) throws -> CGFloat {
            let rows = 0..<shot.rep.pixelsHigh
            let top = try XCTUnwrap(rows.first { y in
                (Int(4 * shot.scale)..<Int(40 * shot.scale)).contains { x in
                    let color = shot.rep.colorAt(x: x, y: y)!.usingColorSpace(.deviceRGB)!
                    return color.greenComponent - max(color.redComponent, color.blueComponent) > 0.3
                }
            }, "no All Clear row")
            return CGFloat(top) / shot.scale
        }

        let alone = PriorityBoard.make(accounts: [DashboardAccount(provider: provider, lines: [session])], now: Date())
        XCTAssertEqual(alone.summary, .allClear)
        let aloneShot = try render(alone)
        XCTAssertTrue(inked(aloneShot, from: 0, to: 14), "no header above the lone All Clear")

        XCTAssertLessThan(CGFloat(aloneShot.rep.pixelsHigh) / aloneShot.scale - (try checkTop(aloneShot)), 46)

        let used = line("Weekly", used: 100)
        let between = PriorityBoard.make(accounts: [DashboardAccount(provider: provider, lines: [session, used])], now: Date())
        XCTAssertTrue(between.showsClearRow)
        XCTAssertEqual(between.usedUp.map(\.id), [used.id])
        let shot = try render(between)
        let check = try checkTop(shot)
        XCTAssertTrue(inked(shot, from: check - 32, to: check - 20), "no Running Out header above All Clear")
    }

    func testUsedUpIsAlwaysTheLastSection() async throws {
        useAccessibilityTree()
        let now = Date()
        let claude = Provider(id: "claude@1", kind: .claude, accountLabel: "Personal")
        let chatGPT = Provider(id: "codex@1", kind: .codex, accountLabel: "ChatGPT")
        let grok = Provider(id: "grok@1", kind: .grok, accountLabel: "Work")
        func line(_ provider: Provider, _ title: String, used: Double, resetsIn: TimeInterval) -> DashboardLine {
            var data = WidgetData(title: title, kind: .percent, used: used, limit: 100)
            data.resetsAt = now.addingTimeInterval(resetsIn)
            data.periodDurationMs = MetricPeriod.weekMs
            return DashboardLine(provider, data)
        }
        let board = PriorityBoard.make(accounts: [
            DashboardAccount(provider: claude, lines: [line(claude, "Weekly", used: 100, resetsIn: 3600),
                                                       line(claude, "Opus", used: 95, resetsIn: 3 * 86400)]),
            DashboardAccount(provider: chatGPT, lines: [line(chatGPT, "Weekly", used: 10, resetsIn: 6 * 3600)]),
            DashboardAccount(provider: grok, lines: []),
        ], spendFirst: SpendFirst(SpendFirstFixture.rows), health: [
            AccountHealth(providerID: grok.id, outcome: .failed(message: "Sign in again.", recovery: .reconnect, retryAt: nil))
        ], now: now)
        XCTAssertEqual([board.spendFirst.rows.count, board.attention.count, board.needsAttention.count, board.usedUp.count], [17, 1, 1, 1])

        let (window, host) = show(PriorityBoardList(board: board, now: now).frame(width: PanelMetrics.width - 2 * PanelMetrics.margin))
        defer { window.close() }
        func headings(in view: NSView) -> [String] {
            accessibilityNodes(in: view).compactMap { node in
                node.value(forKey: "accessibilityRole") as? String == "AXHeading" ? node.value(forKey: "accessibilityLabel") as? String : nil
            }
        }
        try await waitUntil { headings(in: host).count >= 4 }
        XCTAssertEqual(headings(in: host), ["Spend First", "Running Out", "Needs Attention", "Used Up"])
    }

    func testSkeletonRowsAreTheHeightOfTheRowsThatReplaceThem() {
        let claude = Provider(id: "claude@1", kind: .claude, accountLabel: "Personal")
        let chatGPT = Provider(id: "codex@1", kind: .codex, accountLabel: "robin@example.com")
        func height(_ view: some View, width: CGFloat) -> CGFloat {
            NSHostingView(rootView: view.frame(width: width).environment(\.colorScheme, .light)).fittingSize.height
        }
        let firstLaunch = PriorityBoard.make(
            accounts: [DashboardAccount(provider: claude, lines: []), DashboardAccount(provider: chatGPT, lines: [])], now: Date()
        )
        XCTAssertEqual(height(PriorityBoardList(board: firstLaunch, now: Date()), width: PanelMetrics.width - 2 * PanelMetrics.margin), 2 * 46,
                       "one 46 pt Priority row per account, nothing else")

        let lines = ["Session", "Weekly"].map { title in
            let data = WidgetData(title: title, kind: .percent, used: 40, limit: 100)
            return DashboardLine(chatGPT, data)
        }
        let rowWidth = PanelMetrics.width - 2 * PanelMetrics.margin - 2 * DashboardGrid.cardPadding
        let waiting = DashboardAccountRows(account: DashboardAccount(provider: chatGPT, lines: [], waitingMetricIDs: lines.map(\.id)))
        let read = DashboardAccountRows(account: DashboardAccount(provider: chatGPT, lines: lines))
        XCTAssertEqual(height(waiting, width: rowWidth), height(read, width: rowWidth))
        XCTAssertGreaterThan(height(waiting, width: rowWidth), 2 * DashboardGrid.rowHeight - 1)
    }

}
