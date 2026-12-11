// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

extension AccountHealth.Acquisition {
    var symbol: String? {
        switch self {
        case .pushStatusLine: "antenna.radiowaves.left.and.right"
        case .browserCapture: "globe"
        case .polledApi, .unknown: nil
        }
    }

    var tooltip: String? {
        switch self {
        case .polledApi: String(localized: "Updated by jackin")
        case .pushStatusLine: String(localized: "Pushed by the Antigravity status line")
        case .browserCapture: String(localized: "Captured through the browser extension (valid 24 h)")
        case .unknown: nil
        }
    }
}
