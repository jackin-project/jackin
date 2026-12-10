// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Observation

@MainActor
@Observable
final class AccountDetailsStore {
    enum Phase: Equatable {
        case loading
        case loaded(JackinDetails)
        case failed(String)
    }

    private(set) var phases: [UUID: Phase] = [:]
    @ObservationIgnored private let source: any AccountDetailsProviding
    @ObservationIgnored private let now: () -> Date
    @ObservationIgnored private var inFlight: Set<UUID> = []

    init(source: any AccountDetailsProviding = NoAccountDetails(), now: @escaping () -> Date = Date.init) {
        self.source = source
        self.now = now
    }

    func details(for account: UUID) -> JackinDetails? {
        if case .loaded(let details)? = phases[account] { details } else { nil }
    }

    func load(_ account: UUID) async {
        guard inFlight.insert(account).inserted else { return }
        defer { inFlight.remove(account) }
        if details(for: account) == nil { phases[account] = .loading }
        do {
            let input = try await source.details(for: account)
            phases[account] = .loaded(JackinDetails.make(input, now: now()))
        } catch {
            if details(for: account) == nil { phases[account] = .failed(error.localizedDescription) }
        }
    }

    func prune(keeping accounts: Set<UUID>) {
        phases = phases.filter { accounts.contains($0.key) }
    }
}
