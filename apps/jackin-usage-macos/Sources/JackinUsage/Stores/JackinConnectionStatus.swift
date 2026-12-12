// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Observation

enum JackinConnectionState: Equatable, Sendable {
    case locating
    case ready
    case notInstalled
    case schemaMismatch(found: UInt32, expected: UInt32)
    case failing(message: String)
    case noUsageYet
}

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
        case settingsInvalid(String)
    }

    private(set) var detection = Detection.unknown
    private(set) var test = TestState.idle

    var info: JackinConnectionInfo? {
        if case .found(let info) = detection { info } else { nil }
    }

    @ObservationIgnored private let provider: any JackinConnectionProviding
    @ObservationIgnored private var settings: JackinConnectionSettings?
    @ObservationIgnored private var refreshGeneration = 0
    @ObservationIgnored private var settingsGeneration = 0

    init(provider: any JackinConnectionProviding = NoJackinConnection()) {
        self.provider = provider
    }

    func refresh(with settings: JackinConnectionSettings) async {
        adopt(settings)
        refreshGeneration += 1
        let generation = refreshGeneration
        let next: Detection
        switch ValidatedJackinConnection.validate(settings) {
        case .success(let connection):
            next = await provider.detected(connection).map(Detection.found) ?? .notFound
        case .failure(let failure):
            next = .settingsInvalid(failure.message)
        }
        guard generation == refreshGeneration else { return }
        detection = next
    }

    func runTest(with settings: JackinConnectionSettings) async {
        adopt(settings)
        guard test != .running else { return }
        let connection: ValidatedJackinConnection
        switch ValidatedJackinConnection.validate(settings) {
        case .success(let valid):
            connection = valid
        case .failure(let failure):
            test = .failed(failure.message)
            return
        }
        test = .running
        let generation = settingsGeneration
        let result = await provider.test(connection)
        guard generation == settingsGeneration else { return }
        switch result {
        case .success(let found):
            refreshGeneration += 1
            detection = .found(found)
            test = .passed(found)
        case .failure(let failure):
            test = .failed(failure.message)
        }
    }

    private func adopt(_ settings: JackinConnectionSettings) {
        guard settings != self.settings else { return }
        self.settings = settings
        settingsGeneration += 1
        test = .idle
    }
}
