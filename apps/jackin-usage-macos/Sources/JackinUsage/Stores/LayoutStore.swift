// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI
import Observation

@MainActor
@Observable
final class LayoutStore {
    private(set) var state = LayoutState()

    static let maxUndoDepth = 40
    private var undoSnapshots: [LayoutState] = []

    private(set) var registry: WidgetRegistry
    private let persistence: LayoutPersistence

    init(registry: WidgetRegistry, defaults: UserDefaults) {
        self.registry = registry
        self.persistence = LayoutPersistence(defaults: defaults)
        loadLayout()
    }

    func apply(registry: WidgetRegistry) {
        let sameAccounts = Set(registry.providers.map(\.id)) == Set(self.registry.providers.map(\.id))
        let sameMetrics = registry.descriptorIDs == self.registry.descriptorIDs
        self.registry = registry
        if !sameAccounts { undoSnapshots.removeAll() }
        if !sameAccounts || !sameMetrics { loadLayout() }
    }

    private func loadLayout() {
        var saved = persistence.load()
        let unseeded = registry.providers.filter { !saved.seededProviderIDs.contains($0.id) }
        for provider in unseeded { saved.seededProviderIDs.insert(provider.id) }
        if !unseeded.isEmpty {
            saved.providerOrder = registry.orderedProviderIDs(savedOrder: saved.providerOrder)
            persistence.save(saved)
        }

        let unifiedIDs = Set(registry.providers.map { DashboardAccount.unifiedID(for: $0.kind) })
        saved.hiddenMetricIDs = saved.hiddenMetricIDs.filter { registry.descriptor(id: $0) != nil }
        saved.menuBarSelections = saved.menuBarSelections.filter { registry.provider(id: $0.key) != nil }.mapValues { ids in
            ids.filter { registry.descriptor(id: $0) != nil }
        }
        saved.menuBarAllLimitsByDefault = saved.menuBarAllLimitsByDefault.filter { registry.provider(id: $0) != nil }
        saved.metricOrderByProvider = saved.metricOrderByProvider.filter { registry.provider(id: $0.key) != nil || unifiedIDs.contains($0.key) }
        saved.seededProviderIDs = saved.seededProviderIDs.filter { registry.provider(id: $0) != nil }
        let knownKinds = Set(registry.providers.map(\.kind)).subtracting([.other])
        saved.unifiedProviderKinds = saved.unifiedProviderKinds.filter(knownKinds.contains)
        state = saved
    }

    func isMetricShown(_ descriptorID: String) -> Bool {
        !state.hiddenMetricIDs.contains(descriptorID)
    }

    @discardableResult
    func setMetric(_ descriptorID: String, shown: Bool) -> Bool {
        setMetrics([descriptorID], shown: shown)
    }

    @discardableResult
    func setMetrics(_ descriptorIDs: [String], shown: Bool) -> Bool {
        let ids = descriptorIDs.filter { registry.descriptor(id: $0) != nil }
        return edit { next in
            if shown {
                next.hiddenMetricIDs.subtract(ids)
            } else {
                next.hiddenMetricIDs.formUnion(ids)
            }
        }
    }

    var unifiableKinds: [ProviderKind] {
        var counts: [ProviderKind: Int] = [:]
        var order: [ProviderKind] = []
        for provider in orderedProviders() {
            if counts[provider.kind] == nil { order.append(provider.kind) }
            counts[provider.kind, default: 0] += 1
        }
        return order.filter { $0 != .other && counts[$0, default: 0] > 1 }
    }

    func unifiesAccounts(of kind: ProviderKind) -> Bool {
        state.unifiedProviderKinds.contains(kind)
    }

    @discardableResult
    func setUnifiesAccounts(_ unifies: Bool, of kind: ProviderKind) -> Bool {
        guard kind != .other else { return false }
        return edit { next in
            if unifies {
                next.unifiedProviderKinds.insert(kind)
            } else {
                next.unifiedProviderKinds.remove(kind)
            }
        }
    }

    var canUndo: Bool { !undoSnapshots.isEmpty }

    func edit(_ change: (inout LayoutState) -> Void) -> Bool {
        var next = state
        change(&next)
        guard next != state else { return false }
        undoSnapshots.append(state)
        if undoSnapshots.count > Self.maxUndoDepth { undoSnapshots.removeFirst() }
        state = next
        persistence.save(next)
        return true
    }

    @discardableResult
    func undo() -> Bool {
        guard let snapshot = undoSnapshots.popLast() else { return false }
        state = snapshot
        persistence.save(state)
        return true
    }

    func metricOrder(for providerID: String) -> [String] {
        let valid = registry.descriptors(for: providerID).map(\.id)
        let validSet = Set(valid)
        var seen = Set<String>()
        let saved = (state.metricOrderByProvider[providerID] ?? []).filter { id in
            validSet.contains(id) && seen.insert(id).inserted
        }
        return saved + valid.filter { !seen.contains($0) }
    }
}
