// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::time::Duration;

use jackin_core::{Provider, Secret, Timestamp};
use jackin_testkit::{Method, Route, UsageServer};
use jackin_usage::accounts::UsageProvider;
use jackin_usage::quota::{read, read_with_policy};
use jackin_usage_provider_core::Http;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn key() -> Secret {
    Secret::new("fixture-access".into())
}
fn http(s: &UsageServer, p: Provider) -> Result<Http> {
    Ok(Http::new(Duration::from_secs(3)).with_base(&s.provider_base(p))?)
}
fn ok(body: Value) -> Route {
    Route::json(200, &body.to_string()).requires_header("authorization", "Bearer fixture-access")
}

#[tokio::test]
async fn muse_idle_retains_week_and_clears_elapsed_session() -> Result<()> {
    let server = UsageServer::start().await?;
    let http = http(&server, Provider::Muse)?;
    let endpoint = "/muse-code/key";
    let mut prior = None;
    for (n, body, expected) in [
        (
            0,
            json!({"is_subs_active":true,"api_key":"private"}),
            Some((0.0, 0.0)),
        ),
        (
            1,
            json!({"is_subs_active":true,"subs_usage":{"window":{"used_percent":19,"resets_at":3},"weekly":{"used_percent":7,"resets_at":1500}}}),
            Some((19.0, 7.0)),
        ),
        (3, json!({"is_subs_active":true}), Some((0.0, 7.0))),
        (4, json!({"is_subs_active":false}), None),
    ] {
        server.replace(
            Provider::Muse,
            Method::Post,
            endpoint,
            ok(body).requires_json_body(json!({"onboard":false})),
        );
        let out = read(
            UsageProvider::Muse,
            &http,
            &key(),
            None,
            Timestamp(n),
            prior.as_ref(),
        )
        .await?;
        if let Some((session, weekly)) = expected {
            assert_eq!(out["resources"]["session"]["used"], session);
            assert_eq!(out["resources"]["weekly"]["used"], weekly);
        } else {
            assert!(out["notice"].is_string());
            assert_eq!(out["resources"], json!({}));
        }
        assert!(!out.to_string().contains("private"));
        prior = Some(out);
    }
    Ok(())
}

