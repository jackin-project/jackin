// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum SpendStart: Equatable, Sendable {
    case now
    case by(Date)
    case from(Date)
    case unknown

    func label(now: Date) -> String? {
        switch self {
        case .now: String(localized: "now")
        case .by(let date): String(localized: "by \(Formatters.compactClock(date, now: now))")
        case .from(let date): String(localized: "from \(Formatters.compactClock(date, now: now))")
        case .unknown: nil
        }
    }
}

struct SpendFirstRow: Identifiable, Equatable, Sendable {
    struct Step: Equatable, Sendable {
        let spendable: String
        let deadline: String
        let deadlineAt: Date
        let recommendation: String
    }

    let rank: Int
    let parallelCount: Int
    let account: UUID
    let providerName: String
    let accountLabel: String
    let spendable: String
    let deadline: String
    let deadlineAt: Date
    let run: String
    let recommendation: String
    var steps: [Step] = []
    var start: SpendStart = .now
    var spare = false
    var isExpected = false

    var deadlineText: String { isExpected ? "expected \(deadline)" : deadline }

    var window: SpendWindow { SpendWindow(account: account, deadlineAt: deadlineAt) }
    var id: String { "\(account.uuidString)#\(Int(deadlineAt.timeIntervalSince1970))#\(stablePoolKey)" }

    private var stablePoolKey: String {
        if let pool = Self.poolName(from: spendable) {
            return pool
        }
        if let range = spendable.range(of: #"^\d+\s+ready\s+"#, options: .regularExpression) {
            let suffix = String(spendable[range.upperBound...])
            if let pool = steps.lazy.compactMap({ Self.poolName(from: $0.spendable) }).first {
                return "\(pool)|\(suffix)"
            }
            return suffix
        }
        if let idx = spendable.range(of: " · ")?.upperBound {
            return String(spendable[idx...])
        }
        return spendable
    }

    private static func poolName(from value: String) -> String? {
        guard let range = value.range(of: #"\s+(?:<\d+|\d+)%\s+used$"#, options: .regularExpression) else {
            return nil
        }
        return String(value[..<range.lowerBound])
    }

    var ownerName: String {
        accountLabel.isEmpty ? providerName : "\(providerName) · \(accountLabel)"
    }
}

struct SpendWindow: Hashable, Sendable {
    let account: UUID
    let deadlineAt: Date
}

struct SpendFirst: Equatable, Sendable {
    static let empty = SpendFirst([])

    let rows: [SpendFirstRow]

    init(_ rows: [SpendFirstRow]) {
        self.rows = rows.enumerated()
            .sorted { ($0.element.rank, $0.offset) < ($1.element.rank, $1.offset) }
            .map(\.element)
    }

    var isEmpty: Bool { rows.isEmpty }

    var copyText: String { rows.map(\.recommendation).joined(separator: "\n") }

    func imminent(within lead: TimeInterval, now: Date) -> [SpendFirstRow] {
        rows.filter {
            let remaining = $0.deadlineAt.timeIntervalSince(now)
            return !$0.spare && remaining > 0 && remaining <= lead
        }
    }

    func concealing(_ scrubber: AccountScrubber) -> SpendFirst {
        guard scrubber.concealment != .off else { return self }
        let scrubber = scrubber.adding(rows.map(\.accountLabel))
        return SpendFirst(rows.map { $0.concealing(scrubber) })
    }
}

extension SpendFirstRow {
    fileprivate func concealing(_ scrubber: AccountScrubber) -> SpendFirstRow {
        SpendFirstRow(
            rank: rank, parallelCount: parallelCount, account: account, providerName: scrubber.scrub(providerName),
            accountLabel: scrubber.hides(accountLabel) ? "" : accountLabel,
            spendable: scrubber.scrub(spendable), deadline: scrubber.scrub(deadline), deadlineAt: deadlineAt,
            run: scrubber.scrub(run), recommendation: scrubber.scrub(recommendation),
            steps: steps.map {
                Step(
                    spendable: scrubber.scrub($0.spendable), deadline: scrubber.scrub($0.deadline), deadlineAt: $0.deadlineAt,
                    recommendation: scrubber.scrub($0.recommendation)
                )
            },
            start: start, spare: spare, isExpected: isExpected
        )
    }
}
