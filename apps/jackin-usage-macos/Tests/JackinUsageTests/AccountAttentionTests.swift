// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

@MainActor
final class AccountAttentionTests: XCTestCase {
    private let now = SpendFirstFixture.generatedAt
    private let id = "claude@aaaa"

    private func failed(_ recovery: AccountHealth.Recovery, retryAt: Date? = nil, message: String = "Rate limited.") -> AccountHealth {
        AccountHealth(providerID: id, outcome: .failed(message: message, recovery: recovery, retryAt: retryAt))
    }

    private func skipped(
        _ reason: AccountHealth.SkipReason, retryAt: Date? = nil, since: Date? = nil
    ) -> AccountHealth {
        AccountHealth(providerID: id, outcome: .skipped(reason, retryAt: retryAt), unconnectedSince: since)
    }

    private func make(_ health: AccountHealth) -> AccountAttention? { AccountAttention.make(health, now: now) }

    func testAnOkAccountNeedsNothing() {
        XCTAssertNil(make(AccountHealth(providerID: id, outcome: .ok)))
    }

    func testReconnectOffersFixThroughTheTerminal() throws {
        let attention = try XCTUnwrap(make(failed(.reconnect, message: "Sign in again.")))
        XCTAssertEqual(attention.note, .reconnect)
        XCTAssertEqual(attention.action, .terminal(.reconnect(providerID: id)))
        XCTAssertEqual(attention.actionTitle, "Fix")
        XCTAssertTrue(attention.countsAsAttention)
        XCTAssertEqual(attention.lines(now: now), ["Sign in again."])
    }

    func testRecaptureAsksForABrowserSignInAndOffersRefresh() throws {
        let attention = try XCTUnwrap(make(failed(.recapture)))
        XCTAssertEqual(attention.note, .recapture)
        XCTAssertEqual(attention.action, .refresh(providerID: id))
        XCTAssertEqual(attention.actionTitle, "Refresh")
        XCTAssertEqual(attention.lines(now: now), ["Run jackin usage login <account ID> to sign in, then refresh"])
        XCTAssertTrue(attention.countsAsAttention)
    }

    func testWaitForStatusLineExplainsAndOffersNoAction() throws {
        let attention = try XCTUnwrap(make(failed(.waitForStatusLine)))
        XCTAssertNil(attention.action)
        XCTAssertNil(attention.actionTitle)
        XCTAssertEqual(attention.lines(now: now), ["Waiting for the next status line update"])
        XCTAssertTrue(attention.countsAsAttention)
    }

    func testRetryOrWaitAndAnUnknownRecoveryOfferRetry() throws {
        for recovery in [AccountHealth.Recovery.retryOrWait, .unknown] {
            let attention = try XCTUnwrap(make(failed(recovery)))
            XCTAssertEqual(attention.action, .refresh(providerID: id), "\(recovery)")
            XCTAssertEqual(attention.actionTitle, "Retry")
            XCTAssertEqual(attention.lines(now: now), ["Rate limited."])
            XCTAssertTrue(attention.countsAsAttention)
        }
    }

    func testTheRetryTimeShowsOnlyWhenItIsStillAhead() throws {
        let past = try XCTUnwrap(make(failed(.retryOrWait, retryAt: now.addingTimeInterval(-11_101))))
        XCTAssertNil(past.retryAt)
        XCTAssertEqual(past.lines(now: now), ["Rate limited."])
        XCTAssertEqual(past.actionTitle, "Retry")

        let soon = now.addingTimeInterval(1800)
        let future = try XCTUnwrap(make(failed(.retryOrWait, retryAt: soon)))
        XCTAssertEqual(future.retryAt, soon)
        XCTAssertEqual(future.lines(now: now), ["Rate limited.", "Retry at \(Formatters.compactClock(soon, now: now))"])
        XCTAssertNil(try XCTUnwrap(make(failed(.retryOrWait, retryAt: now))).retryAt, "exactly now is not ahead")
    }

    func testAPollCooldownAndAnUnknownReasonShowNothing() {
        XCTAssertNil(make(skipped(.withinPollCooldown)))
        XCTAssertNil(make(skipped(.unknown)))
        XCTAssertNil(make(skipped(.unknown, retryAt: now.addingTimeInterval(60))))
    }

    func testARateLimitHoldSaysWhenItEndsAndNeverNeedsAttention() throws {
        let until = now.addingTimeInterval(600)
        let attention = try XCTUnwrap(make(skipped(.rateLimitHold, retryAt: until)))
        XCTAssertEqual(attention.note, .rateLimitHold)
        XCTAssertEqual(attention.retryAt, until)
        XCTAssertEqual(attention.lines(now: now), ["Waiting until \(Formatters.compactClock(until, now: now))"])
        XCTAssertFalse(attention.countsAsAttention)
        XCTAssertNil(attention.action)
        XCTAssertNil(make(skipped(.rateLimitHold, retryAt: now.addingTimeInterval(-1))), "a hold that has ended says nothing")
        XCTAssertNil(make(skipped(.rateLimitHold)))
    }

