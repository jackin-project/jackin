// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;

use jackin_usage::accounts::UsageProvider;
use jackin_usage::browser_capture::extract::{
    CapturedResponse, ExtractOutcome, PageSnapshot, extract_google_cloud_billing,
    extract_openai_platform,
};
use jackin_usage::snapshot::build_snapshot;
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const NOW: i64 = 1_800_000_000;
const ACCOUNT: &str = "012345-ABCDEF-678901";
const OTHER_ACCOUNT: &str = "654321-FEDCBA-109876";
const GCP_PAGE: &str = "https://console.cloud.google.com/billing/012345-ABCDEF-678901";
const GCP_CREDITS: &str = "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits";
const GCP_POST: &str = "https://cloudbilling.clients6.google.com/v1/CloudBilling/GetCredits";
const GCP_FREETRIAL_GRAPHQL: &str = "https://cloudconsole-pa.clients6.google.com/v3/entityServices/FreetrialEntityService/schemas/FREETRIAL_GRAPHQL:batchGraphql";
const OPENAI_PAGE: &str = "https://platform.openai.com/settings/organization/billing/overview";
const OPENAI_GRANTS: &str = "https://api.openai.com/v1/dashboard/billing/credit_grants";
const OPENAI_OFFER: &str = "https://api.openai.com/v1/dashboard/data_sharing/status";
const ORG: &str = "org-alpha";

fn page(url: &str) -> serde_json::Result<PageSnapshot> {
    serde_json::from_value(json!({"url": url}))
}

fn response(
    url: &str,
    method: &str,
    status: u16,
    org: Option<&str>,
    billing_account: Option<&str>,
    body: Value,
) -> serde_json::Result<CapturedResponse> {
    serde_json::from_value(json!({
        "url": url,
        "status": status,
        "request_method": method,
        "request_org_header": org,
        "request_billing_account_id": billing_account,
        "body": body.to_string(),
    }))
}

fn gcp_body() -> Value {
    json!({
        "remainingAmount": {"currencyCode": "USD", "units": 123, "nanos": 500_000_000},
        "expires_at": NOW + 1_000,
        "trial_active": true,
        "label": "Free Trial credit",
    })
}

fn gcp_response(url: &str, method: &str, body: Value) -> serde_json::Result<CapturedResponse> {
    response(url, method, 200, None, Some(ACCOUNT), body)
}

fn ready(outcome: ExtractOutcome) -> TestResult<Vec<u8>> {
    match outcome {
        ExtractOutcome::Ready(bytes) => Ok(bytes),
        other => Err(format!("expected ready snapshot, got {other:?}").into()),
    }
}

#[test]
fn google_get_and_post_extract_typed_credit_snapshots() -> TestResult {
    let page = page(GCP_PAGE)?;
    for (url, method) in [(GCP_CREDITS, "GET"), (GCP_POST, "POST")] {
        let body = gcp_body();
        let bytes = ready(extract_google_cloud_billing(
            ACCOUNT,
            &page,
            &[gcp_response(url, method, body)?],
            NOW,
        ))?;
        let (_, snapshot) = build_snapshot(
            UsageProvider::GoogleCloudBilling,
            ACCOUNT,
            &bytes,
            NOW,
            None,
            None,
        )?;
        assert_eq!(snapshot["identity"], ACCOUNT);
        assert_eq!(snapshot["resources"]["cloudCredits"]["available"], 12_350.0);
        assert_eq!(
            snapshot["resources"]["cloudCredits"]["expires_at"],
            NOW + 1_000
        );
        assert_eq!(
            snapshot["resources"]["cloudCredits"]["label"],
            "Free Trial credit"
        );
        assert_eq!(snapshot["resources"]["freeTrial"]["state"], "eligible");
    }
    Ok(())
}

