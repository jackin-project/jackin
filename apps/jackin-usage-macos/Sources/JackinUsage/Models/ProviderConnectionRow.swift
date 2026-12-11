// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct ProviderConnectionRow: Identifiable, Equatable, Sendable {
    let kind: ProviderKind
    let accountCount: Int

    var id: String { kind.rawValue }
    var name: String { kind.displayName }

    var badge: String {
        switch accountCount {
        case ..<1: String(localized: "Not connected")
        case 1: String(localized: "1 account")
        default: String(localized: "\(accountCount) accounts")
        }
    }

    static func rows(accounts: [Account]) -> [ProviderConnectionRow] {
        let counts = Dictionary(grouping: accounts, by: \.kind).mapValues(\.count)
        return ProviderKind.connectable.map { ProviderConnectionRow(kind: $0, accountCount: counts[$0] ?? 0) }
    }
}
