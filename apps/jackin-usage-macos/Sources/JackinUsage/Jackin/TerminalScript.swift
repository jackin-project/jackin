// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct TerminalScript: Equatable, Sendable {
    let fileName: String
    let contents: String
    let displayCommand: String
}

enum TerminalScriptRequest: Equatable, Sendable {
    case connect(provider: String)
    case reconnect(account: UUID)
    case replaceKey(account: UUID)
    case rename(account: UUID, label: String)
    case remove(account: UUID)
    case redeem(account: UUID, reset: Int)
}

protocol TerminalScriptProviding: Sendable {
    var isAvailable: Bool { get }
    func prepare(using connection: ValidatedJackinConnection) async
    func script(for request: TerminalScriptRequest, using connection: ValidatedJackinConnection) throws(TerminalActionFailure) -> TerminalScript
}

extension TerminalScriptProviding {
    func prepare(using connection: ValidatedJackinConnection) async {}
}

struct NoTerminalScripts: TerminalScriptProviding {
    var isAvailable: Bool { false }

    func script(for request: TerminalScriptRequest, using connection: ValidatedJackinConnection) throws(TerminalActionFailure) -> TerminalScript {
        throw .notInstalled
    }
}
