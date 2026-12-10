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
    private static let lineBreaks = Set("\n\r\u{0B}\u{0C}\u{85}\u{2028}\u{2029}".unicodeScalars)
    private static let quotes = Set("\"'`|".unicodeScalars)
    private static let brackets = Set(")]}>".unicodeScalars)
    private static let openers = Set("([{<".unicodeScalars)
    private static let separators = Set(",;:".unicodeScalars)
    private static let tokenBoundaries = quotes.union(brackets).union(openers).union(separators).union(["="])

    private let pool: [Unicode.Scalar]
    private let count: Int
    private let homeKeys: [[Unicode.Scalar]]
    private var output: [Unicode.Scalar] = []
    private var stack: [Entry] = []
    private var runStart = 0
    private var homeIsBlocked = false

    init(text: String, home: String) {
        pool = Array(text.unicodeScalars)
        count = pool.count
        homeKeys = home.split(separator: "/").map { Self.key(Array($0.unicodeScalars)[...]) }
        output.reserveCapacity(count)
    }

    mutating func run() -> String {
        var index = 0
        while index < count {
            let scalar = pool[index]
            if scalar == "/" {
                index = absolutePath(at: index)
            } else if scalar == "~", startsToken(at: index), tildeUse(at: index) {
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
        homeIsBlocked = followsWordOrDot(start)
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
        while nameEnd < count, !endsTildeName(at: nameEnd) { nameEnd += 1 }
        output.append("~")
        if nameEnd == start + 1 {
            stack = homeKeys.map { Entry(key: $0, isUsers: $0 == Self.usersKey) }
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
        stack.append(Entry(key: key, isUsers: key == Self.usersKey))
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
            if end > start, startsToken(at: end), startsSpecialToken(at: end) { break }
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
        if pool[index] == "~" { return isNameStart(at: index + 1) }
        return relativeUsersEnd(at: index) != nil
    }

    private func tildeUse(at index: Int) -> Bool {
        index + 1 < count && (pool[index + 1] == "/" || isNameStart(at: index + 1))
    }

    private func isNameStart(at index: Int) -> Bool {
        guard index < count else { return false }
        return pool[index] == "_" || pool[index].properties.isAlphabetic
    }

    private func relativeUsersEnd(at start: Int) -> Int? {
        guard startsToken(at: start) else { return nil }
        var stop = start
        while stop < count, !isTokenEnd(pool[stop]) { stop += 1 }
        guard stop < count, stop > start, pool[stop] == "/", Self.key(pool[start..<stop]) == Self.usersKey else { return nil }
        return stop
    }

    private func isTokenEnd(_ scalar: Unicode.Scalar) -> Bool {
        scalar == "/" || scalar.properties.isWhitespace || Self.tokenBoundaries.contains(scalar)
    }

    private func endsTildeName(at index: Int) -> Bool {
        let scalar = pool[index]
        return scalar == "/" || scalar.properties.isWhitespace || Self.quotes.contains(scalar) || Self.brackets.contains(scalar) || Self.separators.contains(scalar)
    }

    private func startsToken(at index: Int) -> Bool {
        guard let previous = previousScalar(before: index) else { return true }
        return previous.properties.isWhitespace || Self.tokenBoundaries.contains(previous)
    }

    private func followsWordOrDot(_ index: Int) -> Bool {
        previousScalar(before: index).map { $0 == "." || ScrubbedText.isWord($0) } ?? false
    }

    private func previousScalar(before index: Int) -> Unicode.Scalar? {
        var cursor = index - 1
        while cursor >= 0 {
            let scalar = pool[cursor]
            if !ScrubbedText.isMark(scalar), !ScrubbedText.isFormat(scalar) { return scalar }
            cursor -= 1
        }
        return nil
    }

    private static func key(_ scalars: ArraySlice<Unicode.Scalar>) -> [Unicode.Scalar] {
        FoldedText(Array(scalars)).scalars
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
