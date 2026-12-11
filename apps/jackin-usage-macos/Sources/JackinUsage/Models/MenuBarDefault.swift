// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum MenuBarDefault {
    static func pick(from candidates: [DashboardLine]) -> DashboardLine? {
        let meters = candidates.filter(\.data.isBounded)
        if !meters.isEmpty {
            let windowed = meters.filter { $0.data.periodDurationMs != nil }
            return windowed.min { ($0.data.periodDurationMs ?? .max) < ($1.data.periodDurationMs ?? .max) } ?? meters[0]
        }
        return candidates.first { $0.descriptor.balance(in: $0.data) != nil }
    }
}
