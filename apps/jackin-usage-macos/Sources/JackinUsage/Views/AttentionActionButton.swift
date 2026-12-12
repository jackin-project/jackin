// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import SwiftUI

struct AttentionActionButton: View {
    let attention: AccountAttention
    var runner: (any TerminalActionRunning)?
    var onRefresh: ((String) -> Void)?
    var onTerminalAction: (@MainActor (TerminalAction) -> Void)?
    var onFailure: @MainActor (TerminalActionFailure) -> Void = { _ in }

    @ViewBuilder
    var body: some View {
        if let title = attention.actionTitle {
            switch attention.action {
            case .terminal(let action)?:
                if let runner {
                    Button(title) {
                        if let onTerminalAction {
                            onTerminalAction(action)
                        } else {
                            runner.start(action, onFailure: onFailure)
                        }
                    }
                        .controlSize(.small)
                        .disabled(!runner.isAvailable)
                }
            case .refresh(let providerID)?:
                if let onRefresh {
                    Button(title) { onRefresh(providerID) }
                        .controlSize(.small)
                }
            case nil:
                EmptyView()
            }
        }
    }
}
