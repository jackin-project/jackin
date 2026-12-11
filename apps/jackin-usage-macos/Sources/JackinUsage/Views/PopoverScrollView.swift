// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

struct PopoverScrollView<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        ScrollView(.vertical) {
            content
        }
        .scrollIndicators(.never)
        .scrollBounceBehavior(.basedOnSize)
    }
}

extension View {
    func panelBars(@ViewBuilder top: () -> some View, @ViewBuilder bottom: () -> some View) -> some View {
        modifier(PanelBars(top: top(), bottom: bottom()))
    }
}

private struct PanelBars<Top: View, Bottom: View>: ViewModifier {
    private static var fullFrost: CGFloat { 12 }

    let top: Top
    let bottom: Bottom
    @State private var underBottom: CGFloat = 0
    @State private var isResizing = false

    func body(content: Content) -> some View {
        let barred = content
            .onScrollGeometryChange(for: CGFloat.self) { geometry in
                let below = geometry.contentSize.height + geometry.contentInsets.bottom
                    - geometry.containerSize.height - geometry.contentOffset.y
                return min(max(below / Self.fullFrost, 0), 1)
            } action: { _, under in
                underBottom = under
            }
            .onScrollGeometryChange(for: Bool.self) { geometry in
                guard let clampHeight = MenuBarPopover.clampHeight else { return false }
                let ideal = geometry.contentSize.height + geometry.contentInsets.top + geometry.contentInsets.bottom
                return abs(geometry.visibleRect.height - clampHeight(ideal)) > 1
            } action: { _, resizing in
                isResizing = resizing
            }
            .safeAreaInset(edge: .top, spacing: 0) {
                top.background(Theme.panelBody)
            }
        let footer = bottom.background { if isResizing { Theme.panelBody } }
        if #available(macOS 27, *) {
            barred
                .safeAreaBar(edge: .bottom, spacing: 0) { footer }
                .scrollEdgeEffectStyle(.soft, for: .bottom)
                .scrollEdgeEffectHidden(true, for: underBottom > 0 ? .top : .vertical)
        } else {
            barred.safeAreaInset(edge: .bottom, spacing: 0) {
                footer.background {
                    FooterFrost(opacity: underBottom)
                        .padding(.top, -FooterFrost.reach)
                }
            }
        }
    }
}

private struct FooterFrost: NSViewRepresentable {
    static let reach: CGFloat = 10

    let opacity: CGFloat

    func makeNSView(context: Context) -> FrostView { FrostView() }

    func updateNSView(_ view: FrostView, context: Context) {
        view.alphaValue = opacity
    }

    final class FrostView: NSView {
        private let blur = NSVisualEffectView()
        private let wash = CALayer()
        private let fade = CAGradientLayer()

        init() {
            super.init(frame: .zero)
            blur.material = .menu
            blur.blendingMode = .withinWindow
            blur.state = .active
            addSubview(blur)
            wantsLayer = true
            wash.zPosition = 1
            layer?.addSublayer(wash)
            fade.colors = [NSColor.black.cgColor, NSColor.black.cgColor, NSColor.clear.cgColor]
            fade.startPoint = CGPoint(x: 0.5, y: 0)
            fade.endPoint = CGPoint(x: 0.5, y: 1)
            layer?.mask = fade
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

        override func hitTest(_ point: NSPoint) -> NSView? { nil }

        override func viewDidChangeEffectiveAppearance() {
            super.viewDidChangeEffectiveAppearance()
            needsLayout = true
        }

        override func layout() {
            super.layout()
            blur.frame = bounds
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            fade.frame = bounds
            wash.frame = bounds
            effectiveAppearance.performAsCurrentDrawingAppearance {
                wash.backgroundColor = NSColor.windowBackgroundColor.withAlphaComponent(0.5).cgColor
            }
            let fadeLength = FooterFrost.reach + 4
            fade.locations = [0, NSNumber(value: Double(max(bounds.height - fadeLength, 0) / max(bounds.height, 1))), 1]
            CATransaction.commit()
        }
    }
}
