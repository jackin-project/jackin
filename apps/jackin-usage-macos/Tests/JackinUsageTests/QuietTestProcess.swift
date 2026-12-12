// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

enum QuietTestProcess {
    static let focusTestsRequested = ProcessInfo.processInfo.environment["JACKIN_USAGE_FOCUS_TESTS"] == "1"

    @MainActor private static var installed = false

    @MainActor
    static func install() {
        guard !installed else { return }
        installed = true
        guard !focusTestsRequested else { return }
        NSApplication.shared.setActivationPolicy(.prohibited)
    }

    static func requireFocus() throws {
        guard focusTestsRequested else {
            throw XCTSkip("needs the keyboard: run with JACKIN_USAGE_FOCUS_TESTS=1")
        }
    }

    @MainActor
    static func show(_ window: NSWindow, in testCase: XCTestCase, file: StaticString = #filePath, line: UInt = #line) {
        let screens = NSScreen.screens.map(\.frame)
        let origin = NSPoint(x: (screens.map(\.maxX).max() ?? 0) + 1_000, y: (screens.map(\.maxY).max() ?? 0) + 1_000)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        window.alphaValue = 0
        window.setFrameOrigin(origin)
        window.orderFrontRegardless()
        XCTAssertFalse(screens.contains { $0.intersects(window.frame) }, "the window sits on a screen at \(window.frame)", file: file, line: line)
        XCTAssertFalse(window.isKeyWindow, "showing the window made it key", file: file, line: line)
        XCTAssertFalse(NSApp.isActive, "showing the window activated the process", file: file, line: line)
        testCase.addTeardownBlock { @MainActor in
            window.attachedSheet.map { window.endSheet($0) }
            window.close()
        }
    }

    @MainActor
    static func onAScreen(_ window: NSWindow) -> Bool {
        window.isVisible && window.alphaValue > 0 && NSScreen.screens.contains { $0.frame.intersects(window.frame) }
    }

    @MainActor
    static func intrusion() -> String? {
        if NSApp.isActive { return "the process active" }
        if let key = NSApp.keyWindow { return "\(type(of: key)) key" }
        if let seen = NSApp.windows.first(where: onAScreen) { return "\(type(of: seen)) on a screen at \(seen.frame)" }
        return nil
    }

    @MainActor private static var sampler: Timer?
    @MainActor private static var noticed: String?

    @MainActor
    fileprivate static func startSampling() {
        noticed = nil
        sampler = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { _ in
            MainActor.assumeIsolated {
                if noticed == nil { noticed = intrusion() }
            }
        }
    }

    @MainActor
    fileprivate static func stopSampling() -> String? {
        sampler?.invalidate()
        sampler = nil
        let taken = intrusion().map { "left \($0)" } ?? noticed.map { "had \($0)" }
        NSApp.keyWindow?.resignKey()
        NSApp.deactivate()
        return taken
    }
}

@MainActor
class QuietWindowTestCase: XCTestCase {
    override class func setUp() {
        super.setUp()
        MainActor.assumeIsolated { QuietTestProcess.install() }
    }

    override func setUp() {
        super.setUp()
        if !QuietTestProcess.focusTestsRequested { MainActor.assumeIsolated { QuietTestProcess.startSampling() } }
    }

    override func tearDown() {
        if !QuietTestProcess.focusTestsRequested, let taken = MainActor.assumeIsolated({ QuietTestProcess.stopSampling() }) {
            XCTFail("the test \(taken), which takes the keyboard from whoever is typing")
        }
        super.tearDown()
    }
}

enum QuietHost {
    case panel
    case titled
    case borderless
}

@MainActor
extension XCTestCase {
    func waitUntil(
        timeout: Duration = .seconds(2), _ condition: @MainActor () -> Bool,
        file: StaticString = #filePath, line: UInt = #line
    ) async throws {
        let deadline = ContinuousClock.now + timeout
        while !condition() {
            guard ContinuousClock.now < deadline else {
                XCTFail("Timed out waiting", file: file, line: line)
                return
            }
            try await Task.sleep(for: .milliseconds(10))
        }
    }
}

@MainActor
extension QuietWindowTestCase {
    func show(
        _ content: some View,
        in kind: QuietHost = .panel,
        appearance: NSAppearance.Name = .aqua,
        size: CGSize? = nil,
        file: StaticString = #filePath,
        line: UInt = #line
    ) -> (window: NSWindow, host: NSView) {
        let host = NSHostingView(rootView: content)
        host.frame = NSRect(origin: .zero, size: size ?? host.fittingSize)
        let window: NSWindow = switch kind {
        case .panel: QuietMenuBarPanel(contentRect: host.frame)
        case .titled: QuietWindow(contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
        case .borderless: QuietWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        }
        window.acceptsMouseMovedEvents = true
        window.appearance = NSAppearance(named: appearance)
        window.contentView = host
        QuietTestProcess.show(window, in: self, file: file, line: line)
        host.layoutSubtreeIfNeeded()
        return (window, host)
    }

    func useAccessibilityTree() {
        NSApplication.shared.setValue(true, forKey: "accessibilityEnhancedUserInterface")
        addTeardownBlock { @MainActor in NSApplication.shared.setValue(false, forKey: "accessibilityEnhancedUserInterface") }
    }

    func pixels(of host: NSView) throws -> Data {
        host.layoutSubtreeIfNeeded()
        let rep = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        return try XCTUnwrap(rep.representation(using: .png, properties: [:]))
    }
}

@MainActor
func accessibilityNodes(in element: Any) -> [NSObject] {
    guard let node = element as? NSObject else { return [] }
    guard node.value(forKey: "accessibilityRole") as? String != NSAccessibility.Role.textField.rawValue else { return [node] }
    return [node] + (node.value(forKey: "accessibilityChildren") as? [Any] ?? []).flatMap(accessibilityNodes)
}

final class ReorderFrames {
    var byID: [String: CGRect] = [:]
}

final class QuietWindow: NSWindow, NSWindowDelegate {
    override init(contentRect: NSRect, styleMask style: NSWindow.StyleMask, backing backingStoreType: NSWindow.BackingStoreType, defer flag: Bool) {
        super.init(contentRect: contentRect, styleMask: style, backing: backingStoreType, defer: flag)
        animationBehavior = .none
        delegate = self
    }

    override var canBecomeKey: Bool { false }
    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }

    func window(_ window: NSWindow, willPositionSheet sheet: NSWindow, using rect: NSRect) -> NSRect {
        sheet.alphaValue = 0
        return rect
    }
}

final class QuietMenuBarPanel: MenuBarPanel, NSWindowDelegate {
    override init(contentRect: NSRect) {
        super.init(contentRect: contentRect)
        animationBehavior = .none
        delegate = self
    }

    override var canBecomeKey: Bool { false }

    func window(_ window: NSWindow, willPositionSheet sheet: NSWindow, using rect: NSRect) -> NSRect {
        sheet.alphaValue = 0
        return rect
    }
}
