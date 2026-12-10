// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class AccountConcealmentTests: XCTestCase {
    private let mask = AccountConcealment.mask

    func testALabelIsHiddenAsAWholeWordAndNeverInsideAnotherWord() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["work", "1", "me@x.com"])
        XCTAssertEqual(scrubber.scrub("Burn work first"), "Burn \(mask) first")
        XCTAssertEqual(scrubber.scrub("Network shift workload"), "Network shift workload")
        XCTAssertEqual(scrubber.scrub("Weekly 10% used, 21 left"), "Weekly 10% used, 21 left")
        XCTAssertEqual(scrubber.scrub("Account 1 resets"), "Account \(mask) resets")
        XCTAssertEqual(scrubber.scrub("Time to move"), "Time to move")
        XCTAssertEqual(scrubber.scrub("1. Burn 1 first\n2. Move 1 next"), "1. Burn \(mask) first\n2. Move \(mask) next", "a list number is not the account")
        XCTAssertEqual(scrubber.scrub("Refresh failed for work."), "Refresh failed for \(mask).")
    }

    func testMatchingIgnoresCaseForLabelsAndTheEmailLocalPart() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Work", "Robin.E@Example.com"])
        XCTAssertEqual(scrubber.scrub("WORK and work and wOrK"), "\(mask) and \(mask) and \(mask)")
        XCTAssertEqual(scrubber.scrub("sign in as ROBIN.E@example.COM"), "sign in as \(mask)")
        XCTAssertEqual(scrubber.scrub("robin.e is signed out"), "\(mask) is signed out")
    }

    func testPunctuationInsideAWordIsATokenBoundary() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Alex"])
        XCTAssertEqual(scrubber.scrub("deploy alex-prod now"), "deploy \(mask)-prod now")
        XCTAssertEqual(scrubber.scrub("alex.smith, alex_2, alex+tag"), "\(mask).smith, \(mask)_2, \(mask)+tag")
        for text in ["Alexander", "ALEXA", "malex", "alex2", "Älexa"] {
            XCTAssertEqual(scrubber.scrub(text), text, text)
        }
        XCTAssertEqual(scrubber.scrub("(alex)"), "(\(mask))")
        XCTAssertEqual(scrubber.scrub("\"alex\", alex: alex; alex's"), "\"\(mask)\", \(mask): \(mask); \(mask)'s")
    }

    func testLabelsMatchAfterWidthCaseDiacriticAndWhitespaceFolding() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Alex", "Work  Account", "Müller ", "  Team\tOne"])
        XCTAssertEqual(scrubber.scrub("signed in as ＡＬＥＸ"), "signed in as \(mask)")
        XCTAssertEqual(scrubber.scrub("Work Account expired; work\n  account too"), "\(mask) expired; \(mask) too")
        XCTAssertEqual(scrubber.scrub("muller, MÜLLER, Mu\u{308}ller"), "\(mask), \(mask), \(mask)")
        XCTAssertEqual(scrubber.scrub("team one is out"), "\(mask) is out")
    }

    func testOnlyAShortNumberAtALineStartBeforeAFullStopReadsAsAListMarker() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["12345", "7"])
        XCTAssertEqual(scrubber.scrub("12345. Burn weekly first"), "\(mask). Burn weekly first")
        XCTAssertEqual(scrubber.scrub("7. Burn weekly first\nthen 7. resets"), "7. Burn weekly first\nthen \(mask). resets")
        XCTAssertEqual(scrubber.scrub("7.5 left"), "\(mask).5 left")
    }

    func testEmailAddressesWithEveryLocalPartCharacterAreHidden() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: [])
        XCTAssertEqual(scrubber.scrub("mail o'brien@x.com today"), "mail \(mask) today")
        XCTAssertEqual(scrubber.scrub("to jane!doe@x.com, {ops}@corp"), "to \(mask), \(mask)")
        XCTAssertEqual(scrubber.scrub("<a#b$c%d&e*f=g?h^i`j|k~l@host-1.example>"), "<\(mask)>")
        XCTAssertEqual(LogRedaction.redactLogMessage("refresh for o'brien@x.com"), "refresh for [EMAIL]")
    }

    func testLongTextIsCappedAtMaxLengthAndItsAddressesAreHidden() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["alex", "work account"])
        let plain = String(repeating: "a", count: 20_000)
        let ats = String(repeating: "a@", count: 10_000)
        let scrubbedPlain = scrubber.scrub(plain)
        let scrubbedAts = scrubber.scrub(ats)
        let loggedAts = ats.replacingEmailAddresses(with: "[EMAIL]")
        XCTAssertEqual(scrubbedPlain.unicodeScalars.count, AccountScrubber.maxLength + 1)
        XCTAssertTrue(scrubbedPlain.hasSuffix(ScrubbedText.ellipsis))
        XCTAssertFalse(scrubbedAts.contains("a@a"))
        XCTAssertFalse(loggedAts.contains("a@a"))
    }

    func testPrivacyModeHidesAnyEmailAddressIncludingUnicodeAndDotlessOnes() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: [])
        XCTAssertEqual(scrubber.scrub("token for müller@x.com expired"), "token for \(mask) expired")
        XCTAssertEqual(scrubber.scrub("sent to user@localhost."), "sent to \(mask).")
        XCTAssertEqual(scrubber.scrub("a.b+c@sub.example.co.uk, d@e.fr"), "\(mask), \(mask)")
        XCTAssertEqual(scrubber.scrub("no address here @ all"), "no address here @ all")
    }

    func testSharingHidesEmailLabelsAndAddressesButKeepsCustomNames() {
        let scrubber = AccountConcealment.emails.scrubber(labels: ["me@x.com", "Work"])
        XCTAssertEqual(scrubber.scrub("Time for me@x.com on Work"), "Time for \(mask) on Work")
        XCTAssertEqual(scrubber.scrub("also other@y.org"), "also \(mask)")
        XCTAssertEqual(AccountConcealment.off.scrubber(labels: ["Work"]).scrub("me@x.com Work"), "me@x.com Work")
    }

    func testOnlyOneIdentityDecidesWhatEachPolicyBlursAndShares() {
        XCTAssertEqual([AccountConcealment.off, .emails, .accounts].map(\.blursNames), [false, false, true])
        XCTAssertEqual([AccountConcealment.off, .emails, .accounts].map(\.sharing), [.emails, .emails, .accounts])
    }

    func testInvisibleFormatCharactersCannotSplitALabelOrAnAddress() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Alex Work"])
        XCTAssertEqual(scrubber.scrub("for Al\u{200B}ex\u{200D} Wo\u{2060}rk now"), "for \(mask) now")
        XCTAssertEqual(scrubber.scrub("for A\u{00AD}LEX\u{FEFF} WORK."), "for \(mask).")
        XCTAssertEqual(scrubber.scrub("mail jo\u{200B}hn@exa\u{200C}mple.com now"), "mail \(mask) now")
    }

    func testFullwidthAndCompatibilityFormsOfAnAddressAreHidden() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: [])
        XCTAssertEqual(scrubber.scrub("mail john＠example.com now"), "mail \(mask) now")
        XCTAssertEqual(scrubber.scrub("mail john﹫example.com now"), "mail \(mask) now")
        XCTAssertEqual(scrubber.scrub("mail ｊｏｈｎ＠ｅｘａｍｐｌｅ．ｃｏｍ now"), "mail \(mask) now")
        XCTAssertEqual("john＠example.com".replacingEmailAddresses(with: "[EMAIL]"), "[EMAIL]")
        XCTAssertEqual(scrubber.scrub("keep ＠ alone"), "keep ＠ alone")
    }

    func testALabelInAScriptWithoutWordSpacesMatchesInsideRunningText() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["山田太郎", "やまだ", "タロウ", "สมชาย", "Taro"])
        XCTAssertEqual(scrubber.scrub("社長山田太郎さんの残量"), "社長\(mask)さんの残量")
        XCTAssertEqual(scrubber.scrub("やまだです"), "\(mask)です")
        XCTAssertEqual(scrubber.scrub("メールﾀﾛｳです"), "メール\(mask)です")
        XCTAssertEqual(scrubber.scrub("บัญชีสมชายหมด"), "บัญชี\(mask)หมด")
        XCTAssertEqual(scrubber.scrub("Tarot cards"), "Tarot cards", "a spaced script still matches whole words only")
    }

    func testALabelLongerThanTwoHundredFiftySixScalarsIsMaskedWholeAndNeverLeavesATail() {
        let label = String(repeating: "a", count: 300)
        let scrubber = AccountConcealment.accounts.scrubber(labels: [label])
        XCTAssertEqual(scrubber.scrub("id \(label) end"), "id \(mask) end")
        XCTAssertEqual(scrubber.scrub("id \(String(repeating: "a", count: 299)) end"), "id \(String(repeating: "a", count: 299)) end")
        XCTAssertEqual(scrubber.scrub("id \(label)b end"), "id \(label)b end")
        let long = String(repeating: "word ", count: 400) + "tail"
        XCTAssertEqual(AccountConcealment.accounts.scrubber(labels: [long]).scrub("see \(long)!"), "see \(mask)!")
    }

    private func capped(_ text: String) -> String {
        String(String.UnicodeScalarView(text.unicodeScalars.prefix(AccountScrubber.maxLength))) + ScrubbedText.ellipsis
    }

    func testALabelOrAddressStraddlingTheCapIsHiddenWhole() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Quinta Prod", "Ledger"])
        let tail = " " + String(repeating: "x", count: 100)
        for secret in ["Quinta Prod", "robin.e+work@example.co.uk", "ledger"] {
            for offset in [secret.unicodeScalars.count - 1, secret.unicodeScalars.count / 2, 3] {
                let padding = String(repeating: " ", count: AccountScrubber.maxLength - offset)
                XCTAssertEqual(scrubber.scrub(padding + secret + tail), capped(padding + mask + tail), "\(secret) at -\(offset)")
            }
        }
        let email = "robin.e+work@example.co.uk"
        let padding = String(repeating: " ", count: AccountScrubber.maxLength - 10)
        XCTAssertEqual((padding + email + tail).replacingEmailAddresses(with: "[EMAIL]"), capped(padding + "[EMAIL]" + tail))
    }

    func testAMillionAdversarialScalarsAreCappedAtMaxLengthAndTheLabelsNearTheStartAreMasked() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: [String(repeating: "a", count: 255) + "b", "work account", "山田"])
        let inputs = [String(repeating: "a", count: 1_000_000), String(repeating: "a@", count: 500_000)]
        for input in inputs {
            let scrubbed = scrubber.scrub("work account \(input)")
            XCTAssertEqual(scrubbed.unicodeScalars.count, AccountScrubber.maxLength + 1)
            XCTAssertTrue(scrubbed.hasPrefix("\(mask) "))
            XCTAssertFalse(scrubbed.contains("work"))
            let logged = "robin@example.com \(input)".replacingEmailAddresses(with: "[EMAIL]")
            XCTAssertEqual(logged.unicodeScalars.count, AccountScrubber.maxLength + 1)
            XCTAssertTrue(logged.hasPrefix("[EMAIL] "))
            XCTAssertFalse(logged.contains("robin"))
        }
    }

    func testFormatCharactersSeparateTokensWhenTheBoundaryIsChecked() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["bob"])
        XCTAssertEqual(scrubber.scrub("bob\u{200F}مرحبا"), "\(mask)مرحبا")
        XCTAssertEqual(scrubber.scrub("foo\u{200B}bob"), "foo\u{200B}\(mask)")
        XCTAssertEqual(scrubber.scrub("bob\u{AD}x"), "\(mask)x")
        XCTAssertEqual(scrubber.scrub("x\u{200D}bob\u{2060}y"), "x\u{200D}\(mask)y")
        XCTAssertEqual(scrubber.scrub("foobob bobx"), "foobob bobx")
    }

    func testACombiningMarkAttachesToItsBaseWhenTheBoundaryIsChecked() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["bob", "a"])
        XCTAssertEqual(scrubber.scrub("\u{0301}bob"), "\u{0301}\(mask)")
        XCTAssertEqual(scrubber.scrub(" \u{0301}bob"), " \u{0301}\(mask)")
        XCTAssertEqual(scrubber.scrub("(\u{0301}bob)"), "(\u{0301}\(mask))")
        XCTAssertEqual(scrubber.scrub("\"\u{0301}\u{0302}bob\u{0301}\""), "\"\u{0301}\u{0302}\(mask)\"")
        XCTAssertEqual(scrubber.scrub("\u{0301}a"), "\u{0301}\(mask)")
        XCTAssertEqual(scrubber.scrub("x\u{0301}bob"), "x\u{0301}bob")
        XCTAssertEqual(scrubber.scrub("bob\u{0301}x"), "bob\u{0301}x")
        XCTAssertEqual(scrubber.scrub("bob \u{0301}"), "\(mask) \u{0301}")
        XCTAssertEqual(scrubber.scrub("\u{200B}\u{0301}bob"), "\u{200B}\u{0301}\(mask)")
    }

    func testALatinLabelNextToHanKanaOrThaiLettersIsItsOwnToken() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Taro"])
        XCTAssertEqual(scrubber.scrub("社長Taroさん"), "社長\(mask)さん")
        XCTAssertEqual(scrubber.scrub("Taro社長"), "\(mask)社長")
        XCTAssertEqual(scrubber.scrub("タロTaroウ"), "タロ\(mask)ウ")
        XCTAssertEqual(scrubber.scrub("บัญชีTaroหมด"), "บัญชี\(mask)หมด")
        XCTAssertEqual(scrubber.scrub("Tarot Taro2 xTaro"), "Tarot Taro2 xTaro")
    }

    func testScanningATextWithEveryCompatibilityFormStaysFast() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["山田太郎", "Alex"])
        let text = String(repeating: "＠ａ\u{200B}ﬁ山", count: 4_000)
        let scrubbed = scrubber.scrub(text)
        XCTAssertFalse(scrubbed.contains("ａ"))
        XCTAssertFalse(scrubbed.contains("ﬁ"))
        XCTAssertFalse(scrubbed.contains("山"))
        XCTAssertFalse(scrubbed.contains("a"))
    }
}
