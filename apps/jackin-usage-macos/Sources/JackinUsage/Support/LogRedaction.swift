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
    private static let redactedScalars = Array("[REDACTED]".unicodeScalars)
    private static let jwtPrefix = Array("eyJ".unicodeScalars)
    private static let apiKeys = Pattern(
        [
            "sk-", "pk-", "api_", "key_", "secret_",
            "xai-", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "AIza", "ya29.", "sess-",
        ],
        run: .token,
        minimumRun: 12
    )
    private static let authSchemes: [[Unicode.Scalar]] = ["bearer", "basic", "digest"].map { Array($0.unicodeScalars) }
    private static let bearerProseWords: Set<String> = [
        "token", "tokens", "auth", "header", "scheme", "missing", "invalid", "expired", "required",
    ]
    private static let headerKeys: [[Unicode.Scalar]] = [
        "authorization", "proxy-authorization", "x-api-key", "x-auth-token", "cookie", "set-cookie",
    ].map { Array($0.unicodeScalars) }
    private static let secretKeys: [[Unicode.Scalar]] = [
        "access_token", "refresh_token", "id_token", "api_key", "apikey", "x_api_key",
        "client_secret", "session_token", "session_key", "password", "passwd", "secret", "token", "session",
    ].map { Array($0.unicodeScalars) }
    private static let accounts = Pattern(["account="], run: .account, minimumRun: 1, keepsPrefix: true)
    private static let paths = Pattern(
        ["Users", "home", "opt", "private", "var", "tmp", "Applications", "Volumes", "Library"].map { "/\($0)/" },
        run: .path,
        minimumRun: 1
    )

    static func redactLogMessage(_ message: String) -> String {
        ScrubbedText.capped(redacting(Array(message.unicodeScalars)))
    }

    static func boundedSummary(_ text: String, maxScalars: Int = 256) -> String {
        guard maxScalars > 0 else { return "" }
        let scalars = redacting(Array(text.unicodeScalars))
        var collapsed: [Unicode.Scalar] = []
        collapsed.reserveCapacity(min(scalars.count, maxScalars + 1))
        var pendingSpace = false
        for scalar in scalars {
            if scalar.properties.isWhitespace {
                if !collapsed.isEmpty { pendingSpace = true }
                continue
            }
            if pendingSpace {
                collapsed.append(" ")
                pendingSpace = false
                if collapsed.count > maxScalars { break }
            }
            collapsed.append(scalar)
            if collapsed.count > maxScalars { break }
        }
        if collapsed.count > maxScalars {
            return String(String.UnicodeScalarView(collapsed.prefix(maxScalars))) + ScrubbedText.ellipsis
        }
        return String(String.UnicodeScalarView(collapsed))
    }

    static func redacting(_ message: [Unicode.Scalar]) -> [Unicode.Scalar] {
        let withoutCredentials = ScrubbedText.masking(message, credentialRanges(in: message), with: redacted)
        let withoutJWTs = ScrubbedText.masking(withoutCredentials, jwtRanges(in: withoutCredentials), with: redacted)
        let withoutKeys = masking(apiKeys, in: withoutJWTs, with: redacted)
        let withoutEmails = ScrubbedText.masking(withoutKeys, EmailScanner.ranges(in: FoldedText(withoutKeys)), with: "[EMAIL]")
        return masking(paths, in: masking(accounts, in: withoutEmails, with: redacted), with: "[PATH]")
    }

    private static func credentialRanges(in scalars: [Unicode.Scalar]) -> [Range<Int>] {
        var ranges: [Range<Int>] = []
        var index = 0
        while index < scalars.count {
            let scalar = scalars[index]
            if !scalar.isASCII {
                index += 1
                continue
            }
            if index > 0, isKeyChar(scalars[index - 1]) {
                index += 1
                continue
            }
            if let match = matchHeaderOrKeyValue(in: scalars, at: index) {
                ranges.append(match)
                index = match.upperBound
                continue
            }
            if let match = matchAuthScheme(in: scalars, at: index) {
                ranges.append(match)
                index = match.upperBound
                continue
            }
            index += 1
        }
        return ranges
    }

    private static func matchHeaderOrKeyValue(in scalars: [Unicode.Scalar], at index: Int) -> Range<Int>? {
        let headerKey = headerKeys.first { matchesASCIICaseInsensitive($0, in: scalars, at: index) }
        let matchedKey = headerKey ?? secretKeys.first { matchesASCIICaseInsensitive($0, in: scalars, at: index) }
        guard let matchedKey else { return nil }
        var cursor = index + matchedKey.count
        let enclosingQuote: Unicode.Scalar? =
            (index > 0 && (scalars[index - 1] == "\"" || scalars[index - 1] == "'")) ? scalars[index - 1] : nil
        let hasClosingKeyQuote = enclosingQuote != nil && cursor < scalars.count && scalars[cursor] == enclosingQuote
        if hasClosingKeyQuote {
            cursor += 1
        }
        cursor = skipHorizontalWhitespace(in: scalars, from: cursor)
        guard cursor < scalars.count else { return nil }
        let separator = scalars[cursor]
        guard separator == ":" || separator == "=" else { return nil }
        if hasClosingKeyQuote && separator == "=" { return nil }
        cursor = skipHorizontalWhitespace(in: scalars, from: cursor + 1)
        guard cursor < scalars.count else { return nil }
        let valueStart: Int
        let valueEnd: Int
        if scalars[cursor] == "\"" || scalars[cursor] == "'" {
            let quote = scalars[cursor]
            valueStart = cursor + 1
            var end = valueStart
            var escaped = false
            while end < scalars.count {
                let current = scalars[end]
                if current == "\r" || current == "\n" { break }
                if escaped {
                    escaped = false
                    end += 1
                    continue
                }
                if current == "\\" {
                    escaped = true
                    end += 1
                    continue
                }
                if current == quote { break }
                end += 1
            }
            valueEnd = end
        } else if headerKey != nil && separator == ":" && !hasClosingKeyQuote {
            valueStart = cursor
            var end = valueStart
            while end < scalars.count, scalars[end] != "\r", scalars[end] != "\n", scalars[end] != enclosingQuote {
                end += 1
            }
            while end > valueStart, scalars[end - 1] == " " || scalars[end - 1] == "\t" {
                end -= 1
            }
            valueEnd = end
        } else {
            valueStart = cursor
            var end = valueStart
            while end < scalars.count, !isUnquotedStop(scalars[end]) {
                end += 1
            }
            valueEnd = end
        }
        guard valueEnd > valueStart, !matchesExactRedacted(in: scalars, range: valueStart..<valueEnd) else { return nil }
        return valueStart..<valueEnd
    }

    private static func matchAuthScheme(in scalars: [Unicode.Scalar], at index: Int) -> Range<Int>? {
        guard let scheme = authSchemes.first(where: { matchesASCIICaseInsensitive($0, in: scalars, at: index) }) else {
            return nil
        }
        let afterScheme = index + scheme.count
        let valueStart = skipHorizontalWhitespace(in: scalars, from: afterScheme)
        guard valueStart > afterScheme, valueStart < scalars.count else { return nil }
        var end = valueStart
        while end < scalars.count, !isAuthTokenStop(scalars[end]) {
            end += 1
        }
        guard end > valueStart, !matchesExactRedacted(in: scalars, range: valueStart..<end) else { return nil }
        if scheme == authSchemes[0] {
            let lower = asciiLowercasedString(in: scalars, range: valueStart..<end)
            guard !bearerProseWords.contains(lower) else { return nil }
        } else if end - valueStart < 8 {
            let hasMarker = scalars[valueStart..<end].contains { scalar in
                (scalar >= "0" && scalar <= "9") || scalar == "." || scalar == "/" || scalar == "+" || scalar == "="
                    || scalar == "-" || scalar == "_" || scalar == ":"
            }
            guard hasMarker else { return nil }
        }
        return valueStart..<end
    }

    private static func asciiLowercasedString(in scalars: [Unicode.Scalar], range: Range<Int>) -> String {
        var lowered = String.UnicodeScalarView()
        lowered.reserveCapacity(range.count)
        for offset in range {
            let raw = scalars[offset].value
            if raw >= 65 && raw <= 90, let scalar = Unicode.Scalar(raw + 32) {
                lowered.append(scalar)
            } else {
                lowered.append(scalars[offset])
            }
        }
        return String(lowered)
    }

    private static func skipHorizontalWhitespace(in scalars: [Unicode.Scalar], from start: Int) -> Int {
        var cursor = start
        while cursor < scalars.count, scalars[cursor] == " " || scalars[cursor] == "\t" {
            cursor += 1
        }
        return cursor
    }

    private static func matchesASCIICaseInsensitive(
        _ lowerASCII: [Unicode.Scalar],
        in scalars: [Unicode.Scalar],
        at index: Int
    ) -> Bool {
        guard index + lowerASCII.count <= scalars.count else { return false }
        for offset in 0..<lowerASCII.count {
            let raw = scalars[index + offset].value
            let normalized = (raw >= 65 && raw <= 90) ? raw + 32 : raw
            if normalized != lowerASCII[offset].value { return false }
        }
        return true
    }

    private static func matchesExactRedacted(in scalars: [Unicode.Scalar], range: Range<Int>) -> Bool {
        guard range.count == redactedScalars.count else { return false }
        for offset in 0..<redactedScalars.count where scalars[range.lowerBound + offset] != redactedScalars[offset] {
            return false
        }
        return true
    }

    private static func isKeyChar(_ scalar: Unicode.Scalar) -> Bool {
        scalar.isASCII && (ScrubbedText.isWord(scalar) || scalar == "_" || scalar == "-")
    }

    private static func isUnquotedStop(_ scalar: Unicode.Scalar) -> Bool {
        scalar.properties.isWhitespace || scalar == "&" || scalar == ";" || scalar == "\"" || scalar == "'"
            || scalar == "," || scalar == ")" || scalar == "]" || scalar == "}" || scalar == "<" || scalar == ">"
    }

    private static func isAuthTokenStop(_ scalar: Unicode.Scalar) -> Bool {
        scalar.properties.isWhitespace || scalar == "\"" || scalar == "'" || scalar == "," || scalar == ";"
            || scalar == ")" || scalar == "]" || scalar == "}" || scalar == "<" || scalar == ">"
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