#[test]
fn google_freetrial_graphql_extracts_sgd_credits_expiry_and_active_trial() -> TestResult {
    let page = page(GCP_PAGE)?;
    let body = json!({
        "billingAccountIds": [],
        "remainingAmount": {"currencyCode": "SGD", "units": 384, "nanos": 830_000_000},
        "expires_at": 1_801_930_122,
        "trial_active": true,
        "label": "Welcome credit",
    });
    let bytes = ready(extract_google_cloud_billing(
        ACCOUNT,
        &page,
        &[gcp_response(GCP_FREETRIAL_GRAPHQL, "POST", body)?],
        NOW,
    ))?;
    let (_, snapshot) = build_snapshot(
        UsageProvider::GoogleCloudBilling,
        ACCOUNT,
        &bytes,
        NOW,
        None,
        None,
    )?;
    assert_eq!(snapshot["identity"], ACCOUNT);
    assert_eq!(snapshot["resources"]["cloudCredits"]["available"], 38_483.0);
    assert_eq!(snapshot["resources"]["cloudCredits"]["currency"], "SGD");
    assert_eq!(
        snapshot["resources"]["cloudCredits"]["expires_at"],
        1_801_930_122
    );
    assert_eq!(
        snapshot["resources"]["cloudCredits"]["label"],
        "Welcome credit"
    );
    assert_eq!(snapshot["resources"]["freeTrial"]["state"], "eligible");
    assert_eq!(snapshot["grants_verified"], true);

    assert_eq!(
        extract_google_cloud_billing(
            ACCOUNT,
            &page,
            &[gcp_response(GCP_FREETRIAL_GRAPHQL, "GET", gcp_body())?],
            NOW,
        ),
        ExtractOutcome::Pending,
    );
    assert!(matches!(
        extract_google_cloud_billing(
            ACCOUNT,
            &page,
            &[response(
                GCP_FREETRIAL_GRAPHQL,
                "POST",
                200,
                None,
                None,
                gcp_body()
            )?],
            NOW,
        ),
        ExtractOutcome::ParseError(_),
    ));
    Ok(())
}

#[test]
fn google_ignores_transaction_operations_arbitrary_paths_and_unrelated_money() -> TestResult {
    let page = page(GCP_PAGE)?;
    for (url, method, body) in [
        (
            "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/transactions",
            "GET",
            gcp_body(),
        ),
        (
            "https://cloudbilling.clients6.google.com/v1/unrelated/CloudBilling/GetCredits",
            "POST",
            gcp_body(),
        ),
        (
            "https://cloudbilling.clients6.google.com/v1/CloudBilling/ListTransactions",
            "POST",
            gcp_body(),
        ),
        (GCP_CREDITS, "POST", gcp_body()),
        (
            GCP_CREDITS,
            "GET",
            json!({"transactions": [{"amount": {"currencyCode": "USD", "units": 500}}]}),
        ),
        (
            GCP_CREDITS,
            "GET",
            json!({"transactions": [{"remainingAmount": {"currencyCode": "USD", "units": 500}}]}),
        ),
    ] {
        let result =
            extract_google_cloud_billing(ACCOUNT, &page, &[gcp_response(url, method, body)?], NOW);
        assert!(
            !matches!(result, ExtractOutcome::Ready(_)),
            "{method} {url}"
        );
    }
    Ok(())
}

#[test]
fn google_requires_exact_request_path_and_response_identities() -> TestResult {
    let page = page(GCP_PAGE)?;
    for account in [None, Some(OTHER_ACCOUNT), Some("012345-abcdef-678901")] {
        let response = response(GCP_CREDITS, "GET", 200, None, account, gcp_body())?;
        assert!(!matches!(
            extract_google_cloud_billing(ACCOUNT, &page, &[response], NOW),
            ExtractOutcome::Ready(_),
        ));
    }
    let mut conflicting = gcp_body();
    conflicting["billingAccountIds"] = json!([ACCOUNT, OTHER_ACCOUNT]);
    let right = gcp_response(GCP_CREDITS, "GET", gcp_body())?;
    let wrong = gcp_response(GCP_CREDITS, "GET", conflicting)?;
    assert_eq!(
        extract_google_cloud_billing(ACCOUNT, &page, &[right, wrong], NOW),
        ExtractOutcome::IdentityMismatch {
            observed: OTHER_ACCOUNT.into()
        },
    );

    let mismatched_path =
        format!("https://console.cloud.google.com/m/billing/{OTHER_ACCOUNT}/credits");
    let response = gcp_response(&mismatched_path, "GET", gcp_body())?;
    assert_eq!(
        extract_google_cloud_billing(ACCOUNT, &page, &[response], NOW),
        ExtractOutcome::IdentityMismatch {
            observed: OTHER_ACCOUNT.into()
        },
    );
    Ok(())
}

