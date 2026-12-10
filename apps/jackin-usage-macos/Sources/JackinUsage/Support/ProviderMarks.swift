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
        Image(nsImage: ProviderMarks.image(for: id, side: side, inset: inset))
            .renderingMode(.template)
            .foregroundStyle(Theme.iconGray)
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

@MainActor
enum ProviderMarks {
    private static var images: [String: NSImage] = [:]

    static func image(for id: String, side: CGFloat, inset: CGFloat) -> NSImage {
        let key = "\(id)@\(side)@\(inset)"
        if let cached = images[key] { return cached }
        let image = monogram(for: id, side: side, inset: inset)
        images[key] = image
        return image
    }

    private static func monogram(for id: String, side: CGFloat, inset: CGFloat) -> NSImage {
        let name = ProviderKind(rawValue: id)?.displayName ?? id
        let letter = String(name.first ?? "?").uppercased()
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { square in
            guard let context = NSGraphicsContext.current else { return false }
            let target = square.insetBy(dx: square.width * inset, dy: square.height * inset)
            NSColor.black.setFill()
            NSBezierPath(roundedRect: target, xRadius: target.width * 0.28, yRadius: target.height * 0.28).fill()
            let attributes: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: target.height * 0.62, weight: .heavy),
                .foregroundColor: NSColor.black
            ]
            let size = (letter as NSString).size(withAttributes: attributes)
            context.saveGraphicsState()
            context.compositingOperation = .destinationOut
            (letter as NSString).draw(
                at: NSPoint(x: target.midX - size.width / 2, y: target.midY - size.height / 2), withAttributes: attributes
            )
            context.restoreGraphicsState()
            return true
        }
        image.isTemplate = true
        return image
    }
}
