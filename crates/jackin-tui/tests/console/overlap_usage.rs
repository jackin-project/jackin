// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::owned_usage::{Expected, ExpectedMetric, journey, journey_metrics};
use jackin_core::{Provider, Secret, Timestamp};
use jackin_testkit::{Method, Route, TestResult, UsageServer, guard};
use jackin_usage::{accounts::UsageProvider as U, connected::KeyConnection, quota};
use serde_json::{Value, json};

async fn check(
    provider: U,
    public: Provider,
    routes: &[(Method, &str, Value)],
    expected: Expected<'_>,
    metric: Option<(&str, &[&str])>,
) -> TestResult {
    guard(async {
        let server = UsageServer::start().await?;
        for (method, path, body) in routes {
            server.serve(
                public,
                *method,
                path,
                Route::json(200, &body.to_string())
                    .requires_header("authorization", "Bearer synthetic-access"),
            );
        }
        let key = Secret::new("synthetic-access".into());
        let now = Timestamp(1767225600);
        let snapshot = if matches!(provider, U::Zai | U::OpenRouter) {
            KeyConnection::for_provider(public, None)?
                .read_with_policy(&server.endpoints(), &key, now, None, false)
                .await?
        } else {
            let http = server.endpoints().http(public)?;
            quota::read(provider, &http, &key, Some("work"), now, None).await?
        };
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        journey(provider, snapshot, expected, metric).await
    })
    .await
}

#[tokio::test]
async fn claude_currency_and_reset_inventory_reach_the_account() -> TestResult {
    check(
        U::Claude,
        Provider::Claude,
        &[
            (
                Method::Get,
                "/api/oauth/usage",
                json!({
                    "extra_usage": {
                        "is_enabled": true,
                        "currency": "EUR",
                        "decimal_places": 2,
                        "used_credits": 1234,
                        "monthly_limit": 5000
                    }
                }),
            ),
            (
                Method::Get,
                "/api/oauth/usage?cedar_ember=1&skip_spend=1",
                json!({
                    "cedar_ember": {
                        "eligible": true,
                        "grants": [
                            {
                                "id": "private-reset-id",
                                "resets_left": 2,
                                "ends_at": 1893456000,
                                "type": "full",
                                "usable_now": true
                            }
                        ]
                    }
                }),
            ),
            (
                Method::Get,
                "/api/oauth/profile",
                json!({
                    "organization": {
                        "organization_type": "claude_enterprise"
                    }
                }),
            ),
        ],
        Expected {
            account: &[
                "Enterprise",
                "Extra usage",
                "12.34 of 50 EUR used",
                "Limit resets",
            ],
            board: &["Extra usage", "Limit resets"],
            absent: &["private-reset-id", "synthetic-access"],
        },
        Some(("Extra usage", &["12.34 of 50 EUR used"])),
    )
    .await
}

#[tokio::test]
async fn codex_model_history_survives_the_account_and_board() -> TestResult {
    check(U::ChatGpt,
        Provider::Codex,&[
        (Method::Get,"/backend-api/wham/usage",json!({
    "plan_type": "plus",
    "rate_limit": {
        "primary_window": {
            "limit_window_seconds": 604800,
            "used_percent": 42
        }
    },
    "rate_limit_reset_credits": {
        "available_count": 0
    }
})),
        (Method::Get,"/backend-api/wham/rate-limit-reset-credits",json!({"available_count": 0, "credits": []})),
        (Method::Get,"/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-03&end_date=2026-01-01&group_by=day&workspace_user=true",json!({
    "data": [
        {
            "date": "2026-01-01",
            "totals": {
                "turns": 2,
                "text_total_tokens": 71
            },
            "models": [
                {
                    "model": "model-fixture",
                    "turns": 2
                }
            ]
        }
    ]
}))
    ],Expected {
            account: &["Weekly","Tokens","71 tokens","2 turns","model-fixture"],
            board: &["Weekly","Tokens","today 71"],
            absent: &["synthetic-access"]
        },
        Some(("Tokens",&["today 71","2 turns","model-fixture 2"])),
    ).await
}

