// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{Provider, Timestamp};
use jackin_testkit::{Method, Route};
use jackin_usage::{AccountUsage, Freshness, Refresh, UnavailableReason};
use jackin_usage_provider_core::retry_after_text;
use time::{
    Duration, OffsetDateTime, format_description::well_known::Rfc2822, macros::format_description,
};

use crate::support::{
    CODEX_PATH, T0, TestResult, UsageHarness, codex_body, codex_route, guard, unavailable,
    windows_of,
};

async fn limited(
    retry_after: &str,
) -> Result<(UsageHarness, jackin_usage::UsageAccount, AccountUsage), Box<dyn std::error::Error>> {
    let (harness, account) = UsageHarness::with_codex(&codex_body(10)).await?;
    harness.server.replace(
        Provider::Codex,
        Method::Get,
        CODEX_PATH,
        Route::status(429).reply_header("Retry-After", retry_after),
    );
    let first = harness.one(&account, Refresh::Cached).await?;
    harness.server.replace(
        Provider::Codex,
        Method::Get,
        CODEX_PATH,
        codex_route(&codex_body(10)),
    );
    Ok((harness, account, first))
}

fn limited_until(at: i64) -> UnavailableReason {
    UnavailableReason::RateLimited {
        retry_at: Some(Timestamp(at)),
    }
}

