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

    func testNoticeSnapshotWithoutHealthProducesInformationalHealthInsteadOfRetryFailure() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "jackin-notice-plan-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }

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

        let overviewFile = dir.appending(path: "overview.json", directoryHint: .notDirectory)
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
        try Data(failureJSON.utf8).write(to: overviewFile)

        let executable = dir.appending(path: "jackin-plan-test", directoryHint: .notDirectory)
        let script = """
        #!/bin/sh
        case "$1" in
          --version) echo "jackin 0.1.0"; exit 0 ;;
          usage) cat "\(overviewFile.path)"; exit 0 ;;
        esac
        exit 1
        """
        try Data(script.utf8).write(to: executable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)

        let connection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: executable.path, configDirectory: dir.path)
        ).get()
        let source = ProcessUsageSource()
        let metric = grok.provider.percent("session", "Session")
        let providers: [ProviderRuntime] = [
            SourceRuntime(account: grok, descriptors: [metric], source: source) { .success(connection) },
            SourceRuntime(account: blank, descriptors: [], source: source) { .success(connection) }
        ]
        let registry = WidgetRegistry(providers: [grok.provider, blank.provider], descriptors: [metric])
        let store = WidgetDataStore(registry: registry, providers: providers, defaults: defaults)

        let cachedHealth = store.concealed.health(for: grok.cardID)
        XCTAssertEqual(cachedHealth, AccountHealth(providerID: grok.cardID, outcome: .ok, notice: "Grok team accounts have no personal quota."))
        let cachedAttention = cachedHealth.flatMap { AccountAttention.make($0, now: Date()) }
        XCTAssertEqual(cachedAttention?.note, .notice)
        XCTAssertEqual(cachedAttention?.countsAsAttention, false)
        XCTAssertNil(cachedAttention?.action)
        XCTAssertNil(store.concealed.health(for: blank.cardID))
        XCTAssertNil(store.concealed.notice(for: blank.cardID))

        await store.refreshAll(force: true)
        let failedHealth = store.concealed.health(for: grok.cardID)
        XCTAssertEqual(
            failedHealth?.outcome,
            .failed(message: "Network error", recovery: .retryOrWait, retryAt: nil)
        )
        let failedAttention = failedHealth.flatMap { AccountAttention.make($0, now: Date()) }
        XCTAssertEqual(failedAttention?.note, .retry)
        XCTAssertEqual(failedAttention?.countsAsAttention, true)

        let clearedFile = dir.appending(path: "cleared.json", directoryHint: .notDirectory)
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
        try Data(clearedJSON.utf8).write(to: clearedFile)

        let clearedExecutable = dir.appending(path: "jackin-plan-cleared", directoryHint: .notDirectory)
        let clearedScript = """
        #!/bin/sh
        case "$1" in
          --version) echo "jackin 0.1.0"; exit 0 ;;
          usage) cat "\(clearedFile.path)"; exit 0 ;;
        esac
        exit 1
        """
        try Data(clearedScript.utf8).write(to: clearedExecutable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: clearedExecutable.path)
        let clearedConnection = try ValidatedJackinConnection.validate(
            JackinConnectionSettings(binaryPath: clearedExecutable.path, configDirectory: dir.path)
        ).get()
        let clearedSource = ProcessUsageSource()
        let clearedProviders: [ProviderRuntime] = [
            SourceRuntime(account: grok, descriptors: [metric], source: clearedSource) { .success(clearedConnection) },
            SourceRuntime(account: blank, descriptors: [], source: clearedSource) { .success(clearedConnection) }
        ]
        store.apply(providers: clearedProviders, registry: registry)

        await store.refreshAll(force: true)
        let clearedHealth = store.concealed.health(for: grok.cardID)
        XCTAssertEqual(clearedHealth?.outcome, .ok)
        XCTAssertNil(clearedHealth?.notice)
        XCTAssertNil(clearedHealth.flatMap { AccountAttention.make($0, now: Date()) })
    }
}
