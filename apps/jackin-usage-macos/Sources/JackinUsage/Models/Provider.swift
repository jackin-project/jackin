// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation

extension Account {
    var provider: Provider {
        Provider(
            id: cardID,
            kind: kind,
            rawProviderSlug: rawProviderSlug,
            accountLabel: label,
            customDisplayName: customProviderName
        )
    }
}

struct Provider: Identifiable, Hashable {
    let id: String
    let kind: ProviderKind
    var rawProviderSlug: String? = nil
    var accountLabel: String? = nil
    var badge: String? = nil
    var customDisplayName: String? = nil

    var displayName: String { customDisplayName ?? kind.displayName }
    var familyID: String { kind == .other ? "other:\(displayName)" : kind.rawValue }
    var icon: String { kind.rawValue }
    var providerSlug: String { rawProviderSlug ?? kind.jackinID ?? kind.rawValue }

    var accountName: String {
        guard let accountLabel, !accountLabel.isEmpty else { return displayName }
        return accountLabel
    }

    var fullName: String {
        guard let label = labelBesideName else { return displayName }
        return "\(displayName) · \(label)"
    }

    func accessibleName(under concealment: AccountConcealment) -> String {
        concealment.blursNames ? displayName : fullName
    }

    var labelBesideName: String? {
        guard let accountLabel, !accountLabel.isEmpty,
              accountLabel.caseInsensitiveCompare(displayName) != .orderedSame else { return nil }
        return accountLabel
    }
}
