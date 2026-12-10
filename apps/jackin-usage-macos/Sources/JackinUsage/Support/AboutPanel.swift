// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit

enum AboutPanel {
    @MainActor
    static func present() {
        NSApp.activate(ignoringOtherApps: true)
        NSApplication.shared.orderFrontStandardAboutPanel(options: [.credits: credits])
    }

    private static var credits: NSAttributedString {
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .center

        let base: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 11),
            .foregroundColor: NSColor.secondaryLabelColor,
            .paragraphStyle: paragraph,
        ]

        var lines = AttributedString(localized: "Based on open source work by [Robin Ebers](https://itsbyrob.in/x)")
        lines += AttributedString("\n\n")
        lines += AttributedString(localized: "Open source on [GitHub](https://github.com/jackin-project/jackin)")
        let credits = NSMutableAttributedString(lines)
        credits.addAttributes(base, range: NSRange(location: 0, length: credits.length))
        return credits
    }
}
