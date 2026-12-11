// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

@MainActor
final class CopyPriorityTests: XCTestCase {
    func testTheCopiedTextIsTheRecommendationLinesInDeadlineOrder() {
        let copied = SpendFirst(SpendFirstFixture.rows.reversed()).copyText
        XCTAssertEqual(copied, SpendFirstFixture.recommendations.joined(separator: "\n"))
        let lines = copied.split(separator: "\n", omittingEmptySubsequences: false)
        XCTAssertEqual(lines.count, 17)
        XCTAssertEqual(lines.first, "1. Burn weekly first")
        XCTAssertEqual(lines.last, "Spend before 8 Jan 2027; route API")
        XCTAssertFalse(copied.hasSuffix("\n"))
    }

    func testTheCopiedTextLeavesOutStepsProvidersAndAccounts() {
        let copied = SpendFirst(SpendFirstFixture.rows).copyText
        XCTAssertFalse(copied.contains("2. Spend 200 USD before Tue 00:00"))
        XCTAssertFalse(copied.contains("Claude"))
        XCTAssertFalse(copied.contains("@"))
    }

    func testAnEmptyBoardCopiesNothing() {
        XCTAssertEqual(SpendFirst.empty.copyText, "")
        XCTAssertTrue(SpendFirst.empty.isEmpty)
    }

    func testHidingAccountsKeepsTheCopiedTextAndScrubsEmailLabels() throws {
        let email = SpendFirstRow(
            rank: 1, parallelCount: 1, account: UUID(), providerName: "Claude", accountLabel: "robin@example.com",
            spendable: "200 USD · robin@example.com · robin", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt.addingTimeInterval(60),
            run: "now", recommendation: "1. Burn weekly first",
            steps: [.init(spendable: "robin", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt, recommendation: "2. Spend")]
        )
        let plain = try XCTUnwrap(SpendFirstFixture.rows.first { !$0.accountLabel.contains("@") })
        let spend = SpendFirst([email, plain])
        let hidden = spend.concealing(AccountConcealment.emails.scrubber(labels: []))

        XCTAssertEqual(hidden.copyText, spend.copyText)
        let scrubbed = try XCTUnwrap(hidden.rows.first { $0.account == email.account })
        XCTAssertEqual(scrubbed.accountLabel, "")
        XCTAssertEqual(scrubbed.spendable, "200 USD · ••• · •••")
        XCTAssertEqual(scrubbed.steps.map(\.spendable), ["•••"])
        XCTAssertEqual(scrubbed.ownerName, "Claude")
        XCTAssertEqual(try XCTUnwrap(hidden.rows.first { $0.account == plain.account }), plain, "a name that is not an email stays")
    }

    func testTheCopiedTextIsVerbatimUnlessPrivacyModeIsOn() {
        let store = WidgetDataStore.forTesting([], defaults: isolatedDefaults())
        store.spendFirst = SpendFirst([
            SpendFirstRow(
                rank: 1, parallelCount: 1, account: UUID(), providerName: "Claude", accountLabel: "robin@example.com",
                spendable: "Weekly 45% used", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt.addingTimeInterval(60),
                run: "now", recommendation: "1. Burn robin@example.com weekly first"
            ),
            SpendFirstRow(
                rank: 2, parallelCount: 1, account: UUID(), providerName: "Claude", accountLabel: "Work",
                spendable: "Weekly 10% used", deadline: "later", deadlineAt: SpendFirstFixture.generatedAt.addingTimeInterval(120),
                run: "next", recommendation: "2. Move Work next"
            ),
        ])
        XCTAssertEqual(store.concealed(under: .off).priorityCopyText, "1. Burn robin@example.com weekly first\n2. Move Work next")
        XCTAssertEqual(store.concealed(under: .accounts).priorityCopyText, "1. Burn ••• weekly first\n2. Move ••• next")
    }

