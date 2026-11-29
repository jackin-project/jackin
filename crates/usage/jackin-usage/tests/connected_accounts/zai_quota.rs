// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use jackin_core::{Provider, Secret};
use jackin_testkit::{FakeClock, Method, Route, UsageServer};
use jackin_usage::accounts::{CandidateIdentity, UsageProvider};
use jackin_usage::connected::KeyConnection;
use jackin_usage::onboarding::OwnedLogin;
use serde_json::json;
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
    ] {
        server.serve(Provider::Zai, Method::Get, route, Route::json(200, body));
    }
    let service = OwnedLogin::new(
        path,
        server.endpoints(),
        Arc::new(FakeClock::new()),
        vault,
    );
    let account = registry
        .list()?
        .into_iter()
        .find(|account| account.id == id)
        .ok_or("missing account")?;
    service
        .refresh(&account, &CancellationToken::new())
        .await?;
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
