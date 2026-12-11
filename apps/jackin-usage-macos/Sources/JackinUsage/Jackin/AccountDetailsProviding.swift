// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation

protocol AccountDetailsProviding: Sendable {
    func details(for account: UUID, using connection: ValidatedJackinConnection) async throws -> JackinDetailsInput
}

struct AccountDetailsUnavailable: LocalizedError {
    var errorDescription: String? { String(localized: "Details are not available.") }
}

struct NoAccountDetails: AccountDetailsProviding {
    func details(for account: UUID, using connection: ValidatedJackinConnection) async throws -> JackinDetailsInput {
        throw AccountDetailsUnavailable()
    }
}
