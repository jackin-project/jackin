// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

struct ProviderIcon: View {
    let id: String
    let side: CGFloat
    var inset: CGFloat = 0.14

    var body: some View {
        Image(nsImage: ProviderMarks.badge(for: id, side: side, inset: inset))
            .renderingMode(.original)
    }
}

struct AccountBadge: View {
    let text: String

    static func overhang(for text: String?) -> CGSize {
        guard let text else { return .zero }
        return CGSize(width: text.count > 1 ? 9 : 5, height: 2.5)
    }

    var body: some View {
        ZStack {
            Capsule().fill(Color.black)
                .padding(-1.25)
                .blendMode(.destinationOut)
            Capsule().fill(Color.black)
            Text(text)
                .font(.system(size: 6.5, weight: .heavy))
                .padding(.horizontal, 2)
                .frame(minWidth: 8, minHeight: 8)
                .foregroundStyle(Color.black)
                .blendMode(.destinationOut)
        }
        .fixedSize()
    }
}

struct ProviderMonogram: Equatable, Sendable {
    let letters: String
    let hue: Double

    static let saturation = 0.58
    static let brightness = 0.62

    init(id: String) {
        self.letters = Self.letters(for: id)
        self.hue = Double(Self.stableHash(id) % 360) / 360
    }

    var color: NSColor {
        NSColor(hue: hue, saturation: Self.saturation, brightness: Self.brightness, alpha: 1)
    }

    static func stableHash(_ text: String) -> UInt64 {
        text.utf8.reduce(0xcbf2_9ce4_8422_2325) { ($0 ^ UInt64($1)) &* 0x0000_0100_0000_01b3 }
    }

    private static let known: [ProviderKind: String] = [
        .claude: "Cl", .codex: "Cx", .muse: "Mu", .grok: "Gk", .kimi: "Ki", .zai: "Za", .minimax: "Mm", .mimo: "Mi",
        .antigravity: "Ag", .opencode: "Oc", .openrouter: "Or", .openaiPlatform: "Op", .anthropicPlatform: "Ap", .googleCloudBilling: "Gc",
        .other: "Ot",
    ]

    private static func letters(for id: String) -> String {
        if let kind = ProviderKind(rawValue: id), let letters = known[kind] { return letters }
        let alphanumerics = id.filter { $0.isLetter || $0.isNumber }
        guard let first = alphanumerics.first else { return "?" }
        return String(first).uppercased() + String(alphanumerics.dropFirst().prefix(1)).lowercased()
    }
}

@MainActor
enum ProviderMarks {
    private static var artwork: [String: NSImage] = [:]
    private static var images: [String: NSImage] = [:]

    static func registerArtwork(_ image: NSImage, for id: String) {
        artwork[id] = image
        images = [:]
    }

    static func badge(for id: String, side: CGFloat, inset: CGFloat) -> NSImage {
        cached("badge", id, side, inset) {
            artwork[id] ?? draw(id: id, side: side, inset: inset, tinted: true)
        }
    }

    static func image(for id: String, side: CGFloat, inset: CGFloat) -> NSImage {
        cached("template", id, side, inset) { artwork[id] ?? draw(id: id, side: side, inset: inset, tinted: false) }
    }

    private static func cached(_ variant: String, _ id: String, _ side: CGFloat, _ inset: CGFloat, make: () -> NSImage) -> NSImage {
        let key = "\(variant)@\(id)@\(side)@\(inset)"
        if let cached = images[key] { return cached }
        let image = make()
        images[key] = image
        return image
    }

    private static func draw(id: String, side: CGFloat, inset: CGFloat, tinted: Bool) -> NSImage {
        let monogram = ProviderMonogram(id: id)
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { square in
            guard let context = NSGraphicsContext.current else { return false }
            let target = square.insetBy(dx: square.width * inset, dy: square.height * inset)
            (tinted ? monogram.color : NSColor.black).setFill()
            NSBezierPath(roundedRect: target, xRadius: target.width * 0.28, yRadius: target.height * 0.28).fill()
            let scale = monogram.letters.count > 1 ? 0.46 : 0.62
            let attributes: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: target.height * scale, weight: .heavy),
                .foregroundColor: tinted ? NSColor.white : NSColor.black
            ]
            let size = (monogram.letters as NSString).size(withAttributes: attributes)
            let origin = NSPoint(x: target.midX - size.width / 2, y: target.midY - size.height / 2)
            context.saveGraphicsState()
            if !tinted { context.compositingOperation = .destinationOut }
            (monogram.letters as NSString).draw(at: origin, withAttributes: attributes)
            context.restoreGraphicsState()
            return true
        }
        image.isTemplate = !tinted
        return image
    }
}
