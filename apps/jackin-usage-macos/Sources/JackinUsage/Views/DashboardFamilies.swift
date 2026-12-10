// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct DashboardFamily: Identifiable {
    let id: String
    let provider: Provider
    var accounts: [DashboardAccount]

    var isUnified: Bool { accounts.contains { !$0.members.isEmpty } }
    var accountIDs: [String] { accounts.flatMap(\.accountIDs) }

    var hidingEmails: DashboardFamily {
        DashboardFamily(
            id: id, provider: provider.hidingEmail,
            accounts: accounts.map(\.hidingEmail)
        )
    }
}

struct DashboardAccount: Identifiable {
    let provider: Provider
    let lines: [DashboardLine]
    var waitingMetricIDs: [String] = []
    var members: [DashboardAccount] = []

    var id: String { provider.id }
    var name: String { provider.accountName }
    var accountIDs: [String] { members.isEmpty ? [id] : members.map(\.id) }
    var hidingEmail: DashboardAccount {
        DashboardAccount(provider: provider.hidingEmail, lines: lines, waitingMetricIDs: waitingMetricIDs, members: members.map(\.hidingEmail))
    }
}

struct DashboardLine: Identifiable {
    struct Member: Identifiable {
        let provider: Provider
        let line: DashboardLine
        var id: String { line.id }
    }

    let descriptor: WidgetDescriptor
    let data: WidgetData
    var members: [Member] = []
    var copyIDs: [String] = []
    var id: String { descriptor.id }

    var metricIDs: [String] { copyIDs.isEmpty ? [id] : copyIDs }

    func isSelected(in ids: Set<String>) -> Bool { !ids.isDisjoint(with: metricIDs) }

    var isVisible: Bool {
        guard data.hasData else { return false }
        if data.showsResetExpiries { return data.resetCreditCount > 0 }
        return true
    }
}

extension DashboardFamily {
    static func make(
        groups: [ProviderMetrics], keeping selected: Set<String> = [], isWaiting: (Provider) -> Bool = { _ in false }, line: (WidgetDescriptor) -> DashboardLine
    ) -> [DashboardFamily] {
        var families: [DashboardFamily] = []
        var unifiedOrders: [String: [String]] = [:]
        for group in groups {
            let waiting = isWaiting(group.provider) && !group.metrics.contains { selected.contains($0.id) }
            let account = waiting
                ? DashboardAccount(provider: group.provider, lines: [], waitingMetricIDs: group.metrics.map(\.id))
                : DashboardAccount(provider: group.provider, lines: group.metrics.map(line).compactMap { reading in
                    if reading.isVisible { return reading }
                    guard selected.contains(reading.id) else { return nil }
                    var missing = reading.data
                    missing.hasData = false
                    return DashboardLine(descriptor: reading.descriptor, data: missing)
                })
            let familyID = group.provider.kind.rawValue
            if group.unifiesAccounts { unifiedOrders[familyID] = group.unifiedOrder }
            if let index = families.firstIndex(where: { $0.id == familyID }) {
                families[index].accounts.append(account)
            } else {
                families.append(DashboardFamily(id: familyID, provider: group.provider, accounts: [account]))
            }
        }
        return families.map { family in
            guard let order = unifiedOrders[family.id] else { return family }
            return family.unifyingAccounts(order: order)
        }
    }
}

extension Provider {
    var isNamedByEmail: Bool {
        accountLabel?.contains("@") ?? false
    }

    var hidingEmail: Provider {
        guard isNamedByEmail else { return self }
        var copy = self; copy.accountLabel = nil; return copy
    }
}
