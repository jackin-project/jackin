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

    func testScanningLongTextStaysLinearAndCapsItsLength() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["alex", "work account"])
        let plain = String(repeating: "a", count: 20_000)
        let ats = String(repeating: "a@", count: 10_000)
        let start = Date()
        let scrubbedPlain = scrubber.scrub(plain)
        let scrubbedAts = scrubber.scrub(ats)
        let loggedAts = ats.replacingEmailAddresses(with: "[EMAIL]")
        XCTAssertLessThan(Date().timeIntervalSince(start), 3)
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

    func testALabelLongerThanTwoHundredFiftySixScalarsIsMatchedByItsFirstTwoHundredFiftySix() {
        let label = String(repeating: "a", count: 300)
        let scrubber = AccountConcealment.accounts.scrubber(labels: [label])
        XCTAssertEqual(LabelMatcher.maxLabelLength, 256)
        XCTAssertEqual(scrubber.scrub("id \(label) end"), "id \(mask)\(String(repeating: "a", count: 44)) end")
        XCTAssertEqual(scrubber.scrub("id \(String(repeating: "a", count: 255)) end"), "id \(String(repeating: "a", count: 255)) end")
    }

    func testScanningATextWithEveryCompatibilityFormStaysFast() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["山田太郎", "Alex"])
        let text = String(repeating: "＠ａ\u{200B}ﬁ山", count: 4_000)
        let start = Date()
        let scrubbed = scrubber.scrub(text)
        XCTAssertLessThan(Date().timeIntervalSince(start), 3)
        XCTAssertFalse(scrubbed.contains("＠"))
    }
}
