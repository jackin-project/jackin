// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

private actor Gate {
    private var isOpen = false
    private(set) var waiting = 0
    private var continuations: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        if isOpen { return }
        waiting += 1
        await withCheckedContinuation { continuations.append($0) }
    }

    func open() {
        isOpen = true
        continuations.forEach { $0.resume() }
        continuations = []
    }
}

private struct GatedSource: UsageSource {
    let base: StubUsageSource
    let gate: Gate
    let gatedID: UUID

    func accounts(using connection: ValidatedJackinConnection) async -> [Account] { await base.accounts(using: connection) }
    func descriptors(for account: Account, using connection: ValidatedJackinConnection) async -> [WidgetDescriptor] {
        await base.descriptors(for: account, using: connection)
    }
    func snapshot(for account: Account, using connection: ValidatedJackinConnection) async -> Result<ProviderSnapshot, RefreshFailure> {
        if account.id == gatedID { await gate.wait() }
        return await base.snapshot(for: account, using: connection)
    }
}

@MainActor
final class AccountSyncTests: XCTestCase {
    private func eventually(_ condition: () -> Bool) async -> Bool {
        for _ in 0..<200 {
            if condition() { return true }
            try? await Task.sleep(for: .milliseconds(10))
        }
        return condition()
    }

    func testAddingAnAccountKeepsAnUnchangedAccountsInFlightRefresh() async throws {
        let first = Account(kind: .claude, label: "Personal")
        let second = Account(kind: .claude, label: "Work")
        let base = StubUsageSource.percentLimits(accounts: [first])
        let gate = Gate()
        let container = makeContainer(source: GatedSource(base: base, gate: gate, gatedID: first.id))
        await container.syncAccounts()
        var waiting = 0
        for _ in 0..<200 where waiting == 0 {
            waiting = await gate.waiting
            if waiting == 0 { try? await Task.sleep(for: .milliseconds(10)) }
        }
        XCTAssertEqual(waiting, 1, "the first account's refresh is suspended")

        base.accountList = [first, second]
        await container.syncAccounts()
        await gate.open()

        let landed = await eventually {
            container.dataStore.snapshots[first.cardID] != nil && container.dataStore.snapshots[second.cardID] != nil
        }
        XCTAssertTrue(landed, "the unchanged account's in-flight refresh lands and the new account is refreshed")
    }

    func testRenamingAnAccountReachesTheProvider() async throws {
        var account = Account(kind: .claude, label: "Personal")
        let source = StubUsageSource.percentLimits(accounts: [account])
        let container = makeContainer(source: source)
        await container.syncAccounts()

        account.label = "Home"
        source.accountList = [account]
        await container.syncAccounts()

        XCTAssertEqual(container.layout.provider(id: account.cardID)?.accountLabel, "Home")
    }
}
