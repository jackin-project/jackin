// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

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

    var window: SpendWindow { SpendWindow(account: account, deadlineAt: deadlineAt) }
    var id: String { "\(account.uuidString)#\(Int(deadlineAt.timeIntervalSince1970))" }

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
        self.rows = rows.sorted {
            ($0.deadlineAt, $0.rank, $0.account.uuidString) < ($1.deadlineAt, $1.rank, $1.account.uuidString)
        }
    }

    var isEmpty: Bool { rows.isEmpty }

    var copyText: String { rows.map(\.recommendation).joined(separator: "\n") }

    func imminent(within lead: TimeInterval, now: Date) -> [SpendFirstRow] {
        rows.filter {
            let remaining = $0.deadlineAt.timeIntervalSince(now)
            return $0.rank == 1 && remaining > 0 && remaining <= lead
        }
    }

    func hidingAccounts() -> SpendFirst {
        SpendFirst(rows.map { $0.scrubbingAccount(whenLabel: { $0.contains("@") }) })
    }

    func concealingAccounts() -> SpendFirst {
        SpendFirst(rows.map { $0.scrubbingAccount(whenLabel: { _ in true }) })
    }
}

extension SpendFirstRow {
    fileprivate func scrubbingAccount(whenLabel hides: (String) -> Bool) -> SpendFirstRow {
        guard !accountLabel.isEmpty, hides(accountLabel) else { return self }
        let secrets = [accountLabel, String(accountLabel.prefix { $0 != "@" })].filter { !$0.isEmpty }
        func scrubbed(_ text: String) -> String {
            secrets.reduce(text) { $0.replacingOccurrences(of: $1, with: "•••") }
        }
        return SpendFirstRow(
            rank: rank, parallelCount: parallelCount, account: account, providerName: providerName, accountLabel: "",
            spendable: scrubbed(spendable), deadline: deadline, deadlineAt: deadlineAt, run: run,
            recommendation: scrubbed(recommendation),
            steps: steps.map { Step(spendable: scrubbed($0.spendable), deadline: $0.deadline, deadlineAt: $0.deadlineAt, recommendation: scrubbed($0.recommendation)) }
        )
    }
}
