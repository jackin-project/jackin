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
        case useItOrLoseIt(resetsAt: Date)

        enum Section { case runningOut, usedUp, useItOrLoseIt }

        init?(_ line: DashboardLine, now: Date, burningFast: BurningFast?, useItOrLoseIt: Bool) {
            let data = line.data
            if line.descriptor.balance(in: data)?.number == 0 {
                self = .emptyBalance
                return
            }
            guard data.hasData, data.isBounded else { return nil }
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
            guard useItOrLoseIt, PaceNotificationLogic.isUnusedNearReset(data, now: now), let resetsAt = data.resetsAt else { return nil }
            self = .useItOrLoseIt(resetsAt: resetsAt)
        }

        var severity: WidgetData.MeterSeverity {
            switch self {
            case .low(let severity, _, _): severity
            case .burningFast, .useItOrLoseIt: .normal
            case .usedUp, .emptyBalance: .critical
            }
        }

        fileprivate var section: Section {
            switch self {
            case .low, .burningFast: .runningOut
            case .usedUp, .emptyBalance: .usedUp
            case .useItOrLoseIt: .useItOrLoseIt
            }
        }

        fileprivate var rank: (tier: Int, closeness: Double) {
            switch self {
            case .low(_, _, let runway?), .burningFast(let runway): (0, runway)
            case .low(_, let remaining, nil): (1, remaining)
            case .usedUp(let resetsAt): (2, resetsAt?.timeIntervalSinceReferenceDate ?? .infinity)
            case .emptyBalance: (2, .infinity)
            case .useItOrLoseIt(let resetsAt): (3, resetsAt.timeIntervalSinceReferenceDate)
            }
        }
    }

    let provider: Provider
    let line: DashboardLine
    let reason: Reason
    var id: String { line.id }
    var data: WidgetData { line.data }

    func runOutText(now: Date) -> String? {
        guard case .burningFast(let runway) = reason, let resetsAt = data.resetsAt,
              runway < resetsAt.timeIntervalSince(now), let duration = Formatters.duration(from: now, to: now.addingTimeInterval(runway))
        else { return nil }
        return String(localized: "Out in \(duration)")
    }

    func resetsInText(now: Date) -> String? {
        guard case .useItOrLoseIt(let resetsAt) = reason, let duration = Formatters.duration(from: now, to: resetsAt)
        else { return nil }
        return String(localized: "Resets in \(duration)")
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
        case waiting, current, unavailable(String)
    }

    struct AccountNotice: Identifiable {
        let provider: Provider
        let message: String
        var id: String { provider.id }
    }

    let attention: [PriorityItem]
    let usedUp: [PriorityItem]
    let useItOrLoseIt: [PriorityItem]
    let notices: [AccountNotice]
    let waiting: [Provider]
    let summary: Summary
    let showsClearRow: Bool

    static func make(
        accounts: [DashboardAccount], burningFast: BurningFast? = nil,
        useItOrLoseIt: Bool = false, now: Date,
        status: (DashboardAccount) -> ReadStatus = { $0.lines.contains(where: \.data.hasData) ? .current : .waiting }
    ) -> PriorityBoard {
        let lines = accounts.flatMap { account in account.lines.map { (account.provider, $0) } }
        let ranked = lines.compactMap { provider, line in
            PriorityItem.Reason(line, now: now, burningFast: burningFast, useItOrLoseIt: useItOrLoseIt).map {
                PriorityItem(provider: provider, line: line, reason: $0)
            }
        }.enumerated().sorted { lhs, rhs in
            let (left, right) = (lhs.element.reason.rank, rhs.element.reason.rank)
            return (left.tier, left.closeness, lhs.offset) < (right.tier, right.closeness, rhs.offset)
        }.map(\.element)

        var waiting: [Provider] = []
        var notices: [AccountNotice] = []
        for account in accounts.flatMap({ $0.members.isEmpty ? [$0] : $0.members }) {
            switch status(account) {
            case .waiting: waiting.append(account.provider)
            case .unavailable(let message): notices.append(AccountNotice(provider: account.provider, message: message))
            case .current: break
            }
        }
        let awaitingUsage = accounts.isEmpty || !waiting.isEmpty
        let summary: Summary = if !ranked.isEmpty {
            .listed
        } else if !notices.isEmpty {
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
            attention: runningOut,
            usedUp: ranked.filter { $0.reason.section == .usedUp },
            useItOrLoseIt: ranked.filter { $0.reason.section == .useItOrLoseIt },
            notices: notices, waiting: waiting, summary: summary,
            showsClearRow: !awaitingUsage && notices.isEmpty && runningOut.isEmpty
        )
    }

    var hasRows: Bool { summary == .listed }
}

extension WidgetDataStore {
    func priorityBoard(in groups: [ProviderMetrics], now: Date, concealment: AccountConcealment = .off) -> PriorityBoard {
        let accounts = accounts(in: groups)
        let scrubber = concealment.scrubber(labels: accounts.flatMap { [$0] + $0.members }.compactMap(\.provider.accountLabel))
        return PriorityBoard.make(
            accounts: concealment == .emails ? accounts.map(\.hidingEmail) : accounts, burningFast: burningFast,
            useItOrLoseIt: showsUseItOrLoseIt, now: now
        ) { account in
            if let message = self.problem(for: account.id) {
                return .unavailable(scrubber.scrub(message))
            }
            return self.snapshots[account.id] == nil ? .waiting : .current
        }
    }
}
