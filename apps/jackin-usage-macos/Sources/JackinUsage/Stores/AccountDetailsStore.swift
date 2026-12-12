// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import Observation

@MainActor
@Observable
final class AccountDetailsStore {
    enum Status: Equatable {
        case loading
        case loaded
        case failed
    }

    private enum Phase: Equatable {
        case loading
        case loaded(JackinDetails)
        case failed(String)
    }

    private var phases: [UUID: Phase] = [:]
    @ObservationIgnored private let source: any AccountDetailsProviding
    @ObservationIgnored private let connection: CurrentJackinConnection
    @ObservationIgnored private let now: () -> Date
    @ObservationIgnored private var inFlight: Set<UUID> = []
    @ObservationIgnored private var tracked: Set<UUID>?
    @ObservationIgnored private var stale: Set<UUID> = []

    init(
        source: any AccountDetailsProviding, connection: @escaping CurrentJackinConnection, now: @escaping () -> Date = Date.init
    ) {
        self.source = source
        self.connection = connection
        self.now = now
    }

    func status(for account: UUID) -> Status? {
        switch phases[account] {
        case .loading?: .loading
        case .loaded?: .loaded
        case .failed?: .failed
        case nil: nil
        }
    }

    func resets(for account: UUID) -> [ResetGrantRow] {
        details(for: account)?.resets ?? []
    }

    private func details(for account: UUID) -> JackinDetails? {
        if case .loaded(let details)? = phases[account] { details } else { nil }
    }

    func failure(for account: UUID, in usage: ConcealedUsage) -> String? {
        if case .failed(let message)? = phases[account] { usage.scrub(message) } else { nil }
    }

    func lines(for account: UUID, in usage: ConcealedUsage) -> [String] {
        details(for: account)?.lines.map(usage.scrub) ?? []
    }

    func notice(for account: UUID, in usage: ConcealedUsage) -> String? {
        details(for: account)?.notice.map(usage.scrub)
    }

    func extraUsageCap(for account: UUID, in usage: ConcealedUsage) -> String? {
        details(for: account)?.extraUsageCap.map(usage.scrub)
    }

    func keyType(for account: UUID, in usage: ConcealedUsage) -> String? {
        details(for: account)?.keyType.map { usage.scrub($0.label) }
    }

    func historyRows(for account: UUID, provider: Provider) -> [AccountHistoryRow] {
        details(for: account)?.history.map { JackinHistoryMapper.rows(for: provider, history: $0) } ?? []
    }

    func load(_ account: UUID) async {
        guard isTracked(account), inFlight.insert(account).inserted else { return }
        defer { inFlight.remove(account) }
        stale.remove(account)
        let previous = phases[account]
        if details(for: account) == nil { write(.loading, for: account) }
        do {
            let input = try await source.details(for: account, using: connection().get())
            write(.loaded(JackinDetails.make(input, now: now())), for: account)
        } catch is CancellationError {
            write(previous, for: account)
        } catch {
            if details(for: account) == nil { write(.failed(error.localizedDescription), for: account) }
        }
    }

    func apply(_ input: JackinDetailsInput) {
        write(.loaded(JackinDetails.make(input, now: now())), for: input.account)
    }

    func invalidate(_ account: UUID) {
        if isTracked(account) { stale.insert(account) }
    }

    func reloadStale() async {
        for account in Array(stale) { await load(account) }
    }

    func prune(keeping accounts: Set<UUID>) {
        tracked = accounts
        phases = phases.filter { accounts.contains($0.key) }
        stale.formIntersection(accounts)
    }

    private func isTracked(_ account: UUID) -> Bool {
        tracked?.contains(account) ?? true
    }

    private func write(_ phase: Phase?, for account: UUID) {
        guard isTracked(account) else { return }
        phases[account] = phase
    }
}
