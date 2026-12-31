// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{AccountRegion, Provider};
use jackin_testkit::{Method, Route};
use jackin_usage::{Refresh, UnavailableReason, UsageAccount, UsageOutcome, WindowKind};
use jackin_usage_provider_boundless::MAX_QUOTA_WINDOWS;
use serde_json::json;

use super::Case;
use crate::support::{
    Left, TestResult, UsageHarness, account, assert_windows, env_source, guard, unavailable, want,
};

const TOKEN: &str = "SECRET_TOKEN_BOUNDLESS";
const QUOTA_PATH: &str = "/v1/quota";
const CREDITS_PATH: &str = "/v1/credits";
const QUOTA: &str = include_str!("../fixtures/boundless/quota.json");
const CREDITS: &str = include_str!("../fixtures/boundless/credits.json");
const CREDITS_FIXED: &str = include_str!("../fixtures/boundless/credits_fixed.json");
const RENEWAL: i64 = 1_801_212_014;

const REFILL: crate::support::Want = want(
    WindowKind::Other,
    "Unlimited refill",
    Some(37.5),
    Left::Percent(62.5),
    Some(RENEWAL),
);

const BALANCE: crate::support::Want = want(
    WindowKind::Credits,
    "Balance",
    None,
    Left::Amount("12.34", "USD"),
    None,
);

fn serve(harness: &UsageHarness, quota: &str, credits: &str) {
    let bearer = format!("Bearer {TOKEN}");
    harness.server.replace(
        Provider::Boundless,
        Method::Get,
        QUOTA_PATH,
        Route::json(200, quota).requires_header("authorization", &bearer),
    );
    harness.server.replace(
        Provider::Boundless,
        Method::Get,
        CREDITS_PATH,
        Route::json(200, credits).requires_header("authorization", &bearer),
    );
}

async fn started(
    quota: &str,
    credits: &str,
) -> Result<(UsageHarness, UsageAccount), Box<dyn std::error::Error>> {
    let mut harness = UsageHarness::new().await?;
    harness.env("BOUNDLESS_TEST_KEY", TOKEN);
    serve(&harness, quota, credits);
    let account = account(
        "boundless",
        Provider::Boundless,
        env_source("BOUNDLESS_TEST_KEY"),
    );
    Ok((harness, account))
}

pub(crate) async fn case() -> Result<Case, Box<dyn std::error::Error>> {
    let (harness, account) = started(QUOTA, CREDITS).await?;
    Ok(Case {
        provider: Provider::Boundless,
        token: TOKEN,
        harness,
        account,
        first: (Method::Get, QUOTA_PATH),
        expected: &[REFILL],
    })
}

async fn outcome(quota: &str, credits: &str) -> Result<UsageOutcome, Box<dyn std::error::Error>> {
    let (harness, account) = started(quota, credits).await?;
    Ok(harness.one(&account, Refresh::Cached).await?.outcome)
}