#[test]
fn google_credit_lists_sum_only_explicit_amounts_in_one_currency() -> TestResult {
    let page = page(GCP_PAGE)?;
    let body = json!({
        "billingAccountIds": [ACCOUNT],
        "credits": [
            {"remainingAmount": 5.32, "currencyCode": "CAD", "expires_at": NOW + 300},
            {"remainingAmount": {"currencyCode": "CAD", "units": 1}, "expires_at": NOW + 900},
        ],
    });
    let bytes = ready(extract_google_cloud_billing(
        ACCOUNT,
        &page,
        &[gcp_response(GCP_POST, "POST", body.clone())?],
        NOW,
    ))?;
    let snapshot: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(snapshot["balance"]["available_minor"], 632.0);
    assert_eq!(snapshot["balance"]["currency"], "CAD");
    assert_eq!(snapshot["balance"]["expires_at"], NOW + 300);

    let incorrect_amounts = [
        json!({"remainingAmount": {"currencyCode": "USD", "units": -100}}),
        json!({"remainingAmount": {"currencyCode": "USD", "units": 3, "nanos": 1_000_000_000}}),
        json!({"remainingAmount": 3}),
        json!({"remainingAmount": {"currencyCode": "USD"}, "credits": []}),
        json!({"credits": []}),
    ];
    for invalid in incorrect_amounts {
        assert!(matches!(
            extract_google_cloud_billing(
                ACCOUNT,
                &page,
                &[gcp_response(GCP_POST, "POST", invalid)?],
                NOW,
            ),
            ExtractOutcome::ParseError(_),
        ));
    }
    let mut mixed = body;
    mixed["credits"][0]["currencyCode"] = json!("USD");
    assert!(matches!(
        extract_google_cloud_billing(
            ACCOUNT,
            &page,
            &[gcp_response(GCP_POST, "POST", mixed)?],
            NOW,
        ),
        ExtractOutcome::ParseError(_),
    ));
    Ok(())
}

#[test]
fn openai_extracts_scoped_grants_expiry_and_offer_into_snapshot() -> TestResult {
    let page = page(OPENAI_PAGE)?;
    let grants = response(
        OPENAI_GRANTS,
        "GET",
        200,
        Some(ORG),
        None,
        json!({
            "total_available": 150.25,
            "currency": "USD",
            "grants": [
                {"grant_amount": 500, "used_amount": 500, "expires_at": NOW + 1},
                {"remaining_amount": 150.25, "expires_at": NOW + 900},
            ],
        }),
    )?;
    let offer = response(
        OPENAI_OFFER,
        "GET",
        200,
        Some(ORG),
        None,
        json!({"state": "eligible", "value": 1_000_000, "unit": "tokens"}),
    )?;
    let bytes = ready(extract_openai_platform(
        ORG,
        &page,
        &[grants.clone(), offer],
        NOW,
    ))?;
    let (_, snapshot) =
        build_snapshot(UsageProvider::OpenAiPlatform, ORG, &bytes, NOW, None, None)?;
    assert_eq!(
        snapshot["resources"]["platformCredits"]["available"],
        15_025.0
    );
    assert_eq!(
        snapshot["resources"]["platformCredits"]["expires_at"],
        NOW + 900
    );
    assert_eq!(snapshot["resources"]["dataSharing"]["state"], "eligible");
    assert_eq!(snapshot["resources"]["dataSharing"]["value"], 1_000_000.0);
    assert_eq!(snapshot["resources"]["dataSharing"]["unit"], "tokens");

    for (state, expected) in [
        ("disabled", None),
        ("opted_out", None),
        ("not_enrolled", Some("eligible")),
    ] {
        let offer = response(
            OPENAI_OFFER,
            "GET",
            200,
            Some(ORG),
            None,
            json!({"state": state, "enabled": true, "eligible": true}),
        )?;
        let bytes = ready(extract_openai_platform(
            ORG,
            &page,
            &[grants.clone(), offer],
            NOW,
        ))?;
        let (_, snapshot) =
            build_snapshot(UsageProvider::OpenAiPlatform, ORG, &bytes, NOW, None, None)?;
        assert_eq!(snapshot["offer_probe"], "confirmed");
        assert_eq!(
            snapshot["resources"]["dataSharing"]["state"].as_str(),
            expected,
            "{state}"
        );
    }
    Ok(())
}

