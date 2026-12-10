// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum LogRedaction {
    static func redactLogMessage(_ message: String) -> String {
        let scalars = ScrubbedText.capped(message)
        let redacted = redactingJWTs(in: scalars)
            .replacing(/(?:sk-|pk-|api_|key_|secret_)[A-Za-z0-9_-]{12,}/, with: "[REDACTED]")
            .replacingEmailAddresses(with: "[EMAIL]")
            .replacing(/account=[^,\s]+/, with: "account=[REDACTED]")
            .replacing(/\/(?:Users|home|opt|private|var|tmp|Applications|Volumes|Library)\/[^\s"')]+/, with: "[PATH]")
        return scalars.count < message.unicodeScalars.count ? redacted + ScrubbedText.ellipsis : redacted
    }

    private static func redactingJWTs(in scalars: [Unicode.Scalar]) -> String {
        var output = String.UnicodeScalarView()
        var copied = 0
        var index = 0
        while index < scalars.count {
            guard scalars[index...].starts(with: "eyJ".unicodeScalars) else {
                index += 1
                continue
            }
            let header = tokenEnd(in: scalars, from: index + 3)
            if header > index + 3, let end = signatureEnd(in: scalars, after: header) {
                output.append(contentsOf: scalars[copied..<index])
                output.append(contentsOf: "[REDACTED]".unicodeScalars)
                copied = end
                index = end
            } else {
                index = header
            }
        }
        output.append(contentsOf: scalars[copied...])
        return String(output)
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
