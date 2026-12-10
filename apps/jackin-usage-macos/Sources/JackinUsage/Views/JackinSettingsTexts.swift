// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum HomeDirectoryMask {
    private static let usersFolder = Array("/Users/".unicodeScalars)
    private static let delimiters = Set("\"'()<>[],;:=".unicodeScalars)

    static func masked(_ text: String, home: String) -> String {
        let scalars = Array(text.unicodeScalars)
        let homeScalars = Array(home.unicodeScalars)
        var output = String.UnicodeScalarView()
        var index = 0
        while index < scalars.count {
            guard scalars[index] == "/", startsPath(scalars, at: index) else {
                output.append(scalars[index])
                index += 1
                continue
            }
            if homeScalars.count > 1, scalars[index...].starts(with: homeScalars), endsName(scalars, at: index + homeScalars.count) {
                output.append("~")
                index += homeScalars.count
            } else if scalars[index...].starts(with: usersFolder), let end = nameEnd(scalars, from: index + usersFolder.count) {
                output.append(contentsOf: usersFolder)
                output.append(contentsOf: AccountConcealment.mask.unicodeScalars)
                index = end
            } else {
                output.append("/")
                index += 1
            }
        }
        return String(output)
    }

    private static func startsPath(_ scalars: [Unicode.Scalar], at index: Int) -> Bool {
        index == 0 || scalars[index - 1].properties.isWhitespace || delimiters.contains(scalars[index - 1])
    }

    private static func endsName(_ scalars: [Unicode.Scalar], at index: Int) -> Bool {
        index == scalars.count || scalars[index] == "/" || scalars[index].properties.isWhitespace || delimiters.contains(scalars[index])
    }

    private static func nameEnd(_ scalars: [Unicode.Scalar], from start: Int) -> Int? {
        var end = start
        while end < scalars.count, !endsName(scalars, at: end) { end += 1 }
        return end > start ? end : nil
    }
}

struct JackinSettingsTexts: Sendable {
    let scrubber: AccountScrubber
    var home = NSHomeDirectory()

    func binary(_ path: String?) -> String? { path.map(visible) }

    func configDirectory(draft: String?, saved: String?) -> String { visible(draft ?? saved ?? "") }

    func failure(_ message: String) -> String { visible(message) }

    private func visible(_ text: String) -> String {
        guard scrubber.concealment != .off else { return text }
        return scrubber.scrub(HomeDirectoryMask.masked(text, home: home))
    }
}
