// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

extension EnvironmentValues {
    @Entry var accountConcealment = AccountConcealment.off
}

extension View {
    func concealingAccountName(of provider: Provider) -> some View {
        modifier(AccountNameConcealment(isNamed: provider.labelBesideName != nil))
    }

    func accountNameStyle(of provider: Provider) -> some View {
        truncationMode(provider.isNamedByEmail ? .middle : .tail).concealingAccountName(of: provider)
    }
}

private struct AccountNameConcealment: ViewModifier {
    let isNamed: Bool
    @Environment(\.accountConcealment) private var accountConcealment

    func body(content: Content) -> some View {
        let conceals = isNamed && accountConcealment.blursNames
        content
            .blur(radius: conceals ? 4 : 0)
            .accessibilityHidden(conceals)
    }
}
