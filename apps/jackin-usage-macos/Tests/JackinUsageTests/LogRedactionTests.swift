// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

final class LogRedactionTests: XCTestCase {
    func testRedactLogMessageJWTAndBareApiKey() {
        let msg = "token=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U key=sk-1234567890abcdef"
        XCTAssertEqual(LogRedaction.redactLogMessage(msg), "token=[REDACTED] key=[REDACTED]")
    }

    func testRedactLogMessageAccountEqAndPaths() {
        let msg = "keychain read: service=Claude Code-credentials, account=rebers path=/opt/homebrew/bin/bunx home=/Users/rebers/.claude"
        XCTAssertEqual(
            LogRedaction.redactLogMessage(msg),
            "keychain read: service=Claude Code-credentials, account=[REDACTED] path=[PATH] home=[PATH]"
        )
    }

    func testRedactLogMessageEmailAddresses() {
        let msg = "refresh failed for robin.e+work@example.co.uk (backup: ops@example.com)"
        XCTAssertEqual(LogRedaction.redactLogMessage(msg), "refresh failed for [EMAIL] (backup: [EMAIL])")
    }

    func testRedactLogMessageUnicodeAndDotlessEmailAddresses() {
        XCTAssertEqual(LogRedaction.redactLogMessage("refresh failed for müller@x.com"), "refresh failed for [EMAIL]")
        XCTAssertEqual(LogRedaction.redactLogMessage("mail user@localhost."), "mail [EMAIL].")
        XCTAssertEqual(LogRedaction.redactLogMessage("no address @ here"), "no address @ here")
    }

    func testAccountLabelsNeverReachTheLogInAnyForm() {
        AppLog.conceal(labels: ["Quinta", "Ledger  Team "])
        XCTAssertEqual(
            AppLog.redacted("refresh failed for QUINTA (quinta-prod), ledger team"),
            "refresh failed for \(AccountConcealment.mask) (\(AccountConcealment.mask)-prod), \(AccountConcealment.mask)"
        )
    }

    func testRedactLogMessageVolumesAndLibraryPaths() {
        XCTAssertEqual(
            LogRedaction.redactLogMessage("read /Volumes/Backup/robin/.claude and /Library/Keychains/login.keychain-db failed"),
            "read [PATH] and [PATH] failed"
        )
    }

    func testAHugeRepeatedTokenPrefixIsCappedAtMaxLength() {
        let message = String(repeating: "eyJ", count: 7_000)
        let redacted = LogRedaction.redactLogMessage(message)
        XCTAssertEqual(redacted.unicodeScalars.count, AccountScrubber.maxLength + 1)
        XCTAssertTrue(redacted.hasSuffix(ScrubbedText.ellipsis))
    }

    func testAJWTBuriedAfterBrokenOnesIsStillRedactedAndAShortMessageIsNotTruncated() {
        let token = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln"
        XCTAssertEqual(LogRedaction.redactLogMessage("eyJaaa.bbb eyJ.x.y eyJa..c \(token)! end"), "eyJaaa.bbb eyJ.x.y eyJa..c [REDACTED]! end")
        XCTAssertEqual(LogRedaction.redactLogMessage("a \(token) b \(token)"), "a [REDACTED] b [REDACTED]")
    }

    private func capped(_ text: String) -> String {
        String(String.UnicodeScalarView(text.unicodeScalars.prefix(AccountScrubber.maxLength))) + ScrubbedText.ellipsis
    }

    func testASecretBeyondTheCapIsRedactedBeforeTheCutAndNeverReachesTheOutput() {
        let secret = "sk-" + String(repeating: "k", count: 20)
        let message = String(repeating: " ", count: AccountScrubber.maxLength) + secret
        XCTAssertEqual(LogRedaction.redactLogMessage(message), String(repeating: " ", count: AccountScrubber.maxLength) + ScrubbedText.ellipsis)
    }

    func testATokenStraddlingTheCapIsHiddenWhole() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
        let cases: [(secret: String, masked: String)] = [
            (jwt, "[REDACTED]"),
            ("sk-" + String(repeating: "k", count: 40), "[REDACTED]"),
            ("robin.e+work@example.co.uk", "[EMAIL]"),
            ("/Users/robin/.claude/credentials.json", "[PATH]"),
            ("account=robin-work-account-name", "account=[REDACTED]"),
        ]
        for (secret, masked) in cases {
            for offset in [secret.unicodeScalars.count - 1, secret.unicodeScalars.count / 2, 3] {
                let padding = String(repeating: " ", count: AccountScrubber.maxLength - offset)
                let tail = " " + String(repeating: "x", count: 100)
                let result = LogRedaction.redactLogMessage(padding + secret + tail)
                XCTAssertEqual(result, capped(padding + masked + tail), "\(masked) at -\(offset)")
            }
        }
    }

    func testAMillionAdversarialScalarsAreCappedAtMaxLengthAndTheSecretNearTheStartIsRedacted() {
        let secret = "sk-" + String(repeating: "k", count: 20)
        let inputs = [String(repeating: "eyJa.b ", count: 150_000), String(repeating: "a@", count: 500_000)]
        for input in inputs {
            let redacted = LogRedaction.redactLogMessage("\(secret) \(input)")
            XCTAssertEqual(redacted.unicodeScalars.count, AccountScrubber.maxLength + 1)
            XCTAssertTrue(redacted.hasSuffix(ScrubbedText.ellipsis))
            XCTAssertFalse(redacted.contains("sk-"))
            XCTAssertFalse(redacted.contains(String(repeating: "k", count: 20)))
        }
    }
}
