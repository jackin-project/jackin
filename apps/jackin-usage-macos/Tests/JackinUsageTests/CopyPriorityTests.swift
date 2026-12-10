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
        let hidden = spend.hidingAccounts()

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
        XCTAssertEqual(store.priorityCopyText(concealingAccounts: false), "1. Burn robin@example.com weekly first\n2. Move Work next")
        XCTAssertEqual(store.priorityCopyText(concealingAccounts: true), "1. Burn ••• weekly first\n2. Move ••• next")
    }

    func testPrivacyModeScrubsEveryAccountLabelNotOnlyEmails() throws {
        let row = SpendFirstRow(
            rank: 1, parallelCount: 1, account: UUID(), providerName: "OpenAI API", accountLabel: "person-5",
            spendable: "200 USD · person-5", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt.addingTimeInterval(60),
            run: "now", recommendation: "Spend on person-5",
            steps: [.init(spendable: "person-5 credit", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt, recommendation: "Spend")]
        )
        let concealed = try XCTUnwrap(SpendFirst([row]).concealingAccounts().rows.first)
        XCTAssertEqual(concealed.accountLabel, "")
        XCTAssertEqual(concealed.spendable, "200 USD · •••")
        XCTAssertEqual(concealed.recommendation, "Spend on •••")
        XCTAssertEqual(concealed.steps.map(\.spendable), ["••• credit"])
        XCTAssertEqual(SpendFirst([row]).hidingAccounts().rows.first, row, "sharing keeps a label that is not an email")
    }

    func testThePriorityBoardScrubsSpendableValuesInPrivacyMode() {
        let store = WidgetDataStore.forTesting([], defaults: isolatedDefaults())
        store.spendFirst = SpendFirst(SpendFirstFixture.rows)
        let plain = store.priorityBoard(in: [], now: SpendFirstFixture.generatedAt)
        XCTAssertTrue(plain.spendFirst.rows.contains { $0.accountLabel == "default" })
        let concealed = store.priorityBoard(in: [], now: SpendFirstFixture.generatedAt, concealingAccounts: true)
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
        XCTAssertEqual(store.priorityBoard(in: [], now: SpendFirstFixture.generatedAt).spendFirst.rows.count, 17)
        let shared = store.priorityBoard(in: [], now: SpendFirstFixture.generatedAt, hidingEmails: true)
        XCTAssertFalse(shared.spendFirst.rows.contains { $0.accountLabel.contains("@") })
        XCTAssertEqual(shared.summary, .listed)
    }
}
