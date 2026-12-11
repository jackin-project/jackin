// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum AccountConcealment: Equatable, Sendable {
    case off
    case emails
    case accounts

    static let mask = "•••"

    var blursNames: Bool { self == .accounts }

    var sharing: AccountConcealment { self == .off ? .emails : self }

    func scrubber(labels: [String]) -> AccountScrubber {
        AccountScrubber(concealment: self, labels: labels)
    }
}

struct AccountScrubber: Equatable, Sendable {
    static let off = AccountScrubber(concealment: .off, labels: [])
    static let maxLength = 16_384

    let concealment: AccountConcealment
    let labels: [String]

    func adding(_ more: [String]) -> AccountScrubber {
        AccountScrubber(concealment: concealment, labels: labels + more)
    }

    func hides(_ label: String) -> Bool {
        let trimmed = label.trimmingCharacters(in: .whitespacesAndNewlines)
        switch concealment {
        case .off: return false
        case .emails: return trimmed.contains("@")
        case .accounts: return !trimmed.isEmpty
        }
    }

    func scrub(_ text: String) -> String {
        guard concealment != .off else { return text }
        return ScrubbedText.capped(masked(Array(text.unicodeScalars)))
    }

    func masked(_ scalars: [Unicode.Scalar]) -> [Unicode.Scalar] {
        guard concealment != .off else { return scalars }
        let folded = FoldedText(scalars)
        let ranges = EmailScanner.ranges(in: folded) + LabelMatcher(secrets).ranges(in: folded)
        return ScrubbedText.masking(scalars, ranges, with: AccountConcealment.mask)
    }

    private var secrets: [String] {
        labels.filter(hides).flatMap { label in
            [label, label.contains("@") ? String(label.prefix { $0 != "@" }) : ""]
        }
    }
}

extension String {
    func replacingEmailAddresses(with replacement: String) -> String {
        let scalars = Array(unicodeScalars)
        return ScrubbedText.capped(ScrubbedText.masking(scalars, EmailScanner.ranges(in: FoldedText(scalars)), with: replacement))
    }
}

enum ScrubbedText {
    static let ellipsis = "…"

    static func capped(_ scalars: [Unicode.Scalar]) -> String {
        var output = String.UnicodeScalarView()
        output.append(contentsOf: scalars.prefix(AccountScrubber.maxLength))
        if scalars.count > AccountScrubber.maxLength { output.append(contentsOf: ellipsis.unicodeScalars) }
        return String(output)
    }

    static func masking(_ scalars: [Unicode.Scalar], _ ranges: [Range<Int>], with mask: String) -> [Unicode.Scalar] {
        guard !ranges.isEmpty else { return scalars }
        let replacement = Array(mask.unicodeScalars)
        var output: [Unicode.Scalar] = []
        output.reserveCapacity(scalars.count)
        var cursor = 0
        for range in merged(ranges) {
            output.append(contentsOf: scalars[cursor..<range.lowerBound])
            output.append(contentsOf: replacement)
            cursor = range.upperBound
        }
        output.append(contentsOf: scalars[cursor...])
        return output
    }

    private static func merged(_ ranges: [Range<Int>]) -> [Range<Int>] {
        var result: [Range<Int>] = []
        for range in ranges.sorted(by: { $0.lowerBound < $1.lowerBound }) where !range.isEmpty {
            if let last = result.last, range.lowerBound <= last.upperBound {
                result[result.count - 1] = last.lowerBound..<max(last.upperBound, range.upperBound)
            } else {
                result.append(range)
            }
        }
        return result
    }

    static func isMark(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.properties.generalCategory {
        case .nonspacingMark, .spacingMark, .enclosingMark: true
        default: false
        }
    }

    static func nearestScalar(in original: [Unicode.Scalar], from index: Int, step: Int) -> Unicode.Scalar? {
        var index = index
        while original.indices.contains(index) {
            if !isMark(original[index]) { return original[index] }
            index += step
        }
        return nil
    }

