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
    private static let usersFolder = Array("users".unicodeScalars)
    private static let delimiters = Set("\"'`()<>[]{},;:=|\\".unicodeScalars)
    private static let maskScalars = Array(AccountConcealment.mask.unicodeScalars)
    private static let inputLimit = AccountScrubber.maxLength * 2

    static func masked(_ text: String, home: String) -> String {
        let all = text.unicodeScalars
        let scalars = Array(all.prefix(inputLimit))
        let homeParts = home.split(separator: "/").map { Array($0.unicodeScalars) }
        let homeDepth = homeParts.first.flatMap { $0.count == usersFolder.count && matches($0, at: 0, usersFolder) ? homeParts.count - 1 : nil }
        var output: [Unicode.Scalar] = []
        output.reserveCapacity(scalars.count)
        var depth: Int?
        var index = 0
        while index < scalars.count {
            guard scalars[index] == "/" else {
                output.append(scalars[index])
                depth = nil
                index += 1
                continue
            }
            let start = runEnd(scalars, from: index)
            if !homeParts.isEmpty, !followsWord(scalars, before: index), let end = matchEnd(scalars, from: start, parts: homeParts) {
                output.append("~")
                depth = homeDepth
                index = end
            } else if let folder = folderMatch(scalars, from: start) {
                output.append("/")
                output.append(contentsOf: scalars[folder.name])
                output.append("/")
                output.append(contentsOf: maskScalars)
                depth = 1
                index = folder.end
            } else if let current = depth, let end = segmentEnd(scalars, from: start) {
                output.append(contentsOf: scalars[index..<start])
                let segment = scalars[start..<end]
                let isParent = segment.count == 2 && segment.allSatisfy { $0 == "." }
                let isCurrent = segment.count == 1 && segment.first == "."
                let masksName = current == 0 && !isParent && !isCurrent
                if isParent {
                    depth = current > 0 ? current - 1 : nil
                } else if !isCurrent {
                    depth = masksName ? 1 : current + 1
                }
                output.append(contentsOf: masksName ? maskScalars[...] : segment)
                index = end
            } else {
                output.append(contentsOf: scalars[index..<start])
                depth = nil
                index = start
            }
        }
        if all.count > inputLimit { output.append(contentsOf: ScrubbedText.ellipsis.unicodeScalars) }
        var view = String.UnicodeScalarView()
        view.append(contentsOf: output)
        return String(view)
    }

    private static func segmentEnd(_ scalars: [Unicode.Scalar], from start: Int) -> Int? {
        var end = start
        while end < scalars.count, !endsName(scalars, at: end) { end += 1 }
        return end > start ? end : nil
    }

    private static func runEnd(_ scalars: [Unicode.Scalar], from index: Int) -> Int {
        var end = index
        while end < scalars.count {
            if scalars[end] == "/" {
                end += 1
            } else if scalars[end] == ".", end + 1 < scalars.count, scalars[end + 1] == "/" {
                end += 2
            } else {
                break
            }
        }
        return end
    }

    private static func followsWord(_ scalars: [Unicode.Scalar], before index: Int) -> Bool {
        ScrubbedText.nearestScalar(in: scalars, from: index - 1, step: -1).map(ScrubbedText.isWord) ?? false
    }

    private static func lowered(_ scalar: Unicode.Scalar) -> Unicode.Scalar {
        let mapped = scalar.properties.lowercaseMapping.unicodeScalars
        return mapped.count == 1 ? mapped[mapped.startIndex] : scalar
    }

    private static func matches(_ scalars: [Unicode.Scalar], at index: Int, _ part: [Unicode.Scalar]) -> Bool {
        index + part.count <= scalars.count && zip(scalars[index...], part).allSatisfy { lowered($0) == lowered($1) }
    }

    private static func matchEnd(_ scalars: [Unicode.Scalar], from start: Int, parts: [[Unicode.Scalar]]) -> Int? {
        var index = start
        for (position, part) in parts.enumerated() {
            guard matches(scalars, at: index, part) else { return nil }
            index += part.count
            if position < parts.count - 1 {
                let next = runEnd(scalars, from: index)
                guard next > index else { return nil }
                index = next
            }
        }
        return endsName(scalars, at: index) ? index : nil
    }

    private static func folderMatch(_ scalars: [Unicode.Scalar], from start: Int) -> (name: Range<Int>, end: Int)? {
        guard matches(scalars, at: start, usersFolder) else { return nil }
        let afterFolder = start + usersFolder.count
        let nameStart = runEnd(scalars, from: afterFolder)
        guard nameStart > afterFolder, scalars[afterFolder] == "/" else { return nil }
        var end = nameStart
        while end < scalars.count, !endsName(scalars, at: end) { end += 1 }
        return end > nameStart ? (start..<afterFolder, end) : nil
    }

    private static func endsName(_ scalars: [Unicode.Scalar], at index: Int) -> Bool {
        guard index < scalars.count else { return true }
        let scalar = scalars[index]
        return scalar == "/" || scalar.properties.isWhitespace || delimiters.contains(scalar)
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