#[tokio::test]
async fn mega_unlimited_reports_the_refill_percent_and_renewal_time() -> TestResult {
    guard(async {
        assert_windows(&outcome(QUOTA, CREDITS).await?, &[REFILL]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_fixed_plan_with_a_positive_balance_reports_the_balance_too() -> TestResult {
    guard(async {
        assert_windows(&outcome(QUOTA, CREDITS_FIXED).await?, &[REFILL, BALANCE]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refill_percentages_zero_and_one_hundred_are_accepted() -> TestResult {
    guard(async {
        let zero = r#"{"accounts":[{"id":"org_1","label":"Max Unlimited","windows":[{"id":"unlimited","kind":"other","label":"Unlimited refill","usedPercent":0}]}],"version":1}"#;
        assert_windows(
            &outcome(zero, CREDITS).await?,
            &[want(
                WindowKind::Other,
                "Unlimited refill",
                Some(0.0),
                Left::Percent(100.0),
                Some(RENEWAL),
            )],
        );
        let full = r#"{"accounts":[{"id":"org_1","label":"Max Unlimited","windows":[{"id":"unlimited","kind":"other","label":"Unlimited refill","usedPercent":100}]}],"version":1}"#;
        assert_windows(
            &outcome(full, CREDITS).await?,
            &[want(
                WindowKind::Other,
                "Unlimited refill",
                Some(100.0),
                Left::Percent(0.0),
                Some(RENEWAL),
            )],
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn percentages_outside_zero_to_one_hundred_are_rejected() -> TestResult {
    guard(async {
        for used in [
            "-0.1",
            "100.1",
            "100.0000000000000000000001",
            "-0.0000000000000000000001",
        ] {
            let quota = format!(
                r#"{{"accounts":[{{"id":"org_1","label":"Mega Unlimited","windows":[{{"id":"unlimited","kind":"other","label":"Unlimited refill","usedPercent":{used}}}]}}],"version":1}}"#
            );
            let found = outcome(&quota, CREDITS).await?;
            assert!(
                matches!(unavailable(&found), UnavailableReason::Provider(message) if message.contains("invalid Boundless quota percentage")),
                "{used}: {found:?}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn blank_window_labels_use_the_shared_fallback_label() -> TestResult {
    guard(async {
        let quota = r#"{"accounts":[{"id":"org_1","label":"Custom","windows":[{"id":"","kind":"other","label":"","usedPercent":5}]}],"version":1}"#;
        assert_windows(
            &outcome(quota, CREDITS).await?,
            &[want(
                WindowKind::Other,
                "Unlimited refill",
                Some(5.0),
                Left::Percent(95.0),
                Some(RENEWAL),
            )],
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_balance_with_extra_fraction_digits_rounds_to_cents() -> TestResult {
    guard(async {
        for (balance, rounded) in [
            ("12.345", "12.35"),
            ("1.005", "1.01"),
            ("2.675", "2.68"),
            ("10.075", "10.08"),
        ] {
            let credits = format!(
                r#"{{"balance":"{balance}","currency":"usd","key":{{"limit":null,"spent":0}},"object":"credits","total_credits":{balance},"total_spent":0,"plan":null}}"#
            );
            assert_windows(
                &outcome(QUOTA, &credits).await?,
                &[
                    want(
                        WindowKind::Other,
                        "Unlimited refill",
                        Some(37.5),
                        Left::Percent(62.5),
                        None,
                    ),
                    want(
                        WindowKind::Credits,
                        "Balance",
                        None,
                        Left::Amount(rounded, "USD"),
                        None,
                    ),
                ],
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn billing_keys_are_rejected_before_any_request() -> TestResult {
    guard(async {
        let mut harness = UsageHarness::new().await?;
        harness.env("BOUNDLESS_BILLING_KEY", "sk-bill-SECRET_TOKEN_BOUNDLESS");
        let account = account(
            "billing",
            Provider::Boundless,
            env_source("BOUNDLESS_BILLING_KEY"),
        );
        let usage = harness.one(&account, Refresh::Cached).await?;
        assert_eq!(
            unavailable(&usage.outcome),
            &UnavailableReason::Unsupported {
                detail: Some(
                    "Boundless billing keys cannot read usage; use an inference key".to_owned()
                )
            }
        );
        let mismatches = harness.server.mismatches();
        assert!(mismatches.is_empty(), "{mismatches:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn changing_the_region_invalidates_the_cached_windows() -> TestResult {
    guard(async {
        let (harness, account) = started(QUOTA, CREDITS).await?;
        let first = harness.one(&account, Refresh::Cached).await?;
        assert_windows(&first.outcome, &[REFILL]);
        let changed = QUOTA.replace("37.5", "55.0");
        serve(&harness, &changed, CREDITS);
        harness.advance(1);
        let mut us = account.clone();
        us.region = Some(AccountRegion::Us);
        let cached = harness.one(&us, Refresh::Cached).await?;
        assert_windows(&cached.outcome, &[REFILL]);
        let mut eu = account;
        eu.region = Some(AccountRegion::Eu);
        let fresh = harness.one(&eu, Refresh::Cached).await?;
        assert_windows(
            &fresh.outcome,
            &[want(
                WindowKind::Other,
                "Unlimited refill",
                Some(55.0),
                Left::Percent(45.0),
                Some(RENEWAL),
            )],
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn too_many_windows_are_rejected_through_host_usage() -> TestResult {
    guard(async {
        let windows = vec![
            json!({"id":"unlimited","label":"Unlimited refill","usedPercent":10});
            MAX_QUOTA_WINDOWS + 1
        ];
        let quota =
            json!({"accounts":[{"id":"org_fixture","label":"Mega Unlimited","windows":windows}],"version":1})
                .to_string();
        let found = outcome(&quota, CREDITS).await?;
        assert!(
            matches!(
                unavailable(&found),
                UnavailableReason::Provider(message)
                    if message.contains("too many Boundless quota windows")
            ),
            "{found:?}"
        );
        Ok(())
    })
    .await
}
