// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct Account: Identifiable, Hashable, Sendable {
    let id: UUID
    let kind: ProviderKind
    var label: String

    var cardID: String {
        "\(kind.rawValue)@\(id.uuidString.lowercased().prefix(8))"
    }

    init(id: UUID = UUID(), kind: ProviderKind, label: String) {
        self.id = id
        self.kind = kind
        self.label = label
    }
}
