// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

extension RateLimitResetsDetail {
    enum Content: Equatable {
        case timeline([Entry])
        case unknownExpiries(count: Int)
        case empty

        var entries: [Entry] {
            if case .timeline(let entries) = self { entries } else { [] }
        }
    }

    nonisolated static func content(count: Int, expiries: [Date], now: Date = Date()) -> Content {
        let entries = entries(from: expiries, now: now)
        if !entries.isEmpty { return .timeline(entries) }
        if count > 0 { return .unknownExpiries(count: count) }
        return .empty
    }

    struct Entry: Identifiable, Equatable {
        let id: Int
        let number: Int
        let key: Key
        let severity: WidgetData.MeterSeverity
        let expiry: String
        let countdown: String?

        struct Key: Hashable {
            let date: Date
            let ordinal: Int
        }

        var accessibilityLabel: String {
            [String(localized: "Reset \(number)"), expiry, countdown.map { String(localized: "expires in \($0)") } ?? String(localized: "expiring")]
                .joined(separator: ", ")
        }
    }

    nonisolated static func entries(from dates: [Date], now: Date) -> [Entry] {
        var seen: [Date: Int] = [:]
        return dates.sorted().enumerated().map { index, date in
            let ordinal = seen[date, default: 0]
            seen[date] = ordinal + 1
            let relative = Formatters.whenLabel(at: date, now: now)
            return Entry(
                id: index,
                number: index + 1,
                key: Entry.Key(date: date, ordinal: ordinal),
                severity: WidgetData.expirySeverity(secondsRemaining: date.timeIntervalSince(now)),
                expiry: Formatters.dateAndTime(date),
                countdown: relative == Formatters.imminent ? nil : relative
            )
        }
    }
}
