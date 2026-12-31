// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::time::Duration;

use jackin_core::Provider;
use jackin_testkit::{Method, Route, UsageServer};
use jackin_usage_provider_boundless::{MAX_QUOTA_WINDOWS, Region, read};
use jackin_usage_provider_core::{Http, ProviderError};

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
