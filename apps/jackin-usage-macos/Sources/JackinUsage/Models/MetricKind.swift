// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum MetricKind: String, Hashable, Sendable, Codable {
    case percent
    case dollars
    case count
}

extension MetricKind {
    var displaySteps: Double {
        switch self {
        case .percent: 1
        case .count: 10
        case .dollars: 100
        }
    }
}
