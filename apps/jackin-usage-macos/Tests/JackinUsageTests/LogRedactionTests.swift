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
        let escapedQuotedCurl = ["curl", "-H", "\"Authorization:", "Bearer", "\\\"opaque-marker-xyz\\\"\""].joined(separator: " ")
        let unclosedJson = "{\"" + ["access", "token"].joined(separator: "_") + "\": \"truncated_unclosed_secret"
        let authBearerHeader = ["Authorization:", "Bearer", opaque40].joined(separator: " ")
        let authEqualsBearer = ["Authorization=Bearer", opaque40].joined(separator: " ")
        let authEqualsQuery = authEqualsBearer + "&status=401"
        let authPlainHeader = ["authorization:", opaque40].joined(separator: " ")
        let jsonArrayUnquotedAuth = "[\"" + "Authorization" + "\": " + ["Bearer", "secret-xyz-123"].joined(separator: " ") + "]"
        let quotedKeyEquals = "\"token\"=\"opaque-marker-xyz\""
        let quotedAuthScheme = "failed with bearer \"secret-xyz-123\""
        let bearerColon = ["Bearer:", opaque40].joined(separator: " ")
        let apiKeyHeader = ["x-api-key:", opaque40].joined(separator: " ")
        let compoundAuthToken = ["auth", "token"].joined(separator: "_") + "=" + opaque40
        let compoundOAuthQuery = "https://api.example.com/cb?" + ["oauth", "token"].joined(separator: "_") + "=" + opaque40
        let compoundApiKeyDash = ["api", "key"].joined(separator: "-") + "=" + opaque40
        let customApiKeyUnderscore = ["custom", "api", "key"].joined(separator: "_") + "=" + opaque40
        let customApiKeyDash = ["custom", "api", "key"].joined(separator: "-") + "=" + opaque40
        let customSessionKey = ["my", "session", "key"].joined(separator: "_") + "=" + opaque40
        let jsonQuotedCompoundToken = "{\"" + ["my", "token"].joined(separator: "_") + "\": \"opaque-secret-123\"}"
        let equalsQuotedCompoundToken = "\"" + ["my", "token"].joined(separator: "_") + "\"=\"opaque-secret-123\""
        let jsonQuotedWebhookSecret = "{\"" + ["webhook", "secret"].joined(separator: "_") + "\": \"wh_opaque_123\"}"
        let jsonQuotedDbPassword = "{\"" + ["db", "password"].joined(separator: "_") + "\": \"pw_opaque_123\"}"
        let jsonQuotedDottedToken = "{\"oauth.token\": \"opaque-secret-123\"}"
        let jsonQuotedDottedCompound = "{\"" + ["auth.my", "token"].joined(separator: "_") + "\": \"opaque-secret-123\"}"
        let jsonQuotedDottedPassword = "{\"db.password\": \"pw_opaque_123\"}"
        let escapedJsonKey = "\\\"" + ["access", "token"].joined(separator: "_") + "\\\":\\\"opaque-secret-123\\\""
        let doubleEscapedJsonValue = "\\\"" + ["access", "token"].joined(separator: "_") + "\\\":\\\"opaque\\\\\\\"secret\\\""
        let evenBackslashJson = "{\"log\":\"{\\\"" + ["access", "token"].joined(separator: "_") + "\\\":\\\"opaque_val\\\\\",\"next\":\"ok\"}"
        let fiveBackslashJson = "\\\"" + ["access", "token"].joined(separator: "_") + "\\\":\\\"opaque\\\\\\\\\\\""
        let dottedHeaderAuth = "{\"headers.authorization\": \"secret-xyz-123\"}"
        let dottedHeaderCookie = "{\"headers.cookie\": \"opaque-cookie-abc\"}"
        let dottedHeaderProxy = "{\"headers.proxy-authorization\": \"opaque-proxy-cred\"}"
        let jsonEscapedBearer = "{\"error\":\"invalid " + ["bearer", "\\\"opaque-bearer-tok\\\""].joined(separator: " ") + "\"}"
        let jsonEscapedSingleBearer = "{\"error\":\"invalid " + ["bearer", "\\'secret-xyz-123\\'"].joined(separator: " ") + "\"}"
        let jsonEscapedBasic = "{\"error\":\"invalid " + ["basic", "\\\"dXNlcjpwYXNz\\\""].joined(separator: " ") + "\"}"
        let jsonEscapedDigest = "{\"error\":\"invalid " + ["digest", "\\\"opaque-digest-resp\\\""].joined(separator: " ") + "\"}"
        let doubleEscapedBearer = "{\"log\":\"{\\\"error\\\":\\\"invalid " + ["bearer", "\\\\\\\"opaque-bearer-tok\\\\\\\""].joined(separator: " ") + "\\\"}\"}"
        let nestedJsonHeader = "{\"log\":\"{\\\"error\\\":\\\"" + ["Authorization:", "Bearer", "secret-xyz"].joined(separator: " ") + "\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        let escapedCurlHeader = "{\"cmd\":\"" + ["curl", "-H", "\\\"Authorization:", "Bearer", "secret-xyz\\\""].joined(separator: " ") + " https://example.com\"}"
        let levelTwoCurlHeader = "{\"log\":\"{\\\"cmd\\\":\\\"" + ["curl", "-H", "\\\\\\\"Authorization:", "Bearer", "secret-xyz\\\\\\\""].joined(separator: " ") + " https://example.com\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        let levelTwoNestedKV = "{\"log\":\"{\\\"nested\\\":\\\"{\\\\\\\"access" + "_token\\\\\\\":\\\\\\\"secret-xyz\\\\\\\",\\\\\\\"next\\\\\\\":\\\\\\\"ok\\\\\\\"}\\\"}\"}"
        let depthTwoWithInnerQuote = "{\"log\":\"{\\\"error\\\":\\\"invalid " + ["bearer", "\\\\\\\"abc\\\\\\\\\\\\\\\"def_secret_xyz\\\\\\\""].joined(separator: " ") + "\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        let depthTwoTruncatedLevelOne = "{\"log\":\"{\\\"error\\\":\\\"invalid " + ["bearer", "\\\\\\\"secret\\\\\\\\"].joined(separator: " ") + "\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        let evenSlashCurl = ["curl", "-H", "\\\\\"Authorization:", "Bearer", "\\\"inner\\\"", "secret\"", "next"].joined(separator: " ")
        let authEqualsSpaced = ["bearer", "=", "secret-xyz"].joined(separator: " ")
        let basicEqualsSpaced = ["basic", "=", "dXNlcjpwYXNz"].joined(separator: " ")
        let unquotedJsonUrl = "{\"log\":\"{\\\"url\\\":\\\"https://api.example.com/v1?" + ["api", "key"].joined(separator: "_") + "=secret-xyz-123\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        let unquotedEvenBackslash = "{\"url\":\"https://api.example.com/v1?" + ["api", "key"].joined(separator: "_") + "=secret\\\\\",\"next\":\"ok\"}"
        let longDottedKey = "\"" + String(repeating: "a.", count: 140) + "token\": \"secret-xyz\""
        let oddLongDottedKey = "\"" + "x." + String(repeating: "aa.", count: 85) + "token\": \"secret-xyz\""
        let longDottedAuth = "\"org." + String(repeating: "a", count: 254) + ".authorization\": \"secret-xyz\""
        let inlineQuotedAuthHeader = "{\"log\":\"prefix \\\"Authorization\\\": Bearer \\\"secret-xyz\\\"\",\"next\":\"ok\"}"
        let inlineAuthEqQuoted = "{\"log\":\"err Authorization=Bearer \\\"secret-xyz\\\"\",\"next\":\"ok\"}"
        let inlineAuthPlainClosing = "{\"log\":\"prefix \\\"Authorization\\\": Bearer secret-xyz\",\"next\":\"ok\"}"
        let nestedBackslashAuthHeader = "{\"log\":\"{\\\"nested\\\":\\\"prefix \\\\\\\"Authorization\\\\\\\": Bearer secret-xyz\\\",\\\"other\\\":1}\"}"
        let nestedDoubleSlashUrl = "{\"log\":\"{\\\"url\\\":\\\"https://api.example.com/v1?" + ["api", "key"].joined(separator: "_") + "=secret\\\\\\\\\\\"}\"}"
        let oppSingleInsideEscapedJson = "{\"log\":\"prefix \\\"Authorization\\\": Bearer 'secret-xyz'\",\"next\":\"ok\"}"
        let oppSingleAfterAuthEqJson = "{\"log\":\"err \\\"Authorization\\\"=Bearer 'secret-xyz'\",\"next\":\"ok\"}"
        let oppSingleInsideDoubleQuoted = "\"Authorization=Bearer 'secret-xyz'\""
        let oppDoubleInsideSingleQuoted = "'err \\'Authorization\\': Bearer \"secret-xyz\"'"
        let oppSingleInsideEscapedObject = "{\"log\":\"{\\\"Authorization\\\": Bearer 'secret-xyz'}\",\"next\":\"ok\"}"
        let leadingSpaceDoubleQuotedHeader = "\"Authorization\": Bearer \" secret-xyz\""
        let leadingSpaceEscapedAuthEq = "Authorization=Bearer \\\" secret-xyz\\\""
        let unclosedSingleAfterHeaderWithLaterApostrophe = "{\"cmd\":\"Authorization: Bearer 'secret\",\"next\":\"it's ok\"}"
        let unclosedSingleInsideEscapedHeader = "{\"log\":\"curl -H \\\"Authorization: Bearer 'unclosed-single-quote\",\"next\":\"ok\"}"
        let unclosedQuotedBearer = "failed with " + ["bearer", "\"truncated_secret_123"].joined(separator: " ")
        let unclosedEscapedBearer = "{\"error\":\"invalid " + ["bearer", "\\\"truncated_secret_123"].joined(separator: " ")
        let unclosedSingleBearer = "{\"error\":\"invalid " + ["bearer", "'truncated_secret\",\"next\":\"it's ok\"}"].joined(separator: " ")
        let apostropheBeforeSingleBearer = "user's log: " + ["bearer", "'real_secret'"].joined(separator: " ")
        let unclosedSingleCurlInJson = "{\"cmd\":\"" + ["curl", "-H", "'Authorization:", "Bearer", "secret\",\"next\":\"ok\"}"].joined(separator: " ")
        let unclosedSingleCurlInEscapedJson = "{\"log\":\"{\\\"cmd\\\":\\\"" + ["curl", "-H", "'Authorization:", "Bearer", "secret\\\"}\"}"].joined(separator: " ")
        let unbalancedBeforeQuotedKey = "err: \"unbalanced, \"" + ["access", "token"].joined(separator: "_") + "\":\"secret_123\", \"x-api-key\":\"key_456\""
        let unbalancedBeforeQuotedAuth = "err: \"unbalanced, \"Authorization\":\"secret_123\", \"x-api-key\":\"key_456\""
        let wordPrefixedDoubleKey = "x\"" + ["access", "token"].joined(separator: "_") + "\": \"secret_12345\""
        let wordPrefixedDoubleAuth = "x\"Authorization\": \"opaque_token_12345\""
        let wordPrefixedSingleCurl = ["curl", "-H'Authorization:", "Bearer", "secret123'", "https://example.com"].joined(separator: " ")
        let wordPrefixedDoubleCurl = ["curl", "-H\"Authorization:", "Bearer", "secret123\"", "https://example.com"].joined(separator: " ")
        let rawPrefixedHeader = "r\"" + ["Authorization:", "Bearer", "secret123\",", "next=\"ok\""].joined(separator: " ")
        let bytesPrefixedHeader = "b'" + ["Authorization:", "Bearer", "secret123',", "next='ok'"].joined(separator: " ")
        let fstringSingleBearer = "f\"invalid " + ["bearer", "'secret\","].joined(separator: " ") + " next=\"ok\""
        let punctuationLedPassword = "{\"" + "password" + "\": \".mySecret123\"}"
        let punctuationLedSecret = "{\"" + "secret" + "\": \"=mySecret123\"}"
        let punctuationLedToken = "{\"" + "token" + "\": \":mySecret123\"}"
        let punctuationLedAuth = "{\"Authorization\": \".mySecret123\"}"
        let secretXyz123 = ["secret", "xyz", "123"].joined(separator: "_")
        let unclosedInnerEscapeThenToken = "{\"log\":\"unclosed \\\"quote\",\"err\":\"ok\"} " + ["tok", "en=\"\(secretXyz123)\""].joined()
        let unclosedInnerJsonThenBearer = "{\"log\":\"{\\\"access_token\\\":\\\"truncated\",\"err\":\"ok\"} " + ["bearer", "\"\(secretXyz123)\""].joined(separator: " ")
        let unclosedLevelTwoInnerThenToken = "{\"log\":\"{\\\"cmd\\\":\\\"unclosed \\\\\\\"inner\\\",\\\"err\\\":\\\"ok\\\"} " + ["tok", "en=\\\"\(secretXyz123)\\\"\"}"].joined()
        let unclosedSingleInnerThenToken = "'unclosed \\'quote' " + ["tok", "en='\(secretXyz123)'"].joined()
        let unclosedInnerJsonThenCurl = "{\"log\":\"{\\\"access_token\\\":\\\"truncated\",\"err\":\"" + ["curl", "-H", "Authorization:", "Bearer", "secret123\",\"next\":\"ok\"}"].joined(separator: " ")
        let authEqualsDotSecret = ["Authorization=Bearer", "\".mySecret123\",", "next=ok"].joined(separator: " ")
        let quotedAuthDotSecret = "\"Authorization\": " + ["Bearer", "\".mySecret123\",", "\"next\":", "\"ok\""].joined(separator: " ")
        let quotedAuthColonSecret = "\"Authorization\": " + ["Bearer", "\":mySecret123\""].joined(separator: " ")
        let proxyBasicEqualsSecret = ["Proxy-Authorization=Basic", "\"=mySecret123\""].joined(separator: " ")
        let singleQuotedAuthEqDotSecret = "'" + ["Authorization=Bearer", "\".mySecret123\"'"].joined(separator: " ")
        let authEqualsSingleDotSecret = ["Authorization=Bearer", "'.mySecret123',", "next=ok"].joined(separator: " ")
        let longPathBeforeHighEntropy = "bearer; /Users/very_long_username/deep/nested/dir/file.txt opaqueToken1234567890abcdefghijk"
        let longEmailBeforeHighEntropy = "bearer; alice.very.long.email@example.invalid opaqueToken1234567890abcdefghijk"
        let emptyInnerDoubleHeaderThenToken = ["Authorization=Bearer", "\"\",", "tok" + "en=\"\(secretXyz123)\""].joined(separator: " ")
        let emptyInnerSingleHeaderThenToken = ["Authorization=Bearer", "'',", "tok" + "en='\(secretXyz123)'"].joined(separator: " ")
        let emptyInnerQuotedKeyThenBearer = "\"Authorization\": " + ["Bearer", "\"\",", "bearer", "\"\(secretXyz123)\""].joined(separator: " ")
        let emptyInnerEscapedThenToken = "'" + ["Authorization=Bearer", "\\\"\\\",", "tok" + "en=\\\"\(secretXyz123)\\\"'"].joined(separator: " ")
        let mismatchDepthInnerHeaderThenToken = ["Authorization=Bearer", "\\\\\\\"foo\",", "tok" + "en=\"\(secretXyz123)\""].joined(separator: " ")
        let adjacentAfterBearer = ["bearer;", "opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk"].joined(separator: " ")
        let adjacentBeforeToken = ["opaqueTokenB1234567890abcdefghijk", "opaqueTokenA1234567890abcdefghijk", "token"].joined(separator: " ")
        let adjacentAfterDotToken = ["my_token.opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk"].joined(separator: " ")
        let depthThreeEscapedInner = "{\"log\":\"{\\\"cmd\\\":\\\\\\\\\\\\\\\"Authorization: " + ["Bearer", "\\\\\\\"inner\\\\\\\"", secretXyz123, "\\\\\\\\\\\\\\\"}"].joined(separator: " ")
        let splitWithKeyPrefix = ["key", "opaqueTokenA1234567890abcdefghijk.token.opaqueTokenB1234567890abcdefghijk"].joined(separator: " ")
        let splitWithTokenSuffix = ["opaqueTokenA1234567890abcdefghijk.token.opaqueTokenB1234567890abcdefghijk", "token"].joined(separator: " ")
        let splitAfterDotTokenRun = "my_token.opaqueTokenA1234567890abcdefghijk;opaqueTokenB1234567890abcdefghijk.token.opaqueTokenC1234567890abcdefghijk"
        let bareKeyParam = "https://api.example.com/v1/models?key=" + opaque40
        let slashToken = "token/" + opaque40
        let dotToken = "token." + opaque40
        let compoundDotToken = ["my", "token"].joined(separator: "_") + "." + opaque40
        let nestedDotToken = "oauth.token." + opaque40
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
            (escapedQuotedCurl, ["opaque-marker-xyz"]),
            (unclosedJson, ["truncated_unclosed_secret"]),
            ("failed with bearer mytoken", ["mytoken"]),
            (authBearerHeader, [opaque40]),
            (authEqualsBearer, [opaque40]),
            (authEqualsQuery, [opaque40]),
            (authPlainHeader, [opaque40]),
            (jsonArrayUnquotedAuth, ["secret-xyz-123"]),
            (quotedKeyEquals, ["opaque-marker-xyz"]),
            (quotedAuthScheme, ["secret-xyz-123"]),
            (bearerColon, [opaque40]),
            (apiKeyHeader, [opaque40]),
            (compoundAuthToken, [opaque40]),
            (compoundOAuthQuery, [opaque40]),
            (compoundApiKeyDash, [opaque40]),
            (customApiKeyUnderscore, [opaque40]),
            (customApiKeyDash, [opaque40]),
            (customSessionKey, [opaque40]),
            (jsonQuotedCompoundToken, ["opaque-secret-123"]),
            (equalsQuotedCompoundToken, ["opaque-secret-123"]),
            (jsonQuotedWebhookSecret, ["wh_opaque_123"]),
            (jsonQuotedDbPassword, ["pw_opaque_123"]),
            (jsonQuotedDottedToken, ["opaque-secret-123"]),
            (jsonQuotedDottedCompound, ["opaque-secret-123"]),
            (jsonQuotedDottedPassword, ["pw_opaque_123"]),
            (escapedJsonKey, ["opaque-secret-123"]),
            (doubleEscapedJsonValue, ["opaque", "secret"]),
            (evenBackslashJson, ["opaque_val"]),
            (fiveBackslashJson, ["opaque", "\\\\"]),
            (dottedHeaderAuth, ["secret-xyz-123"]),
            (dottedHeaderCookie, ["opaque-cookie-abc"]),
            (dottedHeaderProxy, ["opaque-proxy-cred"]),
            (jsonEscapedBearer, ["opaque-bearer-tok"]),
            (jsonEscapedSingleBearer, ["secret-xyz-123"]),
            (jsonEscapedBasic, ["dXNlcjpwYXNz"]),
            (jsonEscapedDigest, ["opaque-digest-resp"]),
            (doubleEscapedBearer, ["opaque-bearer-tok"]),
            (nestedJsonHeader, ["secret-xyz"]),
            (escapedCurlHeader, ["secret-xyz"]),
            (levelTwoCurlHeader, ["secret-xyz"]),
            (levelTwoNestedKV, ["secret-xyz"]),
            (depthTwoWithInnerQuote, ["abc", "def_secret_xyz"]),
            (depthTwoTruncatedLevelOne, ["secret"]),
            (evenSlashCurl, ["inner", "secret"]),
            (authEqualsSpaced, ["secret-xyz"]),
            (basicEqualsSpaced, ["dXNlcjpwYXNz"]),
            (unquotedJsonUrl, ["secret-xyz-123"]),
            (unquotedEvenBackslash, ["secret"]),
            (longDottedKey, ["secret-xyz"]),
            (oddLongDottedKey, ["secret-xyz"]),
            (longDottedAuth, ["secret-xyz"]),
            (inlineQuotedAuthHeader, ["secret-xyz"]),
            (inlineAuthEqQuoted, ["secret-xyz"]),
            (inlineAuthPlainClosing, ["secret-xyz"]),
            (nestedBackslashAuthHeader, ["secret-xyz"]),
            (nestedDoubleSlashUrl, ["secret"]),
            (oppSingleInsideEscapedJson, ["secret-xyz"]),
            (oppSingleAfterAuthEqJson, ["secret-xyz"]),
            (oppSingleInsideDoubleQuoted, ["secret-xyz"]),
            (oppDoubleInsideSingleQuoted, ["secret-xyz"]),
            (oppSingleInsideEscapedObject, ["secret-xyz"]),
            (leadingSpaceDoubleQuotedHeader, ["secret-xyz"]),
            (leadingSpaceEscapedAuthEq, ["secret-xyz"]),
            (unclosedSingleAfterHeaderWithLaterApostrophe, ["secret"]),
            (unclosedSingleInsideEscapedHeader, ["unclosed-single-quote"]),
            (unclosedQuotedBearer, ["truncated_secret_123"]),
            (unclosedEscapedBearer, ["truncated_secret_123"]),
            (unclosedSingleBearer, ["truncated_secret"]),
            (apostropheBeforeSingleBearer, ["real_secret"]),
            (unclosedSingleCurlInJson, ["secret"]),
            (unclosedSingleCurlInEscapedJson, ["secret"]),
            (unbalancedBeforeQuotedKey, ["secret_123", "key_456"]),
            (unbalancedBeforeQuotedAuth, ["secret_123", "key_456"]),
            (wordPrefixedDoubleKey, ["secret_12345"]),
            (wordPrefixedDoubleAuth, ["opaque_token_12345"]),
            (wordPrefixedSingleCurl, ["secret123"]),
            (wordPrefixedDoubleCurl, ["secret123"]),
            (rawPrefixedHeader, ["secret123"]),
            (bytesPrefixedHeader, ["secret123"]),
            (fstringSingleBearer, ["secret"]),
            (punctuationLedPassword, [".mySecret123"]),
            (punctuationLedSecret, ["=mySecret123"]),
            (punctuationLedToken, [":mySecret123"]),
            (punctuationLedAuth, [".mySecret123"]),
            (unclosedInnerEscapeThenToken, [secretXyz123]),
            (unclosedInnerJsonThenBearer, ["truncated", secretXyz123]),
            (unclosedLevelTwoInnerThenToken, [secretXyz123]),
            (unclosedSingleInnerThenToken, [secretXyz123]),
            (unclosedInnerJsonThenCurl, ["truncated", "secret123"]),
            (authEqualsDotSecret, [".mySecret123"]),
            (quotedAuthDotSecret, [".mySecret123"]),
            (quotedAuthColonSecret, [":mySecret123"]),
            (proxyBasicEqualsSecret, ["=mySecret123"]),
            (singleQuotedAuthEqDotSecret, [".mySecret123"]),
            (authEqualsSingleDotSecret, [".mySecret123"]),
            (longPathBeforeHighEntropy, ["/Users/very_long_username", "opaqueToken1234567890abcdefghijk"]),
            (longEmailBeforeHighEntropy, ["alice.very.long.email@example.invalid", "opaqueToken1234567890abcdefghijk"]),
            (emptyInnerDoubleHeaderThenToken, [secretXyz123]),
            (emptyInnerSingleHeaderThenToken, [secretXyz123]),
            (emptyInnerQuotedKeyThenBearer, [secretXyz123]),
            (emptyInnerEscapedThenToken, [secretXyz123]),
            (mismatchDepthInnerHeaderThenToken, ["foo", secretXyz123]),
            (adjacentAfterBearer, ["opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk"]),
            (adjacentBeforeToken, ["opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk"]),
            (adjacentAfterDotToken, ["opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk"]),
            (depthThreeEscapedInner, [secretXyz123]),
            (splitWithKeyPrefix, ["opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk"]),
            (splitWithTokenSuffix, ["opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk"]),
            (splitAfterDotTokenRun, ["opaqueTokenA1234567890abcdefghijk", "opaqueTokenB1234567890abcdefghijk", "opaqueTokenC1234567890abcdefghijk"]),
            (bareKeyParam, [opaque40]),
            (slashToken, [opaque40]),
            (dotToken, [opaque40]),
            (compoundDotToken, [opaque40]),
            (nestedDotToken, [opaque40]),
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
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted, "Expected idempotency for \(redacted)")
        }
        XCTAssertEqual(LogRedaction.redactLogMessage(authEqualsQuery), "Authorization=[REDACTED]&status=401")
        XCTAssertEqual(LogRedaction.redactLogMessage(evenBackslashJson), "{\"log\":\"{\\\"access_token\\\":\\\"[REDACTED]\",\"next\":\"ok\"}")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(nestedJsonHeader),
            "{\"log\":\"{\\\"error\\\":\\\"Authorization: [REDACTED]\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(escapedCurlHeader),
            "{\"cmd\":\"curl -H \\\"Authorization: [REDACTED]\\\" https://example.com\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(depthTwoTruncatedLevelOne),
            "{\"log\":\"{\\\"error\\\":\\\"invalid bearer \\\\\\\"[REDACTED]\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unquotedJsonUrl),
            "{\"log\":\"{\\\"url\\\":\\\"https://api.example.com/v1?api_key=[REDACTED]\\\",\\\"next\\\":\\\"ok\\\"}\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unquotedEvenBackslash),
            "{\"url\":\"https://api.example.com/v1?api_key=[REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(inlineQuotedAuthHeader),
            "{\"log\":\"prefix \\\"Authorization\\\": [REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(inlineAuthEqQuoted),
            "{\"log\":\"err Authorization=[REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(inlineAuthPlainClosing),
            "{\"log\":\"prefix \\\"Authorization\\\": [REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(oppSingleInsideEscapedJson),
            "{\"log\":\"prefix \\\"Authorization\\\": [REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(oppSingleAfterAuthEqJson),
            "{\"log\":\"err \\\"Authorization\\\"=[REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(LogRedaction.redactLogMessage(oppSingleInsideDoubleQuoted), "\"Authorization=[REDACTED]\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(oppDoubleInsideSingleQuoted), "'err \\'Authorization\\': [REDACTED]'")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(oppSingleInsideEscapedObject),
            "{\"log\":\"{\\\"Authorization\\\": [REDACTED]}\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(LogRedaction.redactLogMessage(leadingSpaceDoubleQuotedHeader), "\"Authorization\": [REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(leadingSpaceEscapedAuthEq), "Authorization=[REDACTED]")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedSingleAfterHeaderWithLaterApostrophe),
            "{\"cmd\":\"Authorization: [REDACTED]\",\"next\":\"it's ok\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedSingleInsideEscapedHeader),
            "{\"log\":\"curl -H \\\"Authorization: [REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(LogRedaction.redactLogMessage(unclosedQuotedBearer), "failed with bearer \"[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(unclosedEscapedBearer), "{\"error\":\"invalid bearer \\\"[REDACTED]")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedSingleBearer),
            "{\"error\":\"invalid bearer '[REDACTED]\",\"next\":\"it's ok\"}"
        )
        XCTAssertEqual(LogRedaction.redactLogMessage(apostropheBeforeSingleBearer), "user's log: bearer '[REDACTED]'")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedSingleCurlInJson),
            "{\"cmd\":\"curl -H 'Authorization: [REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedSingleCurlInEscapedJson),
            "{\"log\":\"{\\\"cmd\\\":\\\"curl -H 'Authorization: [REDACTED]\\\"}\"}"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unbalancedBeforeQuotedKey),
            "err: \"unbalanced, \"access_token\":\"[REDACTED]\", \"x-api-key\":\"[REDACTED]\""
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unbalancedBeforeQuotedAuth),
            "err: \"unbalanced, \"Authorization\":\"[REDACTED]\", \"x-api-key\":\"[REDACTED]\""
        )
        XCTAssertEqual(LogRedaction.redactLogMessage(wordPrefixedDoubleKey), "x\"access_token\": \"[REDACTED]\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(wordPrefixedDoubleAuth), "x\"Authorization\": \"[REDACTED]\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(wordPrefixedSingleCurl), "curl -H'Authorization: [REDACTED]' https://example.com")
        XCTAssertEqual(LogRedaction.redactLogMessage(wordPrefixedDoubleCurl), "curl -H\"Authorization: [REDACTED]\" https://example.com")
        XCTAssertEqual(LogRedaction.redactLogMessage(rawPrefixedHeader), "r\"Authorization: [REDACTED]\", next=\"ok\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(bytesPrefixedHeader), "b'Authorization: [REDACTED]', next='ok'")
        XCTAssertEqual(LogRedaction.redactLogMessage(fstringSingleBearer), "f\"invalid bearer '[REDACTED]\", next=\"ok\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(punctuationLedPassword), "{\"password\": \"[REDACTED]\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage(punctuationLedSecret), "{\"secret\": \"[REDACTED]\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage(punctuationLedToken), "{\"token\": \"[REDACTED]\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage(punctuationLedAuth), "{\"Authorization\": \"[REDACTED]\"}")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedInnerEscapeThenToken),
            "{\"log\":\"unclosed \\\"quote\",\"err\":\"ok\"} token=\"[REDACTED]\""
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedInnerJsonThenBearer),
            "{\"log\":\"{\\\"access_token\\\":\\\"[REDACTED]\",\"err\":\"ok\"} bearer \"[REDACTED]\""
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedLevelTwoInnerThenToken),
            "{\"log\":\"{\\\"cmd\\\":\\\"unclosed \\\\\\\"inner\\\",\\\"err\\\":\\\"ok\\\"} token=\\\"[REDACTED]\\\"\"}"
        )
        XCTAssertEqual(LogRedaction.redactLogMessage(unclosedSingleInnerThenToken), "'unclosed \\'quote' token='[REDACTED]'")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(unclosedInnerJsonThenCurl),
            "{\"log\":\"{\\\"access_token\\\":\\\"[REDACTED]\",\"err\":\"curl -H Authorization: [REDACTED]\",\"next\":\"ok\"}"
        )
        XCTAssertEqual(LogRedaction.redactLogMessage(authEqualsDotSecret), "Authorization=[REDACTED], next=ok")
        XCTAssertEqual(LogRedaction.redactLogMessage(quotedAuthDotSecret), "\"Authorization\": [REDACTED], \"next\": \"ok\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(quotedAuthColonSecret), "\"Authorization\": [REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(proxyBasicEqualsSecret), "Proxy-Authorization=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(singleQuotedAuthEqDotSecret), "'Authorization=[REDACTED]'")
        XCTAssertEqual(LogRedaction.redactLogMessage(authEqualsSingleDotSecret), "Authorization=[REDACTED], next=ok")
        XCTAssertEqual(LogRedaction.redactLogMessage(longPathBeforeHighEntropy), "bearer; [PATH] [REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(longEmailBeforeHighEntropy), "bearer; [EMAIL] [REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(emptyInnerDoubleHeaderThenToken), "Authorization=[REDACTED] \"\", token=\"[REDACTED]\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(emptyInnerSingleHeaderThenToken), "Authorization=[REDACTED] '', token='[REDACTED]'")
        XCTAssertEqual(LogRedaction.redactLogMessage(emptyInnerQuotedKeyThenBearer), "\"Authorization\": [REDACTED] \"\", bearer \"[REDACTED]\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(emptyInnerEscapedThenToken), "'Authorization=[REDACTED] \\\"\\\", token=\\\"[REDACTED]\\\"'")
        XCTAssertEqual(LogRedaction.redactLogMessage(mismatchDepthInnerHeaderThenToken), "Authorization=[REDACTED], token=\"[REDACTED]\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(adjacentAfterBearer), "bearer; [REDACTED] [REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(adjacentBeforeToken), "[REDACTED] [REDACTED] token")
        XCTAssertEqual(LogRedaction.redactLogMessage(adjacentAfterDotToken), "my_token.[REDACTED] [REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(splitWithKeyPrefix), "key [REDACTED].[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(splitWithTokenSuffix), "[REDACTED].[REDACTED] token")
        XCTAssertEqual(LogRedaction.redactLogMessage(splitAfterDotTokenRun), "my_token.[REDACTED];[REDACTED].[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("key authorization1234567890my_token.[REDACTED]"), "key authorization1234567890my_token.[REDACTED]")
        let pathEndingInEscapedQuote = "\"/Users/alice/foo\\\" " + ["tok", "en=\\\"\(secretXyz123)\\\""].joined()
        let pathEscapedFirst = LogRedaction.redactLogMessage(pathEndingInEscapedQuote)
        XCTAssertEqual(pathEscapedFirst, "\"[PATH]\\\" token=\\\"[REDACTED]\\\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(pathEscapedFirst), pathEscapedFirst)
        let truncBearerProse = LogRedaction.boundedSummary(String(repeating: "a", count: 245) + " bearer token")
        XCTAssertEqual(LogRedaction.boundedSummary(truncBearerProse), truncBearerProse)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncBearerProse), truncBearerProse)
        let truncEmptyQuoted = LogRedaction.boundedSummary(String(repeating: "a", count: 244) + " \"token\": \" \"")
        XCTAssertEqual(LogRedaction.boundedSummary(truncEmptyQuoted), truncEmptyQuoted)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncEmptyQuoted), truncEmptyQuoted)
        let truncKeywordPrefix = LogRedaction.boundedSummary(";:fooopaqueTokenA1234567890abcdefghijk.\"BearerokBasicDigestsecretBearermy_token", maxScalars: 46)
        XCTAssertEqual(LogRedaction.boundedSummary(truncKeywordPrefix, maxScalars: 46), truncKeywordPrefix)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncKeywordPrefix), truncKeywordPrefix)
        let truncLongBearerProse = LogRedaction.redactLogMessage(String(repeating: "a", count: 16_375) + " bearer token")
        XCTAssertEqual(LogRedaction.redactLogMessage(truncLongBearerProse), truncLongBearerProse)
        let truncMidRedacted = LogRedaction.boundedSummary(String(repeating: "a", count: 245) + " \"token\": \"secret_xyz\"", maxScalars: 256)
        XCTAssertEqual(LogRedaction.boundedSummary(truncMidRedacted, maxScalars: 256), truncMidRedacted)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncMidRedacted), truncMidRedacted)
        let truncFullRedactedSummary = LogRedaction.boundedSummary(String(repeating: "a", count: 235) + " \"token\": \"secret_xyz\"", maxScalars: 256)
        XCTAssertEqual(LogRedaction.boundedSummary(truncFullRedactedSummary, maxScalars: 256), truncFullRedactedSummary)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncFullRedactedSummary), truncFullRedactedSummary)
        let truncFullRedactedMsg = LogRedaction.redactLogMessage(String(repeating: "a", count: 16_363) + " \"token\": \"secret_xyz\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(truncFullRedactedMsg), truncFullRedactedMsg)
        let truncDelimiterSamples: [String] = [
            String(repeating: "a", count: 248) + " /Users/ extra",
            String(repeating: "a", count: 245) + " \"token\": \\\"secret_xyz\\\"",
            String(repeating: "a", count: 247) + " " + ["bearer", "\\\"secret_xyz\\\""].joined(separator: " "),
            String(repeating: "a", count: 239) + " " + ["Authorization:", "\\\"secret_xyz\\\""].joined(separator: " "),
            String(repeating: "a", count: 249) + " " + ["tok", "en=secret_xyz"].joined(),
            String(repeating: "a", count: 247) + " \"token\": \"secret_xyz\"",
            String(repeating: "a", count: 246) + " \"token\": \"secret_xyz\"",
            String(repeating: "a", count: 248) + " " + ["bearer:", "secret_xyz"].joined(separator: " "),
            String(repeating: "a", count: 248) + " " + ["bearer", "secret_xyz"].joined(separator: " "),
            String(repeating: "a", count: 241) + " " + ["Authorization:", "secret_xyz"].joined(separator: " "),
            String(repeating: "a", count: 240) + " " + ["Authorization:", "secret_xyz"].joined(separator: " "),
            String(repeating: "a", count: 247) + " account=secret_name",
        ]
        for raw in truncDelimiterSamples {
            let summary = LogRedaction.boundedSummary(raw, maxScalars: 256)
            XCTAssertEqual(LogRedaction.boundedSummary(summary, maxScalars: 256), summary, "Expected boundedSummary idempotency for \(summary)")
            XCTAssertEqual(LogRedaction.redactLogMessage(summary), summary, "Expected redactLogMessage idempotency for \(summary)")
        }
        let accountEscapedQuote = "\"account=alice\\\" " + ["tok", "en=\\\"\(secretXyz123)\\\""].joined() + "\""
        let accountEscapedFirst = LogRedaction.redactLogMessage(accountEscapedQuote)
        XCTAssertEqual(accountEscapedFirst, "\"account=[REDACTED]\\\" token=\\\"[REDACTED]\\\"\"")
        XCTAssertEqual(LogRedaction.redactLogMessage(accountEscapedFirst), accountEscapedFirst)
        XCTAssertEqual(LogRedaction.boundedSummary(accountEscapedQuote), accountEscapedFirst)
        for padding in 237...247 {
            let sample = String(repeating: "a", count: padding) + " account=secret_name"
            let summary = LogRedaction.boundedSummary(sample, maxScalars: 256)
            XCTAssertEqual(LogRedaction.boundedSummary(summary, maxScalars: 256), summary, "Expected account= summary idempotency at \(padding)")
            XCTAssertEqual(LogRedaction.redactLogMessage(summary), summary, "Expected account= log idempotency at \(padding)")
        }
        XCTAssertEqual(LogRedaction.boundedSummary("account=[EMAIL]\u{2026}", maxScalars: 10), "account=[E\u{2026}")
        XCTAssertEqual(LogRedaction.boundedSummary(LogRedaction.boundedSummary("account=[EMAIL]\u{2026}", maxScalars: 10), maxScalars: 10), "account=[E\u{2026}")
        XCTAssertEqual(LogRedaction.redactLogMessage("account=[REDA\u{2026}"), "account=[REDA\u{2026}")
        let emailThenToken = "err 'alice@x.com " + ["tok", "en='secret123'"].joined()
        let emailThenTokenRedacted = LogRedaction.redactLogMessage(emailThenToken)
        XCTAssertFalse(emailThenTokenRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(emailThenTokenRedacted), emailThenTokenRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(emailThenToken), emailThenTokenRedacted)
        let emailThenBearer = "err 'alice@x.com " + ["bearer", "'secret123'"].joined(separator: " ")
        let emailThenBearerRedacted = LogRedaction.redactLogMessage(emailThenBearer)
        XCTAssertFalse(emailThenBearerRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(emailThenBearerRedacted), emailThenBearerRedacted)
        let emailThenHeader = "err 'alice@x.com " + ["Authorization:", "'secret123'"].joined(separator: " ")
        let emailThenHeaderRedacted = LogRedaction.redactLogMessage(emailThenHeader)
        XCTAssertFalse(emailThenHeaderRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(emailThenHeaderRedacted), emailThenHeaderRedacted)
        let emailThenBearerSchemeHeader = "err 'alice@x.com " + ["Authorization:", "Bearer", "'secret123'"].joined(separator: " ")
        let emailThenBearerSchemeRedacted = LogRedaction.redactLogMessage(emailThenBearerSchemeHeader)
        XCTAssertFalse(emailThenBearerSchemeRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(emailThenBearerSchemeRedacted), emailThenBearerSchemeRedacted)
        let unclosedAuthBearer = ["Authorization:", "Bearer", "'secret123"].joined(separator: " ")
        let unclosedAuthEqBearer = ["Authorization=Bearer", "'secret123"].joined(separator: " ")
        let unclosedJsonAuthBearer = ["Authorization:", "Bearer", "'secret123\",\"next\":\"ok\"}"].joined(separator: " ")
        let unclosedEscapedBearerHeader = ["Authorization:", "Bearer", "\\\"secret123\""].joined(separator: " ")
        let unclosedSamples: [String] = [
            "err 'alice@x.com " + unclosedAuthBearer,
            "err 'alice@x.com " + unclosedAuthEqBearer,
            "{\"cmd\":\"err 'alice@x.com " + unclosedJsonAuthBearer,
            "err 'alice@x.com Cookie: session='secret123",
            "\"/Users/alice/foo\\\" " + unclosedEscapedBearerHeader,
        ]
        for unclosedSample in unclosedSamples {
            let redacted = LogRedaction.redactLogMessage(unclosedSample)
            XCTAssertFalse(redacted.contains("secret123"), "Expected unclosed secret123 redacted in \(redacted)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
        }
        let reopenedDotSecret = ["tok", "en='.mySecret123'"].joined()
        let reopenedSpaceSecret = ["tok", "en=' secret123'"].joined()
        let reopenedAuthDotSecret = ["Authorization:", "'.mySecret123'"].joined(separator: " ")
        let reopenedAuthBearerDotSecret = ["Authorization:", "Bearer", "'.mySecret123'"].joined(separator: " ")
        let reopenedEscapedDotSecret = ["tok", "en=\\\".secret123\\\"\""].joined()
        let reopenedEscapedSpaceSecret = ["tok", "en=\\\" secret123\\\"\""].joined()
        let reopenedSecretSamples: [String] = [
            "err 'alice@x.com " + reopenedDotSecret,
            "err 'alice@x.com " + reopenedSpaceSecret,
            "err 'alice@x.com " + reopenedAuthDotSecret,
            "err 'alice@x.com " + reopenedAuthBearerDotSecret,
            "\"/Users/alice/foo\\\" " + reopenedEscapedDotSecret,
            "\"/Users/alice/foo\\\" " + reopenedEscapedSpaceSecret,
        ]
        for reopenedSecretSample in reopenedSecretSamples {
            let r1 = LogRedaction.redactLogMessage(reopenedSecretSample)
            XCTAssertFalse(r1.contains("mySecret123"))
            XCTAssertFalse(r1.contains("secret123"))
            XCTAssertEqual(LogRedaction.redactLogMessage(r1), r1)
            XCTAssertEqual(LogRedaction.boundedSummary(reopenedSecretSample), r1)
        }
        XCTAssertEqual(LogRedaction.redactLogMessage("\"invalid bearer \"+x"), "\"invalid bearer \"+x")
        let paddedTokenTrunc = LogRedaction.boundedSummary(String(repeating: "a", count: 237) + " \"token\": \" [REDACTED]\"", maxScalars: 256)
        XCTAssertEqual(LogRedaction.boundedSummary(paddedTokenTrunc, maxScalars: 256), paddedTokenTrunc)
        XCTAssertEqual(LogRedaction.redactLogMessage(paddedTokenTrunc), paddedTokenTrunc)
        let paddedBearerTrunc = LogRedaction.boundedSummary(String(repeating: "a", count: 240) + " " + ["bearer", "\" [EMAIL]\""].joined(separator: " "), maxScalars: 256)
        XCTAssertEqual(LogRedaction.boundedSummary(paddedBearerTrunc, maxScalars: 256), paddedBearerTrunc)
        XCTAssertEqual(LogRedaction.redactLogMessage(paddedBearerTrunc), paddedBearerTrunc)
        XCTAssertEqual(LogRedaction.redactLogMessage("token=\" [REDACTE\u{2026}"), "token=\" [REDACTE\u{2026}")
        XCTAssertEqual(LogRedaction.redactLogMessage("account=user:alice@x.com"), "account=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("account=foo[PATH]"), "account=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("account=foo[EMAIL]"), "account=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("account=foo[REDACTED]"), "account=[REDACTED]")
        for apiPathSample in [
            "api_123456/Users/alice",
            "sk-123456/Users/alice",
            "secret_123456/Users/alice",
            "key_123456/Users/alice",
        ] {
            let redacted = LogRedaction.redactLogMessage(apiPathSample)
            XCTAssertTrue(redacted.hasSuffix("[PATH]"), "Expected [PATH] preserved in \(redacted)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(apiPathSample), redacted)
        }
        XCTAssertEqual(LogRedaction.redactLogMessage("account=[EMAIL]secret"), "account=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("account=[PATH]/secret"), "account=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("account=[REDACTED]secret"), "account=[REDACTED]")
        let truncBearerBackslashJson = LogRedaction.boundedSummary("{\"msg\":\"" + ["bearer", "token\\\"}\"}"].joined(separator: " "), maxScalars: 21)
        XCTAssertEqual(LogRedaction.boundedSummary(truncBearerBackslashJson, maxScalars: 21), truncBearerBackslashJson)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncBearerBackslashJson), truncBearerBackslashJson)
        let truncBearerBackslashPlain = LogRedaction.boundedSummary(["bearer", "token\\\"ok"].joined(separator: " "), maxScalars: 13)
        XCTAssertEqual(LogRedaction.boundedSummary(truncBearerBackslashPlain, maxScalars: 13), truncBearerBackslashPlain)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncBearerBackslashPlain), truncBearerBackslashPlain)
        let emailThenSemicolonSecret = "err 'alice@x.com " + ["tok", "en=';secret123"].joined()
        let emailThenSemicolonRedacted = LogRedaction.redactLogMessage(emailThenSemicolonSecret)
        XCTAssertEqual(emailThenSemicolonRedacted, "err '[EMAIL] token=';secret123")
        XCTAssertEqual(LogRedaction.redactLogMessage(emailThenSemicolonRedacted), emailThenSemicolonRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(emailThenSemicolonSecret), emailThenSemicolonRedacted)
        let emailThenSemicolonColon = "err 'alice@x.com " + ["Authorization=';:"].joined()
        let emailThenColonRedacted = LogRedaction.redactLogMessage(emailThenSemicolonColon)
        XCTAssertEqual(emailThenColonRedacted, "err '[EMAIL] Authorization=';:")
        XCTAssertEqual(LogRedaction.redactLogMessage(emailThenColonRedacted), emailThenColonRedacted)
        let dotQuoteEmail = "err a.'b@x.com " + ["tok", "en=';secret123"].joined()
        let dotQuoteEmailRedacted = LogRedaction.redactLogMessage(dotQuoteEmail)
        XCTAssertEqual(dotQuoteEmailRedacted, "err [EMAIL] token='[REDACTED]")
        XCTAssertFalse(dotQuoteEmailRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(dotQuoteEmailRedacted), dotQuoteEmailRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(dotQuoteEmail), dotQuoteEmailRedacted)
        let plusQuoteEmail = "err user+'tag@x.com " + ["tok", "en=';secret123"].joined()
        let plusQuoteEmailRedacted = LogRedaction.redactLogMessage(plusQuoteEmail)
        XCTAssertEqual(plusQuoteEmailRedacted, "err [EMAIL] token='[REDACTED]")
        XCTAssertFalse(plusQuoteEmailRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(plusQuoteEmailRedacted), plusQuoteEmailRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(plusQuoteEmail), plusQuoteEmailRedacted)
        let obrienQuotedEmail = "err 'o'brien@x.com 'hello " + ["tok", "en=';secret123"].joined()
        let obrienQuotedRedacted = LogRedaction.redactLogMessage(obrienQuotedEmail)
        XCTAssertEqual(obrienQuotedRedacted, "err '[EMAIL] 'hello token='[REDACTED]")
        XCTAssertFalse(obrienQuotedRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(obrienQuotedRedacted), obrienQuotedRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(obrienQuotedEmail), obrienQuotedRedacted)
        let mixedRedactedEmailApi = "[REDACTED]a.'b@x.com[" + "api_" + "1234567890abcdef\"token\": '- "
        let mixedRedactedOnce = LogRedaction.redactLogMessage(mixedRedactedEmailApi)
        XCTAssertEqual(LogRedaction.redactLogMessage(mixedRedactedOnce), mixedRedactedOnce)
        let mixedSummaryOnce = LogRedaction.boundedSummary(mixedRedactedEmailApi)
        XCTAssertEqual(mixedSummaryOnce, "[REDACTED][EMAIL][[REDACTED]\"token\": '[REDACTED]")
        XCTAssertFalse(mixedSummaryOnce.contains("-"))
        XCTAssertEqual(LogRedaction.boundedSummary(mixedSummaryOnce), mixedSummaryOnce)
        XCTAssertEqual(LogRedaction.redactLogMessage(mixedSummaryOnce), mixedSummaryOnce)
        let tokenSemicolon = ["tok", "en=';secret123"].joined()
        let jwtSample = ["eyJabc", "def", "ghi"].joined(separator: ".")
        let skUnderscorePrefix = ["sk-", "1234567890ab_"].joined()
        let bearerOpaqueEq = ["bearer;", "opaqueToken1234567890abcdefghijk=='bar", tokenSemicolon].joined(separator: " ")
        let skUserEmailPrefix = ["sk-", "1234567890abcdefuser"].joined()
        let tokenSecretEq = ["tok", "en=secret123"].joined()
        let placeholderAdjacentQuotes: [String] = [
            "err 'alice@x.com'foo " + tokenSemicolon,
            "err '/Users/alice/foo'bar " + tokenSemicolon,
            "err 'foo'" + jwtSample + " " + tokenSemicolon,
            "err alice@x.com'foo 'bar " + tokenSemicolon,
            "err 'foo'/Users/alice 'bar " + tokenSemicolon,
            "err 'foo'.bar@x.com 'baz " + tokenSemicolon,
            "err 'foo'+tag@x.com 'baz " + tokenSemicolon,
            "err /Users/alice/'bar " + tokenSemicolon,
            "err " + skUnderscorePrefix + "'bar " + tokenSemicolon,
            bearerOpaqueEq,
            "/Users/alice" + tokenSemicolon + "," + tokenSemicolon + "=,",
            tokenSecretEq + skUserEmailPrefix + "+'tag@x.com:" + tokenSemicolon + "=",
            "/Users/alice/\\' " + tokenSemicolon + jwtSample + "\\'",
            "bar" + skUnderscorePrefix + "\\\\\\':" + tokenSemicolon + ":",
        ]
        for placeholderAdjacentQuote in placeholderAdjacentQuotes {
            let pass1 = LogRedaction.redactLogMessage(placeholderAdjacentQuote)
            XCTAssertEqual(LogRedaction.redactLogMessage(pass1), pass1, "Expected placeholder-adjacent idempotency for \(placeholderAdjacentQuote)")
            XCTAssertEqual(LogRedaction.boundedSummary(placeholderAdjacentQuote), pass1)
        }
        XCTAssertEqual(LogRedaction.redactLogMessage("john\u{FF20}example.com"), "[EMAIL]")
        XCTAssertEqual(LogRedaction.redactLogMessage("john\u{FE6B}example.com"), "[EMAIL]")
        XCTAssertEqual(
            LogRedaction.redactLogMessage("\u{FF4A}\u{FF4F}\u{FF48}\u{FF4E}\u{FF20}\u{FF45}\u{FF58}\u{FF41}\u{FF4D}\u{FF50}\u{FF4C}\u{FF45}\u{FF0E}\u{FF43}\u{FF4F}\u{FF4D}"),
            "[EMAIL]"
        )
        XCTAssertEqual(LogRedaction.redactLogMessage("o'brien\u{FF20}x.com"), "[EMAIL]")
        XCTAssertEqual(LogRedaction.redactLogMessage("o\u{200B}'brien@x.com"), "[EMAIL]")
        XCTAssertEqual(LogRedaction.redactLogMessage("o\u{0301}'brien@x.com"), "[EMAIL]")
        XCTAssertEqual(LogRedaction.redactLogMessage("john+'tag@example.com"), "[EMAIL]")
        let fullwidthQuoteEmail = "err a.\u{FF07}b@x.com " + tokenSemicolon
        let fullwidthQuoteRedacted = LogRedaction.redactLogMessage(fullwidthQuoteEmail)
        XCTAssertEqual(fullwidthQuoteRedacted, "err [EMAIL] token='[REDACTED]")
        XCTAssertFalse(fullwidthQuoteRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(fullwidthQuoteRedacted), fullwidthQuoteRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(fullwidthQuoteEmail), fullwidthQuoteRedacted)
        let invisibleContractionEmail = "err 'o\u{200B}'brien@x.com 'hello " + ["tok", "en=';secret123"].joined()
        let invisibleContractionRedacted = LogRedaction.redactLogMessage(invisibleContractionEmail)
        XCTAssertEqual(invisibleContractionRedacted, "err '[EMAIL] 'hello token='[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(invisibleContractionRedacted), invisibleContractionRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(invisibleContractionEmail), invisibleContractionRedacted)
        XCTAssertEqual(LogRedaction.redactLogMessage("err 'alice@x.com'bob@y.com"), "err '[EMAIL]'[EMAIL]")
        XCTAssertEqual(LogRedaction.redactLogMessage("err a@x.com'b@y.com"), "err [EMAIL]'[EMAIL]")
        let consecutiveQuotedEmails = "err 'prefix 'alice@x.com'bob@y.com " + tokenSemicolon
        let consecutiveQuotedRedacted = LogRedaction.redactLogMessage(consecutiveQuotedEmails)
        XCTAssertEqual(consecutiveQuotedRedacted, "err 'prefix '[EMAIL]'[EMAIL] token='[REDACTED]")
        XCTAssertFalse(consecutiveQuotedRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(consecutiveQuotedRedacted), consecutiveQuotedRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(consecutiveQuotedEmails), consecutiveQuotedRedacted)
        XCTAssertEqual(LogRedaction.redactLogMessage("basic o\u{200B}'brien\u{FF20}x.com:"), "basic [REDACTED]")
        XCTAssertEqual(
            LogRedaction.redactLogMessage(["digest", "o'brien@x.com_opaqueToken1234567890abcdefghijk=="].joined(separator: " ")),
            "digest [REDACTED]"
        )
        let consecutiveOddQuotedEmails = "err 'alice@x.com'bob@y.com " + tokenSemicolon
        let consecutiveOddRedacted = LogRedaction.redactLogMessage(consecutiveOddQuotedEmails)
        XCTAssertEqual(consecutiveOddRedacted, "err '[EMAIL]'[EMAIL] token='[REDACTED]")
        XCTAssertFalse(consecutiveOddRedacted.contains("secret123"))
        XCTAssertEqual(LogRedaction.redactLogMessage(consecutiveOddRedacted), consecutiveOddRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(consecutiveOddQuotedEmails), consecutiveOddRedacted)
        let truncRedactedEmail = LogRedaction.boundedSummary("account=[REDACTED][EMAIL]", maxScalars: 22)
        XCTAssertEqual(truncRedactedEmail, "account=[REDACTED][EMA\u{2026}")
        XCTAssertEqual(LogRedaction.boundedSummary(truncRedactedEmail, maxScalars: 22), truncRedactedEmail)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncRedactedEmail), truncRedactedEmail)
        let truncEmailPath = LogRedaction.boundedSummary("account=[EMAIL][PATH]", maxScalars: 18)
        XCTAssertEqual(truncEmailPath, "account=[EMAIL][PA\u{2026}")
        XCTAssertEqual(LogRedaction.boundedSummary(truncEmailPath, maxScalars: 18), truncEmailPath)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncEmailPath), truncEmailPath)
        XCTAssertEqual(LogRedaction.redactLogMessage("account=[EMAIL][REDACTED]secret"), "account=[REDACTED]")
        let truncJwtObrienAccount = LogRedaction.boundedSummary("account=" + "eyJabc" + ".def.ghi{o'brien@x.com", maxScalars: 22)
        XCTAssertEqual(LogRedaction.boundedSummary(truncJwtObrienAccount, maxScalars: 22), truncJwtObrienAccount)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncJwtObrienAccount), truncJwtObrienAccount)
        let quotedAccountCases: [(String, String)] = [
            ("account=\"rebers\"", "account=\"[REDACTED]\""),
            ("account='rebers'", "account='[REDACTED]'"),
            ("account=\\\"rebers\\\"", "account=\\\"[REDACTED]\\\""),
            ("{\"msg\":\"account='rebers\",\"next\":\"ok\"}", "{\"msg\":\"account='[REDACTED]\",\"next\":\"ok\"}"),
            ("account=\"\"", "account=\"\""),
            ("account=\"[EMAIL]\"", "account=\"[EMAIL]\""),
            ("account=\"[EMAIL][REDACTED]secret\"", "account=\"[REDACTED]\""),
        ]
        for (raw, expected) in quotedAccountCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected quoted account result for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let truncQuotedMultiAccount = LogRedaction.boundedSummary("account=\"[REDACTED][EMAIL]\"", maxScalars: 23)
        XCTAssertEqual(LogRedaction.boundedSummary(truncQuotedMultiAccount, maxScalars: 23), truncQuotedMultiAccount)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncQuotedMultiAccount), truncQuotedMultiAccount)
        let emptyQuotedSubvalueCookie = ["Cookie: preference=\"\";", ["sid", "private-session-value"].joined(separator: "=")].joined(separator: " ")
        let emptyQuotedSubvalueDigest = ["Authorization: Digest realm=\"\",", "nonce=\"abc\",", ["res", "ponse=\"secret\""].joined()].joined(separator: " ")
        let proseApostropheQuoted = "can't authenticate " + ["pass", "word=\"abc'def\""].joined()
        let proseApostropheBang = "can't login: " + ["pass", "word='!abc123'"].joined()
        let quotedProseApostrophe = "'I can't login' " + ["pass", "word='!abc123'"].joined()
        let codexRegressionPairs: [(String, String)] = [
            ("account=O'Brien", "account=[REDACTED]"),
            ("'account=O'Brien'", "'account=[REDACTED]'"),
            (emptyQuotedSubvalueCookie, "Cookie: [REDACTED]"),
            (emptyQuotedSubvalueDigest, "Authorization: [REDACTED]"),
            (proseApostropheQuoted, "can't authenticate password=\"[REDACTED]\""),
            (proseApostropheBang, "can't login: password='[REDACTED]'"),
            (quotedProseApostrophe, "'I can't login' password='[REDACTED]'"),
        ]
        for (raw, expected) in codexRegressionPairs {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected redaction for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let multilineAuthEmail = ["Authorization:\nalice@x.com", "secret_xyz"].joined(separator: " ")
        let multilineAuthPath = ["Authorization:\n/Users/alice/foo", "secret_xyz"].joined(separator: " ")
        let multilineAuthQuotedEmail = ["Authorization:\n\"alice@x.com\"", "secret_xyz"].joined(separator: " ")
        let multilineAuthJwt = ["Authorization:\n" + jwtSample, "secret_xyz"].joined(separator: " ")
        let multilineTokenQuoted = [["tok", "en=\"\nalice@x.com"].joined(), "secret_xyz\""].joined(separator: " ")
        let multilineBearerQuoted = ["bearer\n\"alice@x.com", "secret_xyz\""].joined(separator: " ")
        let multilinePrefixPlaceholderCases: [(String, String)] = [
            (multilineAuthEmail, "Authorization: [REDACTED]"),
            (multilineAuthPath, "Authorization: [REDACTED]"),
            (multilineAuthQuotedEmail, "Authorization: [REDACTED]"),
            (multilineAuthJwt, "Authorization: [REDACTED]"),
            (multilineTokenQuoted, "token=\"[REDACTED]\""),
            (multilineBearerQuoted, "bearer \"[REDACTED]\""),
        ]
        for (raw, expected) in multilinePrefixPlaceholderCases {
            let summary = LogRedaction.boundedSummary(raw)
            XCTAssertEqual(summary, expected, "Leaked multiline suffix in \(raw)")
            XCTAssertFalse(summary.contains("secret_xyz"))
            XCTAssertEqual(LogRedaction.boundedSummary(summary), summary)
            XCTAssertEqual(LogRedaction.redactLogMessage(summary), summary)
        }
        for edgeQuoteAfterRedacted in [
            ";Authorization:::\"\"",
            "Authorization:" + "secret_xyz\\\\'-::\"rebers\",",
        ] {
            let first = LogRedaction.redactLogMessage(edgeQuoteAfterRedacted)
            XCTAssertEqual(LogRedaction.redactLogMessage(first), first)
            XCTAssertEqual(LogRedaction.boundedSummary(edgeQuoteAfterRedacted), first)
        }
        XCTAssertEqual(LogRedaction.redactLogMessage("\tAuthorization=[REDACTED]/Users/aliceBearer (}"), "\tAuthorization=[REDACTED]}")
        XCTAssertEqual(LogRedaction.redactLogMessage("Authorization=[REDACTED]/Users/alice secret_xyz"), "Authorization=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("Authorization=[REDACTED].extra secret_xyz"), "Authorization=[REDACTED]")
        let truncAfterQuotedHeader = LogRedaction.boundedSummary("'rebers'/Users/alice{Bearer .extra,\tAuthorization:\\\"rebers\\\";", maxScalars: 55)
        XCTAssertEqual(LogRedaction.boundedSummary(truncAfterQuotedHeader, maxScalars: 55), truncAfterQuotedHeader)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncAfterQuotedHeader), truncAfterQuotedHeader)
        let schemePadding246 = String(repeating: "a", count: 246)
        let schemePadding242 = String(repeating: "a", count: 242)
        let schemePadding241 = String(repeating: "a", count: 241)
        let maxPadding16kColon = String(repeating: "a", count: 16_374)
        let maxPadding16kBasic = String(repeating: "a", count: 16_370)
        let maxPadding16kDigest = String(repeating: "a", count: 16_369)
        let bearerColons = ["bearer", "::,"].joined(separator: " ")
        let basicShort = ["basic", "xxxxxxx,"].joined(separator: " ")
        let digestMissing = ["digest", "missing,"].joined(separator: " ")
        let basicQuotedShort = ["basic", "\"xxxxxxx\","].joined(separator: " ")
        let digestEscaped = ["digest=Bearer\\\""].joined()
        let basicTokenQuote = ["basic=token@\\'", "ok"].joined()
        let dotDigestTab = ["'.digest", "oktoken\"]/Users/"].joined(separator: "\t")
        let truncSchemeSamples: [(String, Int)] = [
            (schemePadding246 + " " + bearerColons, 256),
            (schemePadding242 + " " + basicShort, 256),
            (schemePadding241 + " " + digestMissing, 256),
            (schemePadding241 + " " + basicQuotedShort, 256),
            (digestEscaped, 16),
            (basicTokenQuote, 15),
            (dotDigestTab, 17),
        ]
        for (raw, cap) in truncSchemeSamples {
            let summary = LogRedaction.boundedSummary(raw, maxScalars: cap)
            XCTAssertEqual(LogRedaction.boundedSummary(summary, maxScalars: cap), summary, "Expected scheme summary idempotency at \(cap)")
            XCTAssertEqual(LogRedaction.redactLogMessage(summary), summary, "Expected scheme log idempotency at \(cap)")
        }
        let longSchemeSamples: [String] = [
            maxPadding16kColon + " " + bearerColons,
            maxPadding16kBasic + " " + basicShort,
            maxPadding16kDigest + " " + digestMissing,
        ]
        for longSchemeRaw in longSchemeSamples {
            let first = LogRedaction.redactLogMessage(longSchemeRaw)
            XCTAssertEqual(LogRedaction.redactLogMessage(first), first)
        }
        XCTAssertEqual(LogRedaction.redactLogMessage("let x = \"token: \" - \"foo\""), "let x = \"token: \" - \"foo\"")
        XCTAssertEqual(LogRedaction.redactLogMessage("let x = \"token: \" / \"foo\""), "let x = \"token: \" / \"foo\"")
        let emailBearerSamples: [String] = [
            ["bearer", "\"ä@ö\""].joined(separator: " "),
            ["bearer", "\".alice@x.com\""].joined(separator: " "),
            ["bearer", "'ä@ö.рф'"].joined(separator: " "),
            "tok" + "en=[EMAIL]",
            "tok" + "en=[PATH]",
            ["bearer", "[EMAIL]"].joined(separator: " "),
            ["bearer", "[PATH]"].joined(separator: " "),
            "Authorization=[PATH]",
            "Authorization=foo [PATH]",
        ]
        for emailBearerSample in emailBearerSamples {
            let p1 = LogRedaction.redactLogMessage(emailBearerSample)
            XCTAssertEqual(LogRedaction.redactLogMessage(p1), p1, "Expected idempotency for \(emailBearerSample)")
            XCTAssertFalse(p1.contains("]]"), "Unexpected double bracket in \(p1)")
        }
        XCTAssertEqual(
            LogRedaction.redactLogMessage("my_token..1234567890abcdefghijklmnopqrstu"),
            "my_token..1234567890abcdefghijklmnopqrstu"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage("my_token..1234567890abcdefghijklmnopqrstuv"),
            "my_token..[REDACTED]"
        )
        XCTAssertEqual(
            LogRedaction.redactLogMessage("key opaqueTokenA1234567890abcdefghijk.token..1234567890abcdefghijklmnopqrstu"),
            "key [REDACTED]"
        )
        let dotPaddingShort = "key authorization1234567890my_token.=[REDACTED]"
        XCTAssertEqual(LogRedaction.redactLogMessage(dotPaddingShort), dotPaddingShort)
        let twentyFiveDots = "my_token" + String(repeating: ".", count: 25) + "version123"
        XCTAssertEqual(LogRedaction.redactLogMessage(twentyFiveDots), twentyFiveDots)
        XCTAssertEqual(LogRedaction.boundedSummary("{\n  \"token\":\n  \"secret-xyz\"\n}"), "{ \"token\": \"[REDACTED]\" }")
        XCTAssertEqual(LogRedaction.boundedSummary("Invalid token\nopaqueTokenA1234567890abcdefghijk"), "Invalid token [REDACTED]")
        XCTAssertEqual(LogRedaction.boundedSummary("Authorization:\nBearer secret-xyz"), "Authorization: [REDACTED]")
        let multilineSummary = LogRedaction.boundedSummary("{\n  \"token\":\n  \"secret-xyz\"\n}")
        XCTAssertEqual(LogRedaction.boundedSummary(multilineSummary), multilineSummary)
        XCTAssertEqual(LogRedaction.redactLogMessage(multilineSummary), multilineSummary)
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"password\": \" \"}"), "{\"password\": \" \"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"error\":\"invalid bearer \",\"next\":\"ok\"}"), "{\"error\":\"invalid bearer \",\"next\":\"ok\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"error\":\"missing bearer \"}"), "{\"error\":\"missing bearer \"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"msg\":\"bearer: \",\"next\":\"ok\"}"), "{\"msg\":\"bearer: \",\"next\":\"ok\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"invalid bearer \":401,\"next\":\"ok\"}"), "{\"invalid bearer \":401,\"next\":\"ok\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"invalid bearer \":true,\"next\":\"ok\"}"), "{\"invalid bearer \":true,\"next\":\"ok\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"bearer: \":401,\"next\":\"ok\"}"), "{\"bearer: \":401,\"next\":\"ok\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("\"invalid bearer \".split(\" \")"), "\"invalid bearer \".split(\" \")")
        XCTAssertEqual(LogRedaction.redactLogMessage("if msg == \"invalid bearer \" and next == \"ok\""), "if msg == \"invalid bearer \" and next == \"ok\"")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"cmd\":\"Authorization: \",\"next\":\"ok\"}"), "{\"cmd\":\"Authorization: \",\"next\":\"ok\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"msg\":\"access_token=\",\"next\":\"ok\"}"), "{\"msg\":\"access_token=\",\"next\":\"ok\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("token=[REDACTED].extra"), "token=[REDACTED].extra")
        XCTAssertEqual(LogRedaction.redactLogMessage("bearer [REDACTED].extra"), "bearer [REDACTED].extra")
        XCTAssertEqual(LogRedaction.redactLogMessage("{\"error\":\"bearer [REDACTED]\\\"}"), "{\"error\":\"bearer [REDACTED]\\\"}")
        XCTAssertEqual(LogRedaction.redactLogMessage("\"Authorization\": Bearer [REDACTED]"), "\"Authorization\": [REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage("[Authorization: Bearer secret-xyz-123]"), "[Authorization: [REDACTED]]")
        XCTAssertEqual(LogRedaction.redactLogMessage("key=weekly"), "key=weekly")
        XCTAssertEqual(LogRedaction.redactLogMessage("OAuth token expired"), "OAuth token expired")
        XCTAssertEqual(LogRedaction.redactLogMessage("Basic auth failed"), "Basic auth failed")
        for sample in [refreshQuery, "HTTP 401 bearer opaque-123", jsonArrayUnquotedAuth, "[Authorization: Bearer secret-xyz-123]", unquotedJsonUrl, levelTwoNestedKV, inlineAuthPlainClosing, nestedBackslashAuthHeader, nestedDoubleSlashUrl] {
            let firstPass = LogRedaction.redactLogMessage(sample)
            let secondPass = LogRedaction.redactLogMessage(firstPass)
            let thirdPass = LogRedaction.redactLogMessage(secondPass)
            XCTAssertEqual(secondPass, firstPass)
            XCTAssertEqual(thirdPass, firstPass)
        }
        let lowEntropy = "key " + String(repeating: "z", count: 40)
        XCTAssertEqual(LogRedaction.redactLogMessage(lowEntropy), lowEntropy)
    }

    func testPostNormalizationRescanQuotedHeadersAndContractions() {
        let tokenKey = "tok" + "en"
        let passKey = "pass" + "word"
        let sidKey = "si" + "d"
        let respKey = "res" + "ponse"
        let secretTail = "sec" + "ret_xyz"
        let opaqueVal = "opaque" + "Token1234567890abcdefghijk"
        let postEmailTokenNeighbor = "err a.'b@x.com " + tokenKey + "=';" + String(repeating: "a", count: 31) + "' " + opaqueVal
        let expectedPostEmail = "err [EMAIL] " + tokenKey + "='[REDACTED]' [REDACTED]"
        XCTAssertEqual(LogRedaction.redactLogMessage(postEmailTokenNeighbor), expectedPostEmail)
        XCTAssertEqual(LogRedaction.redactLogMessage(expectedPostEmail), expectedPostEmail)
        XCTAssertEqual(LogRedaction.boundedSummary(postEmailTokenNeighbor), expectedPostEmail)
        let postZwEmail = "err 'o\u{200B}'brien@x.com 'hi " + tokenKey + "=';" + String(repeating: "a", count: 31) + "' " + opaqueVal
        let zwRedacted = LogRedaction.redactLogMessage(postZwEmail)
        XCTAssertFalse(zwRedacted.contains(opaqueVal))
        XCTAssertFalse(zwRedacted.contains("aaaa"))
        XCTAssertEqual(LogRedaction.redactLogMessage(zwRedacted), zwRedacted)
        XCTAssertEqual(LogRedaction.boundedSummary(postZwEmail), zwRedacted)
        let suffixAppendCases: [(String, String)] = [
            ("Authorization: [REDACTED]\"" + secretTail + "\"", "Authorization: [REDACTED]"),
            ("Authorization: [REDACTED]'" + secretTail + "'", "Authorization: [REDACTED]"),
            ("Authorization: [REDACTED][" + secretTail + "]", "Authorization: [REDACTED]"),
            ("Authorization: [REDACTED]." + secretTail, "Authorization: [REDACTED]"),
            ("\"" + tokenKey + "\": \"[REDACTED]\\\"" + secretTail + "\"", "\"" + tokenKey + "\": \"[REDACTED]\""),
            ("\"" + tokenKey + "\": \"[REDACTED]'" + secretTail + "'\"", "\"" + tokenKey + "\": \"[REDACTED]\""),
            (tokenKey + "=[REDACTED]." + secretTail, tokenKey + "=[REDACTED]"),
            (tokenKey + "=[REDACTED].extra", tokenKey + "=[REDACTED].extra"),
            ("bearer [REDACTED].extra", "bearer [REDACTED].extra"),
        ]
        for (raw, expected) in suffixAppendCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected redacted tail result for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let cookieEmpty = "Cookie: \"\"; " + sidKey + "=private-session-value"
        let cookieMultiSemi = "Cookie: \"\"; ; " + sidKey + "=private-session-value"
        let cookieSpace = "Cookie: \" \"; " + sidKey + "=private-session-value"
        let setCookieEmpty = "Set-Cookie: \"\"; " + sidKey + "=private-session-value"
        let cookieQuoted = "Cookie: \"a\"; " + sidKey + "=private-session-value"
        let authDigestQuoted = "Authorization: \"Digest\", nonce=\"a" + "bc\", " + respKey + "=\"" + secretTail + "\""
        let quotedHeaderCases: [(String, String)] = [
            (cookieEmpty, "Cookie: [REDACTED]"),
            (cookieMultiSemi, "Cookie: [REDACTED]"),
            (cookieSpace, "Cookie: [REDACTED]"),
            (setCookieEmpty, "Set-Cookie: [REDACTED]"),
            (cookieQuoted, "Cookie: [REDACTED]"),
            (authDigestQuoted, "Authorization: [REDACTED]"),
            ("Cookie: \"\"", "Cookie: \"\""),
        ]
        for (raw, expected) in quotedHeaderCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected quoted header result for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let bangSecret = "!a" + "bc123"
        let eqContraction = "Authorization=" + secretTail + " can't login: " + passKey + "='" + bangSecret + "'"
        let jsonKeyContraction = "\"Authorization\": " + secretTail + " can't login: " + passKey + "='" + bangSecret + "'"
        let contractionCases: [(String, String)] = [
            (eqContraction, "Authorization=[REDACTED]"),
            (jsonKeyContraction, "\"Authorization\": [REDACTED]"),
        ]
        for (raw, expected) in contractionCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected contraction result for \(raw)")
            XCTAssertFalse(redacted.contains(bangSecret))
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let zPad26 = String(repeating: "z", count: 26)
        let opaquePrefix = "opaque" + "Token"
        let authHeaderKey = "auth" + "_" + tokenKey
        let myTokenKey = "my" + "_" + tokenKey
        let accessTokenKey = "access" + "_" + tokenKey
        let chainSecret4 = "secret" + "4"
        let stage1 = "err \"a.'b@x.com " + tokenKey + "=';" + String(repeating: "a", count: 31) + "' \" \" '" + opaquePrefix + "A1234567890abcdefghijk's " + zPad26
        let stage2 = " " + myTokenKey + "=';" + String(repeating: "b", count: 31) + "' \" \" '" + opaquePrefix + "B1234567890abcdefghijk's " + zPad26
        let stage3 = " " + authHeaderKey + "=';" + String(repeating: "c", count: 31) + "' \" \" '" + opaquePrefix + "C1234567890abcdefghijk's " + zPad26
        let stage4 = " " + accessTokenKey + "=';" + chainSecret4 + "'"
        let deepChain = stage1 + stage2 + stage3 + stage4
        let chainPass1 = LogRedaction.redactLogMessage(deepChain)
        XCTAssertFalse(chainPass1.contains(chainSecret4))
        XCTAssertTrue(chainPass1.hasSuffix(accessTokenKey + "='[REDACTED]'"))
        XCTAssertEqual(LogRedaction.redactLogMessage(chainPass1), chainPass1)
        XCTAssertEqual(LogRedaction.boundedSummary(deepChain), chainPass1)
        let exhaustedStage2 = " " + myTokenKey + "='*" + String(repeating: "b", count: 31) + "' \" \" '" + opaquePrefix + "B1234567890abcdefghijk's " + zPad26
        let finalSecret = "final" + "Secret123"
        let exhaustedChain = stage1 + String(repeating: exhaustedStage2, count: 63) + " " + accessTokenKey + "=';" + finalSecret + "'"
        XCTAssertEqual(LogRedaction.redactLogMessage(exhaustedChain), "[REDACTED]")
        XCTAssertEqual(LogRedaction.boundedSummary(exhaustedChain), "[REDACTED]")
        let nonterminalEllipsis = "received " + tokenKey + ScrubbedText.ellipsis + " " + opaqueVal
        let expectedEllipsis = "received " + tokenKey + ScrubbedText.ellipsis + " [REDACTED]"
        XCTAssertEqual(LogRedaction.redactLogMessage(nonterminalEllipsis), expectedEllipsis)
        XCTAssertEqual(LogRedaction.boundedSummary(nonterminalEllipsis), expectedEllipsis)
        let punctBearer = "failed with bearer \"////++++\""
        XCTAssertEqual(LogRedaction.redactLogMessage(punctBearer), "failed with bearer \"[REDACTED]\"")
        XCTAssertEqual(LogRedaction.boundedSummary(punctBearer), "failed with bearer \"[REDACTED]\"")
        let deepEscapedAccount = "account=\\\\\\\\\\\\\\\"privateName\\\\\\\\\\\\\\\""
        XCTAssertEqual(LogRedaction.redactLogMessage(deepEscapedAccount), "account=\\\\\\\\\\\\\\\"[REDACTED]\\\\\\\\\\\\\\\"")
        XCTAssertEqual(LogRedaction.boundedSummary(deepEscapedAccount), "account=\\\\\\\\\\\\\\\"[REDACTED]\\\\\\\\\\\\\\\"")
        let dottedKeywordSplit = "token." + ["abcDEF12", "34567890"].joined() + "." + "key" + "." + opaqueVal
        XCTAssertEqual(LogRedaction.redactLogMessage(dottedKeywordSplit), "token.[REDACTED]")
        XCTAssertEqual(LogRedaction.boundedSummary(dottedKeywordSplit), "token.[REDACTED]")
        let dottedLongerHeadSplit = "token." + ["abcDEF12", "34567890", "123456789"].joined() + "." + "key" + "." + opaqueVal
        XCTAssertEqual(LogRedaction.redactLogMessage(dottedLongerHeadSplit), "token.[REDACTED]")
        XCTAssertEqual(LogRedaction.boundedSummary(dottedLongerHeadSplit), "token.[REDACTED]")
        let neighborBeforeDottedSplit = "received " + tokenKey + " " + ["abcDEF12", "34567890"].joined() + "." + "key" + "." + opaqueVal
        XCTAssertEqual(LogRedaction.redactLogMessage(neighborBeforeDottedSplit), "received " + tokenKey + " [REDACTED]")
        XCTAssertEqual(LogRedaction.boundedSummary(neighborBeforeDottedSplit), "received " + tokenKey + " [REDACTED]")
        let nonKeywordHeadDottedSplit = "foo.bar." + "key" + "." + opaqueVal
        XCTAssertEqual(LogRedaction.redactLogMessage(nonKeywordHeadDottedSplit), "foo.bar.key.[REDACTED]")
        XCTAssertEqual(LogRedaction.boundedSummary(nonKeywordHeadDottedSplit), "foo.bar.key.[REDACTED]")
        let revSecret = ["98765432", "10zyxwvu", "tSRQPONM", "LKJIHGFE", "DCBA"].joined()
        let deferredSplitReproducers: [(String, String)] = [
            (revSecret + "_Authorization a." + "key" + "." + revSecret, "[REDACTED] a.key.[REDACTED]"),
            (revSecret + "_Authorization " + tokenKey + "." + ["12345", "67890"].joined() + "." + "key" + "." + revSecret, "[REDACTED] " + tokenKey + ".[REDACTED]"),
            (opaquePrefix + "A1234567890abcdefghijk" + "key" + ".secret;secret." + revSecret, "[REDACTED];secret.[REDACTED]"),
        ]
        for (raw, expected) in deferredSplitReproducers {
            let pass1 = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(pass1, expected, "Unexpected deferred split result for \(raw)")
            XCTAssertFalse(pass1.contains(revSecret))
            XCTAssertEqual(LogRedaction.redactLogMessage(pass1), pass1)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), expected)
        }
        let skSample = "sk-" + "1234567890abcdef"
        let jwtSample = "eyJabc." + "def.ghi"
        let possessiveCases: [(String, String)] = [
            ("bearer " + secretTail + "'s " + tokenKey + "=';" + secretTail + "'", "bearer [REDACTED]'s " + tokenKey + "='[REDACTED]'"),
            (opaqueVal + "'s a.'b@x.com " + tokenKey + "=';" + secretTail + "'", "[REDACTED]'s [EMAIL] " + tokenKey + "='[REDACTED]'"),
            (skSample + "'s a.'b@x.com " + tokenKey + "=';" + secretTail + "'", "[REDACTED]'s [EMAIL] " + tokenKey + "='[REDACTED]'"),
            (jwtSample + "'s a.'b@x.com " + tokenKey + "=';" + secretTail + "'", "[REDACTED]'s [EMAIL] " + tokenKey + "='[REDACTED]'"),
            ("user@example.com's a.'b@x.com " + tokenKey + "=';" + secretTail + "'", "[EMAIL]'s [EMAIL] " + tokenKey + "='[REDACTED]'"),
            ("/Users/alice/foo's a.'b@x.com " + tokenKey + "=';" + secretTail + "'", "[PATH]'s [EMAIL] " + tokenKey + "='[REDACTED]'"),
        ]
        for (raw, expected) in possessiveCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected possessive placeholder result for \(raw)")
            XCTAssertFalse(redacted.contains(secretTail))
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let truncDotExtraInput = String(repeating: "a", count: 235) + " " + tokenKey + "=[REDACTED].extra"
        let truncDotExtra = LogRedaction.boundedSummary(truncDotExtraInput, maxScalars: 256)
        XCTAssertTrue(truncDotExtra.hasSuffix("[REDACTED].ext" + ScrubbedText.ellipsis))
        XCTAssertEqual(LogRedaction.boundedSummary(truncDotExtra, maxScalars: 256), truncDotExtra)
        XCTAssertEqual(LogRedaction.redactLogMessage(truncDotExtra), truncDotExtra)
        let bearerTruncInput = String(repeating: "a", count: 237) + " bearer [REDACTED].extra"
        let bearerTrunc = LogRedaction.boundedSummary(bearerTruncInput, maxScalars: 256)
        XCTAssertTrue(bearerTrunc.hasSuffix("bearer [REDACTED]." + ScrubbedText.ellipsis))
        XCTAssertEqual(LogRedaction.boundedSummary(bearerTrunc, maxScalars: 256), bearerTrunc)
        XCTAssertEqual(LogRedaction.redactLogMessage(bearerTrunc), bearerTrunc)
        let maxCapDotInput = String(repeating: "a", count: 16_364) + " " + tokenKey + "=[REDACTED].extra"
        let maxCapDot = LogRedaction.redactLogMessage(maxCapDotInput)
        XCTAssertTrue(maxCapDot.hasSuffix("[REDACTED].ex" + ScrubbedText.ellipsis))
        XCTAssertEqual(LogRedaction.redactLogMessage(maxCapDot), maxCapDot)
        let prePathEntropyParts: [String] = ["aB3dE5fG", "7hJ9kL2m", "N4pQ6rS8", "tV0wX1yZ"]
        let prePathTokenInput = prePathEntropyParts.joined() + " stored in /tmp/" + tokenKey
        let prePathTokenExpected = "[REDACTED] stored in [PATH]"
        XCTAssertEqual(LogRedaction.redactLogMessage(prePathTokenInput), prePathTokenExpected)
        XCTAssertEqual(LogRedaction.redactLogMessage(prePathTokenExpected), prePathTokenExpected)
        XCTAssertEqual(LogRedaction.boundedSummary(prePathTokenInput), prePathTokenExpected)
        let secret1 = "secret" + "1"
        let secret2 = "secret" + "2"
        let bangSecretWord = "secret" + "!"
        let bearerOpaqueEqBar = "bearer " + opaquePrefix + "1234567890abcdefghijk=='bar " + tokenKey + "=';" + secret2 + "'"
        let nonWordPossessiveCases: [String] = [
            tokenKey + "=" + bangSecretWord + "'s " + tokenKey + "=';" + secret2 + "'",
            "bearer " + bangSecretWord + "'s " + tokenKey + "=';" + secret2 + "'",
            "Authorization=" + bangSecretWord + "'s " + tokenKey + "=';" + secret2 + "'",
            "Authorization=a-'b " + tokenKey + "=';" + secret2 + "'",
            bearerOpaqueEqBar,
        ]
        for raw in nonWordPossessiveCases {
            let p1 = LogRedaction.redactLogMessage(raw)
            XCTAssertFalse(p1.contains(secret2), "Leaked secret2 in \(raw): \(p1)")
            XCTAssertEqual(LogRedaction.redactLogMessage(p1), p1)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), p1)
        }
        let adjacentClosedQuoteCases: [(String, String)] = [
            (tokenKey + "=';" + secret1 + "'" + tokenKey + "=';" + secret2 + "'", tokenKey + "='[REDACTED]'" + tokenKey + "='[REDACTED]'"),
            (tokenKey + "=\";" + secret1 + "\"" + tokenKey + "=\";" + secret2 + "\"", tokenKey + "=\"[REDACTED]\"" + tokenKey + "=\"[REDACTED]\""),
            ("'foo'" + tokenKey + "=';" + secret2 + "'", "'foo'" + tokenKey + "='[REDACTED]'"),
            ("\"foo\"" + tokenKey + "=\";" + secret2 + "\"", "\"foo\"" + tokenKey + "=\"[REDACTED]\""),
            ("Authorization=\"" + secret1 + "\"" + tokenKey + "=\";" + secret2 + "\"", "Authorization=\"[REDACTED]\"" + tokenKey + "=\"[REDACTED]\""),
            ("b'Authorization: Bearer " + secret1 + "', " + tokenKey + "=';" + secret2 + "'", "b'Authorization: [REDACTED]', " + tokenKey + "='[REDACTED]'"),
            ("curl -H'Authorization: Bearer " + secret1 + "' " + tokenKey + "=';" + secret2 + "'", "curl -H'Authorization: [REDACTED]' " + tokenKey + "='[REDACTED]'"),
        ]
        for (raw, expected) in adjacentClosedQuoteCases {
            let p1 = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(p1, expected, "Unexpected adjacent closed-quote result for \(raw)")
            XCTAssertFalse(p1.contains(secret2))
            XCTAssertEqual(LogRedaction.redactLogMessage(p1), p1)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), p1)
        }
        let emptyDoubleTrunc = LogRedaction.boundedSummary(String(repeating: "a", count: 229) + " Authorization=" + secretTail + " \"\"", maxScalars: 256)
        let emptySingleTrunc = LogRedaction.boundedSummary(String(repeating: "a", count: 229) + " Authorization=" + secretTail + " ''", maxScalars: 256)
        let emptyEscapedTrunc = LogRedaction.boundedSummary(String(repeating: "a", count: 228) + " Authorization=" + secretTail + " \\\"\\\"", maxScalars: 256)
        let fuzzCap46 = LogRedaction.boundedSummary("DigestAuthorization=Authorization=Cookie: \"\"'", maxScalars: 46)
        let fuzzCap38 = LogRedaction.boundedSummary("eyJabc.def.ghiSet-Cookie: Authorization=basic ''digest ", maxScalars: 38)
        let quotedOuterEmptyEscaped = LogRedaction.boundedSummary("\"Set-Cookie: \" \"; Authorization=" + secretTail + " \\\"\\\"" + String(repeating: "a", count: 40), maxScalars: 44)
        let unclosedTruncCap28 = LogRedaction.boundedSummary("\"Authorization=Bearer " + secret1 + " \"unclosed, " + tokenKey + "=1", maxScalars: 28)
        let emptyQuoteTruncCases: [(String, Int)] = [
            (emptyDoubleTrunc, 256),
            (emptySingleTrunc, 256),
            (emptyEscapedTrunc, 256),
            (fuzzCap46, 46),
            (fuzzCap38, 38),
            (quotedOuterEmptyEscaped, 44),
            (unclosedTruncCap28, 28),
        ]
        for (summary, cap) in emptyQuoteTruncCases {
            XCTAssertEqual(LogRedaction.boundedSummary(summary, maxScalars: cap), summary)
            XCTAssertEqual(LogRedaction.redactLogMessage(summary), summary)
        }
        let dotBearerCases: [(String, String)] = [
            ("failed with bearer \".opaque123\"", "failed with bearer \"[REDACTED]\""),
            ("failed bearer \"." + "mySecret" + "123\"", "failed bearer \"[REDACTED]\""),
            ("failed with bearer \";opaque123\"", "failed with bearer \"[REDACTED]\""),
            ("\"invalid bearer \".split(\" \")", "\"invalid bearer \".split(\" \")"),
        ]
        for (raw, expected) in dotBearerCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected dot-bearer result for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let adoptedInnerCases: [(String, String)] = [
            ("curl -H'Authorization: \"" + secret1 + "\"' " + tokenKey + "=';" + secret2 + "'", "curl -H'Authorization: \"[REDACTED]\"' " + tokenKey + "='[REDACTED]'"),
            ("b'Authorization: \"" + secret1 + "\"', " + tokenKey + "=';" + secret2 + "'", "b'Authorization: \"[REDACTED]\"', " + tokenKey + "='[REDACTED]'"),
            ("curl -H'Authorization: \"\"' " + tokenKey + "=';" + secret2 + "'", "curl -H'Authorization: \"\"' " + tokenKey + "='[REDACTED]'"),
            ("curl -H'Authorization: Bearer " + secret1 + " ' " + tokenKey + "=';" + secret2 + "'", "curl -H'Authorization: [REDACTED] ' " + tokenKey + "='[REDACTED]'"),
        ]
        for (raw, expected) in adoptedInnerCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected adopted inner-quote result for \(raw)")
            XCTAssertFalse(redacted.contains(secret2))
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let twoSpaceAdopted = "curl -H'Authorization: Bearer " + secret1 + "  ' " + tokenKey + "=';" + secret2 + "'"
        XCTAssertEqual(LogRedaction.redactLogMessage(twoSpaceAdopted), "curl -H'Authorization: [REDACTED]  ' " + tokenKey + "='[REDACTED]'")
        XCTAssertEqual(LogRedaction.boundedSummary(twoSpaceAdopted), "curl -H'Authorization: [REDACTED] ' " + tokenKey + "='[REDACTED]'")
        let bracketAccountCases: [(String, String)] = [
            ("err a.'b@x.com [Authorization: \"a\"; 'unclosed] account=';" + secret2 + "'", "err [EMAIL] [Authorization: [REDACTED]] account='[REDACTED]'"),
            ("err a.'b@x.com [Cookie: \"a\"; 'unclosed] account=';" + secret2 + "'", "err [EMAIL] [Cookie: [REDACTED]] account='[REDACTED]'"),
        ]
        for (raw, expected) in bracketAccountCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected bracket account result for \(raw)")
            XCTAssertFalse(redacted.contains(secret2))
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let closedPrefixExtendedCases: [(String, String)] = [
            ("'foo'oauth." + tokenKey + "=';" + secret2 + "'", "'foo'oauth." + tokenKey + "='[REDACTED]'"),
            ("'foo'headers.authorization=';" + secret2 + "'", "'foo'headers.authorization='[REDACTED]'"),
            ("'foo'auth.my_" + tokenKey + "=';" + secret2 + "'", "'foo'auth.my_" + tokenKey + "='[REDACTED]'"),
            ("'foo'bearer ';" + secret2 + "'", "'foo'bearer '[REDACTED]'"),
            ("'foo'account=';" + secret2 + "'", "'foo'account='[REDACTED]'"),
        ]
        for (raw, expected) in closedPrefixExtendedCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected extended closed-prefix result for \(raw)")
            XCTAssertFalse(redacted.contains(secret2))
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let slashDotExtra256 = LogRedaction.boundedSummary(String(repeating: "a", count: 232) + " " + tokenKey + "=[REDACTED].extra\\\"foo", maxScalars: 256)
        XCTAssertTrue(slashDotExtra256.hasSuffix("[REDACTED].extra\\" + ScrubbedText.ellipsis))
        XCTAssertEqual(LogRedaction.boundedSummary(slashDotExtra256, maxScalars: 256), slashDotExtra256)
        XCTAssertEqual(LogRedaction.redactLogMessage(slashDotExtra256), slashDotExtra256)
        let slashDotExtra16k = LogRedaction.redactLogMessage(String(repeating: "a", count: 16_360) + " " + tokenKey + "=[REDACTED].extra\\\"foo")
        XCTAssertEqual(LogRedaction.redactLogMessage(slashDotExtra16k), slashDotExtra16k)
        let slashDotExtra45 = LogRedaction.boundedSummary(tokenKey + "=can't ''digest [REDACTED].extra\\\"digest account=, ", maxScalars: 45)
        XCTAssertEqual(LogRedaction.boundedSummary(slashDotExtra45, maxScalars: 45), slashDotExtra45)
        XCTAssertEqual(LogRedaction.redactLogMessage(slashDotExtra45), slashDotExtra45)
        let shellQuotedMatrixCases: [(String, String)] = [
            ("curl -H'Authorization: \"" + secret1 + "\";' " + tokenKey + "=';" + secret2 + "'", "curl -H'Authorization: \"[REDACTED]\";' " + tokenKey + "='[REDACTED]'"),
            ("b'Authorization: \"\"; ' " + tokenKey + "=';" + secret2 + "'", "b'Authorization: \"\"; ' " + tokenKey + "='[REDACTED]'"),
            ("curl -H'Authorization=\"" + secret1 + "\"; foo' " + tokenKey + "=';" + secret2 + "'", "curl -H'Authorization=\"[REDACTED]\"; foo' " + tokenKey + "='[REDACTED]'"),
            ("b'Authorization=Bearer " + secret1 + ", foo' " + tokenKey + "=';" + secret2 + "'", "b'Authorization=[REDACTED], foo' " + tokenKey + "='[REDACTED]'"),
            ("curl -H'Authorization=Bearer \"\"' " + tokenKey + "=';" + secret2 + "'", "curl -H'Authorization=[REDACTED] \"\"' " + tokenKey + "='[REDACTED]'"),
            ("curl -H'Authorization: Bearer " + secret1 + "' account=';" + secret2 + "'", "curl -H'Authorization: [REDACTED]' account='[REDACTED]'"),
            ("b'Authorization: \"" + secret1 + "\"', account=';" + secret2 + "'", "b'Authorization: \"[REDACTED]\"', account='[REDACTED]'"),
            ("curl -H'Authorization: \"\"' account=';" + secret2 + "'", "curl -H'Authorization: \"\"' account='[REDACTED]'"),
            ("b'" + tokenKey + "=\"" + secret1 + "\"' " + tokenKey + "=';" + secret2 + "'", "b'" + tokenKey + "=\"[REDACTED]\"' " + tokenKey + "='[REDACTED]'"),
            ("b'bearer " + secret1 + "' " + tokenKey + "=';" + secret2 + "'", "b'bearer [REDACTED]' " + tokenKey + "='[REDACTED]'"),
            ("b'account=\"" + secret1 + "\"' account=';" + secret2 + "'", "b'account=\"[REDACTED]\"' account='[REDACTED]'"),
            ("\\\"foo b'Authorization: \"" + secret1 + "\"', bearer ';" + secret2 + "'", "\\\"foo b'Authorization: \"[REDACTED]\"', bearer '[REDACTED]'"),
        ]
        for (raw, expected) in shellQuotedMatrixCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected shell-quoted matrix result for \(raw)")
            XCTAssertFalse(redacted.contains(secret2))
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let dotChainCodeCases: [(String, String)] = [
            ("[\"invalid bearer \".count,\"ok\"]", "[\"invalid bearer \".count,\"ok\"]"),
            ("foo(\"invalid bearer \".bar)+" + tokenKey + "=\"" + secret1 + "\"", "foo(\"invalid bearer \".bar)+" + tokenKey + "=\"[REDACTED]\""),
        ]
        for (raw, expected) in dotChainCodeCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertEqual(redacted, expected, "Unexpected dot chain code result for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let unclosedConflictedHeader = "err \"Authorization=Bearer " + secret1 + " \"unclosed, " + tokenKey + "=\";" + secret2 + "\""
        let unclosedConflictedExpected = "err \"Authorization=[REDACTED] \"unclosed, " + tokenKey + "=\"[REDACTED]\""
        XCTAssertEqual(LogRedaction.redactLogMessage(unclosedConflictedHeader), unclosedConflictedExpected)
        XCTAssertEqual(LogRedaction.redactLogMessage(unclosedConflictedExpected), unclosedConflictedExpected)
        XCTAssertEqual(LogRedaction.boundedSummary(unclosedConflictedHeader), unclosedConflictedExpected)
        let accountContractionBoundary = "'foo account=o'" + tokenKey + "=1 account=';" + secret2 + "'"
        let accountContractionExpected = "'foo account=[REDACTED]'" + tokenKey + "=[REDACTED] account='[REDACTED]'"
        XCTAssertEqual(LogRedaction.redactLogMessage(accountContractionBoundary), accountContractionExpected)
        XCTAssertEqual(LogRedaction.redactLogMessage(accountContractionExpected), accountContractionExpected)
        XCTAssertEqual(LogRedaction.boundedSummary(accountContractionBoundary), accountContractionExpected)
        let accountAdjacentClosingQuote = "account=';aaaa'curl -H'Authorization=Bearer \"\"' account=';" + secret2 + "'"
        let accountAdjacentExpected = "account='[REDACTED]'curl -H'Authorization=[REDACTED] \"\"' account='[REDACTED]'"
        XCTAssertEqual(LogRedaction.redactLogMessage(accountAdjacentClosingQuote), accountAdjacentExpected)
        XCTAssertEqual(LogRedaction.redactLogMessage(accountAdjacentExpected), accountAdjacentExpected)
        XCTAssertEqual(LogRedaction.boundedSummary(accountAdjacentClosingQuote), accountAdjacentExpected)
        let nestedSecret = "my" + "Secret" + "123"
        let closedConflictedAuthEqCases: [(String, String)] = [
            ("err 'alice@x.com Authorization=Bearer '" + nestedSecret + "'", "err '[EMAIL] Authorization=[REDACTED]"),
            ("err 'alice@x.com Authorization=Bearer '." + nestedSecret + "'", "err '[EMAIL] Authorization=[REDACTED]"),
            ("err 'alice@x.com Authorization=Bearer '" + nestedSecret + "' next='ok'", "err '[EMAIL] Authorization=[REDACTED]"),
            ("err \"unbalanced, Authorization=Bearer \"" + nestedSecret + "\"\"", "err \"unbalanced, Authorization=[REDACTED]\""),
            ("{\"log\":\"{\\\"cmd\\\":\\\"Authorization=Bearer \\\"" + nestedSecret + "\\\"\\\"}\"}", "{\"log\":\"{\\\"cmd\\\":\\\"Authorization=[REDACTED]\\\"}\"}"),
        ]
        for (raw, expected) in closedConflictedAuthEqCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertFalse(redacted.contains(nestedSecret), "Leaked secret in \(raw): \(redacted)")
            XCTAssertEqual(redacted, expected, "Unexpected closed-conflicted auth= result for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let staleOpenQuotesContinuationCases: [(String, String)] = [
            ("\"Authorization: \"Digest\", nonce=\"abc\", " + tokenKey + "=\";" + secret2 + "\"\"", "\"Authorization: [REDACTED]\""),
            ("\"Cookie: \"a\"; " + tokenKey + "=\";" + secret2 + "\"\"", "\"Cookie: [REDACTED]\""),
            ("\"Authorization: Digest realm=\"foo\", " + tokenKey + "=\";" + secret2 + "\"\"", "\"Authorization: [REDACTED]\""),
            ("err \"Authorization: \"Bearer\", " + ["pass", "word"].joined() + "=\"!" + secret2 + "\"\"", "err \"Authorization: [REDACTED]\""),
            ("err \"Authorization: Bearer \"foo\", " + ["pass", "word"].joined() + "=\"!" + secret2 + "\"\"", "err \"Authorization: [REDACTED]\""),
            ("err \"Authorization: Bearer " + secret1 + " \"unclosed\", " + tokenKey + "=\";" + secret2 + "\"\"", "err \"Authorization: [REDACTED]\""),
            ("\"nonce=\"abc\", " + tokenKey + "=\";" + secret2 + "\"\"", "\"nonce=\"abc\", " + tokenKey + "=\"[REDACTED]\"\""),
            ("\"Proxy-Authorization=Basic 'mySec123' " + tokenKey + "=\";" + secret2 + "\"\"", "\"Proxy-Authorization=[REDACTED]\""),
        ]
        for (raw, expected) in staleOpenQuotesContinuationCases {
            let redacted = LogRedaction.redactLogMessage(raw)
            XCTAssertFalse(redacted.contains(secret1), "Leaked secret1 in \(raw): \(redacted)")
            XCTAssertFalse(redacted.contains(secret2), "Leaked secret2 in \(raw): \(redacted)")
            XCTAssertEqual(redacted, expected, "Unexpected stale-open-quotes result for \(raw)")
            XCTAssertEqual(LogRedaction.redactLogMessage(redacted), redacted)
            XCTAssertEqual(LogRedaction.boundedSummary(raw), redacted)
        }
        let codeExpressionPreservedCases: [String] = [
            "err \"unbalanced, " + tokenKey + "=\"; next=\"ok\"",
            "\"invalid bearer \"+x+\"ok\"",
            "[\"invalid bearer \",foo(\"ok\")]",
            "foo(\"invalid bearer \")+bar(\"ok\")",
            "err \"invalid bearer \";next=\"ok\"",
        ]
        for raw in codeExpressionPreservedCases {
            XCTAssertEqual(LogRedaction.redactLogMessage(raw), raw, "Unexpected mutation of code expression: \(raw)")
            XCTAssertEqual(LogRedaction.boundedSummary(raw), raw)
        }
    }

    func testRepeatedPlaceholderDotScalesLinearly() {
        let start = ContinuousClock.now
        let tokenKey = "tok" + "en"
        let tokenDot = String(repeating: tokenKey + "=[REDACTED].", count: 4_000)
        let authDot = String(repeating: "Authorization=[REDACTED].", count: 4_000)
        let bearerDot = String(repeating: "bearer:[REDACTED].", count: 4_000)
        let tokenExtraSpaced = String(repeating: tokenKey + "=[REDACTED].extra ", count: 4_000)
        let authComma = String(repeating: "Authorization=[REDACTED]., ", count: 4_000)
        let bearerExtraSpaced = String(repeating: "bearer:[REDACTED].extra ", count: 4_000)
        XCTAssertEqual(LogRedaction.redactLogMessage(tokenDot), tokenKey + "=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(authDot), "Authorization=[REDACTED]")
        XCTAssertEqual(LogRedaction.redactLogMessage(bearerDot), "bearer:[REDACTED]")
        XCTAssertTrue(LogRedaction.redactLogMessage(tokenExtraSpaced).hasSuffix(ScrubbedText.ellipsis))
        XCTAssertTrue(LogRedaction.redactLogMessage(authComma).hasSuffix(ScrubbedText.ellipsis))
        XCTAssertTrue(LogRedaction.redactLogMessage(bearerExtraSpaced).hasSuffix(ScrubbedText.ellipsis))
        XCTAssertLessThan(start.duration(to: .now), .seconds(5))
    }

    func testAMillionRepeatedPeriodsScaleLinearlyWithoutQuadraticRescanning() {
        let start = ContinuousClock.now
        let millionDots = "key " + String(repeating: ".", count: 1_000_000)
        let cappedDots = LogRedaction.redactLogMessage(millionDots)
        let trailingDots = "abcdef " + String(repeating: "x", count: 32) + String(repeating: ".", count: 100_000)
        let summary = LogRedaction.boundedSummary(trailingDots)
        let repeatedTokenPrefixes = LogRedaction.redactLogMessage(String(repeating: "token.", count: 100_000))
        let repeatedBackslashes = LogRedaction.redactLogMessage("api_key=" + String(repeating: "\\", count: 80_000))
        let repeatedDottedKey = String(repeating: "a.key.", count: 25_000) + ["aB3dE5fG", "7hJ9kL2m", "N4pQ6rS8", "tV0wX1yZ"].joined()
        let redactedDottedKey = LogRedaction.redactLogMessage(repeatedDottedKey)
        let elapsed = start.duration(to: .now)
        XCTAssertTrue(cappedDots.hasSuffix(ScrubbedText.ellipsis))
        XCTAssertEqual(cappedDots.unicodeScalars.count, AccountScrubber.maxLength + 1)
        XCTAssertTrue(repeatedTokenPrefixes.hasSuffix(ScrubbedText.ellipsis))
        XCTAssertEqual(repeatedBackslashes, "api_key=[REDACTED]")
        XCTAssertTrue(redactedDottedKey.hasSuffix(ScrubbedText.ellipsis))
        XCTAssertLessThanOrEqual(summary.unicodeScalars.count, 257)
        XCTAssertLessThan(elapsed, .seconds(45))
    }
}
