// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

struct Account: Identifiable, Hashable, Sendable {
    let id: UUID
    let kind: ProviderKind
    let rawProviderSlug: String
    var label: String
    var customProviderName: String?

    var cardID: String {
        "\(kind.rawValue)@\(id.uuidString.lowercased())"
    }

    init(
        id: UUID = UUID(),
        kind: ProviderKind,
        rawProviderSlug: String? = nil,
        label: String,
        customProviderName: String? = nil
    ) {
        self.id = id
        self.kind = kind
        self.rawProviderSlug = rawProviderSlug ?? kind.jackinID ?? kind.rawValue
        self.label = label
        self.customProviderName = customProviderName
    }
}
