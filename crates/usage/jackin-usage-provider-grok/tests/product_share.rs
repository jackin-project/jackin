// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use jackin_core::Provider;
use jackin_testkit::{Method, Route, UsageServer};
use jackin_usage_provider_core::{Bucket, BucketKind, Credential, Http};
use jackin_usage_provider_grok::fetch;

#[tokio::test]
async fn product_share_accepts_both_grok_build_identifiers()
-> Result<(), Box<dyn std::error::Error>> {
    let server = UsageServer::start().await?;
    let path = "/v1/billing?format=credits";
    let route = |product: &str| {
        Route::json(
            200,
            &format!(
                r#"{{"config":{{"productUsage":[{{"product":"{product}","usagePercent":61.2}}]}}}}"#
            ),
        )
        .requires_header("authorization", "Bearer fixture-token")
        .requires_header("x-xai-token-auth", "xai-grok-cli")
    };
    let http =
        Http::new(Duration::from_secs(5)).with_base(&server.provider_base(Provider::Grok))?;
    let expected = vec![Bucket::named(BucketKind::Other, "Grok Build share").used(Some(61.2))];

    for (product, expected) in [
        ("GrokBuild", expected.clone()),
        ("PRODUCT_GROK_BUILD", expected),
        ("GrokBuildPreview", Vec::new()),
    ] {
        server.replace(Provider::Grok, Method::Get, path, route(product));
        let actual = fetch(&http, Credential::Token("fixture-token"), 0).await?;
        assert_eq!(actual, expected, "identifier {product}");
    }

    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    server.shutdown().await;
    Ok(())
}
