// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum LogRedaction {
    private struct QuoteDelimiter: Equatable {
        let quote: Unicode.Scalar
        let depth: Int
    }

    private struct Pattern {
        enum Run {
            case token
            case account
            case path

            func contains(_ scalar: Unicode.Scalar) -> Bool {
                switch self {
                case .token: LogRedaction.isTokenScalar(scalar)
                case .account:
                    !scalar.properties.isWhitespace && scalar != "," && scalar != "\"" && scalar != "'"
                        && scalar != ")" && scalar != "}" && scalar != "]" && scalar != ";"
                case .path: !scalar.properties.isWhitespace && scalar != "\"" && scalar != "'" && scalar != ")"
                }
            }
        }

        let prefixes: [[Unicode.Scalar]]
        let run: Run
        let minimumRun: Int
        let keepsPrefix: Bool
        private let firstMaskLo: UInt64
        private let firstMaskHi: UInt64

        init(_ prefixes: [String], run: Run, minimumRun: Int, keepsPrefix: Bool = false) {
            self.prefixes = prefixes.map { Array($0.unicodeScalars) }
            self.run = run
            self.minimumRun = minimumRun
            self.keepsPrefix = keepsPrefix
            var lo: UInt64 = 0
            var hi: UInt64 = 0
            for prefix in self.prefixes {
                if let first = prefix.first, first.value < 128 {
                    let bit = first.value
                    if bit < 64 {
                        lo |= UInt64(1) << bit
                    } else {
                        hi |= UInt64(1) << (bit - 64)
                    }
                }
            }
            self.firstMaskLo = lo
            self.firstMaskHi = hi
        }

        func mayStart(with scalar: Unicode.Scalar) -> Bool {
            let v = scalar.value
            if v < 64 {
                return (firstMaskLo & (UInt64(1) << v)) != 0
            } else if v < 128 {
                return (firstMaskHi & (UInt64(1) << (v - 64))) != 0
            }
            return false
        }
    }

    private static let redacted = "[REDACTED]"
    private static let emailLocalPunctuation = Set("!#$%&'*+/=?^_`{|}~.-".unicodeScalars)
    private static let ellipsisScalar: Unicode.Scalar = "\u{2026}"
    private static let placeholderTokens: [[Unicode.Scalar]] = [redacted, "[EMAIL]", "[PATH]"].map { Array($0.unicodeScalars) }
    private static let redactedLength = placeholderTokens[0].count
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
            }
            collapsed.append(scalar)
        }
        let sanitized = collapsed.isEmpty ? [] : redacting(collapsed)
        if sanitized.count > maxScalars {
            return String(String.UnicodeScalarView(sanitized.prefix(maxScalars))) + ScrubbedText.ellipsis
        }
        return String(String.UnicodeScalarView(sanitized))
    }

    static func redacting(_ message: [Unicode.Scalar]) -> [Unicode.Scalar] {
        let withoutCredentials = ScrubbedText.masking(message, credentialRanges(in: message), with: redacted)
        let withoutJWTs = ScrubbedText.masking(withoutCredentials, jwtRanges(in: withoutCredentials), with: redacted)
        let withoutKeys = masking(apiKeys, in: withoutJWTs, with: redacted)
        let withoutPreEntropy = ScrubbedText.masking(withoutKeys, highEntropyNeighborRanges(in: withoutKeys), with: redacted)
        let emailRanges: [Range<Int>] = if withoutPreEntropy.contains(where: { $0 == "@" || !$0.isASCII }) {
            logEmailRanges(in: FoldedText(withoutPreEntropy))
        } else {
            []
        }
        let withoutEmails = ScrubbedText.masking(
            withoutPreEntropy,
            emailRanges,
            with: "[EMAIL]"
        )
        let withoutNormalized = masking(paths, in: masking(accounts, in: withoutEmails, with: redacted), with: "[PATH]")
        if withoutNormalized == message {
            return withoutNormalized
        }
        var current = withoutNormalized
        for pass in 0..<64 {
            let afterHighEntropy = (pass == 0 && withoutNormalized == withoutPreEntropy)
                ? current
                : ScrubbedText.masking(
                    current,
                    highEntropyNeighborRanges(in: current),
                    with: redacted
                )
            let afterCredentials = ScrubbedText.masking(
                afterHighEntropy,
                credentialRanges(in: afterHighEntropy),
                with: redacted
            )
            let afterAccounts = (afterCredentials == current && pass > 0)
                ? afterCredentials
                : masking(accounts, in: afterCredentials, with: redacted)
            if afterAccounts == current {
                return current
            }
            current = afterAccounts
        }
        return Array(redacted.unicodeScalars)
    }

    private static func isEmailLocal(_ scalar: Unicode.Scalar) -> Bool {
        ScrubbedText.isWord(scalar) || emailLocalPunctuation.contains(scalar)
    }

    private static func isEmailDomain(_ scalar: Unicode.Scalar) -> Bool {
        ScrubbedText.isWord(scalar) || scalar == "." || scalar == "-"
    }

    private static func logEmailRanges(in text: FoldedText) -> [Range<Int>] {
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
            while start > floor, isEmailLocal(scalars[start - 1]) {
                start -= 1
            }
            var trimmedStart = start
            while trimmedStart < index, scalars[trimmedStart] == "'" {
                trimmedStart += 1
            }
            var end = index + 1
            while end < scalars.count, isEmailDomain(scalars[end]) {
                end += 1
            }
            while end > index + 1, !ScrubbedText.isWord(scalars[end - 1]) {
                end -= 1
            }
            if trimmedStart < index, end > index + 1, ScrubbedText.isWord(scalars[index + 1]) {
                result.append(text.originalRange(trimmedStart..<end))
                floor = end
                index = end
            } else {
                index += 1
            }
        }
        return result
    }

    private enum CredentialScan {
        case redact(Range<Int>)
        case skip(to: Int)
    }

    private static func credentialRanges(in scalars: [Unicode.Scalar]) -> [Range<Int>] {
        var ranges: [Range<Int>] = []
        var openQuotes: [QuoteDelimiter] = []
        var lastMatchEnd = -1
        var index = 0
        while index < scalars.count {
            let scalar = scalars[index]
            if scalar == "\r" || scalar == "\n" {
                openQuotes.removeAll(keepingCapacity: true)
                index += 1
                continue
            }
            if scalar == "\\" || scalar == "\"" || scalar == "'" {
                index = consumeQuoteDelimiterForStack(
                    in: scalars,
                    at: index,
                    limit: scalars.count,
                    openQuotes: &openQuotes,
                    afterMaskedSpan: index == lastMatchEnd
                )
                continue
            }
            if !scalar.isASCII {
                index += 1
                continue
            }
            let canStartKey = (index == 0 || !isKeyChar(scalars[index - 1]))
                ? isASCIILetter(scalar)
                : (scalar == "_" || scalar == "-")
            if canStartKey,
               let scan = matchHeaderOrKeyValue(
                   in: scalars,
                   at: index,
                   openQuotes: openQuotes
               ) {
                switch scan {
                case .redact(let match):
                    ranges.append(match)
                    advanceOpenQuotes(
                        &openQuotes,
                        in: scalars,
                        from: index,
                        to: match.lowerBound
                    )
                    lastMatchEnd = match.upperBound
                    index = match.upperBound
                case .skip(to: let nextIndex):
                    advanceOpenQuotes(
                        &openQuotes,
                        in: scalars,
                        from: index,
                        to: nextIndex
                    )
                    index = nextIndex
                }
                continue
            }
            if (scalar == "b" || scalar == "B" || scalar == "d" || scalar == "D"),
               index == 0 || !isKeyChar(scalars[index - 1]),
               let scan = matchAuthScheme(in: scalars, at: index, openQuotes: openQuotes) {
                switch scan {
                case .redact(let match):
                    ranges.append(match)
                    advanceOpenQuotes(
                        &openQuotes,
                        in: scalars,
                        from: index,
                        to: match.lowerBound
                    )
                    lastMatchEnd = match.upperBound
                    index = match.upperBound
                case .skip(to: let nextIndex):
                    advanceOpenQuotes(
                        &openQuotes,
                        in: scalars,
                        from: index,
                        to: nextIndex
                    )
                    index = nextIndex
                }
                continue
            }
            index += 1
        }
        return ranges
    }

    private static func matchHeaderOrKeyValue(
        in scalars: [Unicode.Scalar],
        at index: Int,
        openQuotes: [QuoteDelimiter]
    ) -> CredentialScan? {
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
        let afterKey = index + matchedKey.count
        var probe = afterKey
        let closingKeyDelim = quoteDelimiterForward(in: scalars, at: afterKey)
        if let closingKeyDelim, closingKeyDelim.depth <= 2 {
            probe = closingKeyDelim.delimiterEnd
        }
        probe = skipHorizontalWhitespace(in: scalars, from: probe)
        guard probe < scalars.count, scalars[probe] == ":" || scalars[probe] == "=" else { return nil }
        let keyStart = resolveKeyStart(in: scalars, from: index, isHeader: headerKey != nil)
        let openingKeyDelim = openingQuoteBefore(in: scalars, before: keyStart)
        let enclosingBracket: Unicode.Scalar? = (keyStart > 0 && scalars[keyStart - 1] == "[") ? "]" : nil
        var hasClosingKeyQuote = false
        var cursor = afterKey
        if let closingKeyDelim,
           closingKeyDelim.depth <= 2,
           let openingKeyDelim,
           openingKeyDelim.quote == closingKeyDelim.quote,
           openingKeyDelim.depth == closingKeyDelim.depth {
            hasClosingKeyQuote = true
            cursor = closingKeyDelim.delimiterEnd
        }
        cursor = skipHorizontalWhitespace(in: scalars, from: cursor)
        guard cursor < scalars.count else { return nil }
        let separator = scalars[cursor]
        guard separator == ":" || separator == "=" else { return nil }
        cursor = skipHorizontalWhitespace(in: scalars, from: cursor + 1)
        guard cursor < scalars.count else { return nil }
        var effectiveOpenQuotes = openQuotes
        if hasClosingKeyQuote, let closingKeyDelim {
            _ = popOpenQuote(closingKeyDelim.quote, depth: closingKeyDelim.depth, in: &effectiveOpenQuotes)
        }
        let valueStart: Int
        let valueTrimmedStart: Int
        let valueEnd: Int
        var wasQuoted = false
        if let quoted = parseQuotedOrEscapedValue(in: scalars, at: cursor, outerOpenQuotes: effectiveOpenQuotes) {
            let trimmedStart = skipHorizontalWhitespace(in: scalars, from: quoted.start)
            let effectiveEnd = (!quoted.closed && quoted.end == scalars.count && quoted.end > quoted.start && scalars[quoted.end - 1] == ellipsisScalar)
                ? quoted.end - 1
                : quoted.end
            var continuedEnd: Int?
            if headerKey != nil,
               !hasClosingKeyQuote,
               separator == ":",
               quoted.closed,
               let closeDelim = quoteDelimiterForward(in: scalars, at: quoted.end) {
                let afterQuote = skipHorizontalWhitespace(in: scalars, from: closeDelim.delimiterEnd)
                if afterQuote < scalars.count {
                    var probeStart = afterQuote
                    while probeStart < scalars.count, scalars[probeStart] == ";" || scalars[probeStart] == "," {
                        probeStart = skipHorizontalWhitespace(in: scalars, from: probeStart + 1)
                    }
                    if probeStart < scalars.count,
                       !isHeaderContinuationStop(
                           in: scalars,
                           at: probeStart,
                           enclosingBracket: enclosingBracket,
                           effectiveOpenQuotes: effectiveOpenQuotes
                       ) {
                        let tailEnd = unquotedHeaderValueEnd(
                            in: scalars,
                            from: probeStart,
                            enclosingBracket: enclosingBracket,
                            effectiveOpenQuotes: effectiveOpenQuotes,
                            stopAtStructDelimiter: false
                        )
                        if tailEnd > probeStart {
                            continuedEnd = tailEnd
                        }
                    }
                }
            }
            if let continuedEnd {
                valueStart = cursor
                valueTrimmedStart = cursor
                valueEnd = continuedEnd
            } else {
                guard trimmedStart < effectiveEnd else { return nil }
                wasQuoted = true
                valueStart = quoted.start
                valueTrimmedStart = trimmedStart
                valueEnd = quoted.end
            }
        } else if headerKey != nil {
            valueStart = cursor
            valueTrimmedStart = valueStart
            valueEnd = unquotedHeaderValueEnd(
                in: scalars,
                from: valueStart,
                enclosingBracket: hasClosingKeyQuote ? nil : enclosingBracket,
                effectiveOpenQuotes: effectiveOpenQuotes,
                stopAtStructDelimiter: separator == "=" || hasClosingKeyQuote
            )
        } else {
            valueStart = cursor
            valueTrimmedStart = valueStart
            valueEnd = unquotedScanEnd(in: scalars, from: valueStart, stopPredicate: isUnquotedStop)
        }
        guard valueEnd > valueStart else { return nil }
        if isPlaceholderOnlyValue(
            in: scalars,
            range: valueTrimmedStart..<valueEnd,
            allowRedactedDotTail: !wasQuoted && headerKey == nil
        )
            || isTruncatedPlaceholder(in: scalars, range: valueTrimmedStart..<valueEnd)
            || isTerminalEllipsisOnly(in: scalars, range: valueTrimmedStart..<valueEnd) {
            return .skip(to: valueEnd)
        }
        return .redact(valueStart..<valueEnd)
    }

    private static func isHeaderContinuationStop(
        in scalars: [Unicode.Scalar],
        at index: Int,
        enclosingBracket: Unicode.Scalar?,
        effectiveOpenQuotes: [QuoteDelimiter]
    ) -> Bool {
        let current = scalars[index]
        if current == "\r" || current == "\n" || current == "," || current == ";"
            || current == ")" || current == "]" || current == "}" || current == "&"
            || current == enclosingBracket
            || isTerminalEllipsisOnly(in: scalars, range: index..<scalars.count) {
            return true
        }
        if (current == "\"" || current == "'" || current == "\\"),
           let delim = quoteDelimiterForward(in: scalars, at: index),
           delim.depth <= 2,
           closesOpenQuote(delim.quote, depth: delim.depth, in: effectiveOpenQuotes) {
            return true
        }
        return false
    }

    private static func matchAuthScheme(
        in scalars: [Unicode.Scalar],
        at index: Int,
        openQuotes: [QuoteDelimiter]
    ) -> CredentialScan? {
        guard let scheme = authSchemes.first(where: { matchesASCIICaseInsensitive($0, in: scalars, at: index) }) else {
            return nil
        }
        let afterScheme = index + scheme.count
        var cursor = skipHorizontalWhitespace(in: scalars, from: afterScheme)
        var hadSeparator = false
        if cursor < scalars.count, scalars[cursor] == ":" || scalars[cursor] == "=" {
            hadSeparator = true
            cursor = skipHorizontalWhitespace(in: scalars, from: cursor + 1)
        }
        guard hadSeparator || cursor > afterScheme, cursor < scalars.count else { return nil }
        let valueStart: Int
        let valueTrimmedStart: Int
        let valueEnd: Int
        let wasQuoted: Bool
        if let quoted = parseQuotedOrEscapedValue(in: scalars, at: cursor, outerOpenQuotes: openQuotes) {
            let trimmedStart = skipHorizontalWhitespace(in: scalars, from: quoted.start)
            guard isPlausibleQuotedValue(in: scalars, range: quoted.start..<quoted.end) else {
                return nil
            }
            wasQuoted = true
            valueStart = quoted.start
            valueTrimmedStart = trimmedStart
            valueEnd = quoted.end
        } else {
            wasQuoted = false
            valueStart = cursor
            valueTrimmedStart = valueStart
            valueEnd = unquotedScanEnd(in: scalars, from: valueStart, stopPredicate: isAuthTokenStop)
        }
        guard valueEnd > valueStart else { return nil }
        if isPlaceholderOnlyValue(
            in: scalars,
            range: valueTrimmedStart..<valueEnd,
            allowRedactedDotTail: !wasQuoted
        )
            || isTruncatedPlaceholder(in: scalars, range: valueTrimmedStart..<valueEnd)
            || isTerminalEllipsisOnly(in: scalars, range: valueTrimmedStart..<valueEnd) {
            return .skip(to: valueEnd)
        }
        let hasTerminalEllipsis = valueEnd == scalars.count
            && valueEnd > valueTrimmedStart
            && scalars[valueEnd - 1] == ellipsisScalar
        var effectiveEnd = hasTerminalEllipsis ? valueEnd - 1 : valueEnd
        if hasTerminalEllipsis {
            while effectiveEnd > valueTrimmedStart, scalars[effectiveEnd - 1] == "\\" {
                effectiveEnd -= 1
            }
        }
        guard effectiveEnd > valueTrimmedStart,
              !(effectiveEnd - valueTrimmedStart == 1 && (scalars[valueTrimmedStart] == ":" || scalars[valueTrimmedStart] == "=")) else {
            return nil
        }
        if scheme == authSchemes[0] {
            let lower = asciiLowercasedString(in: scalars, range: valueTrimmedStart..<effectiveEnd)
            if hasTerminalEllipsis {
                guard !bearerProseWords.contains(where: { $0.hasPrefix(lower) }) else { return nil }
            } else {
                guard !bearerProseWords.contains(lower) else { return nil }
            }
        } else if effectiveEnd - valueStart < 8 {
            let hasMarker = scalars[valueStart..<effectiveEnd].contains { scalar in
                (scalar >= "0" && scalar <= "9") || scalar == "." || scalar == "/" || scalar == "+" || scalar == "="
                    || scalar == "-" || scalar == "_" || scalar == ":"
            }
            guard hasMarker else { return nil }
        }
        return .redact(valueStart..<valueEnd)
    }

    private static func resolveKeyStart(in scalars: [Unicode.Scalar], from index: Int, isHeader: Bool) -> Int {
        var keyStart = index
        if !isHeader {
            while keyStart > 0 {
                let prev = scalars[keyStart - 1]
                if isKeyChar(prev) || (prev == "." && keyStart >= 2 && isKeyChar(scalars[keyStart - 2])) {
                    keyStart -= 1
                } else {
                    break
                }
            }
            return keyStart
        }
        while keyStart >= 2, scalars[keyStart - 1] == ".", isKeyChar(scalars[keyStart - 2]) {
            keyStart -= 1
            while keyStart > 0, isKeyChar(scalars[keyStart - 1]) {
                keyStart -= 1
            }
        }
        return keyStart
    }

    private static func isPlausibleQuotedValue(in scalars: [Unicode.Scalar], range: Range<Int>) -> Bool {
        let trimmedStart = skipHorizontalWhitespace(in: scalars, from: range.lowerBound)
        guard trimmedStart < range.upperBound else { return false }
        return scalars[trimmedStart..<range.upperBound].contains { $0.isASCII && !isAuthTokenStop($0) }
    }

    private static func isUnclosedInnerQuoteStart(
        in scalars: [Unicode.Scalar],
        at end: Int,
        start: Int,
        delimiterEnd: Int
    ) -> Bool {
        guard end > start,
              (scalars[end - 1] == " " || scalars[end - 1] == "\t" || scalars[end - 1] == "=" || scalars[end - 1] == ":"),
              delimiterEnd < scalars.count,
              !isTerminalEllipsisOnly(in: scalars, range: delimiterEnd..<scalars.count) else {
            return false
        }
        let next = scalars[delimiterEnd]
        return !next.properties.isWhitespace
    }

    private static func matchingOpenQuoteIndex(
        _ quote: Unicode.Scalar,
        depth: Int,
        in openQuotes: [QuoteDelimiter]
    ) -> Int? {
        if let exact = openQuotes.lastIndex(where: { $0.quote == quote && $0.depth == depth }) {
            return exact
        }
        guard let higher = openQuotes.lastIndex(where: { $0.quote == quote && depth < $0.depth }) else {
            return nil
        }
        for index in (higher + 1)..<openQuotes.count where openQuotes[index].depth <= depth {
            return nil
        }
        return higher
    }

    private static func closesOpenQuote(
        _ quote: Unicode.Scalar,
        depth: Int,
        in openQuotes: [QuoteDelimiter]
    ) -> Bool {
        matchingOpenQuoteIndex(quote, depth: depth, in: openQuotes) != nil
    }

    @discardableResult
    private static func popOpenQuote(
        _ quote: Unicode.Scalar,
        depth: Int,
        in openQuotes: inout [QuoteDelimiter]
    ) -> Bool {
        guard let matchIndex = matchingOpenQuoteIndex(quote, depth: depth, in: openQuotes) else {
            return false
        }
        openQuotes.removeSubrange(matchIndex..<openQuotes.count)
        return true
    }

    private static func applyQuoteEvent(
        quote: Unicode.Scalar,
        depth: Int,
        openQuotes: inout [QuoteDelimiter]
    ) {
        if popOpenQuote(quote, depth: depth, in: &openQuotes) {
            return
        }
        openQuotes.append(QuoteDelimiter(quote: quote, depth: depth))
    }

    private static func consumeQuoteDelimiterForStack(
        in scalars: [Unicode.Scalar],
        at index: Int,
        limit: Int,
        openQuotes: inout [QuoteDelimiter],
        afterMaskedSpan: Bool = false
    ) -> Int {
        if scalars[index] == "\\" {
            var bs = 0
            while index + bs < limit, scalars[index + bs] == "\\" {
                bs += 1
            }
            if index + bs < limit, scalars[index + bs] == "\"" || scalars[index + bs] == "'" {
                let info = escapeDepthInfo(backslashCount: bs)
                if info.depth <= 2 {
                    applyQuoteEvent(
                        quote: scalars[index + bs],
                        depth: info.depth,
                        openQuotes: &openQuotes
                    )
                }
                return index + bs + 1
            }
            return index + bs
        }
        if scalars[index] == "'",
           index + 1 < limit,
           ScrubbedText.isWord(scalars[index + 1]),
           !startsCredentialKey(in: scalars, at: index + 1) {
            if !afterMaskedSpan, index > 0, ScrubbedText.isWord(scalars[index - 1]) {
                return index + 1
            }
            if !closesOpenQuote("'", depth: 0, in: openQuotes),
               (afterMaskedSpan || endsWithPlaceholder(in: scalars, before: index)) {
                return index + 1
            }
        }
        applyQuoteEvent(quote: scalars[index], depth: 0, openQuotes: &openQuotes)
        return index + 1
    }

    private static func isWordContraction(
        in scalars: [Unicode.Scalar],
        at index: Int,
        minBefore: Int,
        limit: Int
    ) -> Bool {
        scalars[index] == "'"
            && index > minBefore
            && ScrubbedText.isWord(scalars[index - 1])
            && index + 1 < limit
            && ScrubbedText.isWord(scalars[index + 1])
    }

    private static func startsCredentialKey(in scalars: [Unicode.Scalar], at start: Int) -> Bool {
        if accounts.prefixes.contains(where: { hasPrefix($0, in: scalars, at: start) }) {
            return true
        }
        if let scheme = authSchemes.first(where: { matchesASCIICaseInsensitive($0, in: scalars, at: start) }) {
            let afterScheme = start + scheme.count
            if afterScheme < scalars.count {
                let next = scalars[afterScheme]
                if next == " " || next == "\t" || next == ":" || next == "=" {
                    return true
                }
            }
        }
        var segmentStart = start
        var end = start
        while true {
            while end < scalars.count, isKeyChar(scalars[end]) {
                end += 1
            }
            guard end > segmentStart else { return false }
            if end < scalars.count, scalars[end] == ".", end + 1 < scalars.count, isKeyChar(scalars[end + 1]) {
                segmentStart = end + 1
                end += 1
                continue
            }
            break
        }
        let len = end - segmentStart
        let matched = headerKeys.contains { $0.count == len && matchesASCIICaseInsensitive($0, in: scalars, at: segmentStart) }
            || secretKeys.contains { $0.count == len && matchesASCIICaseInsensitive($0, in: scalars, at: segmentStart) }
            || compoundSecretSuffixes.contains {
                len > $0.count && matchesASCIICaseInsensitive($0, in: scalars, at: end - $0.count)
            }
        guard matched else { return false }
        let sep = skipHorizontalWhitespace(in: scalars, from: end)
        return sep < scalars.count && (scalars[sep] == ":" || scalars[sep] == "=")
    }

    private static func advanceOpenQuotes(
        _ openQuotes: inout [QuoteDelimiter],
        in scalars: [Unicode.Scalar],
        from start: Int,
        to end: Int
    ) {
        var pos = start
        while pos < end {
            let current = scalars[pos]
            if current == "\r" || current == "\n" {
                openQuotes.removeAll(keepingCapacity: true)
                pos += 1
            } else if current == "\\" || current == "\"" || current == "'" {
                pos = consumeQuoteDelimiterForStack(
                    in: scalars,
                    at: pos,
                    limit: end,
                    openQuotes: &openQuotes
                )
            } else {
                pos += 1
            }
        }
    }

    private static func escapeDepthInfo(backslashCount bs: Int) -> (depth: Int, textSlashes: Int) {
        if bs % 2 == 0 {
            return (0, bs)
        }
        let depth = (bs + 1).trailingZeroBitCount
        let consumedSlashes = depth < Int.bitWidth - 1 ? ((1 << depth) - 1) : bs
        return (depth, bs - consumedSlashes)
    }

    private static func openingQuoteBefore(in scalars: [Unicode.Scalar], before index: Int) -> (quote: Unicode.Scalar, depth: Int)? {
        guard index > 0, scalars[index - 1] == "\"" || scalars[index - 1] == "'" else { return nil }
        var bs = 0
        while index - 2 - bs >= 0, scalars[index - 2 - bs] == "\\" {
            bs += 1
        }
        let info = escapeDepthInfo(backslashCount: bs)
        guard info.depth <= 2 else { return nil }
        return (scalars[index - 1], info.depth)
    }

    private static func quoteDelimiterForward(
        in scalars: [Unicode.Scalar],
        at index: Int
    ) -> (quote: Unicode.Scalar, depth: Int, delimiterEnd: Int)? {
        guard index < scalars.count else { return nil }
        var bs = 0
        while index + bs < scalars.count, scalars[index + bs] == "\\" {
            bs += 1
        }
        let quotePos = index + bs
        guard quotePos < scalars.count, scalars[quotePos] == "\"" || scalars[quotePos] == "'" else { return nil }
        let info = escapeDepthInfo(backslashCount: bs)
        guard info.textSlashes == 0 else { return nil }
        return (scalars[quotePos], info.depth, quotePos + 1)
    }

    private static func isConflictedClosingPunctuation(_ scalar: Unicode.Scalar) -> Bool {
        scalar == "," || scalar == "}" || scalar == "]" || scalar == ";" || scalar == ")" || scalar == "+"
            || scalar == "*" || scalar == "&" || scalar == "|" || scalar == "?" || scalar == "!" || scalar == "<"
            || scalar == ">" || scalar == "=" || scalar == ":"
    }

    private static func isConflictedStructOrOperator(_ scalar: Unicode.Scalar) -> Bool {
        scalar.properties.isWhitespace || scalar == "(" || scalar == ")" || scalar == "[" || scalar == "]"
            || scalar == "{" || scalar == "}" || scalar == "," || scalar == ";" || scalar == ":"
            || scalar == "=" || scalar == "+"
    }

    private static func isConflictedReopenSpanValid(
        in scalars: [Unicode.Scalar],
        start: Int,
        end: Int,
        closed: Bool
    ) -> Bool {
        guard start < end else { return false }
        let first = scalars[start]
        let trimmedStart = skipHorizontalWhitespace(in: scalars, from: start)
        var trimmedEnd = end
        while trimmedEnd > trimmedStart, scalars[trimmedEnd - 1] == " " || scalars[trimmedEnd - 1] == "\t" {
            trimmedEnd -= 1
        }
        guard trimmedStart < trimmedEnd else { return false }
        let lead = scalars[trimmedStart]
        if isConflictedClosingPunctuation(lead) {
            let allowsClosedTokenLead = lead == ";" || lead == "!" || lead == "=" || lead == ":"
            guard allowsClosedTokenLead,
                  closed,
                  trimmedStart + 1 < trimmedEnd,
                  !scalars[(trimmedStart + 1)..<trimmedEnd].contains(where: isConflictedStructOrOperator) else {
                return false
            }
        }
        guard scalars[trimmedStart..<trimmedEnd].contains(where: { $0.isASCII && ScrubbedText.isWord($0) }) else {
            return false
        }
        if lead == "." {
            guard closed else { return false }
            return !scalars[trimmedStart..<trimmedEnd].contains(where: isConflictedStructOrOperator)
                && trimmedStart + 1 < trimmedEnd
        }
        if first.properties.isWhitespace {
            guard closed else { return false }
            return !scalars[trimmedStart..<trimmedEnd].contains(where: { $0.properties.isWhitespace })
        }
        return true
    }

    private static func valueOuterQuotesAfterOpening(
        quote: Unicode.Scalar,
        depth: Int,
        delimiterEnd: Int,
        in scalars: [Unicode.Scalar],
        outerOpenQuotes: [QuoteDelimiter]
    ) -> (quotes: [QuoteDelimiter], wasConflicted: Bool)? {
        guard let matchIndex = matchingOpenQuoteIndex(quote, depth: depth, in: outerOpenQuotes) else {
            return (outerOpenQuotes, false)
        }
        guard delimiterEnd < scalars.count else { return nil }
        let next = scalars[delimiterEnd]
        guard next != "\r", next != "\n" else { return nil }
        var filtered = outerOpenQuotes
        filtered.removeSubrange(matchIndex..<filtered.count)
        return (filtered, true)
    }

    private static func parseQuotedOrEscapedValue(
        in scalars: [Unicode.Scalar],
        at cursor: Int,
        outerOpenQuotes: [QuoteDelimiter] = [],
        maxEscapeDepth: Int = 2
    ) -> (start: Int, end: Int, closed: Bool)? {
        guard let opening = quoteDelimiterForward(in: scalars, at: cursor),
              opening.depth <= maxEscapeDepth,
              let resolved = valueOuterQuotesAfterOpening(
                  quote: opening.quote,
                  depth: opening.depth,
                  delimiterEnd: opening.delimiterEnd,
                  in: scalars,
                  outerOpenQuotes: outerOpenQuotes
              ) else {
            return nil
        }
        let result = quotedValueEnd(
            in: scalars,
            quote: opening.quote,
            escapeDepth: opening.depth,
            from: opening.delimiterEnd,
            outerOpenQuotes: resolved.quotes
        )
        if resolved.wasConflicted,
           !isConflictedReopenSpanValid(in: scalars, start: opening.delimiterEnd, end: result.end, closed: result.closed) {
            return nil
        }
        return (opening.delimiterEnd, result.end, result.closed)
    }

    private static func quotedValueEnd(
        in scalars: [Unicode.Scalar],
        quote: Unicode.Scalar,
        escapeDepth: Int,
        from start: Int,
        outerOpenQuotes: [QuoteDelimiter] = []
    ) -> (end: Int, closed: Bool) {
        var end = start
        while end < scalars.count {
            if scalars[end] == "\r" || scalars[end] == "\n" { return (end, false) }
            if scalars[end] == "\\" {
                var bs = 0
                while end + bs < scalars.count, scalars[end + bs] == "\\" {
                    bs += 1
                }
                if end + bs < scalars.count, scalars[end + bs] == quote {
                    let info = escapeDepthInfo(backslashCount: bs)
                    if closesOpenQuote(quote, depth: info.depth, in: outerOpenQuotes) {
                        return (end + info.textSlashes, false)
                    }
                    if info.depth <= escapeDepth {
                        return (end + info.textSlashes, true)
                    }
                    end += bs + 1
                    continue
                }
                if end + bs < scalars.count, scalars[end + bs] == "\"" || scalars[end + bs] == "'" {
                    let next = scalars[end + bs]
                    let info = escapeDepthInfo(backslashCount: bs)
                    if closesOpenQuote(next, depth: info.depth, in: outerOpenQuotes) {
                        return (end + info.textSlashes, false)
                    }
                    if outerOpenQuotes.contains(where: { $0.quote == next }) {
                        end += bs + 1
                        continue
                    }
                }
                end += bs
                continue
            }
            if (scalars[end] == "\"" || scalars[end] == "'"),
               closesOpenQuote(scalars[end], depth: 0, in: outerOpenQuotes) {
                return (end, false)
            }
            if scalars[end] == quote { return (end, true) }
            end += 1
        }
        return (end, false)
    }

    private static func unquotedHeaderValueEnd(
        in scalars: [Unicode.Scalar],
        from start: Int,
        enclosingBracket: Unicode.Scalar?,
        effectiveOpenQuotes: [QuoteDelimiter],
        stopAtStructDelimiter: Bool
    ) -> Int {
        var end = start
        var activeOpenQuotes = effectiveOpenQuotes
        while end < scalars.count {
            let current = scalars[end]
            if current == "\r" || current == "\n" { break }
            if current == "[", let placeholderLength = matchingPlaceholderLength(in: scalars, at: end) {
                end += placeholderLength
                continue
            }
            if (current == "\"" || current == "'" || current == "\\"),
               end > start,
               (scalars[end - 1] == " " || scalars[end - 1] == "\t" || scalars[end - 1] == "=" || scalars[end - 1] == ":"),
               let inner = quoteDelimiterForward(in: scalars, at: end),
               inner.depth <= 2,
               let resolved = valueOuterQuotesAfterOpening(
                   quote: inner.quote,
                   depth: inner.depth,
                   delimiterEnd: inner.delimiterEnd,
                   in: scalars,
                   outerOpenQuotes: activeOpenQuotes
               ),
               !(resolved.wasConflicted && inner.delimiterEnd < scalars.count && scalars[inner.delimiterEnd].properties.isWhitespace) {
                let scan = quotedValueEnd(
                    in: scalars,
                    quote: inner.quote,
                    escapeDepth: inner.depth,
                    from: inner.delimiterEnd,
                    outerOpenQuotes: resolved.quotes
                )
                let delimiterCheckStart = (scan.closed
                    && inner.delimiterEnd < scan.end
                    && (scalars[inner.delimiterEnd] == ";"
                        || scalars[inner.delimiterEnd] == "!"
                        || scalars[inner.delimiterEnd] == "="
                        || scalars[inner.delimiterEnd] == ":"))
                    ? inner.delimiterEnd + 1
                    : inner.delimiterEnd
                let allowsConflicted = !resolved.wasConflicted
                    || !stopAtStructDelimiter
                    || (!scalars[delimiterCheckStart..<scan.end].contains(where: isHeaderEqualsDelimiter)
                        && !(scan.end == scalars.count
                             && scan.end > inner.delimiterEnd
                             && scalars[scan.end - 1] == ellipsisScalar
                             && isPlaceholderOnlyValue(in: scalars, range: start..<end)))
                let reopenAllowed = allowsConflicted
                    && (!resolved.wasConflicted
                        || isConflictedReopenSpanValid(
                            in: scalars,
                            start: inner.delimiterEnd,
                            end: scan.end,
                            closed: scan.closed
                        ))
                if reopenAllowed {
                    let isNonEmpty = skipHorizontalWhitespace(in: scalars, from: inner.delimiterEnd) < scan.end
                    if scan.closed {
                        let closeDelim = quoteDelimiterForward(in: scalars, at: scan.end)
                        let closeDepth = closeDelim?.depth ?? inner.depth
                        if (isNonEmpty || !stopAtStructDelimiter),
                           !closesOpenQuote(closeDelim?.quote ?? inner.quote, depth: closeDepth, in: resolved.quotes),
                           let afterClose = closeDelim?.delimiterEnd {
                            end = afterClose
                            continue
                        }
                        if !isNonEmpty {
                            break
                        }
                    } else if resolved.wasConflicted, isNonEmpty {
                        activeOpenQuotes = resolved.quotes
                        end = inner.delimiterEnd
                        continue
                    }
                }
            }
            if current == "\\" {
                var bs = 0
                while end + bs < scalars.count, scalars[end + bs] == "\\" {
                    bs += 1
                }
                if end + bs < scalars.count {
                    let next = scalars[end + bs]
                    if next == "\"" || next == "'" {
                        let info = escapeDepthInfo(backslashCount: bs)
                        if closesOpenQuote(next, depth: info.depth, in: activeOpenQuotes) {
                            end += info.textSlashes
                            break
                        }
                        if activeOpenQuotes.contains(where: { $0.quote == next }),
                           !(stopAtStructDelimiter && isTerminalEllipsisOnly(in: scalars, range: (end + bs + 1)..<scalars.count)) {
                            end += bs + 1
                            continue
                        }
                        if stopAtStructDelimiter
                            && (info.depth == 0
                                || !isUnclosedInnerQuoteStart(in: scalars, at: end, start: start, delimiterEnd: end + bs + 1)) {
                            end += info.textSlashes
                            break
                        }
                        end += bs + 1
                        continue
                    }
                }
                end += bs
                continue
            }
            if current == enclosingBracket { break }
            if (current == "\"" || current == "'"), closesOpenQuote(current, depth: 0, in: activeOpenQuotes) { break }
            if stopAtStructDelimiter, isHeaderEqualsDelimiter(current) { break }
            if stopAtStructDelimiter,
               (current == "\"" || current == "'"),
               !isWordContraction(in: scalars, at: end, minBefore: start, limit: scalars.count),
               !isUnclosedInnerQuoteStart(in: scalars, at: end, start: start, delimiterEnd: end + 1) {
                break
            }
            end += 1
        }
        while end > start, scalars[end - 1] == " " || scalars[end - 1] == "\t" {
            end -= 1
        }
        return end
    }

    private static func unquotedScanEnd(
        in scalars: [Unicode.Scalar],
        from start: Int,
        stopPredicate: (Unicode.Scalar) -> Bool
    ) -> Int {
        var end = start
        while end < scalars.count {
            let current = scalars[end]
            if current == "[", let placeholderLength = matchingPlaceholderLength(in: scalars, at: end) {
                end += placeholderLength
                continue
            }
            if current == "\\" {
                var bs = 0
                while end + bs < scalars.count, scalars[end + bs] == "\\" {
                    bs += 1
                }
                if end + bs < scalars.count {
                    let next = scalars[end + bs]
                    if next == "\"" || next == "'" {
                        if bs % 2 == 0 {
                            end += bs
                        }
                        break
                    }
                }
                end += bs
                continue
            }
            if stopPredicate(current) { break }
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

    private static func isPlaceholderOnlyValue(
        in scalars: [Unicode.Scalar],
        range: Range<Int>,
        allowRedactedDotTail: Bool = false
    ) -> Bool {
        var pos = range.lowerBound
        var sawPlaceholder = false
        var startedWithRedacted = false
        while pos < range.upperBound {
            let current = scalars[pos]
            if current == " " || current == "\t" {
                pos += 1
                continue
            }
            if let len = matchingPlaceholderLength(in: scalars, at: pos), pos + len <= range.upperBound {
                if !sawPlaceholder, len == redactedLength, scalars[pos + 1] == "R" {
                    startedWithRedacted = true
                }
                sawPlaceholder = true
                pos += len
                continue
            }
            break
        }
        guard sawPlaceholder else { return false }
        if pos == range.upperBound
            || isTerminalEllipsisOnly(in: scalars, range: pos..<range.upperBound)
            || isTruncatedPlaceholder(in: scalars, range: pos..<range.upperBound) {
            return true
        }
        if allowRedactedDotTail,
           startedWithRedacted,
           pos == range.lowerBound + redactedLength,
           scalars[pos] == ".",
           pos + 1 < range.upperBound {
            let hasTerminalEllipsis = range.upperBound == scalars.count && scalars[range.upperBound - 1] == ellipsisScalar
            var tailEnd = hasTerminalEllipsis ? range.upperBound - 1 : range.upperBound
            if hasTerminalEllipsis {
                while tailEnd > pos + 1, scalars[tailEnd - 1] == "\\" {
                    tailEnd -= 1
                }
            }
            let tail = (pos + 1)..<tailEnd
            if !hasTerminalEllipsis, tail.isEmpty {
                return false
            }
            return tail.count <= 16 && scalars[tail].allSatisfy {
                ($0 >= "a" && $0 <= "z") || ($0 >= "A" && $0 <= "Z")
            }
        }
        return false
    }

    private static func matchesPlaceholder(_ token: [Unicode.Scalar], in scalars: [Unicode.Scalar], at index: Int) -> Bool {
        let end = index + token.count
        guard end <= scalars.count else { return false }
        for offset in 0..<token.count where scalars[index + offset] != token[offset] {
            return false
        }
        return true
    }

    private static func endsWithPlaceholder(in scalars: [Unicode.Scalar], before index: Int) -> Bool {
        placeholderTokens.contains { token in
            let start = index - token.count
            return start >= 0 && matchesPlaceholder(token, in: scalars, at: start)
        }
    }

    private static func matchingPlaceholderLength(in scalars: [Unicode.Scalar], at index: Int) -> Int? {
        for token in placeholderTokens where matchesPlaceholder(token, in: scalars, at: index) {
            return token.count
        }
        return nil
    }

    private static func isTruncatedPlaceholder(in scalars: [Unicode.Scalar], range: Range<Int>) -> Bool {
        guard range.upperBound == scalars.count,
              range.count >= 2,
              scalars[range.upperBound - 1] == ellipsisScalar else {
            return false
        }
        let prefixCount = range.count - 1
        return placeholderTokens.contains { token in
            guard prefixCount <= token.count else { return false }
            for offset in 0..<prefixCount where scalars[range.lowerBound + offset] != token[offset] {
                return false
            }
            return true
        }
    }

    private static func isTerminalEllipsisOnly(in scalars: [Unicode.Scalar], range: Range<Int>) -> Bool {
        guard range.upperBound == scalars.count,
              range.lowerBound < range.upperBound,
              scalars[range.upperBound - 1] == ellipsisScalar else {
            return false
        }
        for offset in range.lowerBound..<(range.upperBound - 1) {
            let scalar = scalars[offset]
            if scalar != "\\" && !scalar.properties.isWhitespace {
                return false
            }
        }
        return true
    }

    private struct EntropyCandidate {
        let start: Int
        let end: Int
        let isHighEntropy: Bool
        let hasDeferredKeywordSplit: Bool
        var matchedRange: Range<Int>?
    }

    private static func highEntropyNeighborRanges(in scalars: [Unicode.Scalar]) -> [Range<Int>] {
        var candidates: [EntropyCandidate] = []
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
            var trimmedDotEnd = end
            while trimmedDotEnd > index, scalars[trimmedDotEnd - 1] == "." {
                trimmedDotEnd -= 1
            }
            var paddingEnd = end
            while paddingEnd < scalars.count, scalars[paddingEnd] == "=" {
                paddingEnd += 1
            }
            let rawEnd = paddingEnd
            let candidateEnd = trimmedDotEnd == end ? paddingEnd : trimmedDotEnd
            if !precededByURLScheme, candidateEnd - index >= 32 {
                appendHighEntropyCandidates(in: scalars, start: index, end: candidateEnd, into: &candidates)
            }
            index = max(index + 1, rawEnd)
        }
        guard !candidates.isEmpty else { return [] }
        var resolved: [EntropyCandidate] = []
        resolved.reserveCapacity(candidates.count)
        var markedBefore: [Range<Int>] = []
        for var candidate in candidates {
            if let existing = candidate.matchedRange {
                resolved.append(candidate)
                markedBefore.append(existing)
                continue
            }
            guard candidate.isHighEntropy else {
                resolved.append(candidate)
                continue
            }
            if containsKeywordBefore(in: scalars, before: candidate.start, markedBefore: markedBefore)
                || containsKeywordAfter(in: scalars, after: candidate.end, markedAfterReversed: []) {
                let range = candidate.start..<candidate.end
                candidate.matchedRange = range
                resolved.append(candidate)
                markedBefore.append(range)
            } else if candidate.hasDeferredKeywordSplit {
                var fallback: [EntropyCandidate] = []
                appendHighEntropyCandidates(
                    in: scalars,
                    start: candidate.start,
                    end: candidate.end,
                    allowExternalBeforeDeferral: false,
                    into: &fallback
                )
                for var item in fallback {
                    if let existing = item.matchedRange {
                        resolved.append(item)
                        markedBefore.append(existing)
                    } else if item.isHighEntropy,
                              containsKeywordBefore(in: scalars, before: item.start, markedBefore: markedBefore)
                                  || containsKeywordAfter(in: scalars, after: item.end, markedAfterReversed: []) {
                        let range = item.start..<item.end
                        item.matchedRange = range
                        resolved.append(item)
                        markedBefore.append(range)
                    } else {
                        resolved.append(item)
                    }
                }
            } else {
                resolved.append(candidate)
            }
        }
        var markedAfterReversed: [Range<Int>] = []
        for idx in stride(from: resolved.count - 1, through: 0, by: -1) {
            if let existing = resolved[idx].matchedRange {
                markedAfterReversed.append(existing)
                continue
            }
            guard resolved[idx].isHighEntropy else { continue }
            if containsKeywordAfter(in: scalars, after: resolved[idx].end, markedAfterReversed: markedAfterReversed) {
                let range = resolved[idx].start..<resolved[idx].end
                resolved[idx].matchedRange = range
                markedAfterReversed.append(range)
            }
        }
        return resolved.compactMap(\.matchedRange)
    }

    private static func appendHighEntropyCandidates(
        in scalars: [Unicode.Scalar],
        start: Int,
        end: Int,
        allowExternalBeforeDeferral: Bool = true,
        into candidates: inout [EntropyCandidate]
    ) {
        var local: [EntropyCandidate] = []
        var cachedFirstSplitDot: Int?? = nil
        var deferredExternalSplit = false
        var currentEnd = end
        var pos = end - 1
        var tracker = EntropyTracker()
        while pos >= start {
            let scalar = scalars[pos]
            if pos < currentEnd - 32,
               scalar == ".",
               pos + 1 < currentEnd,
               scalars[pos + 1] != ".",
               tracker.isHighEntropy {
                var kwEnd = pos
                while kwEnd > start, scalars[kwEnd - 1] == "." {
                    kwEnd -= 1
                }
                if endsWithSecretKeywordOrSuffix(in: scalars, from: start, to: kwEnd) {
                    let firstDot: Int?
                    if let cached = cachedFirstSplitDot {
                        firstDot = cached
                    } else {
                        let computed = firstSecretKeywordSplitDot(in: scalars, from: start, to: kwEnd)
                        cachedFirstSplitDot = .some(computed)
                        firstDot = computed
                    }
                    let preservesShortPrefixedHead: Bool
                    if let firstDot, firstDot < kwEnd {
                        preservesShortPrefixedHead = kwEnd - (firstDot + 1) < 32
                    } else if allowExternalBeforeDeferral,
                              kwEnd - start < 32,
                              containsKeywordBefore(in: scalars, before: start, markedBefore: []) {
                        preservesShortPrefixedHead = true
                        deferredExternalSplit = true
                    } else {
                        preservesShortPrefixedHead = false
                    }
                    if !preservesShortPrefixedHead {
                        let matchedStart = pos + 1
                        local.append(
                            EntropyCandidate(
                                start: matchedStart,
                                end: currentEnd,
                                isHighEntropy: true,
                                hasDeferredKeywordSplit: false,
                                matchedRange: matchedStart..<currentEnd
                            )
                        )
                        currentEnd = kwEnd
                        pos = currentEnd - 1
                        tracker = EntropyTracker()
                        continue
                    }
                }
            }
            tracker.add(scalar)
            pos -= 1
        }
        if currentEnd - start >= 32, tracker.isHighEntropy {
            local.append(
                EntropyCandidate(
                    start: start,
                    end: currentEnd,
                    isHighEntropy: true,
                    hasDeferredKeywordSplit: deferredExternalSplit,
                    matchedRange: nil
                )
            )
        }
        candidates.append(contentsOf: local.reversed())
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

    private static func firstSecretKeywordSplitDot(in scalars: [Unicode.Scalar], from start: Int, to upper: Int) -> Int? {
        var pos = start
        while pos < upper {
            if scalars[pos] == ".", pos + 1 < upper, scalars[pos + 1] != "." {
                var kwEnd = pos
                while kwEnd > start, scalars[kwEnd - 1] == "." {
                    kwEnd -= 1
                }
                if endsWithSecretKeywordOrSuffix(in: scalars, from: start, to: kwEnd) {
                    return pos
                }
            }
            pos += 1
        }
        return nil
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

    private static func containsKeywordBefore(
        in scalars: [Unicode.Scalar],
        before start: Int,
        markedBefore: [Range<Int>]
    ) -> Bool {
        var cursor = start
        var eff = 0
        var rIdx = markedBefore.count - 1
        while eff < 32, cursor > 0 {
            while rIdx >= 0, markedBefore[rIdx].upperBound > cursor {
                rIdx -= 1
            }
            if rIdx >= 0, markedBefore[rIdx].upperBound == cursor {
                eff += redactedLength
                if eff >= 32 { break }
                cursor = markedBefore[rIdx].lowerBound
                rIdx -= 1
                continue
            }
            let floor = max(0, rIdx >= 0 ? markedBefore[rIdx].upperBound : 0, cursor - (32 - eff))
            let segmentEnd = cursor
            var hitNewline = false
            while cursor > floor {
                let prev = scalars[cursor - 1]
                if prev == "\r" || prev == "\n" {
                    hitNewline = true
                    break
                }
                cursor -= 1
                eff += 1
            }
            if containsKeyword(in: scalars, from: cursor, to: segmentEnd) {
                return true
            }
            if hitNewline { break }
        }
        return false
    }

    private static func containsKeywordAfter(
        in scalars: [Unicode.Scalar],
        after end: Int,
        markedAfterReversed: [Range<Int>]
    ) -> Bool {
        var cursor = end
        var eff = 0
        var rIdx = markedAfterReversed.count - 1
        while eff < 24, cursor < scalars.count {
            while rIdx >= 0, markedAfterReversed[rIdx].lowerBound < cursor {
                rIdx -= 1
            }
            if rIdx >= 0, markedAfterReversed[rIdx].lowerBound == cursor {
                eff += redactedLength
                if eff >= 24 { break }
                cursor = markedAfterReversed[rIdx].upperBound
                rIdx -= 1
                continue
            }
            let ceiling = min(scalars.count, rIdx >= 0 ? markedAfterReversed[rIdx].lowerBound : scalars.count, cursor + (24 - eff))
            let segmentStart = cursor
            var hitNewline = false
            while cursor < ceiling {
                let next = scalars[cursor]
                if next == "\r" || next == "\n" {
                    hitNewline = true
                    break
                }
                cursor += 1
                eff += 1
            }
            if containsKeyword(in: scalars, from: segmentStart, to: cursor) {
                return true
            }
            if hitNewline { break }
        }
        return false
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
                if end == scalars.count || (!isASCIILetter(scalars[end]) && !(scalars[end] == ellipsisScalar && end + 1 == scalars.count)) {
                    return true
                }
                if (scalars[end] == "s" || scalars[end] == "S"),
                   (end + 1 == scalars.count || (!isASCIILetter(scalars[end + 1]) && !(scalars[end + 1] == ellipsisScalar && end + 2 == scalars.count))) {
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
        var openQuotes: [QuoteDelimiter] = []
        let tracksQuotes: Bool = if case .account = pattern.run { true } else { false }
        var lastMatchEnd = -1
        var index = 0
        while index < scalars.count {
            let scalar = scalars[index]
            if tracksQuotes {
                if scalar == "\r" || scalar == "\n" {
                    openQuotes.removeAll(keepingCapacity: true)
                    index += 1
                    continue
                }
                if scalar == "\\" || scalar == "\"" || scalar == "'" {
                    index = consumeQuoteDelimiterForStack(
                        in: scalars,
                        at: index,
                        limit: scalars.count,
                        openQuotes: &openQuotes,
                        afterMaskedSpan: index == lastMatchEnd
                    )
                    continue
                }
            }
            guard pattern.mayStart(with: scalar),
                  let prefix = pattern.prefixes.first(where: { hasPrefix($0, in: scalars, at: index) }) else {
                index += 1
                continue
            }
            let runStart = index + prefix.count
            if tracksQuotes,
               let quoted = parseQuotedOrEscapedValue(
                   in: scalars,
                   at: runStart,
                   outerOpenQuotes: openQuotes,
                   maxEscapeDepth: 30
               ) {
                let trimmedStart = skipHorizontalWhitespace(in: scalars, from: quoted.start)
                let effectiveEnd = (!quoted.closed && quoted.end == scalars.count && quoted.end > quoted.start && scalars[quoted.end - 1] == ellipsisScalar)
                    ? quoted.end - 1
                    : quoted.end
                guard trimmedStart < effectiveEnd else {
                    index = runStart
                    continue
                }
                var leadingEnd = trimmedStart
                while let placeholderLength = matchingPlaceholderLength(in: scalars, at: leadingEnd),
                      leadingEnd + placeholderLength <= quoted.end {
                    leadingEnd += placeholderLength
                }
                let skipsQuoted = (leadingEnd > trimmedStart && (leadingEnd == quoted.end || isTerminalEllipsisOnly(in: scalars, range: leadingEnd..<quoted.end)))
                    || isTerminalEllipsisOnly(in: scalars, range: leadingEnd..<quoted.end)
                    || isTruncatedPlaceholder(in: scalars, range: leadingEnd..<quoted.end)
                if !skipsQuoted {
                    ranges.append(quoted.start..<quoted.end)
                    lastMatchEnd = quoted.end
                }
                advanceOpenQuotes(
                    &openQuotes,
                    in: scalars,
                    from: index,
                    to: quoted.start
                )
                index = quoted.end
                continue
            }
            var leadingEnd = runStart
            if pattern.keepsPrefix {
                while let placeholderLength = matchingPlaceholderLength(in: scalars, at: leadingEnd) {
                    leadingEnd += placeholderLength
                }
            }
            var end = leadingEnd
            var payloadCount = 0
            while end < scalars.count {
                if case .account = pattern.run {
                    if scalars[end] == "[",
                       let placeholderLength = matchingPlaceholderLength(in: scalars, at: end) {
                        end += placeholderLength
                        continue
                    }
                    if isWordContraction(in: scalars, at: end, minBefore: leadingEnd, limit: scalars.count),
                       !startsCredentialKey(in: scalars, at: end + 1) {
                        end += 1
                        payloadCount += 1
                        continue
                    }
                }
                guard pattern.run.contains(scalars[end]) else { break }
                end += 1
                payloadCount += 1
            }
            if end < scalars.count, scalars[end] == "\"" || scalars[end] == "'" {
                while end > leadingEnd, scalars[end - 1] == "\\" {
                    end -= 1
                    payloadCount -= 1
                }
            }
            if leadingEnd > runStart,
               leadingEnd == end || isTerminalEllipsisOnly(in: scalars, range: leadingEnd..<end) {
                index = end
                continue
            }
            if payloadCount >= pattern.minimumRun,
               !isTerminalEllipsisOnly(in: scalars, range: leadingEnd..<end),
               !(pattern.keepsPrefix && isTruncatedPlaceholder(in: scalars, range: leadingEnd..<end)) {
                ranges.append((pattern.keepsPrefix ? runStart : index)..<end)
                if tracksQuotes {
                    lastMatchEnd = end
                }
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
