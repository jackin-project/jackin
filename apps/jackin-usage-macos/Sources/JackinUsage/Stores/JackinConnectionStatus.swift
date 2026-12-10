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

    enum Detection: Equatable {
        case unknown
        case found(JackinConnectionInfo)
        case notFound
        /// The saved settings do not validate, so jackin was not run.
        case settingsInvalid(String)
    }

    private(set) var detection = Detection.unknown
    private(set) var test = TestState.idle

    var info: JackinConnectionInfo? {
        if case .found(let info) = detection { info } else { nil }
    }

    @ObservationIgnored private let provider: any JackinConnectionProviding
    @ObservationIgnored private let resolveExecutable: @Sendable (String) -> String?

    init(
        provider: any JackinConnectionProviding = NoJackinConnection(),
        resolveExecutable: @escaping @Sendable (String) -> String? = ValidatedJackinConnection.resolveExecutable
    ) {
        self.provider = provider
        self.resolveExecutable = resolveExecutable
    }

    func refresh(with settings: JackinConnectionSettings) async {
        switch ValidatedJackinConnection.validate(settings, resolveExecutable: resolveExecutable) {
        case .success(let connection):
            detection = await provider.detected(connection).map(Detection.found) ?? .notFound
        case .failure(let failure):
            detection = .settingsInvalid(failure.message)
        }
    }

    func runTest(with settings: JackinConnectionSettings) async {
        guard test != .running else { return }
        let connection: ValidatedJackinConnection
        switch ValidatedJackinConnection.validate(settings, resolveExecutable: resolveExecutable) {
        case .success(let valid):
            connection = valid
        case .failure(let failure):
            test = .failed(failure.message)
            return
        }
        test = .running
        switch await provider.test(connection) {
        case .success(let found):
            detection = .found(found)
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
