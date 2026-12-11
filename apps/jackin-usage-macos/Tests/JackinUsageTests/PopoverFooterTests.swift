// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class PopoverFooterTests: QuietWindowTestCase {
    func testTheVersionSitsOverTheNextUpdate() async throws {
        useAccessibilityTree()
        let defaults = isolatedDefaults()
        let container = await containerWith(accounts: [Account(kind: .claude, label: "Personal")], defaults: defaults)
        let footer = PopoverFooter(screen: .dashboard)
            .frame(width: PanelMetrics.width)
            .jackinUsageEnvironment(container)
        let (window, host) = show(footer)
        defer { window.close() }
        func labelled(in view: NSView) -> [(text: String, frame: NSRect)] {
            accessibilityNodes(in: view).compactMap { node in
                let text = node.value(forKey: "accessibilityValue") as? String ?? node.value(forKey: "accessibilityLabel") as? String
                let frame = (node.value(forKey: "accessibilityFrame") as? NSValue)?.rectValue
                return text.flatMap { text in frame.map { (text, $0) } }
            }
        }
        let versionText = "Jackin Usage \(AppInfo.version)"
        func frame(_ match: (String) -> Bool) -> NSRect? { labelled(in: host).first { match($0.text) }?.frame }
        try await waitUntil { frame { $0 == versionText } != nil && frame { $0.hasPrefix("Next update in") } != nil }
        let version = try XCTUnwrap(frame { $0 == versionText })
        let nextUpdate = try XCTUnwrap(frame { $0.hasPrefix("Next update in") })
        XCTAssertGreaterThanOrEqual(version.minY, nextUpdate.maxY - 1, "the version is the first line, above the countdown")
        XCTAssertEqual(version.minX, nextUpdate.minX, accuracy: 1, "both lines start at the same edge")
    }
}
