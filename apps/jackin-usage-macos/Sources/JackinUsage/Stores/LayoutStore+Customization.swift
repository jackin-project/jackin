// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

extension LayoutStore {
    func provider(id: String) -> Provider? { registry.provider(id: id) }

    var visibleDescriptors: [WidgetDescriptor] { displayGroups.flatMap(\.metrics) }

    func orderedProviderIDs() -> [String] {
        registry.orderedProviderIDs(savedOrder: state.providerOrder)
    }

    func orderedProviders() -> [Provider] {
        orderedProviderIDs().compactMap { registry.provider(id: $0) }
    }

    var displayGroups: [ProviderMetrics] {
        orderedProviders().compactMap { provider in
            let supported = orderedSupportedMetrics(for: provider.id)
            let metrics = supported.filter { isMetricShown($0.id) }
            if !supported.isEmpty, metrics.isEmpty { return nil }
            return ProviderMetrics(
                provider: provider, metrics: metrics, unifiesAccounts: unifiesAccounts(of: provider.kind),
                unifiedOrder: state.metricOrderByProvider[DashboardAccount.unifiedID(for: provider.kind)] ?? []
            )
        }
    }

    func orderedSupportedMetrics(for providerID: String) -> [WidgetDescriptor] {
        metricOrder(for: providerID).compactMap { registry.descriptor(id: $0) }
    }

    @discardableResult
    func reorderProvider(dragged: String, target: String) -> Bool {
        guard let from = provider(id: dragged)?.kind, let to = provider(id: target)?.kind,
              from == to || registry.providers.count(where: { $0.kind == from || $0.kind == to }) == 2,
              let next = Self.reordered(orderedProviderIDs(), dragged: dragged, target: target)
        else { return false }
        return edit { $0.providerOrder = next }
    }

    @discardableResult
    func reorderFamily(dragged: String, target: String) -> Bool {
        var families: [String] = []
        var members: [String: [String]] = [:]
        for provider in orderedProviders() {
            let family = provider.familyID
            if members[family] == nil { families.append(family) }
            members[family, default: []].append(provider.id)
        }
        guard let next = Self.reordered(families, dragged: dragged, target: target) else { return false }
        return edit { $0.providerOrder = next.flatMap { members[$0] ?? [] } }
    }

    @discardableResult
    func reorderMetric(dragged: String, target: String, in providerID: String) -> Bool {
        guard let next = Self.reordered(metricOrder(for: providerID), dragged: dragged, target: target) else { return false }
        return edit { $0.metricOrderByProvider[providerID] = next }
    }

    func reorderMetric(dragged: String, target: String, in account: DashboardAccount) -> Bool {
        guard !account.members.isEmpty else {
            return reorderMetric(dragged: dragged, target: target, in: account.id)
        }
        let saved = state.metricOrderByProvider[account.id] ?? []
        let order = DashboardAccount.mergedOrder([saved, account.lines.map(\.id)])
        guard let next = Self.reordered(order, dragged: dragged, target: target) else { return false }
        return edit { $0.metricOrderByProvider[account.id] = next }
    }

    static func reordered(_ ids: [String], dragged: String, target: String) -> [String]? {
        guard dragged != target,
              let from = ids.firstIndex(of: dragged),
              let to = ids.firstIndex(of: target) else { return nil }
        var next = ids
        next.remove(at: from)
        next.insert(dragged, at: to)
        return next
    }
}
