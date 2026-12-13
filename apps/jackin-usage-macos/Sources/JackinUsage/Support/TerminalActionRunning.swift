// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum TerminalActionFailure: Error, Equatable, Sendable {
    case notInstalled
    case script(String)
    case write(String)
    case open(String)

    var message: String {
        switch self {
        case .notInstalled: String(localized: "jackin is not installed.")
        case .script(let reason), .write(let reason), .open(let reason): reason
        }
    }
}

@MainActor
protocol TerminalActionRunning: AnyObject {
    var isAvailable: Bool { get }
    func run(_ action: TerminalAction) async throws(TerminalActionFailure)
    func copyCommand(for action: TerminalAction) throws(TerminalActionFailure)
}

@MainActor
final class UnavailableTerminalRunner: TerminalActionRunning {
    var isAvailable: Bool { false }

    func run(_ action: TerminalAction) async throws(TerminalActionFailure) {
        throw .notInstalled
    }

    func copyCommand(for action: TerminalAction) throws(TerminalActionFailure) {
        throw .notInstalled
    }
}

extension TerminalActionRunning {
    func start(_ action: TerminalAction, onFailure: @escaping @MainActor (TerminalActionFailure) -> Void = { _ in }) {
        Task { @MainActor in
            do throws(TerminalActionFailure) {
                try await run(action)
            } catch {
                AppLog.warn(.lifecycle, "terminal action failed: \(LogRedaction.boundedSummary(error.message))", privacy: .private)
                onFailure(error)
            }
        }
    }
}
