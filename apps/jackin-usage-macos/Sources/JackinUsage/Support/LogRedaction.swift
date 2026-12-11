// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum LogRedaction {
    private struct Pattern {
        enum Run {
            case token
            case account
            case path

            func contains(_ scalar: Unicode.Scalar) -> Bool {
                switch self {
                case .token: LogRedaction.isTokenScalar(scalar)
                case .account: scalar != "," && !scalar.properties.isWhitespace
                case .path: !scalar.properties.isWhitespace && scalar != "\"" && scalar != "'" && scalar != ")"
                }
            }
        }

        let prefixes: [[Unicode.Scalar]]
        let run: Run
        let minimumRun: Int
        let keepsPrefix: Bool

        init(_ prefixes: [String], run: Run, minimumRun: Int, keepsPrefix: Bool = false) {
            self.prefixes = prefixes.map { Array($0.unicodeScalars) }
            self.run = run
            self.minimumRun = minimumRun
            self.keepsPrefix = keepsPrefix
        }
    }

    private static let redacted = "[REDACTED]"
    private static let jwtPrefix = Array("eyJ".unicodeScalars)
    private static let apiKeys = Pattern(["sk-", "pk-", "api_", "key_", "secret_"], run: .token, minimumRun: 12)
    private static let accounts = Pattern(["account="], run: .account, minimumRun: 1, keepsPrefix: true)
    private static let paths = Pattern(
        ["Users", "home", "opt", "private", "var", "tmp", "Applications", "Volumes", "Library"].map { "/\($0)/" },
        run: .path,
        minimumRun: 1
    )

    static func redactLogMessage(_ message: String) -> String {
        ScrubbedText.capped(redacting(Array(message.unicodeScalars)))
    }

    static func redacting(_ message: [Unicode.Scalar]) -> [Unicode.Scalar] {
        let withoutJWTs = ScrubbedText.masking(message, jwtRanges(in: message), with: redacted)
        let withoutKeys = masking(apiKeys, in: withoutJWTs, with: redacted)
        let withoutEmails = ScrubbedText.masking(withoutKeys, EmailScanner.ranges(in: FoldedText(withoutKeys)), with: "[EMAIL]")
        return masking(paths, in: masking(accounts, in: withoutEmails, with: redacted), with: "[PATH]")
    }

    private static func masking(_ pattern: Pattern, in scalars: [Unicode.Scalar], with mask: String) -> [Unicode.Scalar] {
        var ranges: [Range<Int>] = []
        var index = 0
        while index < scalars.count {
            guard let prefix = pattern.prefixes.first(where: { hasPrefix($0, in: scalars, at: index) }) else {
                index += 1
                continue
            }
            let runStart = index + prefix.count
            var end = runStart
            while end < scalars.count, pattern.run.contains(scalars[end]) { end += 1 }
            if end - runStart >= pattern.minimumRun {
                ranges.append((pattern.keepsPrefix ? runStart : index)..<end)
                index = end
            } else {
                index += 1
            }
        }
        return ScrubbedText.masking(scalars, ranges, with: mask)
    }

    private static func jwtRanges(in scalars: [Unicode.Scalar]) -> [Range<Int>] {
        var ranges: [Range<Int>] = []
        var index = 0
        while index < scalars.count {
            guard hasPrefix(jwtPrefix, in: scalars, at: index) else {
                index += 1
                continue
            }
            let header = tokenEnd(in: scalars, from: index + 3)
            if header > index + 3, let end = signatureEnd(in: scalars, after: header) {
                ranges.append(index..<end)
                index = end
            } else {
                index = header
            }
        }
        return ranges
    }

    private static func hasPrefix(_ prefix: [Unicode.Scalar], in scalars: [Unicode.Scalar], at index: Int) -> Bool {
        guard scalars[index] == prefix[0], index + prefix.count <= scalars.count else { return false }
        for offset in 1..<prefix.count where scalars[index + offset] != prefix[offset] { return false }
        return true
    }

    private static func signatureEnd(in scalars: [Unicode.Scalar], after header: Int) -> Int? {
        var end = header
        for _ in 0..<2 {
            guard end < scalars.count, scalars[end] == "." else { return nil }
            let next = tokenEnd(in: scalars, from: end + 1)
            guard next > end + 1 else { return nil }
            end = next
        }
        return end
    }

    private static func tokenEnd(in scalars: [Unicode.Scalar], from start: Int) -> Int {
        var end = start
        while end < scalars.count, isTokenScalar(scalars[end]) { end += 1 }
        return end
    }

    private static func isTokenScalar(_ scalar: Unicode.Scalar) -> Bool {
        scalar.isASCII && (ScrubbedText.isWord(scalar) || scalar == "_" || scalar == "-")
    }
}
