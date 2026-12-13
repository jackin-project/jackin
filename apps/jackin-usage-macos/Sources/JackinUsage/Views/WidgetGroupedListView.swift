// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

struct WidgetGroupedListView: View {
    @Environment(AppContainer.self) private var container
    @Environment(LayoutStore.self) private var layout
    @Environment(WidgetDataStore.self) private var dataStore
    @Environment(PopoverState.self) private var popover
    @Environment(\.colorScheme) private var colorScheme
    @Binding var reorderLift: ReorderLift?
    var editingMenuBar = false
    var sharePasteboard: NSPasteboard = .general

    @State private var frameStore = ReorderFrameStore()

    var body: some View {
        let families = liveFamilies()
        VStack(alignment: .leading, spacing: DashboardGrid.sectionSpacing) {
            ForEach(families) { family in
                section(family, families: families)
                    .contextMenu {
                        if !editingMenuBar { DashboardMenu(sections: DashboardMenus.provider(family), perform: perform) }
                    }
                    .opacity(reorderLift?.id == Self.familyFrameID(family.id) ? 0 : 1)
                    .reorderFrame(id: Self.familyFrameID(family.id))
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .onPreferenceChange(ReorderFramePreferenceKey.self) { frameStore.frames = $0 }
        .animation(Motion.spring, value: families.map(\.id))
    }

    private func liveFamilies(in usage: ConcealedUsage? = nil) -> [DashboardFamily] {
        let usage = usage ?? dataStore.concealed
        return editingMenuBar ? usage.menuBarFamilies(using: layout) : usage.families(in: layout.displayGroups)
    }

    private func plans(for family: DashboardFamily, in usage: ConcealedUsage) -> [String: String] {
        Dictionary(uniqueKeysWithValues: family.accounts.compactMap { account in
            usage.plan(of: account).map { (account.id, $0) }
        })
    }

    private func status(for account: DashboardAccount) -> AccountStatus {
        let ids = account.accountIDs
        func first(in candidates: [String], _ read: (String) -> String?) -> (id: String, text: String)? {
            for id in candidates {
                if let text = read(id) { return (id, text) }
            }
            return nil
        }
        let usage = dataStore.concealed
        let now = Date()
        let problemMembers = ids.compactMap { id -> (id: String, attention: AccountAttention?)? in
            guard let health = usage.health(for: id) else { return nil }
            let attention = AccountAttention.make(health, now: now)
            let isProblem: Bool = if case .failed = health.outcome { true } else { attention?.countsAsAttention == true }
            return isProblem ? (id, attention) : nil
        }
        let notice: (id: String, text: String)? = if !problemMembers.isEmpty {
            first(in: problemMembers.map(\.id), usage.notice(for:))
                ?? problemMembers.lazy.compactMap { member in
                    member.attention?.lines(now: now).first.map { (member.id, $0) }
                }.first
        } else {
            first(in: ids, usage.notice(for:))
        }
        let staleness = first(in: ids, usage.stalenessHint(for:))
        return AccountStatus(
            refreshing: ids.contains(where: dataStore.refreshingProviderIDs.contains),
            notice: notice?.text,
            isInformational: notice != nil && problemMembers.isEmpty,
            staleness: staleness?.text,
            acquisition: ids.lazy.compactMap { usage.health(for: $0)?.acquisition }.first,
            onFix: { popover.openAccounts(notice?.id ?? staleness?.id ?? ids[0]) }
        )
    }

    private func section(_ family: DashboardFamily, families: [DashboardFamily]) -> some View {
        DashboardProviderSection(family: family) { isHovered in
            DashboardProviderHeader(
                provider: family.provider, isRevealed: isHovered, showsGrip: editingMenuBar && families.count > 1,
                onCopyScreenshot: editingMenuBar ? nil : { shareScreenshot(family.accounts.map(\.id)) }
            )
            .highPriorityGesture(familyDragGesture(for: family))
            .reorderActions(family.id, among: editingMenuBar ? families.map(\.id) : []) { layout.reorderFamily(dragged: family.id, target: $0) }
        } account: { account in
            accountSection(account, in: family)
        }
        .animation(Motion.modeSwitch, value: editingMenuBar)
    }

    private func accountSection(_ account: DashboardAccount, in family: DashboardFamily) -> some View {
        let accountStatus = status(for: account)
        let selected = editingMenuBar ? layout.menuBarIDs(for: account) : []
        return VStack(alignment: .leading, spacing: 0) {
            DashboardAccountCaption(
                account: account, plan: dataStore.concealed.plan(of: account), status: accountStatus,
                hasSiblingAccounts: family.accounts.count > 1, editingMenuBar: editingMenuBar
            )
            .highPriorityGesture(accountDragGesture(for: account, in: family), including: account.members.isEmpty ? .all : .subviews)
            .reorderActions(account.id, among: editingMenuBar ? family.accounts.map(\.id) : []) { layout.reorderProvider(dragged: account.id, target: $0) }

            if editingMenuBar, account.lines.isEmpty, account.waitingMetricIDs.isEmpty {
                Text("No readings yet.").foregroundStyle(.secondary)
            } else if !editingMenuBar, account.lines.isEmpty, account.waitingMetricIDs.isEmpty,
                      let notice = accountStatus.notice {
                Text(notice)
                    .font(.system(size: 12))
                    .foregroundStyle(accountStatus.isInformational ? AnyShapeStyle(.secondary) : Theme.notice)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.vertical, 4)
            }
            DashboardLineStack(account: account) { line in
                if editingMenuBar {
                    editableRow(line, in: account, selected: selected)
                        .transition(.offset(x: -20).combined(with: .opacity))
                } else {
                    liveRow(line, in: account, family: family, status: accountStatus)
                        .transition(.offset(x: 20).combined(with: .opacity))
                }
            }
        }
        .contextMenu {
            if !editingMenuBar, account.members.isEmpty {
                DashboardMenu(
                    sections: DashboardMenus.account(account, status: accountStatus.notice ?? accountStatus.staleness),
                    perform: perform
                )
            }
        }
        .opacity(reorderLift?.id == account.id ? 0 : 1)
        .reorderFrame(id: account.id)
    }

    private func editableRow(_ line: DashboardLine, in account: DashboardAccount, selected: Set<String>) -> some View {
        MenuBarReadingRow(line: line, selected: Binding(
            get: { line.isSelected(in: selected) },
            set: { layout.setMenuBar(line.metricIDs, shown: $0, in: [account]) }
        )) {
            if account.lines.count > 1 {
                ReorderGrip().highPriorityGesture(metricDragGesture(for: line, in: account))
            }
        }
        .reorderActions(line.id, among: account.lines.map(\.id)) { layout.reorderMetric(dragged: line.id, target: $0, in: account) }
        .opacity(reorderLift?.id == line.id ? 0 : 1)
        .reorderFrame(id: line.id)
    }

    @ViewBuilder
    private func liveRow(_ line: DashboardLine, in account: DashboardAccount, family: DashboardFamily, status: AccountStatus) -> some View {
        if account.members.isEmpty {
            DashboardLiveRow(
                line: line,
                breakdown: dataStore.concealed.usageBreakdown(for: line.descriptor),
                accountStatus: status,
                snapshotDate: dataStore.concealed.refreshedAt(for: account.id),
                resets: resets(for: account.id),
                onToggleMeterStyle: { dataStore.meterStyle.toggle() },
                onToggleResetDisplay: { dataStore.resetDisplayMode.toggle() }
            )
            .task { if line.data.showsResetExpiries { await loadDetails(of: [account.id]) } }
            .opacity(reorderLift?.id == line.id ? 0 : 1)
            .highPriorityGesture(metricDragGesture(for: line, in: account))
            .contentShape(Rectangle())
            .contextMenu {
                DashboardMenu(
                    sections: [metricMenu(line, in: account)]
                        + DashboardMenus.account(account, status: status.notice ?? status.staleness),
                    perform: perform
                )
            }
            .reorderFrame(id: line.id)
        } else {
            DashboardUnifiedRow(
                line: line,
                resets: resets(for:),
                onToggleMeterStyle: { dataStore.meterStyle.toggle() },
                onToggleResetDisplay: { dataStore.resetDisplayMode.toggle() }
            )
            .task { if line.data.showsResetExpiries { await loadDetails(of: line.members.map(\.provider.id)) } }
            .contextMenu {
                DashboardMenu(sections: [metricMenu(line, in: account)] + DashboardMenus.provider(family), perform: perform)
            }
        }
    }

    private func resets(for providerID: String) -> ResetInventory {
        guard let account = container.account(cardID: providerID) else { return ResetInventory() }
        return ResetInventory(
            grants: container.details.resets(for: account.id),
            onRedeem: { number in popover.startTerminalAction(.redeem(providerID: providerID, reset: number)) }
        )
    }

    private func loadDetails(of providerIDs: [String]) async {
        for providerID in providerIDs {
            if let account = container.account(cardID: providerID) { await container.details.load(account.id) }
        }
    }

    private func metricMenu(_ line: DashboardLine, in account: DashboardAccount) -> [DashboardMenuItem] {
        DashboardMenus.metric(line.metricIDs, inMenuBar: line.isSelected(in: layout.menuBarIDs(for: account)))
    }

    private func perform(_ command: DashboardCommand) {
        switch command {
        case .refresh(let accountIDs):
            if accountIDs.count == 1, let cardID = accountIDs.first {
                Task { await container.refreshAccount(cardID: cardID) }
            } else {
                Task { await dataStore.refresh(providerIDs: accountIDs, force: true) }
            }
        case .refreshProvider(let slug):
            Task { await container.refreshProvider(slug: slug) }
        case .manageAccounts:
            popover.openAccounts(nil)
        case .editAccount(let accountID):
            popover.openAccounts(accountID)
        case .shareScreenshot(let accountIDs):
            shareScreenshot(accountIDs)
        case .showInMenuBar(let ids, let shown):
            layout.setMenuBar(ids, shown: shown, in: liveFamilies().flatMap(\.accounts))
        case .hide(let metricIDs):
            layout.setMetrics(metricIDs, shown: false)
        case .unifyAccounts(let kind, let unifies):
            withAnimation(Motion.spring) { _ = layout.setUnifiesAccounts(unifies, of: kind) }
        }
    }

    @discardableResult
    private func shareScreenshot(_ accountIDs: [String]) -> Bool {
        let sharing = dataStore.concealedForSharing
        guard let live = liveFamilies(in: sharing).first(where: { $0.accounts.contains { accountIDs.contains($0.id) } }) else { return false }
        let accounts = live.accounts.filter { accountIDs.contains($0.id) }
        let family = DashboardFamily(id: live.id, provider: accounts[0].provider, accounts: accounts)
        let card = ShareCardView(
            family: family, plans: plans(for: family, in: sharing), appearance: colorScheme, concealment: sharing.concealment
        )
        guard ShareCardRenderer.copy(card, named: family.id, to: sharePasteboard) else { return false }
        popover.shareNotice.present()
        return true
    }

    private func visibleLineIDs(for accountID: String) -> [String] {
        liveFamilies().flatMap(\.accounts).first { $0.id == accountID }?.lines.map(\.id) ?? []
    }

    private func metricDragGesture(for line: DashboardLine, in account: DashboardAccount) -> some Gesture {
        reorderDragGesture(
            id: line.id,
            frameStore: frameStore,
            lift: $reorderLift,
            preview: {
                Group {
                    if editingMenuBar {
                        MenuBarReadingRow(line: line, selected: .constant(line.isSelected(in: layout.menuBarIDs(for: account)))) {
                            ReorderGrip()
                        }
                    } else {
                        DashboardMetricRow(model: line.data.dashboardRow())
                    }
                }
                .padding(.horizontal, DashboardGrid.cardPadding)
                .liftedRowSurface()
            },
            orderedIDs: { visibleLineIDs(for: account.id) },
            reorder: { layout.reorderMetric(dragged: line.id, target: $0, in: account) }
        )
    }

    private static func familyFrameID(_ familyID: String) -> String { "family:\(familyID)" }

    private func accountDragGesture(for account: DashboardAccount, in family: DashboardFamily) -> some Gesture {
        reorderDragGesture(
            id: account.id,
            frameStore: frameStore,
            lift: $reorderLift,
            preview: {
                accountPreview(account, in: family, plan: dataStore.concealed.plan(of: account))
                    .padding(DashboardGrid.cardPadding)
                    .liftedRowSurface()
            },
            orderedIDs: { liveFamilies().first { $0.id == family.id }?.accounts.map(\.id) ?? [] },
            reorder: { layout.reorderProvider(dragged: account.id, target: $0) }
        )
    }

    private func accountPreview(_ account: DashboardAccount, in family: DashboardFamily, plan: String?) -> some View {
        DashboardAccountRows(
            account: account, plan: plan, hasSiblingAccounts: family.accounts.count > 1,
            menuBarIDs: editingMenuBar ? layout.menuBarIDs(for: account) : nil
        )
    }

    private func familyDragGesture(for family: DashboardFamily) -> some Gesture {
        reorderDragGesture(
            id: Self.familyFrameID(family.id),
            frameStore: frameStore,
            lift: $reorderLift,
            preview: {
                let plans = plans(for: family, in: dataStore.concealed)
                return DashboardProviderSection(family: family) { _ in
                    DashboardProviderHeader(provider: family.provider, showsGrip: editingMenuBar)
                } account: { account in
                    accountPreview(account, in: family, plan: plans[account.id])
                }
            },
            orderedIDs: { liveFamilies().map { Self.familyFrameID($0.id) } },
            reorder: { target in
                layout.reorderFamily(dragged: family.id, target: String(target.dropFirst("family:".count)))
            }
        )
    }
}
