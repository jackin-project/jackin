// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import XCTest

@MainActor
extension QuietWindowTestCase {
    func hover(_ point: CGPoint, _ window: NSWindow, _ host: NSView) throws {
        let area = try XCTUnwrap(host.trackingAreas.first, "nothing on the section tracks the pointer")
        host.mouseEntered(with: NSEvent.enterExitEvent(
            with: .mouseEntered,
            location: NSPoint(x: point.x, y: host.bounds.height - point.y),
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: window.windowNumber,
            context: nil,
            eventNumber: 0,
            trackingNumber: Int(bitPattern: Unmanaged.passUnretained(area).toOpaque()),
            userData: nil
        )!)
        send(.mouseMoved, at: point, window, host)
    }

    func hover(
        _ point: CGPoint, _ window: NSWindow, _ host: NSView, timeout: Duration = .seconds(2), patience: Duration = .seconds(30),
        until condition: @MainActor () -> Bool, file: StaticString = #filePath, line: UInt = #line
    ) async throws {
        let started = ContinuousClock.now
        var hoveredAt: ContinuousClock.Instant?
        while true {
            if !Self.pointerIsShowing {
                hoveredAt = nil
                guard ContinuousClock.now - started < patience else {
                    throw XCTSkip("macOS kept the pointer hidden while someone typed, and SwiftUI takes no hover until it shows again")
                }
            } else if let hoveredAt {
                if condition() { return }
                guard ContinuousClock.now - hoveredAt < timeout else { return XCTFail("Timed out waiting", file: file, line: line) }
            } else {
                try hover(point, window, host)
                hoveredAt = .now
            }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    private static var pointerIsShowing: Bool {
        guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGCursorIsVisible") else { return true }
        return unsafeBitCast(symbol, to: (@convention(c) () -> Int32).self)() != 0
    }

    func click(_ point: CGPoint, _ window: NSWindow, _ host: NSView) {
        send(.leftMouseDown, at: point, window, host)
        send(.leftMouseUp, at: point, window, host)
    }

    func send(_ type: NSEvent.EventType, at point: CGPoint, _ window: NSWindow, _ host: NSView) {
        send(type, atWindowPoint: NSPoint(x: point.x, y: host.bounds.height - point.y), window)
    }

    func send(_ type: NSEvent.EventType, atWindowPoint point: NSPoint, _ window: NSWindow) {
        window.sendEvent(mouseEvent(type, atWindowPoint: point, window))
    }

    func mouseEvent(_ type: NSEvent.EventType, atWindowPoint point: NSPoint, _ window: NSWindow, clickCount: Int = 1) -> NSEvent {
        NSEvent.mouseEvent(
            with: type,
            location: point,
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: window.windowNumber,
            context: nil,
            eventNumber: 0,
            clickCount: type == .mouseMoved ? 0 : clickCount,
            pressure: [.leftMouseDown, .leftMouseDragged, .rightMouseDown].contains(type) ? 1 : 0
        )!
    }
}
