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

    nonisolated static func content(count: Int, expiries: [Date], grants: [ResetGrantRow] = [], now: Date = Date()) -> Content {
        let inventory = entries(from: grants, now: now)
        if !inventory.isEmpty { return .timeline(inventory) }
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
        var grant: ResetGrantRow?

        struct Key: Hashable {
            let date: Date
            let ordinal: Int
        }

        enum Trailing: Equatable {
            case redeem(Int)
            case text(String)
        }

        func trailing(canRedeem: Bool) -> Trailing {
            if canRedeem, let grant, grant.status == .ready { return .redeem(grant.number) }
            return .text(grant?.status.word ?? countdown ?? String(localized: "Expiring"))
        }

        var accessibilityLabel: String {
            let remaining = grant?.status.word ?? countdown.map { String(localized: "expires in \($0)") } ?? String(localized: "expiring")
            return [String(localized: "Reset \(number)"), grant?.kind, expiry, remaining].compactMap(\.self).joined(separator: ", ")
        }
    }

    nonisolated static func entries(from grants: [ResetGrantRow], now: Date) -> [Entry] {
        var seen: [Date: Int] = [:]
        return grants.enumerated().map { index, rawGrant in
            let grant = rawGrant.resolved(at: now)
            let ordinal = seen[grant.expiresAt, default: 0]
            seen[grant.expiresAt] = ordinal + 1
            let relative = Formatters.whenLabel(at: grant.expiresAt, now: now)
            return Entry(
                id: index,
                number: grant.number,
                key: Entry.Key(date: grant.expiresAt, ordinal: ordinal),
                severity: grant.status == .ready ? WidgetData.expirySeverity(secondsRemaining: grant.expiresAt.timeIntervalSince(now)) : .normal,
                expiry: Formatters.dateAndTime(grant.expiresAt),
                countdown: relative == Formatters.imminent ? nil : relative,
                grant: grant
            )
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
