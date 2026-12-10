// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: MIT

import XCTest
@testable import JackinUsage

@MainActor
final class WidgetDataStorePlanTests: XCTestCase {
    func testAFailedRefreshShowsItsErrorNotTheLastSnapshotsNotice() async {
        let provider = Provider(id: "grok", kind: .grok)
        let snapshot = ProviderSnapshot(
            provider: provider, plan: "SuperGrok Business", lines: [], notice: "Team accounts have no personal quota."
        )
        let runtime = StubRuntime(provider: provider, descriptors: [], results: [
            .success(snapshot), .failure(RefreshFailure("The provider request failed (HTTP 500)."))
        ])
        let store = WidgetDataStore.forTesting([runtime], defaults: isolatedDefaults())
        let id = provider.id

        await store.refreshAll()
        XCTAssertEqual(store.concealed.plan(for: id), "SuperGrok Business")
        XCTAssertEqual(store.concealed.notice(for: id), "Team accounts have no personal quota.")

        await store.refreshAll(force: true)
        XCTAssertEqual(store.concealed.notice(for: id), "The provider request failed (HTTP 500).",
                       "a failed refresh shows its error, not the last snapshot's notice")
        XCTAssertEqual(store.concealed.plan(for: id), "SuperGrok Business")
    }
}
