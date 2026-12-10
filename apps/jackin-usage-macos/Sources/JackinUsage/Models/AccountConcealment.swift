// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

/// How much of an account's identity leaves the app. One value decides every surface: the board, the copied
/// text, notifications and error messages all scrub through `scrubber(labels:)`.
enum AccountConcealment: Equatable, Sendable {
    case off
    /// A shared card: email-named accounts and any email address are hidden; custom names stay.
    case emails
    /// Privacy Mode: every account label and any email address is hidden.
    case accounts

    static let mask = "•••"

    /// Privacy Mode blurs the labels it draws; a shared card is already drawn without them.
    var blursNames: Bool { self == .accounts }

    /// What a card made now shows: never more than what is on screen.
    var sharing: AccountConcealment { self == .off ? .emails : self }

    func scrubber(labels: [String]) -> AccountScrubber {
        AccountScrubber(concealment: self, labels: labels)
    }
}

/// Replaces account labels, the local part of email labels and (when concealing) email addresses in prose.
/// A label matches only as a whole token, ignoring case: `work` leaves "network" alone and `1` leaves "10%" alone.
struct AccountScrubber: Equatable, Sendable {
    let concealment: AccountConcealment
    let labels: [String]

    static let off = AccountScrubber(concealment: .off, labels: [])

    func adding(_ more: [String]) -> AccountScrubber {
        AccountScrubber(concealment: concealment, labels: labels + more)
    }

    /// True when `label` is one this scrubber hides.
    func hides(_ label: String) -> Bool {
        switch concealment {
        case .off: false
        case .emails: label.contains("@")
        case .accounts: !label.isEmpty
        }
    }

    func scrub(_ text: String) -> String {
        guard concealment != .off else { return text }
        let mask = AccountConcealment.mask
        var result = text.replacingEmailAddresses(with: mask)
        for secret in secrets { result = Self.replacing(secret, in: result, with: mask) }
        return result
    }

    private var secrets: [String] {
        let all = labels.filter(hides).flatMap { label in
            [label, label.contains("@") ? String(label.prefix { $0 != "@" }) : ""]
        }
        return Set(all.filter { !$0.isEmpty }).sorted { ($0.count, $0) > ($1.count, $1) }
    }

    private static func replacing(_ secret: String, in text: String, with mask: String) -> String {
        var out = ""
        var cursor = text.startIndex
        while let hit = text.range(of: secret, options: .caseInsensitive, range: cursor..<text.endIndex) {
            if isWholeToken(hit, in: text), !isListMarker(hit, in: text) {
                out += text[cursor..<hit.lowerBound]
                out += mask
                cursor = hit.upperBound
            } else {
                let next = text.index(after: hit.lowerBound)
                out += text[cursor..<next]
                cursor = next
            }
        }
        return out + text[cursor...]
    }

    /// A number opening a line and followed by ". " numbers a list ("1. Burn weekly first"); it is not an account called `1`.
    private static func isListMarker(_ range: Range<String.Index>, in text: String) -> Bool {
        guard text[range].allSatisfy(\.isNumber), text[range.upperBound...].hasPrefix(". ") else { return false }
        return range.lowerBound == text.startIndex || text[text.index(before: range.lowerBound)].isNewline
    }

    /// A token runs through letters, digits and `_ + -`, and through a `.` that sits between two of them, so a
    /// sentence's closing full stop does not shield a label.
    private static func isWholeToken(_ range: Range<String.Index>, in text: String) -> Bool {
        func joins(_ character: Character) -> Bool { character.isLetter || character.isNumber || "_+-".contains(character) }
        func isWord(_ character: Character) -> Bool { character.isLetter || character.isNumber }
        if range.lowerBound > text.startIndex {
            let before = text.index(before: range.lowerBound)
            if joins(text[before]) { return false }
            if text[before] == ".", before > text.startIndex, isWord(text[text.index(before: before)]) { return false }
        }
        if range.upperBound < text.endIndex {
            let after = text[range.upperBound]
            if joins(after) { return false }
            let following = text.index(after: range.upperBound)
            if after == ".", following < text.endIndex, isWord(text[following]) { return false }
        }
        return true
    }
}

extension String {
    /// Every email-shaped token, Unicode-aware and dotless-domain friendly (`müller@x.com`, `user@localhost`).
    func replacingEmailAddresses(with replacement: String) -> String {
        replacing(/[\p{L}\p{N}._%+-]+@[\p{L}\p{N}](?:[\p{L}\p{N}.-]*[\p{L}\p{N}])?/, with: replacement)
    }
}
