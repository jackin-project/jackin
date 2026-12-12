// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import XCTest
@testable import JackinUsage

final class JackinAdapterTests: XCTestCase {
    private static let sampleOverviewJSON = """
    {
      "schema": 3,
      "generated_at": 1797041087,
      "providers": [
        { "id": "claude", "name": "Claude", "status": "connected", "account_count": 3 },
        { "id": "codex", "name": "OpenAI", "status": "connected", "account_count": 2 },
        { "id": "muse", "name": "Muse", "status": "connected", "account_count": 1 },
        { "id": "opencode", "name": "OpenCode", "status": "connected", "account_count": 1 },
        { "id": "grok", "name": "Grok", "status": "connected", "account_count": 1 },
        { "id": "kimi", "name": "Kimi", "status": "connected", "account_count": 1 },
        { "id": "zai", "name": "Z.AI", "status": "connected", "account_count": 1 },
        { "id": "minimax", "name": "MiniMax", "status": "connected", "account_count": 1 },
        { "id": "mimo", "name": "MiMo", "status": "connected", "account_count": 1 },
        { "id": "openrouter", "name": "OpenRouter", "status": "connected", "account_count": 1 },
        { "id": "antigravity", "name": "Google AI", "status": "connected", "account_count": 1 },
        { "id": "openai-platform", "name": "OpenAI API", "status": "connected", "account_count": 1 },
        { "id": "google-cloud-billing", "name": "Google Cloud Billing", "status": "connected", "account_count": 1 },
        { "id": "mystery-ai", "name": "Mystery AI", "status": "connected", "account_count": 1 }
      ],
      "spend_priority": [
        {
          "rank": 1,
          "parallel_count": 1,
          "account_id": "10000002-0000-4000-8000-000000000002",
          "kind": "reset_credit",
          "provider": "OpenAI",
          "account": "codex-pro@example.com",
          "spendable": "1 ready full reset",
          "deadline": "13 Dec (in 20h 55m)",
          "deadline_at": 1797116253,
          "run": "now",
          "recommendation": "Claim reset today or lose it",
          "steps": [
            {
              "spendable": "1 ready full reset",
              "deadline": "13 Dec (in 20h 55m)",
              "deadline_at": 1797116253,
              "recommendation": "Claim reset today or lose it"
            }
          ]
        }
      ],
      "accounts": [
        {
          "account": { "id": "10000001-0000-4000-8000-000000000001", "provider": "claude", "label": "claude-ultra@example.com" },
          "acquisition": "polled_api",
          "freshness": "stale",
          "stale": true,
          "fetched_at": 1797040000,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Ultra",
            "resources": {
              "weekly": { "kind": "consumption", "unit": "percent", "used": 42, "limit": 100, "resets_at": 1797500000, "window_seconds": 604800 },
              "fable": { "kind": "consumption", "unit": "percent", "used": 10, "limit": 100 },
              "prepaidCredits": { "kind": "balance", "unit": "sgd", "available": 15000, "exponent": 2, "currency": "sgd", "expires_at": 1825977600 },
              "prepaidCredits/11111111-1111-4111-8111-111111111111": { "kind": "balance", "unit": "usd", "available": 20000, "exponent": 2, "currency": "usd", "expires_at": 1797267600 },
              "rateLimitResets": { "kind": "balance", "unit": "resets", "available": 2, "expires_at": [1798264252] }
            }
          }
        },
        {
          "account": { "id": "10000002-0000-4000-8000-000000000002", "provider": "codex", "label": "codex-pro@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040908,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Pro 200",
            "resources": {
              "weekly": { "kind": "consumption", "unit": "percent", "used": 18, "limit": 100, "resets_at": 1797542970, "window_seconds": 604800 },
              "credits": { "kind": "balance", "unit": "credits", "available": 4760, "usd": 190.4 },
              "rateLimitResets": { "kind": "balance", "unit": "resets", "available": 1, "expires_at": [1798264252] }
            }
          }
        },
        {
          "account": { "id": "10000003-0000-4000-8000-000000000003", "provider": "claude", "label": "Work Enterprise" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Enterprise",
            "resources": {
              "extraUsage": { "kind": "consumption", "unit": "usd", "used": 25.5, "limit": 100.0 },
              "sonnet": { "kind": "consumption", "unit": "percent", "status": "not_in_plan" }
            }
          }
        },
        {
          "account": { "id": "10000004-0000-4000-8000-000000000004", "provider": "grok", "label": "default" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Team",
            "notice": "Team accounts have no personal quota",
            "extraUsageCap": { "limit": 50, "unit": "usd" },
            "resources": {
              "weekly": { "kind": "consumption", "unit": "percent", "utilization": 0.25, "resets_at": 1797500000, "window_seconds": 604800 }
            }
          }
        },
        {
          "account": { "id": "10000005-0000-4000-8000-000000000005", "provider": "antigravity", "label": "ag@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Google AI Ultra",
            "resources": {
              "gemini-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 0.9, "resets_at": 0, "window_seconds": 18000 },
              "gemini-weekly": { "kind": "quota", "unit": "percent", "remaining_fraction": 0.75, "resets_at": 1797500000, "window_seconds": 604800 },
              "3p-5h": { "kind": "quota", "unit": "percent", "remaining_fraction": 0.5, "resets_at": 1797047233, "window_seconds": 18000 },
              "3p-weekly": { "kind": "quota", "unit": "percent", "remaining_fraction": 0.8, "resets_at": 1797500000, "window_seconds": 604800 }
            }
          }
        },
        {
          "account": { "id": "10000006-0000-4000-8000-000000000006", "provider": "muse", "label": "muse@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Muse Code Max",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 12, "limit": 100, "rolled_over": true },
              "weekly": { "kind": "consumption", "unit": "percent", "used": 13, "limit": 100, "resets_at": 1797500000, "window_seconds": 604800 }
            }
          }
        },
        {
          "account": { "id": "10000007-0000-4000-8000-000000000007", "provider": "opencode", "label": "oc@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Go Plus",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 5, "limit": 100 },
              "weekly": { "kind": "consumption", "unit": "percent", "used": 20, "limit": 100 },
              "monthly": { "kind": "consumption", "unit": "percent", "used": 30, "limit": 100 }
            }
          }
        },
        {
          "account": { "id": "10000008-0000-4000-8000-000000000008", "provider": "openrouter", "label": "or@example.com" },
          "acquisition": "polled_api",
          "freshness": "past_reset",
          "stale": true,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "Pay-as-you-go",
            "resources": {
              "freeRequests": { "kind": "consumption", "unit": "requests", "used": 12, "limit": 50 }
            }
          }
        },
        {
          "account": { "id": "10000009-0000-4000-8000-000000000009", "provider": "zai", "label": "zai@example.com" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "GLM Coding Max",
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 4, "limit": 100 },
              "weekly": { "kind": "consumption", "unit": "percent", "used": 17, "limit": 100 },
              "webSearches": { "kind": "consumption", "unit": "searches", "used": 3, "limit": 1000 },
              "rateLimitResets": { "kind": "balance", "unit": "resets", "available": 1, "expires_at": [1797955199] }
            }
          }
        },
        {
          "account": { "id": "10000010-0000-4000-8000-000000000010", "provider": "kimi", "label": "default" },
          "acquisition": "polled_api",
          "freshness": "past_reset",
          "stale": true,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "resources": {
              "session": { "kind": "consumption", "unit": "percent", "used": 0, "limit": 100 },
              "weekly": { "kind": "consumption", "unit": "percent", "used": 1, "limit": 100 }
            }
          }
        },
        {
          "account": { "id": "10000011-0000-4000-8000-000000000011", "provider": "minimax", "label": "default" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "resources": {
              "general/interval": { "kind": "consumption", "unit": "count", "used": 2, "limit": 100 },
              "general/weekly": { "kind": "consumption", "unit": "count", "used": 10, "limit": 500 }
            }
          }
        },
        {
          "account": { "id": "10000012-0000-4000-8000-000000000012", "provider": "mimo", "label": "default" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "plan": "max",
            "resources": {
              "tokenPlan": { "kind": "consumption", "unit": "credits", "used": 54, "limit": 100 }
            }
          }
        },
        {
          "account": { "id": "10000013-0000-4000-8000-000000000013", "provider": "openai-platform", "label": "Org" },
          "acquisition": "browser_capture",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "resources": {
              "platformCredits": { "kind": "balance", "unit": "usd", "available": 20000, "exponent": 2, "currency": "usd", "expires_at": 1797489688 }
            }
          }
        },
        {
          "account": { "id": "10000014-0000-4000-8000-000000000014", "provider": "google-cloud-billing", "label": "Billing" },
          "acquisition": "browser_capture",
          "freshness": "stale",
          "stale": true,
          "fetched_at": 1797040900,
          "outcome": {
            "state": "failed",
            "kind": "limitation",
            "message": "the browser did not capture the billing data",
            "retry_at": 1797044520,
            "recovery": "retry_or_wait"
          },
          "usage": {
            "resources": {
              "cloudCredits": { "kind": "balance", "unit": "sgd", "available": 35000, "exponent": 2, "currency": "sgd", "expires_at": 1801930122 },
              "freeTrial": { "kind": "offer", "label": "Free trial upgrade", "state": "eligible" }
            }
          }
        },
        {
          "account": { "id": "opaque-string-account-id", "provider": "mystery-ai", "label": "Lab" },
          "acquisition": "polled_api",
          "freshness": "fresh",
          "stale": false,
          "fetched_at": 1797040900,
          "outcome": { "state": "ok" },
          "usage": {
            "resources": {
              "experimentalQuota": { "kind": "future_widget_kind", "label": "Beta preview", "state": "active" },
              "unlimitedSlot": { "kind": "consumption", "unit": "percent", "status": "unlimited" }
            }
          }
        }
      ]
    }
    """

