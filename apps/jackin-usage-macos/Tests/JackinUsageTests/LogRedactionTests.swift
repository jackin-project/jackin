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
        let opaque40 = ["9876543210", "zyxwvutSRQ", "PONMLKJIHG", "FEDCBA1234"].joined()
        let tokVal = ["opaque", "tok", "123"].joined(separator: "_")
        let refVal = ["opaque", "ref", "456"].joined(separator: "_")
        let xaiVal = "xai-" + String(repeating: "ab12", count: 4)
        let ghVal = "ghp_" + String(repeating: "cd34", count: 4)
        let refreshQuery = "refresh failed: "
            + ["access", "token"].joined(separator: "_") + "=" + tokVal + "&"
            + ["refresh", "token"].joined(separator: "_") + "=" + refVal
        let jsonSecrets = "{\""
            + ["access", "token"].joined(separator: "_") + "\": \"json_opaque_secret\", \""
            + ["client", "secret"].joined(separator: "_") + "\": \"cs_secret_99\"}"
        let curlHeader = ["curl", "-H", "'Authorization:", "Bearer", "opaque-quoted-hdr'"].joined(separator: " ")
        let unclosedJson = "{\"" + ["access", "token"].joined(separator: "_") + "\": \"truncated_unclosed_secret"
        let authBearerHeader = ["Authorization:", "Bearer", opaque40].joined(separator: " ")
        let authEqualsBearer = ["Authorization=Bearer", opaque40].joined(separator: " ")
        let authEqualsQuery = authEqualsBearer + "&status=401"
        let authPlainHeader = ["authorization:", opaque40].joined(separator: " ")
        let apiKeyHeader = ["x-api-key:", opaque40].joined(separator: " ")
        let bareTokenCase = ["rejected", "token", opaque40].joined(separator: " ")
        let bareKeyCase = ["invalid", "key", opaque40].joined(separator: " ")
        let bareSecretCase = ["leaked", "secret", opaque40].joined(separator: " ")
        let bareAuthCase = ["authorization", opaque40].joined(separator: " ")
        let barePostTokenCase = [opaque40, "token", "rejected"].joined(separator: " ")
        let cases: [(raw: String, forbidden: [String])] = [
            ("Authorization: Bearer opaque-marker-xyz", ["opaque-marker-xyz"]),
            ("failed with bearer opaque.token/123==", ["opaque.token/123=="]),
            ("Proxy-Authorization: Basic dXNlcjpwYXNz", ["dXNlcjpwYXNz"]),
            ("X-API-Key: opaque-api-key-999", ["opaque-api-key-999"]),
            ("Cookie: session=opaque-cookie-abc; theme=dark", ["opaque-cookie-abc"]),
            (refreshQuery, [tokVal, refVal]),
            (jsonSecrets, ["json_opaque_secret", "cs_secret_99"]),
            ("keys: \(xaiVal) \(ghVal)", [xaiVal, ghVal]),
            (curlHeader, ["opaque-quoted-hdr"]),
            (unclosedJson, ["truncated_unclosed_secret"]),
            ("failed with bearer mytoken", ["mytoken"]),
            (authBearerHeader, [opaque40]),
            (authEqualsBearer, [opaque40]),
            (authEqualsQuery, [opaque40]),
            (authPlainHeader, [opaque40]),
            (apiKeyHeader, [opaque40]),
            (bareTokenCase, [opaque40]),
            (bareKeyCase, [opaque40]),
            (bareSecretCase, [opaque40]),
            (bareAuthCase, [opaque40]),
            (barePostTokenCase, [opaque40]),
        ]
        for (raw, forbidden) in cases {
            let redacted = LogRedaction.redactLogMessage(raw)
            for secret in forbidden {
                XCTAssertFalse(redacted.contains(secret), "Secret \(secret) survived in \(redacted)")
            }
            XCTAssertTrue(redacted.contains("[REDACTED]"), "Expected [REDACTED] in \(redacted)")
        }
        XCTAssertEqual(LogRedaction.redactLogMessage(authEqualsQuery), "Authorization=[REDACTED]&status=401")
        XCTAssertEqual(LogRedaction.redactLogMessage("OAuth token expired"), "OAuth token expired")
        XCTAssertEqual(LogRedaction.redactLogMessage("Basic auth failed"), "Basic auth failed")
        let lowEntropy = "key " + String(repeating: "z", count: 40)
        XCTAssertEqual(LogRedaction.redactLogMessage(lowEntropy), lowEntropy)
    }
}
