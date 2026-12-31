// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::time::Duration;

use jackin_core::Provider;
use jackin_testkit::{Method, Route, UsageServer};
use jackin_usage_provider_boundless::{MAX_QUOTA_WINDOWS, Region, fetch, read};
use jackin_usage_provider_core::{BucketKind, Http, ProviderError, Remaining};

const KEY: &str = "fixture";
const QUOTA_PATH: &str = "/v1/quota";
const CREDITS_PATH: &str = "/v1/credits";
const EMPTY_QUOTA: &str = r#"{"accounts":[],"version":1}"#;

fn serve(server: &UsageServer, path: &str, body: &str) {
    server.replace(
        Provider::Boundless,
        Method::Get,
        path,
        Route::json(200, body).requires_header("authorization", &format!("Bearer {KEY}")),
    );
}

fn serve_with_host(server: &UsageServer, path: &str, body: &str, host: &str) {
    server.replace(
        Provider::Boundless,
        Method::Get,
        path,
        Route::json(200, body)
            .requires_header("authorization", &format!("Bearer {KEY}"))
            .requires_header("host", host),
    );
}

fn http(server: &UsageServer) -> Result<Http, ProviderError> {
    Http::new(Duration::from_secs(4)).with_base(&server.provider_base(Provider::Boundless))
}

#[test]
fn regions_name_their_api_origins() {
    assert_eq!(Region::Us.as_str(), "us");
    assert_eq!(Region::Eu.as_str(), "eu");
    assert_eq!(
        Region::Us.api_url(),
        "https://api.inference.boundless.network"
    );
    assert_eq!(
        Region::Eu.api_url(),
        "https://api.eu.inference.boundless.network"
    );
}

