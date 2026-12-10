// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

struct JackinConnectionInfo: Equatable, Sendable {
    let version: String
    let schema: UInt32
}

struct JackinConnectionSettings: Equatable, Sendable {
    var binaryPath: String?
    var configDirectory: String?
}

struct JackinConnectionFailure: Error, Equatable, Sendable {
    let message: String
}

protocol JackinConnectionProviding: Sendable {
    func detected() async -> JackinConnectionInfo?
    func test(_ settings: JackinConnectionSettings) async -> Result<JackinConnectionInfo, JackinConnectionFailure>
}

struct NoJackinConnection: JackinConnectionProviding {
    func detected() async -> JackinConnectionInfo? { nil }

    func test(_ settings: JackinConnectionSettings) async -> Result<JackinConnectionInfo, JackinConnectionFailure> {
        .failure(JackinConnectionFailure(message: String(localized: "jackin is not connected.")))
    }
}
