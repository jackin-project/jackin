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

    func testNoticeSnapshotWithoutHealthProducesInformationalHealthInsteadOfRetryFailure() throws {
        let defaults = isolatedDefaults()
        let grok = Account(id: UUID(uuidString: "60000001-0000-4000-8000-000000000001")!, kind: .grok, label: "team")
        let blank = Account(id: UUID(uuidString: "60000002-0000-4000-8000-000000000002")!, kind: .muse, label: "blank")

        let noticeSnapshot = ProviderSnapshot(
            provider: grok.provider, plan: "Team", lines: [], notice: "Grok team accounts have no personal quota."
        )
        let blankSnapshot = ProviderSnapshot(
            provider: blank.provider, plan: nil, lines: [], notice: "   \t  "
        )
        ProviderSnapshotCache(userDefaults: defaults).save([
            grok.cardID: noticeSnapshot,
            blank.cardID: blankSnapshot
        ])

        let metric = grok.provider.percent("session", "Session")
        let registry = WidgetRegistry(providers: [grok.provider, blank.provider], descriptors: [metric])
        let store = WidgetDataStore(registry: registry, providers: [], defaults: defaults)

        let cachedHealth = store.concealed.health(for: grok.cardID)
        XCTAssertEqual(cachedHealth, AccountHealth(providerID: grok.cardID, outcome: .ok, notice: "Grok team accounts have no personal quota."))
        let cachedAttention = cachedHealth.flatMap { AccountAttention.make($0, now: Date()) }
        XCTAssertEqual(cachedAttention?.note, .notice)
        XCTAssertEqual(cachedAttention?.countsAsAttention, false)
        XCTAssertNil(cachedAttention?.action)
        XCTAssertNil(store.concealed.health(for: blank.cardID))
        XCTAssertNil(store.concealed.notice(for: blank.cardID))

        let failureJSON = """
        {
          "schema": 3,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "\(grok.id.uuidString)", "provider": "grok", "label": "team" },
              "acquisition": "polled_api",
              "freshness": "never_read",
              "stale": true,
              "outcome": {
                "state": "failed",
                "kind": "network",
                "message": "Network error",
                "recovery": "retry_or_wait"
              },
              "usage": null
            },
            {
              "account": { "id": "\(blank.id.uuidString)", "provider": "muse", "label": "blank" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797041000,
              "outcome": { "state": "ok" },
              "usage": { "resources": {} }
            }
          ]
        }
        """
        let failedMapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(status: 0, stdout: Data(failureJSON.utf8), stderr: Data())
        ).get()
        store.accountHealth = failedMapped.healthByCardID

        let failedHealth = store.concealed.health(for: grok.cardID)
        XCTAssertEqual(
            failedHealth?.outcome,
            .failed(message: "Network error", recovery: .retryOrWait, retryAt: nil)
        )
        let failedAttention = failedHealth.flatMap { AccountAttention.make($0, now: Date()) }
        XCTAssertEqual(failedAttention?.note, .retry)
        XCTAssertEqual(failedAttention?.countsAsAttention, true)

        let clearedJSON = """
        {
          "schema": 3,
          "generated_at": 1797041200,
          "accounts": [
            {
              "account": { "id": "\(grok.id.uuidString)", "provider": "grok", "label": "team" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797041150,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "SuperGrok",
                "resources": {
                  "session": { "kind": "consumption", "used": 10, "limit": 100, "unit": "percent", "remaining": 90 }
                }
              }
            },
            {
              "account": { "id": "\(blank.id.uuidString)", "provider": "muse", "label": "blank" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797041150,
              "outcome": { "state": "ok" },
              "usage": { "resources": {} }
            }
          ]
        }
        """
        let clearedMapped = try ProcessUsageSource.decodeOverviewResult(
            JackinProcessResult(status: 0, stdout: Data(clearedJSON.utf8), stderr: Data())
        ).get()
        store.accountHealth = clearedMapped.healthByCardID
        store.snapshots = clearedMapped.snapshotsByCardID.compactMapValues { result in
            if case .success(let snapshot) = result { snapshot } else { nil }
        }

        let clearedHealth = store.concealed.health(for: grok.cardID)
        XCTAssertEqual(clearedHealth?.outcome, .ok)
        XCTAssertNil(clearedHealth?.notice)
        XCTAssertNil(clearedHealth.flatMap { AccountAttention.make($0, now: Date()) })
    }
}