#[tokio::test]
async fn muse_active_session_and_inactive_notice_remain_distinct() -> TestResult {
    check(
        U::Muse,
        Provider::Muse,
        &[(
            Method::Post,
            "/muse-code/key",
            json!({
                "is_subs_active": true,
                "subs_tier_name": "Muse Plus",
                "api_key": "private-muse",
                "subs_usage": {
                    "window": {
                        "used_percent": 19,
                        "resets_at": 1893456000
                    },
                    "weekly": {
                        "used_percent": 7,
                        "resets_at": 1893456000
                    }
                }
            }),
        )],
        Expected {
            account: &["Muse Plus", "Session", "19%", "Weekly"],
            board: &["Session", "Weekly"],
            absent: &["private-muse"],
        },
        Some(("Session", &["19% used"])),
    )
    .await?;
    check(
        U::Muse,
        Provider::Muse,
        &[(
            Method::Post,
            "/muse-code/key",
            json!({"is_subs_active": false}),
        )],
        Expected {
            account: &["No Muse Code subscription"],
            board: &["No Muse Code subscription"],
            absent: &["0%"],
        },
        None,
    )
    .await
}

#[tokio::test]
async fn grok_uncapped_extra_usage_keeps_its_currency() -> TestResult {
    check(
        U::Grok,
        Provider::Grok,
        &[
            (
                Method::Get,
                "/v1/billing?format=credits",
                json!({
                    "config": {
                        "currentPeriod": {
                            "type": "USAGE_PERIOD_TYPE_WEEKLY",
                            "start": "2026-01-01T00:00:00Z",
                            "end": "2026-01-08T00:00:00Z"
                        },
                        "creditUsagePercent": 15,
                        "onDemandCap": {
                            "val": "150"
                        }
                    }
                }),
            ),
            (
                Method::Get,
                "/v1/settings",
                json!({"subscription_tier_display": "Grok Heavy"}),
            ),
        ],
        Expected {
            account: &["Grok Heavy", "Weekly", "15% used"],
            board: &["Extra cap", "1.50 USD"],
            absent: &["synthetic-access"],
        },
        Some(("Extra cap", &["1.50 USD"])),
    )
    .await
}

#[tokio::test]
async fn opencode_org_windows_preserve_reported_zero() -> TestResult {
    check(
        U::OpenCode,
        Provider::Opencode,
        &[
            (
                Method::Get,
                "/zen/go/v1/usage",
                json!({
                    "usage": {
                        "rolling": {
                            "percent": 0,
                            "resetsAt": "2026-01-01T05:00:00Z"
                        },
                        "weekly": {
                            "percent": 25,
                            "resetsAt": "2026-01-08T00:00:00Z"
                        },
                        "monthly": {
                            "percent": 46,
                            "resetsAt": "2026-02-01T00:00:00Z"
                        }
                    }
                }),
            ),
            (
                Method::Get,
                "/console/api/go/status",
                json!({"product": "go-plus"}),
            ),
        ],
        Expected {
            account: &["Go Plus", "Session", "0%", "Monthly", "46%"],
            board: &["Session", "Monthly"],
            absent: &["synthetic-access"],
        },
        Some(("Monthly", &["46% used"])),
    )
    .await
}

#[tokio::test]
async fn zai_token_limit_and_search_allowance_are_distinct() -> TestResult {
    check(
        U::Zai,
        Provider::Zai,
        &[
            (
                Method::Get,
                "/api/monitor/usage/quota/limit",
                json!({
                    "success": true,
                    "code": 200,
                    "data": {
                        "limits": [
                            {
                                "type": "TOKENS_LIMIT",
                                "unit": 3,
                                "number": 5,
                                "percentage": 28
                            },
                            {
                                "type": "TIME_LIMIT",
                                "currentValue": 3,
                                "usage": 100
                            }
                        ]
                    }
                }),
            ),
            (
                Method::Get,
                "/api/biz/subscription/list",
                json!({"data": [{"productName": "GLM Pro"}]}),
            ),
            (
                Method::Get,
                "/api/biz/customer-package-reset/list?targetType=PERSONAL",
                json!({"data": {}}),
            ),
        ],
        Expected {
            account: &["GLM Pro", "Web searches", "3 of 100 searches used"],
            board: &["Session", "Web searches"],
            absent: &["synthetic-access"],
        },
        Some(("Web searches", &["3 of 100 searches used"])),
    )
    .await
}

