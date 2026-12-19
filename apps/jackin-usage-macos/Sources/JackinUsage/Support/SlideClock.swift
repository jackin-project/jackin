// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import SwiftUI

@MainActor
protocol SlideClock: AnyObject {
    func run(_ progress: Binding<CGFloat>, to target: CGFloat, animation: Animation, completion: (@MainActor () -> Void)?)
    func sleep(for duration: Duration) async throws
}

@MainActor
final class SystemSlideClock: SlideClock {
    nonisolated static let shared = SystemSlideClock()

    private nonisolated init() {}

    func run(_ progress: Binding<CGFloat>, to target: CGFloat, animation: Animation, completion: (@MainActor () -> Void)?) {
        if let completion {
            withAnimation(animation, completionCriteria: .removed) {
                progress.wrappedValue = target
            } completion: {
                completion()
            }
        } else {
            withAnimation(animation) { progress.wrappedValue = target }
        }
    }

    func sleep(for duration: Duration) async throws {
        try await Task.sleep(for: duration)
    }
}

extension EnvironmentValues {
    @Entry var slideClock: any SlideClock = SystemSlideClock.shared
}
