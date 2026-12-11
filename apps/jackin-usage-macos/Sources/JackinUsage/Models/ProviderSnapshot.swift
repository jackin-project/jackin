// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct ProviderSnapshot: Hashable, Sendable, Codable {
    let providerID: String
    let displayName: String
    var plan: String?
    var lines: [MetricLine]
    var usageBreakdowns: [String: UsageBreakdown]?
    var lineTitles: [String: String]?
    var notice: String?
    var refreshedAt: Date

    init(
        providerID: String,
        displayName: String,
        plan: String? = nil,
        lines: [MetricLine],
        notice: String? = nil,
        refreshedAt: Date = Date()
    ) {
        self.providerID = providerID
        self.displayName = displayName
        self.plan = plan
        self.lines = lines
        self.notice = notice
        self.refreshedAt = refreshedAt
    }

    func line(label: String) -> MetricLine? {
        lines.first { $0.label == label }
    }

    var staleAt: Date { refreshedAt.addingTimeInterval(RefreshSetting.stalenessThreshold) }

    func isStale(at date: Date, threshold: TimeInterval = RefreshSetting.stalenessThreshold) -> Bool {
        date >= refreshedAt.addingTimeInterval(threshold)
    }

    init(provider: Provider, plan: String?, lines: [MetricLine], notice: String? = nil, refreshedAt: Date = Date()) {
        self.init(providerID: provider.id, displayName: provider.displayName, plan: plan, lines: lines, notice: notice,
                  refreshedAt: refreshedAt)
    }
}

struct RefreshFailure: Error, Hashable, Sendable {
    var message: String
    var logMessage: String

    init(message: String, logMessage: String) {
        self.message = message
        self.logMessage = logMessage
    }

    init(_ message: LocalizedStringResource) {
        self.init(message: String(localized: message), logMessage: message.english)
    }
}
