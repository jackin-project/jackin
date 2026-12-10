// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct PriorityItem: Identifiable {
    enum Reason: Equatable {
        case low(WidgetData.MeterSeverity, remaining: Double, runway: TimeInterval?)
        case burningFast(runway: TimeInterval)
        case usedUp(resetsAt: Date?)
        case emptyBalance

        enum Section { case runningOut, usedUp }

        init?(_ line: DashboardLine, now: Date, burningFast: BurningFast?) {
            let data = line.data
            if line.descriptor.balance(in: data)?.number == 0 {
                self = .emptyBalance
                return
            }
            guard data.hasData, data.isBounded, !data.isRolledOver else { return nil }
            if data.isSpent {
                self = .usedUp(resetsAt: data.resetsAt)
                return
            }
            if data.severity != .normal {
                self = .low(data.severity, remaining: data.remainingFraction, runway: data.runway(now: now))
                return
            }
            if burningFast?.contains(line, now: now) == true, let runway = data.runway(now: now) {
                self = .burningFast(runway: runway)
                return
            }
            return nil
        }

        var severity: WidgetData.MeterSeverity {
            switch self {
            case .low(let severity, _, _): severity
            case .burningFast: .normal
            case .usedUp, .emptyBalance: .critical
            }
        }

        fileprivate var section: Section {
            switch self {
            case .low, .burningFast: .runningOut
            case .usedUp, .emptyBalance: .usedUp
            }
        }

        fileprivate var rank: (tier: Int, closeness: Double) {
            switch self {
            case .low(_, _, let runway?), .burningFast(let runway): (0, runway)
            case .low(_, let remaining, nil): (1, remaining)
            case .usedUp(let resetsAt): (2, resetsAt?.timeIntervalSinceReferenceDate ?? .infinity)
            case .emptyBalance: (2, .infinity)
            }
        }
    }

    let provider: Provider
    let line: DashboardLine
    let reason: Reason
    var isDimmed = false
    var id: String { line.id }
    var data: WidgetData { line.data }

    func runOutText(now: Date) -> String? {
        guard case .burningFast(let runway) = reason, let resetsAt = data.resetsAt,
              runway < resetsAt.timeIntervalSince(now), let duration = Formatters.duration(from: now, to: now.addingTimeInterval(runway))
        else { return nil }
        return String(localized: "Out in \(duration)")
    }

    func usedUpNote(now: Date) -> String? {
        guard case .emptyBalance = reason else { return data.compactResetText(now: now) }
        return data.unboundedDetail
    }
}

struct PriorityBoard {
    enum Summary: Equatable {
        case waitingForUsage
        case noReportedLimits
        case unavailable
        case allClear
        case listed
    }

    enum ReadStatus {
        case waiting, current
    }

    struct AccountEntry: Identifiable, Equatable {
        let provider: Provider
        let attention: AccountAttention
        var id: String { attention.id }
    }

    let spendFirst: SpendFirst
    let attention: [PriorityItem]
    let usedUp: [PriorityItem]
    let needsAttention: [AccountEntry]
    let notes: [AccountEntry]
    let waiting: [Provider]
    let summary: Summary
    let showsClearRow: Bool

    static func make(
        accounts: [DashboardAccount], burningFast: BurningFast? = nil, spendFirst: SpendFirst = .empty,
        health: [AccountHealth] = [], now: Date,
        status: (DashboardAccount) -> ReadStatus = { $0.lines.contains(where: \.data.hasData) ? .current : .waiting }
    ) -> PriorityBoard {
        let lines = accounts.flatMap { account in account.lines.map { (account.provider, $0) } }
        let dimmed = Set(health.filter(\.dimsReadings).map(\.providerID))
        let ranked = lines.compactMap { provider, line in
            PriorityItem.Reason(line, now: now, burningFast: burningFast).map { reason in
                let owners = line.members.isEmpty ? [provider.id] : line.members.map(\.provider.id)
                return PriorityItem(provider: provider, line: line, reason: reason, isDimmed: owners.allSatisfy(dimmed.contains))
            }
        }.enumerated().sorted { lhs, rhs in
            let (left, right) = (lhs.element.reason.rank, rhs.element.reason.rank)
            return (left.tier, left.closeness, lhs.offset) < (right.tier, right.closeness, rhs.offset)
        }.map(\.element)

        let healthByID = Dictionary(health.map { ($0.providerID, $0) }, uniquingKeysWith: { first, _ in first })
        var waiting: [Provider] = []
        var entries: [AccountEntry] = []
        for account in accounts.flatMap({ $0.members.isEmpty ? [$0] : $0.members }) {
            let attention = healthByID[account.id].flatMap { AccountAttention.make($0, now: now) }
            if let attention { entries.append(AccountEntry(provider: account.provider, attention: attention)) }
            if case .waiting = status(account), attention?.countsAsAttention != true { waiting.append(account.provider) }
        }
        let needsAttention = entries.filter(\.attention.countsAsAttention)
        let awaitingUsage = accounts.isEmpty || !waiting.isEmpty
        let summary: Summary = if !ranked.isEmpty || !spendFirst.isEmpty {
            .listed
        } else if !needsAttention.isEmpty {
            .unavailable
        } else if awaitingUsage {
            .waitingForUsage
        } else if lines.contains(where: { $0.1.data.hasData && $0.1.data.isBounded }) {
            .allClear
        } else {
            .noReportedLimits
        }
        let runningOut = ranked.filter { $0.reason.section == .runningOut }
        return PriorityBoard(
            spendFirst: spendFirst, attention: runningOut, usedUp: ranked.filter { $0.reason.section == .usedUp },
            needsAttention: needsAttention, notes: entries.filter { !$0.attention.countsAsAttention },
            waiting: waiting, summary: summary,
            showsClearRow: !awaitingUsage && needsAttention.isEmpty && runningOut.isEmpty
        )
    }

    var hasRows: Bool { summary == .listed }
}

extension WidgetDataStore {
    /// Every account label the app knows, for scrubbing prose that may name one.
    private var accountLabels: [String] { providersByID.values.compactMap { $0.provider.accountLabel } }

    func priorityCopyText(concealment: AccountConcealment) -> String {
        spendFirst.concealing(concealment.scrubber(labels: accountLabels)).copyText
    }

    func priorityBoard(in groups: [ProviderMetrics], now: Date, concealment: AccountConcealment = .off) -> PriorityBoard {
        let accounts = accounts(in: groups)
        let members = accounts.flatMap { $0.members.isEmpty ? [$0] : $0.members }
        let scrubber = concealment.scrubber(labels: accountLabels + (accounts + members).compactMap(\.provider.accountLabel))
        return PriorityBoard.make(
            accounts: concealment == .emails ? accounts.map(\.hidingEmail) : accounts, burningFast: burningFast,
            spendFirst: spendFirst.concealing(scrubber),
            health: members.compactMap { health(for: $0.id) }.map { $0.scrubbing(scrubber) }, now: now
        ) { account in
            self.snapshots[account.id] == nil ? .waiting : .current
        }
    }
}
