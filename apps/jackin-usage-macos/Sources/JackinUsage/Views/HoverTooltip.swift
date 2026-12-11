// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

extension View {
    func hoverTooltip(_ text: String?) -> some View {
        modifier(HoverTooltipModifier(text: text))
    }
}

@MainActor
private final class TooltipAnchor {
    weak var view: NSView?
    nonisolated init() {}

    var screenRect: NSRect? {
        guard let view, let window = view.window else { return nil }
        return window.convertToScreen(view.convert(view.bounds, to: nil))
    }
}

private struct TooltipAnchorView: NSViewRepresentable {
    let anchor: TooltipAnchor

    private final class PassthroughView: NSView {
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
    }

    func makeNSView(context: Context) -> NSView {
        let view = PassthroughView()
        anchor.view = view
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        anchor.view = nsView
    }
}

private struct HoverTooltipModifier: ViewModifier {
    let text: String?
    @State private var id = UUID()
    @State private var anchor = TooltipAnchor()
    @State private var isHovering = false

    private var resolved: String? {
        guard let text, !text.isEmpty else { return nil }
        return text
    }

    func body(content: Content) -> some View {
        content
            .background { if resolved != nil { TooltipAnchorView(anchor: anchor) } }
            .accessibilityHint(resolved ?? "")
            .onContinuousHover { phase in
                switch phase {
                case .active:
                    isHovering = true
                    syncPresenter()
                case .ended:
                    isHovering = false
                    TooltipPresenter.shared.exit(id: id)
                }
            }
            .onChange(of: resolved) { syncPresenter() }
            .onDisappear {
                isHovering = false
                TooltipPresenter.shared.exit(id: id)
            }
    }

    private func syncPresenter() {
        guard isHovering else { return }
        if let resolved {
            TooltipPresenter.shared.enter(id: id, text: resolved, anchor: anchor)
        } else {
            TooltipPresenter.shared.exit(id: id)
        }
    }
}

@MainActor
private final class TooltipPresenter {
    static let shared = TooltipPresenter()

    private struct Target {
        let text: String
        let anchor: TooltipAnchor
    }

    private var active: [UUID: Target] = [:]
    private var shownID: UUID?
    private(set) var shownText: String?
    private var pendingID: UUID?
    private var revealTask: Task<Void, Never>?

    private let revealDelay: Duration = .milliseconds(400)

    private let anchorGap: CGFloat = 10

    private let maxTooltipWidth: CGFloat = 280

    private let host = NSHostingView(rootView: AnyView(EmptyView()))
    private let panel = NonKeyPanel(
        contentRect: .zero,
        styleMask: [.borderless, .nonactivatingPanel],
        backing: .buffered,
        defer: false
    )

    private init() {
        panel.isFloatingPanel = true
        panel.level = NSWindow.Level(rawValue: NSWindow.Level.popUpMenu.rawValue + 1)
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.ignoresMouseEvents = true
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
        panel.animationBehavior = .none
        panel.contentView = host
    }

    func enter(id: UUID, text: String, anchor: TooltipAnchor) {
        active[id] = Target(text: text, anchor: anchor)
        refresh()
    }

    func exit(id: UUID) {
        guard active[id] != nil else { return }
        active[id] = nil
        refresh()
    }

    func dismissAll() {
        active.removeAll()
        cancelPending()
        hide()
    }

    private func refresh() {
        guard let top = active.first else {
            cancelPending()
            hide()
            return
        }
        if shownID == top.key {
            if shownText != top.value.text {
                present(top.value)
                shownText = top.value.text
            }
            return
        }
        if shownID != nil {
            hide()
        }
        if pendingID == top.key { return }
        cancelPending()
        pendingID = top.key
        let target = top.value
        let id = top.key
        let delay = revealDelay
        revealTask = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled, let self else { return }
            self.present(target)
            self.shownID = id
            self.shownText = target.text
            self.pendingID = nil
            self.revealTask = nil
        }
    }

    private func cancelPending() {
        revealTask?.cancel()
        revealTask = nil
        pendingID = nil
    }

    private func hide() {
        shownID = nil
        shownText = nil
        if panel.isVisible { panel.orderOut(nil) }
    }

    private func present(_ target: Target) {
        let size = measuredSize(for: target)
        panel.setContentSize(size)
        let cursor = NSEvent.mouseLocation
        let anchorRect = target.anchor.screenRect
            ?? NSRect(x: cursor.x, y: cursor.y, width: 0, height: 0)
        panel.setFrameOrigin(origin(for: size, anchor: anchorRect))
        panel.orderFrontRegardless()
    }

    private func measuredSize(for target: Target) -> CGSize {
        host.rootView = AnyView(TooltipBubble(text: target.text, maxTextWidth: maxTooltipWidth - 2 * TooltipBubble.horizontalPadding))
        host.layoutSubtreeIfNeeded()
        return host.fittingSize
    }

    private func origin(for size: CGSize, anchor: NSRect) -> NSPoint {
        var x = anchor.midX - size.width / 2
        var y = anchor.maxY + anchorGap
        let screen = NSScreen.screens.first { $0.frame.intersects(anchor) || $0.frame.contains(anchor.origin) }
            ?? NSScreen.main
        if let visible = screen?.visibleFrame {
            x = max(visible.minX, min(x, visible.maxX - size.width))
            if y + size.height > visible.maxY {
                y = anchor.minY - anchorGap - size.height
            }
            y = max(y, visible.minY)
        }
        return NSPoint(x: x, y: y)
    }

}

@MainActor
enum HoverTooltips {
    static func dismissAll() { TooltipPresenter.shared.dismissAll() }
}

private final class NonKeyPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

private struct TooltipBubble: View {
    let text: String
    let maxTextWidth: CGFloat

    static let horizontalPadding: CGFloat = 8

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 6, style: .continuous)
        label
            .padding(.horizontal, Self.horizontalPadding)
            .padding(.vertical, 5)
            .background { shape.fill(Color(nsColor: .windowBackgroundColor)) }
            .overlay { shape.strokeBorder(.separator, lineWidth: 0.5) }
    }

    private var label: some View {
        BalancedLines(maxWidth: maxTextWidth) {
            Text(text)
                .font(.system(size: 12))
                .foregroundStyle(.primary)
                .multilineTextAlignment(.center)
        }
        .fixedSize()
    }
}
