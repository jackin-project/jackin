// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct RateLimitResetsDetail: View {
    let data: WidgetData
    var grants: [ResetGrantRow] = []
    var onRedeem: ((Int) -> Void)?

    @State private var hoveredNumber: Int?

    private static let width: CGFloat = 250

    private var content: Content {
        Self.content(count: data.resetCreditCount, expiries: data.expiriesAt, grants: grants)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            switch content {
            case .timeline(let entries): timeline(entries)
            case .unknownExpiries(let count): unknownExpiriesState(count)
            case .empty: emptyState
            }
        }
        .padding(.horizontal, 14)
        .frame(width: Self.width)
        .fixedSize(horizontal: false, vertical: true)
    }

    private var emptyState: some View {
        VStack(spacing: 8) {
            Image(systemName: "clock.badge.xmark")
                .font(.system(size: 20))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text("You have no rate limit resets")
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 8)
    }

    private func unknownExpiriesState(_ count: Int) -> some View {
        VStack(spacing: 8) {
            Image(systemName: "clock.badge.questionmark")
                .font(.system(size: 20))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text("\(count) available")
                .font(.callout)
                .foregroundStyle(.primary)
            Text("Expiry times unavailable")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 8)
    }

    private func timeline(_ entries: [Entry]) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ForEach(entries, id: \.key) { entry in
                let isFirst = entry.id == 0
                let isLast = entry.id == entries.count - 1
                HStack(alignment: .top, spacing: 10) {
                    rail(for: entry, isFirst: isFirst, isLast: isLast, dotCenterY: firstLineCenterY)
                    row(entry)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
    }

    private func rail(for entry: Entry, isFirst: Bool, isLast: Bool, dotCenterY: CGFloat) -> some View {
        ZStack(alignment: .top) {
            VStack(spacing: 0) {
                Rectangle().fill(.quaternary).frame(width: 1.5).frame(height: dotCenterY)
                    .opacity(isFirst ? 0 : 1)
                Rectangle().fill(.quaternary).frame(width: 1.5).frame(maxHeight: .infinity)
                    .opacity(isLast ? 0 : 1)
            }
            numberedDot(entry).padding(.top, dotCenterY - 9)
        }
        .frame(width: 18)
        .accessibilityHidden(true)
    }

    private func numberedDot(_ entry: Entry) -> some View {
        ZStack {
            Circle().fill(Theme.severityColor(entry.severity)).frame(width: 18, height: 18)
            Text("\(entry.number)")
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(.white)
        }
    }

    private let nodeTopPadding: CGFloat = 5
    private let firstLineHeight: CGFloat = 20
    private var firstLineCenterY: CGFloat { nodeTopPadding + firstLineHeight / 2 }

    private func row(_ entry: Entry) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Text(entry.grant.map { $0.kind.capitalized } ?? entry.expiry)
                    .font(.callout)
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                Spacer(minLength: 8)
                trailing(entry)
            }
            .frame(height: firstLineCenterY * 2)
            if entry.grant != nil {
                Text(entry.expiry)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .padding(.bottom, 4)
            }
        }
        .opacity(entry.grant.map { $0.status == .ready ? 1 : 0.45 } ?? 1)
        .contentShape(Rectangle())
        .onHover { hoveredNumber = $0 ? entry.number : nil }
        .accessibilityElement(children: .combine)
        .accessibilityLabel(entry.accessibilityLabel)
        .accessibilityAction(named: Text("Redeem in Terminal")) {
            if let grant = entry.grant, grant.status == .ready { onRedeem?(grant.number) }
        }
    }

    @ViewBuilder
    private func trailing(_ entry: Entry) -> some View {
        if let grant = entry.grant, grant.status == .ready, let onRedeem, hoveredNumber == grant.number {
            Button("Redeem in Terminal") { onRedeem(grant.number) }
                .controlSize(.small)
        } else {
            Text(entry.grant?.status.word ?? entry.countdown ?? String(localized: "Expiring"))
                .font(.callout)
                .foregroundStyle(.secondary)
                .monospacedDigit()
                .fixedSize(horizontal: true, vertical: false)
        }
    }
}