fn openai_balance(body: Value) -> TestResult<Value> {
    let page = page(OPENAI_PAGE)?;
    let grants = response(OPENAI_GRANTS, "GET", 200, Some(ORG), None, body)?;
    let bytes = ready(extract_openai_platform(ORG, &page, &[grants], NOW))?;
    let (_, snapshot) =
        build_snapshot(UsageProvider::OpenAiPlatform, ORG, &bytes, NOW, None, None)?;
    Ok(snapshot["resources"]["platformCredits"].clone())
}

#[test]
fn openai_capture_preserves_verified_amounts_by_deadline() -> TestResult {
    let balance = |total_available| {
        openai_balance(json!({
            "total_available": total_available,
            "currency": "USD",
            "grants": [
                {"remaining_amount": 125.25, "expires_at": NOW + 900},
                {"grant_amount": 50, "used_amount": 20, "expires_at": NOW + 400},
                {"remaining_amount": 10, "expires_at": NOW + 400},
                {"remaining_amount": 55, "expires_at": NOW},
                {"remaining_amount": 0, "grant_amount": 10, "used_amount": 0, "expires_at": NOW + 1},
                {"remaining_amount": 50, "currency": "EUR", "expires_at": NOW + 3},
                {"expires_at": NOW + 4},
            ],
        }))
    };

    let partial = balance(200.25)?;
    assert_eq!(partial["available"], 20_025.0);
    assert_eq!(partial["expires_at"], NOW + 400);
    assert_eq!(
        partial["credit_parts"],
        json!([
            {"expires_at": NOW + 400, "available": 4000.0},
            {"expires_at": NOW + 900, "available": 12525.0},
        ])
    );

    let inconsistent = balance(100.0)?;
    assert_eq!(inconsistent["available"], 10_000.0);
    assert_eq!(inconsistent["credit_parts"], json!([]));
    assert_eq!(inconsistent["expires_at"], NOW + 400);
    assert_eq!(inconsistent["amount_at_risk_verified"], false);
    Ok(())
}

#[test]
fn openai_capture_keeps_expired_positive_grants_and_allows_null_currency() -> TestResult {
    let balance = openai_balance(json!({
        "total_available": 100,
        "currency": "USD",
        "grants": [
            {"remaining_amount": 40, "expires_at": NOW - 100, "currency": null},
            {"remaining_amount": 10, "expires_at": NOW - 50, "currency": "EUR"},
            {"remaining_amount": 100, "expires_at": NOW + 900, "currency": null},
        ],
    }))?;
    assert_eq!(balance["available"], 10_000.0);
    assert_eq!(balance["expires_at"], NOW + 900);
    assert_eq!(
        balance["credit_parts"],
        json!([{"expires_at": NOW + 900, "available": 10_000.0}])
    );
    assert_eq!(
        balance["expired_parts"],
        json!([{"expires_at": NOW - 100, "available": 4_000.0}])
    );
    Ok(())
}

#[test]
fn openai_capture_expired_only_grants_have_no_deadline_or_unverified_flag() -> TestResult {
    let balance = openai_balance(json!({
        "total_available": 5.32,
        "currency": "USD",
        "grants": [{"remaining_amount": 5.32, "expires_at": NOW - 300}],
    }))?;
    assert_eq!(balance["available"], 532.0);
    assert!(balance["expires_at"].is_null());
    assert_ne!(balance["amount_at_risk_verified"], json!(false));
    assert_eq!(
        balance["expired_parts"],
        json!([{"available": 532.0, "expires_at": NOW - 300}])
    );
    Ok(())
}

