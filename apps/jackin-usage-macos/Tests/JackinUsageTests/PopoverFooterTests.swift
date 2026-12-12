// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI
import XCTest
@testable import JackinUsage

@MainActor
final class PopoverFooterTests: QuietWindowTestCase {
    private func makeContainer(defaults: UserDefaults) -> AppContainer {
        let source = ProcessUsageSource()
        let container = AppContainer(source: source, detailsSource: source, connection: source, defaults: defaults)
        let account = Account(kind: .claude, label: "Personal")
        let descriptor = WidgetDescriptor(
            provider: account.provider,
            key: "session",
            metricLabel: "Session",
            sample: WidgetData(title: "Session", kind: .percent, used: 0, limit: 100)
        )
        let runtime = SourceRuntime(account: account, descriptors: [descriptor], source: source) { .success(.automatic) }
        let registry = WidgetRegistry.from([runtime])
        container.layout.apply(registry: registry)
        container.dataStore.apply(providers: [runtime], registry: registry)
        return container
    }

    func testTheVersionSitsOverTheNextUpdate() async throws {
        useAccessibilityTree()
        let container = makeContainer(defaults: isolatedDefaults())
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

    func testAllUsageFooterFitsDevVersionWithCommitHashBesideCustomize() async throws {
        useAccessibilityTree()
        let container = makeContainer(defaults: isolatedDefaults())
        container.popover.dashboardTab = .allUsage
        let footer = PopoverFooter(screen: .dashboard)
            .frame(width: PanelMetrics.width)
            .jackinUsageEnvironment(container)
        let (window, host) = show(footer)
        defer { window.close() }
        let targetText = "Jackin Usage 0.1.0-dev (50a6115a)"
        let label = NSAttributedString(string: targetText, attributes: [.font: NSFont.systemFont(ofSize: 10)])
        func frame(_ match: (NSObject) -> Bool) -> NSRect? {
            accessibilityNodes(in: host).first(where: match)
                .flatMap { ($0.value(forKey: "accessibilityFrame") as? NSValue)?.rectValue }
        }
        try await waitUntil {
            frame {
                let text = $0.value(forKey: "accessibilityValue") as? String ?? $0.value(forKey: "accessibilityLabel") as? String
                return text == "Jackin Usage \(AppInfo.version)"
            } != nil && frame { ($0.value(forKey: "accessibilityLabel") as? String) == "Customize Menu Bar" } != nil
        }
        let versionFrame = try XCTUnwrap(frame {
            let text = $0.value(forKey: "accessibilityValue") as? String ?? $0.value(forKey: "accessibilityLabel") as? String
            return text == "Jackin Usage \(AppInfo.version)"
        })
        let customizeFrame = try XCTUnwrap(frame {
            ($0.value(forKey: "accessibilityLabel") as? String) == "Customize Menu Bar"
        })
        let availableWidth = customizeFrame.minX - versionFrame.minX - 6
        XCTAssertGreaterThanOrEqual(availableWidth, floor(label.size().width * 0.85))
    }
}
