// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation
import Observation

@MainActor
@Observable
final class HideFromScreenShareSetting {
    static let key = "hideUsageWhileScreenSharing"

    var isEnabled: Bool {
        didSet {
            guard isEnabled != oldValue else { return }
            defaults.set(isEnabled, forKey: Self.key)
            if isEnabled { onConceal() }
        }
    }

    var isConcealing: Bool { isEnabled }
    var concealment: AccountConcealment { isEnabled ? .accounts : .off }

    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private let onConceal: @MainActor () -> Void

    init(defaults: UserDefaults, onConceal: @escaping @MainActor () -> Void = {}) {
        self.defaults = defaults
        self.onConceal = onConceal
        isEnabled = defaults.bool(forKey: Self.key)
        if isEnabled { onConceal() }
    }
}
