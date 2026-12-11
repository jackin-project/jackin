// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

struct EmptyDashboardView: View {
    let connectAccount: () -> Void

    var copy: (title: String, message: String) {
        (String(localized: "No Accounts"), String(localized: "Accounts that jackin tracks show up here once they report usage."))
    }

    var body: some View {
        let copy = copy
        VStack(spacing: 0) {
            Image(nsImage: NSApplication.shared.applicationIconImage)
                .resizable()
                .interpolation(.high)
                .scaledToFit()
                .frame(width: 56, height: 56)
                .padding(.bottom, 14)
                .accessibilityHidden(true)

            Text(copy.title)
                .font(.system(size: 19, weight: .semibold))
                .padding(.bottom, 7)
            Text(copy.message)
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: 230)
                .padding(.bottom, 20)

            Button(action: connectAccount) {
                Label("Connect Account", systemImage: "plus")
                    .font(.system(size: 12, weight: .semibold))
                    .padding(.horizontal, 12)
                    .padding(.vertical, 3)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
        }
        .frame(maxWidth: .infinity)
        .padding(.horizontal, 16)
        .padding(.top, 22)
        .padding(.bottom, 26)
        .fixedSize(horizontal: false, vertical: true)
    }
}