#[tokio::test]
async fn claude_currency_grants_and_manual_read_floor() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let grants = "/api/oauth/usage?cedar_ember=1&skip_spend=1";
    server.serve(p,Method::Get,"/api/oauth/usage",ok(json!({"limits":[{"kind":"weekly_scoped","scope":{"model":{"display_name":"Fable"}},"percent":70}],"extra_usage":{"is_enabled":true,"currency":"EUR","decimal_places":2,"used_credits":0,"monthly_limit":100000}})).requires_header("anthropic-beta","oauth-2025-04-20"));
    server.serve(p,Method::Get,grants,ok(json!({"cedar_ember":{"eligible":true,"next_grant_id":"g","grants":[{"id":"g","resets_left":2,"ends_at":1000,"type":"full","usable_now":true,"gives_back_weekly":true}]}})).requires_header("user-agent","claude-cli/2.1.294 (external, cli)"));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        ok(json!({"organization":{"organization_type":"claude_enterprise"}})),
    );
    let mut out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some("org"),
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        out["resources"]["extraUsage"],
        json!({"kind":"consumption","unit":"eur","used":0.0,"remaining":1000.0,"limit":1000.0,"utilization":0.0,"label":"Spend"})
    );
    assert_eq!(out["resources"]["fable"]["used"], 70.0);
    assert!(out["resources"].get("session").is_none());
    assert_eq!(out["resets"][0]["kind"], "fable");
    server.replace(
        p,
        Method::Get,
        grants,
        ok(json!({"cedar_ember":{"eligible":true,"grants":[]}})),
    );
    for (now, count) in [(899, 2), (900, 0)] {
        out = read_with_policy(
            UsageProvider::Claude,
            &http,
            &key(),
            Some("org"),
            Timestamp(now),
            Some(&out),
            true,
        )
        .await?;
        assert_eq!(out["resources"]["rateLimitResets"]["available"], count);
    }
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn chatgpt_dual_windows_credits_partial_history_and_inventory() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Codex;
    let http = http(&server, p)?;
    let wham = "/backend-api/wham/";
    let usage = format!("{wham}usage");
    let route = |count| {
        ok(json!({"plan_type":"pro","rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":42}},"additional_rate_limits":[{"limit_name":"Spark","rate_limit":{"secondary_window":{"limit_window_seconds":18000,"used_percent":0}}}],"rate_limit_reset_credits":{"available_count":count},"spend_control":{"individual_limit":{"used":"4.5","limit":"100"}}})).requires_header("ChatGPT-Account-Id","work").reply_header("x-codex-credits-balance","25.5")
    };
    server.serve(p, Method::Get, &usage, route(1));
    server.serve(p,Method::Get,&format!("{wham}rate-limit-reset-credits"),ok(json!({"available_count":1,"credits":[{"id":"one","status":"available","expires_at":"2027-01-01T00:00:00Z"}]})).requires_header("originator","Codex Desktop"));
    let reports = format!(
        "{wham}analytics/daily-workspace-usage-counts?start_date=2025-12-03&end_date=2026-01-01&group_by=day&workspace_user=true"
    );
    server.serve(p,Method::Get,&reports,ok(json!({"data":[{"date":"2025-12-29","totals":{"turns":2,"text_total_tokens":9},"models":[{"model":"m","turns":2}]},{"date":"2026-01-01","totals":{"turns":1,"text_total_tokens":8}}]})));
    let now = Timestamp(1_767_225_600);
    let first = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        Some("work"),
        now,
        None,
    )
    .await?;
    assert_eq!(first["plan"], "Pro 200");
    assert!(first["resources"].get("session").is_none());
    assert_eq!(first["resources"]["weekly"]["used"], 42.0);
    assert_eq!(first["resources"]["spark"]["used"], 0.0);
    assert_eq!(first["resources"]["credits"]["available"], 25.0);
    assert_eq!(first["resources"]["creditLimit"]["used"], 4.5);
    assert_eq!(first["resets"][0]["id"], "one");
    assert_eq!(
        first["history"]["ranges"]["last30"]["totals"]["tokens"],
        17.0
    );
    server.replace(p, Method::Get, &usage, route(0));
    server.serve(p,Method::Get,&format!("{wham}analytics/daily-workspace-usage-counts?start_date=2025-12-31&end_date=2026-01-01&group_by=day&workspace_user=true"),Route::status(503));
    let later = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        Some("work"),
        Timestamp(now.0 + 3600),
        Some(&first),
    )
    .await?;
    assert_eq!(later["resets"], json!([]));
    assert_eq!(later["history"]["counts"]["readAt"], now.0);
    assert_eq!(later["history"]["ranges"]["last30"]["observedDays"], 30);
    assert_eq!(
        later["history"]["ranges"]["last30"]["totals"]["tokens"],
        17.0
    );
    assert_eq!(
        later["history"]["ranges"]["last30"]["byModel"]["m"]["turns"],
        2.0
    );
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn chatgpt_history_retains_observations_until_retry_deadline() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Codex;
    let http = http(&server, p)?;
    let full = "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-03&end_date=2026-01-01&group_by=day&workspace_user=true";
    let recent = "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-31&end_date=2026-01-01&group_by=day&workspace_user=true";
    let report = |tokens| {
        ok(json!({"data":[{"date":"2026-01-01","totals":{"turns":1,"text_total_tokens":tokens}}]}))
    };
    let usage = |used| {
        ok(
            json!({"plan_type":"pro","rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":used}}}),
        )
    };
    server.serve(p, Method::Get, "/backend-api/wham/usage", usage(42));
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        ok(json!({"available_count":0})),
    );
    server.serve(p, Method::Get, full, report(9));
    let t0 = 1_767_225_600;
    let key = key();
    let first = read(
        UsageProvider::ChatGpt,
        &http,
        &key,
        None,
        Timestamp(t0),
        None,
    )
    .await?;
    let read_at = async |offset, prior: &Value| {
        read(
            UsageProvider::ChatGpt,
            &http,
            &key,
            None,
            Timestamp(t0 + offset),
            Some(prior),
        )
        .await
    };
    let counts = &first["history"]["counts"];
    let assert_cached = |snapshot: &Value, retry_at| {
        let cached = &snapshot["history"]["counts"];
        assert_eq!(cached["readAt"].as_i64(), Some(t0));
        assert_eq!(cached["retryAt"].as_i64(), retry_at);
        assert_eq!(
            snapshot["history"]["ranges"]["today"]["totals"]["tokens"].as_f64(),
            Some(9.0)
        );
        assert!(
            cached["days"] == counts["days"],
            "history changed before a valid observation"
        );
    };
    assert_cached(&first, None);
    assert_eq!(
        first["history"]["ranges"]["today"]["totals"]["tokens"].as_f64(),
        Some(9.0)
    );

    server.replace(p, Method::Get, recent, ok(json!({"data":{}})));
    let malformed = read_at(3600, &first).await?;
    assert_cached(&malformed, None);

    server.replace(p, Method::Get, "/backend-api/wham/usage", usage(84));
    server.replace(p, Method::Get, recent, report(12));
    let held_before_retry = read_at(7199, &malformed).await?;
    assert_cached(&held_before_retry, None);
    assert_eq!(
        held_before_retry["resources"]["weekly"]["used"].as_f64(),
        Some(84.0)
    );

    server.replace(
        p,
        Method::Get,
        recent,
        Route::status(429).reply_header("Retry-After", "17"),
    );
    let limited = read_at(7200, &held_before_retry).await?;
    assert_cached(&limited, Some(t0 + 7217));

    server.replace(p, Method::Get, recent, report(15));
    let held_scheduled = read_at(7216, &limited).await?;
    assert_cached(&held_scheduled, Some(t0 + 7217));
    let held_manual = read_with_policy(
        UsageProvider::ChatGpt,
        &http,
        &key,
        None,
        Timestamp(t0 + 7216),
        Some(&held_scheduled),
        true,
    )
    .await?;
    assert_cached(&held_manual, Some(t0 + 7217));

    let refreshed = read_at(7217, &held_manual).await?;
    assert_eq!(
        refreshed["history"]["counts"]["readAt"].as_i64(),
        Some(t0 + 7217)
    );
    assert!(refreshed["history"]["counts"].get("retryAt").is_none());
    assert_eq!(
        refreshed["history"]["ranges"]["today"]["totals"]["tokens"].as_f64(),
        Some(15.0)
    );

    server.replace(p, Method::Get, recent, ok(json!({"data":[]})));
    let empty = read_at(10817, &refreshed).await?;
    assert_eq!(
        empty["history"]["counts"]["readAt"].as_i64(),
        Some(t0 + 10817)
    );
    assert_eq!(
        empty["history"]["ranges"]["today"]["observedDays"].as_i64(),
        Some(1)
    );
    assert_eq!(
        empty["history"]["ranges"]["last30"]["observedDays"].as_i64(),
        Some(30)
    );
    assert!(empty["history"]["ranges"]["today"].get("totals").is_none());
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn chatgpt_failed_reset_fetch_keeps_last_good_detail() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Codex;
    let http = http(&server, p)?;
    let usage = "/backend-api/wham/usage";
    let usage_route = |used| {
        ok(
            json!({"plan_type":"pro","rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":used}}}),
        )
    };
    server.serve(p, Method::Get, usage, usage_route(42));
    let detail = |count| {
        let credits = (1..=count)
            .map(|index| {
                json!({
                    "id": if index == 1 { "one" } else { "two" },
                    "status":"available",
                    "expires_at":"2027-01-01T00:00:00Z"
                })
            })
            .collect::<Vec<_>>();
        ok(json!({"available_count":count,"credits":credits}))
            .requires_header("originator", "Codex Desktop")
    };
    let t0 = 1_767_225_600;
    let history =
        ok(json!({"data":[{"date":"2026-01-01","totals":{"turns":2,"text_total_tokens":9}}]}));
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        detail(1),
    );
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-03&end_date=2026-01-01&group_by=day&workspace_user=true",
        history.clone(),
    );
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-31&end_date=2026-01-01&group_by=day&workspace_user=true",
        history,
    );
    let first = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0),
        None,
    )
    .await?;
    assert_eq!(first["resets"][0]["id"], "one");
    assert_eq!(first["resources"]["rateLimitResets"]["available"], 1);
    assert_eq!(first["history"]["ranges"]["today"]["totals"]["tokens"], 9);
    server.replace(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        Route::status(503),
    );
    server.replace(p, Method::Get, usage, usage_route(60));
    let later = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0 + 3600),
        Some(&first),
    )
    .await?;
    assert_eq!(later["resources"]["weekly"]["used"], 60);
    assert_eq!(later["resetDetail"], first["resetDetail"]);
    assert_eq!(later["resetsReadAt"], first["resetsReadAt"]);
    assert_eq!(later["resets"][0]["id"], "one");
    assert_eq!(later["resources"]["rateLimitResets"]["available"], 1);
    assert_eq!(later["history"]["ranges"]["today"]["totals"]["tokens"], 9);

    server.replace(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        detail(2),
    );
    server.replace(p, Method::Get, usage, usage_route(84));
    let manual = read_with_policy(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0 + 3900),
        Some(&later),
        true,
    )
    .await?;
    assert_eq!(manual["resetDetail"]["count"], 2);
    assert_eq!(manual["resetsReadAt"], t0 + 3900);

    let scheduled = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0 + 3900),
        Some(&later),
    )
    .await?;
    assert_eq!(scheduled["resources"]["weekly"]["used"], 84);
    assert_eq!(scheduled["resetDetail"], later["resetDetail"]);
    assert_eq!(scheduled["resetsReadAt"], later["resetsReadAt"]);
    assert_eq!(scheduled["resets"], later["resets"]);
    assert_eq!(scheduled["resets"][0]["id"], "one");
    assert_eq!(scheduled["resources"]["rateLimitResets"]["available"], 1);
    assert_eq!(
        scheduled["history"]["ranges"]["today"]["totals"]["tokens"],
        9
    );

    server.replace(p, Method::Get, usage, usage_route(90));
    let recovered = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0 + 7200),
        Some(&scheduled),
    )
    .await?;
    assert_eq!(recovered["resources"]["weekly"]["used"], 90);
    assert_eq!(recovered["resources"]["rateLimitResets"]["available"], 2);
    assert_eq!(recovered["resets"][1]["id"], "two");
    assert_eq!(recovered["resetsReadAt"], t0 + 7200);
    assert_eq!(
        recovered["history"]["ranges"]["today"]["totals"]["tokens"],
        9
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn open_code_hides_only_untouched_rolling_reset_and_keeps_workspace() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Opencode;
    let http = http(&server, p)?;
    let window = |at| json!({"percent":0,"resetsAt":at});
    server.serve(p,Method::Get,"/zen/go/v1/usage",ok(json!({"usage":{"rolling":window("2026-01-01T05:00:00Z"),"weekly":window("2026-01-08T00:00:00Z"),"monthly":window("2026-02-01T00:00:00Z")}})).requires_header("x-opencode-org-id","work").reply_header("Date","Thu, 1 Jan 2026 00:00:00 GMT"));
    server.serve(
        p,
        Method::Get,
        "/console/api/go/status",
        ok(json!({"product":"go-plus"})).requires_header("x-org-id", "work"),
    );
    let out = read(
        UsageProvider::OpenCode,
        &http,
        &key(),
        Some("work"),
        Timestamp(1),
        None,
    )
    .await?;
    assert_eq!(out["plan"], "Go Plus");
    assert!(out["resources"]["session"].get("resetsAt").is_none());
    assert!(out["resources"]["weekly"]["resetsAt"].is_i64());
    assert!(out["resources"]["monthly"]["resetsAt"].is_i64());
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn grok_distinguishes_team_and_proto_zero_from_invalid_personal_quota() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Grok;
    let http = http(&server, p)?;
    let endpoint = "/v1/billing?format=credits";
    server.serve(
        p,
        Method::Get,
        endpoint,
        Route::json(412, r#"{"error":"No personal team available"}"#),
    );
    server.serve(
        p,
        Method::Get,
        "/v1/settings",
        ok(json!({"subscription_tier_display":"Team"})),
    );
    let key = key();
    let read_grok = || read(UsageProvider::Grok, &http, &key, None, Timestamp(3), None);
    let out = read_grok().await?;
    assert_eq!(out["plan"], "Team");
    assert!(out["notice"].is_string());
    assert_eq!(out["resources"], json!({}));
    let mut body = json!({"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-01-01T00:00:00Z","end":"2026-01-08T00:00:00Z"},"onDemandCap":{"val":"150"}}});
    server.replace(
        p,
        Method::Get,
        endpoint,
        ok(body.clone()).requires_header("X-XAI-Token-Auth", "xai-grok-cli"),
    );
    let out = read_grok().await?;
    assert_eq!(out["resources"]["weekly"]["used"], 0.0);
    assert_eq!(out["extraUsageCap"]["limit"], 1.5);
    body["config"]["creditUsagePercent"] = json!("unknown");
    server.replace(p, Method::Get, endpoint, ok(body));
    read_grok()
        .await
        .expect_err("invalid quota percentages must be rejected");
    assert!(server.mismatches().is_empty());
    Ok(())
}