    func testPrivacyModeScrubsEveryAccountLabelNotOnlyEmails() throws {
        let row = SpendFirstRow(
            rank: 1, parallelCount: 1, account: UUID(), providerName: "OpenAI API", accountLabel: "person-5",
            spendable: "200 USD · person-5", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt.addingTimeInterval(60),
            run: "now", recommendation: "Spend on person-5",
            steps: [.init(spendable: "person-5 credit", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt, recommendation: "Spend")]
        )
        let concealed = try XCTUnwrap(SpendFirst([row]).concealing(AccountConcealment.accounts.scrubber(labels: [])).rows.first)
        XCTAssertEqual(concealed.accountLabel, "")
        XCTAssertEqual(concealed.spendable, "200 USD · •••")
        XCTAssertEqual(concealed.recommendation, "Spend on •••")
        XCTAssertEqual(concealed.steps.map(\.spendable), ["••• credit"])
        XCTAssertEqual(SpendFirst([row]).concealing(AccountConcealment.emails.scrubber(labels: [])).rows.first, row, "sharing keeps a label that is not an email")
    }

    func testALabelIsHiddenAsAWordNeverAsPartOfAnotherWord() throws {
        func row(_ minute: Double, _ label: String, _ spendable: String, _ recommendation: String) -> SpendFirstRow {
            SpendFirstRow(
                rank: 1, parallelCount: 1, account: UUID(), providerName: "Claude", accountLabel: label, spendable: spendable,
                deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt.addingTimeInterval(minute * 60), run: "now", recommendation: recommendation,
                steps: [.init(spendable: spendable, deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt, recommendation: recommendation)]
            )
        }
        let spend = SpendFirst([
            row(1, "work", "Weekly 10% used", "1. Burn WORK first; network and workload stay"),
            row(2, "1", "Weekly 10% used · 1 left", "2. Move Time to 1 next"),
            row(3, "me@x.com", "Time left for me@x.com", "3. Ask ME@X.COM; me is not an address"),
        ])
        let concealed = spend.concealing(AccountConcealment.accounts.scrubber(labels: []))
        XCTAssertEqual(concealed.rows.map(\.accountLabel), ["", "", ""])
        let mask = AccountConcealment.mask
        XCTAssertEqual(concealed.copyText, [
            "1. Burn \(mask) first; network and workload stay",
            "2. Move Time to \(mask) next",
            "3. Ask \(mask); \(mask) is not an address",
        ].joined(separator: "\n"))
        XCTAssertEqual(concealed.rows.map(\.spendable), ["Weekly 10% used", "Weekly 10% used · \(mask) left", "Time left for \(mask)"])
        XCTAssertEqual(concealed.rows.flatMap(\.steps).map(\.spendable), concealed.rows.map(\.spendable))
    }

    func testThePriorityBoardScrubsSpendableValuesInPrivacyMode() {
        let store = WidgetDataStore.forTesting([], defaults: isolatedDefaults())
        store.spendFirst = SpendFirst(SpendFirstFixture.rows)
        let plain = store.concealed.priorityBoard(in: [], now: SpendFirstFixture.generatedAt)
        XCTAssertTrue(plain.spendFirst.rows.contains { $0.accountLabel == "default" })
        let concealed = store.concealed(under: .accounts).priorityBoard(in: [], now: SpendFirstFixture.generatedAt)
        XCTAssertEqual(concealed.spendFirst.rows.count, 17)
        XCTAssertTrue(concealed.spendFirst.rows.allSatisfy { $0.accountLabel.isEmpty })
        for row in SpendFirstFixture.rows {
            let hidden = concealed.spendFirst.rows.first { $0.account == row.account }
            let texts = [hidden?.spendable, hidden?.recommendation].compactMap { $0 } + (hidden?.steps.flatMap { [$0.spendable, $0.recommendation] } ?? [])
            XCTAssertFalse(texts.contains { $0.contains(row.accountLabel) }, row.accountLabel)
        }
    }

    func testTheStoreAlwaysFeedsThePriorityBoardAndHidesEmailsOnRequest() {
        let store = WidgetDataStore.forTesting([], defaults: isolatedDefaults())
        store.spendFirst = SpendFirst(SpendFirstFixture.rows)
        XCTAssertEqual(store.concealed.priorityBoard(in: [], now: SpendFirstFixture.generatedAt).spendFirst.rows.count, 17)
        let shared = store.concealed(under: .emails).priorityBoard(in: [], now: SpendFirstFixture.generatedAt)
        XCTAssertFalse(shared.spendFirst.rows.contains { $0.accountLabel.contains("@") })
        XCTAssertEqual(shared.summary, .listed)
    }
}
