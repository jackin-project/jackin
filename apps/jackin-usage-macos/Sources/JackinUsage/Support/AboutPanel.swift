// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit

struct AboutText: Equatable {
    let title: String
    let appVersion: String
    let jackinLine: String
    let notices: [String]

    var credits: String { ([jackinLine] + notices).joined(separator: "\n\n") }
}

enum AboutPanel {
    static let title = "Jackin Usage"
    static let derivationNotice = "Jackin Usage is derived from OpenUsage by Robin Ebers (MIT). It is not the official OpenUsage and is not affiliated with or endorsed by it."
    static let keyboardShortcutsNotice = "Global shortcuts use KeyboardShortcuts by Sindre Sorhus (MIT)."

    static func text(info: JackinConnectionInfo?, appVersion: String = AppInfo.version) -> AboutText {
        AboutText(
            title: title,
            appVersion: appVersion,
            jackinLine: info.map { "jackin \($0.version) · schema \($0.schema)" } ?? String(localized: "jackin not detected"),
            notices: [derivationNotice, keyboardShortcutsNotice]
        )
    }

    @MainActor
    static func present(info: JackinConnectionInfo?) {
        let about = text(info: info)
        NSApp.activate(ignoringOtherApps: true)
        NSApplication.shared.orderFrontStandardAboutPanel(options: [
            .applicationName: about.title,
            .applicationVersion: about.appVersion,
            .version: "",
            .credits: credits(about)
        ])
    }

    private static func credits(_ about: AboutText) -> NSAttributedString {
        let paragraph = NSMutableParagraphStyle()
        paragraph.alignment = .center
        return NSAttributedString(string: about.credits, attributes: [
            .font: NSFont.systemFont(ofSize: 11),
            .foregroundColor: NSColor.secondaryLabelColor,
            .paragraphStyle: paragraph
        ])
    }
}