fn assert_plan_observation(out: &Value, used: f64, plan: &str, read_at: i64) {
    assert_eq!(out["resources"]["weekly"]["used"].as_f64(), Some(used));
    assert_eq!(
        (out["plan"].as_str(), out["planReadAt"].as_i64()),
        (Some(plan), Some(read_at))
    );
}

#[tokio::test]
async fn open_code_keeps_plan_after_failed_status_refresh() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Opencode;
    let http = http(&server, p)?;
    let product = |name| ok(json!({"product":name}));
    let key = key();
    let mut prior = None;
    for (now, used, status, plan, read_at) in [
        (1, 10.0, product("go-plus"), "Go Plus", 1),
        (3601, 20.0, Route::status(503), "Go Plus", 1),
        (7200, 30.0, product("go-teams"), "Go Plus", 1),
        (7201, 40.0, product("go-teams"), "Go Teams", 7201),
    ] {
        server.replace(
            p,
            Method::Get,
            "/zen/go/v1/usage",
            ok(json!({"usage":{
                "rolling":{"percent":0,"resetsAt":"2026-01-01T05:00:00Z"},
                "weekly":{"percent":used,"resetsAt":"2026-01-08T00:00:00Z"},
                "monthly":{"percent":0,"resetsAt":"2026-02-01T00:00:00Z"}
            }}))
            .requires_header("x-opencode-org-id", "work"),
        );
        server.replace(
            p,
            Method::Get,
            "/console/api/go/status",
            status.requires_header("x-org-id", "work"),
        );
        let out = read(
            UsageProvider::OpenCode,
            &http,
            &key,
            Some("work"),
            Timestamp(now),
            prior.as_ref(),
        )
        .await?;
        assert_plan_observation(&out, used, plan, read_at);
        prior = Some(out);
    }
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn grok_keeps_plan_after_settings_without_tier() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Grok;
    let http = http(&server, p)?;
    let settings = |name| ok(json!({"subscription_tier_display":name}));
    let key = key();
    let mut prior = None;
    for (now, used, status, plan, read_at) in [
        (1, 10.0, settings("SuperGrok"), "SuperGrok", 1),
        (3601, 20.0, ok(json!({})), "SuperGrok", 1),
        (7200, 30.0, settings("SuperGrok Heavy"), "SuperGrok", 1),
        (
            7201,
            40.0,
            settings("SuperGrok Heavy"),
            "SuperGrok Heavy",
            7201,
        ),
    ] {
        server.replace(
            p,
            Method::Get,
            "/v1/billing?format=credits",
            ok(json!({"config":{"currentPeriod":{
                "type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-01-01T00:00:00Z","end":"2026-01-08T00:00:00Z"
            },"creditUsagePercent":used}})).requires_header("X-XAI-Token-Auth", "xai-grok-cli"),
        );
        server.replace(
            p,
            Method::Get,
            "/v1/settings",
            status.requires_header("X-XAI-Token-Auth", "xai-grok-cli"),
        );
        let out = read(
            UsageProvider::Grok,
            &http,
            &key,
            None,
            Timestamp(now),
            prior.as_ref(),
        )
        .await?;
        assert_plan_observation(&out, used, plan, read_at);
        prior = Some(out);
    }
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn claude_keeps_plan_after_failed_profile_refresh() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":true,"grants":[{"id":"fixture-session","type":"session","paused":false,"usable_now":true,"resets_left":2,"ends_at":10000,"clears":["five_hour"]}]}})),
    );
    let profile = |name| ok(json!({"organization":{"organization_type":name}}));
    let key = key();
    let mut prior = None;
    for (now, used, status, plan, read_at) in [
        (1, 10.0, profile("claude_enterprise"), "Enterprise", 1),
        (3601, 20.0, Route::status(503), "Enterprise", 1),
        (7200, 30.0, profile("claude_max"), "Enterprise", 1),
        (7201, 40.0, profile("claude_max"), "Max", 7201),
    ] {
        server.replace(
            p,
            Method::Get,
            "/api/oauth/usage",
            ok(json!({"seven_day":{"utilization":used}}))
                .requires_header("anthropic-beta", "oauth-2025-04-20"),
        );
        server.replace(
            p,
            Method::Get,
            "/api/oauth/profile",
            status.requires_header("anthropic-beta", "oauth-2025-04-20"),
        );
        let out = read(
            UsageProvider::Claude,
            &http,
            &key,
            Some("org"),
            Timestamp(now),
            prior.as_ref(),
        )
        .await?;
        assert_plan_observation(&out, used, plan, read_at);
        assert_eq!(
            out["resources"]["rateLimitResets"]["available"].as_u64(),
            Some(2)
        );
        prior = Some(out);
    }
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn chatgpt_team_and_enterprise_credit_ledgers_survive_malformed_values() -> Result<()> {
    let t0 = 1_767_225_600;
    for (plan, credit_path) in [
        (
            "team",
            "/backend-api/wham/usage/daily-workspace-user-token-usage-breakdown",
        ),
        (
            "enterprise",
            "/backend-api/wham/usage/daily-workspace-user-credit-usage",
        ),
    ] {
        for malformed_kind in ["scalar", "null", "absent"] {
            malformed_credit_ledger_case(plan, credit_path, malformed_kind, t0).await?;
        }
    }
    Ok(())
}

