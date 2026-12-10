// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit
import XCTest
@testable import JackinUsage

@MainActor
final class ProviderMarksTests: XCTestCase {
    private func degrees(_ id: String) -> Int { Int((ProviderMonogram(id: id).hue * 360).rounded()) }

    func testTheColourComesFromAStableHashOfTheProviderIdSoItIsTheSameOnEveryLaunch() {
        XCTAssertEqual(degrees("claude"), 135)
        XCTAssertEqual(degrees("codex"), 156)
        XCTAssertEqual(degrees("acme-ai"), 260)
        XCTAssertEqual(ProviderMonogram(id: "claude"), ProviderMonogram(id: "claude"))
    }

    func testEveryColourIsAValidHue() {
        for id in ProviderKind.allCases.map(\.rawValue) + ["unknown", ""] {
            let hue = ProviderMonogram(id: id).hue
            XCTAssertGreaterThanOrEqual(hue, 0, id)
            XCTAssertLessThan(hue, 1, id)
        }
    }

    func testEveryProviderKindHasItsOwnMonogram() {
        let letters = ProviderKind.allCases.map { ProviderMonogram(id: $0.rawValue).letters }
        XCTAssertEqual(Set(letters).count, letters.count, "\(letters)")
    }

    func testTheNamesThatShareAnInitialStayDistinguishable() {
        for group in [["muse", "minimax", "mimo"], ["opencode", "openrouter", "openaiPlatform"], ["claude", "codex", "googleCloudBilling"]] {
            let letters = group.map { ProviderMonogram(id: $0).letters }
            XCTAssertEqual(Set(letters).count, group.count, "\(group) -> \(letters)")
        }
        XCTAssertEqual(["muse", "minimax", "mimo"].map { ProviderMonogram(id: $0).letters }, ["Mu", "Mm", "Mi"])
    }

    func testAnUnknownProviderGetsALettersFromItsIdAndAColour() {
        XCTAssertEqual(ProviderMonogram(id: "acme-ai").letters, "Ac")
        XCTAssertEqual(ProviderMonogram(id: "x").letters, "X")
        XCTAssertEqual(ProviderMonogram(id: "").letters, "?")
        XCTAssertEqual(ProviderMonogram(id: "--").letters, "?")
    }

    private func pixels(_ image: NSImage) throws -> Data {
        try XCTUnwrap(image.tiffRepresentation)
    }

    func testTheBadgesForNamesThatShareAnInitialRenderDifferently() throws {
        let rendered = try ["muse", "minimax", "mimo", "opencode", "openrouter", "openaiPlatform", "claude", "codex", "googleCloudBilling"]
            .map { try pixels(ProviderMarks.badge(for: $0, side: 24, inset: 0.04)) }
        XCTAssertEqual(Set(rendered).count, rendered.count)
    }

    func testTheBadgeIsColouredAndTheMenuBarVariantIsATemplate() {
        XCTAssertFalse(ProviderMarks.badge(for: "claude", side: 18, inset: 0.04).isTemplate)
        XCTAssertTrue(ProviderMarks.image(for: "claude", side: 18, inset: 0.04).isTemplate)
    }

    func testAnUnknownProviderStillRenders() throws {
        let image = ProviderMarks.badge(for: "never-heard-of-it", side: 24, inset: 0.04)
        XCTAssertEqual(image.size, NSSize(width: 24, height: 24))
        XCTAssertGreaterThan(try pixels(image).count, 0)
    }

    func testRegisteredArtworkReplacesTheMonogram() throws {
        let artwork = NSImage(size: NSSize(width: 8, height: 8))
        artwork.lockFocus()
        NSColor.red.setFill()
        NSRect(x: 0, y: 0, width: 8, height: 8).fill()
        artwork.unlockFocus()
        let before = try pixels(ProviderMarks.badge(for: "slot-test", side: 24, inset: 0.04))
        ProviderMarks.registerArtwork(artwork, for: "slot-test")
        XCTAssertTrue(ProviderMarks.badge(for: "slot-test", side: 24, inset: 0.04) === artwork)
        XCTAssertNotEqual(try pixels(ProviderMarks.badge(for: "slot-test", side: 24, inset: 0.04)), before)
    }

    func testTheMenuBarMarkIsATemplateThatDrawsSomething() throws {
        let mark = JackinMark.image(side: 18)
        XCTAssertTrue(mark.isTemplate)
        XCTAssertEqual(mark.size, NSSize(width: 18, height: 18))
        let bitmap = try XCTUnwrap(NSBitmapImageRep(data: try pixels(mark)))
        let inked = (0..<bitmap.pixelsHigh).contains { y in
            (0..<bitmap.pixelsWide).contains { x in (bitmap.colorAt(x: x, y: y)?.alphaComponent ?? 0) > 0 }
        }
        XCTAssertTrue(inked)
    }
}
