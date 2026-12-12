// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import XCTest
@testable import JackinUsage

final class StartsOnFirstUseParityTests: XCTestCase {
    private static let futureReset: Double = 1_800_003_600
    private static let pastReset: Double = 1_799_999_940

    private static let overviewJSON = """
    {
      "schema": 3,
      "generated_at": 1800000000,
      "providers": [
        { "id": "claude", "name": "Claude", "status": "connected", "account_count": 2 },
        { "id": "codex", "name": "OpenAI", "status": "connected", "account_count": 1 },
        { "id": "antigravity", "name": "Google AI", "status": "connected", "account_count": 4 },
        { "id": "muse", "name": "Muse", "status": "connected", "account_count": 2 },
        { "id": "opencode", "name": "OpenCode", "status": "connected", "account_count": 1 },
        { "id": "zai", "name": "Z.AI", "status": "connected", "account_count": 1 },
        { "id": "kimi", "name": "Kimi", "status": "connected", "account_count": 1 }
      ],
      "spend_priority": [],
      "accounts": [
        {
          "account": { "id": "40000001-0000-4000-8000-000000000001", "provider": "antigravity", "label": "ag-idle@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Google AI Ultra",
            "resources": {
              "gemini-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 1800003600, "window_seconds": 18000 },
              "3p-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 0, "window_seconds": 18000 },
              "gemini-weekly": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 1800003600, "window_seconds": 604800 },
              "3p-weekly": { "kind": "quota", "unit": "percent", "remaining_fraction": 0.9, "resets_at": 1800003600, "window_seconds": 604800 },
              "gemini-argon-wtu-weekly": { "kind": "quota", "unit": "percent", "remaining_fraction": 0.8, "resets_at": 1800003600, "window_seconds": 604800 }
            }
          }
        },
        {
          "account": { "id": "40000002-0000-4000-8000-000000000002", "provider": "antigravity", "label": "ag-3p-idle@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Google AI Ultra",
            "resources": {
              "3p-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 1800003600, "window_seconds": 18000 },
              "session": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 1800003600, "window_seconds": 18000 }
            }
          }
        },
        {
          "account": { "id": "40000003-0000-4000-8000-000000000003", "provider": "antigravity", "label": "ag-active@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Google AI Ultra",
            "resources": {
              "gemini-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 0.99965, "resets_at": 1800003600, "window_seconds": 18000 },
              "3p-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 1799999940, "window_seconds": 18000 }
            }
          }
        },
        {
          "account": { "id": "40000004-0000-4000-8000-000000000004", "provider": "antigravity", "label": "ag-rolled@example.com" },
          "acquisition": "polled_api",
          "freshness": "past_reset",
          "stale": true,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Google AI Ultra",
            "resources": {
              "gemini-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "rolled_over": true, "resets_at": 1800003600, "window_seconds": 18000 }
            }
          }
        },
        {
          "account": { "id": "40000005-0000-4000-8000-000000000001", "provider": "claude", "label": "claude-fresh@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Max",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "window_seconds": 18000 },
              "weekly": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "resets_at": 1800003600, "window_seconds": 604800 }
            }
          }
        },
        {
          "account": { "id": "40000006-0000-4000-8000-000000000002", "provider": "claude", "label": "claude-active@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Max",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "resets_at": 1800003600, "window_seconds": 18000 },
              "gemini-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 1800003600, "window_seconds": 18000 }
            }
          }
        },
        {
          "account": { "id": "40000007-0000-4000-8000-000000000001", "provider": "codex", "label": "codex@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Pro",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "window_seconds": 18000 },
              "3p-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 1.0, "resets_at": 1800003600, "window_seconds": 18000 }
            }
          }
        },
        {
          "account": { "id": "40000008-0000-4000-8000-000000000001", "provider": "muse", "label": "muse-fresh@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Muse Code Max",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "resets_at": 0, "window_seconds": 18000 },
              "weekly": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "resets_at": 1800003600, "window_seconds": 604800 }
            }
          }
        },
        {
          "account": { "id": "40000009-0000-4000-8000-000000000002", "provider": "muse", "label": "muse-rolled@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Muse Code Max",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 12, "limit": 100, "rolled_over": true, "window_seconds": 18000 }
            }
          }
        },
        {
          "account": { "id": "40000010-0000-4000-8000-000000000001", "provider": "opencode", "label": "opencode@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Go Plus",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "window_seconds": 18000 },
              "weekly": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "resets_at": 1800003600, "window_seconds": 604800 }
            }
          }
        },
        {
          "account": { "id": "40000011-0000-4000-8000-000000000001", "provider": "zai", "label": "zai@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "window_seconds": 18000 }
            }
          }
        },
        {
          "account": { "id": "40000012-0000-4000-8000-000000000001", "provider": "kimi", "label": "kimi@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1799999900,
          "outcome": { "state": "ok" },
          "usage": {
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100, "window_seconds": 18000 }
            }
          }
        }
      ]
    }
    """

