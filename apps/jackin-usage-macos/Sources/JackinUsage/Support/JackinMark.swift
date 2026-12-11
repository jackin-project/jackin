// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import AppKit

@MainActor
enum JackinMark {
    static let glyph = "j"

    static func image(side: CGFloat) -> NSImage {
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { square in
            let lineWidth = max(1, side * 0.09)
            let outline = square.insetBy(dx: lineWidth / 2 + side * 0.04, dy: lineWidth / 2 + side * 0.04)
            NSColor.black.setStroke()
            let frame = NSBezierPath(roundedRect: outline, xRadius: outline.width * 0.28, yRadius: outline.height * 0.28)
            frame.lineWidth = lineWidth
            frame.stroke()
            let attributes: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: side * 0.66, weight: .heavy),
                .foregroundColor: NSColor.black
            ]
            let size = (glyph as NSString).size(withAttributes: attributes)
            (glyph as NSString).draw(
                at: NSPoint(x: square.midX - size.width / 2, y: square.midY - size.height / 2), withAttributes: attributes
            )
            return true
        }
        image.isTemplate = true
        return image
    }

    static let menuBar = image(side: 18)
}