    func testPushFeedAndOnDemandCaptureAreInformationOnly() throws {
        let push = try XCTUnwrap(make(skipped(.pushFeedOnly)))
        XCTAssertEqual(push.lines(now: now), ["Updates arrive from the status line"])
        let onDemand = try XCTUnwrap(make(skipped(.browserOnDemandOnly)))
        XCTAssertEqual(onDemand.lines(now: now), ["Captured when you open the provider page"])
        for attention in [push, onDemand] {
            XCTAssertFalse(attention.countsAsAttention)
            XCTAssertNil(attention.action)
        }
    }

    func testABrowserSkipCountsOnlyAfterTwentyFourHours() throws {
        for reason in [AccountHealth.SkipReason.browserNotConnected, .browserSignInRequired] {
            let early = try XCTUnwrap(make(skipped(reason, since: now.addingTimeInterval(-(24 * 3600 - 60)))))
            XCTAssertFalse(early.countsAsAttention, "\(reason) at 23h59m")
            XCTAssertEqual(early.lines(now: now), ["Open the browser extension / sign in"])
            XCTAssertTrue(try XCTUnwrap(make(skipped(reason, since: now.addingTimeInterval(-24 * 3600)))).countsAsAttention)
            XCTAssertFalse(try XCTUnwrap(make(skipped(reason, since: nil))).countsAsAttention, "no first sighting, no alarm")
            XCTAssertNil(early.action)
        }
    }

    func testFailedOrStaleAccountsDimTheirLastGoodReadings() {
        XCTAssertTrue(failed(.reconnect).dimsReadings)
        XCTAssertFalse(skipped(.pushFeedOnly).dimsReadings)
        XCTAssertFalse(AccountHealth(providerID: id, outcome: .ok).dimsReadings)
        XCTAssertTrue(AccountHealth(providerID: id, outcome: .ok, isStale: true).dimsReadings)
    }

    func testConcealingScrubsTheFailureMessageButKeepsTheRecovery() throws {
        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Work"])
        let hidden = failed(.reconnect, message: "Sign in as robin@example.com for Work, not Network.").scrubbing(scrubber)
        let attention = try XCTUnwrap(make(hidden))
        XCTAssertEqual(attention.lines(now: now), ["Sign in as \(AccountConcealment.mask) for \(AccountConcealment.mask), not Network."])
        XCTAssertEqual(attention.action, .terminal(.reconnect(providerID: id)))
        XCTAssertEqual(skipped(.pushFeedOnly).scrubbing(scrubber), skipped(.pushFeedOnly))
        let off = failed(.reconnect, message: "Sign in as robin@example.com.")
        XCTAssertEqual(off.scrubbing(.off), off)
    }

    func testNoticeAccountsSurfaceInformationalNoteWithoutAttentionOrRetry() throws {
        let notice = "Grok team accounts have no personal quota."
        let okAttention = try XCTUnwrap(make(AccountHealth(providerID: id, outcome: .ok, notice: notice)))
        XCTAssertEqual(okAttention.note, .notice)
        XCTAssertFalse(okAttention.countsAsAttention)
        XCTAssertNil(okAttention.action)
        XCTAssertNil(okAttention.actionTitle)
        XCTAssertEqual(okAttention.lines(now: now), [notice])

        let cooldown = try XCTUnwrap(make(AccountHealth(providerID: id, outcome: .skipped(.withinPollCooldown, retryAt: nil), notice: notice)))
        XCTAssertEqual(cooldown.note, .notice)
        XCTAssertFalse(cooldown.countsAsAttention)
        XCTAssertNil(cooldown.action)
        XCTAssertEqual(cooldown.lines(now: now), [notice])

        XCTAssertNil(make(AccountHealth(providerID: id, outcome: .ok, notice: nil)))
        XCTAssertNil(make(AccountHealth(providerID: id, outcome: .ok, notice: "   \n  ")))

        let expiredHold = try XCTUnwrap(make(AccountHealth(
            providerID: id,
            outcome: .skipped(.rateLimitHold, retryAt: now.addingTimeInterval(-10)),
            notice: notice
        )))
        XCTAssertEqual(expiredHold.note, .notice)

        let failedWithNotice = try XCTUnwrap(make(AccountHealth(
            providerID: id,
            outcome: .failed(message: "Timeout", recovery: .retryOrWait, retryAt: nil),
            notice: notice
        )))
        XCTAssertEqual(failedWithNotice.note, .retry)
        XCTAssertTrue(failedWithNotice.countsAsAttention)
        XCTAssertEqual(failedWithNotice.action, .refresh(providerID: id))
        XCTAssertEqual(failedWithNotice.lines(now: now), ["Timeout"])
    }

    func testNoticeDoesNotDimNonStaleReadingsAndScrubsNoticeText() throws {
        let okWithNotice = AccountHealth(providerID: id, outcome: .ok, notice: "Team accounts have no personal quota for Grok Team.")
        XCTAssertFalse(okWithNotice.dimsReadings)
        XCTAssertTrue(AccountHealth(providerID: id, outcome: .ok, isStale: true, notice: "Notice").dimsReadings)

        let scrubber = AccountConcealment.accounts.scrubber(labels: ["Grok Team"])
        let scrubbed = okWithNotice.scrubbing(scrubber)
        XCTAssertEqual(scrubbed.notice, "Team accounts have no personal quota for \(AccountConcealment.mask).")
    }
}