    @MainActor
    private func buildStore() throws -> (mapped: JackinMappedOverview, store: WidgetDataStore) {
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: Data(Self.overviewJSON.utf8))
        let mapped = JackinMapper.mapOverview(overview)
        let source = ProcessUsageSource()
        let runtimes = mapped.accounts.map { account in
            SourceRuntime(account: account, descriptors: mapped.descriptors(for: account), source: source) { .success(.automatic) }
        }
        let store = WidgetDataStore(
            registry: WidgetRegistry.from(runtimes),
            providers: runtimes,
            defaults: isolatedDefaults(),
            now: { mapped.generatedAt }
        )
        store.showsPaceMarks = true
        for account in mapped.accounts {
            store.snapshots[account.cardID] = try mapped.snapshot(for: account).get()
        }
        return (mapped, store)
    }

    private func descriptor(in mapped: JackinMappedOverview, label: String, key: String) throws -> (Account, WidgetDescriptor) {
        let account = try XCTUnwrap(mapped.accounts.first { $0.label == label }, "Missing account \(label)")
        let desc = try XCTUnwrap(mapped.descriptors(for: account).first { $0.key == key }, "Missing descriptor \(key) on \(label)")
        return (account, desc)
    }

    @MainActor
    func testStartsOnFirstUseDescriptorParityAcrossProvidersAndKeys() throws {
        let (mapped, _) = try buildStore()
        let cases: [(label: String, key: String, expected: Bool)] = [
            ("claude-fresh@example.com", "session", true),
            ("ag-idle@example.com", "gemini-5h", true),
            ("ag-idle@example.com", "3p-5h", true),
            ("muse-fresh@example.com", "session", true),
            ("opencode@example.com", "session", true),
            ("claude-fresh@example.com", "weekly", false),
            ("codex@example.com", "session", false),
            ("ag-idle@example.com", "gemini-weekly", false),
            ("ag-idle@example.com", "3p-weekly", false),
            ("ag-idle@example.com", "gemini-argon-wtu-weekly", false),
            ("zai@example.com", "session", false),
            ("kimi@example.com", "session", false),
            ("muse-fresh@example.com", "weekly", false),
            ("opencode@example.com", "weekly", false),
            ("claude-active@example.com", "gemini-5h", false),
            ("codex@example.com", "3p-5h", false),
            ("ag-3p-idle@example.com", "session", false),
        ]

        for entry in cases {
            let (_, desc) = try descriptor(in: mapped, label: entry.label, key: entry.key)
            XCTAssertEqual(desc.sample.startsOnFirstUse, entry.expected, "\(entry.label):\(entry.key)")
        }
    }

    @MainActor
    func testAntigravityIdleResetSuppressionAndFreshSessionWindowParity() throws {
        let (mapped, store) = try buildStore()
        let now = mapped.generatedAt

        let freshCases: [(label: String, key: String)] = [
            ("ag-idle@example.com", "gemini-5h"),
            ("ag-idle@example.com", "3p-5h"),
            ("ag-3p-idle@example.com", "3p-5h"),
            ("claude-fresh@example.com", "session"),
            ("muse-fresh@example.com", "session"),
            ("opencode@example.com", "session"),
        ]

        for entry in freshCases {
            let (_, desc) = try descriptor(in: mapped, label: entry.label, key: entry.key)
            let data = store.concealed.data(for: desc)
            XCTAssertNil(data.resetsAt, "\(entry.label):\(entry.key)")
            XCTAssertTrue(data.isFreshSessionWindow, "\(entry.label):\(entry.key)")
            XCTAssertNil(data.compactResetText(now: now), "\(entry.label):\(entry.key)")
            XCTAssertNil(data.paceMark(now: now), "\(entry.label):\(entry.key)")
            if case .bar(_, _, _, let reset, _) = data.dashboardRow(now: now).mark {
                XCTAssertNil(reset, "\(entry.label):\(entry.key)")
            } else {
                XCTFail("Expected bar row for \(entry.label):\(entry.key)")
            }
        }

        let activeAntigravity = try descriptor(in: mapped, label: "ag-active@example.com", key: "gemini-5h").1
        let activeAntigravityData = store.concealed.data(for: activeAntigravity)
        XCTAssertEqual(activeAntigravityData.resetsAt, Date(timeIntervalSince1970: Self.futureReset))
        XCTAssertFalse(activeAntigravityData.isFreshSessionWindow)
        XCTAssertNotNil(activeAntigravityData.compactResetText(now: now))
        XCTAssertNotNil(activeAntigravityData.paceMark(now: now))

        let pastAntigravity = try descriptor(in: mapped, label: "ag-active@example.com", key: "3p-5h").1
        let pastAntigravityData = store.concealed.data(for: pastAntigravity)
        XCTAssertEqual(pastAntigravityData.resetsAt, Date(timeIntervalSince1970: Self.pastReset))
        XCTAssertFalse(pastAntigravityData.isFreshSessionWindow)
        XCTAssertEqual(pastAntigravityData.compactResetText(now: now), Formatters.imminent)

        for (label, key) in [
            ("ag-idle@example.com", "gemini-weekly"),
            ("claude-active@example.com", "gemini-5h"),
            ("claude-active@example.com", "session"),
        ] {
            let (_, desc) = try descriptor(in: mapped, label: label, key: key)
            let data = store.concealed.data(for: desc)
            XCTAssertEqual(data.resetsAt, Date(timeIntervalSince1970: Self.futureReset), "\(label):\(key)")
            XCTAssertFalse(data.isFreshSessionWindow, "\(label):\(key)")
            XCTAssertNotNil(data.compactResetText(now: now), "\(label):\(key)")
            XCTAssertNotNil(data.paceMark(now: now), "\(label):\(key)")
        }

        let museRolled = try descriptor(in: mapped, label: "muse-rolled@example.com", key: "session").1
        let museRolledData = store.concealed.data(for: museRolled)
        XCTAssertTrue(museRolledData.isRolledOver)
        XCTAssertFalse(museRolledData.isFreshSessionWindow)

        let agRolled = try descriptor(in: mapped, label: "ag-rolled@example.com", key: "gemini-5h").1
        let agRolledData = store.concealed.data(for: agRolled)
        XCTAssertEqual(agRolledData.resetsAt, Date(timeIntervalSince1970: Self.futureReset))
        XCTAssertTrue(agRolledData.isRolledOver)
        XCTAssertFalse(agRolledData.isFreshSessionWindow)
    }
}
