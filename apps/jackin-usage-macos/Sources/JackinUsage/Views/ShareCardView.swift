// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct ShareCardView: View {
    let family: DashboardFamily
    var plans: [String: String] = [:]
    let appearance: ColorScheme
    var concealment = AccountConcealment.emails

    static let width: CGFloat = 360
    static let inset: CGFloat = 16

    var body: some View {
        ShareCardFrame(appearance: appearance, concealment: concealment) {
            DashboardProviderSection(family: family.concealingLabels(under: concealment, masksNames: true)) { account in
                DashboardAccountRows(account: account, plan: plans[account.id], hasSiblingAccounts: family.accounts.count > 1)
            }
        }
    }
}

struct UsageBreakdownShareCard: View {
    let provider: Provider
    let breakdown: UsageBreakdown
    var figure = ModelFigure.cost
    let appearance: ColorScheme

    var body: some View {
        ShareCardFrame(appearance: appearance) {
            VStack(alignment: .leading, spacing: DashboardGrid.headerGap) {
                DashboardProviderHeader(provider: provider)
                UsageBreakdownContent(breakdown: breakdown, provider: provider, figure: figure)
                    .padding(DashboardGrid.cardPadding)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .cardSurface()
            }
        }
    }
}

struct PriorityShareCard: View {
    let board: PriorityBoard
    let now: Date
    let appearance: ColorScheme
    var concealment = AccountConcealment.emails

    var body: some View {
        ShareCardFrame(appearance: appearance, concealment: concealment) {
            PriorityBoardList(board: board, now: now)
        }
    }
}

private struct ShareCardFrame<Content: View>: View {
    let appearance: ColorScheme
    var concealment = AccountConcealment.emails
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            content
                .padding(ShareCardView.inset)
            watermarkFooter
        }
        .frame(width: ShareCardView.width, alignment: .topLeading)
        .background(Theme.panelBody)
        .environment(\.drawsLevelsAsShapes, true)
        .environment(\.accountConcealment, concealment)
        .environment(\.colorScheme, appearance)
    }

    private var watermarkFooter: some View {
        HStack(spacing: 6) {
            Image(nsImage: ProviderMarks.image(for: "jackinusage", side: 16, inset: 0))
                .renderingMode(.template)
            Text("Jackin Usage")
                .font(.system(size: 13, weight: .semibold))
            Spacer(minLength: 8)
            Text("Your AI Limits at a Glance")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
        }
        .padding(.horizontal, ShareCardView.inset)
        .frame(maxWidth: .infinity, minHeight: 40)
        .background(Theme.cardFill)
        .overlay(alignment: .top) { Rectangle().fill(.separator).frame(height: 0.5) }
    }
}
