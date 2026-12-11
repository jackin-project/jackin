// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct BalancedLines: Layout {
    var maxWidth: CGFloat = .infinity

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let text = subviews.first else { return .zero }
        let natural = text.sizeThatFits(.unspecified)
        let offered = min(proposal.width ?? .infinity, maxWidth)
        guard offered.isFinite, natural.width > offered else { return natural }
        func height(_ width: CGFloat) -> CGFloat { text.sizeThatFits(ProposedViewSize(width: width, height: nil)).height }
        let lines = height(offered)
        var tooNarrow: CGFloat = 0
        var fits = offered
        while fits - tooNarrow > 1 {
            let mid = (tooNarrow + fits) / 2
            if height(mid) > lines {
                tooNarrow = mid
            } else {
                fits = mid
            }
        }
        return text.sizeThatFits(ProposedViewSize(width: fits.rounded(.up), height: nil))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let size = sizeThatFits(proposal: ProposedViewSize(bounds.size), subviews: subviews, cache: &cache)
        subviews.first?.place(at: CGPoint(x: bounds.midX, y: bounds.midY), anchor: .center, proposal: ProposedViewSize(size))
    }
}
