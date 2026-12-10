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
        let range: Range<Int>
        let isUsers: Bool
    }

    private static let maskScalars = Array(AccountConcealment.mask.unicodeScalars)
    private static let lineBreaks = Set("\n\r\u{0B}\u{0C}\u{85}\u{2028}\u{2029}".unicodeScalars)
    private static let quotes = Set("\"'`|".unicodeScalars)
    private static let brackets = Set(")]}>".unicodeScalars)
    private static let openers = Set("([{<".unicodeScalars)
    private static let separators = Set(",;:".unicodeScalars)

    private let pool: [Unicode.Scalar]
    private let count: Int
    private let usersFolder: Range<Int>
    private let homeParts: [Range<Int>]
    private var output: [Unicode.Scalar] = []
    private var stack: [Entry] = []
    private var runStart = 0
    private var homeIsBlocked = false

    init(text: String, home: String) {
        var pool = Array(text.unicodeScalars)
        count = pool.count
        usersFolder = count..<(count + 5)
        pool.append(contentsOf: "users".unicodeScalars)
        var parts: [Range<Int>] = []
        for part in home.split(separator: "/") {
            let start = pool.count
            pool.append(contentsOf: part.unicodeScalars)
            parts.append(start..<pool.count)
        }
        homeParts = parts
        self.pool = pool
        output.reserveCapacity(count)
    }

    mutating func run() -> String {
        var index = 0
        while index < count {
            let scalar = pool[index]
            if scalar == "/" {
                index = absolutePath(at: index)
            } else if scalar == "~", !followsWord(index) {
                index = tildePath(at: index)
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
        homeIsBlocked = followsWord(start)
        stack.removeAll(keepingCapacity: true)
        let end = runEnd(from: start)
        walk(start, end)
        return end
    }

    private mutating func tildePath(at start: Int) -> Int {
        runStart = output.count
        homeIsBlocked = false
        stack.removeAll(keepingCapacity: true)
        var nameEnd = start + 1
        while nameEnd < count, !endsTildeName(at: nameEnd) { nameEnd += 1 }
        output.append("~")
        if nameEnd == start + 1 {
            stack = homeParts.map { Entry(range: $0, isUsers: equal($0, usersFolder)) }
        } else {
            stack = [Entry(range: usersFolder, isUsers: true), Entry(range: (start + 1)..<nameEnd, isUsers: false)]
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
        stack.append(Entry(range: range, isUsers: equal(range, usersFolder)))
        if !homeIsBlocked, isHome {
            output.removeSubrange(runStart...)
            output.append("~")
        } else {
            output.append(contentsOf: isHidden ? Self.maskScalars[...] : text)
        }
    }

    private var isHome: Bool {
        !homeParts.isEmpty && stack.count == homeParts.count && zip(stack, homeParts).allSatisfy { equal($0.range, $1) }
    }

    private var isHidden: Bool {
        guard stack.count >= 2 else { return false }
        if stack[stack.count - 2].isUsers { return true }
        let parent = homeParts.dropLast()
        guard !parent.isEmpty, stack.count > parent.count else { return false }
        return zip(stack[(stack.count - 1 - parent.count)..<(stack.count - 1)], parent).allSatisfy { equal($0.range, $1) }
    }

    private func runEnd(from start: Int) -> Int {
        var end = start
        var open = 0
        while end < count {
            let scalar = pool[end]
            let next = end + 1 < count ? pool[end + 1] : nil
            if Self.lineBreaks.contains(scalar) { break }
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

    private func endsTildeName(at index: Int) -> Bool {
        let scalar = pool[index]
        return scalar == "/" || scalar.properties.isWhitespace || Self.quotes.contains(scalar) || Self.brackets.contains(scalar) || Self.separators.contains(scalar)
    }

    private func followsWord(_ index: Int) -> Bool {
        ScrubbedText.nearestScalar(in: pool, from: index - 1, step: -1).map(ScrubbedText.isWord) ?? false
    }

    private func equal(_ left: Range<Int>, _ right: Range<Int>) -> Bool {
        left.count == right.count && zip(pool[left], pool[right]).allSatisfy { Self.lowered($0) == Self.lowered($1) }
    }

    private static func lowered(_ scalar: Unicode.Scalar) -> Unicode.Scalar {
        if scalar.isASCII { return ("A"..."Z").contains(scalar) ? Unicode.Scalar(UInt8(truncatingIfNeeded: scalar.value + 32)) : scalar }
        let mapped = scalar.properties.lowercaseMapping.unicodeScalars
        return mapped.count == 1 ? mapped[mapped.startIndex] : scalar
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
