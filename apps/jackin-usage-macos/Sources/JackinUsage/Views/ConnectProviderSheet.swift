// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

struct ConnectProviderSheet: View {
    @Environment(AppContainer.self) private var container
    @Environment(\.dismiss) private var dismiss
    @Environment(\.accountConcealment) private var accountConcealment

    @State private var failure: String?

    private var runner: TerminalActionRunner { container.terminalRunner }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Connect Account")
                    .font(.headline)
                Spacer(minLength: 8)
                Button("Done") { dismiss() }
                    .keyboardShortcut(.cancelAction)
            }
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(ProviderConnectionRow.rows(accounts: container.accounts)) { row in
                        ProviderConnectionRowView(row: row, runner: runner, failure: $failure)
                    }
                }
                .cardSurface()
            }
            .frame(maxHeight: 360)
            footer
        }
        .padding(PanelMetrics.margin)
        .frame(width: PanelMetrics.width)
    }

    @ViewBuilder
    private var footer: some View {
        if let failure {
            Text(container.scrubber(under: accountConcealment).scrub(failure))
                .font(.system(size: 11))
                .foregroundStyle(Theme.notice)
        } else if !runner.isAvailable {
            Text("jackin is not installed.")
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
        }
    }
}

private struct ProviderConnectionRowView: View {
    let row: ProviderConnectionRow
    let runner: TerminalActionRunner
    @Binding var failure: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                ProviderIcon(id: row.kind.rawValue, side: 18)
                    .accessibilityHidden(true)
                Text(row.name)
                    .font(.system(size: 13))
                Spacer(minLength: 8)
                Text(row.badge)
                    .font(.system(size: 11))
                    .foregroundStyle(.secondary)
            }
            HStack(spacing: 8) {
                Button("Connect in Terminal") {
                    failure = nil
                    runner.start(.connect(row.kind)) { failure = $0.message }
                }
                Button("Copy command") {
                    do throws(TerminalActionFailure) {
                        try runner.copyCommand(for: .connect(row.kind))
                        failure = nil
                    } catch {
                        failure = error.message
                    }
                }
            }
            .controlSize(.small)
            .disabled(!runner.isAvailable)
            .padding(.leading, 26)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, PanelMetrics.controlRowPadding)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
