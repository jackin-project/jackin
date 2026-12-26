// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

import Foundation
import XCTest
@testable import JackinUsage

final class JackinAdapterTests: XCTestCase {
    private static let sampleOverviewJSON = """
    {
      "schema": 4,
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
          "start": "now",
          "start_by": 1797040000,
          "available_at": 1797041087,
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
        let orgKey = "prepaidCredits/11111111-1111-4111-8111-111111111111"
        XCTAssertEqual(ultraSnap.lineTitles?[orgKey], "Prepaid credits (organization)")
        if case .values(_, _, let prepaidExpiries)? = ultraSnap.line(label: orgKey) {
            XCTAssertEqual(prepaidExpiries, [Date(timeIntervalSince1970: 1797267600)])
        } else {
            XCTFail("Expected scalar expires_at to decode on Prepaid credits (organization)")
        }

        let claudeEnt = try XCTUnwrap(mapped.accounts.first { $0.label == "Work Enterprise" })
        let entDescriptors = mapped.descriptors(for: claudeEnt)
        XCTAssertTrue(entDescriptors.contains { $0.key == "extraUsage" && $0.metricLabel == "extraUsage" && $0.title == "Spend" })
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
        guard case .progress(_, let used, let limit, _, let resetsAt, let periodMs, _) = weeklyLine else {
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
        if case .progress(_, let gUsed, _, _, let gReset, _, _)? = agSnap.line(label: "Gemini 5h") {
            XCTAssertEqual(gUsed, 10, accuracy: 0.001)
            XCTAssertNil(gReset)
        } else {
            XCTFail("Expected Gemini 5h progress")
        }

        let failedBilling = try XCTUnwrap(mapped.accounts.first { $0.kind == .googleCloudBilling })
        XCTAssertEqual(failedBilling.label, "Billing")
        let billingSnap = try XCTUnwrap(mapped.snapshot(for: failedBilling).get())
        XCTAssertNotNil(billingSnap.line(label: "Cloud credits"))
        XCTAssertNotNil(billingSnap.line(label: "Free trial"))
        let health = try XCTUnwrap(mapped.healthByCardID[failedBilling.cardID])
        guard case .failed(let billingFailure, let billingRecovery, _) = health.outcome else {
            return XCTFail("Expected failed health outcome on google-cloud-billing")
        }
        XCTAssertEqual(billingFailure, "the browser did not capture the billing data")
        XCTAssertEqual(billingRecovery, .retryOrWait)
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

    @MainActor
    func testMapsAmountHistoryRangesRolledOverStartsAtUnboundedCurrencyAndDistinctOtherFamilies() async throws {
        let json = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "providers": [
            { "id": "kimi", "name": "Kimi", "status": "connected", "account_count": 1 },
            { "id": "claude", "name": "Claude", "status": "connected", "account_count": 1 },
            { "id": "mystery-ai", "name": "Mystery AI", "status": "connected", "account_count": 1 },
            { "id": "beta-ai", "name": "Beta AI", "status": "connected", "account_count": 1 }
          ],
          "spend_priority": [],
          "accounts": [
            {
              "account": { "id": "20000001-0000-4000-8000-000000000001", "provider": "kimi", "label": "default" },
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797041000,
              "outcome": { "state": "ok" },
              "usage": {
                "resources": {
                  "session": { "kind": "consumption", "unit": "percent", "used": 80, "limit": 100, "rolled_over": true, "starts_at": 1797040000, "resets_at": 1797058000 },
                  "gemini-weekly": { "kind": "quota", "unit": "count", "remaining": 42, "rolled_over": true },
                  "booster": { "kind": "balance", "unit": "millionths_of_cent", "available": 125000000, "limit": 500000000 },
                  "monthlyChargeUsed": { "kind": "amount", "unit": "minor_currency", "exponent": 2, "currency": "usd", "amount": 1250 }
                }
              }
            },
            {
              "account": { "id": "20000002-0000-4000-8000-000000000002", "provider": "claude", "label": "unbounded@example.com" },
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797041000,
              "outcome": { "state": "ok" },
              "usage": {
                "resources": {
                  "prepaidCredits/11111111-1111-4111-8111-111111111111": { "kind": "balance", "unit": "usd", "available": 10000, "exponent": 2, "currency": "usd" },
                  "prepaidCredits/22222222-2222-4222-8222-222222222222": { "kind": "balance", "unit": "usd", "available": 25000, "exponent": 2, "currency": "usd" },
                  "extraUsage": { "kind": "consumption", "unit": "usd", "used": 12.5 }
                }
              }
            },
            {
              "account": { "id": "20000003-0000-4000-8000-000000000003", "provider": "mystery-ai", "label": "One" },
              "outcome": { "state": "ok" },
              "usage": { "resources": {} }
            },
            {
              "account": { "id": "20000004-0000-4000-8000-000000000004", "provider": "beta-ai", "label": "Two" },
              "outcome": { "state": "ok" },
              "usage": {
                "resources": {
                  "session": { "kind": "consumption", "unit": "percent", "used": 10, "limit": 100, "window_seconds": 1e20 }
                }
              }
            },
            {
              "account": { "id": "20000005-0000-4000-8000-000000000005", "provider": "codex", "label": "failed-cached@example.com" },
              "acquisition": "polled_api",
              "freshness": "stale",
              "stale": true,
              "outcome": { "state": "failed", "kind": "service", "message": "upstream 503" },
              "usage": {
                "plan": "Pro",
                "resources": {
                  "weekly": { "kind": "consumption", "unit": "percent", "used": 33, "limit": 100 }
                }
              }
            },
            {
              "account": { "id": "20000006-0000-4000-8000-000000000006", "provider": "zai", "label": "failed-empty@example.com" },
              "outcome": { "state": "failed", "kind": "service", "message": "auth expired" },
              "usage": null
            }
          ]
        }
        """
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: Data(json.utf8))
        let mapped = JackinMapper.mapOverview(overview)

        let kimi = try XCTUnwrap(mapped.accounts.first { $0.kind == .kimi })
        let kimiSnap = try XCTUnwrap(mapped.snapshot(for: kimi).get())
        if case .values(_, let amountValues, _)? = kimiSnap.line(label: "Monthly charge used") {
            XCTAssertEqual(amountValues.first?.kind, .dollars)
            XCTAssertEqual(amountValues.first?.currencyCode, "USD")
            XCTAssertEqual(amountValues.first?.number ?? 0, 12.5, accuracy: 0.001)
        } else {
            XCTFail("Expected amount resource to map as dollars")
        }
        if case .values(_, let boosterValues, _)? = kimiSnap.line(label: "Booster") {
            XCTAssertEqual(boosterValues.first?.kind, .count)
            XCTAssertEqual(boosterValues.first?.label, "cents")
            XCTAssertEqual(boosterValues.first?.number ?? 0, 125, accuracy: 0.001)
        } else {
            XCTFail("Expected millionths_of_cent booster resource to map as cents")
        }
        if case .progress(_, let used, _, _, _, let periodMs, let rolledOver)? = kimiSnap.line(label: "Session") {
            XCTAssertEqual(used, 0)
            XCTAssertEqual(periodMs, 18_000_000)
            XCTAssertTrue(rolledOver)
        } else {
            XCTFail("Expected rolled-over Session progress with derived periodMs")
        }
        if case .values(_, let rolledQuotaValues, _)? = kimiSnap.line(label: "Gemini Weekly") {
            XCTAssertEqual(rolledQuotaValues.first?.kind, .count)
            XCTAssertEqual(rolledQuotaValues.first?.label, "count")
            XCTAssertEqual(rolledQuotaValues.first?.number ?? 0, 42, accuracy: 0.001)
        } else {
            XCTFail("Expected rolled-over count-only quota to preserve scalar count value")
        }

        let claude = try XCTUnwrap(mapped.accounts.first { $0.kind == .claude })
        let claudeSnap = try XCTUnwrap(mapped.snapshot(for: claude).get())
        if case .values(_, let extraValues, _)? = claudeSnap.line(label: "extraUsage") {
            XCTAssertEqual(extraValues.first?.kind, .dollars)
            XCTAssertEqual(extraValues.first?.currencyCode, "USD")
            XCTAssertEqual(extraValues.first?.number ?? 0, 12.5, accuracy: 0.001)
        } else {
            XCTFail("Expected unbounded currency consumption to map as dollars")
        }

        let beta = try XCTUnwrap(mapped.accounts.first { $0.label == "Two" })
        let betaSnap = try XCTUnwrap(mapped.snapshot(for: beta).get())
        if case .progress(_, _, _, _, _, let overflowPeriodMs, _)? = betaSnap.line(label: "Session") {
            XCTAssertNil(overflowPeriodMs)
        } else {
            XCTFail("Expected extreme window_seconds to drop periodMs without trapping")
        }

        let failedCached = try XCTUnwrap(mapped.accounts.first { $0.kind == .codex })
        let failedCachedSnap = try XCTUnwrap(mapped.snapshot(for: failedCached).get())
        let failedCachedHealth = try XCTUnwrap(mapped.healthByCardID[failedCached.cardID])
        XCTAssertTrue(failedCachedHealth.dimsReadings)

        let failedEmpty = try XCTUnwrap(mapped.accounts.first { $0.kind == .zai })
        if case .failure(let emptyFailure) = mapped.snapshot(for: failedEmpty) {
            XCTAssertEqual(emptyFailure.message, "auth expired")
        } else {
            XCTFail("Expected failed outcome with null usage to return RefreshFailure")
        }

        let entOverview = try JSONDecoder().decode(
            JackinWireOverview.self,
            from: Data(json.replacingOccurrences(of: "\"usage\": {", with: "\"usage\": { \"plan\": \"Enterprise\",").utf8)
        )
        let entMapped = JackinMapper.mapOverview(entOverview)
        let mystery = try XCTUnwrap(mapped.accounts.first { $0.label == "One" })
        let kimiDescriptors = mapped.descriptors(for: kimi)
        let claudeDescriptors = mapped.descriptors(for: claude)
        let mysteryDescriptors = mapped.descriptors(for: mystery)
        let betaDescriptors = mapped.descriptors(for: beta)
        let failedCachedDescriptors = mapped.descriptors(for: failedCached)
        let claudeEntSnap = try XCTUnwrap(entMapped.snapshot(for: claude).get())

        let source = ProcessUsageSource()
        let runtimes = [
            SourceRuntime(account: kimi, descriptors: kimiDescriptors, source: source) { .success(.automatic) },
            SourceRuntime(account: claude, descriptors: claudeDescriptors, source: source) { .success(.automatic) },
            SourceRuntime(account: mystery, descriptors: mysteryDescriptors, source: source) { .success(.automatic) },
            SourceRuntime(account: beta, descriptors: betaDescriptors, source: source) { .success(.automatic) },
            SourceRuntime(account: failedCached, descriptors: failedCachedDescriptors, source: source) { .success(.automatic) },
        ]
        let registry = WidgetRegistry.from(runtimes)
        let store = WidgetDataStore(registry: registry, providers: runtimes, defaults: isolatedDefaults())
        store.accountHealth = mapped.healthByCardID
        store.snapshots = [
            kimi.cardID: kimiSnap,
            claude.cardID: claudeSnap,
            failedCached.cardID: failedCachedSnap,
        ]
        let sessionDescriptor = try XCTUnwrap(kimiDescriptors.first { $0.key == "session" })
        let storedData = store.concealed.data(for: sessionDescriptor)
        XCTAssertTrue(storedData.isRolledOver)

        let failedWeeklyDesc = try XCTUnwrap(failedCachedDescriptors.first { $0.key == "weekly" })
        let (failedData, failedNotice, failedHealthOut) = (
            store.concealed.data(for: failedWeeklyDesc),
            store.concealed.notice(for: failedCached.cardID),
            store.concealed.health(for: failedCached.cardID)
        )
        XCTAssertTrue(failedData.hasData)
        XCTAssertEqual(failedData.used, 33)
        XCTAssertEqual(failedNotice, "upstream 503")
        XCTAssertEqual(failedHealthOut?.dimsReadings, true)

        let orgOne = try XCTUnwrap(claudeDescriptors.first { $0.key == "prepaidCredits/11111111-1111-4111-8111-111111111111" })
        let orgTwo = try XCTUnwrap(claudeDescriptors.first { $0.key == "prepaidCredits/22222222-2222-4222-8222-222222222222" })
        let extraDesc = try XCTUnwrap(claudeDescriptors.first { $0.key == "extraUsage" })
        let (oneData, twoData, proExtraData) = (
            store.concealed.data(for: orgOne),
            store.concealed.data(for: orgTwo),
            store.concealed.data(for: extraDesc)
        )
        XCTAssertEqual(oneData.title, "Prepaid credits (organization)")
        XCTAssertEqual(twoData.title, "Prepaid credits (organization)")
        XCTAssertEqual(oneData.values.first?.number ?? 0, 100, accuracy: 0.001)
        XCTAssertEqual(twoData.values.first?.number ?? 0, 250, accuracy: 0.001)
        XCTAssertEqual(proExtraData.title, "Extra usage spent")
        XCTAssertEqual(proExtraData.values.first?.number ?? 0, 12.5, accuracy: 0.001)

        store.snapshots[claude.cardID] = claudeEntSnap
        let entExtraData = store.concealed.data(for: extraDesc)
        XCTAssertEqual(entExtraData.title, "Spend")
        XCTAssertEqual(entExtraData.values.first?.number ?? 0, 12.5, accuracy: 0.001)

        let families = DashboardFamily.make(
            groups: [
                ProviderMetrics(provider: mystery.provider, metrics: mysteryDescriptors),
                ProviderMetrics(provider: beta.provider, metrics: betaDescriptors),
            ],
            line: { DashboardLine(descriptor: $0, data: $0.sample) }
        )
        XCTAssertEqual(families.count, 2)
        XCTAssertEqual(families.map(\.provider.displayName), ["Mystery AI", "Beta AI"])
        let otherRuntimes = [
            SourceRuntime(account: mystery, descriptors: mysteryDescriptors, source: source) { .success(.automatic) },
            SourceRuntime(account: beta, descriptors: betaDescriptors, source: source) { .success(.automatic) },
        ]
        let layout = LayoutStore(registry: WidgetRegistry.from(otherRuntimes), defaults: isolatedDefaults())
        let reordered = layout.reorderFamily(dragged: mystery.provider.familyID, target: beta.provider.familyID)
        let orderedNames = layout.orderedProviders().map(\.displayName)
        XCTAssertTrue(reordered)
        XCTAssertEqual(orderedNames, ["Beta AI", "Mystery AI"])

        let detailsJSON = """
        {
          "schema": 4,
          "accounts": [
            {
              "account": { "id": "20000001-0000-4000-8000-000000000001", "provider": "kimi", "label": "default" },
              "usage": {
                "history": {
                  "ranges": {
                    "today": { "observedDays": 1, "totals": { "tokens": 1200, "turns": 3 }, "by_model": { "kimi-k2": { "tokens": 1200, "turns": 3 } } },
                    "yesterday": { "observedDays": 1, "totals": { "tokens": 800, "turns": 2 } },
                    "last30": { "observedDays": 14, "totals": { "tokens": 50000 } }
                  }
                }
              }
            }
          ]
        }
        """
        let detailsDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: Data(detailsJSON.utf8))
        let detailsInput = try JackinMapper.mapDetails(detailsDoc, for: kimi.id)
        XCTAssertEqual(detailsInput.history?.today?.observedDays, 1)
        XCTAssertEqual(detailsInput.history?.today?.totals["tokens"], 1200)
        XCTAssertEqual(detailsInput.history?.today?.byModel["kimi-k2"]?["turns"], 3)
        XCTAssertEqual(detailsInput.history?.last30?.totals["tokens"], 50_000)

        let openrouterDetailsJSON = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "20000002-0000-4000-8000-000000000002", "provider": "openrouter", "label": "default" },
              "details": ["Extra usage cap · 50 USD", "Pay-as-you-go cap: $50", "Tier: Pro", "Activity · 2026-12-11 · spend 1.25 · tokens 600"],
              "usage": {
                "extraUsageCap": { "limit": 50, "unit": "usd" },
                "key_type": "management",
                "period_spend": {
                  "today": { "spend": "0.45", "byokSpend": "0.05" },
                  "thisWeek": { "spend": "4.20", "byokSpend": "0.10" },
                  "thisMonth": { "spend": "18.75", "byokSpend": "0.25" }
                },
                "activity": {
                  "expected_days": 30,
                  "observed_days": 9,
                  "as_of": "2026-12-12",
                  "days": {
                    "2026-11-07": {
                      "totals": { "spend": "99.00", "tokens": 99999 },
                      "by_model": { "stale/old-model": { "spend": "99.00", "tokens": 99999 } }
                    },
                    "2026-12-10": {
                      "totals": {
                        "spend": "2.50",
                        "byokSpend": "0.30",
                        "tokens": 5000,
                        "inputTokens": 3000,
                        "cacheReadTokens": 1000,
                        "outputTokens": 800,
                        "reasoningTokens": 200
                      },
                      "by_model": {
                        "anthropic/claude-sonnet": { "spend": "1.50", "byokSpend": "0.20", "tokens": 3000 },
                        "openai/gpt-5.4": { "spend": "0.60", "tokens": 1200 },
                        "google/gemini-3-pro": { "spend": "0.40", "tokens": 800 }
                      }
                    },
                    "2026-12-11": {
                      "totals": {
                        "spend": "3.50",
                        "byokSpend": "0.40",
                        "tokens": 7000,
                        "inputTokens": 4200,
                        "cacheReadTokens": 1400,
                        "outputTokens": 1100,
                        "reasoningTokens": 300
                      },
                      "by_model": {
                        "anthropic/claude-sonnet": { "spend": "1.20", "byokSpend": "0.10", "tokens": 2500 },
                        "deepseek/deepseek-r1": { "spend": "0.90", "tokens": 1800 },
                        "x-ai/grok-4": { "spend": "0.80", "tokens": 1600 },
                        "meta-llama/llama-4-maverick": { "spend": "0.60", "tokens": 1100 }
                      }
                    },
                    "2026-12-12": {
                      "totals": { "spend": "50.00", "tokens": 50000 },
                      "by_model": { "future/today-model": { "spend": "50.00", "tokens": 50000 } }
                    },
                    "2026-12-13": {
                      "totals": { "spend": "60.00", "tokens": 60000 },
                      "by_model": { "future/tomorrow-model": { "spend": "60.00", "tokens": 60000 } }
                    }
                  },
                  "yesterday": {
                    "observedDays": 1,
                    "expectedDays": 1,
                    "totals": {
                      "spend": "1.25",
                      "byokSpend": "0.15",
                      "tokens": 600,
                      "inputTokens": 350,
                      "cacheReadTokens": 100,
                      "outputTokens": 120,
                      "reasoningTokens": 30
                    },
                    "by_model": {
                      "anthropic/claude-sonnet": { "spend": "1.25", "byokSpend": "0.15", "tokens": 600 }
                    }
                  },
                  "prior30Days": {
                    "spend": "6.00",
                    "byokSpend": "0.70",
                    "tokens": 18000,
                    "inputTokens": 10000,
                    "cacheReadTokens": 4000,
                    "outputTokens": 3200,
                    "reasoningTokens": 800
                  }
                }
              }
            }
          ]
        }
        """
        let openrouterID = try XCTUnwrap(UUID(uuidString: "20000002-0000-4000-8000-000000000002"))
        let openrouterDetails = try ProcessUsageSource.decodeDetailsResult(
            JackinProcessResult(status: 0, stdout: Data(openrouterDetailsJSON.utf8), stderr: Data()),
            for: openrouterID
        )
        XCTAssertEqual(openrouterDetails.lines, ["Tier: Pro", "Activity · 2026-12-11 · spend 1.25 · tokens 600"])
        XCTAssertEqual(openrouterDetails.extraUsageCap, ExtraUsageCapInput(limit: 50, unit: "usd"))
        XCTAssertEqual(openrouterDetails.keyType, .management)
        XCTAssertNil(openrouterDetails.history)
        let activity = try XCTUnwrap(openrouterDetails.activity)
        XCTAssertEqual(activity.expectedDays, 30)
        XCTAssertEqual(activity.observedDays, 9)
        XCTAssertEqual(activity.asOf, Calendar.utcDay(from: "2026-12-12"))
        XCTAssertEqual(activity.days.count, 5)
        XCTAssertEqual(activity.yesterday?.observedDays, 1)
        XCTAssertEqual(activity.yesterday?.expectedDays, 1)
        XCTAssertEqual(activity.yesterday?.totals["spend"], 1.25)
        XCTAssertEqual(activity.yesterday?.totals["byokSpend"], 0.15)
        XCTAssertEqual(activity.yesterday?.totals["tokens"], 600)
        XCTAssertEqual(activity.yesterday?.byModel["anthropic/claude-sonnet"]?["spend"], 1.25)
        XCTAssertEqual(activity.yesterday?.byModel["anthropic/claude-sonnet"]?["byokSpend"], 0.15)
        XCTAssertEqual(activity.yesterday?.byModel["anthropic/claude-sonnet"]?["tokens"], 600)
        XCTAssertEqual(activity.prior30Days?["spend"], 6.00)
        XCTAssertEqual(activity.prior30Days?["byokSpend"], 0.70)
        XCTAssertEqual(activity.prior30Days?["tokens"], 18_000)

        let mappedOpenRouter = JackinDetails.make(openrouterDetails, now: Date(timeIntervalSince1970: 1797041087))
        XCTAssertEqual(mappedOpenRouter.extraUsageCap, "$50")
        XCTAssertEqual(mappedOpenRouter.keyType, .management)
        let openRouterHistory = try XCTUnwrap(mappedOpenRouter.history)
        XCTAssertEqual(openRouterHistory.days.count, 5)
        XCTAssertEqual(openRouterHistory.reported[.yesterday]?[.spend], 1.25)
        XCTAssertEqual(openRouterHistory.reported[.yesterday]?[.byokSpend], 0.15)
        XCTAssertEqual(openRouterHistory.reported[.yesterday]?[.tokens], 600)
        XCTAssertEqual(openRouterHistory.reported[.priorDays(30)]?[.spend], 6.00)
        XCTAssertEqual(openRouterHistory.reported[.priorDays(30)]?[.byokSpend], 0.70)
        XCTAssertEqual(openRouterHistory.reported[.priorDays(30)]?[.tokens], 18_000)
        XCTAssertNil(openRouterHistory.reported[.lastDays(30)])
        XCTAssertNil(openRouterHistory.reportedModels[.priorDays(30)]?["stale/old-model"])
        XCTAssertNil(openRouterHistory.reportedModels[.priorDays(30)]?["future/today-model"])
        XCTAssertNil(openRouterHistory.reportedModels[.priorDays(30)]?["future/tomorrow-model"])
        XCTAssertEqual(try XCTUnwrap(openRouterHistory.reportedModels[.priorDays(30)]?["anthropic/claude-sonnet"]?[.spend]), 2.70, accuracy: 1e-9)
        XCTAssertEqual(try XCTUnwrap(openRouterHistory.reportedModels[.priorDays(30)]?["anthropic/claude-sonnet"]?[.byokSpend]), 0.30, accuracy: 1e-9)
        XCTAssertEqual(openRouterHistory.reportedModels[.priorDays(30)]?["anthropic/claude-sonnet"]?[.tokens], 5500)

        let priorBreakdown = UsageBreakdown(.priorDays(30), in: openRouterHistory)
        XCTAssertEqual(priorBreakdown.modelFigures, [.cost, .tokens])
        XCTAssertEqual(priorBreakdown.figures, ["$6", "18K tokens", "$0.70 BYOK"])
        XCTAssertEqual(priorBreakdown.models(by: .cost).map(\.name), [
            "anthropic/claude-sonnet", "deepseek/deepseek-r1", "x-ai/grok-4", "meta-llama/llama-4-maverick", "openai/gpt-5.4", "Other",
        ])
        XCTAssertEqual(priorBreakdown.models(by: .tokens).map(\.name), [
            "anthropic/claude-sonnet", "deepseek/deepseek-r1", "x-ai/grok-4", "openai/gpt-5.4", "meta-llama/llama-4-maverick", "Other",
        ])
        XCTAssertEqual(try XCTUnwrap(priorBreakdown.models(by: .cost).last?.dollars), 0.40, accuracy: 1e-9)
        XCTAssertEqual(try XCTUnwrap(priorBreakdown.models(by: .tokens).last?.tokens), 800, accuracy: 1e-9)

        let openrouterProvider = Provider(id: "openrouter@\(openrouterID.uuidString.lowercased())", kind: .openrouter)
        let rows = JackinHistoryMapper.rows(for: openrouterProvider, history: openRouterHistory)
        XCTAssertEqual(rows.map(\.line.descriptor.key), [
            "history/spendToday", "history/yesterday", "history/spendWeek", "history/spendMonth", "history/prior30",
        ])
        XCTAssertEqual(rows[0].breakdown?.totals[.tokens], nil)
        XCTAssertEqual(rows[0].breakdown?.modelFigures, [])
        XCTAssertEqual(rows[1].line.data.values.map(\.number), [1.25, 600])
        XCTAssertEqual(rows[4].line.data.values.map(\.number), [6.00, 18_000])

        XCTAssertNil(try JackinMapper.mapDetails(detailsDoc, for: kimi.id).extraUsageCap)
        for invalidLimit in [-5, Double.nan, Double.infinity] {
            let invalidInput = JackinDetailsInput(
                account: openrouterID,
                lines: [],
                resets: [],
                history: nil,
                periodSpend: nil,
                extraUsageCap: ExtraUsageCapInput(limit: invalidLimit, unit: "usd")
            )
            XCTAssertNil(JackinDetails.make(invalidInput, now: Date(timeIntervalSince1970: 1797041087)).extraUsageCap)
        }

        let staleOpenrouterJSON = openrouterDetailsJSON.replacingOccurrences(of: "\"as_of\": \"2026-12-12\"", with: "\"as_of\": \"2026-12-11\"")
        let staleDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: Data(staleOpenrouterJSON.utf8))
        let staleDetails = try JackinMapper.mapDetails(staleDoc, for: openrouterID)
        XCTAssertNil(staleDetails.activity)
        XCTAssertTrue(staleDetails.lines.contains("Activity · 2026-12-11 · spend 1.25 · tokens 600"))

        let missingAsOfJSON = openrouterDetailsJSON.replacingOccurrences(of: "\"as_of\": \"2026-12-12\",", with: "")
        let missingAsOfDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: Data(missingAsOfJSON.utf8))
        XCTAssertNil(try JackinMapper.mapDetails(missingAsOfDoc, for: openrouterID).activity)

        let missingGeneratedAtJSON = openrouterDetailsJSON.replacingOccurrences(of: "\"generated_at\": 1797041087,", with: "")
        let missingGeneratedAtDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: Data(missingGeneratedAtJSON.utf8))
        XCTAssertNil(try JackinMapper.mapDetails(missingGeneratedAtDoc, for: openrouterID).activity)

        let signedAsOfJSON = openrouterDetailsJSON.replacingOccurrences(of: "\"as_of\": \"2026-12-12\"", with: "\"as_of\": \"+026-12-12\"")
        let signedAsOfDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: Data(signedAsOfJSON.utf8))
        XCTAssertNil(try JackinMapper.mapDetails(signedAsOfDoc, for: openrouterID).activity)

        let emptyActivityJSON = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "20000002-0000-4000-8000-000000000002", "provider": "openrouter", "label": "default" },
              "usage": { "resources": {}, "activity": {} }
            }
          ]
        }
        """
        let emptyActivityDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: Data(emptyActivityJSON.utf8))
        XCTAssertNil(try JackinMapper.mapDetails(emptyActivityDoc, for: openrouterID).activity)
    }

    @MainActor
    func testMapsExtraUsageCapOverviewBadgeAndOmitsWhenAbsentOrNegative() throws {
        let json = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "providers": [
            { "id": "grok", "name": "Grok", "status": "connected", "account_count": 3 }
          ],
          "spend_priority": [],
          "accounts": [
            {
              "account": { "id": "30000001-0000-4000-8000-000000000001", "provider": "grok", "label": "with-cap@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "SuperGrok Heavy",
                "extraUsageCap": { "limit": 75.5, "unit": "usd" },
                "resources": {
                  "weekly": { "kind": "consumption", "unit": "percent", "used": 10, "limit": 100 }
                }
              }
            },
            {
              "account": { "id": "30000002-0000-4000-8000-000000000002", "provider": "grok", "label": "no-cap@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "SuperGrok",
                "resources": {
                  "weekly": { "kind": "consumption", "unit": "percent", "used": 20, "limit": 100 }
                }
              }
            },
            {
              "account": { "id": "30000003-0000-4000-8000-000000000003", "provider": "grok", "label": "negative-cap@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "SuperGrok",
                "extraUsageCap": { "limit": -5, "unit": "usd" },
                "resources": {
                  "weekly": { "kind": "consumption", "unit": "percent", "used": 30, "limit": 100 }
                }
              }
            }
          ]
        }
        """
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: Data(json.utf8))
        let mapped = JackinMapper.mapOverview(overview)

        let withCap = try XCTUnwrap(mapped.accounts.first { $0.label == "with-cap@example.com" })
        let noCap = try XCTUnwrap(mapped.accounts.first { $0.label == "no-cap@example.com" })
        let negCap = try XCTUnwrap(mapped.accounts.first { $0.label == "negative-cap@example.com" })

        let capDescriptor = try XCTUnwrap(mapped.descriptors(for: withCap).first { $0.key == "extraUsageCap" })
        XCTAssertEqual(capDescriptor.title, "Pay-as-you-go cap")
        let withCapSnap = try XCTUnwrap(mapped.snapshot(for: withCap).get())
        if case .badge(let label, let text)? = withCapSnap.line(label: "Pay-as-you-go cap") {
            XCTAssertEqual(label, "Pay-as-you-go cap")
            XCTAssertEqual(text, "$75.50")
        } else {
            XCTFail("Expected Pay-as-you-go cap badge line on overview snapshot")
        }

        let source = ProcessUsageSource()
        let runtimes = mapped.accounts.map { account in
            SourceRuntime(account: account, descriptors: mapped.descriptors(for: account), source: source) { .success(.automatic) }
        }
        let store = WidgetDataStore(registry: WidgetRegistry.from(runtimes), providers: runtimes, defaults: isolatedDefaults())
        store.snapshots = [withCap.cardID: withCapSnap]
        XCTAssertEqual(store.concealed.data(for: capDescriptor).valueText, "$75.50")

        XCTAssertFalse(mapped.descriptors(for: noCap).contains { $0.key == "extraUsageCap" })
        XCTAssertNil(try mapped.snapshot(for: noCap).get().line(label: "Pay-as-you-go cap"))
        XCTAssertFalse(mapped.descriptors(for: negCap).contains { $0.key == "extraUsageCap" })
        XCTAssertNil(try mapped.snapshot(for: negCap).get().line(label: "Pay-as-you-go cap"))
    }

    @MainActor
    func testSameProviderAccountsSharingEightHexUUIDPrefixDoNotCollide() throws {
        let json = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "providers": [
            { "id": "claude", "name": "Claude", "status": "connected", "account_count": 2 },
            { "id": "codex", "name": "OpenAI", "status": "connected", "account_count": 1 }
          ],
          "spend_priority": [],
          "accounts": [
            {
              "account": { "id": "10000001-0000-4000-8000-000000000001", "provider": "claude", "label": "first@example.invalid" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "Ultra",
                "resources": {
                  "session": { "kind": "consumption", "unit": "percent", "used": 12, "limit": 100 }
                }
              }
            },
            {
              "account": { "id": "10000001-0000-4000-8000-000000000002", "provider": "claude", "label": "second@example.invalid" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "Pro",
                "resources": {
                  "session": { "kind": "consumption", "unit": "percent", "used": 67, "limit": 100 }
                }
              }
            },
            {
              "account": { "id": "10000001-0000-4000-8000-000000000001", "provider": "codex", "label": "codex@example.invalid" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "Plus",
                "resources": {
                  "session": { "kind": "consumption", "unit": "percent", "used": 89, "limit": 100 }
                }
              }
            }
          ]
        }
        """
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: Data(json.utf8))
        let mapped = JackinMapper.mapOverview(overview)

        XCTAssertEqual(mapped.accounts.count, 3)
        XCTAssertEqual(Set(mapped.accounts.map(\.cardID)).count, 3)
        XCTAssertEqual(mapped.descriptorsByCardID.count, 3)
        XCTAssertEqual(mapped.snapshotsByCardID.count, 3)
        XCTAssertEqual(mapped.healthByCardID.count, 3)

        let first = try XCTUnwrap(mapped.accounts.first { $0.label == "first@example.invalid" })
        let second = try XCTUnwrap(mapped.accounts.first { $0.label == "second@example.invalid" })
        let codex = try XCTUnwrap(mapped.accounts.first { $0.label == "codex@example.invalid" })
        XCTAssertEqual(first.cardID, "claude@10000001-0000-4000-8000-000000000001")
        XCTAssertEqual(second.cardID, "claude@10000001-0000-4000-8000-000000000002")
        XCTAssertEqual(codex.cardID, "codex@10000001-0000-4000-8000-000000000001")
        XCTAssertNotEqual(first.cardID, second.cardID)
        XCTAssertNotEqual(first.cardID, codex.cardID)

        let firstSnap = try mapped.snapshot(for: first).get()
        let secondSnap = try mapped.snapshot(for: second).get()
        let codexSnap = try mapped.snapshot(for: codex).get()
        XCTAssertEqual(firstSnap.line(label: "Session"), .progress(label: "Session", used: 12, limit: 100, format: .percent))
        XCTAssertEqual(secondSnap.line(label: "Session"), .progress(label: "Session", used: 67, limit: 100, format: .percent))
        XCTAssertEqual(codexSnap.line(label: "Session"), .progress(label: "Session", used: 89, limit: 100, format: .percent))

        let source = ProcessUsageSource()
        let runtimes = mapped.accounts.map { account in
            SourceRuntime(account: account, descriptors: mapped.descriptors(for: account), source: source) { .success(.automatic) }
        }
        let store = WidgetDataStore(registry: WidgetRegistry.from(runtimes), providers: runtimes, defaults: isolatedDefaults())
        store.snapshots = [
            first.cardID: firstSnap,
            second.cardID: secondSnap,
            codex.cardID: codexSnap,
        ]
        XCTAssertEqual(store.snapshots[first.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 12, limit: 100, format: .percent))
        XCTAssertEqual(store.snapshots[second.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 67, limit: 100, format: .percent))
        XCTAssertEqual(store.snapshots[codex.cardID]?.line(label: "Session"),
                       .progress(label: "Session", used: 89, limit: 100, format: .percent))
    }

    func testOpenRouterKeyTypeDetailsMappingAndDeduplication() throws {
        let accountID = try XCTUnwrap(UUID(uuidString: "40000001-0000-4000-8000-000000000001"))
        let now = Date(timeIntervalSince1970: 1_797_041_087)

        func decodeDetails(keyTypeJSON: String?, details: [String]) throws -> JackinDetailsInput {
            let keyTypeField = keyTypeJSON.map { "\"key_type\": \($0)," } ?? ""
            let detailsJSON = String(decoding: try JSONSerialization.data(withJSONObject: details), as: UTF8.self)
            let json = """
            {
              "schema": 4,
              "generated_at": 1797041087,
              "accounts": [
                {
                  "account": { "id": "\(accountID.uuidString.lowercased())", "provider": "openrouter", "label": "default" },
                  "details": \(detailsJSON),
                  "usage": {
                    "plan": "Pay-as-you-go",
                    \(keyTypeField)
                    "resources": {}
                  }
                }
              ]
            }
            """
            return try ProcessUsageSource.decodeDetailsResult(
                JackinProcessResult(status: 0, stdout: Data(json.utf8), stderr: Data()),
                for: accountID
            )
        }

        XCTAssertEqual(KeyType.management.label, "Management")
        XCTAssertEqual(KeyType.standard.label, "Standard")

        let managementInput = try decodeDetails(
            keyTypeJSON: "\"management\"",
            details: [
                "Key type · management",
                "Key type: Management",
                "Tier: Pro",
                "Workspace balance and activity history require a management key.",
            ]
        )
        XCTAssertEqual(managementInput.keyType, .management)
        XCTAssertEqual(managementInput.lines, [
            "Tier: Pro",
            "Workspace balance and activity history require a management key.",
        ])
        XCTAssertEqual(JackinDetails.make(managementInput, now: now).keyType, .management)

        let standardInput = try decodeDetails(
            keyTypeJSON: "\"standard\"",
            details: [
                "Key type · standard",
                "  Key Type: Standard  ",
                "Workspace balance and activity history require a management key.",
                "Tier: Pro",
            ]
        )
        XCTAssertEqual(standardInput.keyType, .standard)
        XCTAssertEqual(standardInput.lines, [
            "Workspace balance and activity history require a management key.",
            "Tier: Pro",
        ])
        XCTAssertEqual(JackinDetails.make(standardInput, now: now).keyType, .standard)

        let rawLines = ["Key type · management", "Key type: Standard", "Tier: Pro"]
        for invalidKeyType in ["\"enterprise\"", "\"\"", "null", nil] as [String?] {
            let input = try decodeDetails(keyTypeJSON: invalidKeyType, details: rawLines)
            XCTAssertNil(input.keyType)
            XCTAssertEqual(input.lines, rawLines)
            XCTAssertNil(JackinDetails.make(input, now: now).keyType)
        }
    }

    func testMapsNoticeAccountsWithOkOutcomePreservingPlanWhileKeepingZaiFailures() throws {
        let json = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "providers": [
            { "id": "grok", "name": "Grok", "status": "connected", "account_count": 1 },
            { "id": "muse", "name": "Muse", "status": "connected", "account_count": 1 },
            { "id": "opencode", "name": "OpenCode", "status": "connected", "account_count": 1 },
            { "id": "zai", "name": "Z.AI", "status": "connected", "account_count": 1 }
          ],
          "spend_priority": [],
          "accounts": [
            {
              "account": { "id": "40000001-0000-4000-8000-000000000001", "provider": "grok", "label": "default" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "Team",
                "notice": "Grok team accounts have no personal quota.",
                "resources": {}
              }
            },
            {
              "account": { "id": "40000002-0000-4000-8000-000000000002", "provider": "muse", "label": "muse@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "notice": "No Muse Code subscription on this account.",
                "resources": {}
              }
            },
            {
              "account": { "id": "40000003-0000-4000-8000-000000000003", "provider": "opencode", "label": "oc@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "notice": "No OpenCode Go subscription on this account.",
                "resources": {}
              }
            },
            {
              "account": { "id": "40000004-0000-4000-8000-000000000004", "provider": "zai", "label": "default" },
              "acquisition": "polled_api",
              "freshness": "never_read",
              "stale": true,
              "outcome": {
                "state": "failed",
                "kind": "limitation",
                "message": "no active GLM Coding Plan",
                "retry_at": 1797044500,
                "recovery": "retry_or_wait"
              },
              "usage": null
            },
            {
              "account": { "id": "40000005-0000-4000-8000-000000000005", "provider": "grok", "label": "blank-notice@example.com" },
              "acquisition": "polled_api",
              "freshness": "fresh",
              "stale": false,
              "fetched_at": 1797040900,
              "outcome": { "state": "ok" },
              "usage": {
                "plan": "SuperGrok",
                "notice": "   ",
                "resources": {}
              }
            },
            {
              "account": { "id": "40000006-0000-4000-8000-000000000006", "provider": "grok", "label": "failed-cached@example.com" },
              "acquisition": "polled_api",
              "freshness": "stale",
              "stale": true,
              "fetched_at": 1797040000,
              "outcome": {
                "state": "failed",
                "kind": "service",
                "message": "HTTP 500",
                "retry_at": 1797044500,
                "recovery": "retry_or_wait"
              },
              "usage": {
                "plan": "Team",
                "notice": "Grok team accounts have no personal quota.",
                "resources": {}
              }
            }
          ]
        }
        """
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: Data(json.utf8))
        let mapped = JackinMapper.mapOverview(overview)

        let grokTeam = try XCTUnwrap(mapped.accounts.first { $0.id.uuidString.lowercased() == "40000001-0000-4000-8000-000000000001" })
        let grokSnap = try mapped.snapshot(for: grokTeam).get()
        XCTAssertEqual(grokSnap.plan, "Team")
        XCTAssertEqual(grokSnap.notice, "Grok team accounts have no personal quota.")
        let grokHealth = try XCTUnwrap(mapped.healthByCardID[grokTeam.cardID])
        XCTAssertEqual(grokHealth.outcome, .ok)
        XCTAssertFalse(grokHealth.dimsReadings)

        let muse = try XCTUnwrap(mapped.accounts.first { $0.kind == .muse })
        let museSnap = try mapped.snapshot(for: muse).get()
        XCTAssertNil(museSnap.plan)
        XCTAssertEqual(museSnap.notice, "No Muse Code subscription on this account.")
        XCTAssertEqual(mapped.healthByCardID[muse.cardID]?.outcome, .ok)

        let opencode = try XCTUnwrap(mapped.accounts.first { $0.kind == .opencode })
        let opencodeSnap = try mapped.snapshot(for: opencode).get()
        XCTAssertEqual(opencodeSnap.notice, "No OpenCode Go subscription on this account.")
        XCTAssertEqual(mapped.healthByCardID[opencode.cardID]?.outcome, .ok)

        let blankNotice = try XCTUnwrap(mapped.accounts.first { $0.id.uuidString.lowercased() == "40000005-0000-4000-8000-000000000005" })
        let blankSnap = try mapped.snapshot(for: blankNotice).get()
        XCTAssertEqual(blankSnap.plan, "SuperGrok")
        XCTAssertNil(blankSnap.notice)
        let blankHealth = try XCTUnwrap(mapped.healthByCardID[blankNotice.cardID])
        XCTAssertNil(AccountAttention.make(blankHealth, now: mapped.generatedAt))

        let failedCached = try XCTUnwrap(mapped.accounts.first { $0.id.uuidString.lowercased() == "40000006-0000-4000-8000-000000000006" })
        let failedCachedHealth = try XCTUnwrap(mapped.healthByCardID[failedCached.cardID])
        let failedCachedAttention = try XCTUnwrap(AccountAttention.make(failedCachedHealth, now: mapped.generatedAt))
        XCTAssertEqual(failedCachedAttention.note, .retry)
        XCTAssertTrue(failedCachedAttention.countsAsAttention)
        XCTAssertEqual(failedCachedAttention.actionTitle, "Retry")

        let zai = try XCTUnwrap(mapped.accounts.first { $0.kind == .zai })
        if case .failure(let zaiFailure) = mapped.snapshot(for: zai) {
            XCTAssertEqual(zaiFailure.message, "no active GLM Coding Plan")
        } else {
            XCTFail("Expected Z.AI limitation failure without usage to return RefreshFailure")
        }
        let zaiHealth = try XCTUnwrap(mapped.healthByCardID[zai.cardID])
        let zaiAttention = try XCTUnwrap(AccountAttention.make(zaiHealth, now: mapped.generatedAt))
        XCTAssertEqual(zaiAttention.note, .retry)
        XCTAssertTrue(zaiAttention.countsAsAttention)
        XCTAssertEqual(zaiAttention.actionTitle, "Retry")

        let detailsJSON = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "accounts": [
            {
              "account": { "id": "40000001-0000-4000-8000-000000000001", "provider": "grok", "label": "default" },
              "details": [
                "Updated 2026-12-12T10:01:40Z",
                "Plan · Team",
                "Grok team accounts have no personal quota."
              ],
              "usage": {
                "plan": "Team",
                "notice": "Grok team accounts have no personal quota.",
                "resources": {}
              }
            }
          ]
        }
        """
        let detailsDoc = try JSONDecoder().decode(JackinWireDetailsDocument.self, from: Data(detailsJSON.utf8))
        let mappedDetails = try JackinMapper.mapDetails(detailsDoc, for: XCTUnwrap(UUID(uuidString: "40000001-0000-4000-8000-000000000001")))
        XCTAssertEqual(mappedDetails.notice, "Grok team accounts have no personal quota.")
        XCTAssertEqual(mappedDetails.lines, ["Updated 2026-12-12T10:01:40Z", "Plan · Team"])
    }

    private func mappedRow(_ fields: String) throws -> SpendFirstRow {
        let json = """
        {
          "schema": 4,
          "generated_at": 1797041087,
          "providers": [],
          "accounts": [],
          "spend_priority": [
            {
              "rank": 1,
              "parallel_count": 1,
              "account_id": "10000002-0000-4000-8000-000000000002",
              "kind": "quota_window",
              "provider": "Claude",
              "account": "claude@example.com",
              "spendable": "Weekly 10% used",
              "deadline": "17 Dec",
              "deadline_at": 1797500000,
              "run": "now",
              "recommendation": "Burn weekly; needs ~24h",
              \(fields)
            }
          ]
        }
        """
        let overview = try JSONDecoder().decode(JackinWireOverview.self, from: Data(json.utf8))
        return try XCTUnwrap(JackinMapper.mapOverview(overview).spendFirst.rows.first)
    }

    private func mappedStart(_ fields: String) throws -> SpendStart {
        try mappedRow(fields).start
    }

    func testMapsTheSpareFlagAndDefaultsItToFalse() throws {
        let times = #""start": "now", "start_by": 1797040000, "available_at": 1797041087"#
        XCTAssertTrue(try mappedRow(#"\#(times), "spare": true"#).spare)
        XCTAssertFalse(try mappedRow(times).spare)
    }

    func testOnlyADeadlineThatAnAnnouncedResetSetIsExpected() throws {
        let times = #""start": "now", "start_by": 1797040000, "available_at": 1797041087"#
        let mark = { (when: String) in
            #"\#(times), "expected_reset": {"id": "3f9a1c2e", "kind": "refill", "form": "by", \#(when)}"#
        }
        XCTAssertFalse(try mappedRow(times).isExpected)
        XCTAssertTrue(try mappedRow(mark(#""at": 1797500000"#)).isExpected)
        XCTAssertTrue(try mappedRow(mark(#""at": 1797400000, "until": 1797500000"#)).isExpected)
        XCTAssertFalse(
            try mappedRow(mark(#""at": 1797600000"#)).isExpected,
            "an earlier window of the account set the deadline"
        )
    }

    func testMapsEachSpendStartCase() throws {
        XCTAssertEqual(
            try mappedStart(#""start": "now", "start_by": 1797040000, "available_at": 1797041087"#),
            .now
        )
        XCTAssertEqual(
            try mappedStart(#""start": "by", "start_by": 1797060000, "available_at": 1797041087"#),
            .by(Date(timeIntervalSince1970: 1797060000))
        )
        XCTAssertEqual(
            try mappedStart(#""start": "from", "start_by": 1797065000, "available_at": 1797070000"#),
            .from(Date(timeIntervalSince1970: 1797070000))
        )
    }

    func testAnUnknownSpendStartMapsToUnknownWithoutALabel() throws {
        let start = try mappedStart(#""start": "later", "start_by": 1797060000, "available_at": 1797041087"#)
        XCTAssertEqual(start, .unknown)
        XCTAssertNil(start.label(now: Date(timeIntervalSince1970: 1797041087)))
    }

    func testSpendStartLabelsNameNowAndTheClockForByAndFrom() {
        let now = Date(timeIntervalSince1970: 1797041087)
        let later = now.addingTimeInterval(3600)
        XCTAssertEqual(SpendStart.now.label(now: now), "now")
        XCTAssertEqual(SpendStart.by(later).label(now: now), "by \(Formatters.compactClock(later, now: now))")
        XCTAssertEqual(SpendStart.from(later).label(now: now), "from \(Formatters.compactClock(later, now: now))")
    }

    func testTheSpareFlagSurvivesConcealment() {
        var row = SpendFirstFixture.rows[0]
        row.spare = true
        let concealed = SpendFirst([row]).concealing(AccountScrubber(concealment: .emails, labels: []))
        XCTAssertEqual(concealed.rows.first?.spare, true)
        XCTAssertEqual(concealed.imminent(within: .infinity, now: .distantPast).count, 0)
    }

    func testTheSpendStartDoesNotChangeTheRowIdAndSurvivesConcealment() throws {
        let base = SpendFirstFixture.rows[0]
        var moved = base
        moved.start = .from(Date(timeIntervalSince1970: 1797070000))
        XCTAssertEqual(base.id, moved.id)
        XCTAssertEqual(SpendFirst([moved]).rows.first?.start, moved.start)
        XCTAssertEqual(SpendFirst([moved]).concealing(AccountScrubber(concealment: .emails, labels: [])).rows.first?.start, moved.start)
    }
}
