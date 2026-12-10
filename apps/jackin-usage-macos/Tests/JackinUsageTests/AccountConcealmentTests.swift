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

    func testTokenBoundariesCoverLettersDigitsAndTheJoiningPunctuation() {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["work"])
        for text in ["work_2", "my-work", "work+tag", "a.work", "work.com", "Arbeit-work-ß", "WORKS", "ünwork"] {
            XCTAssertEqual(scrubber.scrub(text), text, text)
        }
        XCTAssertEqual(scrubber.scrub("(work)"), "(\(mask))")
        XCTAssertEqual(scrubber.scrub("\"work\", work: work; work"), "\"\(mask)\", \(mask): \(mask); \(mask)")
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
}