    func testMapsAllRealShapedAccountsIncludingFailuresAndDynamicResources() throws {
        let data = Data(Self.sampleOverviewJSON.utf8)
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: data)
        let mapped = JackinMapper.mapOverview(overview)

        XCTAssertEqual(mapped.accounts.count, 15)
        XCTAssertEqual(mapped.spendFirst.rows.count, 1)
        XCTAssertEqual(mapped.spendFirst.rows.first?.rank, 1)

        let claudeUltra = try XCTUnwrap(mapped.accounts.first { $0.label == "claude-ultra@example.com" })
        XCTAssertEqual(claudeUltra.kind, .claude)
        let ultraDescriptors = mapped.descriptors(for: claudeUltra)
        XCTAssertTrue(ultraDescriptors.contains { $0.title == "Prepaid credits (organization)" })
        XCTAssertTrue(ultraDescriptors.contains { $0.title == "Rate Limit Resets" && $0.sample.showsResetExpiries })
        let ultraSnap = try XCTUnwrap(mapped.snapshot(for: claudeUltra).get())
        XCTAssertEqual(ultraSnap.plan, "Ultra")
        XCTAssertEqual(ultraSnap.refreshedAt, Date(timeIntervalSince1970: 1797040000))
        if case .values(_, _, let prepaidExpiries)? = ultraSnap.line(label: "Prepaid credits (organization)") {
            XCTAssertEqual(prepaidExpiries, [Date(timeIntervalSince1970: 1797267600)])
        } else {
            XCTFail("Expected scalar expires_at to decode on Prepaid credits (organization)")
        }

