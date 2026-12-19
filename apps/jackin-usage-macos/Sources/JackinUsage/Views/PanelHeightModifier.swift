// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI
import os

struct PanelHeightModifier: GeometryEffect {
    struct Presented: Sendable {
        var height: CGFloat = 0
        var progress: CGFloat = 1
        var target: CGFloat = 0
    }

    nonisolated static var presented: Presented {
        get { presentedState.withLock { $0 } }
        set { presentedState.withLock { $0 = newValue } }
    }

    private static let presentedState = OSAllocatedUnfairLock(initialState: Presented())

    var from: CGFloat
    var to: CGFloat
    var progress: CGFloat

    private var height: CGFloat { from + (to - from) * progress }

    var animatableData: CGFloat {
        get { progress }
        set {
            progress = newValue
            present()
        }
    }

    func effectValue(size: CGSize) -> ProjectionTransform {
        present()
        return ProjectionTransform()
    }

    private func present() {
        Self.presented = Presented(height: height, progress: progress, target: to)
        PanelHeightBridge.push(height)
    }
}

enum PanelHeightBridge {
    private struct State {
        var generation = 0
        var pendingHeight: CGFloat?
    }

    private static let state = OSAllocatedUnfairLock(initialState: State())

    nonisolated static func invalidate() {
        state.withLock {
            $0.generation += 1
            $0.pendingHeight = nil
        }
    }

    nonisolated static func push(_ height: CGFloat) {
        guard height > 0 else { return }
        let (scheduled, shouldSchedule) = state.withLock { state in
            let shouldSchedule = state.pendingHeight == nil
            state.pendingHeight = height
            return (state.generation, shouldSchedule)
        }
        guard shouldSchedule else { return }
        DispatchQueue.main.async {
            let height = state.withLock { state -> CGFloat? in
                guard state.generation == scheduled else { return nil }
                let height = state.pendingHeight
                state.pendingHeight = nil
                return height
            }
            guard let height else { return }
            MainActor.assumeIsolated {
                MenuBarPopover.applyHeight?(height)
            }
        }
    }
}

@MainActor
enum MenuBarPopover {
    static var applyHeight: ((CGFloat) -> Void)?
    static var clampHeight: ((CGFloat) -> CGFloat)?
}
