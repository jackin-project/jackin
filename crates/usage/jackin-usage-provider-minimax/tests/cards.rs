// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::time::Duration;

use jackin_core::Provider;
use jackin_testkit::{Method, Route, UsageServer};
use jackin_usage_provider_core::{Bucket, Credential, Http, ProviderError, Remaining};
use jackin_usage_provider_minimax::{Region, fetch, login_region};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_767_000_000;
const TOKEN_PLAN: &str = "/v1/token_plan/remains";
const LOGIN_PLAN: &str =
    "/v1/api/openplatform/coding_plan/remains?business=Agent&device_platform=mcode";
const CARDS: &str = "/backend/account/reset_card/list?page=1&size=20";
const CARDS_PAGE_2: &str = "/backend/account/reset_card/list?page=2&size=20";
const PLAN_BODY: &str = r#"{"base_resp":{"status_code":0},"model_remains":[{"model_name":"general","current_interval_remaining_percent":50,"end_time":1767243600000}]}"#;
const LOGIN: &str = r#"{"records":{"com.minimax.mcode.oauth.prod.en\u0000a1b2c3d4e5f6":{"accessToken":"card-access","expiresAtMs":1790000000000}}}"#;
const CHINA_LOGIN: &str = r#"{"records":{"com.minimax.mcode.oauth.prod.cn\u0000a1b2c3d4e5f6":{"accessToken":"card-access","expiresAtMs":1790000000000}}}"#;
const UNREGIONED_LOGIN: &str =
    r#"{"records":{"device":{"accessToken":"card-access","expiresAtMs":1790000000000}}}"#;

fn card(id: &str, expiry_ms: i64) -> String {
    format!(
        r#"{{"card_id":"{id}","source_type":"mcode_inner_privilege","expire_time":{expiry_ms},"out_biz_no":"biz-{id}"}}"#
    )
}

fn card_list(cards: &[String], total: usize) -> String {
    format!(
        r#"{{"cards":[{}],"total":{total},"base_resp":{{"status_code":0}}}}"#,
        cards.join(",")
    )
}

fn resets(buckets: &[Bucket]) -> Option<&Bucket> {
    buckets.iter().find(|bucket| bucket.label == "full resets")
}

fn plan_window(buckets: &[Bucket]) -> &Bucket {
    &buckets[0]
}

async fn server() -> Result<UsageServer> {
    let server = UsageServer::start().await?;
    server.serve(
        Provider::Minimax,
        Method::Get,
        LOGIN_PLAN,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer card-access"),
    );
    Ok(server)
}

fn http(server: &UsageServer) -> Result<Http> {
    Ok(Http::new(Duration::from_secs(4)).with_base(&server.provider_base(Provider::Minimax))?)
}

#[tokio::test]
async fn a_login_credential_carries_the_plan_windows_and_one_full_resets_bucket() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    let list = card_list(
        &[
            card("3176743", 1_797_830_600_000),
            card("3176744", 1_797_830_700_000),
            card("3176740", 1_766_999_000_000),
        ],
        3,
    );
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS,
        Route::json(200, &list).requires_header("authorization", "Bearer card-access"),
    );
    let buckets = fetch(&http, Credential::Login(LOGIN), NOW).await?;
    assert_eq!(plan_window(&buckets).label, "5-hour");
    let bucket = resets(&buckets).ok_or("missing resets bucket")?;
    assert_eq!(bucket.resets_at, Some(1_797_830_600));
    match &bucket.remaining {
        Some(Remaining::Amount(money)) => {
            assert_eq!(money.text(), "2");
            assert_eq!(money.unit(), "resets");
        }
        other => panic!("expected a resets amount, found {other:?}"),
    }
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn the_card_list_is_followed_across_pages_up_to_its_total() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS,
        Route::json(200, &card_list(&[card("1", 1_797_830_600_000)], 2))
            .requires_header("authorization", "Bearer card-access"),
    );
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PAGE_2,
        Route::json(200, &card_list(&[card("2", 1_797_830_700_000)], 2))
            .requires_header("authorization", "Bearer card-access"),
    );
    let buckets = fetch(&http, Credential::Login(LOGIN), NOW).await?;
    let bucket = resets(&buckets).ok_or("missing resets bucket")?;
    match &bucket.remaining {
        Some(Remaining::Amount(money)) => assert_eq!(money.text(), "2"),
        other => panic!("expected a resets amount, found {other:?}"),
    }
    assert_eq!(bucket.resets_at, Some(1_797_830_600));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn a_token_credential_never_requests_the_card_list() -> Result<()> {
    let server = UsageServer::start().await?;
    let http = http(&server)?;
    server.serve(
        Provider::Minimax,
        Method::Get,
        TOKEN_PLAN,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    let buckets = fetch(&http, Credential::Token("plan-key"), NOW).await?;
    assert_eq!(plan_window(&buckets).label, "5-hour");
    assert!(resets(&buckets).is_none());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn a_failing_card_list_keeps_the_plan_windows() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS,
        Route::status(500).requires_header("authorization", "Bearer card-access"),
    );
    let buckets = fetch(&http, Credential::Login(LOGIN), NOW).await?;
    assert_eq!(plan_window(&buckets).label, "5-hour");
    assert!(resets(&buckets).is_none());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn a_card_without_an_out_biz_no_is_rejected_and_the_plan_windows_remain() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    let list = r#"{"cards":[{"card_id":"3176743","source_type":"mcode_inner_privilege","expire_time":1797830600000}],"total":1,"base_resp":{"status_code":0}}"#;
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS,
        Route::json(200, list).requires_header("authorization", "Bearer card-access"),
    );
    let buckets = fetch(&http, Credential::Login(LOGIN), NOW).await?;
    assert_eq!(plan_window(&buckets).label, "5-hour");
    assert!(resets(&buckets).is_none());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[test]