#[tokio::test]
async fn a_429_with_seconds_gives_the_retry_time() -> TestResult {
    guard(async {
        let (_harness, _account, first) = limited("600").await?;
        assert_eq!(unavailable(&first.outcome), &limited_until(T0 + 600));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cached_report_after_the_ttl_still_honors_the_retry_time() -> TestResult {
    guard(async {
        let (harness, account, _) = limited("600").await?;
        harness.advance(300);
        let again = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(unavailable(&again.outcome), &limited_until(T0 + 600));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_forced_report_asks_the_provider_again_during_the_retry_time() -> TestResult {
    guard(async {
        let (harness, account, _) = limited("600").await?;
        harness.advance(300);
        let again = harness.one(&account, Refresh::Force).await?;
        assert_eq!(windows_of(&again.outcome).len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_forced_report_that_is_limited_again_holds_the_new_retry_time() -> TestResult {
    guard(async {
        let (harness, account, _) = limited("600").await?;
        harness.advance(300);
        harness.server.replace(
            Provider::Codex,
            Method::Get,
            CODEX_PATH,
            Route::status(429).reply_header("Retry-After", "900"),
        );
        let forced = harness.one(&account, Refresh::Force).await?;
        assert_eq!(unavailable(&forced.outcome), &limited_until(T0 + 300 + 900));
        harness.server.replace(
            Provider::Codex,
            Method::Get,
            CODEX_PATH,
            codex_route(&codex_body(10)),
        );
        harness.advance(600);
        let cached = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(unavailable(&cached.outcome), &limited_until(T0 + 300 + 900));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_forced_report_that_fails_for_another_reason_keeps_the_retry_time() -> TestResult {
    guard(async {
        let (harness, account) = UsageHarness::with_codex(&codex_body(10)).await?;
        harness.one(&account, Refresh::Cached).await?;
        harness.advance(200);
        harness.server.replace(
            Provider::Codex,
            Method::Get,
            CODEX_PATH,
            Route::status(429).reply_header("Retry-After", "600"),
        );
        let limited = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(
            limited.freshness,
            Freshness::Stale {
                since: Timestamp(T0)
            }
        );
        harness.advance(300);
        harness
            .server
            .replace(Provider::Codex, Method::Get, CODEX_PATH, Route::status(503));
        let forced = harness.one(&account, Refresh::Force).await?;
        assert_eq!(
            forced.freshness,
            Freshness::Stale {
                since: Timestamp(T0)
            }
        );
        harness.server.replace(
            Provider::Codex,
            Method::Get,
            CODEX_PATH,
            codex_route(&codex_body(10)),
        );
        harness.advance(100);
        let cached = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(
            cached.freshness,
            Freshness::Stale {
                since: Timestamp(T0)
            }
        );
        harness.advance(201);
        let after = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(after.freshness, Freshness::Fresh);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn after_the_retry_time_the_provider_is_asked_again() -> TestResult {
    guard(async {
        let (harness, account, _) = limited("600").await?;
        harness.advance(601);
        let again = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(windows_of(&again.outcome).len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_retry_after_that_is_not_a_number_gives_no_retry_time() -> TestResult {
    guard(async {
        let (_harness, _account, first) = limited("soon").await?;
        assert_eq!(
            unavailable(&first.outcome),
            &UnavailableReason::RateLimited { retry_at: None }
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_retry_after_given_as_a_past_http_date_gives_no_retry_time() -> TestResult {
    guard(async {
        let (_harness, _account, first) = limited("Thu, 01 Jan 2026 00:10:00 GMT").await?;
        assert_eq!(
            unavailable(&first.outcome),
            &UnavailableReason::RateLimited { retry_at: None }
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_retry_after_given_as_a_future_http_date_gives_the_retry_time() -> TestResult {
    guard(async {
        let date = http_date(OffsetDateTime::now_utc() + Duration::seconds(600));
        let (_harness, _account, first) = limited(&date).await?;
        match unavailable(&first.outcome) {
            UnavailableReason::RateLimited { retry_at: Some(at) } => {
                assert!(
                    (at.0 - (T0 + 600)).abs() <= 2,
                    "the retry time {at:?} is not ten minutes away"
                );
            }
            other => panic!("expected a rate limited reason, found {other:?}"),
        }
        Ok(())
    })
    .await
}

fn http_date(at: OffsetDateTime) -> String {
    at.format(format_description!(
        "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
    ))
    .expect("an HTTP date")
}

fn instant(text: &str) -> OffsetDateTime {
    OffsetDateTime::parse(text, &Rfc2822).expect("an HTTP date")
}

#[test]
fn an_http_date_inside_the_current_second_is_already_past() {
    let now = instant("Thu, 01 Jan 2026 00:00:00 GMT") + Duration::milliseconds(500);
    assert_eq!(retry_after_text("Thu, 01 Jan 2026 00:00:00 GMT", now), None);
}

#[test]
fn an_http_date_at_the_current_instant_gives_no_wait() {
    let now = instant("Thu, 01 Jan 2026 00:00:00 GMT");
    assert_eq!(
        retry_after_text("Thu, 01 Jan 2026 00:00:00 GMT", now),
        Some(0)
    );
}

#[test]
fn an_http_date_with_an_offset_is_the_same_instant() {
    let now = instant("Thu, 01 Jan 2026 00:00:00 +0000") + Duration::milliseconds(500);
    assert_eq!(retry_after_text("Thu, 01 Jan 2026 00:00:00 GMT", now), None);
    assert_eq!(
        retry_after_text("Thu, 01 Jan 2026 00:00:00 +0000", now),
        None
    );
    let exact = instant("Thu, 01 Jan 2026 00:00:00 +0000");
    assert_eq!(
        retry_after_text("Thu, 01 Jan 2026 00:10:00 +0000", exact),
        Some(600)
    );
}

#[test]
fn a_numeric_retry_after_of_zero_gives_no_wait() {
    let now = instant("Thu, 01 Jan 2026 00:00:00 GMT") + Duration::milliseconds(500);
    assert_eq!(retry_after_text("0", now), Some(0));
}

#[test]
fn http_date_offsets_preserve_the_sign_of_minutes_and_validate_the_weekday() {
    let now = instant("Thu, 01 Jan 2026 00:00:00 GMT");
    for (header, wait) in [
        ("Thu, 01 Jan 2026 00:00:00 -0030", Some(1800)),
        ("Thu, 01 Jan 2026 00:00:00 +0030", None),
        ("Thu, 01 Jan 2026 00:00:00 GMT", Some(0)),
        ("Mon, 01 Jan 2026 00:00:00 GMT", None),
        ("Fri, 02 Jan 2026 00:00:00 +2400", None),
    ] {
        assert_eq!(retry_after_text(header, now), wait, "{header}");
    }
}

#[test]
fn iso_epochs_accept_provider_separators_and_signed_offsets() {
    use jackin_usage_provider_core::parse_iso_epoch;

    for timestamp in [
        "1970-01-01T00:00:00Z",
        "1970-01-01t00:00:00Z",
        "1970-01-01 00:00:00.999Z",
        "1969-12-31T23:30:00-00:30",
        "1970-01-01T00:30:00+00:30",
    ] {
        assert_eq!(parse_iso_epoch(timestamp), Some(0), "{timestamp}");
    }
    assert_eq!(parse_iso_epoch("1970-01-01X00:00:00Z"), None);
}

#[tokio::test]
async fn host_usage_rate_limited_without_retry_after_persists_fallback_hold() -> TestResult {
    guard(async {
        let (harness, account) = UsageHarness::with_codex(&codex_body(10)).await?;
        harness.server.replace(
            Provider::Codex,
            Method::Get,
            CODEX_PATH,
            Route::status(429),
        );
        let first = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(
            unavailable(&first.outcome),
            &UnavailableReason::RateLimited { retry_at: None }
        );
        harness.server.replace(
            Provider::Codex,
            Method::Get,
            CODEX_PATH,
            codex_route(&codex_body(10)),
        );
        harness.advance(60);
        let cached = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(
            unavailable(&cached.outcome),
            &limited_until(T0 + 120)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn host_usage_serializes_claude_with_jitter_and_short_circuits_on_429() -> TestResult {
    guard(async {
        let mut harness = UsageHarness::new().await?;
        harness.env("CLAUDE_KEY_1", "tok-1");
        harness.env("CLAUDE_KEY_2", "tok-2");
        harness.env("CLAUDE_KEY_3", "tok-3");
        harness.server.serve(
            Provider::Claude,
            Method::Get,
            "/api/oauth/usage?cedar_ember=1",
            Route::status(429)
                .reply_header("Retry-After", "90")
                .requires_header("authorization", "Bearer tok-1"),
        );
        let accounts = vec![
            crate::support::account(
                "c1",
                Provider::Claude,
                crate::support::env_source("CLAUDE_KEY_1"),
            ),
            crate::support::account(
                "c2",
                Provider::Claude,
                crate::support::env_source("CLAUDE_KEY_2"),
            ),
            crate::support::account(
                "c3",
                Provider::Claude,
                crate::support::env_source("CLAUDE_KEY_3"),
            ),
        ];
        let report = harness.report(&accounts, Refresh::Cached).await?;
        assert_eq!(report.accounts.len(), 3);
        assert!(
            harness.server.mismatches().is_empty(),
            "{:?}",
            harness.server.mismatches()
        );
        assert_eq!(
            unavailable(&report.accounts[0].outcome),
            &limited_until(T0 + 90)
        );
        assert_eq!(
            unavailable(&report.accounts[1].outcome),
            &limited_until(T0 + 90)
        );
        assert_eq!(
            unavailable(&report.accounts[2].outcome),
            &limited_until(T0 + 90)
        );
        Ok(())
    })
    .await
}
