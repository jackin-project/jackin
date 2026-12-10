// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct AccountListView: View {
    @Environment(LayoutStore.self) private var layout
    @Environment(PopoverState.self) private var popover
    @Binding var reorderLift: ReorderLift?
    let frameStore: ReorderFrameStore

    var body: some View {
        let providers = directProviders
        VStack(spacing: PanelMetrics.sectionSpacing) {
            if providers.isEmpty {
                ContentUnavailableView {
                    Label("No Accounts", systemImage: "person.crop.circle")
                } actions: {
                    Button("Connect Account") { popover.showsConnectSheet = true }
                }
            } else {
                VStack(spacing: 0) {
                    ForEach(providers) { provider in
                        accountRow(provider)
                    }
                }
                .cardSurface()
            }
        }
        .animation(Motion.spring, value: providers.map(\.id))
    }

    private var directProviders: [Provider] {
        layout.orderedProviders()
    }

    private func accountRow(_ provider: Provider) -> some View {
        AccountListRow(
            provider: provider,
            grip: { ReorderGrip().highPriorityGesture(accountDragGesture(for: provider)) },
            onOpen: { popover.customizeProviderID = provider.id }
        )
        .opacity(reorderLift?.id == provider.id ? 0 : 1)
        .reorderFrame(id: provider.id)
    }

    private func accountDragGesture(for provider: Provider) -> some Gesture {
        reorderDragGesture(
            id: provider.id,
            frameStore: frameStore,
            lift: $reorderLift,
            preview: { AccountListRow(provider: provider, grip: { ReorderGrip() }).liftedRowSurface() },
            orderedIDs: { directProviders.map(\.id) },
            reorder: { layout.reorderProvider(dragged: provider.id, target: $0) }
        )
    }
}
