// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

@MainActor
final class QuotaNotificationEvaluator {
    private var notificationState: [String: NotificationState] = [:]
    private var spendPrimed = false
    private var spendFired: Set<SpendWindow> = []
    private let post: @MainActor (String, String, String, String) async -> Bool

    init(
        post: @escaping @MainActor (String, String, String, String) async -> Bool = { idPrefix, title, subtitle, body in
            await AppNotifications.shared.post(idPrefix: idPrefix, title: title, subtitle: subtitle, body: body)
        }
    ) {
        self.post = post
    }

    func evaluate(
        _ descriptors: [WidgetDescriptor],
        data: (WidgetDescriptor) -> WidgetData,
        isOn: (PaceMilestone) -> Bool,
        now: Date,
        providerName: @MainActor (String) -> String,
        scrubber: AccountScrubber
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
                    ? await deliver(milestone, data: data, providerID: descriptor.providerID, providerName: providerName, scrubber: scrubber)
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

    func evaluateSpend(
        _ allSpend: SpendFirst, lead: TimeInterval, isOn: Bool, now: Date, scrubber: AccountScrubber
    ) async {
        guard !allSpend.isEmpty else { return }
        let spend = allSpend.concealing(scrubber)
        let eligible = spend.imminent(within: lead, now: now)
        guard spendPrimed else {
            spendPrimed = true
            spendFired = Set(eligible.map(\.window))
            return
        }
        spendFired.formIntersection(spend.rows.map(\.window))
        guard isOn else { return }
        for row in eligible where !spendFired.contains(row.window) {
            let subtitle = [row.providerName, row.accountLabel].filter { !$0.isEmpty }.joined(separator: " ")
            let delivered = await post(
                "spend.\(row.account.uuidString)", PaceMilestone.useItOrLoseIt.notificationTitle,
                subtitle, "\(row.spendable) · \(row.deadline)"
            )
            if delivered { spendFired.insert(row.window) }
        }
    }

    private func deliver(
        _ milestone: PaceMilestone,
        data: WidgetData,
        providerID: String,
        providerName: @MainActor (String) -> String,
        scrubber: AccountScrubber
    ) async -> Bool {
        let subtitle = scrubber.scrub("\(providerName(providerID)) \(data.title)")
        return await post(
            "\(providerID).\(milestone.rawValue)", milestone.notificationTitle, subtitle, scrubber.scrub(milestone.body(data.priorityLimits))
        )
    }
}
