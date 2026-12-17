// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

@MainActor
final class QuotaNotificationEvaluator {
    private var notificationState: [String: NotificationState] = [:]
    private var spendPrimed = false
    private var spendFired: Set<SpendWindow> = []
    private let post: @MainActor (String, @MainActor () -> NotificationText?) async -> Bool

    init(
        post: @escaping @MainActor (String, @MainActor () -> NotificationText?) async -> Bool = { idPrefix, compose in
            await AppNotifications.shared.post(idPrefix: idPrefix, compose: compose)
        }
    ) {
        self.post = post
    }

    func evaluate(
        _ descriptors: [WidgetDescriptor],
        data: (WidgetDescriptor) -> WidgetData,
        isOn: (PaceMilestone) -> Bool,
        now: Date,
        subtitle: @MainActor (WidgetDescriptor) -> String
    ) async {
        let metrics = descriptors.map { ($0, data($0)) }.filter { $0.1.isBounded }
        var nextState: [String: NotificationState] = [:]
        for (descriptor, data) in metrics {
            let key = descriptor.id
            let state = data.meterState(now: now)
            let previous = notificationState[key] ?? NotificationState()
            let result = PaceNotificationLogic.transitions(
                state: state,
                severity: data.severity,
                resetsAt: data.resetsAt,
                previous: previous,
                now: now
            )
            var next = result.newState
            var paceDelivered = false
            var levelDelivered = false
            for milestone in result.fire {
                if levelDelivered, milestone.isLevel {
                    next.firedMilestones.insert(milestone)
                    continue
                }
                let delivered = isOn(milestone)
                    ? await deliver(milestone, data: data, descriptor: descriptor, subtitle: subtitle)
                    : false
                if delivered {
                    if milestone.isPace { paceDelivered = true }
                    if milestone.isLevel { levelDelivered = true }
                    next.firedMilestones.insert(milestone)
                }
            }
            let held = PaceNotificationLogic.carriedOver(previous, resetsAt: data.resetsAt, now: now)
            if result.fire.contains(where: \.isPace) && !paceDelivered {
                next.wasRunningOut = held.wasRunningOut
            }
            if result.fire.contains(where: \.isLevel) && !levelDelivered {
                next.previousSeverity = held.previousSeverity
            }
            if !result.fire.isEmpty {
                AppLog.debug(.notifications, "\(key): running out \(previous.wasRunningOut) -> \(next.wasRunningOut), fired \(result.fire.map(\.rawValue)), delivered pace=\(paceDelivered) level=\(levelDelivered)")
            }
            nextState[key] = next
        }
        notificationState = nextState
    }

    func evaluateSpend(_ current: @MainActor () -> SpendFirst, lead: TimeInterval, isOn: Bool, now: Date) async {
        let spend = current()
        guard !spend.isEmpty else { return }
        let eligible = spend.imminent(within: lead, now: now)
        guard spendPrimed else {
            spendPrimed = true
            spendFired = Set(eligible.map(\.window))
            return
        }
        spendFired = spendFired.filter { $0.deadlineAt > now }
        guard isOn else { return }
        for window in eligible.map(\.window) where !spendFired.contains(window) {
            let delivered = await post("spend.\(window.account.uuidString)") {
                current().rows.first { $0.window == window }.map { row in
                    NotificationText(
                        title: PaceMilestone.useItOrLoseIt.notificationTitle,
                        subtitle: [row.providerName, row.accountLabel].filter { !$0.isEmpty }.joined(separator: " "),
                        body: "\(row.spendable) · \(row.spendDeadline)"
                    )
                }
            }
            if delivered { spendFired.insert(window) }
        }
    }

    private func deliver(
        _ milestone: PaceMilestone,
        data: WidgetData,
        descriptor: WidgetDescriptor,
        subtitle: @MainActor (WidgetDescriptor) -> String
    ) async -> Bool {
        await post("\(descriptor.providerID).\(milestone.rawValue)") {
            NotificationText(title: milestone.notificationTitle, subtitle: subtitle(descriptor), body: milestone.body(data.priorityLimits))
        }
    }
}

struct NotificationText: Equatable, Sendable {
    let title: String
    let subtitle: String
    let body: String
}
