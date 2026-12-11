// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class MenuBarStripGateTests: XCTestCase {
    func testChangedStripIsShown() {
        var shown: [MenuBarContent] = []
        var gate = StatusItemController.StripGate()
        gate.show(makeContent(value: "42%"), using: { shown.append($0) })
        gate.show(makeContent(value: "43%"), using: { shown.append($0) })
        gate.show(makeContent(value: "43%"), using: { shown.append($0) })
        XCTAssertEqual(shown, [makeContent(value: "42%"), makeContent(value: "43%")])
    }

    func testChangesToAvailableWidthRefreshTheStrip() {
        var shown: [MenuBarContent] = []
        var gate = StatusItemController.StripGate()
        var narrow = makeContent(value: "42%")
        narrow.availableWidth = 40
        gate.show(makeContent(value: "42%"), using: { shown.append($0) })
        gate.show(narrow, using: { shown.append($0) })
        gate.show(narrow, using: { shown.append($0) })
        XCTAssertEqual(shown, [makeContent(value: "42%"), narrow])
    }

    private func makeContent(value: String) -> MenuBarContent {
        MenuBarContent(items: [MenuBarContent.Item(
            id: "claude.session",
            provider: Provider(id: "claude", kind: .claude),
            label: "Session",
            value: value
        )])
    }
}