    static func isFormat(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.value {
        case 0xFE00...0xFE0F, 0xE0100...0xE01EF, 0x034F, 0x115F, 0x1160, 0x3164, 0xFFA0: true
        default: scalar.properties.generalCategory == .format
        }
    }

    static func isWord(_ scalar: Unicode.Scalar) -> Bool {
        if scalar.isASCII {
            return ("a"..."z").contains(scalar) || ("A"..."Z").contains(scalar) || ("0"..."9").contains(scalar)
        }
        return scalar.properties.isAlphabetic || scalar.properties.numericType != nil
    }
}

enum EmailScanner {
    private static let atext = Set("!#$%&'*+/=?^_`{|}~.-".unicodeScalars)

    static func ranges(in text: FoldedText) -> [Range<Int>] {
        let scalars = text.scalars
        guard scalars.contains("@") else { return [] }
        var result: [Range<Int>] = []
        var floor = 0
        var index = 0
        while index < scalars.count {
            guard scalars[index] == "@" else {
                index += 1
                continue
            }
            var start = index
            while start > floor, isLocal(scalars[start - 1]) { start -= 1 }
            var end = index + 1
            while end < scalars.count, isDomain(scalars[end]) { end += 1 }
            while end > index + 1, !ScrubbedText.isWord(scalars[end - 1]) { end -= 1 }
            if start < index, end > index + 1, ScrubbedText.isWord(scalars[index + 1]) {
                result.append(text.originalRange(start..<end))
                floor = end
                index = end
            } else {
                index += 1
            }
        }
        return result
    }

    private static func isLocal(_ scalar: Unicode.Scalar) -> Bool {
        ScrubbedText.isWord(scalar) || atext.contains(scalar)
    }

    private static func isDomain(_ scalar: Unicode.Scalar) -> Bool {
        ScrubbedText.isWord(scalar) || scalar == "." || scalar == "-"
    }
}

struct LabelMatcher {
    private struct Needle {
        let scalars: [Unicode.Scalar]
        let fallback: [Int]
        let anchorsBoundaries: Bool
        let isListNumber: Bool

        init(_ scalars: [Unicode.Scalar]) {
            self.scalars = scalars
            var fallback = [Int](repeating: 0, count: scalars.count)
            var matched = 0
            for index in scalars.indices.dropFirst() {
                while matched > 0, scalars[index] != scalars[matched] { matched = fallback[matched - 1] }
                if scalars[index] == scalars[matched] { matched += 1 }
                fallback[index] = matched
            }
            self.fallback = fallback
            let spaceless = scalars.contains(where: LabelMatcher.isSpaceless) && scalars.allSatisfy { LabelMatcher.isSpaceless($0) || !ScrubbedText.isWord($0) }
            anchorsBoundaries = !spaceless
            isListNumber = scalars.count <= 3 && scalars.allSatisfy { ("0"..."9").contains($0) }
        }

        func matchEnds(in text: [Unicode.Scalar]) -> [Int] {
            var ends: [Int] = []
            var matched = 0
            for (index, scalar) in text.enumerated() {
                while matched > 0, scalar != scalars[matched] { matched = fallback[matched - 1] }
                if scalar == scalars[matched] { matched += 1 }
                if matched == scalars.count {
                    ends.append(index + 1)
                    matched = fallback[matched - 1]
                }
            }
            return ends
        }
    }

    private let needles: [Needle]

    init(_ labels: [String]) {
        var seen = Set<[Unicode.Scalar]>()
        needles = labels.compactMap { label in
            var folded = FoldedText(Array(label.unicodeScalars)).scalars
            while folded.first == " " { folded.removeFirst() }
            while folded.last == " " { folded.removeLast() }
            guard !folded.isEmpty, seen.insert(folded).inserted else { return nil }
            return Needle(folded)
        }
    }

