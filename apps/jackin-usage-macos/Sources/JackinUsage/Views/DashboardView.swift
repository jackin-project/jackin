// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

struct DashboardView: View {
    @State private var hasVisitedSettings = false
    @Environment(AppContainer.self) private var container
    @Environment(LayoutStore.self) private var layout
    @Environment(PopoverState.self) private var popover
    @Environment(\.reduceAnimations) private var reduceAnimations
    @Environment(\.slideClock) private var slideClock
    @State private var reorderLift: ReorderLift?
    @State private var animatedHeight: CGFloat = 0
    @State private var slideStartHeight: CGFloat = 0
    @State private var didEstablishHeight = false
    @State private var measuredIdeal: [PanelPage: CGFloat] = [:]
    @State private var isOpening = false
    @State private var openingSlideID = 0
    @State private var slideProgress: CGFloat = 1
    @State private var animatedSlideID = 0
    @State private var settledSlideID = 0
    @State private var dashboardScrollPosition = ScrollPosition(edge: .top)

    var body: some View {
        @Bindable var popover = popover
        return modeBody
            .frame(width: PanelMetrics.width)
            .frame(maxHeight: .infinity, alignment: .top)
            .background(Theme.panelBody)
            .modifier(PanelHeightModifier(from: slideStartHeight, to: animatedHeight, progress: slideProgress))
            .overlay(alignment: .topLeading) {
                if let reorderLift {
                    ReorderLiftPreview(lift: reorderLift)
                }
            }
            .coordinateSpace(name: ReorderSpace.name)
            .environment(\.accountConcealment, container.dataStore.concealment)
            .sheet(isPresented: $popover.showsConnectSheet) { ConnectProviderSheet() }
            .background(
                PopoverKeyReader { key in
                    switch key {
                    case .escape:
                        return popover.back()
                    case .return:
                        guard popover.screen == .dashboard, !popover.isCustomizingMenuBar else { return popover.back() }
                        popover.toggle(.accounts)
                    case .settings:
                        popover.toggle(.settings)
                    case .undo:
                        if layout.canUndo { withAnimation(Motion.spring) { _ = layout.undo() } }
                    }
                    return true
                }
            )
            .onChange(of: popover.popoverShown) { _, shown in
                if shown {
                    Task { await container.readUsageNow() }
                    Task { await container.details.reloadStale() }
                    if let target = heightTarget(for: popover.screen) { setHeightTarget(target, immediately: true) }
                    isOpening = true
                    openingSlideID = popover.screenSlideID
                    Task { @MainActor in
                        try? await slideClock.sleep(for: .milliseconds(300))
                        isOpening = false
                    }
                } else {
                    resetTransientState()
                }
            }
            .onChange(of: popover.screen) { _, screen in
                reorderLift = nil
                if screen == .settings { hasVisitedSettings = true }
            }
            .onChange(of: popover.isCustomizingMenuBar) { reorderLift = nil }
            .onChange(of: popover.customizeProviderID) { reorderLift = nil }
            .onChange(of: popover.accountsPage) { slideHeightWithPage() }
            .onChange(of: popover.screenSlideID) { _, id in
                guard id != 0 else { return }
                if popover.popoverShown, id != openingSlideID { isOpening = false }
                if reduceAnimations {
                    animatedSlideID = id
                    settledSlideID = id
                    slideProgress = 1
                    if let target = heightTarget(for: popover.screen) { setHeightTarget(target, immediately: true) }
                    return
                }
                restartSlideProgress()
                animatedSlideID = id
                let destination = popover.screen
                Task { @MainActor in
                    if let target = heightTarget(for: destination) { setHeightTarget(target) }
                    slideClock.run($slideProgress, to: 1, animation: Motion.navigation) {
                        if popover.screenSlideID == id { settledSlideID = id }
                    }
                }
            }
            .onChange(of: measuredIdeal[PanelPage(popover.screen, tab: popover.dashboardTab)]) { _, _ in
                guard let target = heightTarget(for: popover.screen) else { return }
                setHeightTarget(target, immediately: isOpening)
            }
    }

    private func setHeightTarget(_ target: CGFloat, immediately: Bool = false) {
        defer {
            didEstablishHeight = true
            animatedHeight = target
        }
        let presented = PanelHeightModifier.presented
        guard !immediately, didEstablishHeight, presented.height > 0, presented.progress < 1 else {
            slideStartHeight = target
            return
        }
        slideStartHeight = (presented.height - target * presented.progress) / (1 - presented.progress)
    }

    private func restartSlideProgress() {
        PanelHeightModifier.presented.progress -= 1
        withAnimation(nil) {
            slideProgress = 0
            setHeightTarget(animatedHeight)
        }
    }

