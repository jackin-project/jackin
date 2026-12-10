// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum PaceMilestone: String, CaseIterable, Hashable, Sendable {
    case critical = "underTenPercent"
    case warning = "healthyToClose"
    case burningFast = "closeToRunningOut"
    case useItOrLoseIt
}

extension PaceMilestone {
    var settingKey: String { "jackinusage.notifications.\(rawValue)" }

    var isPace: Bool { self == .burningFast }

    var isLevel: Bool { self == .critical || self == .warning }

    var notificationTitle: String {
        switch self {
        case .critical: return String(localized: "Critical")
        case .warning: return String(localized: "Warning")
        case .burningFast: return String(localized: "Burning Fast")
        case .useItOrLoseIt: return String(localized: "Use It or Lose It")
        }
    }

    func body(_ limits: PriorityLimits) -> String {
        switch self {
        case .critical: return String(localized: "\(limits.critical)% or less left for this window.")
        case .warning: return String(localized: "\(limits.warning)% or less left for this window.")
        case .burningFast: return String(localized: "May run out before the limit resets.")
        case .useItOrLoseIt: return String(localized: "Spend it before its deadline.")
        }
    }
}

struct NotificationState: Equatable, Sendable {
    var resetsAt: Date?
    var firedMilestones: Set<PaceMilestone> = []
    var wasRunningOut = false
    var previousSeverity: WidgetData.MeterSeverity = .normal
    var primed: Bool = false
}

enum PaceNotificationLogic {
    struct Transition: Equatable {
        var fire: [PaceMilestone]
        var newState: NotificationState
    }

    static func transitions(
        state: WidgetData.MeterState,
        severity: WidgetData.MeterSeverity,
        resetsAt: Date?,
        previous: NotificationState,
        now: Date
    ) -> Transition {
        var next = carriedOver(previous, resetsAt: resetsAt, now: now)
        let isRunningOut = state == .runningOut || state == .spent

        if state == .noData {
            return Transition(fire: [], newState: next)
        }

        if !next.primed {
            next.primed = true
            next.wasRunningOut = isRunningOut
            next.previousSeverity = severity
            next.firedMilestones = []
            return Transition(fire: [], newState: next)
        }

        var fire: [PaceMilestone] = []
        func candidate(_ milestone: PaceMilestone) {
            if !next.firedMilestones.contains(milestone) { fire.append(milestone) }
        }

        if state != .unpaced {
            if isRunningOut, !next.wasRunningOut { candidate(.burningFast) }
            if state == .healthy { next.firedMilestones.remove(.burningFast) }
            next.wasRunningOut = isRunningOut
        }

        if severity == .critical, next.previousSeverity != .critical { candidate(.critical) }
        if severity != .normal, next.previousSeverity == .normal { candidate(.warning) }
        if severity != .critical { next.firedMilestones.remove(.critical) }
        if severity == .normal { next.firedMilestones.remove(.warning) }
        next.previousSeverity = severity

        return Transition(fire: fire, newState: next)
    }

    static func carriedOver(_ previous: NotificationState, resetsAt: Date?, now: Date) -> NotificationState {
        var next = previous
        if resetWindowAdvanced(resetsAt: resetsAt, previousReset: previous.resetsAt, now: now) {
            next.firedMilestones = []
            next.previousSeverity = .normal
            next.wasRunningOut = false
        }
        next.resetsAt = resetsAt ?? previous.resetsAt
        return next
    }

    static let resetWindowJitterTolerance: TimeInterval = 1

    static func resetWindowAdvanced(resetsAt: Date?, previousReset: Date?, now: Date) -> Bool {
        guard let resetsAt else { return false }
        guard let previousReset else { return true }
        return previousReset <= now && resetsAt.timeIntervalSince(previousReset) > resetWindowJitterTolerance
    }
}