    func ranges(in text: FoldedText) -> [Range<Int>] {
        var result: [Range<Int>] = []
        for needle in needles {
            for end in needle.matchEnds(in: text.scalars) {
                let range = text.originalRange((end - needle.scalars.count)..<end)
                guard !needle.anchorsBoundaries || (isTokenEdge(text.original, at: range.lowerBound) && isTokenEdge(text.original, at: range.upperBound)) else { continue }
                if needle.isListNumber, Self.isListMarker(range, in: text.original) { continue }
                result.append(range)
            }
        }
        return result
    }

    private static let spacelessScripts: [ClosedRange<UInt32>] = [
        0x0E00...0x0EFF, 0x1000...0x109F, 0x1780...0x17FF, 0x2E80...0x2FDF, 0x3005...0x3007, 0x3021...0x3029,
        0x3040...0x30FF, 0x3100...0x312F, 0x31A0...0x31FF, 0x3400...0x4DBF, 0x4E00...0x9FFF, 0xF900...0xFAFF,
        0x20000...0x323AF,
    ]

    private static func isSpaceless(_ scalar: Unicode.Scalar) -> Bool {
        spacelessScripts.contains { $0.contains(scalar.value) }
    }

    private static func joins(_ before: Unicode.Scalar, _ after: Unicode.Scalar) -> Bool {
        ScrubbedText.isWord(before) && ScrubbedText.isWord(after) && isSpaceless(before) == isSpaceless(after)
    }

    private func isTokenEdge(_ original: [Unicode.Scalar], at index: Int) -> Bool {
        guard let before = ScrubbedText.nearestScalar(in: original, from: index - 1, step: -1),
              let after = ScrubbedText.nearestScalar(in: original, from: index, step: 1) else { return true }
        return !Self.joins(before, after)
    }

    private static func isListMarker(_ range: Range<Int>, in original: [Unicode.Scalar]) -> Bool {
        let atLineStart = range.lowerBound == 0 || CharacterSet.newlines.contains(original[range.lowerBound - 1])
        let next = range.upperBound
        return atLineStart && next + 1 < original.count && original[next] == "." && original[next + 1] == " "
    }
}

struct FoldedText {
    let original: [Unicode.Scalar]
    private(set) var scalars: [Unicode.Scalar] = []
    private var origins: [Int] = []

    init(_ original: [Unicode.Scalar]) {
        self.original = original
        scalars.reserveCapacity(original.count)
        origins.reserveCapacity(original.count)
        var cache: [Unicode.Scalar: [Unicode.Scalar]] = [:]
        for (index, scalar) in original.enumerated() {
            if scalar.isASCII, !scalar.properties.isWhitespace {
                scalars.append(("A"..."Z").contains(scalar) ? Unicode.Scalar(UInt8(truncatingIfNeeded: scalar.value + 32)) : scalar)
                origins.append(index)
                continue
            }
            let folded: [Unicode.Scalar]
            if let cached = cache[scalar] {
                folded = cached
            } else {
                folded = Self.fold(scalar)
                cache[scalar] = folded
            }
            for piece in folded {
                if piece == " ", scalars.last == " " { continue }
                scalars.append(piece)
                origins.append(index)
            }
        }
    }

    func originalRange(_ range: Range<Int>) -> Range<Int> {
        let start = origins[range.lowerBound]
        let end = range.upperBound < origins.count ? origins[range.upperBound] : original.count
        return start..<max(end, start + 1)
    }

    private static func fold(_ scalar: Unicode.Scalar) -> [Unicode.Scalar] {
        if ScrubbedText.isFormat(scalar) { return [] }
        if scalar.properties.isWhitespace { return [" "] }
        let folded = String(scalar).precomposedStringWithCompatibilityMapping
            .folding(options: [.caseInsensitive, .diacriticInsensitive, .widthInsensitive], locale: nil)
        return folded.unicodeScalars.compactMap { piece -> Unicode.Scalar? in
            if ScrubbedText.isMark(piece) || ScrubbedText.isFormat(piece) { return nil }
            return piece.properties.isWhitespace ? " " : piece
        }
    }
}