#[tokio::test]
async fn balance_minor_rounds_half_away_from_zero_from_the_exact_decimal()
-> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    serve(&server, QUOTA_PATH, EMPTY_QUOTA);
    for (balance, cents) in [
        ("1.005", 101),
        ("0.005", 1),
        ("2.675", 268),
        ("10.075", 1008),
        ("-1.005", -101),
    ] {
        let credits = format!(r#"{{"balance":"{balance}","currency":"usd","plan":null}}"#);
        serve(&server, CREDITS_PATH, &credits);
        let usage = read(&http, Region::Us, KEY).await?;
        assert_eq!(usage.credits.balance_minor()?, cents, "{balance}");
    }
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn team_credits_is_absent_when_the_key_is_missing_or_null() -> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    serve(&server, QUOTA_PATH, EMPTY_QUOTA);
    for body in [
        r#"{"balance":0,"currency":"usd","plan":{}}"#,
        r#"{"balance":0,"currency":"usd","plan":{"team_credits":null}}"#,
    ] {
        serve(&server, CREDITS_PATH, body);
        let usage = read(&http, Region::Us, KEY).await?;
        assert!(
            usage
                .credits
                .plan
                .and_then(|plan| plan.team_credits)
                .is_none(),
            "{body}"
        );
    }
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn malformed_team_credits_is_rejected() -> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    serve(&server, QUOTA_PATH, EMPTY_QUOTA);
    for body in [
        r#"{"balance":0,"currency":"usd","plan":{"team_credits":true}}"#,
        r#"{"balance":0,"currency":"usd","plan":{"team_credits":"oops"}}"#,
    ] {
        serve(&server, CREDITS_PATH, body);
        let parsed = read(&http, Region::Us, KEY).await;
        assert!(
            matches!(
                parsed,
                Err(ProviderError::Decode("invalid Boundless credits response"))
            ),
            "{body}: {parsed:?}"
        );
    }
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn out_of_range_used_percent_is_rejected_as_an_exact_decimal() -> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    for used in ["100.0000000000000000000001", "-0.0000000000000000000001"] {
        let body =
            format!(r#"{{"accounts":[{{"id":"org_1","windows":[{{"usedPercent":{used}}}]}}]}}"#);
        serve(&server, QUOTA_PATH, &body);
        let parsed = read(&http, Region::Us, KEY).await;
        assert!(
            matches!(
                parsed,
                Err(ProviderError::Decode("invalid Boundless quota percentage"))
            ),
            "{used}: {parsed:?}"
        );
    }
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn too_many_quota_windows_are_rejected() -> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    let window = r#"{"id":"unlimited","label":"Unlimited refill","usedPercent":10}"#;
    let windows = vec![window; MAX_QUOTA_WINDOWS + 1].join(",");
    let body = format!(
        r#"{{"accounts":[{{"id":"org_1","label":"Mega Unlimited","windows":[{windows}]}}],"version":1}}"#
    );
    serve(&server, QUOTA_PATH, &body);
    let parsed = read(&http, Region::Us, KEY).await;
    assert!(
        matches!(
            parsed,
            Err(ProviderError::Decode("too many Boundless quota windows"))
        ),
        "{parsed:?}"
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn quota_accounts_are_capped() -> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    serve(
        &server,
        CREDITS_PATH,
        r#"{"balance":0,"currency":"usd","plan":null}"#,
    );
    let account = r#"{"id":"org","windows":[]}"#;
    let at_limit = format!(
        r#"{{"accounts":[{}],"version":1}}"#,
        vec![account; MAX_QUOTA_WINDOWS].join(",")
    );
    serve(&server, QUOTA_PATH, &at_limit);
    let usage = read(&http, Region::Us, KEY).await?;
    assert_eq!(usage.accounts.len(), MAX_QUOTA_WINDOWS);
    let over_limit = format!(
        r#"{{"accounts":[{}],"version":1}}"#,
        vec![account; MAX_QUOTA_WINDOWS + 1].join(",")
    );
    serve(&server, QUOTA_PATH, &over_limit);
    let parsed = read(&http, Region::Us, KEY).await;
    assert!(
        matches!(
            parsed,
            Err(ProviderError::Decode("too many Boundless quota windows"))
        ),
        "{parsed:?}"
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn text_fields_are_capped_on_utf8_boundaries_and_keys_are_trimmed()
-> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    let long_text = format!("a{}", "é".repeat(200));
    let long_id = format!("a{}", "é".repeat(100));
    let quota = format!(
        r#"{{"accounts":[{{"id":"org","label":"{long_text}","windows":[{{"id":"{long_id}","label":"{long_text}","usedPercent":10}}]}}],"version":1}}"#
    );
    let credits = format!(
        r#"{{"balance":0,"currency":"usd","plan":{{"name":"{long_text}","status":"{long_text}","team_credits":0}}}}"#
    );
    serve(&server, QUOTA_PATH, &quota);
    serve(&server, CREDITS_PATH, &credits);
    let usage = read(&http, Region::Us, &format!("  {KEY}  ")).await?;
    let label = usage.accounts[0].label.as_deref().ok_or("account label")?;
    let window = &usage.accounts[0].windows[0];
    let label_expected = format!("a{}", "é".repeat(127));
    let id_expected = format!("a{}", "é".repeat(63));
    assert_eq!(label, label_expected.as_str());
    assert_eq!(label.len(), 255);
    assert_eq!(window.id, id_expected);
    assert_eq!(window.id.len(), 127);
    assert_eq!(window.label, label_expected.as_str());
    assert_eq!(window.label.len(), 255);
    let plan = usage.credits.plan.as_ref().ok_or("plan")?;
    assert_eq!(plan.name.as_deref(), Some(label_expected.as_str()));
    assert_eq!(plan.status.as_deref(), Some(label_expected.as_str()));
    let billing = read(&http, Region::Us, "  sk-bill-secret  ").await;
    assert!(
        matches!(
            billing,
            Err(ProviderError::Unsupported(
                "Boundless billing keys cannot read usage; use an inference key"
            ))
        ),
        "{billing:?}"
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn balance_bounds_and_sub_cent_balances() -> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    serve(&server, QUOTA_PATH, EMPTY_QUOTA);
    for (balance, expected) in [
        (
            "90071992547409.91",
            Ok::<i64, ProviderError>(9_007_199_254_740_991),
        ),
        (
            "-90071992547409.91",
            Ok::<i64, ProviderError>(-9_007_199_254_740_991),
        ),
        ("90071992547409.92", Err(ProviderError::OUT_OF_RANGE)),
    ] {
        let credits = format!(r#"{{"balance":"{balance}","currency":"usd","plan":null}}"#);
        serve(&server, CREDITS_PATH, &credits);
        let usage = read(&http, Region::Us, KEY).await?;
        assert_eq!(usage.credits.balance_minor(), expected, "{balance}");
    }
    serve(
        &server,
        CREDITS_PATH,
        r#"{"balance":"90071992547409.92","currency":"usd","plan":null}"#,
    );
    let rejected = fetch(&http, Region::Us, KEY).await;
    assert!(
        matches!(rejected, Err(ProviderError::OUT_OF_RANGE)),
        "{rejected:?}"
    );
    serve(
        &server,
        QUOTA_PATH,
        r#"{"accounts":[{"id":"org","windows":[{"id":"unlimited","label":"Unlimited refill","usedPercent":10}]}],"version":1}"#,
    );
    serve(
        &server,
        CREDITS_PATH,
        r#"{"balance":"0.001","currency":"usd","plan":null}"#,
    );
    let usage = read(&http, Region::Us, KEY).await?;
    let buckets = usage.buckets()?;
    assert_eq!(buckets.len(), 1, "{buckets:?}");
    assert_eq!(buckets[0].kind, BucketKind::Other);
    assert_eq!(buckets[0].label, "Unlimited refill");
    serve(
        &server,
        CREDITS_PATH,
        r#"{"balance":"0.005","currency":"usd","plan":null}"#,
    );
    let usage = read(&http, Region::Us, KEY).await?;
    let buckets = usage.buckets()?;
    let balance = buckets
        .iter()
        .find(|bucket| bucket.kind == BucketKind::Credits)
        .ok_or("balance bucket")?;
    assert_eq!(balance.label, "Balance");
    match balance.remaining.as_ref() {
        Some(Remaining::Amount(money)) => {
            assert_eq!(money.text(), "0.01");
            assert_eq!(money.unit(), "USD");
        }
        other => return Err(format!("unexpected balance remaining: {other:?}").into()),
    }
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn region_routes_requests_to_its_origin() -> Result<(), Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    let eu = "api.eu.inference.boundless.network";
    serve_with_host(&server, QUOTA_PATH, EMPTY_QUOTA, eu);
    serve_with_host(
        &server,
        CREDITS_PATH,
        r#"{"balance":0,"currency":"usd","plan":null}"#,
        eu,
    );
    let usage = read(&http, Region::Eu, KEY).await?;
    assert!(usage.accounts.is_empty());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    let us = "api.inference.boundless.network";
    serve_with_host(&server, QUOTA_PATH, EMPTY_QUOTA, us);
    serve_with_host(
        &server,
        CREDITS_PATH,
        r#"{"balance":0,"currency":"usd","plan":null}"#,
        us,
    );
    let usage = read(&http, Region::Us, KEY).await?;
    assert!(usage.accounts.is_empty());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}