async fn malformed_credit_ledger_case(
    plan: &str,
    credit_path: &str,
    malformed_kind: &str,
    t0: i64,
) -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Codex;
    let http = http(&server, p)?;
    let counts_full = "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-03&end_date=2026-01-01&group_by=day&workspace_user=true";
    let counts_recent = "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-31&end_date=2026-01-01&group_by=day&workspace_user=true";
    let credit_full = format!(
        "{credit_path}?start_date=2025-12-03&end_date=2026-01-01&{}",
        if plan == "team" {
            "group_by=day"
        } else {
            "breakdown=model"
        }
    );
    let credit_recent = format!(
        "{credit_path}?start_date=2025-12-31&end_date=2026-01-01&{}",
        if plan == "team" {
            "group_by=day"
        } else {
            "breakdown=model"
        }
    );
    let counts = |today_turns| {
        ok(json!({"data":[
            {"date":"2026-01-01","totals":{"turns":today_turns,"text_total_tokens":today_turns}},
            {"date":"2025-12-31","totals":{"turns":4,"text_total_tokens":4}}
        ]}))
    };
    let credit_record = |date: &str, amount: Value| {
        if plan == "team" {
            json!({"date":date,"premium_usage_values":{"credit_usage_credits":amount}})
        } else {
            json!({"date":date,"values":amount})
        }
    };
    let malformed_record = |date: &str| {
        if malformed_kind == "scalar" {
            credit_record(date, json!("bad"))
        } else if malformed_kind == "null" {
            credit_record(date, Value::Null)
        } else if plan == "team" {
            json!({"date":date,"premium_usage_values":{}})
        } else {
            json!({"date":date})
        }
    };
    let credits = |today: Value, yesterday: Value| {
        ok(json!({"data":[
            credit_record("2026-01-01", today),
            credit_record("2025-12-31", yesterday)
        ]}))
    };
    let usage = |used| {
        ok(
            json!({"plan_type":plan,"rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":used}}}),
        )
    };
    server.serve(p, Method::Get, "/backend-api/wham/usage", usage(12));
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        ok(json!({"available_count":0})),
    );
    server.serve(p, Method::Get, counts_full, counts(1));
    server.serve(
        p,
        Method::Get,
        &credit_full,
        credits(json!({"gpt-5":7}), json!({"gpt-5":4})),
    );
    let seeded = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0),
        None,
    )
    .await?;
    assert_eq!(
        seeded["history"]["credits"]["days"]["2026-01-01"]["totals"]["credits"],
        7.0
    );
    assert_eq!(
        seeded["history"]["credits"]["days"]["2025-12-31"]["totals"]["credits"],
        4.0
    );
    server.replace(p, Method::Get, "/backend-api/wham/usage", usage(38));
    server.replace(p, Method::Get, counts_recent, counts(8));
    server.replace(
        p,
        Method::Get,
        &credit_recent,
        ok(json!({"data":[
            credit_record("2025-12-31", json!({"gpt-5":99})),
            malformed_record("2026-01-01")
        ]})),
    );
    let refreshed = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0 + 3600),
        Some(&seeded),
    )
    .await?;
    assert_eq!(refreshed["resources"]["weekly"]["used"], 38.0);
    assert_eq!(refreshed["history"]["counts"]["readAt"], t0 + 3600);
    assert_eq!(
        refreshed["history"]["counts"]["days"]["2026-01-01"]["totals"]["turns"],
        8.0
    );
    assert_malformed_credit_refresh(malformed_kind, &seeded, &refreshed, t0);
    server.replace(p, Method::Get, counts_recent, ok(json!({"data":[]})));
    server.replace(p, Method::Get, &credit_recent, ok(json!({"data":[]})));
    let empty = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(t0 + 7200),
        Some(&refreshed),
    )
    .await?;
    assert_successful_empty_read(&empty, t0);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

