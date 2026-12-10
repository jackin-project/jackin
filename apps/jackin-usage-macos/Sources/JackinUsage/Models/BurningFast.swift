// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct BurningFast: Equatable {
    var latched: [String: Date] = [:]

    func contains(_ line: DashboardLine, now: Date) -> Bool {
        Self.isBurning(line.data, now: now, wasBurning: wasBurning(line.id, line.data, now: now))
    }

    func wasBurning(_ id: String, _ data: WidgetData, now: Date) -> Bool {
        guard let reset = latched[id] else { return false }
        return !PaceNotificationLogic.resetWindowAdvanced(resetsAt: data.resetsAt, previousReset: reset, now: now)
    }

    static func isBurning(_ data: WidgetData, now: Date, wasBurning: Bool) -> Bool {
        switch data.meterState(now: now) {
        case .runningOut: true
        case .closeToLimit: wasBurning
        case .noData, .spent, .healthy, .unpaced: false
        }
    }
}
