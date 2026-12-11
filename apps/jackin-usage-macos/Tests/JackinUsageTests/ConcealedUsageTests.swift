// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import XCTest
@testable import JackinUsage

@MainActor
final class ConcealedUsageTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_700_000_000)

    func testEveryAccountTextTheViewsReadFollowsPrivacyModeAsItChanges() async throws {
        let provider = Provider(id: "claude@1", kind: .claude, accountLabel: "Alex Work")
        let weekly = provider.percent("weekly", "Weekly")
        var snapshot = ProviderSnapshot(
            provider: provider, plan: "Team plan for alex work", lines: [.percent("Weekly", 85)],
            notice: "Alex Work signed out (alex@x.com)", refreshedAt: now
        )
        snapshot.lineTitles = ["Weekly": "Weekly · ALEX work"]
        let runtime = StubRuntime(provider: provider, descriptors: [weekly], snapshot: snapshot)
        var concealment = AccountConcealment.off
        let store = WidgetDataStore(
            registry: .from([runtime]), providers: [runtime], defaults: isolatedDefaults(), now: { self.now },
            concealment: { concealment }
        )
        await store.refreshAll()
        store.spendFirst = SpendFirst([
            SpendFirstRow(
                rank: 1, parallelCount: 1, account: UUID(), providerName: "Claude for alex work", accountLabel: "Alex Work",
                spendable: "Weekly 45% used by Alex Work", deadline: "soon", deadlineAt: now.addingTimeInterval(60),
                run: "now", recommendation: "1. Burn alex work weekly first"
            )
        ])
        let groups = [ProviderMetrics(provider: provider, metrics: [weekly])]
        let layout = LayoutStore(registry: .from([runtime]), defaults: isolatedDefaults())
        _ = layout.setMenuBar([weekly.id], shown: true, in: store.concealed.accounts(in: layout.displayGroups))

        func texts(_ usage: ConcealedUsage) -> [String] {
            let accounts = usage.accounts(in: groups)
            let board = usage.priorityBoard(in: groups, now: now)
            var texts = [
                usage.notice(for: provider.id), usage.problem(for: provider.id), usage.plan(for: provider.id),
                accounts.first.flatMap { usage.plan(of: $0) }
            ].compactMap { $0 }
            texts += [usage.providerName(provider.id), usage.data(for: weekly).title, usage.notificationSubtitle(for: weekly)]
            texts += [usage.priorityCopyText]
            texts += accounts.flatMap(\.lines).map(\.data.title)
            texts += usage.menuBarItems(using: layout).map(\.label)
            texts += (board.needsAttention + board.notes).flatMap { $0.attention.lines(now: now) }
            texts += board.spendFirst.rows.flatMap { [$0.providerName, $0.accountLabel, $0.spendable, $0.recommendation] }
            return texts
        }

        XCTAssertTrue(texts(store.concealed).contains { $0.localizedCaseInsensitiveContains("alex") })
        concealment = .accounts
        let concealed = texts(store.concealed)
        XCTAssertEqual(concealed.count, texts(store.concealed(under: .off)).count)
        XCTAssertFalse(concealed.contains { $0.localizedCaseInsensitiveContains("alex") }, "\(concealed)")
        XCTAssertTrue(concealed.contains { $0.contains(AccountConcealment.mask) })
        XCTAssertFalse(texts(store.concealed(under: .emails)).contains { $0.contains("alex@x.com") })
    }

    func testAnActionFailureHidesTheLabelTheUserJustTypedOnlyInPrivacyMode() {
        var concealment = AccountConcealment.accounts
        let store = WidgetDataStore(registry: .from([]), providers: [], defaults: isolatedDefaults(), concealment: { concealment })
        let message = "jackin refused the name zed ops: it is taken"
        XCTAssertEqual(
            store.concealed.actionFailure(message, naming: [" Zed  Ops "]), "jackin refused the name \(AccountConcealment.mask): it is taken"
        )
        concealment = .off
        XCTAssertEqual(store.concealed.actionFailure(message, naming: ["Zed Ops"]), message)
    }
}
