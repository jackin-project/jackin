// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class RateLimitResetsDetailTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_796_866_262)

    private func input(_ number: Int, usable: Bool = true, remaining: Int = 1, expiresIn: TimeInterval = 86_400, kind: String = "weekly") -> ResetGrantInput {
        ResetGrantInput(
            number: number, kind: kind, expiresAt: now.addingTimeInterval(expiresIn), usable: usable, remaining: remaining,
            clears: [], givesBackWeekly: false
        )
    }

    private var zaiGrants: [ResetGrantInput] {
        [input(1, expiresIn: 1_088_937), input(2, usable: false, expiresIn: 1_088_937), input(3, usable: false, expiresIn: 1_521_000)]
    }

    func testStatusDerivation() {
        func status(usable: Bool = true, remaining: Int = 1, expiresIn: TimeInterval = 60) -> ResetGrantRow.Status {
            ResetGrantRow.status(usable: usable, remaining: remaining, expiresAt: now.addingTimeInterval(expiresIn), now: now)
        }
        XCTAssertEqual(status(), .ready)
        XCTAssertEqual(status(usable: false), .unavailable)
        XCTAssertEqual(status(remaining: 0), .used)
        XCTAssertEqual(status(expiresIn: -1), .expired)
        XCTAssertEqual(status(expiresIn: 0), .expired, "a grant expiring right now is already gone")
        XCTAssertEqual(status(remaining: 0, expiresIn: -1), .expired, "expiry wins over being used")
        XCTAssertEqual(status(usable: false, remaining: 0), .used)
    }

    func testStatusWords() {
        XCTAssertNil(ResetGrantRow.Status.ready.word)
        XCTAssertEqual(ResetGrantRow.Status.used.word, "Used")
        XCTAssertEqual(ResetGrantRow.Status.expired.word, "Expired")
        XCTAssertEqual(ResetGrantRow.Status.unavailable.word, "Unavailable")
    }

    func testGrantNumbersAreTheWireIndexNotTheSortedPosition() {
        let reversed = ResetGrantRow.rows(from: zaiGrants.reversed(), now: now)
        let entries = RateLimitResetsDetail.entries(from: reversed, now: now)

        XCTAssertEqual(reversed.map(\.number), [3, 2, 1])
        XCTAssertEqual(entries.map(\.number), [3, 2, 1], "the dot numeral stays the number jackin redeems")
        XCTAssertEqual(entries.compactMap { $0.grant }.filter { $0.status == .ready }.map(\.number), [1])
        XCTAssertEqual(entries.map(\.id), [0, 1, 2])
    }

    func testWireOrderIsKeptWhenExpiriesTie() {
        let rows = ResetGrantRow.rows(from: zaiGrants, now: now)
        let entries = RateLimitResetsDetail.entries(from: rows, now: now)

        XCTAssertEqual(entries.map(\.number), [1, 2, 3])
        XCTAssertEqual(Set(entries.map(\.key)).count, 3)
    }

    func testOnlyReadyGrantsCanBeRedeemed() {
        let rows = ResetGrantRow.rows(
            from: zaiGrants + [input(4, remaining: 0), input(5, expiresIn: -5)], now: now
        )

        XCTAssertEqual(rows.map(\.status), [.ready, .unavailable, .unavailable, .used, .expired])
    }

    func testAReadyGrantAlwaysOffersRedeemWithoutAHover() throws {
        let rows = ResetGrantRow.rows(from: zaiGrants + [input(4, remaining: 0)], now: now)
        let entries = RateLimitResetsDetail.entries(from: rows, now: now)

        XCTAssertEqual(entries.map { $0.trailing(canRedeem: true) }, [.redeem(1), .text("Unavailable"), .text("Unavailable"), .text("Used")])
        XCTAssertEqual(entries[0].trailing(canRedeem: false), .text(try XCTUnwrap(entries[0].countdown)), "no handler, no button")
    }

    func testWithoutDetailsTheSnapshotExpiriesShowNoGrants() {
        let expiry = now.addingTimeInterval(3600)
        let content = RateLimitResetsDetail.content(count: 1, expiries: [expiry], grants: [], now: now)

        XCTAssertNil(content.entries.first?.grant)
        XCTAssertEqual(RateLimitResetsDetail.content(count: 2, expiries: [], grants: [], now: now), .unknownExpiries(count: 2))
    }

    func testLoadedGrantsReplaceTheSnapshotExpiries() {
        let rows = ResetGrantRow.rows(from: zaiGrants, now: now)
        let content = RateLimitResetsDetail.content(count: 3, expiries: [now.addingTimeInterval(5)], grants: rows, now: now)

        XCTAssertEqual(content.entries.map(\.number), [1, 2, 3])
        XCTAssertEqual(content.entries.first?.grant?.kind, "weekly")
    }
}
