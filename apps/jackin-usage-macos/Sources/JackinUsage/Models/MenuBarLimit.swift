// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum MenuBarLimit: String, Codable, Hashable, Sendable, CaseIterable {
    case upToOne
    case upToTwo
    case upToThree
    case upToFour
    case upToFive
    case all

    var count: Int? {
        switch self {
        case .upToOne: 1
        case .upToTwo: 2
        case .upToThree: 3
        case .upToFour: 4
        case .upToFive: 5
        case .all: nil
        }
    }

    var label: String {
        count?.formatted() ?? String(localized: "All")
    }
}
