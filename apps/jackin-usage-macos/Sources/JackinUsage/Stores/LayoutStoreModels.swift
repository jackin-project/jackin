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
