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
    @ObservationIgnored private let isExecutableFile: @Sendable (String) -> Bool

    init(
        provider: any JackinConnectionProviding = NoJackinConnection(),
        isExecutableFile: @escaping @Sendable (String) -> Bool = JackinConnectionSettings.isExecutableRegularFile
    ) {
        self.provider = provider
        self.isExecutableFile = isExecutableFile
    }

    func refresh() async {
        info = await provider.detected()
    }

    func runTest(with settings: JackinConnectionSettings) async {
        guard test != .running else { return }
        let checked: JackinConnectionSettings
        switch settings.validated(isExecutableFile: isExecutableFile) {
        case .success(let valid):
            checked = valid
        case .failure(let failure):
            test = .failed(failure.message)
            return
        }
        test = .running
        switch await provider.test(checked) {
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