    private func slideHeightWithPage() {
        guard !reduceAnimations, !isSliding else { return }
        restartSlideProgress()
        Task { @MainActor in
            slideClock.run($slideProgress, to: 1, animation: Motion.navigation, completion: nil)
        }
    }

    private func resetTransientState() {
        popover.reset()
        hasVisitedSettings = false
        settledSlideID = popover.screenSlideID
        reorderLift = nil
        animatedHeight = 0
        didEstablishHeight = false
        dashboardScrollPosition.scrollTo(edge: .top)
    }

    private var modeBody: some View {
        let pages = slidePages
        let pagerOffset = slideOffset(pages)
        let keepSettings = isSettingsKeptAlive
        let settingsOffset = pages.firstIndex(of: .settings).map { CGFloat($0) * PanelMetrics.width + pagerOffset }
            ?? PanelMetrics.width * 2
        return ZStack(alignment: .topLeading) {
            HStack(alignment: .top, spacing: 0) {
                ForEach(pages, id: \.self) { screen in
                    pagerPage(screen, settingsKeptAlive: keepSettings)
                        .frame(width: PanelMetrics.width)
                        .frame(maxHeight: .infinity, alignment: .top)
                }
            }
            .frame(width: PanelMetrics.width, alignment: .leading)
            .offset(x: pagerOffset)

            if keepSettings {
                screenView(.settings, includeChrome: pages.contains(.settings))
                    .frame(width: PanelMetrics.width)
                    .frame(maxHeight: .infinity, alignment: .top)
                    .offset(x: settingsOffset)
                    .allowsHitTesting(popover.screen == .settings)
                    .accessibilityHidden(popover.screen != .settings)
            }
        }
        .frame(width: PanelMetrics.width, alignment: .leading)
        .animation(nil, value: popover.screenSlideID)
    }

    private var isSettingsKeptAlive: Bool {
        hasVisitedSettings || popover.screen == .settings
    }

    @ViewBuilder
    private func pagerPage(_ screen: PopoverScreen, settingsKeptAlive: Bool) -> some View {
        if screen == .settings && settingsKeptAlive {
            Color.clear
                .allowsHitTesting(false)
        } else {
            screenView(screen)
        }
    }

    private var isSliding: Bool {
        !reduceAnimations && popover.screenSlideID != 0 && popover.screenSlideID != settledSlideID
    }

    private var slidePages: [PopoverScreen] {
        guard isSliding else { return [popover.screen] }
        let from = popover.screenSlideFrom
        let to = popover.screen
        return from.slideRank < to.slideRank ? [from, to] : [to, from]
    }

    private func slideOffset(_ pages: [PopoverScreen]) -> CGFloat {
        guard isSliding, pages.count > 1 else { return 0 }
        let fromOffset = -CGFloat(pages.firstIndex(of: popover.screenSlideFrom) ?? 0) * PanelMetrics.width
        let toOffset = -CGFloat(pages.firstIndex(of: popover.screen) ?? 0) * PanelMetrics.width
        let progress = animatedSlideID == popover.screenSlideID ? slideProgress : 0
        return fromOffset + progress * (toOffset - fromOffset)
    }

    @ViewBuilder
    private func screenView(_ screen: PopoverScreen, includeChrome: Bool = true) -> some View {
        scrollBody(for: screen)
            .onScrollGeometryChange(for: CGFloat.self) { geometry in
                geometry.contentSize.height + geometry.contentInsets.top + geometry.contentInsets.bottom
            } action: { _, height in
                if includeChrome, height > 0 { measuredIdeal[PanelPage(screen, tab: popover.dashboardTab)] = height }
            }
            .panelBars {
                if includeChrome {
                    PopoverTopBar(screen: screen)
                        .animation(pageAnimation, value: popover.accountsPage)
                }
            } bottom: {
                if includeChrome {
                    PopoverFooter(screen: screen)
                }
            }
    }

    private var pageAnimation: Animation? {
        isSliding ? nil : Motion.navigation
    }

    private func heightTarget(for screen: PopoverScreen) -> CGFloat? {
        measuredIdeal[PanelPage(screen, tab: popover.dashboardTab)].map { MenuBarPopover.clampHeight?($0) ?? $0 }
    }

    @ViewBuilder
    private func scrollBody(for screen: PopoverScreen) -> some View {
        switch screen {
        case .dashboard:
            DashboardContentView(reorderLift: $reorderLift, scrollPosition: $dashboardScrollPosition)
        case .accounts:
            AccountsView(reorderLift: $reorderLift, pageAnimation: pageAnimation)
        case .settings:
            SettingsScreen()
        }
    }
}
