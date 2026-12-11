// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

extension View {
    func hoverHighlight(_ isLit: Bool) -> some View {
        background {
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(.quaternary)
                .padding(.horizontal, -6)
                .padding(.vertical, -2)
                .opacity(isLit ? 1 : 0)
        }
        .animation(.easeOut(duration: 0.12), value: isLit)
    }
}
