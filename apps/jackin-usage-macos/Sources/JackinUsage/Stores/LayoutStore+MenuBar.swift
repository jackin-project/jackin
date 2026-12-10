// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

extension LayoutStore {
    var menuBarPriorityOnly: Bool {
        get { state.menuBarPriorityOnly }
        set { _ = edit { $0.menuBarPriorityOnly = newValue } }
    }

    var menuBarLimit: MenuBarLimit {
        get { state.menuBarLimit }
        set { _ = edit { $0.menuBarLimit = newValue } }
    }

    func menuBarIDs(for account: DashboardAccount) -> Set<String> {
        menuBarIDs(for: account, in: state)
    }

    private func menuBarIDs(for account: DashboardAccount, in state: LayoutState) -> Set<String> {
        if !account.members.isEmpty {
            return Set(account.members.flatMap { menuBarIDs(for: $0, in: state) }).subtracting(state.hiddenMetricIDs)
        }
        if let selected = state.menuBarSelections[account.id] { return selected }
        let candidates = account.lines.filter { line in
            let metric = line.descriptor
            guard line.isVisible, metric.historyRow == nil, !line.data.showsResetExpiries else { return false }
            return line.data.isBounded || metric.balance(in: line.data) != nil
        }
        let available = Set(candidates.map(\.id))
        if state.menuBarAllLimitsByDefault.contains(account.id) { return available }
        let preferred: [String] = switch account.provider.kind {
        case .claude, .codex, .muse, .zai: ["session", "weekly"]
        case .opencode: ["session", "weekly", "monthly"]
        case .openrouter: ["balance"]
        case .grok, .kimi, .minimax, .mimo, .antigravity, .openaiPlatform, .googleCloudBilling, .other: []
        }
        let matches = candidates.filter { preferred.contains($0.descriptor.key) }
        if !matches.isEmpty { return Set(matches.map(\.id)) }
        guard let first = registry.descriptors(for: account.id).first(where: { available.contains($0.id) }) else { return [] }
        return [first.id]
    }

    @discardableResult
    func setMenuBar(_ ids: [String], shown: Bool, in accounts: [DashboardAccount]) -> Bool {
        let members = accounts.flatMap { $0.members.isEmpty ? [$0] : $0.members }
        return edit { next in
            for id in ids {
                guard let descriptor = registry.descriptor(id: id), isMetricShown(id),
                      let member = members.first(where: { $0.id == descriptor.providerID }) else { continue }
                var selected = menuBarIDs(for: member, in: next)
                if shown { selected.insert(id) } else { selected.remove(id) }
                if next.menuBarSelections[member.id] != selected {
                    next.menuBarSelections[member.id] = selected
                    next.menuBarAllLimitsByDefault.remove(member.id)
                }
            }
        }
    }
}
