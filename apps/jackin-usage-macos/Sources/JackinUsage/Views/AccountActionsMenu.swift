// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

struct AccountActionsCard: View {
    let providerID: String
    let runner: any TerminalActionRunning
    @Binding var failure: String?
    @Environment(WidgetDataStore.self) private var dataStore

    @State private var isRenaming = false
    @State private var label = ""
    @State private var submittedLabel = ""
    @State private var confirmsRemoval = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            VStack(spacing: 0) {
                row("Reconnect", symbol: "arrow.triangle.2.circlepath", action: .reconnect(providerID: providerID))
                row("Replace Key", symbol: "key", action: .replaceKey(providerID: providerID))
                if isRenaming {
                    renameRow
                } else {
                    row("Rename", symbol: "pencil", action: .rename(providerID: providerID, label: "")) { isRenaming = true }
                }
                row("Remove", symbol: "trash", action: .remove(providerID: providerID), destructive: true) { confirmsRemoval = true }
            }
            .cardSurface()
            if let failure {
                Text(dataStore.concealed.actionFailure(failure, naming: [label, submittedLabel]))
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.notice)
                    .padding(.horizontal, 4)
            }
        }
        .confirmationDialog("Remove Account", isPresented: $confirmsRemoval) {
            Button("Remove Account", role: .destructive) { start(.remove(providerID: providerID)) }
        } message: {
            Text("Opens Terminal to remove this account from jackin.")
        }
    }

    private var renameRow: some View {
        HStack(spacing: 8) {
            TextField("Account Name", text: $label)
                .textFieldStyle(.roundedBorder)
                .onSubmit(submitRename)
            Button("Rename", action: submitRename)
                .controlSize(.small)
                .disabled(trimmedLabel.isEmpty || !runner.isAvailable)
            Button("Cancel") { isRenaming = false }
                .controlSize(.small)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, PanelMetrics.controlRowPadding)
    }

    private var trimmedLabel: String { label.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func submitRename() {
        guard !trimmedLabel.isEmpty else { return }
        submittedLabel = trimmedLabel
        start(.rename(providerID: providerID, label: trimmedLabel))
        isRenaming = false
    }

    private func start(_ action: TerminalAction) {
        failure = nil
        runner.start(action) { failure = $0.message }
    }

    private func copyCommand(_ action: TerminalAction) {
        do throws(TerminalActionFailure) {
            try runner.copyCommand(for: action)
            failure = nil
        } catch {
            failure = error.message
        }
    }

    private func row(
        _ title: LocalizedStringKey, symbol: String, action: TerminalAction, destructive: Bool = false,
        perform: (() -> Void)? = nil
    ) -> some View {
        Button(role: destructive ? .destructive : nil) {
            if let perform { perform() } else { start(action) }
        } label: {
            HStack(spacing: 8) {
                Label(title, systemImage: symbol)
                    .foregroundStyle(destructive ? Color.red : Color.primary)
                Spacer(minLength: 8)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, PanelMetrics.controlRowPadding)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(!runner.isAvailable)
        .contextMenu {
            if case .rename = action {
                EmptyView()
            } else {
                Button("Copy command") { copyCommand(action) }
            }
        }
    }
}
