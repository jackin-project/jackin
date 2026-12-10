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

    func testTheCopiedTextNeverCarriesAnEmailLabel() {
        let store = WidgetDataStore.forTesting([], defaults: isolatedDefaults())
        store.spendFirst = SpendFirst([
            SpendFirstRow(
                rank: 1, parallelCount: 1, account: UUID(), providerName: "Claude", accountLabel: "robin@example.com",
                spendable: "Weekly 45% used", deadline: "soon", deadlineAt: SpendFirstFixture.generatedAt.addingTimeInterval(60),
                run: "now", recommendation: "1. Burn robin@example.com weekly first"
            )
        ])
        XCTAssertEqual(store.priorityCopyText, "1. Burn ••• weekly first")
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
