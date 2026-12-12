// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import KeyboardShortcuts
import SwiftUI

class MenuBarPanel: NSPanel {
    static let cornerRadius: CGFloat = 20

    init(contentRect: NSRect) {
        super.init(
            contentRect: contentRect,
            styleMask: [.borderless, .nonactivatingPanel, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        isOpaque = false
        backgroundColor = .clear
        guard let frameView = contentView?.superview else { return }
        frameView.wantsLayer = true
        frameView.layer?.cornerRadius = Self.cornerRadius
        frameView.layer?.cornerCurve = .continuous
        frameView.layer?.masksToBounds = true
    }

    var onDismiss: (() -> Void)?

    func host(_ view: NSHostingView<some View>) {
        guard let contentView else { return }
        view.sizingOptions = []
        view.layerContentsRedrawPolicy = .duringViewResize
        view.frame = contentView.bounds
        view.autoresizingMask = [.width, .height]
        contentView.addSubview(view)
    }

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    override func makeKeyAndOrderFront(_ sender: Any?) {
        let configuredLevel = level
        super.makeKeyAndOrderFront(sender)
        level = configuredLevel
    }

    override func sendEvent(_ event: NSEvent) {
        if !isKeyWindow, attachedSheet == nil,
           [.leftMouseDown, .rightMouseDown, .otherMouseDown].contains(event.type) {
            makeKey()
        }
        super.sendEvent(event)
    }

    override func makeFirstResponder(_ responder: NSResponder?) -> Bool {
        if let recorder = responder as? KeyboardShortcuts.RecorderCocoa, !recorder.isEnabled { return false }
        return super.makeFirstResponder(responder)
    }

    func clearStrayFocus() {
        let recording = (firstResponder as? NSTextView)?.delegate is KeyboardShortcuts.RecorderCocoa
        guard recording || !(firstResponder is NSText) else { return }
        _ = makeFirstResponder(nil)
    }
}

@MainActor
final class StatusItemController: NSObject {
    private let container: AppContainer
    private let statusItem: NSStatusItem
    private var stripGate = StripGate()
    private var priorityTick: Task<Void, Never>?
    private var stripWidth: CGFloat = 0
    private var placementTask: Task<Void, Never>?
    private let panel: MenuBarPanel
    private let heightController: PanelHeightController
    private lazy var outsideClickMonitor = PanelOutsideClickMonitor(
        panel: panel,
        statusItem: statusItem,
        isMorphing: { [weak self] in self?.heightController.isMorphing ?? false },
        onInsidePanelClick: { [weak self] in self?.panel.clearStrayFocus() },
        onDismiss: { [weak self] in self?.hidePanel() }
    )
    private let host: NSHostingView<AnyView>

    init(container: AppContainer) {
        self.container = container
        let statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        self.statusItem = statusItem

        let host = NSHostingView(
            rootView: AnyView(
                DashboardView()
                    .reduceAnimationsWhenRequested()
                    .jackinUsageEnvironment(container)
            )
        )
        self.host = host

        let panel = MenuBarPanel(contentRect: NSRect(
            x: 0,
            y: 0,
            width: PanelMetrics.width,
            height: PanelHeightController.defaultHeight
        ))
        self.panel = panel
        self.heightController = PanelHeightController(
            panel: panel,
            currentPage: { PanelPage(container.popover.screen, tab: container.popover.dashboardTab) }
        )

        super.init()

        configurePanel()
        configureStatusItem()
        updateImage()

        KeyboardShortcuts.onKeyUp(for: .togglePopover) { [weak self] in
            AppLog.info(.statusItem, "Global shortcut fired; toggling popover")
            self?.togglePopover()
        }

        panel.onDismiss = { [weak self] in
            self?.hidePanel()
        }
        AppNotifications.shared.registerAsDelegate { [weak self] in
            guard let self else { return }
            container.popover.showDashboard(on: .allUsage)
            if panel.isVisible {
                panel.makeKeyAndOrderFront(nil)
                statusItem.button?.highlight(true)
            } else {
                showPanel(dashboardTab: .allUsage)
            }
        }

        heightController.installBridge()

        AppLog.info(.statusItem, "Status item ready (button: \(self.statusItem.button != nil), shortcut: \(KeyboardShortcuts.getShortcut(for: .togglePopover)?.description ?? "none"))")
    }

    private func configurePanel() {
        panel.level = .popUpMenu
        panel.hidesOnDeactivate = false
        panel.hasShadow = true
        panel.isMovable = false
        panel.animationBehavior = .none
        panel.isReleasedWhenClosed = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]

        panel.host(host)
    }

    private func configureStatusItem() {
        guard let button = statusItem.button else { return }
        button.target = self
        button.action = #selector(statusButtonClicked)
        button.sendAction(on: [.leftMouseUp, .rightMouseUp])
        let center = NotificationCenter.default
        for name in [NSWindow.didMoveNotification, NSWindow.didResizeNotification, NSWindow.didChangeScreenNotification] {
            center.addObserver(self, selector: #selector(schedulePlacement(_:)), name: name, object: button.window)
        }
        center.addObserver(self, selector: #selector(schedulePlacement(_:)),
                           name: NSApplication.didChangeScreenParametersNotification, object: nil)
        stripWidth = availableStripWidth
    }

    @objc private func schedulePlacement(_ notification: Notification) {
        placementTask?.cancel()
        placementTask = Task { @MainActor [weak self] in
            do { try await Task.sleep(for: .milliseconds(180)) } catch { return }
            guard let self else { return }
            let width = availableStripWidth
            guard width != stripWidth else { return }
            stripWidth = width
            showStrip()
        }
    }

    private var availableStripWidth: CGFloat {
        guard let window = statusItem.button?.window, let screen = window.screen else { return 0 }
        return MenuBarStripLayout.availableWidth(
            rightEdge: window.frame.maxX, screen: screen.frame, rightOfNotch: screen.auxiliaryTopRightArea
        )
    }

    struct StripGate {
        private var shown: MenuBarContent?

        mutating func show(_ content: MenuBarContent, using show: (MenuBarContent) -> Void) {
            guard content != shown else { return }
            shown = content
            show(content)
        }
    }

    private func updateImage() {
        withObservationTracking {
            showStrip()
        } onChange: { [weak self] in
            Task { @MainActor [weak self] in
                if self?.container.hideFromScreenShare.isConcealing == false {
                    try? await Task.sleep(for: .milliseconds(50))
                }
                self?.updateImage()
            }
        }
        priorityTick?.cancel()
        guard container.layout.menuBarPriorityOnly, !container.hideFromScreenShare.isConcealing else { return }
        priorityTick = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(30), tolerance: .seconds(1))
                guard !Task.isCancelled, let self else { return }
                self.showStrip()
            }
        }
    }

    private func showStrip() {
        let items = container.hideFromScreenShare.isConcealing ? [] : container.dataStore.concealed.menuBarItems(using: container.layout)
        let content = MenuBarContent(items: items, availableWidth: stripWidth)
        stripGate.show(content) { content in
            statusItem.button?.image = MenuBarStripRenderer.image(for: content) ?? MenuBarStripRenderer.appIcon
        }
    }

    @objc private func statusButtonClicked() {
        let event = NSApp.currentEvent
        let isContextClick = event?.type == .rightMouseUp
            || event?.modifierFlags.contains(.control) == true
        if isContextClick {
            showContextMenu()
        } else {
            togglePopover()
        }
    }

    private func showContextMenu() {
        if panel.isVisible { hidePanel() }

        let menu = NSMenu()
        let settings = menu.addItem(withTitle: String(localized: "Settings"), action: #selector(openSettings), keyEquivalent: ",")
        settings.target = self
        settings.image = NSImage(systemSymbolName: "gearshape", accessibilityDescription: nil)
        menu.addItem(.separator())
        let quit = menu.addItem(withTitle: String(localized: "Quit Jackin Usage"), action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        quit.target = NSApp
        quit.image = NSImage(systemSymbolName: "power", accessibilityDescription: nil)

        statusItem.menu = menu
        statusItem.button?.performClick(nil)
        statusItem.menu = nil
    }

    @objc private func openSettings() {
        container.popover.screen = .settings
        if !panel.isVisible {
            showPanel()
        }
    }

    func presentPanel() {
        if !panel.isVisible {
            showPanel()
        }
    }

    func togglePopover() {
        if panel.isVisible {
            hidePanel()
        } else {
            showPanel()
        }
    }

    private func showPanel(dashboardTab: DashboardTab = .preferred()) {
        guard let button = statusItem.button, let buttonWindow = button.window else {
            AppLog.error(.statusItem, "Cannot show panel: status item has no button")
            return
        }
        let buttonRectOnScreen = buttonWindow.convertToScreen(button.convert(button.bounds, to: nil))
        heightController.prepareForOpening(below: buttonRectOnScreen, page: PanelPage(container.popover.screen, tab: dashboardTab))
        container.popover.show(dashboardTab: dashboardTab)

        host.layoutSubtreeIfNeeded()

        panel.makeKeyAndOrderFront(nil)
        panel.clearStrayFocus()
        button.highlight(true)
        outsideClickMonitor.start()
    }

    private func hidePanel() {
        HoverTooltips.dismissAll()
        HoverPopoverState.dismissAll()
        ReducedMotionPopoverController.dismissAll()
        panel.clearStrayFocus()
        heightController.saveBeforeClosing()
        container.popover.popoverShown = false
        panel.orderOut(nil)
        outsideClickMonitor.stop()
        statusItem.button?.highlight(false)
        heightController.finishClosing()
    }
}

extension View {
    func jackinUsageEnvironment(_ container: AppContainer) -> some View {
        environment(container)
            .environment(container.layout)
            .environment(container.dataStore)
            .environment(container.popover)
            .environment(container.details)
    }
}
