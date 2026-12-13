// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use jackin_core::{Provider, Secret, Timestamp};
use jackin_testkit::{FakeClock, Method, Route, UsageServer};
use jackin_usage::accounts::{CandidateIdentity, UsageProvider};
use jackin_usage::connected::KeyConnection;
use jackin_usage::onboarding::OwnedLogin;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{Result, Vault, db};

#[tokio::test]
async fn a_percentage_only_tokens_limit_is_skipped_instead_of_failing_the_account() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let key = Secret::new("percentage-only".into());
    let id = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Zai,
        None,
        "work",
        &CandidateIdentity::api_key(&key),
        &KeyConnection::Zai.encode(&key)?,
    )?;
    let server = UsageServer::start().await?;
    server.serve(
        Provider::Zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::json(
            200,
            &json!({"success":true,"code":200,"data":{"limits":[
                {"type":"TOKENS_LIMIT","percentage":42},
                {"type":"TOKENS_LIMIT","unit":6,"number":1,"percentage":12}
            ]}})
            .to_string(),
        )
        .requires_header("authorization", "Bearer percentage-only"),
    );
    for (route, body) in [
        ("/api/biz/subscription/list", r#"{"data":[]}"#),
        (
            "/api/biz/customer-package-reset/list?targetType=PERSONAL",
            r#"{"data":{}}"#,
        ),
        (
            "/api/biz/boosterPack/usage/remaining",
            r#"{"success":true,"data":{}}"#,
        ),
    ] {
        server.serve(Provider::Zai, Method::Get, route, Route::json(200, body));
    }
    let service = OwnedLogin::new(path, server.endpoints(), Arc::new(FakeClock::new()), vault);
    let account = registry
        .list()?
        .into_iter()
        .find(|account| account.id == id)
        .ok_or("missing account")?;
    service.refresh(&account, &CancellationToken::new()).await?;
    let snapshot = registry
        .snapshots()?
        .into_iter()
        .find(|(account, _, _)| account.id == id)
        .and_then(|(_, _, snapshot)| snapshot)
        .ok_or("missing refreshed quota")?;
    assert_eq!(snapshot["resources"]["weekly"]["used"], 12.0);
    assert!(snapshot["resources"].get("session").is_none());
    assert!(server.mismatches().is_empty());
    Ok(())
}

const RESET_LIST: &str = r#"{"success":true,"data":{"weekResets":[
    {"available":true,"recordId":7,"grantType":"monthly","expireTime":"2026-12-22 23:59:59"}
]}}"#;
const EMPTY_BOOSTER: &str = r#"{"code":200,"data":{"nearestExpireTime":null,"packageCount":0,"remainingPercent":null,"totalBalance":0,"totalMagnitude":0,"unusedPackCount":0},"msg":"Operation successful","success":true}"#;
const PACK: &str = r#"{"code":200,"data":{"nearestExpireTime":"2026-12-22 23:59:59","packageCount":1,"remainingPercent":62.5,"totalBalance":5,"totalMagnitude":5,"unusedPackCount":2},"msg":"Operation successful","success":true}"#;
const BOOSTER: &str = "/api/biz/boosterPack/usage/remaining";

