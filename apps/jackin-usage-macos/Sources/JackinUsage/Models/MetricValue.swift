// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct MetricValue: Hashable, Sendable, Codable {
    var number: Double
    var kind: MetricKind
    var label: String?
    var currencyCode: String?

    init(number: Double, kind: MetricKind, label: LocalizedStringResource? = nil, currencyCode: String? = nil) {
        self.init(number: number, kind: kind, englishLabel: label?.key, currencyCode: currencyCode)
    }

    init(number: Double, kind: MetricKind, englishLabel: String?, currencyCode: String? = nil) {
        self.number = number
        self.kind = kind
        self.label = englishLabel
        self.currencyCode = currencyCode
    }
}
