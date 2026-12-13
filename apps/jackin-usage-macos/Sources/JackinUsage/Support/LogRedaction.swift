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
        "access_token", "refresh_token", "id_token", "auth_token", "oauth_token", "bearer_token",
        "access-token", "refresh-token", "id-token", "auth-token", "oauth-token", "bearer-token",
        "x-access-token", "x_access_token", "api_key", "api-key", "apikey", "x_api_key",
        "client_secret", "client-secret", "session_token", "session-token", "session_key", "session-key",
        "password", "passwd", "secret", "token", "session",
    ].map { Array($0.unicodeScalars) }
    private static let compoundSecretSuffixes: [[Unicode.Scalar]] = [
        "_token", "-token", "_secret", "-secret", "_apikey", "-apikey",
        "_api_key", "-api-key", "_session_key", "-session-key", "_password", "-password",
    ].map { Array($0.unicodeScalars) }
    private static let neighborKeywords: [[Unicode.Scalar]] = [
        "authorization", "apikey", "bearer", "secret", "token", "key",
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
        let withoutHighEntropy = ScrubbedText.masking(withoutKeys, highEntropyNeighborRanges(in: withoutKeys), with: redacted)
        let withoutEmails = ScrubbedText.masking(
            withoutHighEntropy,
            EmailScanner.ranges(in: FoldedText(withoutHighEntropy)),
            with: "[EMAIL]"
        )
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
            if let match = matchHeaderOrKeyValue(in: scalars, at: index) {
                ranges.append(match)
                index = match.upperBound
                continue
            }
            if index == 0 || !isKeyChar(scalars[index - 1]),
               let match = matchAuthScheme(in: scalars, at: index) {
                ranges.append(match)
                index = match.upperBound
                continue
            }
            index += 1
        }
        return ranges
    }

    private static func matchHeaderOrKeyValue(in scalars: [Unicode.Scalar], at index: Int) -> Range<Int>? {
        let headerKey: [Unicode.Scalar]?
        let matchedKey: [Unicode.Scalar]?
        if index == 0 || !isKeyChar(scalars[index - 1]) {
            headerKey = headerKeys.first { matchesASCIICaseInsensitive($0, in: scalars, at: index) }
            matchedKey = headerKey ?? secretKeys.first { matchesASCIICaseInsensitive($0, in: scalars, at: index) }
        } else {
            headerKey = nil
            matchedKey = compoundSecretSuffixes.first { matchesASCIICaseInsensitive($0, in: scalars, at: index) }
        }
        guard let matchedKey else { return nil }
        var cursor = index + matchedKey.count
        var probe = cursor
        if probe < scalars.count, scalars[probe] == "\"" || scalars[probe] == "'" {
            probe += 1
        } else if probe + 1 < scalars.count, scalars[probe] == "\\",
                  (scalars[probe + 1] == "\"" || scalars[probe + 1] == "'") {
            probe += 2
        }
        probe = skipHorizontalWhitespace(in: scalars, from: probe)
        guard probe < scalars.count, scalars[probe] == ":" || scalars[probe] == "=" else { return nil }
        let keyStart = resolveKeyStart(in: scalars, from: index, isHeader: headerKey != nil)
        let enclosingQuote: Unicode.Scalar? =
            (keyStart > 0 && (scalars[keyStart - 1] == "\"" || scalars[keyStart - 1] == "'")) ? scalars[keyStart - 1] : nil
        let enclosingBracket: Unicode.Scalar? = (keyStart > 0 && scalars[keyStart - 1] == "[") ? "]" : nil
        let isEscapedKeyQuote = keyStart >= 2 && enclosingQuote != nil && scalars[keyStart - 2] == "\\"
        let hasClosingKeyQuote: Bool
        if let enclosingQuote {
            if isEscapedKeyQuote, cursor + 1 < scalars.count, scalars[cursor] == "\\", scalars[cursor + 1] == enclosingQuote {
                hasClosingKeyQuote = true
                cursor += 2
            } else if !isEscapedKeyQuote, cursor < scalars.count, scalars[cursor] == enclosingQuote {
                hasClosingKeyQuote = true
                cursor += 1
            } else {
                hasClosingKeyQuote = false
            }
        } else {
            hasClosingKeyQuote = false
        }
        cursor = skipHorizontalWhitespace(in: scalars, from: cursor)
        guard cursor < scalars.count else { return nil }
        let separator = scalars[cursor]
        guard separator == ":" || separator == "=" else { return nil }
        cursor = skipHorizontalWhitespace(in: scalars, from: cursor + 1)
        guard cursor < scalars.count else { return nil }
        let valueStart: Int
        let valueEnd: Int
        if let quoted = parseQuotedOrEscapedValue(in: scalars, at: cursor) {
            valueStart = quoted.start
            valueEnd = quoted.end
        } else if headerKey != nil {
            valueStart = cursor
            guard !startsWithRedactedToken(in: scalars, at: valueStart) else { return nil }
            var end = valueStart
            var escaped = false
            while end < scalars.count {
                let current = scalars[end]
                if current == "\r" || current == "\n" { break }
                if !hasClosingKeyQuote, isEscapedKeyQuote, let quote = enclosingQuote {
                    if current == "\\" {
                        var bs = 0
                        while end + bs < scalars.count, scalars[end + bs] == "\\" {
                            bs += 1
                        }
                        if end + bs < scalars.count, scalars[end + bs] == quote {
                            if bs % 2 == 0 {
                                end += bs
                                break
                            }
                            if (bs - 1) % 4 == 0 {
                                end += bs - 1
                                break
                            }
                            end += bs + 1
                            continue
                        }
                        end += bs
                        continue
                    }
                    if current == quote { break }
                } else {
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
                    if !hasClosingKeyQuote, current == enclosingQuote || current == enclosingBracket { break }
                }
                if separator == "=" || hasClosingKeyQuote, isHeaderEqualsDelimiter(current) { break }
                end += 1
            }
            while end > valueStart, scalars[end - 1] == " " || scalars[end - 1] == "\t" {
                end -= 1
            }
            valueEnd = end
        } else {
            valueStart = cursor
            guard !startsWithRedactedToken(in: scalars, at: valueStart) else { return nil }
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
        var cursor = index + scheme.count
        let hadSeparator: Bool
        if cursor < scalars.count, scalars[cursor] == ":" || scalars[cursor] == "=" {
            hadSeparator = true
            cursor += 1
        } else {
            hadSeparator = false
        }
        let tokenStart = skipHorizontalWhitespace(in: scalars, from: cursor)
        guard hadSeparator || tokenStart > cursor, tokenStart < scalars.count else { return nil }
        let valueStart: Int
        let valueEnd: Int
        if let quoted = parseQuotedOrEscapedValue(in: scalars, at: tokenStart) {
            valueStart = quoted.start
            valueEnd = quoted.end
        } else {
            valueStart = tokenStart
            guard !startsWithRedactedToken(in: scalars, at: valueStart) else { return nil }
            var end = valueStart
            while end < scalars.count, !isAuthTokenStop(scalars[end]) {
                end += 1
            }
            valueEnd = end
        }
        guard valueEnd > valueStart, !matchesExactRedacted(in: scalars, range: valueStart..<valueEnd) else { return nil }
        if scheme == authSchemes[0] {
            let lower = asciiLowercasedString(in: scalars, range: valueStart..<valueEnd)
            guard !bearerProseWords.contains(lower) else { return nil }
        } else if valueEnd - valueStart < 8 {
            let hasMarker = scalars[valueStart..<valueEnd].contains { scalar in
                (scalar >= "0" && scalar <= "9") || scalar == "." || scalar == "/" || scalar == "+" || scalar == "="
                    || scalar == "-" || scalar == "_" || scalar == ":"
            }
            guard hasMarker else { return nil }
        }
        return valueStart..<valueEnd
    }

    private static func resolveKeyStart(in scalars: [Unicode.Scalar], from index: Int, isHeader: Bool) -> Int {
        let minStart = max(0, index - 256)
        var keyStart = index
        if !isHeader {
            while keyStart > minStart {
                let prev = scalars[keyStart - 1]
                if isKeyChar(prev) || (prev == "." && keyStart >= minStart + 2 && isKeyChar(scalars[keyStart - 2])) {
                    keyStart -= 1
                } else {
                    break
                }
            }
            return keyStart
        }
        while keyStart >= minStart + 2, scalars[keyStart - 1] == ".", isKeyChar(scalars[keyStart - 2]) {
            keyStart -= 1
            while keyStart > minStart, isKeyChar(scalars[keyStart - 1]) {
                keyStart -= 1
            }
        }
        return keyStart
    }

    private static func parseQuotedOrEscapedValue(in scalars: [Unicode.Scalar], at cursor: Int) -> (start: Int, end: Int)? {
        if scalars[cursor] == "\"" || scalars[cursor] == "'" {
            let start = cursor + 1
            return (start, quotedValueEnd(in: scalars, quote: scalars[cursor], from: start))
        }
        guard scalars[cursor] == "\\" else { return nil }
        var bs = 0
        while cursor + bs < scalars.count, scalars[cursor + bs] == "\\" {
            bs += 1
        }
        guard (bs == 1 || bs == 3),
              cursor + bs < scalars.count,
              (scalars[cursor + bs] == "\"" || scalars[cursor + bs] == "'") else {
            return nil
        }
        let escapedQuote = scalars[cursor + bs]
        let start = cursor + bs + 1
        return (start, escapedQuotedValueEnd(in: scalars, quote: escapedQuote, escapeDepth: bs, from: start))
    }

    private static func escapedQuotedValueEnd(
        in scalars: [Unicode.Scalar],
        quote: Unicode.Scalar,
        escapeDepth: Int,
        from start: Int
    ) -> Int {
        var end = start
        while end < scalars.count {
            if scalars[end] == "\r" || scalars[end] == "\n" { break }
            if scalars[end] == "\\" {
                var bs = 0
                while end + bs < scalars.count, scalars[end + bs] == "\\" {
                    bs += 1
                }
                if end + bs < scalars.count, scalars[end + bs] == quote {
                    if bs % 2 == 0 {
                        end += bs
                        break
                    }
                    let isClosing: Bool = if escapeDepth == 3 {
                        bs == 1 || (bs >= 3 && (bs - 3) % 4 == 0)
                    } else {
                        (bs - 1) % 4 == 0
                    }
                    if isClosing {
                        end += max(0, bs - escapeDepth)
                        break
                    }
                    end += bs + 1
                    continue
                }
                end += bs
                continue
            }
            if scalars[end] == quote { break }
            end += 1
        }
        return end
    }

    private static func quotedValueEnd(in scalars: [Unicode.Scalar], quote: Unicode.Scalar, from start: Int) -> Int {
        var end = start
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
        return end
    }

    private static func asciiLower(_ value: UInt32) -> UInt32 {
        (value >= 65 && value <= 90) ? value + 32 : value
    }

    private static func asciiLowercasedString(in scalars: [Unicode.Scalar], range: Range<Int>) -> String {
        var lowered = String.UnicodeScalarView()
        lowered.reserveCapacity(range.count)
        for offset in range {
            if let scalar = Unicode.Scalar(asciiLower(scalars[offset].value)) {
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
            if asciiLower(scalars[index + offset].value) != lowerASCII[offset].value { return false }
        }
        return true
    }

    private static func startsWithRedactedToken(in scalars: [Unicode.Scalar], at index: Int) -> Bool {
        let end = index + redactedScalars.count
        guard end <= scalars.count, matchesExactRedacted(in: scalars, range: index..<end) else { return false }
        return end == scalars.count || isAuthTokenStop(scalars[end]) || scalars[end] == "&"
    }

    private static func matchesExactRedacted(in scalars: [Unicode.Scalar], range: Range<Int>) -> Bool {
        guard range.count == redactedScalars.count else { return false }
        for offset in 0..<redactedScalars.count where scalars[range.lowerBound + offset] != redactedScalars[offset] {
            return false
        }
        return true
    }

    private static func highEntropyNeighborRanges(in scalars: [Unicode.Scalar]) -> [Range<Int>] {
        var ranges: [Range<Int>] = []
        var index = 0
        while index < scalars.count {
            let scalar = scalars[index]
            if !isOpaqueSecretScalar(scalar) || scalar == "." {
                index += 1
                continue
            }
            let precededByURLScheme = index >= 3
                && scalars[index - 3] == ":"
                && scalars[index - 2] == "/"
                && scalars[index - 1] == "/"
            var end = index + 1
            while end < scalars.count, isOpaqueSecretScalar(scalars[end]) {
                end += 1
            }
            while end < scalars.count, scalars[end] == "=" {
                end += 1
            }
            let rawEnd = end
            while end > index + 32, scalars[end - 1] == "." {
                end -= 1
            }
            if !precededByURLScheme {
                if let match = highEntropyMatch(in: scalars, start: index, end: end) {
                    ranges.append(match)
                }
            }
            index = max(index + 1, rawEnd)
        }
        return ranges
    }

    private static func highEntropyMatch(in scalars: [Unicode.Scalar], start: Int, end: Int) -> Range<Int>? {
        guard end - start >= 32, !matchesExactRedacted(in: scalars, range: start..<end) else { return nil }
        var tracker = EntropyTracker()
        var bestSplit: Int?
        var pos = end - 1
        while pos >= start {
            let scalar = scalars[pos]
            if pos < end - 32, scalar == ".",
               tracker.isHighEntropy,
               endsWithSecretKeywordOrSuffix(in: scalars, from: start, to: pos) {
                bestSplit = pos + 1
            }
            tracker.add(scalar)
            pos -= 1
        }
        if let bestSplit {
            return bestSplit..<end
        }
        guard tracker.isHighEntropy,
              hasNeighborKeyword(in: scalars, before: start, after: end) else {
            return nil
        }
        return start..<end
    }

    private static func endsWithSecretKeywordOrSuffix(in scalars: [Unicode.Scalar], from lower: Int, to upper: Int) -> Bool {
        for keyword in neighborKeywords where upper - lower >= keyword.count {
            let pos = upper - keyword.count
            guard matchesASCIICaseInsensitive(keyword, in: scalars, at: pos) else { continue }
            if pos == lower || !isASCIILetter(scalars[pos - 1]) {
                return true
            }
        }
        for suffix in compoundSecretSuffixes where upper - lower > suffix.count {
            let pos = upper - suffix.count
            if matchesASCIICaseInsensitive(suffix, in: scalars, at: pos) {
                return true
            }
        }
        return false
    }

    private struct EntropyTracker {
        private var lo: UInt64 = 0
        private var hi: UInt64 = 0
        private var hasUpper = false
        private var hasLower = false
        private var hasDigit = false
        private var hasSymbol = false

        mutating func add(_ scalar: Unicode.Scalar) {
            let v = scalar.value
            if v < 64 {
                lo |= UInt64(1) << v
            } else if v < 128 {
                hi |= UInt64(1) << (v - 64)
            }
            if v >= 65 && v <= 90 {
                hasUpper = true
            } else if v >= 97 && v <= 122 {
                hasLower = true
            } else if v >= 48 && v <= 57 {
                hasDigit = true
            } else {
                hasSymbol = true
            }
        }

        var isHighEntropy: Bool {
            let classCount = (hasUpper ? 1 : 0) + (hasLower ? 1 : 0) + (hasDigit ? 1 : 0) + (hasSymbol ? 1 : 0)
            let distinctCount = lo.nonzeroBitCount + hi.nonzeroBitCount
            return (classCount >= 2 && distinctCount >= 10) || distinctCount >= 16
        }
    }

    private static func hasNeighborKeyword(in scalars: [Unicode.Scalar], before start: Int, after end: Int) -> Bool {
        var lineStart = start
        let minBack = max(0, start - 32)
        while lineStart > minBack, scalars[lineStart - 1] != "\r", scalars[lineStart - 1] != "\n" {
            lineStart -= 1
        }
        if containsKeyword(in: scalars, from: lineStart, to: start) {
            return true
        }
        var lineEnd = end
        let maxForward = min(scalars.count, end + 24)
        while lineEnd < maxForward, scalars[lineEnd] != "\r", scalars[lineEnd] != "\n" {
            lineEnd += 1
        }
        return containsKeyword(in: scalars, from: end, to: lineEnd)
    }

    private static func containsKeyword(in scalars: [Unicode.Scalar], from lower: Int, to upper: Int) -> Bool {
        guard upper > lower else { return false }
        var pos = lower
        while pos < upper {
            if pos > 0, isASCIILetter(scalars[pos - 1]) {
                pos += 1
                continue
            }
            for keyword in neighborKeywords {
                let end = pos + keyword.count
                guard end <= upper, matchesASCIICaseInsensitive(keyword, in: scalars, at: pos) else { continue }
                if end == scalars.count || !isASCIILetter(scalars[end]) {
                    return true
                }
                if (scalars[end] == "s" || scalars[end] == "S"),
                   (end + 1 == scalars.count || !isASCIILetter(scalars[end + 1])) {
                    return true
                }
            }
            pos += 1
        }
        return false
    }

    private static func isOpaqueSecretScalar(_ scalar: Unicode.Scalar) -> Bool {
        scalar.isASCII && (
            ScrubbedText.isWord(scalar) || scalar == "_" || scalar == "-" || scalar == "+" || scalar == "."
        )
    }

    private static func isASCIILetter(_ scalar: Unicode.Scalar) -> Bool {
        let v = scalar.value
        return (v >= 65 && v <= 90) || (v >= 97 && v <= 122)
    }

    private static func isHeaderEqualsDelimiter(_ scalar: Unicode.Scalar) -> Bool {
        scalar == "&" || scalar == ";" || scalar == "," || scalar == ")" || scalar == "]"
            || scalar == "}" || scalar == "<" || scalar == ">"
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
