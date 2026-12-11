// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

@MainActor
final class LayoutPersistence {
    static let key = "jackinusage.layout.v3"

    private let defaults: UserDefaults

    init(defaults: UserDefaults) {
        self.defaults = defaults
    }

    func load() -> LayoutState {
        do {
            guard let data = defaults.data(forKey: Self.key) else { return LayoutState() }
            return try JSONDecoder().decode(LayoutState.self, from: data)
        } catch {
            AppLog.warn(.config, "saved layout failed to decode; starting a new one: \(error.logDescription)")
            return LayoutState()
        }
    }

    func save(_ state: LayoutState) {
        do {
            defaults.set(try JSONEncoder().encode(state), forKey: Self.key)
        } catch {
            AppLog.warn(.config, "failed to persist layout: \(error.logDescription)")
        }
    }
}
