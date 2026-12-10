// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

final class ResetDisplayTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    func testWhenLabelCountsDownAndCollapsesImminentDeadlines() {
        XCTAssertEqual(Formatters.whenLabel(at: now.addingTimeInterval(2 * 3600 + 360), now: now), "2h 6m")
        XCTAssertEqual(Formatters.whenLabel(at: now.addingTimeInterval(60), now: now), "soon")
    }

    func testMissingResetDateSignalKeepsCountdownForSubOnePercentSession() {
        var data = WidgetData(title: "Session", kind: .percent, used: 0, limit: 100)
        data.startsOnFirstUse = true
        data.periodDurationMs = 5 * 3600 * 1000
        data.resetsAt = now.addingTimeInterval(2 * 3600)

        XCTAssertFalse(data.isFreshSessionWindow)
        XCTAssertEqual(data.compactResetText(now: now), "2h")

        data.resetsAt = nil
        XCTAssertTrue(data.isFreshSessionWindow)
        XCTAssertNil(data.compactResetText(now: now))
    }

    func testNonSessionWindowNeverReadsNotStarted() {
        let period: TimeInterval = 7 * 24 * 3600
        var data = WidgetData(title: "Weekly", kind: .percent, used: 0, limit: 100)
        data.periodDurationMs = Int(period * 1000)
        data.resetsAt = now.addingTimeInterval(period / 2)

        XCTAssertFalse(data.isFreshSessionWindow)
        XCTAssertEqual(data.compactResetText(now: now), "3d 12h")
    }

    func testALimitResettingMonthsOutCountsDownInMonthsAndDays() {
        var data = WidgetData(title: "Monthly", kind: .percent, used: 10, limit: 100)
        data.resetsAt = Calendar.current.date(byAdding: DateComponents(month: 3, day: 17), to: now)

        XCTAssertEqual(data.compactResetText(now: now), "3mo 17d")
    }

    func testACapWithoutAResetDateHasNoResetUnderEitherClockSetting() {
        var data = WidgetData(title: "Credits", kind: .dollars, used: 12, limit: 20)
        for mode in [ResetDisplayMode.relative, .absolute] {
            data.resetDisplayMode = mode
            XCTAssertNil(data.compactResetText(now: now))
        }
    }

    func testResetsPopoverEntriesAreSoonestFirstAndNumbered() {
        let entries = RateLimitResetsDetail.entries(
            from: [
                now.addingTimeInterval(12 * 24 * 3600 + 18 * 3600),
                now.addingTimeInterval(WidgetData.expiryCriticalWindow - 3600)
            ],
            now: now
        )

        XCTAssertEqual(entries.map(\.number), [1, 2])
        XCTAssertEqual(entries[0].severity, .critical)
        XCTAssertEqual(entries[1].severity, .normal)
        XCTAssertEqual(entries[1].expiry, Formatters.dateAndTime(entries[1].key.date))
        XCTAssertTrue(entries[1].expiry.contains(" at "), entries[1].expiry)
        XCTAssertEqual(entries[1].countdown, "12d 18h")
    }

    func testResetsPopoverRowReadsItsCountdownAndExpiry() {
        let expiry = now.addingTimeInterval(3 * 24 * 3600)
        let entry = RateLimitResetsDetail.content(count: 1, expiries: [expiry], now: now).entries.first
        let absolute = Formatters.dateAndTime(expiry)
        XCTAssertEqual(entry?.expiry, absolute)
        XCTAssertEqual(entry?.countdown, "3d")
        XCTAssertEqual(entry?.accessibilityLabel, "Reset 1, \(absolute), expires in 3d")
    }

    func testResetsPopoverPastDueAndImminentEntriesKeepTheirTimeAndReadExpiring() {
        for offset in [-60.0, 180.0] {
            let expiry = now.addingTimeInterval(offset)
            let entries = RateLimitResetsDetail.entries(from: [expiry], now: now)
            let time = Formatters.dateAndTime(expiry)

            XCTAssertEqual(entries.count, 1)
            XCTAssertEqual(entries[0].expiry, time)
            XCTAssertNil(entries[0].countdown)
            XCTAssertEqual(entries[0].accessibilityLabel, "Reset 1, \(time), expiring")
            XCTAssertEqual(entries[0].severity, .critical)
        }
    }

    func testResetsPopoverContentResolvesEmptyCountOnlyAndTimeline() {
        XCTAssertEqual(RateLimitResetsDetail.content(count: 0, expiries: [], now: now), .empty)

        XCTAssertEqual(
            RateLimitResetsDetail.content(count: 3, expiries: [], now: now),
            .unknownExpiries(count: 3)
        )

        let expiries = [now.addingTimeInterval(4 * 24 * 3600)]
        guard case .timeline(let entries) = RateLimitResetsDetail.content(count: 1, expiries: expiries, now: now) else {
            return XCTFail("expected timeline")
        }
        XCTAssertEqual(entries.count, 1)
    }

    func testDurationShowsTheLargestUnitAndTheNextOneDownWithMoForMonths() {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Asia/Dubai")!
        let start = calendar.date(from: DateComponents(year: 2026, month: 11, day: 10, hour: 9))!
        func duration(_ components: DateComponents) -> String? {
            Formatters.duration(from: start, to: calendar.date(byAdding: components, to: start)!, calendar: calendar)
        }
        XCTAssertEqual(duration(DateComponents(minute: 45)), "45m")
        XCTAssertEqual(duration(DateComponents(hour: 4, minute: 12)), "4h 12m")
        XCTAssertEqual(duration(DateComponents(day: 2, hour: 5)), "2d 5h")
        XCTAssertEqual(duration(DateComponents(day: 17)), "17d", "no zero tail")
        XCTAssertEqual(duration(DateComponents(day: 29, hour: 23)), "29d 23h", "just under a month keeps days and hours")
        XCTAssertEqual(duration(DateComponents(month: 1)), "1mo", "a calendar month, Nov 10 to Dec 10, not 30 days")
        XCTAssertEqual(duration(DateComponents(day: 30)), "1mo")
        XCTAssertEqual(duration(DateComponents(month: 3, day: 17)), "3mo 17d")
        XCTAssertEqual(duration(DateComponents(month: 3, day: 27, hour: 2)), "3mo 27d")
        XCTAssertEqual(duration(DateComponents(month: 11, day: 29, hour: 23)), "11mo 29d")
        XCTAssertEqual(duration(DateComponents(month: 14)), "1y 2mo", "12 months on roll into calendar years")
        XCTAssertEqual(duration(DateComponents(year: 1, day: 5)), "1y", "the unit after years is months, and it's zero")
        XCTAssertNil(Formatters.duration(from: start, to: start.addingTimeInterval(-60), calendar: calendar))
        XCTAssertEqual(Formatters.whenLabel(at: calendar.date(byAdding: .month, value: 4, to: start)!, now: start), "4mo",
                       "the resets popover's countdown")
    }

    func testDurationRoundsUpToTheMinuteAndDropsZeroTails() {
        XCTAssertEqual(Formatters.duration(from: now, to: now.addingTimeInterval(4 * 24 * 3600 + 52 * 60)), "4d")
        XCTAssertEqual(Formatters.duration(from: now, to: now.addingTimeInterval(9 * 24 * 3600 + 21 * 3600)), "9d 21h")
        XCTAssertEqual(Formatters.duration(from: now, to: now.addingTimeInterval(5 * 3600)), "5h")
        XCTAssertEqual(Formatters.duration(from: now, to: now.addingTimeInterval(52 * 60 - 30)), "52m")
        XCTAssertEqual(Formatters.duration(from: now, to: now.addingTimeInterval(1)), "1m")
    }

    func testWeekdayTimeShowsMinutesSoTheHourNeverReadsAsADate() {
        let reset = Date(timeIntervalSince1970: 1_794_382_293)
        let madrid = TimeZone(identifier: "Europe/Madrid")!

        XCTAssertEqual(TimeFormatSetting.auto.weekdayTime(reset, base: Locale(identifier: "es_ES"), timeZone: madrid), "mié, 8:31")
        XCTAssertEqual(TimeFormatSetting.auto.weekdayTime(reset, base: Locale(identifier: "en_US"), timeZone: madrid), "Wed 8:31\u{202F}AM")
        XCTAssertEqual(TimeFormatSetting.twentyFourHour.weekdayTime(reset, base: Locale(identifier: "en_US"), timeZone: madrid), "Wed 08:31")
    }

    func testDurationOfAResetTooFarOffForAnIntStillReadsInYears() {
        XCTAssertEqual(Formatters.duration(from: now, to: now.addingTimeInterval(1e300))?.hasSuffix("y"), true)
    }
}