#[test]
fn openai_capture_large_finite_grant_amounts_stay_finite() -> TestResult {
    let page = page(OPENAI_PAGE)?;
    let big = 1e308_f64;
    let grants = response(
        OPENAI_GRANTS,
        "GET",
        200,
        Some(ORG),
        None,
        json!({
            "total_available": 1e306,
            "currency": "USD",
            "grants": [
                {"remaining_amount": big, "expires_at": NOW - 300},
                {"remaining_amount": big, "expires_at": NOW + 900},
            ],
        }),
    )?;
    let bytes = ready(extract_openai_platform(ORG, &page, &[grants], NOW))?;
    let payload: Value = serde_json::from_slice(&bytes)?;
    let parts = payload["balance"]["credit_parts"]
        .as_array()
        .ok_or("missing credit parts")?;
    assert_eq!(parts.len(), 2);
    for part in parts {
        assert!(part["available"].is_number(), "{part}");
        assert!(
            part["available"].as_f64().is_some_and(f64::is_finite),
            "{part}"
        );
    }
    Ok(())
}

#[test]
fn openai_capture_rounds_expired_and_open_grants_separately() -> TestResult {
    let balance = openai_balance(json!({
        "total_available": 0.01,
        "currency": "USD",
        "grants": [
            {"remaining_amount": 0.006, "expires_at": NOW - 300},
            {"remaining_amount": 0.006, "expires_at": NOW + 900},
        ],
    }))?;
    assert_eq!(balance["available"], 1.0);
    assert_eq!(balance["expires_at"], NOW + 900);
    assert_eq!(
        balance["credit_parts"],
        json!([{"available": 1.0, "expires_at": NOW + 900}])
    );
    assert_eq!(
        balance["expired_parts"],
        json!([{"available": 1.0, "expires_at": NOW - 300}])
    );
    assert_ne!(balance["amount_at_risk_verified"], json!(false));
    Ok(())
}

#[test]
fn google_capture_keeps_expired_positive_credits_and_marks_grants_verified() -> TestResult {
    let page = page(GCP_PAGE)?;
    let body = json!({
        "billingAccountIds": [ACCOUNT],
        "credits": [
            {"remainingAmount": 5.32, "currencyCode": "USD", "expires_at": NOW - 300},
            {"remainingAmount": 1, "currencyCode": "USD", "expires_at": NOW + 900},
            {"remainingAmount": 0, "currencyCode": "USD", "expires_at": NOW - 100}
        ],
    });
    let bytes = ready(extract_google_cloud_billing(
        ACCOUNT,
        &page,
        &[gcp_response(GCP_POST, "POST", body)?],
        NOW,
    ))?;
    let (_, snapshot) = build_snapshot(
        UsageProvider::GoogleCloudBilling,
        ACCOUNT,
        &bytes,
        NOW,
        None,
        None,
    )?;
    assert_eq!(snapshot["grants_verified"], true);
    let cloud = &snapshot["resources"]["cloudCredits"];
    assert_eq!(cloud["available"], 632.0);
    assert_eq!(cloud["expires_at"], NOW + 900);
    assert_eq!(
        cloud["credit_parts"],
        json!([{"available": 100.0, "expires_at": NOW + 900}])
    );
    assert_eq!(
        cloud["expired_parts"],
        json!([{"available": 532.0, "expires_at": NOW - 300}])
    );
    assert_ne!(cloud["amount_at_risk_verified"], json!(false));

    let expired_only = json!({
        "billingAccountIds": [ACCOUNT],
        "credits": [
            {"remainingAmount": 5.32, "currencyCode": "USD", "expires_at": NOW - 300}
        ],
    });
    let bytes = ready(extract_google_cloud_billing(
        ACCOUNT,
        &page,
        &[gcp_response(GCP_POST, "POST", expired_only)?],
        NOW,
    ))?;
    let (_, snapshot) = build_snapshot(
        UsageProvider::GoogleCloudBilling,
        ACCOUNT,
        &bytes,
        NOW,
        None,
        None,
    )?;
    assert_eq!(snapshot["grants_verified"], true);
    let cloud = &snapshot["resources"]["cloudCredits"];
    assert_eq!(cloud["available"], 532.0);
    assert_eq!(cloud["credit_parts"], json!([]));
    assert_eq!(
        cloud["expired_parts"],
        json!([{"available": 532.0, "expires_at": NOW - 300}])
    );
    assert_ne!(cloud["amount_at_risk_verified"], json!(false));
    Ok(())
}

