// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

enum TerminalActionFailure: Error, Equatable, Sendable {
    case notInstalled
    case script(String)
    case write(String)
    case open(String)
}

@MainActor
protocol TerminalActionRunning: AnyObject {
    var isAvailable: Bool { get }
    func run(_ action: TerminalAction) async throws(TerminalActionFailure)
}

@MainActor
final class UnavailableTerminalActionRunner: TerminalActionRunning {
    let isAvailable = false

    func run(_ action: TerminalAction) async throws(TerminalActionFailure) {
        throw .notInstalled
    }
}
