// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::time::Duration;

use jackin_core::Provider;
use jackin_testkit::{Method, Route, UsageServer};
use jackin_usage_provider_core::{Bucket, BucketKind, Credential, Http, Money, Remaining};
use jackin_usage_provider_grok::fetch;

const PATH: &str = "/v1/billing?format=credits";

async fn windows(body: &str) -> Result<Vec<Bucket>, Box<dyn Error>> {
    let server = UsageServer::start().await?;
    let http =
        Http::new(Duration::from_secs(4)).with_base(&server.provider_base(Provider::Grok))?;
    server.serve(
        Provider::Grok,
        Method::Get,
        PATH,
        Route::json(200, body)
            .requires_header("authorization", "Bearer fixture")
            .requires_header("x-xai-token-auth", "xai-grok-cli"),
    );
    let buckets = fetch(&http, Credential::Token("fixture"), 0).await?;
    server.shutdown().await;
    Ok(buckets)
}

fn on_demand(buckets: &[Bucket]) -> Option<&Bucket> {
    buckets
        .iter()
        .find(|bucket| bucket.kind == BucketKind::Spend || bucket.label == "On-demand")
}

fn shows_zero_of_fifty(bucket: &Bucket) -> bool {
    let unused = bucket.used_percent == Some(0.0);
    let full = matches!(
        &bucket.remaining,
        Some(Remaining::Amount(money)) if money.text() == "50.00" && money.unit() == "USD"
    );
    unused && full
}

#[tokio::test]
async fn omitted_on_demand_used_produces_no_on_demand_window() -> Result<(), Box<dyn Error>> {
    let omitted =
        windows(r#"{"on_demand_enabled":true,"config":{"onDemandCap":{"val":5000}}}"#).await?;
    assert!(
        on_demand(&omitted).is_none(),
        "missing onDemandUsed produced {omitted:?}"
    );
    assert!(
        omitted.iter().all(|bucket| !shows_zero_of_fifty(bucket)),
        "missing onDemandUsed showed 0 used of $50: {omitted:?}"
    );
    let present = windows(
        r#"{"on_demand_enabled":true,"config":{"onDemandCap":{"val":5000},"onDemandUsed":{"val":300}}}"#,
    )
    .await?;
    let window = on_demand(&present).ok_or("present onDemandUsed produced no on-demand window")?;
    assert_eq!(window.kind, BucketKind::Spend);
    assert_eq!(window.label, "On-demand");
    assert_eq!(window.used_percent, Some(6.0));
    assert_eq!(
        window.remaining,
        Some(Remaining::Amount(Money::cents(4700, "USD")))
    );
    Ok(())
}
