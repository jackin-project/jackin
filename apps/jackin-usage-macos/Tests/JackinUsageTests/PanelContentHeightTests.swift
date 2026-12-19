// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class PanelContentHeightTests: QuietWindowTestCase {
    func testThePanelFitsAccountsAndGrowsWithTheSlideBackToTheDashboard() async throws {
        let hosted = try await openWithController(accounts: ["Personal"])
        try await waitUntil { self.fitsContent(hosted) }
        let dashboard = try XCTUnwrap(scrollViews(in: hosted.host).first)
        let top = hosted.panel.frame.maxY

        withAnimation(Motion.modeSwitch) { hosted.popover.screen = .accounts }
        try await waitUntil {
            self.fitsContent(hosted) && scrollViews(in: hosted.host).first !== dashboard
        }
        let accounts = try XCTUnwrap(scrollViews(in: hosted.host).first)
        let resting = hosted.panel.frame.height
        let barHeight = accounts.contentInsets.top
        XCTAssertGreaterThan(barHeight, 0)

        withAnimation(Motion.modeSwitch) { hosted.popover.screen = .dashboard }
        try await waitUntil {
            guard accounts.isDescendant(of: hosted.host) else { return false }
            let frame = hosted.host.convert(accounts.bounds, from: accounts)
            return frame.minX > 0 && frame.minX < hosted.host.bounds.width
                && accounts.contentInsets.top == barHeight
                && hosted.panel.frame.height > resting + 1
        }
        try await waitUntil { !accounts.isDescendant(of: hosted.host) && self.fitsContent(hosted) }
        XCTAssertEqual(hosted.panel.frame.maxY, top)
    }

    func testCustomizeKeepsTheDashboardAndItsFooterInPlace() async throws {
        let hosted = try await openWithController(accounts: ["Personal", "Work"])
        try await waitUntil(timeout: .seconds(10)) { hosted.dataStore.refreshingProviderIDs.isEmpty && self.fitsContent(hosted) }
        let dashboard = try XCTUnwrap(scrollViews(in: hosted.host).first)
        let frame = hosted.panel.frame
        let log = HeightLog(hosted.panel)
        let slideID = hosted.popover.screenSlideID
        for editing in [true, false] {
            hosted.popover.isCustomizingMenuBar = editing
            try await settle(hosted)
            XCTAssertEqual(hosted.popover.screenSlideID, slideID)
            XCTAssertTrue(scrollViews(in: hosted.host).first === dashboard)
            XCTAssertGreaterThan(dashboard.contentInsets.bottom, 0)
            XCTAssertEqual(hosted.panel.frame, frame)
            XCTAssertTrue(log.heights.isEmpty, "The footer moved through \(log.heights)")
        }
    }

    func testSwitchingToPriorityEndsCustomizationAndRestoresTheNormalTabHeight() async throws {
        let hosted = try await openWithController(accounts: ["Personal", "Work"])
        try await waitUntil(timeout: .seconds(10)) { hosted.dataStore.refreshingProviderIDs.isEmpty && self.fitsContent(hosted) }
        let allUsage = hosted.panel.frame
        hosted.popover.isCustomizingMenuBar = true
        try await settle(hosted)
        hosted.popover.dashboardTab = .priority
        try await waitUntil { hosted.panel.frame != allUsage && self.fitsContent(hosted) }
        XCTAssertFalse(hosted.popover.isCustomizingMenuBar)
        hosted.popover.dashboardTab = .allUsage
        try await waitUntil { hosted.panel.frame == allUsage && self.fitsContent(hosted) }
        XCTAssertFalse(hosted.popover.isCustomizingMenuBar)
    }

    func testAnOverTallDashboardRestsAtTheCap() async throws {
        let visible = try XCTUnwrap(NSScreen.main).visibleFrame
        let hosted = try await openWithController(accounts: (0...Int(visible.height / 80)).map { "Account \($0)" })
        let cap = floor(visible.height * 0.85)
        try await waitUntil {
            guard let height = self.contentHeight(hosted.host) else { return false }
            return height > cap && abs(hosted.panel.frame.height - cap) <= 1
        }
    }

    func testATabSwitchResizesThePanelInOneStep() async throws {
        let hosted = try await openWithController(accounts: ["Personal", "Work", "Team"])
        try await waitUntil(timeout: .seconds(10)) { hosted.dataStore.refreshingProviderIDs.isEmpty && self.fitsContent(hosted) }
        let from = hosted.popover.dashboardTab
        let to: DashboardTab = from == .priority ? .allUsage : .priority
        let start = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)

        let segmentWidth = (PanelMetrics.width - 2 * PanelMetrics.margin) / 2
        let index = CGFloat(DashboardTab.allCases.firstIndex(of: to) ?? 0)
        click(CGPoint(x: PanelMetrics.margin + segmentWidth * (index + 0.5), y: PanelMetrics.margin + 14), hosted.panel, hosted.host)
        try await waitUntil { hosted.popover.dashboardTab == to && abs(hosted.panel.frame.height - start) > 1 }
        try await Task.sleep(for: .milliseconds(700))
        try await waitUntil { self.fitsContent(hosted) }

        XCTAssertEqual(log.heights.count, 1, "the panel animated through \(log.heights)")
    }

    func testAScreenSlideEndsAtTheNavigationPace() async throws {
        let clock = ManualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal"], clock: clock)
        try await waitUntil { self.fitsContent(hosted) }

        hosted.popover.toggle(.accounts)
        try await waitUntil { clock.current != nil }
        XCTAssertTrue(clock.current?.animation == Motion.navigation)
        try await clock.step(to: 0.5)
        try await waitUntil { scrollViews(in: hosted.host).count == 2 }
        try await clock.finish()
        try await waitUntil { scrollViews(in: hosted.host).count == 1 }
    }

    func testAHeightCorrectedMidSlideNeverOvershoots() async throws {
        let clock = ManualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal", "Work"], clock: clock)
        try await waitUntil { self.fitsContent(hosted) }
        for _ in 1...2 {
            hosted.popover.toggle(.accounts)
            try await finishSlide(clock, hosted)
        }

        let start = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)
        hosted.popover.toggle(.accounts)
        try await waitUntil { clock.current != nil }
        try await clock.step(to: 0.3)
        try await waitUntil { scrollViews(in: hosted.host).count == 2 }
        let pages = pageHeights(hosted)
        hosted.addAccount("Team")
        try await waitUntil { self.pageHeights(hosted) != pages }
        try await clock.step(to: 0.6)
        try await finishSlide(clock, hosted)

        assertMovesOnce(log.heights, from: start, to: hosted.panel.frame.height)
    }

    func testASlideStartedRightAfterOpeningAnimates() async throws {
        let clock = ManualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal", "Work"], clock: clock)
        try await waitUntil { abs(hosted.panel.frame.height - PanelHeightController.defaultHeight) > 1 }
        XCTAssertEqual(clock.sleeps, [.milliseconds(300)])

        let start = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)
        hosted.popover.toggle(.accounts)
        try await waitUntil { clock.current != nil }
        try await clock.step(to: 0.05)
        try await waitUntil { scrollViews(in: hosted.host).count == 2 }
        let pages = pageHeights(hosted)
        hosted.addAccount("Team")
        try await waitUntil { self.pageHeights(hosted) != pages }
        let corrected = log.heights.count
        for step in 1..<10 { try await clock.step(to: CGFloat(step) / 10) }
        try await finishSlide(clock, hosted)

        XCTAssertGreaterThan(log.heights.count - corrected, 3, "the panel jumped: \(log.heights)")
        assertMovesOnce(log.heights, from: start, to: hosted.panel.frame.height)
    }

    func testOpeningAnAccountNeverReversesDirection() async throws {
        let hosted = try await openWithController(accounts: ["Personal"])
        try await waitUntil { self.fitsContent(hosted) }
        hosted.popover.toggle(.accounts)
        try await settle(hosted)
        let page = try XCTUnwrap(scrollViews(in: hosted.host).first)
        let footer = page.contentInsets.bottom
        XCTAssertGreaterThan(footer, 0)
        let id = try XCTUnwrap(hosted.accounts.first).cardID

        let list = hosted.panel.frame.height
        var log = HeightLog(hosted.panel)
        hosted.popover.customizeProviderID = id
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(page.contentInsets.bottom, 0, "the footer's space is still animating away")
        try await settle(hosted)
        let account = hosted.panel.frame.height
        XCTAssertGreaterThan(abs(account - list), 20)
        assertMovesOnce(log.heights, from: list, to: account)

        log = HeightLog(hosted.panel)
        hosted.popover.back()
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(page.contentInsets.bottom, footer, "the footer's space is still animating in")
        try await settle(hosted)
        XCTAssertEqual(hosted.panel.frame.height, list, accuracy: 1)
        assertMovesOnce(log.heights, from: account, to: hosted.panel.frame.height)
    }

    func testGoingBackMidPushTurnsAroundWhereThePanelIs() async throws {
        let hosted = try await openWithController(accounts: ["Personal"])
        try await waitUntil { self.fitsContent(hosted) }
        hosted.popover.toggle(.accounts)
        try await settle(hosted)
        let list = hosted.panel.frame.height
        let id = try XCTUnwrap(hosted.accounts.first).cardID

        hosted.popover.customizeProviderID = id
        try await waitUntil { hosted.panel.frame.height > list + 40 }
        let turn = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)
        hosted.popover.back()
        try await settle(hosted)

        let first = try XCTUnwrap(log.heights.first)
        XCTAssertLessThan(first - turn, 20, "the panel jumped from \(turn) to \(first)")
        XCTAssertEqual(hosted.panel.frame.height, list, accuracy: 1)
        assertMovesOnce(Array(log.heights.dropFirst()), from: first, to: list)
    }

    func testOpeningOnAnotherScreenTakesItsHeightInOneStep() async throws {
        let log = HeightLog(nil)
        let hosted = try await openWithController(accounts: ["Personal", "Work"], screen: .accounts, log: log)
        hosted.addAccount("Team")
        try await settle(hosted)

        XCTAssertLessThanOrEqual(log.heights.count, 2, "the panel animated open: \(log.heights)")
    }

    private func settle(_ hosted: HostedPopover) async throws {
        try await Task.sleep(for: .milliseconds(400))
        try await waitUntil { scrollViews(in: hosted.host).count == 1 && self.fitsContent(hosted) }
    }

    private func finishSlide(_ clock: ManualSlideClock, _ hosted: HostedPopover) async throws {
        try await waitUntil { clock.current != nil }
        try await clock.finish()
        try await waitUntil { scrollViews(in: hosted.host).count == 1 && self.fitsContent(hosted) }
    }

    private func pageHeights(_ hosted: HostedPopover) -> [CGFloat] {
        scrollViews(in: hosted.host).map { $0.documentView?.frame.height ?? 0 }
    }

    private func assertMovesOnce(_ heights: [CGFloat], from start: CGFloat, to end: CGFloat, file: StaticString = #filePath, line: UInt = #line) {
        let path = [start] + heights
        let direction: CGFloat = end >= start ? 1 : -1
        XCTAssertGreaterThan(heights.count, 0, "the panel never resized", file: file, line: line)
        XCTAssertEqual(path.last ?? start, end, accuracy: 1, file: file, line: line)
        for (from, to) in zip(path, path.dropFirst()) where (to - from) * direction < -1 {
            XCTFail("the panel turned back from \(from) to \(to) on its way to \(end): \(path)", file: file, line: line)
            return
        }
    }

    private func fitsContent(_ hosted: HostedPopover) -> Bool {
        guard let height = contentHeight(hosted.host) else { return false }
        return abs(hosted.panel.frame.height - height) <= 1
    }

    private func contentHeight(_ host: NSView) -> CGFloat? {
        let pages = scrollViews(in: host)
        guard pages.count == 1, let page = pages.first, let document = page.documentView else { return nil }
        return (document.frame.height + page.contentInsets.top + page.contentInsets.bottom).rounded()
    }

    private func openWithController(accounts: [String], screen: PopoverScreen? = nil, log: HeightLog? = nil, clock: (any SlideClock)? = nil) async throws -> HostedPopover {
        let hosted = try await hostPopover(accounts: accounts, slideClock: clock)
        let popover = hosted.popover
        let controller = PanelHeightController(
            panel: hosted.panel, defaults: hosted.defaults, currentPage: { PanelPage(popover.screen, tab: popover.dashboardTab) }
        )
        controller.installBridge()
        addTeardownBlock { withExtendedLifetime(controller) {} }
        let visible = try XCTUnwrap(NSScreen.main).visibleFrame
        let button = NSRect(x: visible.minX + 100, y: (NSScreen.screens.map(\.frame.maxY).max() ?? 0) + 3_000, width: 20, height: 20)
        hosted.host.layoutSubtreeIfNeeded()
        if let screen { popover.screen = screen }
        controller.prepareForOpening(below: button, page: PanelPage(popover.screen, tab: .priority))
        log?.watch(hosted.panel)
        hosted.open()
        XCTAssertEqual(hosted.panel.frame.maxY, (button.minY - PanelGeometry.topGap).rounded(.down))
        XCTAssertFalse(NSScreen.screens.contains { $0.frame.intersects(hosted.panel.frame) })
        return hosted
    }
}

@MainActor
private final class HeightLog {
    private(set) var heights: [CGFloat] = []
    nonisolated(unsafe) private var observer: NSObjectProtocol?

    init(_ panel: NSWindow?) {
        if let panel { watch(panel) }
    }

    func watch(_ panel: NSWindow) {
        observer = NotificationCenter.default.addObserver(forName: NSWindow.didResizeNotification, object: panel, queue: nil) { [weak self] _ in
            MainActor.assumeIsolated { self?.heights.append(panel.frame.height) }
        }
    }

    deinit {
        if let observer { NotificationCenter.default.removeObserver(observer) }
    }
}