async fn served(booster: Route) -> Result<UsageServer> {
    let server = UsageServer::start().await?;
    for (path, body) in [
        (
            "/api/monitor/usage/quota/limit",
            r#"{"success":true,"code":200,"data":{"limits":[]}}"#,
        ),
        ("/api/biz/subscription/list", r#"{"data":[]}"#),
        (
            "/api/biz/customer-package-reset/list?targetType=PERSONAL",
            RESET_LIST,
        ),
    ] {
        server.serve(Provider::Zai, Method::Get, path, Route::json(200, body));
    }
    server.serve(Provider::Zai, Method::Get, BOOSTER, booster);
    Ok(server)
}

async fn read_at(
    server: &UsageServer,
    key: &Secret,
    now: i64,
    previous: Option<&Value>,
) -> Result<Value> {
    Ok(KeyConnection::Zai
        .read_with_policy(&server.endpoints(), key, Timestamp(now), previous, false)
        .await?)
}

#[tokio::test]
async fn a_booster_pack_is_decoded_with_used_remaining_count_and_reset_expiry() -> Result<()> {
    let server = served(Route::json(200, PACK)).await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    let pack = &first["resources"]["boosterPack"];
    assert_eq!(pack["used"], 37.5);
    assert_eq!(pack["remaining"], 62.5);
    assert_eq!(pack["unused_packs"], 2);
    assert_eq!(pack["resets_at"], first["resets"][0]["expiresAt"]);
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn the_verified_empty_booster_answer_writes_no_resource() -> Result<()> {
    let server = served(Route::json(200, EMPTY_BOOSTER)).await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    assert!(first["resources"].get("boosterPack").is_none());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn a_failed_booster_read_after_the_hour_keeps_the_previous_pack() -> Result<()> {
    let server = served(Route::json(200, PACK)).await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    server.replace(Provider::Zai, Method::Get, BOOSTER, Route::status(500));
    let later = read_at(&server, &key, 1000 + 3601, Some(&first)).await?;
    assert_eq!(later["resources"]["boosterPack"]["remaining"], 62.5);
    Ok(())
}

#[tokio::test]
async fn an_empty_booster_answer_after_the_hour_drops_the_stored_pack() -> Result<()> {
    let server = served(Route::json(200, PACK)).await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    server.replace(
        Provider::Zai,
        Method::Get,
        BOOSTER,
        Route::json(200, EMPTY_BOOSTER),
    );
    let later = read_at(&server, &key, 1000 + 3601, Some(&first)).await?;
    assert!(later["resources"].get("boosterPack").is_none());
    Ok(())
}

#[tokio::test]
async fn a_failed_booster_read_without_a_previous_snapshot_still_succeeds() -> Result<()> {
    let server = served(Route::status(500)).await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    assert!(first["resources"].get("boosterPack").is_none());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn an_out_of_range_booster_percent_is_rejected_without_failing_the_read() -> Result<()> {
    let server = served(Route::json(
        200,
        r#"{"success":true,"code":200,"data":{"remainingPercent":120}}"#,
    ))
    .await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    assert!(first["resources"].get("boosterPack").is_none());
    Ok(())
}

#[tokio::test]
async fn a_booster_answer_within_the_hour_keeps_the_cached_pack() -> Result<()> {
    let server = served(Route::json(200, PACK)).await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    server.replace(
        Provider::Zai,
        Method::Get,
        BOOSTER,
        Route::json(200, EMPTY_BOOSTER),
    );
    let cached = read_at(&server, &key, 1000 + 1800, Some(&first)).await?;
    assert_eq!(cached["resources"]["boosterPack"]["remaining"], 62.5);
    Ok(())
}

#[tokio::test]
async fn a_pack_whose_expiry_passed_is_dropped_even_when_the_reread_fails() -> Result<()> {
    let server = served(Route::json(
        200,
        r#"{"success":true,"data":{"nearestExpireTime":"1970-01-01 09:00:00","remainingPercent":40,"unusedPackCount":1}}"#,
    ))
    .await?;
    let key = Secret::new("booster".into());
    let first = read_at(&server, &key, 1000, None).await?;
    assert_eq!(first["resources"]["boosterPack"]["remaining"], 40.0);
    server.replace(Provider::Zai, Method::Get, BOOSTER, Route::status(500));
    let later = read_at(&server, &key, 1000 + 3601, Some(&first)).await?;
    assert!(later["resources"].get("boosterPack").is_none());
    Ok(())
}

#[tokio::test]
async fn a_numeric_booster_expiry_is_rejected_without_failing_the_read() -> Result<()> {
    let server = served(Route::json(
        200,
        r#"{"success":true,"data":{"nearestExpireTime":1797830400,"remainingPercent":40}}"#,
    ))
    .await?;
    let key = Secret::new("booster".into());
    let snapshot = read_at(&server, &key, 1000, None).await?;
    assert!(snapshot["resources"].get("boosterPack").is_none());
    assert!(server.mismatches().is_empty());
    Ok(())
}
