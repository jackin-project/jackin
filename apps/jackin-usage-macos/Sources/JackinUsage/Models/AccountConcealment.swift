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
        let scalars = ScrubbedText.capped(text)
        let folded = FoldedText(scalars)
        let ranges = EmailScanner.ranges(in: folded) + LabelMatcher(secrets).ranges(in: folded)
        return ScrubbedText.masking(scalars, ranges, with: AccountConcealment.mask, truncated: scalars.count < text.unicodeScalars.count)
    }

    private var secrets: [String] {
        labels.filter(hides).flatMap { label in
            [label, label.contains("@") ? String(label.prefix { $0 != "@" }) : ""]
        }
    }
}

extension String {
    func replacingEmailAddresses(with replacement: String) -> String {
        let scalars = ScrubbedText.capped(self)
        let ranges = EmailScanner.ranges(in: FoldedText(scalars))
        guard !ranges.isEmpty || scalars.count < unicodeScalars.count else { return self }
        return ScrubbedText.masking(scalars, ranges, with: replacement, truncated: scalars.count < unicodeScalars.count)
    }
}

enum ScrubbedText {
    static let ellipsis = "…"

    static func capped(_ text: String) -> [Unicode.Scalar] {
        Array(text.unicodeScalars.prefix(AccountScrubber.maxLength))
    }

    static func masking(_ scalars: [Unicode.Scalar], _ ranges: [Range<Int>], with mask: String, truncated: Bool) -> String {
        var output = String.UnicodeScalarView()
        var cursor = 0
        for range in merged(ranges) {
            output.append(contentsOf: scalars[cursor..<range.lowerBound])
            output.append(contentsOf: mask.unicodeScalars)
            cursor = range.upperBound
        }
        output.append(contentsOf: scalars[cursor...])
        if truncated { output.append(contentsOf: ellipsis.unicodeScalars) }
        return String(output)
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

    static func isFormat(_ scalar: Unicode.Scalar) -> Bool {
        scalar.properties.generalCategory == .format
    }

    static func isWord(_ scalar: Unicode.Scalar) -> Bool {
        if scalar.isASCII {
            return ("a"..."z").contains(scalar) || ("A"..."Z").contains(scalar) || ("0"..."9").contains(scalar)
        }
        return isMark(scalar) || scalar.properties.isAlphabetic || scalar.properties.numericType != nil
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
    static let maxLabelLength = 256

    private struct Needle {
        let scalars: [Unicode.Scalar]
        let anchorsStart: Bool
        let anchorsEnd: Bool
    }

    private let needles: [Needle]

    init(_ labels: [String]) {
        var seen = Set<[Unicode.Scalar]>()
        needles = labels.compactMap { label in
            let source = label.unicodeScalars
            var folded = FoldedText(Array(source.prefix(Self.maxLabelLength))).scalars
            while folded.first == " " { folded.removeFirst() }
            while folded.last == " " { folded.removeLast() }
            guard !folded.isEmpty, seen.insert(folded).inserted else { return nil }
            let spaceless = folded.contains(where: Self.isSpaceless) && folded.allSatisfy { Self.isSpaceless($0) || !ScrubbedText.isWord($0) }
            let truncated = source.dropFirst(Self.maxLabelLength).first != nil
            return Needle(scalars: folded, anchorsStart: !spaceless, anchorsEnd: !spaceless && !truncated)
        }
    }

    func ranges(in text: FoldedText) -> [Range<Int>] {
        guard !needles.isEmpty else { return [] }
        let folded = text.scalars
        var result: [Range<Int>] = []
        for needle in needles where needle.scalars.count <= folded.count {
            let label = needle.scalars
            let isListNumber = label.count <= 3 && label.allSatisfy { ("0"..."9").contains($0) }
            for start in 0...(folded.count - label.count) where folded[start] == label[0] && (!needle.anchorsStart || startsToken(folded, at: start)) {
                let end = start + label.count
                guard folded[start..<end].elementsEqual(label), !needle.anchorsEnd || endsToken(folded, at: end) else { continue }
                let range = text.originalRange(start..<end)
                if isListNumber, Self.isListMarker(range, in: text.original) { continue }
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

    private func startsToken(_ folded: [Unicode.Scalar], at index: Int) -> Bool {
        index == 0 || !ScrubbedText.isWord(folded[index - 1]) || !ScrubbedText.isWord(folded[index])
    }

    private func endsToken(_ folded: [Unicode.Scalar], at index: Int) -> Bool {
        index == folded.count || !ScrubbedText.isWord(folded[index]) || !ScrubbedText.isWord(folded[index - 1])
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