fn a_record_key_names_the_region_of_its_card_host() {
    assert_eq!(
        login_region("com.minimax.mcode.oauth.prod.en\u{0000}a1b2c3d4"),
        Some(Region::Global)
    );
    assert_eq!(
        login_region("com.minimax.mcode.oauth.prod.cn\u{0000}a1b2c3d4"),
        Some(Region::China)
    );
    assert_eq!(login_region("device"), None);
    assert_eq!(
        login_region("com.minimax.mcode.oauth.prod.jp\u{0000}a1b2c3d4"),
        None
    );
}

#[tokio::test]
async fn a_card_repeated_across_pages_is_counted_once() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    let repeated = card_list(&[card("3176743", 1_797_830_600_000)], 2);
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS,
        Route::json(200, &repeated).requires_header("authorization", "Bearer card-access"),
    );
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PAGE_2,
        Route::json(200, &repeated).requires_header("authorization", "Bearer card-access"),
    );
    let buckets = fetch(&http, Credential::Login(LOGIN), NOW).await?;
    let bucket = resets(&buckets).ok_or("missing resets bucket")?;
    match &bucket.remaining {
        Some(Remaining::Amount(money)) => assert_eq!(money.text(), "1"),
        other => panic!("expected a resets amount, found {other:?}"),
    }
    assert_eq!(bucket.resets_at, Some(1_797_830_600));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn a_rate_limited_card_list_is_propagated_by_the_read() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS,
        Route::status(429)
            .reply_header("retry-after", "30")
            .requires_header("authorization", "Bearer card-access"),
    );
    let outcome = fetch(&http, Credential::Login(LOGIN), NOW).await;
    assert!(
        matches!(outcome, Err(ProviderError::RateLimited { .. })),
        "{outcome:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_china_login_record_requests_the_card_list_and_gets_the_bucket() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    let list = card_list(&[card("3176743", 1_797_830_600_000)], 1);
    server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS,
        Route::json(200, &list).requires_header("authorization", "Bearer card-access"),
    );
    let buckets = fetch(&http, Credential::Login(CHINA_LOGIN), NOW).await?;
    let bucket = resets(&buckets).ok_or("missing resets bucket")?;
    match &bucket.remaining {
        Some(Remaining::Amount(money)) => assert_eq!(money.text(), "1"),
        other => panic!("expected a resets amount, found {other:?}"),
    }
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn a_login_record_that_names_no_region_requests_no_cards() -> Result<()> {
    let server = server().await?;
    let http = http(&server)?;
    let buckets = fetch(&http, Credential::Login(UNREGIONED_LOGIN), NOW).await?;
    assert_eq!(plan_window(&buckets).label, "5-hour");
    assert!(resets(&buckets).is_none());
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}
