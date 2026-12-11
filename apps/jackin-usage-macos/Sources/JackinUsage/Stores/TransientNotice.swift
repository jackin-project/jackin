// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import Foundation
import Observation

@MainActor
@Observable
final class TransientNotice {
    private(set) var id: UUID?

    private let timeout: Duration
    @ObservationIgnored private var clearTask: Task<Void, Never>?

    init(timeout: Duration) {
        self.timeout = timeout
    }

    func present() {
        id = UUID()
        clearTask?.cancel()
        let timeout = self.timeout
        clearTask = Task { [weak self] in
            try? await Task.sleep(for: timeout)
            guard let self, !Task.isCancelled else { return }
            id = nil
        }
    }

    func clear() {
        id = nil
        clearTask?.cancel()
        clearTask = nil
    }
}