#[tokio::test]
async fn openrouter_separates_period_spend_and_management_activity() -> TestResult {
    guard(async {
        const PUBLIC: Provider = Provider::Openrouter;
        const KEYS: &str = "/api/v1/keys?include_disabled=true&include_expired=true&offset=0";
        const RECENT: &str = "/api/v1/activity?date=2025-12-31";
        const FAILURE: &str = "Activity refresh failed";
        const OLD_WINDOW: &str = "Activity as of 2025-12-31";
        const OLD_READ: &str = "2025-12-31T23:50:00Z";
        const FAILED_AT: &str = "2026-01-01T00:00:00Z";
        const CURRENT_SPEND: &str = "today 4.75 USD";
        const CURRENT_BYOK: &str = "BYOK spend 0.75 USD this month";
        let server = UsageServer::start().await?;
        let endpoints = server.endpoints();
        let key = Secret::new("synthetic-access".into());
        let method = KeyConnection::OpenRouter;
        let later = Timestamp(1_767_225_600);
        for (path, body) in [
            ("/api/v1/key", r#"{"data":{"is_management_key":true}}"#),
            ("/api/v1/credits", r#"{"data":{"total_credits":30,"total_usage":10}}"#),
            (KEYS, r#"{"data":[{"usage_daily":3.25,"usage_weekly":9,"usage_monthly":11}]}"#),
            ("/api/v1/activity", r#"{"data":[{"date":"2025-12-30","model":"router-model","usage":7.5,"prompt_tokens":13,"completion_tokens":17}]}"#),
        ] {
            server.serve(
                PUBLIC,
                Method::Get,
                path,
                Route::json(200, body).requires_header("authorization", "Bearer synthetic-access"),
            );
        }
        let first = method
            .read_with_policy(&endpoints, &key, Timestamp(later.0 - 600), None, false)
            .await?;
        server.replace(
            PUBLIC,
            Method::Get,
            KEYS,
            Route::json(
                200,
                r#"{"data":[{"usage_daily":4.75,"usage_weekly":9,"usage_monthly":11,"byok_usage_monthly":0.75}]}"#,
            ),
        );
        server.serve(PUBLIC, Method::Get, RECENT, Route::status(503));
        let retained = method
            .read_with_policy(&endpoints, &key, later, Some(&first), false)
            .await?;
        journey_metrics(
            U::OpenRouter,
            retained.clone(),
            Expected {
                account: &[
                    "Spend",
                    CURRENT_SPEND,
                    "week 9 USD",
                    "yesterday 30",
                    "13 in",
                    "17 out",
                    FAILURE,
                    OLD_WINDOW,
                    OLD_READ,
                    FAILED_AT,
                ],
                board: &["Spend", CURRENT_SPEND, "Tokens", "yesterday 30"],
                absent: &["synthetic-access"],
            },
            &[
                ExpectedMetric {
                    name: "Tokens",
                    present: &[
                        "yesterday: 30 tokens",
                        "13 in",
                        "17 out",
                        "30 days: 30 tokens",
                        "30/30 days",
                        FAILURE,
                        OLD_WINDOW,
                        OLD_READ,
                        FAILED_AT,
                    ],
                    absent: &[CURRENT_SPEND, CURRENT_BYOK],
                },
                ExpectedMetric {
                    name: "Spend",
                    present: &[CURRENT_SPEND, CURRENT_BYOK],
                    absent: &[FAILURE, OLD_WINDOW],
                },
            ],
        )
        .await?;
        server.replace(
            PUBLIC,
            Method::Get,
            RECENT,
            Route::json(
                200,
                r#"{"data":[{"date":"2025-12-31","model":"router-model","usage":2,"prompt_tokens":23,"completion_tokens":27}]}"#,
            ),
        );
        let recovered = method
            .read_with_policy(&endpoints, &key, later, Some(&retained), false)
            .await?;
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        journey_metrics(
            U::OpenRouter,
            recovered,
            Expected {
                account: &[CURRENT_SPEND, "yesterday 50"],
                board: &["Tokens", "yesterday 50"],
                absent: &[FAILURE, OLD_WINDOW],
            },
            &[ExpectedMetric {
                name: "Tokens",
                present: &["yesterday: 50 tokens", "30 days: 80 tokens"],
                absent: &[FAILURE, OLD_WINDOW],
            }],
        )
        .await
    })
    .await?;
    check(
        U::OpenRouter,
        Provider::Openrouter,
        &[(
            Method::Get,
            "/api/v1/key",
            json!({"data":{
                "is_management_key":false,"is_free_tier":true,
                "usage_daily":0,"usage_weekly":1.25,"usage_monthly":2.5
            }}),
        )],
        Expected {
            account: &["Free", "Spend", "today 0 USD", "week 1.25 USD"],
            board: &["Spend", "today 0 USD", "week 1.25 USD"],
            absent: &[
                "Prior 30 days",
                "Yesterday",
                "BYOK spend",
                "Activity refresh failed",
            ],
        },
        Some(("Spend", &["today 0 USD", "month 2.50 USD"])),
    )
    .await
}
