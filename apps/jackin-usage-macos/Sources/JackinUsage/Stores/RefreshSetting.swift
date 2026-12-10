// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

enum RefreshSetting {
    static let interval: TimeInterval = 5 * 60

    static let stalenessThreshold = interval * 2
}
