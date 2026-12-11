// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct UserIdentity: Equatable, Sendable {
    var shortName: String
    var fullName: String

    static var current: UserIdentity { UserIdentity(shortName: NSUserName(), fullName: NSFullUserName()) }

    var labels: [String] {
        let parts = fullName.split(whereSeparator: \.isWhitespace).map(String.init).filter { $0.count >= 3 }
        return [shortName, fullName] + parts
    }
}

enum HomeDirectoryMask {
    static func masked(_ text: String, home: String) -> String {
        var masker = PathMasker(text: text, home: home)
        return masker.run()
    }
}

private struct PathMasker {
    private struct Entry {
        let key: [Unicode.Scalar]
        let isUsers: Bool
    }

    private static let maskScalars = Array(AccountConcealment.mask.unicodeScalars)
    private static let usersKey = Array("users".unicodeScalars)
    private static let homeKey = Array("home".unicodeScalars)
    private static let rootKeys = [usersKey, homeKey]
    private static let wordStarts = Set(";|&<>()=:[{\"'`\u{201C}\u{2018}".unicodeScalars)
    private static let lineBreaks = Set("\n\r\u{0B}\u{0C}\u{85}\u{2028}\u{2029}".unicodeScalars)
    private static let quotes = Set("\"'`|".unicodeScalars)
    private static let brackets = Set(")]}>".unicodeScalars)
    private static let openers = Set("([{<".unicodeScalars)
    private static let separators = Set(",;:".unicodeScalars)

    private let pool: [Unicode.Scalar]
    private let count: Int
    private let homeKeys: [[Unicode.Scalar]]
    private let tokenStarts: [Bool]
    private let tildeBoundaries: [Bool]
    private let afterWordOrDot: [Bool]
    private let nextEnd: [Int]
    private let nextNonFormat: [Int]
    private let nextBase: [Int]
    private var output: [Unicode.Scalar] = []
    private var stack: [Entry] = []
    private var runStart = 0
    private var homeIsBlocked = false

    init(text: String, home: String) {
        pool = Array(text.unicodeScalars)
        count = pool.count
        homeKeys = home.split(separator: "/").map { Self.key(Array($0.unicodeScalars)[...]) }
        output.reserveCapacity(count)
        var starts = [Bool](repeating: true, count: count)
        var boundaries = [Bool](repeating: true, count: count)
        var wordOrDot = [Bool](repeating: false, count: count)
        var previous: Unicode.Scalar?
        for (index, scalar) in pool.enumerated() {
            if let previous {
                starts[index] = previous.properties.isWhitespace || (previous != "/" && !ScrubbedText.isWord(previous))
                wordOrDot[index] = previous == "." || ScrubbedText.isWord(previous)
                boundaries[index] = previous.properties.isWhitespace || Self.wordStarts.contains(previous)
            }
            if !ScrubbedText.isMark(scalar), !ScrubbedText.isFormat(scalar) { previous = scalar }
        }
        tokenStarts = starts
        tildeBoundaries = boundaries
        afterWordOrDot = wordOrDot
        var ends = [Int](repeating: count, count: count + 1)
        var nonFormat = ends
        var base = ends
        for index in stride(from: count - 1, through: 0, by: -1) {
            let scalar = pool[index]
            ends[index] = scalar == "/" || scalar.properties.isWhitespace ? index : ends[index + 1]
            nonFormat[index] = ScrubbedText.isFormat(scalar) ? nonFormat[index + 1] : index
            base[index] = ScrubbedText.isFormat(scalar) || ScrubbedText.isMark(scalar) ? base[index + 1] : index
        }
        nextEnd = ends
        nextNonFormat = nonFormat
        nextBase = base
    }

    mutating func run() -> String {
        var index = 0
        while index < count {
            let scalar = pool[index]
            if scalar == "/" {
                index = absolutePath(at: index)
            } else if scalar == "~", tokenStarts[index], tildeUse(at: index) {
                index = tildePath(at: index)
            } else if let stop = relativeUsersEnd(at: index) {
                index = relativePath(at: index, stop)
            } else {
                output.append(scalar)
                index += 1
            }
        }
        var view = String.UnicodeScalarView()
        view.append(contentsOf: output)
        return String(view)
    }

    private mutating func absolutePath(at start: Int) -> Int {
        runStart = output.count
        homeIsBlocked = afterWordOrDot[start]
        stack.removeAll(keepingCapacity: true)
        let end = runEnd(from: start)
        walk(start, end)
        return end
    }

    private mutating func relativePath(at start: Int, _ stop: Int) -> Int {
        runStart = output.count
        homeIsBlocked = true
        stack = [Entry(key: Self.usersKey, isUsers: true)]
        output.append(contentsOf: pool[start..<stop])
        let end = runEnd(from: stop)
        walk(stop, end)
        return end
    }

    private mutating func tildePath(at start: Int) -> Int {
        runStart = output.count
        homeIsBlocked = false
        stack.removeAll(keepingCapacity: true)
        var nameEnd = start + 1
        while nameEnd < count, !Self.endsName(pool[nameEnd]) { nameEnd += 1 }
        output.append("~")
        if nameEnd == start + 1 {
            stack = homeKeys.map { Entry(key: $0, isUsers: Self.isUsersRoot($0)) }
        } else {
            stack = [Entry(key: Self.usersKey, isUsers: true), Entry(key: [], isUsers: false)]
            output.append(contentsOf: Self.maskScalars)
        }
        guard nameEnd < count, pool[nameEnd] == "/" else { return nameEnd }
        let end = runEnd(from: nameEnd)
        walk(nameEnd, end)
        return end
    }

