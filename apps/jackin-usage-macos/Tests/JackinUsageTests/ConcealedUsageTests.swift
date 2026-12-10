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
        let groups = [ProviderMetrics(provider: provider, metrics: [weekly])]
        let layout = LayoutStore(registry: .from([runtime]), defaults: isolatedDefaults())
        _ = layout.setMenuBar([weekly.id], shown: true, in: store.concealed.accounts(in: layout.displayGroups))

        func texts(_ usage: ConcealedUsage) -> [String] {
            let account = usage.accounts(in: groups)
            return [
                usage.notice(for: provider.id), usage.problem(for: provider.id), usage.plan(for: provider.id),
                account.first.flatMap(usage.plan(of:)), usage.providerName(provider.id)
            ].compactMap { $0 }
                + [usage.data(for: weekly).title, usage.notificationSubtitle(for: weekly)]
                + account.flatMap(\.lines).map(\.data.title)
                + usage.menuBarItems(using: layout).map(\.label)
                + usage.priorityBoard(in: groups, now: now).notices.map(\.message)
        }

        XCTAssertTrue(texts(store.concealed).contains { $0.localizedCaseInsensitiveContains("alex") })
        concealment = .accounts
        let concealed = texts(store.concealed)
        XCTAssertEqual(concealed.count, texts(store.concealed(under: .off)).count)
        XCTAssertFalse(concealed.contains { $0.localizedCaseInsensitiveContains("alex") }, "\(concealed)")
        XCTAssertTrue(concealed.contains { $0.contains(AccountConcealment.mask) })
        XCTAssertFalse(texts(store.concealed(under: .emails)).contains { $0.contains("alex@x.com") })
    }

    func testASharedPriorityBoardMasksAccountLabelsWhileThePanelKeepsThemForItsBlur() async throws {
        let provider = Provider(id: "claude@1", kind: .claude, accountLabel: "Alex Work")
        let weekly = provider.percent("weekly", "Weekly")
        let snapshot = ProviderSnapshot(provider: provider, plan: nil, lines: [.percent("Weekly", 95)], refreshedAt: now)
        let runtime = StubRuntime(provider: provider, descriptors: [weekly], snapshot: snapshot)
        let store = WidgetDataStore(
            registry: .from([runtime]), providers: [runtime], defaults: isolatedDefaults(), now: { self.now }, concealment: { .accounts }
        )
        await store.refreshAll()
        let groups = [ProviderMetrics(provider: provider, metrics: [weekly])]

        func labels(_ usage: ConcealedUsage) -> [String?] {
            usage.priorityBoard(in: groups, now: now).attention.map(\.provider.accountLabel)
        }
        XCTAssertEqual(labels(store.concealed), ["Alex Work"])
        XCTAssertEqual(labels(store.concealedForSharing), [AccountConcealment.mask])
    }
}