        let claudeEnt = try XCTUnwrap(mapped.accounts.first { $0.label == "Work Enterprise" })
        let entDescriptors = mapped.descriptors(for: claudeEnt)
        XCTAssertTrue(entDescriptors.contains { $0.key == "extraUsage" && $0.metricLabel == "Spend" })
        XCTAssertFalse(entDescriptors.contains { $0.key == "sonnet" })

        let codex = try XCTUnwrap(mapped.accounts.first { $0.label == "codex-pro@example.com" })
        XCTAssertEqual(codex.kind, .codex)
        let codexSnap = try XCTUnwrap(mapped.snapshot(for: codex).get())
        XCTAssertEqual(codexSnap.plan, "Pro 200")
        let creditsLine = try XCTUnwrap(codexSnap.line(label: "Credits"))
        guard case .values(_, let creditValues, _) = creditsLine else {
            return XCTFail("Expected Credits values")
        }
        XCTAssertTrue(creditValues.contains { $0.kind == .dollars && $0.number == 190.4 })
        let weeklyLine = try XCTUnwrap(codexSnap.line(label: "Weekly"))
        guard case .progress(_, let used, let limit, _, let resetsAt, let periodMs) = weeklyLine else {
            return XCTFail("Expected Weekly progress")
        }
        XCTAssertEqual(used, 18)
        XCTAssertEqual(limit, 100)
        XCTAssertEqual(resetsAt, Date(timeIntervalSince1970: 1797542970))
        XCTAssertEqual(periodMs, 604_800_000)

