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
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal"], clock: clock)
        try await eventually { self.fitsContent(hosted) }
        let dashboard = try XCTUnwrap(scrollViews(in: hosted.host).first)
        let top = hosted.panel.frame.maxY

        withAnimation(Motion.modeSwitch) { hosted.popover.screen = .accounts }
        try await finishSlide(clock, hosted)
        let accounts = try XCTUnwrap(scrollViews(in: hosted.host).first)
        XCTAssertFalse(accounts === dashboard)
        let resting = hosted.panel.frame.height
        let barHeight = accounts.contentInsets.top
        XCTAssertGreaterThan(barHeight, 0)

        withAnimation(Motion.modeSwitch) { hosted.popover.screen = .dashboard }
        try await clock.waitForSlide()
        try await clock.step(to: 0.5)
        try await eventually {
            guard accounts.isDescendant(of: hosted.host) else { return false }
            let frame = hosted.host.convert(accounts.bounds, from: accounts)
            return frame.minX > 0 && frame.minX < hosted.host.bounds.width
                && accounts.contentInsets.top == barHeight
                && hosted.panel.frame.height > resting + 1
        }
        try await finishSlide(clock, hosted)
        XCTAssertFalse(accounts.isDescendant(of: hosted.host))
        XCTAssertEqual(hosted.panel.frame.maxY, top)
    }

    func testCustomizeKeepsTheDashboardAndItsFooterInPlace() async throws {
        useAccessibilityTree()
        let hosted = try await openWithController(accounts: ["Personal", "Work"])
        try await eventually { hosted.dataStore.refreshingProviderIDs.isEmpty && self.fitsContent(hosted) }
        let dashboard = try XCTUnwrap(scrollViews(in: hosted.host).first)
        let frame = hosted.panel.frame
        let content = contentHeight(hosted.host)
        let log = HeightLog(hosted.panel)
        let slideID = hosted.popover.screenSlideID
        for editing in [true, false] {
            hosted.popover.isCustomizingMenuBar = editing
            try await waitForCustomizeButton(editing: editing, hosted)
            try await Task.sleep(for: .milliseconds(400))
            XCTAssertEqual(hosted.popover.screenSlideID, slideID)
            XCTAssertTrue(scrollViews(in: hosted.host).first === dashboard)
            XCTAssertGreaterThan(dashboard.contentInsets.bottom, 0)
            XCTAssertEqual(contentHeight(hosted.host), content)
            XCTAssertEqual(hosted.panel.frame, frame)
            XCTAssertTrue(log.heights.isEmpty, "The footer moved through \(log.heights)")
        }
    }

    func testSwitchingToPriorityEndsCustomizationAndRestoresTheNormalTabHeight() async throws {
        useAccessibilityTree()
        let hosted = try await openWithController(accounts: ["Personal", "Work"])
        try await eventually { hosted.dataStore.refreshingProviderIDs.isEmpty && self.fitsContent(hosted) }
        let allUsage = hosted.panel.frame
        hosted.popover.isCustomizingMenuBar = true
        try await waitForCustomizeButton(editing: true, hosted)
        hosted.popover.dashboardTab = .priority
        try await eventually { hosted.panel.frame != allUsage && self.fitsContent(hosted) }
        XCTAssertFalse(hosted.popover.isCustomizingMenuBar)
        hosted.popover.dashboardTab = .allUsage
        try await eventually { hosted.panel.frame == allUsage && self.fitsContent(hosted) }
        XCTAssertFalse(hosted.popover.isCustomizingMenuBar)
    }

    func testAnOverTallDashboardRestsAtTheCap() async throws {
        let visible = try XCTUnwrap(NSScreen.main).visibleFrame
        let hosted = try await openWithController(accounts: (0...Int(visible.height / 80)).map { "Account \($0)" })
        let cap = floor(visible.height * 0.85)
        try await eventually {
            guard let height = self.contentHeight(hosted.host) else { return false }
            return height > cap && abs(hosted.panel.frame.height - cap) <= 1
        }
    }

    func testATabSwitchResizesThePanelInOneStep() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal", "Work", "Team"], clock: clock)
        try await eventually { hosted.dataStore.refreshingProviderIDs.isEmpty && self.fitsContent(hosted) }
        let from = hosted.popover.dashboardTab
        let to: DashboardTab = from == .priority ? .allUsage : .priority
        try await clock.waitForSleep()
        try await clock.advance(by: .milliseconds(300))
        let start = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)

        let segmentWidth = (PanelMetrics.width - 2 * PanelMetrics.margin) / 2
        let index = CGFloat(DashboardTab.allCases.firstIndex(of: to) ?? 0)
        click(CGPoint(x: PanelMetrics.margin + segmentWidth * (index + 0.5), y: PanelMetrics.margin + 14), hosted.panel, hosted.host)
        try await eventually { hosted.popover.dashboardTab == to && abs(hosted.panel.frame.height - start) > 1 && self.fitsContent(hosted) }
        try await Task.sleep(for: .milliseconds(700))

        XCTAssertNil(clock.requested, "a tab switch started a slide")
        XCTAssertEqual(log.heights.count, 1, "the panel animated through \(log.heights)")
    }

    func testAScreenSlideEndsAtTheNavigationPace() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal"], clock: clock)
        try await eventually { self.fitsContent(hosted) }

        hosted.popover.toggle(.accounts)
        try await clock.waitForSlide()
        XCTAssertEqual(clock.requested, Motion.navigation)
        XCTAssertEqual(Motion.navigation, .easeInOut(duration: 0.25))
        try await clock.step(to: 0.5)
        try await eventually { scrollViews(in: hosted.host).count == 2 }
        try await clock.finish()
        try await eventually { scrollViews(in: hosted.host).count == 1 }
    }

    func testAHeightCorrectedMidSlideNeverOvershoots() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal", "Work"], clock: clock)
        try await eventually { self.fitsContent(hosted) }
        for _ in 1...2 {
            hosted.popover.toggle(.accounts)
            try await finishSlide(clock, hosted)
        }

        let start = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)
        hosted.popover.toggle(.accounts)
        try await clock.waitForSlide()
        try await clock.step(to: 0.3)
        let target = PanelHeightModifier.presented.target
        await hosted.addAccount("Team")
        try await eventually { PanelHeightModifier.presented.target != target }
        try await clock.step(to: 0.6)
        try await finishSlide(clock, hosted)

        assertMovesOnce(log.heights, from: start, to: hosted.panel.frame.height)
    }

    func testASlideStartedRightAfterOpeningAnimates() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal", "Work"], clock: clock)
        try await eventually { abs(hosted.panel.frame.height - PanelHeightController.defaultHeight) > 1 }
        try await clock.waitForSleep()
        XCTAssertEqual(clock.sleeps, [.milliseconds(300)])

        let start = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)
        let dashboard = PanelHeightModifier.presented.target
        hosted.popover.toggle(.accounts)
        try await clock.waitForSlide()
        try await clock.step(to: 0.05)
        try await eventually { PanelHeightModifier.presented.target != dashboard }
        let accounts = PanelHeightModifier.presented.target
        await hosted.addAccount("Team")
        try await eventually { PanelHeightModifier.presented.target != accounts }
        let corrected = log.heights.count
        for step in 1..<10 { try await clock.step(to: Double(step) / 10) }
        try await finishSlide(clock, hosted)

        XCTAssertGreaterThan(log.heights.count - corrected, 3, "the panel jumped: \(log.heights)")
        assertMovesOnce(log.heights, from: start, to: hosted.panel.frame.height)
    }

    func testAnAccountOpenedAfterTheOpeningWindowAnimates() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal"], screen: .accounts, clock: clock)
        try await finishSlide(clock, hosted)
        try await clock.releaseSleeps()
        let id = try XCTUnwrap(hosted.accounts.first).cardID

        let start = hosted.panel.frame.height
        let log = HeightLog(hosted.panel)
        let target = PanelHeightModifier.presented.target
        hosted.popover.customizeProviderID = id
        try await clock.waitForSlide()
        try await eventually { PanelHeightModifier.presented.target != target }
        try await runSlide(clock, hosted)

        XCTAssertGreaterThan(log.heights.count, 3, "the panel jumped: \(log.heights)")
        assertMovesOnce(log.heights, from: start, to: hosted.panel.frame.height)
    }

    func testTheDefaultSlideClockIsOneSharedInstance() {
        let first = EnvironmentValues()
        let second = EnvironmentValues()
        XCTAssertTrue(first.slideClock === second.slideClock)
        XCTAssertTrue(first.slideClock === SystemSlideClock.shared)
    }

    func testSystemClockForwardsTheNavigationAnimationAndCompletes() async throws {
        let observed = TestSwitch<Animation?>(nil)
        var binding: Binding<CGFloat>?
        var completed = false
        _ = show(SlideProgressProbe(observed: observed) { binding = $0 }, size: CGSize(width: 20, height: 20))
        try await eventually { binding != nil }
        let progress = try XCTUnwrap(binding)

        SystemSlideClock.shared.run(progress, to: 1, animation: Motion.navigation) { completed = true }

        try await eventually { completed }
        XCTAssertEqual(progress.wrappedValue, 1)
        XCTAssertEqual(observed.value, .easeInOut(duration: 0.25))
    }

    func testSystemClockDoesNotSleepLessThanRequested() async throws {
        let duration: Duration = .milliseconds(100)
        let start = ContinuousClock.now
        try await SystemSlideClock.shared.sleep(for: duration)
        XCTAssertGreaterThanOrEqual(ContinuousClock.now - start, duration)
    }

    func testOpeningWindowExpiresAfter300MillisecondsWithoutChangingScreens() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal", "Work"], screen: .accounts, clock: clock)
        try await clock.waitForSleep()
        try await clock.waitForSlide()
        try await clock.step(to: 0.5)
        let slideID = hosted.popover.screenSlideID
        try await clock.advance(by: .milliseconds(299))
        var target = PanelHeightModifier.presented.target
        await hosted.addAccount("Team")
        try await eventually { PanelHeightModifier.presented.target != target }
        try await eventually { abs(hosted.panel.frame.height - PanelHeightModifier.presented.target) <= 1 }
        XCTAssertEqual(hosted.popover.screenSlideID, slideID)

        try await clock.advance(by: .milliseconds(1))
        let before = hosted.panel.frame.height
        target = PanelHeightModifier.presented.target
        await hosted.addAccount("Other")
        try await eventually { PanelHeightModifier.presented.target != target }
        XCTAssertEqual(hosted.popover.screenSlideID, slideID)
        XCTAssertEqual(hosted.panel.frame.height, before, accuracy: 1)
        try await runSlide(clock, hosted)
        XCTAssertNotEqual(hosted.panel.frame.height, before, accuracy: 1)
    }

    func testOpeningAnAccountNeverReversesDirection() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal"], clock: clock)
        try await eventually { self.fitsContent(hosted) }
        hosted.popover.toggle(.accounts)
        try await finishSlide(clock, hosted)
        let page = try XCTUnwrap(scrollViews(in: hosted.host).first)
        let footer = page.contentInsets.bottom
        XCTAssertGreaterThan(footer, 0)
        let id = try XCTUnwrap(hosted.accounts.first).cardID

        let list = hosted.panel.frame.height
        var log = HeightLog(hosted.panel)
        var insets = BottomInsetLog(page)
        var target = PanelHeightModifier.presented.target
        hosted.popover.customizeProviderID = id
        try await clock.waitForSlide()
        try await eventually { PanelHeightModifier.presented.target != target && !insets.values.isEmpty }
        XCTAssertEqual(page.contentInsets.bottom, 0, "the footer's space is waiting for the slide")
        try await runSlide(clock, hosted)
        let account = hosted.panel.frame.height
        XCTAssertGreaterThan(abs(account - list), 20)
        XCTAssertEqual(insets.values, [0], "the footer's space animated away")
        assertMovesOnce(log.heights, from: list, to: account)

        log = HeightLog(hosted.panel)
        insets = BottomInsetLog(page)
        target = PanelHeightModifier.presented.target
        hosted.popover.back()
        try await clock.waitForSlide()
        try await eventually { PanelHeightModifier.presented.target != target && !insets.values.isEmpty }
        XCTAssertEqual(page.contentInsets.bottom, footer, "the footer's space is waiting for the slide")
        try await runSlide(clock, hosted)
        XCTAssertEqual(hosted.panel.frame.height, list, accuracy: 1)
        XCTAssertEqual(insets.values, [footer], "the footer's space animated in")
        assertMovesOnce(log.heights, from: account, to: hosted.panel.frame.height)
    }

    func testGoingBackMidPushTurnsAroundWhereThePanelIs() async throws {
        let clock = manualSlideClock()
        let hosted = try await openWithController(accounts: ["Personal"], clock: clock)
        try await eventually { self.fitsContent(hosted) }
        hosted.popover.toggle(.accounts)
        try await finishSlide(clock, hosted)
        let list = hosted.panel.frame.height
        let id = try XCTUnwrap(hosted.accounts.first).cardID

        let listTarget = PanelHeightModifier.presented.target
        hosted.popover.customizeProviderID = id
        try await clock.waitForSlide()
        try await eventually { PanelHeightModifier.presented.target != listTarget }
        let accountTarget = PanelHeightModifier.presented.target
        try await clock.step(to: 0.5)
        try await eventually { hosted.panel.frame.height > list + 40 }
        let turn = hosted.panel.frame.height
        XCTAssertLessThan(turn, accountTarget - 1, "the push had already landed")
        let log = HeightLog(hosted.panel)
        clock.forgetRequest()
        hosted.popover.back()
        try await clock.waitForSlide()
        try await eventually { PanelHeightModifier.presented.target != accountTarget }
        try await clock.step(to: 0)
        XCTAssertEqual(hosted.panel.frame.height, turn, accuracy: 1, "the panel jumped as it turned around")
        try await runSlide(clock, hosted)

        let first = try XCTUnwrap(log.heights.first)
        XCTAssertLessThan(first - turn, 20, "the panel jumped from \(turn) to \(first)")
        XCTAssertEqual(hosted.panel.frame.height, list, accuracy: 1)
        assertMovesOnce(Array(log.heights.dropFirst()), from: first, to: list)
    }

    func testOpeningOnAnotherScreenTakesItsHeightInOneStep() async throws {
        let clock = manualSlideClock()
        let log = HeightLog(nil)
        let hosted = try await openWithController(accounts: ["Personal", "Work"], screen: .accounts, log: log, clock: clock)
        try await clock.waitForSleep()
        try await clock.waitForSlide()
        let target = PanelHeightModifier.presented.target
        await hosted.addAccount("Team")
        try await eventually { PanelHeightModifier.presented.target != target }
        try await runSlide(clock, hosted)

        XCTAssertEqual(hosted.accounts.count, 3)
        XCTAssertLessThanOrEqual(log.heights.count, 2, "the panel animated open: \(log.heights)")
    }

    private func eventually(_ condition: @MainActor () -> Bool, file: StaticString = #filePath, line: UInt = #line) async throws {
        try await waitUntil(timeout: .hangGuard, condition, file: file, line: line)
    }

    private func finishSlide(_ clock: ManualSlideClock, _ hosted: HostedPopover) async throws {
        try await clock.waitForSlide()
        try await clock.finish()
        try await eventually { scrollViews(in: hosted.host).count == 1 && self.fitsContent(hosted) }
        try await Task.sleep(for: .milliseconds(400))
    }

    private func runSlide(_ clock: ManualSlideClock, _ hosted: HostedPopover) async throws {
        for fraction in [0.25, 0.5, 0.75] { try await clock.step(to: fraction) }
        try await finishSlide(clock, hosted)
    }

    private func waitForCustomizeButton(editing: Bool, _ hosted: HostedPopover) async throws {
        let label = editing ? "Done" : "Customize Menu Bar"
        try await eventually {
            hosted.host.layoutSubtreeIfNeeded()
            return self.accessibilityTexts(in: hosted.host).contains(label)
        }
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

private struct SlideProgressProbe: View {
    @State private var progress: CGFloat = 0
    let observed: TestSwitch<Animation?>
    let ready: (Binding<CGFloat>) -> Void

    var body: some View {
        Color.clear
            .offset(x: progress)
            .transaction(value: progress) { observed.value = $0.animation }
            .onAppear { ready($progress) }
    }
}

@MainActor
private final class BottomInsetLog {
    private(set) var values: [CGFloat] = []
    private var last: CGFloat
    private var observation: NSKeyValueObservation?

    init(_ scroll: NSScrollView) {
        last = scroll.contentInsets.bottom
        observation = scroll.observe(\.contentInsets) { [weak self] scroll, _ in
            MainActor.assumeIsolated { self?.record(scroll.contentInsets.bottom) }
        }
    }

    private func record(_ inset: CGFloat) {
        guard inset != last else { return }
        last = inset
        values.append(inset)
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