    private mutating func walk(_ start: Int, _ end: Int) {
        var index = start
        while index < end {
            output.append("/")
            index += 1
            var stop = index
            while stop < end, pool[stop] != "/" { stop += 1 }
            component(index..<stop)
            index = stop
        }
    }

    private mutating func component(_ range: Range<Int>) {
        let text = pool[range]
        if text.isEmpty { return }
        if text.allSatisfy({ $0 == "." }), text.count <= 2 {
            output.append(contentsOf: text)
            if text.count == 2 { _ = stack.popLast() }
            return
        }
        let key = Self.key(text)
        stack.append(Entry(key: key, isUsers: Self.isUsersRoot(key)))
        if !homeIsBlocked, isHome {
            output.removeSubrange(runStart...)
            output.append("~")
        } else {
            output.append(contentsOf: isHidden ? Self.maskScalars[...] : text)
        }
    }

    private var isHome: Bool {
        !homeKeys.isEmpty && stack.count == homeKeys.count && zip(stack, homeKeys).allSatisfy { $0.key == $1 }
    }

    private var isHidden: Bool {
        guard stack.count >= 2 else { return false }
        if stack[stack.count - 2].isUsers { return true }
        let parent = homeKeys.dropLast()
        guard !parent.isEmpty, stack.count > parent.count else { return false }
        return zip(stack[(stack.count - 1 - parent.count)..<(stack.count - 1)], parent).allSatisfy { $0.key == $1 }
    }

    private func runEnd(from start: Int) -> Int {
        var end = start
        var open = 0
        while end < count {
            let scalar = pool[end]
            let next = end + 1 < count ? pool[end + 1] : nil
            if Self.lineBreaks.contains(scalar) { break }
            if end > start, tokenStarts[end], startsSpecialToken(at: end) { break }
            if scalar == "/" {
                open = 0
            } else if Self.openers.contains(scalar) {
                open += 1
            } else if Self.brackets.contains(scalar), open > 0 {
                open -= 1
            } else if Self.quotes.contains(scalar) || Self.brackets.contains(scalar), next?.properties.isWhitespace ?? true {
                break
            } else if Self.separators.contains(scalar), next?.properties.isWhitespace ?? false {
                break
            }
            end += 1
        }
        return end
    }

    private func startsSpecialToken(at index: Int) -> Bool {
        pool[index] == "~" ? tildeUse(at: index) : relativeUsersEnd(at: index) != nil
    }

    private func tildeUse(at index: Int) -> Bool {
        let next = nextBase[index + 1]
        guard next < count else { return false }
        let scalar = pool[next]
        if scalar == "/" { return tildeBoundaries[index] }
        return !Self.endsName(scalar)
    }

    private func relativeUsersEnd(at start: Int) -> Int? {
        guard tokenStarts[start] else { return nil }
        let stop = nextEnd[start]
        guard stop < count, stop > start, pool[stop] == "/" else { return nil }
        return Self.rootKeys.contains { matches($0, from: start, to: stop) } ? stop : nil
    }

    private func matches(_ key: [Unicode.Scalar], from start: Int, to stop: Int) -> Bool {
        var matched = 0
        var cursor = nextNonFormat[start]
        while cursor < stop {
            guard matchKey(key, pool[cursor], matched: &matched) else { return false }
            cursor = nextNonFormat[cursor + 1]
        }
        return matched == key.count
    }

    private func matchKey(_ key: [Unicode.Scalar], _ scalar: Unicode.Scalar, matched: inout Int) -> Bool {
        if scalar.isASCII {
            let folded = ("A"..."Z").contains(scalar) ? Unicode.Scalar(UInt8(truncatingIfNeeded: scalar.value + 32)) : scalar
            guard matched < key.count, key[matched] == folded else { return false }
            matched += 1
            return true
        }
        for folded in String(scalar).folding(options: .caseInsensitive, locale: nil).precomposedStringWithCanonicalMapping.unicodeScalars {
            guard matched < key.count, key[matched] == folded else { return false }
            matched += 1
        }
        return true
    }

    private static func isUsersRoot(_ key: [Unicode.Scalar]) -> Bool { key == usersKey || key == homeKey }

    private static func endsName(_ scalar: Unicode.Scalar) -> Bool {
        scalar == "/" || scalar.properties.isWhitespace || Self.quotes.contains(scalar) || Self.brackets.contains(scalar) || Self.separators.contains(scalar)
    }

    private static func key(_ scalars: ArraySlice<Unicode.Scalar>) -> [Unicode.Scalar] {
        let visible = scalars.filter { !ScrubbedText.isFormat($0) }
        if visible.allSatisfy(\.isASCII) {
            return visible.map { ("A"..."Z").contains($0) ? Unicode.Scalar(UInt8(truncatingIfNeeded: $0.value + 32)) : $0 }
        }
        var view = String.UnicodeScalarView()
        view.append(contentsOf: visible)
        return Array(String(view).folding(options: .caseInsensitive, locale: nil).precomposedStringWithCanonicalMapping.unicodeScalars)
    }
}

struct JackinSettingsTexts: Sendable {
    let scrubber: AccountScrubber
    var home = NSHomeDirectory()
    var identity = UserIdentity.current

    func binary(_ path: String?) -> String? { path.map(visible) }

    func configDirectory(draft: String?, saved: String?) -> String { visible(draft ?? saved ?? "") }

    func failure(_ message: String) -> String { visible(message) }

    private func visible(_ text: String) -> String {
        guard scrubber.concealment != .off else { return text }
        return scrubber.adding(identity.labels).scrub(HomeDirectoryMask.masked(text, home: home))
    }
}
