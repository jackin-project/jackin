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
    server.serve(p,Method::Get,grants,ok(json!({"cedar_ember":{"eligible":true,"next_grant_id":"g","grants":[{"id":"g","resets_left":2,"ends_at":2000,"type":"full","usable_now":true,"gives_back_weekly":true}]}})).requires_header("user-agent","claude-cli/2.1.294 (external, cli)"));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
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
    for (now, count) in [(1799, 2), (1800, 0)] {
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
async fn claude_grant_inventory_preserves_usability_for_each_row() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    server.serve(p, Method::Get, "/api/oauth/usage?cedar_ember=1&skip_spend=1", ok(json!({"cedar_ember":{"eligible":true,"grants":[
        {"id":"active", "type":"weekly", "paused":false, "usable_now":true, "resets_left":2, "ends_at":1000},
        {"id":"unusable", "type":"session", "paused":false, "usable_now":false, "resets_left":2, "ends_at":1000},
        {"id":"paused", "type":"full", "paused":true, "usable_now":true, "resets_left":2, "ends_at":1000},
        {"id":"implicit", "type":"session", "usable_now":true, "resets_left":3, "ends_at":1000},
        {"id":"missing", "type":"full", "paused":false, "resets_left":4, "ends_at":1000}
    ]}})));
    let out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some("org"),
        Timestamp(0),
        None,
    )
    .await?;
    let rows = out["resets"].as_array().ok_or("missing grant inventory")?;
    assert_eq!(rows.len(), 5);
    for (id, usable) in [
        ("active", true),
        ("unusable", false),
        ("paused", false),
        ("implicit", true),
        ("missing", false),
    ] {
        let row = rows
            .iter()
            .find(|row| row["id"] == id)
            .ok_or("missing grant")?;
        assert_eq!(row["usable"], usable, "{id}");
    }
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_credits_canonical_shape_and_cache_throttles() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let prepaid_path = format!("/api/oauth/organizations/{org}/prepaid/credits");
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":org,"name":"Primary"}])),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"amount":20000,"currency":"USD","amount_without_scoped_credits":0,"tranches":[{"remaining_amount_minor_units":14582,"granted_amount_minor_units":32500,"granted_at":"2026-10-09T03:21:25Z","expires_at":null,"program_id":"prepaid_additional_usage_individual","currency":"SGD"}],"promo_tranches":[{"remaining_amount_minor_units":20000,"granted_amount_minor_units":20000,"granted_at":"2026-12-02T01:50:42Z","expires_at":"2027-01-05T00:00:00Z","program_id":"subscription_api_credit"}],"next_expires_at":"2027-01-05T00:00:00Z"}))
        .requires_header("anthropic-beta", "oauth-2025-04-20"),
    );
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        first["resources"]["prepaidCredits"],
        json!({"fetched_at":0,"subscription_api_credit":{"remaining_minor":20000,"expires_at":1799107200},"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":20000.0,"expires_at":1799107200,"credit_parts":[{"available":20000.0,"expires_at":1799107200}]})
    );
    assert!(first.get("prepaid").is_none());
    assert!(first.get("prepaidOrg").is_none());
    server.replace(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"currency":"EUR","credits":[{"amount_minor":900,"expires_at":"2028-01-01T00:00:00Z"}]})),
    );
    let cached = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(100),
        Some(&first),
    )
    .await?;
    assert_eq!(
        cached["resources"]["prepaidCredits"],
        first["resources"]["prepaidCredits"]
    );
    server.replace(p, Method::Get, &prepaid_path, Route::status(503));
    let failed = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(7300),
        Some(&cached),
    )
    .await?;
    assert_eq!(
        failed["resources"]["prepaidCredits"],
        first["resources"]["prepaidCredits"]
    );
    assert_eq!(failed["prepaidReadAt"], 7300);
    server.replace(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"currency":"EUR","credits":[{"amount_minor":900,"expires_at":"2028-01-01T00:00:00Z"}]})),
    );
    let throttled = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(7400),
        Some(&failed),
    )
    .await?;
    assert_eq!(
        throttled["resources"]["prepaidCredits"],
        first["resources"]["prepaidCredits"]
    );
    server.replace(p, Method::Get, &prepaid_path, Route::status(403));
    let forbidden = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(14700),
        Some(&throttled),
    )
    .await?;
    assert_eq!(
        forbidden["resources"]["prepaidCredits"],
        first["resources"]["prepaidCredits"]
    );
    assert_eq!(forbidden["prepaidReadAt"], 14700);
    server.replace(p, Method::Get, &prepaid_path, Route::status(429));
    let limited = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(22100),
        Some(&forbidden),
    )
    .await;
    assert!(matches!(
        limited,
        Err(jackin_usage_provider_core::ProviderError::RateLimited { .. })
    ));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_403_without_prior_leaves_resource_absent() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":org,"name":"Primary"}])),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        Route::status(403),
    );
    let out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(0),
        None,
    )
    .await?;
    assert!(out["resources"].get("prepaidCredits").is_none());
    assert_eq!(out["prepaidReadAt"], 0);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_uses_only_context_org_and_currency_exponents() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let prepaid_path = format!("/api/oauth/organizations/{org}/prepaid/credits");
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        ok(json!({"organization":{"organization_type":"claude_max"}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    let no_org = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert!(no_org["resources"].get("prepaidCredits").is_none());
    let empty_org = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(""),
        Timestamp(0),
        Some(&no_org),
    )
    .await?;
    assert!(empty_org["resources"].get("prepaidCredits").is_none());
    server.serve(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"currency":"JPY","tranches":[{"remaining_amount_minor_units":300,"expires_at":null,"currency":"JPY"}],"promo_tranches":[{"remaining_amount_minor_units":200,"expires_at":"2027-01-01T00:00:00Z","currency":"JPY"}],"next_expires_at":"2027-01-01T00:00:00Z"})),
    );
    let jpy = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        jpy["resources"]["prepaidCredits"],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid credits","unit":"jpy","exponent":0,"available":500.0,"expires_at":1798761600,"credit_parts":[{"available":200.0,"expires_at":1798761600}]})
    );
    server.replace(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"amount":100,"currency":"US"})),
    );
    let invalid = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(7300),
        Some(&jpy),
    )
    .await?;
    assert!(invalid["resources"].get("prepaidCredits").is_none());
    assert_eq!(invalid["prepaidReadAt"], 7300);
    server.replace(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"amount":100,"currency":"KWD","tranches":[],"promo_tranches":[]})),
    );
    let three = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(14700),
        Some(&invalid),
    )
    .await?;
    assert_eq!(three["resources"]["prepaidCredits"]["exponent"], 3);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_expiry_ignores_exhausted_tranches() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let prepaid_path = format!("/api/oauth/organizations/{org}/prepaid/credits");
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":org,"name":"Primary"}])),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"amount":500,"currency":"USD","tranches":[{"remaining_amount_minor_units":0,"expires_at":"2027-01-01T00:00:00Z","currency":"USD"},{"remaining_amount_minor_units":500,"expires_at":"2028-01-01T00:00:00Z","currency":"USD"}],"next_expires_at":"2028-01-01T00:00:00Z"})),
    );
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        first["resources"]["prepaidCredits"],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0,"expires_at":1830297600,"credit_parts":[{"available":500.0,"expires_at":1830297600}]})
    );
    server.replace(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"amount":500,"currency":"USD","tranches":[{"remaining_amount_minor_units":0,"expires_at":"2027-01-01T00:00:00Z","currency":"USD"},{"remaining_amount_minor_units":500,"expires_at":null,"currency":"USD"}],"next_expires_at":"2028-01-01T00:00:00Z"})),
    );
    let second = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(7300),
        Some(&first),
    )
    .await?;
    assert_eq!(
        second["resources"]["prepaidCredits"],
        json!({"fetched_at":7300,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0,"expires_at":1830297600,"amount_at_risk_verified":false,"credit_parts":[]})
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_wallet_deadlines_survive_missing_amounts_and_expired_tranches() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let path = format!("/api/oauth/organizations/{org}/prepaid/credits");
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":org}])),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    let account = jackin_usage::accounts::ConnectedAccount {
        id: uuid::Uuid::from_u128(1),
        provider: UsageProvider::Claude,
        email: None,
        email_source: None,
        label: "Example".to_owned(),
        position: 0,
        preferences: jackin_usage::accounts::AccountPreferences::default(),
        acquisition: jackin_usage::AcquisitionMode::PolledApi,
    };
    let now = 1_798_500_000;
    let expiry = now + 3 * 86_400;
    let export = |snapshot: &Value, at| {
        jackin_usage::export::snapshot_account(&account, Some(now), Some(snapshot), at)
    };
    for body in [
        json!({"amount":500,"currency":"USD","next_expires_at":expiry,"tranches":[{"expires_at":expiry}]}),
        json!({"amount":500,"currency":"USD","expires_at":expiry,"grants":[{"amount":500}]}),
        json!({"amount":500,"currency":"USD","tranches":[{"remaining_amount_minor_units":700,"expires_at":expiry}]}),
    ] {
        server.replace(p, Method::Get, &path, ok(body));
        let snapshot = read(
            UsageProvider::Claude,
            &http,
            &key(),
            Some(org),
            Timestamp(now),
            None,
        )
        .await?;
        let current = export(&snapshot, now);
        let wallet = &current["usage"]["resources"]["prepaidCredits"];
        assert_eq!(wallet["expires_at"], expiry);
        assert_eq!(wallet["needs_attention"], true);
        assert_eq!(wallet["amount_at_risk_verified"], false);
        assert!(wallet.get("per_day").is_none());
        let expired = export(&snapshot, expiry);
        assert!(
            expired["usage"]["resources"]["prepaidCredits"]
                .get("lost")
                .is_none()
        );
    }

    let past = now - 86_400;
    server.replace(
        p,
        Method::Get,
        &path,
        ok(json!({
            "amount":500,"currency":"USD","tranches":[
                {"remaining_amount_minor_units":200,"expires_at":past},
                {"remaining_amount_minor_units":500,"expires_at":expiry}
            ]
        })),
    );
    let snapshot = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(now),
        None,
    )
    .await?;
    let current = export(&snapshot, now);
    let parts = current["usage"]["credit_balances"]
        .as_array()
        .ok_or("missing credit parts")?;
    assert_eq!(parts.len(), 1);
    let lost = current["usage"]["expired_credits"]
        .as_array()
        .ok_or("missing losses")?
        .iter()
        .find(|part| part["expires_at"] == past)
        .ok_or("missing expired tranche")?;
    assert_eq!(lost["available"], 200.0);
    assert_eq!(lost["lost"], true);
    let future = parts
        .iter()
        .find(|part| part["expires_at"] == expiry)
        .ok_or("missing future tranche")?;
    assert_eq!(future["available"], 500.0);
    assert_eq!(future["needs_attention"], true);
    assert!(future["per_day"].as_f64().is_some_and(|rate| rate > 0.0));
    assert!(future.get("lost").is_none());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_resolves_organization_from_profile_when_context_has_none() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let prepaid_path = format!("/api/oauth/organizations/{org}/prepaid/credits");
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        ok(json!({"organization":{"organization_type":"claude_max","uuid":org}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"amount":500,"currency":"USD","tranches":[{"remaining_amount_minor_units":500,"expires_at":"2028-01-01T00:00:00Z","currency":"USD"}]})),
    );
    let out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        out["resources"]["prepaidCredits"],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0,"expires_at":1830297600,"credit_parts":[{"available":500.0,"expires_at":1830297600}]})
    );
    assert_eq!(out["prepaidReadAt"], 0);
    assert_eq!(out["profileOrg"], org);

    server.replace(
        p,
        Method::Get,
        "/api/oauth/profile",
        Route::status(500).requires_header("x-must-not-be-called", "1"),
    );
    server.replace(
        p,
        Method::Get,
        &prepaid_path,
        ok(json!({"amount":420,"currency":"USD","tranches":[{"remaining_amount_minor_units":420,"expires_at":"2028-01-01T00:00:00Z","currency":"USD"}]})),
    );
    let refreshed = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(7200),
        Some(&out),
    )
    .await?;
    assert_eq!(
        refreshed["resources"]["prepaidCredits"],
        json!({"fetched_at":7200,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":420.0,"expires_at":1830297600,"credit_parts":[{"available":420.0,"expires_at":1830297600}]})
    );
    assert_eq!(refreshed["prepaidReadAt"], 7200);
    assert_eq!(refreshed["profileOrg"], org);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_via_hub_resolves_organization_from_profile() -> Result<()> {
    use jackin_usage_provider_core::{HubAddress, HubProvider};
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let http = Http::new(Duration::from_secs(3)).routed_via_hub(
        HubAddress::parse(&server.provider_base(p))?,
        "hub-key".into(),
        "slot".into(),
        HubProvider::Claude,
    );
    let endpoint = "/v0/management/api-call";
    let upstream = |body: Value, check: fn(&Value) -> bool| {
        Route::json(
            200,
            &json!({"status_code":200,"header":{},"body":body.to_string()}).to_string(),
        )
        .requires_header("authorization", "Bearer hub-key")
        .matching_json(check)
    };
    server.serve(
        p,
        Method::Post,
        endpoint,
        upstream(json!({}), |v| {
            v["url"] == "https://api.anthropic.com/api/oauth/usage" && v["method"] == "GET"
        }),
    );
    server.serve(
        p,
        Method::Post,
        endpoint,
        upstream(json!({"cedar_ember":{"eligible":false,"grants":[]}}), |v| {
            v["url"] == "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1"
                && v["method"] == "GET"
        }),
    );
    server.serve(
        p,
        Method::Post,
        endpoint,
        upstream(
            json!({"organization":{"organization_type":"claude_max","uuid":org}}),
            |v| {
                v["url"] == "https://api.anthropic.com/api/oauth/profile"
                    && v["method"] == "GET"
                    && v["auth_index"] == "slot"
                    && v["header"]["Authorization"] == "Bearer $TOKEN$"
            },
        ),
    );
    server.serve(
        p,
        Method::Post,
        endpoint,
        upstream(json!([{"uuid":org,"name":"Primary"}]), |v| {
            v["url"] == "https://api.anthropic.com/api/oauth/organizations" && v["method"] == "GET"
        }),
    );
    server.serve(p,Method::Post,endpoint,upstream(json!({"amount":500,"currency":"USD","tranches":[{"remaining_amount_minor_units":500,"expires_at":"2028-01-01T00:00:00Z","currency":"USD"}]}),|v|v["url"]=="https://api.anthropic.com/api/oauth/organizations/00000000-0000-4000-8000-0000000000a1/prepaid/credits" && v["method"]=="GET"));
    let out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        out["resources"]["prepaidCredits"],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0,"expires_at":1830297600,"credit_parts":[{"available":500.0,"expires_at":1830297600}]})
    );
    assert_eq!(out["prepaidReadAt"], 0);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_per_org_primary_and_additional_with_sanitized_labels() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let other = "00000000-0000-4000-8000-0000000000b2";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(p, Method::Get, "/api/oauth/organizations", ok(json!([{"uuid":org,"name":"Primary"},{"uuid":"not-a-uuid","name":"Bad"},{"uuid":other,"name":"  Acme\u{0007}\n Labs  "},{"uuid":other,"name":"Duplicate"}])));
    server.serve(p, Method::Get, &format!("/api/oauth/organizations/{org}/prepaid/credits"), ok(json!({"amount":500,"currency":"USD","tranches":[{"remaining_amount_minor_units":500,"expires_at":"2028-01-01T00:00:00Z","currency":"USD"}]})));
    server.serve(p, Method::Get, &format!("/api/oauth/organizations/{other}/prepaid/credits"), ok(json!({"currency":"JPY","tranches":[{"remaining_amount_minor_units":300,"expires_at":null,"currency":"JPY"}],"next_expires_at":"2027-01-01T00:00:00Z"})));
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        first["resources"]["prepaidCredits"],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0,"expires_at":1830297600,"credit_parts":[{"available":500.0,"expires_at":1830297600}]})
    );
    assert_eq!(
        first["resources"][format!("prepaidCredits/{other}")],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid · Acme Labs","unit":"jpy","exponent":0,"available":300.0,"expires_at":1798761600,"amount_at_risk_verified":false,"credit_parts":[]})
    );
    assert_eq!(first["prepaidReadAt"], 0);
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{other}/prepaid/credits"),
        ok(json!({"amount":999,"currency":"EUR"})),
    );
    let cached = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(100),
        Some(&first),
    )
    .await?;
    assert_eq!(
        cached["resources"][format!("prepaidCredits/{other}")],
        first["resources"][format!("prepaidCredits/{other}")]
    );
    assert_eq!(
        cached["resources"]["prepaidCredits"],
        first["resources"]["prepaidCredits"]
    );
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        ok(json!({"amount":700,"currency":"USD"})),
    );
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{other}/prepaid/credits"),
        Route::status(403),
    );
    let refreshed = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(7300),
        Some(&cached),
    )
    .await?;
    assert_eq!(refreshed["resources"]["prepaidCredits"]["available"], 700.0);
    assert_eq!(
        refreshed["resources"][format!("prepaidCredits/{other}")],
        first["resources"][format!("prepaidCredits/{other}")]
    );
    assert_eq!(refreshed["prepaidReadAt"], 7300);
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{other}/prepaid/credits"),
        ok(json!({"amount":100,"currency":"US"})),
    );
    let invalid = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(14700),
        Some(&refreshed),
    )
    .await?;
    assert!(
        invalid["resources"]
            .get(format!("prepaidCredits/{other}"))
            .is_none()
    );
    assert_eq!(invalid["resources"]["prepaidCredits"]["available"], 700.0);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_imported_org_survives_sweeps_until_that_org_is_read() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let imported = "00000000-0000-4000-8000-0000000000b2";
    let imported_key = format!("prepaidCredits/{imported}");
    let mut imported_prior = json!({"kind":"balance","label":"Prepaid · abcdef00","unit":"usd","exponent":2,"available":12345.0,"expires_at":1830297600});
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":org,"name":"Primary"}])),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        ok(json!({"amount":700,"currency":"USD"})),
    );
    let mut prior = json!({"resources":{"prepaidCredits":{"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0},"prepaidCredits/00000000-0000-4000-8000-0000000000b2":imported_prior.clone()},"prepaidReadAt":0});
    imported_prior["fetched_at"] = json!(0);
    let absent = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(7300),
        Some(&prior),
    )
    .await?;
    assert_eq!(absent["resources"]["prepaidCredits"]["available"], 700.0);
    assert_eq!(absent["resources"][&imported_key], imported_prior);
    prior = absent;
    server.replace(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    let unlisted = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(14700),
        Some(&prior),
    )
    .await?;
    assert_eq!(unlisted["resources"][&imported_key], imported_prior);
    prior = unlisted;
    server.replace(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":org,"name":"Primary"},{"uuid":imported,"name":"Imported"}])),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{imported}/prepaid/credits"),
        Route::status(403),
    );
    let forbidden = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(22100),
        Some(&prior),
    )
    .await?;
    assert_eq!(forbidden["resources"][&imported_key], imported_prior);
    prior = forbidden;
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{imported}/prepaid/credits"),
        ok(json!({"amount":999,"currency":"EUR"})),
    );
    let replaced = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(29500),
        Some(&prior),
    )
    .await?;
    assert_eq!(
        replaced["resources"][&imported_key],
        json!({"fetched_at":29500,"kind":"balance","label":"Prepaid · Imported","unit":"eur","exponent":2,"available":999.0})
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_does_not_join_a_previous_wallet_of_another_org() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let now = 7300;
    let deadline = now + 86_400;
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        ok(json!({"amount":300,"currency":"USD"})),
    );
    let prior = json!({
        "resources": {
            "prepaidCredits": {
                "kind": "balance",
                "label": "Prepaid credits",
                "unit": "usd",
                "exponent": 2,
                "available": 500.0,
                "expires_at": deadline,
                "fetched_at": 0
            }
        },
        "prepaidReadAt": 0
    });
    let out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(now),
        Some(&prior),
    )
    .await?;
    assert_eq!(
        out["resources"]["prepaidCredits"],
        json!({"fetched_at":7300,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":300.0})
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_uses_resolved_org_when_organizations_unusable() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let other = "00000000-0000-4000-8000-0000000000b2";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!({"unexpected":true})),
    );
    server.serve(p, Method::Get, "/api/organizations", Route::status(403));
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        ok(json!({"amount":500,"currency":"USD"})),
    );
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(first["resources"]["prepaidCredits"]["available"], 500.0);
    assert!(
        first["resources"]
            .get(format!("prepaidCredits/{other}"))
            .is_none()
    );
    server.replace(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!({"organizations":[{"id":other}]})),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{other}/prepaid/credits"),
        ok(json!({"amount":250,"currency":"KWD"})),
    );
    let second = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(7300),
        Some(&first),
    )
    .await?;
    assert_eq!(second["resources"]["prepaidCredits"]["available"], 500.0);
    assert_eq!(
        second["resources"][format!("prepaidCredits/{other}")],
        json!({"fetched_at":7300,"kind":"balance","label":format!("Prepaid · {other}"),"unit":"kwd","exponent":3,"available":250.0})
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_primary_change_remaps_cached_balances() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let a = "00000000-0000-4000-8000-0000000000a1";
    let b = "00000000-0000-4000-8000-0000000000b2";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":a,"name":"A"},{"uuid":b,"name":"B"}])),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{a}/prepaid/credits"),
        ok(json!({"amount":500,"currency":"USD"})),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{b}/prepaid/credits"),
        ok(json!({"amount":250,"currency":"USD"})),
    );
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(first["resources"]["prepaidCredits"]["available"], 500.0);
    assert_eq!(
        first["resources"][format!("prepaidCredits/{b}")]["available"],
        250.0
    );
    assert_eq!(first["prepaidPrimary"], a);
    server.replace(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":b,"name":"B"},{"uuid":a,"name":"A"}])),
    );
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{b}/prepaid/credits"),
        Route::status(403),
    );
    let second = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(7300),
        Some(&first),
    )
    .await?;
    assert_eq!(second["resources"]["prepaidCredits"]["available"], 250.0);
    assert_eq!(
        second["resources"][format!("prepaidCredits/{a}")]["available"],
        500.0
    );
    assert!(
        second["resources"]
            .get(format!("prepaidCredits/{b}"))
            .is_none()
    );
    assert_eq!(second["prepaidPrimary"], b);
    assert_eq!(second["prepaidReadAt"], 7300);
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{b}/prepaid/credits"),
        ok(json!({"amount":900,"currency":"USD"})),
    );
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{a}/prepaid/credits"),
        Route::status(403),
    );
    let third = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(14700),
        Some(&second),
    )
    .await?;
    assert_eq!(third["resources"]["prepaidCredits"]["available"], 900.0);
    assert_eq!(
        third["resources"][format!("prepaidCredits/{a}")]["available"],
        500.0
    );
    assert_eq!(third["prepaidPrimary"], b);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_unusable_enumeration_without_resolved_org_keeps_prior() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let a = "00000000-0000-4000-8000-0000000000a1";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!({"unexpected":true})),
    );
    server.serve(p, Method::Get, "/api/organizations", Route::status(403));
    let prior = json!({"resources":{"prepaidCredits":{"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0}},"prepaidReadAt":0,"prepaidPrimary":a,"planReadAt":0});
    let out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(7300),
        Some(&prior),
    )
    .await?;
    assert_eq!(out["resources"]["prepaidCredits"]["available"], 500.0);
    assert_eq!(out["prepaidPrimary"], a);
    assert_eq!(out["prepaidReadAt"], 7300);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_second_candidate_wins_when_first_404s() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let other = "00000000-0000-4000-8000-0000000000b2";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(404),
    );
    server.serve(
        p,
        Method::Get,
        "/api/organizations",
        ok(json!([{"uuid":org,"name":"Primary"},{"uuid":other,"name":"Acme"}])),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        Route::status(404),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{other}/prepaid/credits"),
        Route::status(404),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/organizations/{org}/prepaid/credits"),
        ok(json!({"amount":500,"currency":"USD","tranches":[{"remaining_amount_minor_units":500,"expires_at":"2028-01-01T00:00:00Z","currency":"USD"}]}))
        .requires_header("anthropic-client-platform", "web_console"),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/organizations/{other}/prepaid/credits"),
        ok(json!({"currency":"JPY","tranches":[{"remaining_amount_minor_units":300,"expires_at":null,"currency":"JPY"}],"next_expires_at":"2027-01-01T00:00:00Z"}))
        .requires_header("anthropic-client-platform", "web_console"),
    );
    let out = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        out["resources"]["prepaidCredits"],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid credits","unit":"usd","exponent":2,"available":500.0,"expires_at":1830297600,"credit_parts":[{"available":500.0,"expires_at":1830297600}]})
    );
    assert_eq!(
        out["resources"][format!("prepaidCredits/{other}")],
        json!({"fetched_at":0,"kind":"balance","label":"Prepaid · Acme","unit":"jpy","exponent":0,"available":300.0,"expires_at":1798761600,"amount_at_risk_verified":false,"credit_parts":[]})
    );
    assert_eq!(out["prepaidReadAt"], 0);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn chatgpt_dual_windows_credits_keep_stored_history_when_a_fetch_fails() -> Result<()> {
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
    assert_eq!(later["history"]["counts"], first["history"]["counts"]);
    assert_eq!(later["history"]["ranges"], first["history"]["ranges"]);
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[tokio::test]
async fn chatgpt_failed_reset_fetch_keeps_last_good_detail() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Codex;
    let http = http(&server, p)?;
    let usage = "/backend-api/wham/usage";
    server.serve(
        p,
        Method::Get,
        usage,
        ok(json!({"plan_type":"pro","rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":42}}})),
    );
    let detail = |count| {
        ok(json!({"available_count":count,"credits":[{"id":"one","status":"available","expires_at":"2027-01-01T00:00:00Z"}]}))
            .requires_header("originator", "Codex Desktop")
    };
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        detail(1),
    );
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=1969-12-03&end_date=1970-01-01&group_by=day&workspace_user=true",
        ok(json!({"data":[]})),
    );
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=1969-12-31&end_date=1970-01-01&group_by=day&workspace_user=true",
        ok(json!({"data":[]})),
    );
    let first = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(first["resets"][0]["id"], "one");
    assert_eq!(first["resources"]["rateLimitResets"]["available"], 1);
    server.replace(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        Route::status(503),
    );
    let later = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(3600),
        Some(&first),
    )
    .await?;
    assert_eq!(later["resetDetail"], first["resetDetail"]);
    assert_eq!(later["resetsReadAt"], first["resetsReadAt"]);
    assert_eq!(later["resets"][0]["id"], "one");
    assert_eq!(later["resources"]["rateLimitResets"]["available"], 1);
    server.replace(
        p,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        detail(2),
    );
    let recovered = read(
        UsageProvider::ChatGpt,
        &http,
        &key(),
        None,
        Timestamp(7200),
        Some(&later),
    )
    .await?;
    assert_eq!(recovered["resources"]["rateLimitResets"]["available"], 2);
    assert_eq!(recovered["resetsReadAt"], 7200);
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
    server.serve(
        p,
        Method::Get,
        "/console/api/user",
        ok(json!({"email":"work@example.com"})).requires_header("x-org-id", "work"),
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

#[tokio::test]
async fn claude_profile_receives_full_headers_and_caches_plan_by_trigger() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        ok(json!({"organization":{"organization_type":"claude_max"}}))
            .requires_header("anthropic-beta", "oauth-2025-04-20")
            .requires_header("content-type", "application/json")
            .requires_header("user-agent", "claude-cli/2.1.294 (external, cli)"),
    );
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(first["plan"], "Max");
    assert_eq!(first["planReadAt"], 0);
    server.replace(
        p,
        Method::Get,
        "/api/oauth/profile",
        ok(json!({"organization":{"organization_type":"claude_pro"}})),
    );
    let manual_cached = read_with_policy(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(3599),
        Some(&first),
        true,
    )
    .await?;
    assert_eq!(manual_cached["plan"], "Max");
    let manual_due = read_with_policy(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(3600),
        Some(&manual_cached),
        true,
    )
    .await?;
    assert_eq!(manual_due["plan"], "Pro");
    assert_eq!(manual_due["planReadAt"], 3600);
    server.replace(
        p,
        Method::Get,
        "/api/oauth/profile",
        ok(json!({"organization":{"organization_type":"claude_enterprise"}})),
    );
    let scheduled_cached = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(89999),
        Some(&manual_due),
    )
    .await?;
    assert_eq!(scheduled_cached["plan"], "Pro");
    let scheduled_due = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(90000),
        Some(&scheduled_cached),
    )
    .await?;
    assert_eq!(scheduled_due["plan"], "Enterprise");
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_sub_request_429_halts_immediately_on_grants_and_profile() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        Route::status(429).reply_header("Retry-After", "45"),
    );
    let grants_err = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await
    .err()
    .ok_or("expected grants 429")?;
    assert!(matches!(
        grants_err,
        jackin_usage_provider_core::ProviderError::RateLimited {
            retry_after_seconds: Some(45)
        }
    ));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    server.replace(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        Route::status(429).reply_header("Retry-After", "60"),
    );
    let profile_err = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await
    .err()
    .ok_or("expected profile 429")?;
    assert!(matches!(
        profile_err,
        jackin_usage_provider_core::ProviderError::RateLimited {
            retry_after_seconds: Some(60)
        }
    ));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn claude_prepaid_caches_working_endpoints_and_negative_caches_404s_for_6h() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(404),
    );
    server.serve(
        p,
        Method::Get,
        "/api/organizations",
        ok(json!([{"uuid":org,"name":"Org"}])),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        Route::status(404),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/organizations/{org}/prepaid/credits"),
        ok(json!({"amount":400,"currency":"USD"})),
    );
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        first["prepaidOrgUrl"],
        "https://api.anthropic.com/api/organizations"
    );
    assert_eq!(first["prepaidCreditVariant"], "platform");
    server.replace(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(404).requires_header("x-must-not-be-called", "1"),
    );
    server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        Route::status(404).requires_header("x-must-not-be-called", "1"),
    );
    let second = read(
        UsageProvider::Claude,
        &http,
        &key(),
        None,
        Timestamp(7200),
        Some(&first),
    )
    .await?;
    assert_eq!(second["resources"]["prepaidCredits"]["available"], 400.0);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());

    let server_neg = UsageServer::start().await?;
    let http_neg = self::http(&server_neg, p)?;
    server_neg.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server_neg.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server_neg.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    server_neg.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(404),
    );
    server_neg.serve(p, Method::Get, "/api/organizations", Route::status(404));
    let neg_first = read(
        UsageProvider::Claude,
        &http_neg,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(neg_first["prepaidNegativeAt"], 0);
    server_neg.replace(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(404).requires_header("x-must-not-be-called", "1"),
    );
    server_neg.replace(
        p,
        Method::Get,
        "/api/organizations",
        Route::status(404).requires_header("x-must-not-be-called", "1"),
    );
    let neg_skip = read(
        UsageProvider::Claude,
        &http_neg,
        &key(),
        None,
        Timestamp(7200),
        Some(&neg_first),
    )
    .await?;
    assert_eq!(neg_skip["prepaidNegativeAt"], 0);
    assert!(
        server_neg.mismatches().is_empty(),
        "{:?}",
        server_neg.mismatches()
    );
    server_neg.replace(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(404),
    );
    server_neg.replace(p, Method::Get, "/api/organizations", Route::status(404));
    let _neg_retry = read(
        UsageProvider::Claude,
        &http_neg,
        &key(),
        None,
        Timestamp(21600),
        Some(&neg_skip),
    )
    .await?;
    assert!(
        server_neg.mismatches().is_empty(),
        "{:?}",
        server_neg.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn claude_multi_org_prepaid_negative_caches_only_404_org() -> Result<()> {
    let p = Provider::Claude;
    let multi_server = UsageServer::start().await?;
    let multi_http = http(&multi_server, p)?;
    let org_a = uuid::Uuid::from_u128(0xaaaa);
    let org_b = uuid::Uuid::from_u128(0xbbbb);
    multi_server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    multi_server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    multi_server.serve(p, Method::Get, "/api/oauth/profile", ok(json!({})));
    multi_server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([
            {"uuid": org_a.to_string(), "name": "Primary"},
            {"uuid": org_b.to_string(), "name": "Missing"}
        ])),
    );
    multi_server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org_a}/prepaid/credits"),
        ok(json!({"amount":900,"currency":"USD"})),
    );
    multi_server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org_b}/prepaid/credits"),
        Route::status(404),
    );
    multi_server.serve(
        p,
        Method::Get,
        &format!("/api/organizations/{org_b}/prepaid/credits"),
        Route::status(404),
    );
    let multi_first = read(
        UsageProvider::Claude,
        &multi_http,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    assert_eq!(
        multi_first["resources"]["prepaidCredits"]["available"],
        900.0
    );
    assert!(multi_first.get("prepaidNegativeAt").is_none());
    multi_server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org_a}/prepaid/credits"),
        ok(json!({"amount":1200,"currency":"USD"})),
    );
    multi_server.replace(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org_b}/prepaid/credits"),
        Route::status(404).requires_header("x-must-not-be-called", "1"),
    );
    multi_server.replace(
        p,
        Method::Get,
        &format!("/api/organizations/{org_b}/prepaid/credits"),
        Route::status(404).requires_header("x-must-not-be-called", "1"),
    );
    let multi_second = read(
        UsageProvider::Claude,
        &multi_http,
        &key(),
        None,
        Timestamp(7200),
        Some(&multi_first),
    )
    .await?;
    assert_eq!(
        multi_second["resources"]["prepaidCredits"]["available"],
        1200.0
    );
    assert!(
        multi_server.mismatches().is_empty(),
        "{:?}",
        multi_server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn openrouter_caches_keys_and_activity_by_trigger() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Openrouter;
    let now = time::macros::datetime!(2026-11-22 12:00 UTC).unix_timestamp();
    server.serve(
        p,
        Method::Get,
        "/api/v1/key",
        ok(json!({"data":{"is_management_key":true,"is_free_tier":false}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/v1/credits",
        ok(json!({"data":{"total_credits":100,"total_usage":10}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/v1/keys?include_disabled=true&include_expired=true&offset=0",
        ok(json!({"data":[{"usage":1.25,"usage_daily":0.5,"usage_weekly":1.0,"usage_monthly":1.25}]})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/v1/activity",
        ok(json!({"data":[{"date":"2026-11-21","model":"x","usage":0.5,"requests":1,"prompt_tokens":10,"completion_tokens":5,"reasoning_tokens":0}]})),
    );
    let method = jackin_usage::connected::KeyConnection::OpenRouter;
    let secret = Secret::new("fixture-access".to_owned());
    let first = method
        .read_with_policy(&server.endpoints(), &secret, Timestamp(now), None, false)
        .await?;
    assert_eq!(first["keysReadAt"], now);
    assert_eq!(first["period_spend"]["thisMonth"]["spend"], "1.25");
    server.replace(
        p,
        Method::Get,
        "/api/v1/keys?include_disabled=true&include_expired=true&offset=0",
        Route::status(500).requires_header("x-must-not-be-called", "1"),
    );
    server.replace(
        p,
        Method::Get,
        "/api/v1/activity",
        Route::status(500).requires_header("x-must-not-be-called", "1"),
    );
    let manual_cached = method
        .read_with_policy(
            &server.endpoints(),
            &secret,
            Timestamp(now + 899),
            Some(&first),
            true,
        )
        .await?;
    assert_eq!(manual_cached["period_spend"], first["period_spend"]);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    server.replace(
        p,
        Method::Get,
        "/api/v1/keys?include_disabled=true&include_expired=true&offset=0",
        ok(json!({"data":[{"usage":2.5,"usage_daily":0.5,"usage_weekly":1.0,"usage_monthly":2.5}]})),
    );
    server.replace(
        p,
        Method::Get,
        "/api/v1/activity",
        ok(json!({"data":[{"date":"2026-11-21","model":"x","usage":0.5,"requests":1,"prompt_tokens":10,"completion_tokens":5,"reasoning_tokens":0}]})),
    );
    let manual_due = method
        .read_with_policy(
            &server.endpoints(),
            &secret,
            Timestamp(now + 900),
            Some(&manual_cached),
            true,
        )
        .await?;
    assert_eq!(manual_due["period_spend"]["thisMonth"]["spend"], "2.5");
    assert_eq!(manual_due["keysReadAt"], now + 900);
    Ok(())
}

#[tokio::test]
async fn openrouter_invalidates_cached_keys_across_utc_midnight() -> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Openrouter;
    let before_midnight = time::macros::datetime!(2026-11-22 23:55 UTC).unix_timestamp();
    let after_midnight = time::macros::datetime!(2026-11-23 00:05 UTC).unix_timestamp();
    server.serve(
        p,
        Method::Get,
        "/api/v1/key",
        ok(json!({"data":{"is_management_key":true,"is_free_tier":false}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/v1/credits",
        ok(json!({"data":{"total_credits":100,"total_usage":10}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/v1/keys?include_disabled=true&include_expired=true&offset=0",
        ok(json!({"data":[{"usage":1.25,"usage_daily":0.5,"usage_weekly":1.0,"usage_monthly":1.25}]})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/v1/activity",
        ok(json!({"data":[{"date":"2026-11-21","model":"x","usage":0.5,"requests":1,"prompt_tokens":10,"completion_tokens":5,"reasoning_tokens":0}]})),
    );
    let method = jackin_usage::connected::KeyConnection::OpenRouter;
    let secret = Secret::new("fixture-access".to_owned());
    let before = method
        .read_with_policy(
            &server.endpoints(),
            &secret,
            Timestamp(before_midnight),
            None,
            false,
        )
        .await?;
    assert_eq!(before["keysReadAt"], before_midnight);
    assert_eq!(before["period_spend"]["today"]["spend"], "0.5");

    server.replace(
        p,
        Method::Get,
        "/api/v1/keys?include_disabled=true&include_expired=true&offset=0",
        ok(json!({"data":[{"usage":1.25,"usage_daily":0.1,"usage_weekly":1.0,"usage_monthly":1.25}]})),
    );
    server.replace(
        p,
        Method::Get,
        "/api/v1/activity",
        ok(json!({"data":[{"date":"2026-11-22","model":"x","usage":0.5,"requests":1,"prompt_tokens":10,"completion_tokens":5,"reasoning_tokens":0}]})),
    );
    let after = method
        .read_with_policy(
            &server.endpoints(),
            &secret,
            Timestamp(after_midnight),
            Some(&before),
            false,
        )
        .await?;
    assert_eq!(after["keysReadAt"], after_midnight);
    assert_eq!(after["period_spend"]["today"]["spend"], "0.1");
    Ok(())
}

#[tokio::test]
async fn codex_and_zai_honor_scheduled_and_manual_cache_ttls() -> Result<()> {
    let server = UsageServer::start().await?;
    let p_codex = Provider::Codex;
    let http_codex = http(&server, p_codex)?;
    server.serve(
        p_codex,
        Method::Get,
        "/backend-api/wham/usage",
        ok(json!({"rate_limit":{"primary_window":{"used_percent":10,"limit_window_seconds":18000,"reset_at":100}}})),
    );
    server.serve(
        p_codex,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        ok(json!({"available_count":1,"credits":[{"id":"one","status":"available","expires_at":"2027-01-01T00:00:00Z"}]})),
    );
    let codex_first = read(
        UsageProvider::ChatGpt,
        &http_codex,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    server.replace(
        p_codex,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        ok(json!({"available_count":2,"credits":[{"id":"one","status":"available","expires_at":"2027-01-01T00:00:00Z"},{"id":"two","status":"available","expires_at":"2027-01-01T00:00:00Z"}]})),
    );
    let codex_manual_cached = read_with_policy(
        UsageProvider::ChatGpt,
        &http_codex,
        &key(),
        None,
        Timestamp(1799),
        Some(&codex_first),
        true,
    )
    .await?;
    assert_eq!(
        codex_manual_cached["resources"]["rateLimitResets"]["available"],
        1
    );
    let codex_manual_due = read_with_policy(
        UsageProvider::ChatGpt,
        &http_codex,
        &key(),
        None,
        Timestamp(1800),
        Some(&codex_manual_cached),
        true,
    )
    .await?;
    assert_eq!(
        codex_manual_due["resources"]["rateLimitResets"]["available"],
        2
    );

    let p_zai = Provider::Zai;
    server.serve(
        p_zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        ok(json!({"success":true,"code":200,"data":{"limits":[{"type":"TOKENS_LIMIT","number":5,"unit":3,"percentage":10,"nextResetTime":100000}]}})),
    );
    server.serve(
        p_zai,
        Method::Get,
        "/api/biz/subscription/list",
        ok(json!({"data":[{"productName":"Pro"}]})),
    );
    server.serve(
        p_zai,
        Method::Get,
        "/api/biz/customer-package-reset/list?targetType=PERSONAL",
        ok(json!({"success":true,"data":{}})),
    );
    server.serve(
        p_zai,
        Method::Get,
        "/api/biz/boosterPack/usage/remaining",
        ok(json!({"success":true,"data":{}})),
    );
    let zai = jackin_usage::connected::KeyConnection::Zai;
    let secret = Secret::new("fixture-access".to_owned());
    let zai_first = zai
        .read_with_policy(&server.endpoints(), &secret, Timestamp(0), None, false)
        .await?;
    server.replace(
        p_zai,
        Method::Get,
        "/api/biz/subscription/list",
        ok(json!({"data":[{"productName":"Max"}]})),
    );
    let zai_manual_cached = zai
        .read_with_policy(
            &server.endpoints(),
            &secret,
            Timestamp(1799),
            Some(&zai_first),
            true,
        )
        .await?;
    assert_eq!(zai_manual_cached["plan"], "Pro");
    let zai_manual_due = zai
        .read_with_policy(
            &server.endpoints(),
            &secret,
            Timestamp(1800),
            Some(&zai_manual_cached),
            true,
        )
        .await?;
    assert_eq!(zai_manual_due["plan"], "Max");
    Ok(())
}

#[tokio::test]
async fn opencode_and_grok_honor_scheduled_and_manual_cache_ttls() -> Result<()> {
    let server = UsageServer::start().await?;
    let p_oc = Provider::Opencode;
    let http_oc = http(&server, p_oc)?;
    server.serve(p_oc,Method::Get,"/zen/go/v1/usage",ok(json!({"usage":{"rolling":{"percent":1,"resetsAt":"2026-01-01T05:00:00Z"},"weekly":{"percent":2,"resetsAt":"2026-01-08T00:00:00Z"},"monthly":{"percent":3,"resetsAt":"2026-02-01T00:00:00Z"}}})));
    server.serve(
        p_oc,
        Method::Get,
        "/console/api/go/status",
        ok(json!({"product":"go"})),
    );
    server.serve(p_oc, Method::Get, "/console/api/user", ok(json!({})));
    let oc_first = read(
        UsageProvider::OpenCode,
        &http_oc,
        &key(),
        Some("work"),
        Timestamp(0),
        None,
    )
    .await?;
    server.replace(
        p_oc,
        Method::Get,
        "/console/api/go/status",
        ok(json!({"product":"go-plus"})),
    );
    let oc_manual_cached = read_with_policy(
        UsageProvider::OpenCode,
        &http_oc,
        &key(),
        Some("work"),
        Timestamp(3599),
        Some(&oc_first),
        true,
    )
    .await?;
    assert_eq!(oc_manual_cached["plan"], "Go");
    let oc_manual_due = read_with_policy(
        UsageProvider::OpenCode,
        &http_oc,
        &key(),
        Some("work"),
        Timestamp(3600),
        Some(&oc_manual_cached),
        true,
    )
    .await?;
    assert_eq!(oc_manual_due["plan"], "Go Plus");

    let p_grok = Provider::Grok;
    let http_grok = http(&server, p_grok)?;
    server.serve(
        p_grok,
        Method::Get,
        "/v1/billing?format=credits",
        ok(json!({"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-01-01T00:00:00Z","end":"2026-01-08T00:00:00Z"}}})),
    );
    server.serve(
        p_grok,
        Method::Get,
        "/v1/settings",
        ok(json!({"subscription_tier_display":"Team"})),
    );
    let grok_first = read(
        UsageProvider::Grok,
        &http_grok,
        &key(),
        None,
        Timestamp(0),
        None,
    )
    .await?;
    server.replace(
        p_grok,
        Method::Get,
        "/v1/settings",
        ok(json!({"subscription_tier_display":"Enterprise"})),
    );
    let grok_manual_cached = read_with_policy(
        UsageProvider::Grok,
        &http_grok,
        &key(),
        None,
        Timestamp(3599),
        Some(&grok_first),
        true,
    )
    .await?;
    assert_eq!(grok_manual_cached["plan"], "Team");
    let grok_manual_due = read_with_policy(
        UsageProvider::Grok,
        &http_grok,
        &key(),
        None,
        Timestamp(3600),
        Some(&grok_manual_cached),
        true,
    )
    .await?;
    assert_eq!(grok_manual_due["plan"], "Enterprise");
    Ok(())
}

fn assert_credit_deadlines(usage: &Value, first_expiry: i64) -> Result<()> {
    let wallets = usage["credit_balances"]
        .as_array()
        .ok_or("missing wallets")?;
    assert_eq!(wallets.len(), 2);
    let wallet = wallets
        .iter()
        .find(|row| row["available"] == 21000.0)
        .ok_or("missing wallet")?;
    assert_eq!(wallet["per_day"], 25.0);
    assert_eq!(wallet["needs_attention"], true);
    let parts = wallet["parts"]
        .as_array()
        .ok_or("missing credit balances")?;
    for (amount, expires_at) in [
        (2500.0, first_expiry),
        (17500.0, 1_801_440_000),
        (1000.0, 1_799_107_200),
    ] {
        let part = parts
            .iter()
            .find(|part| part["available"] == amount && part["expires_at"] == expires_at)
            .ok_or("missing credit part")?;
        assert_eq!(part["available"], amount);
    }
    Ok(())
}

#[tokio::test]
async fn claude_subscription_credit_is_separate_from_prepaid_and_survives_cached_reads()
-> Result<()> {
    let server = UsageServer::start().await?;
    let p = Provider::Claude;
    let http = http(&server, p)?;
    let org = "00000000-0000-4000-8000-0000000000a1";
    let other = "00000000-0000-4000-8000-0000000000b2";
    server.serve(p, Method::Get, "/api/oauth/usage", ok(json!({})));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        ok(json!({"organization":{"organization_type":"claude_max","uuid":org}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        ok(json!({"cedar_ember":{"eligible":false,"grants":[]}})),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        ok(json!([{"uuid":org},{"uuid":other}])),
    );
    let path = format!("/api/oauth/organizations/{org}/prepaid/credits");
    let now = 1_798_500_000;
    let first_expiry = now + 60 + 86_400;
    server.serve(p, Method::Get, &path, ok(json!({
        "amount":21000,"currency":"USD",
        "tranches":[
            {"remaining_amount_minor_units":2500,"expires_at":first_expiry},
            {"remaining_amount_minor_units":17500,"expires_at":"2027-02-01T00:00:00Z"}
        ],
        "promo_tranches":[
            {"program_id":"subscription_api_credit","remaining_amount_minor_units":0,"expires_at":now-86_400},
            {"program_id":"subscription_api_credit","remaining_amount_minor_units":1000,"expires_at":"2027-01-05T00:00:00Z"}
        ]
    })));
    server.serve(p, Method::Get, &format!("/api/oauth/organizations/{other}/prepaid/credits"), ok(json!({
        "amount":1200,"currency":"USD","promo_tranches":[{"program_id":"unrelated","remaining_amount_minor_units":1200,"expires_at":"2027-01-01T00:00:00Z"}]
    })));
    let first = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(now),
        None,
    )
    .await?;
    let cached = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(now + 60),
        Some(&first),
    )
    .await?;
    let account = jackin_usage::accounts::ConnectedAccount {
        id: uuid::Uuid::from_u128(1),
        provider: UsageProvider::Claude,
        email: None,
        email_source: None,
        label: "Example".to_owned(),
        position: 0,
        preferences: jackin_usage::accounts::AccountPreferences::default(),
        acquisition: jackin_usage::AcquisitionMode::PolledApi,
    };
    let export = |snapshot: &Value| {
        jackin_usage::export::snapshot_account(&account, Some(now + 60), Some(snapshot), now + 60)
    };
    for snapshot in [&first, &cached] {
        let data = export(snapshot);
        let usage = &data["usage"];
        let credit = &usage["subscription_api_credit"];
        assert_eq!(credit["linked"], true);
        assert_eq!(credit["monthly_usd"], 100);
        assert_eq!(credit["remaining_usd"], 10.0);
        assert_eq!(credit["expires_at"], 1_799_107_200);
        assert_eq!(credit["fetched_at"], now);
        let wallet = &usage["resources"]["prepaidCredits"];
        assert_eq!(wallet["available"], 21000.0);
        assert_eq!(wallet["expires_at"], first_expiry);
        assert!(wallet.get("per_day").is_none());
        assert_credit_deadlines(usage, first_expiry)?;
        let expired = jackin_usage::export::snapshot_account(
            &account,
            Some(now + 60),
            Some(snapshot),
            first_expiry,
        );
        let parts = expired["usage"]["expired_credits"]
            .as_array()
            .ok_or("missing credit balances")?;
        let losses: Vec<_> = parts
            .iter()
            .filter(|part| part["lost"] == true)
            .map(|part| part["available"].as_f64())
            .collect();
        assert_eq!(losses, [Some(2500.0)]);
        assert_eq!(
            usage["resources"][format!("prepaidCredits/{other}")]["available"],
            1200.0
        );
    }
    server.replace(p, Method::Get, &path, ok(json!({"amount":0,"currency":"USD","promo_tranches":[
        {"program_id":"subscription_api_credit","remaining_amount_minor_units":0,"expires_at":"2027-01-05T00:00:00Z"}
    ]})));
    let spent = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(now + 7300),
        Some(&cached),
    )
    .await?;
    assert_eq!(
        export(&spent)["usage"]["subscription_api_credit"]["remaining_usd"],
        0.0
    );
    server.replace(
        p,
        Method::Get,
        &path,
        ok(json!({"amount":5000,"currency":"USD","promo_tranches":[
            {"program_id":"subscription_api_credit","expires_at":null}
        ]})),
    );
    let unknown = read(
        UsageProvider::Claude,
        &http,
        &key(),
        Some(org),
        Timestamp(now + 14700),
        Some(&spent),
    )
    .await?;
    let data = export(&unknown);
    let credit = &data["usage"]["subscription_api_credit"];
    assert!(credit.get("remaining_usd").is_none());
    assert!(credit.get("expires_at").is_none());
    assert_eq!(
        credit["guidance"],
        "not known, look at claude.ai Settings > Billing"
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}