        let antigravity = try XCTUnwrap(mapped.accounts.first { $0.kind == .antigravity })
        let agDescriptors = mapped.descriptors(for: antigravity)
        XCTAssertTrue(agDescriptors.contains { $0.key == "gemini-5h" && $0.title == "Gemini 5h" && $0.sample.startsOnFirstUse })
        XCTAssertTrue(agDescriptors.contains { $0.key == "3p-5h" && $0.title == "Other 5h" && $0.sample.startsOnFirstUse })
        let agSnap = try XCTUnwrap(mapped.snapshot(for: antigravity).get())
        if case .progress(_, let gUsed, _, _, let gReset, _)? = agSnap.line(label: "Gemini 5h") {
            XCTAssertEqual(gUsed, 10, accuracy: 0.001)
            XCTAssertNil(gReset)
        } else {
            XCTFail("Expected Gemini 5h progress")
        }

        let failedBilling = try XCTUnwrap(mapped.accounts.first { $0.kind == .googleCloudBilling })
        XCTAssertEqual(failedBilling.label, "Billing")
        switch mapped.snapshot(for: failedBilling) {
        case .failure(let failure):
            XCTAssertEqual(failure.message, "the browser did not capture the billing data")
        case .success:
            XCTFail("Expected failed outcome to surface as RefreshFailure")
        }
        let health = try XCTUnwrap(mapped.healthByCardID[failedBilling.cardID])
        XCTAssertTrue(health.dimsReadings)
        XCTAssertEqual(health.acquisition, .browserCapture)

        let grok = try XCTUnwrap(mapped.accounts.first { $0.kind == .grok })
        let grokSnap = try XCTUnwrap(mapped.snapshot(for: grok).get())
        XCTAssertEqual(grokSnap.notice, "Team accounts have no personal quota")

        let unknown = try XCTUnwrap(mapped.accounts.first { $0.label == "Lab" })
        XCTAssertEqual(unknown.kind, .other)
        XCTAssertEqual(unknown.customProviderName, "Mystery AI")
        XCTAssertEqual(unknown.provider.displayName, "Mystery AI")
        let unknownRepeat = JackinMapper.mapOverview(overview).accounts.first { $0.label == "Lab" }
        XCTAssertEqual(unknown.id, unknownRepeat?.id)
        let unknownSnap = try XCTUnwrap(mapped.snapshot(for: unknown).get())
        if case .badge(_, let text)? = unknownSnap.line(label: "Experimental quota") {
            XCTAssertEqual(text, "Beta preview")
        } else {
            XCTFail("Expected unknown resource kind to degrade safely to badge")
        }
    }
}
