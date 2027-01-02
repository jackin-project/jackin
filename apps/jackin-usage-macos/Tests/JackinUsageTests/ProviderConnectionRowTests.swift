// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

final class ProviderConnectionRowTests: XCTestCase {
    private func accounts(_ counts: [ProviderKind: Int]) -> [Account] {
        counts.flatMap { kind, count in (0..<count).map { Account(kind: kind, label: "\(kind.rawValue)-\($0)") } }
    }

    func testFourteenProvidersInCatalogOrderWithTheirJackinIDs() {
        let rows = ProviderConnectionRow.rows(accounts: [])

        XCTAssertEqual(rows.count, 14)
        XCTAssertEqual(rows.first?.kind, .claude)
        XCTAssertEqual(rows.compactMap(\.kind.jackinID), [
            "claude", "codex", "muse", "grok", "kimi", "zai", "minimax", "mimo", "antigravity", "opencode", "openrouter",
            "anthropic-platform", "openai-platform", "google-cloud-billing",
        ])
        XCTAssertFalse(rows.contains { $0.kind == .other })
    }

    func testBadgesCountAccounts() {
        let rows = ProviderConnectionRow.rows(accounts: accounts([.claude: 4, .codex: 1, .openaiPlatform: 3]))
        func badge(_ kind: ProviderKind) -> String? { rows.first { $0.kind == kind }?.badge }

        XCTAssertEqual(badge(.claude), "4 accounts")
        XCTAssertEqual(badge(.codex), "1 account")
        XCTAssertEqual(badge(.openaiPlatform), "3 accounts")
        XCTAssertEqual(badge(.grok), "Not connected")
        XCTAssertEqual(rows.filter { $0.accountCount == 0 }.count, 11)
    }

    func testAnAccountOfNoListedProviderAddsNoRow() {
        let rows = ProviderConnectionRow.rows(accounts: accounts([.other: 2]))

        XCTAssertEqual(rows.count, 14)
        XCTAssertTrue(rows.allSatisfy { $0.accountCount == 0 })
    }
}