fn assert_malformed_credit_refresh(
    malformed_kind: &str,
    seeded: &Value,
    refreshed: &Value,
    t0: i64,
) {
    if malformed_kind == "scalar" {
        assert_eq!(
            refreshed["history"]["credits"]["days"]["2026-01-01"],
            seeded["history"]["credits"]["days"]["2026-01-01"]
        );
        assert_eq!(
            refreshed["history"]["credits"]["days"]["2025-12-31"],
            seeded["history"]["credits"]["days"]["2025-12-31"]
        );
        assert_eq!(
            refreshed["history"]["credits"]["readAt"],
            seeded["history"]["credits"]["readAt"]
        );
        assert_eq!(
            refreshed["history"]["ranges"]["today"]["totals"]["credits"],
            seeded["history"]["ranges"]["today"]["totals"]["credits"]
        );
        assert_eq!(
            refreshed["history"]["ranges"]["yesterday"]["totals"]["credits"],
            seeded["history"]["ranges"]["yesterday"]["totals"]["credits"]
        );
    } else {
        assert_eq!(refreshed["history"]["credits"]["readAt"], t0 + 3600);
        assert_eq!(
            refreshed["history"]["credits"]["days"]["2025-12-31"],
            json!({})
        );
        assert_eq!(
            refreshed["history"]["credits"]["days"]["2026-01-01"],
            json!({})
        );
    }
}

fn assert_successful_empty_read(empty: &Value, t0: i64) {
    assert_eq!(empty["history"]["counts"]["readAt"], t0 + 7200);
    assert_eq!(empty["history"]["credits"]["readAt"], t0 + 7200);
    assert_eq!(
        empty["history"]["credits"]["days"]["2026-01-01"]["totals"]["credits"],
        0.0
    );
    assert_eq!(
        empty["history"]["credits"]["days"]["2025-12-31"]["totals"]["credits"],
        0.0
    );
    assert_eq!(empty["history"]["ranges"]["today"]["observedDays"], 1);
    assert_eq!(
        empty["history"]["ranges"]["today"]["totals"]["credits"],
        0.0
    );
}
