// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

final class LogRedactionTests: XCTestCase {
    private static func base64URL(_ bytes: some Sequence<UInt8>) -> String {
        Data(bytes).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    private static func makeJWT(header: String, payload: String, signature: [UInt8]) -> String {
        [Array(header.utf8), Array(payload.utf8), signature].map(base64URL).joined(separator: ".")
    }

    private static func longJWT() -> String {
        makeJWT(header: #"{"alg":"HS256","typ":"JWT"}"#, payload: #"{"sub":"1234567890"}"#, signature: Array(UInt8(1)...UInt8(32)))
    }

    private static func shortJWT() -> String {
        makeJWT(header: #"{"alg":"HS256"}"#, payload: #"{"sub":"1"}"#, signature: Array("sig".utf8))
    }

    func testRedactLogMessageJWTAndBareApiKey() {
        let msg = "token=\(Self.longJWT()) key=" + "sk-" + "1234567890abcdef"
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
        let token = Self.shortJWT()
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
        let jwt = Self.longJWT()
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

    func testRedactLogMessageStripsOpaqueBearerHeadersCredentialsAndPrefixes() {
        let cases: [(raw: String, forbidden: [String])] = [
            ("Authorization: Bearer opaque-marker-xyz", ["opaque-marker-xyz"]),
            ("failed with bearer opaque.token/123==", ["opaque.token/123=="]),
            ("Proxy-Authorization: Basic dXNlcjpwYXNz", ["dXNlcjpwYXNz"]),
            ("X-API-Key: opaque-api-key-999", ["opaque-api-key-999"]),
            ("Cookie: session=opaque-cookie-abc; theme=dark", ["opaque-cookie-abc"]),
            ("refresh failed: access_token=opaque_tok_123&refresh_token=opaque_ref_456", ["opaque_tok_123", "opaque_ref_456"]),
            ("{\"access_token\": \"json_opaque_secret\", \"client_secret\": \"cs_secret_99\"}", ["json_opaque_secret", "cs_secret_99"]),
            ("keys: xai-abcdef1234567890 ghp_abcdef1234567890", ["xai-abcdef1234567890", "ghp_abcdef1234567890"]),
            ("curl -H 'Authorization: Bearer opaque-quoted-hdr'", ["opaque-quoted-hdr"]),
            ("{\"access_token\": \"truncated_unclosed_secret", ["truncated_unclosed_secret"]),
            ("failed with bearer mytoken", ["mytoken"]),
        ]
        for (raw, forbidden) in cases {
            let redacted = LogRedaction.redactLogMessage(raw)
            for secret in forbidden {
                XCTAssertFalse(redacted.contains(secret), "Secret \(secret) survived in \(redacted)")
            }
            XCTAssertTrue(redacted.contains("[REDACTED]"), "Expected [REDACTED] in \(redacted)")
        }
        XCTAssertEqual(LogRedaction.redactLogMessage("OAuth token expired"), "OAuth token expired")
        XCTAssertEqual(LogRedaction.redactLogMessage("Basic auth failed"), "Basic auth failed")
    }
}
