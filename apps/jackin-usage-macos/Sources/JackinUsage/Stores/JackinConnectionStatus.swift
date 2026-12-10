// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Observation

@MainActor
@Observable
final class JackinConnectionStatus {
    enum TestState: Equatable {
        case idle
        case running
        case passed(JackinConnectionInfo)
        case failed(String)
    }

    private(set) var info: JackinConnectionInfo?
    private(set) var test = TestState.idle

    @ObservationIgnored private let provider: any JackinConnectionProviding

    init(provider: any JackinConnectionProviding = NoJackinConnection()) {
        self.provider = provider
    }

    func refresh() async {
        info = await provider.detected()
    }

    func runTest(with settings: JackinConnectionSettings) async {
        guard test != .running else { return }
        test = .running
        switch await provider.test(settings) {
        case .success(let found):
            info = found
            test = .passed(found)
        case .failure(let failure):
            test = .failed(failure.message)
        }
    }

    func resetTest() {
        guard test != .running else { return }
        test = .idle
    }
}
