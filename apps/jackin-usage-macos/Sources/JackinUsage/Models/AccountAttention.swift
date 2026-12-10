// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum TerminalAction: Equatable, Sendable {
    case connect(ProviderKind)
    case reconnect(providerID: String)
    case replaceKey(providerID: String)
    case rename(providerID: String, label: String)
    case remove(providerID: String)
    case redeem(providerID: String, reset: Int)

    var providerID: String? {
        switch self {
        case .connect: nil
        case .reconnect(let id), .replaceKey(let id), .remove(let id): id
        case .rename(let id, _), .redeem(let id, _): id
        }
    }
}

struct AccountHealth: Equatable, Sendable {
    enum Recovery: Equatable, Sendable {
        case reconnect, recapture, waitForStatusLine, retryOrWait, unknown
    }

    enum SkipReason: Equatable, Sendable {
        case withinPollCooldown, rateLimitHold, pushFeedOnly
        case browserNotConnected, browserSignInRequired, browserOnDemandOnly
        case unknown
    }

    enum Acquisition: Equatable, Sendable {
        case polledApi, pushStatusLine, browserCapture, unknown
    }

    enum Outcome: Equatable, Sendable {
        case ok
        case failed(message: String, recovery: Recovery, retryAt: Date?)
        case skipped(SkipReason, retryAt: Date?)
    }

    let providerID: String
    var outcome: Outcome
    var unconnectedSince: Date?
    var isStale = false
    var acquisition: Acquisition?

    static let browserGrace: TimeInterval = 24 * 60 * 60

    var isBrowserSkip: Bool {
        guard case .skipped(let reason, _) = outcome else { return false }
        return reason == .browserNotConnected || reason == .browserSignInRequired
    }

    var dimsReadings: Bool {
        if case .failed = outcome { return true }
        return isStale
    }

    func scrubbing(_ scrubber: AccountScrubber) -> AccountHealth {
        guard case .failed(let message, let recovery, let retryAt) = outcome else { return self }
        var copy = self
        copy.outcome = .failed(message: scrubber.scrub(message), recovery: recovery, retryAt: retryAt)
        return copy
    }
}

struct AccountAttention: Identifiable, Equatable, Sendable {
    enum Note: Equatable, Sendable {
        case reconnect, recapture, waitForStatusLine, retry
        case rateLimitHold, pushFeedOnly, openExtension, capturedOnDemand
    }

    enum Action: Equatable, Sendable {
        case terminal(TerminalAction)
        case refresh(providerID: String)
    }

    let providerID: String
    let note: Note
    var message: String?
    var retryAt: Date?
    var action: Action?
    var countsAsAttention: Bool

    var id: String { providerID }

    var actionTitle: String? {
        guard action != nil else { return nil }
        return switch note {
        case .reconnect: String(localized: "Fix")
        case .recapture: String(localized: "Refresh")
        default: String(localized: "Retry")
        }
    }

    func lines(now: Date) -> [String] {
        var lines: [String] = []
        switch note {
        case .reconnect, .retry:
            if let message, !message.isEmpty { lines.append(message) }
        case .recapture:
            lines.append(String(localized: "Open the browser with the Jackin extension signed in"))
        case .waitForStatusLine:
            lines.append(String(localized: "Waiting for the next status line update"))
        case .rateLimitHold:
            if let retryAt { lines.append(String(localized: "Waiting until \(Formatters.compactClock(retryAt, now: now))")) }
        case .pushFeedOnly:
            lines.append(String(localized: "Updates arrive from the status line"))
        case .openExtension:
            lines.append(String(localized: "Open the browser extension / sign in"))
        case .capturedOnDemand:
            lines.append(String(localized: "Captured when you open the provider page"))
        }
        if note != .rateLimitHold, let retryAt {
            lines.append(String(localized: "Retry at \(Formatters.compactClock(retryAt, now: now))"))
        }
        return lines
    }

    static func make(_ health: AccountHealth, now: Date) -> AccountAttention? {
        let id = health.providerID
        func upcoming(_ date: Date?) -> Date? { date.flatMap { $0 > now ? $0 : nil } }
        switch health.outcome {
        case .ok:
            return nil
        case .failed(let message, let recovery, let retryAt):
            let (note, action): (Note, Action?) = switch recovery {
            case .reconnect: (.reconnect, .terminal(.reconnect(providerID: id)))
            case .recapture: (.recapture, .refresh(providerID: id))
            case .waitForStatusLine: (.waitForStatusLine, nil)
            case .retryOrWait, .unknown: (.retry, .refresh(providerID: id))
            }
            return AccountAttention(
                providerID: id, note: note, message: message, retryAt: upcoming(retryAt), action: action, countsAsAttention: true
            )
        case .skipped(let reason, let retryAt):
            switch reason {
            case .withinPollCooldown, .unknown:
                return nil
            case .rateLimitHold:
                guard let until = upcoming(retryAt) else { return nil }
                return AccountAttention(providerID: id, note: .rateLimitHold, retryAt: until, countsAsAttention: false)
            case .pushFeedOnly:
                return AccountAttention(providerID: id, note: .pushFeedOnly, countsAsAttention: false)
            case .browserNotConnected, .browserSignInRequired:
                let expired = health.unconnectedSince.map { now.timeIntervalSince($0) >= AccountHealth.browserGrace } ?? false
                return AccountAttention(providerID: id, note: .openExtension, countsAsAttention: expired)
            case .browserOnDemandOnly:
                return AccountAttention(providerID: id, note: .capturedOnDemand, countsAsAttention: false)
            }
        }
    }
}
