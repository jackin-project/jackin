// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct ResetGrantInput: Equatable, Sendable {
    let number: Int
    let kind: String
    let expiresAt: Date
    let usable: Bool
    let remaining: Int
    let clears: [String]
    let givesBackWeekly: Bool
}

struct ResetGrantRow: Identifiable, Equatable, Sendable {
    enum Status: Equatable, Sendable {
        case ready, used, expired, unavailable

        var word: String? {
            switch self {
            case .ready: nil
            case .used: String(localized: "Used")
            case .expired: String(localized: "Expired")
            case .unavailable: String(localized: "Unavailable")
            }
        }
    }

    let number: Int
    let kind: String
    let expiresAt: Date
    let remaining: Int
    let clears: [String]
    let givesBackWeekly: Bool
    let status: Status

    var id: Int { number }

    static func status(usable: Bool, remaining: Int, expiresAt: Date, now: Date) -> Status {
        if expiresAt <= now { return .expired }
        if remaining == 0 { return .used }
        return usable ? .ready : .unavailable
    }

    static func rows(from inputs: [ResetGrantInput], now: Date) -> [ResetGrantRow] {
        inputs.map { input in
            ResetGrantRow(
                number: input.number,
                kind: input.kind,
                expiresAt: input.expiresAt,
                remaining: input.remaining,
                clears: input.clears,
                givesBackWeekly: input.givesBackWeekly,
                status: status(usable: input.usable, remaining: input.remaining, expiresAt: input.expiresAt, now: now)
            )
        }
    }

    func resolved(at now: Date) -> ResetGrantRow {
        guard status != .expired, expiresAt <= now else { return self }
        return ResetGrantRow(
            number: number,
            kind: kind,
            expiresAt: expiresAt,
            remaining: remaining,
            clears: clears,
            givesBackWeekly: givesBackWeekly,
            status: .expired
        )
    }
}

struct ResetInventory {
    var grants: [ResetGrantRow] = []
    var onRedeem: ((Int) -> Void)?
}