#[test]
fn openai_capture_reconciles_fractional_cents_across_deadlines() -> TestResult {
    let balance = openai_balance(json!({
        "total_available": 199.992,
        "grants": [
            {"grant_amount": 100, "used_amount": 0.004, "expires_at": NOW + 400},
            {"grant_amount": 100, "used_amount": 0.004, "expires_at": NOW + 900},
        ],
    }))?;
    assert_eq!(balance["expires_at"], NOW + 400);
    let parts = balance["credit_parts"]
        .as_array()
        .ok_or("missing credit parts")?;
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["expires_at"], NOW + 400);
    assert_eq!(parts[1]["expires_at"], NOW + 900);
    let total: f64 = parts
        .iter()
        .filter_map(|part| part["available"].as_f64())
        .sum();
    assert_eq!(balance["available"], 19999.0);
    assert!((total - 19999.0).abs() < f64::EPSILON);
    Ok(())
}

#[test]
fn openai_capture_distinguishes_missing_grants_from_an_unverified_deadline() -> TestResult {
    let missing = openai_balance(json!({"total_available": 199}))?;
    assert!(missing.get("credit_parts").is_none());
    let grant = openai_balance(json!({
        "total_available": 199,
        "grants": [{"grant_amount": 200, "expires_at": NOW + 400}],
    }))?;
    assert_eq!(grant["expires_at"], NOW + 400);
    assert_eq!(grant["amount_at_risk_verified"], false);
    Ok(())
}

#[test]
fn openai_requires_active_organization_evidence_to_match_the_request() -> TestResult {
    let page = page(OPENAI_PAGE)?;
    let grants = |active_org| {
        response(
            OPENAI_GRANTS,
            "GET",
            200,
            Some("org-A"),
            None,
            json!({"active_org_id": active_org, "total_available": 1}),
        )
    };
    let offer = |active_org| {
        response(
            OPENAI_OFFER,
            "GET",
            200,
            Some("org-A"),
            None,
            json!({"active_org_id": active_org, "state": "eligible"}),
        )
    };
    assert_eq!(
        extract_openai_platform("org-A", &page, &[grants("org-B")?], NOW),
        ExtractOutcome::IdentityMismatch {
            observed: "org-B".into()
        },
    );
    for (active_org, probe) in [("org-A", "confirmed"), ("org-B", "inconclusive")] {
        let snapshot: Value = serde_json::from_slice(&ready(extract_openai_platform(
            "org-A",
            &page,
            &[grants("org-A")?, offer(active_org)?],
            NOW,
        ))?)?;
        assert_eq!(snapshot["identity"], "org-A");
        assert_eq!(snapshot["offer_probe"], probe);
    }
    Ok(())
}

#[test]
fn openai_distinguishes_signed_out_wrong_organization_and_invalid_credit_balance() -> TestResult {
    let billing_page = page(OPENAI_PAGE)?;
    let signed_out = page("https://auth.openai.com/log-in")?;
    assert!(matches!(
        extract_openai_platform(ORG, &signed_out, &[], NOW),
        ExtractOutcome::AuthRequired(_),
    ));

    let wrong_org = response(
        OPENAI_GRANTS,
        "GET",
        200,
        Some("org-other"),
        None,
        json!({"total_available": 1}),
    )?;
    assert_eq!(
        extract_openai_platform(ORG, &billing_page, &[wrong_org], NOW),
        ExtractOutcome::IdentityMismatch {
            observed: "org-other".into()
        },
    );

    let invalid = response(
        OPENAI_GRANTS,
        "GET",
        200,
        Some(ORG),
        None,
        json!({"total_available": -1}),
    )?;
    assert!(matches!(
        extract_openai_platform(ORG, &billing_page, &[invalid], NOW),
        ExtractOutcome::ParseError(_),
    ));
    assert_eq!(
        extract_openai_platform(ORG, &billing_page, &[], NOW),
        ExtractOutcome::Pending,
    );
    Ok(())
}
