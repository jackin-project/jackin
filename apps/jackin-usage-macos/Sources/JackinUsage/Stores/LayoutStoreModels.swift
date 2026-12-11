// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

struct ProviderMetrics: Identifiable {
    let provider: Provider
    let metrics: [WidgetDescriptor]
    var unifiesAccounts = false
    var unifiedOrder: [String] = []
    var id: String { provider.id }
}

struct LayoutState: Codable, Equatable {
    var hiddenMetricIDs: Set<String> = []
    var menuBarSelections: [String: Set<String>] = [:]
    var menuBarAllLimitsByDefault: Set<String> = []
    var menuBarPriorityOnly = false
    var menuBarLimit: MenuBarLimit = .upToThree
    var providerOrder: [String] = []
    var metricOrderByProvider: [String: [String]] = [:]
    var seededProviderIDs: Set<String> = []
    var unifiedProviderKinds: Set<ProviderKind> = []
}

extension LayoutState {
    enum CodingKeys: String, CodingKey {
        case hiddenMetricIDs, menuBarSelections, menuBarAllLimitsByDefault, menuBarPriorityOnly, menuBarLimit
        case providerOrder, metricOrderByProvider, seededProviderIDs, unifiedProviderKinds
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let fresh = LayoutState()
        hiddenMetricIDs = try container.decodeIfPresent(Set<String>.self, forKey: .hiddenMetricIDs) ?? fresh.hiddenMetricIDs
        menuBarSelections = try container.decodeIfPresent([String: Set<String>].self, forKey: .menuBarSelections) ?? fresh.menuBarSelections
        menuBarAllLimitsByDefault = try container.decodeIfPresent(Set<String>.self, forKey: .menuBarAllLimitsByDefault) ?? fresh.menuBarAllLimitsByDefault
        menuBarPriorityOnly = try container.decodeIfPresent(Bool.self, forKey: .menuBarPriorityOnly) ?? fresh.menuBarPriorityOnly
        menuBarLimit = try container.decodeIfPresent(MenuBarLimit.self, forKey: .menuBarLimit) ?? fresh.menuBarLimit
        providerOrder = try container.decodeIfPresent([String].self, forKey: .providerOrder) ?? fresh.providerOrder
        metricOrderByProvider = try container.decodeIfPresent([String: [String]].self, forKey: .metricOrderByProvider) ?? fresh.metricOrderByProvider
        seededProviderIDs = try container.decodeIfPresent(Set<String>.self, forKey: .seededProviderIDs) ?? fresh.seededProviderIDs
        unifiedProviderKinds = try container.decodeIfPresent(Set<ProviderKind>.self, forKey: .unifiedProviderKinds) ?? fresh.unifiedProviderKinds
    }
}
