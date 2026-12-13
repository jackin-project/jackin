// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jackin_core::{Clock, Provider, Secret};
use jackin_testkit::{FakeClock, Method, Route, UsageServer};
use jackin_usage::accounts::{CandidateIdentity, ConnectionError, UsageProvider};
use jackin_usage::onboarding::{LoginError, LoginPrompt, OwnedLogin, UsageAuth};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Result, Vault, db};

async fn drive(
    login: &OwnedLogin,
    provider: UsageProvider,
    replace: Option<Uuid>,
    expect_field: bool,
) -> Result<std::result::Result<Uuid, LoginError>> {
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let prompts = async {
        if replace.is_none() {
            let Some(LoginPrompt::Field { reply, .. }) = rx.recv().await else {
                return Err("expected email prompt");
            };
            reply
                .send(Secret::new("user@example.com".into()))
                .map_err(|_| "closed")?;
        }
        if expect_field {
            let Some(LoginPrompt::Field { reply, .. }) = rx.recv().await else {
                return Err("expected client id");
            };
            reply
                .send(Secret::new("registered-client".into()))
                .map_err(|_| "closed")?;
        }
        let Some(LoginPrompt::Device { code, .. }) = rx.recv().await else {
            return Err("expected device code");
        };
        if code.expose() != "USER" {
            return Err("wrong code");
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::time::resume();
        Ok(())
    };
    let (result, ui) = tokio::join!(
        login.connect_with_auth(
            provider,
            Some(UsageAuth::Device),
            Some("cn"),
            replace,
            tx,
            &cancel
        ),
        prompts
    );
    ui?;
    Ok(result)
}

#[tokio::test]
async fn kimi_device_reconnect_checks_identity_and_recovers_lost_vault_registration() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let db = db(&path, &vault)?;
    let s = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let login = OwnedLogin::new(
        path,
        s.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::<Vault>::clone(&vault),
    );
    let p = Provider::Kimi;
    let token = "/api/oauth/token";
    s.serve(p,Method::Post,"/api/oauth/device_authorization",Route::json(200,r#"{"user_code":"USER","verification_uri_complete":"https://auth.kimi.com/approve","device_code":"dev","expires_in":600,"interval":1}"#).requires_text_body("client_id=registered-client"));
    let granted = Route::json(
        200,
        r#"{"access_token":"access","refresh_token":"refresh","expires_in":120}"#,
    );
    s.serve(p, Method::Post, token, granted.clone());
    s.serve(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::json(
            200,
            r#"{"user_id":"one","nickname":"Work","user_level_name":"Pro"}"#,
        ),
    );
    s.serve(
        p,
        Method::Get,
        "/coding/v1/usages",
        Route::json(200, r#"{"usages":{"limit_5h":{"used_ratio":0.5}}}"#),
    );
    let id = drive(&login, UsageProvider::Kimi, None, true).await??;
    let row = db.list()?.pop().ok_or("missing")?;
    assert_eq!(row.label, "Work");
    let snap = db
        .snapshots()?
        .pop()
        .and_then(|(_, _, v)| v)
        .ok_or("no snapshot")?;
    assert_eq!(snap["authMethod"], "device");
    assert_eq!(snap["region"], "cn");
    assert_eq!(snap["plan"], "Pro");
    s.replace(
        p,
        Method::Post,
        token,
        Route::json(
            200,
            r#"{"access_token":"new","refresh_token":"rotated","expires_in":3600}"#,
        )
        .requires_text_body(
            "grant_type=refresh_token&client_id=registered-client&refresh_token=refresh",
        ),
    );
    db.rename(id, "Kimi Code")?;
    s.replace(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::json(
            200,
            r#"{"user_id":"one","nickname":"Kimi Refreshed","user_level_name":"Pro"}"#,
        ),
    );
    clock.advance(Duration::from_secs(30));
    let stale_row = db.list()?.pop().ok_or("missing")?;
    login.refresh(&stale_row, &CancellationToken::new()).await?;
    assert_eq!(db.list()?.pop().ok_or("missing")?.label, "Kimi Refreshed");
    let (before, bytes) = db.credential(id)?;
    let stored: Value = serde_json::from_slice(bytes.expose())?;
    assert_eq!(stored["refresh"], "rotated");
    s.replace(p, Method::Post, token, granted);
    s.replace(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::json(200, r#"{"user_id":"different"}"#),
    );
    assert!(matches!(
        drive(&login, UsageProvider::Kimi, Some(id), false).await?,
        Err(LoginError::Store(ConnectionError::DifferentIdentity))
    ));
    assert_eq!(db.version(id)?, before);
    vault.values.lock().map_err(|_| "vault")?.clear();
    s.replace(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::json(200, r#"{"user_id":"one"}"#),
    );
    assert_eq!(
        drive(&login, UsageProvider::Kimi, Some(id), true).await??,
        id
    );
    s.replace(
        p,
        Method::Post,
        token,
        Route::json(400, r#"{"error":"access_denied"}"#),
    );
    assert!(matches!(
        drive(&login, UsageProvider::Kimi, None, true).await?,
        Err(LoginError::Device(
            jackin_usage::device_login::DeviceLoginError::Poll(
                jackin_usage_provider_core::DevicePollError::Denied
            )
        ))
    ));
    assert_eq!(db.list()?.len(), 1);
    assert!(s.mismatches().is_empty(), "{:?}", s.mismatches());
    Ok(())
}

static CHALLENGE: Mutex<String> = Mutex::new(String::new());
fn form(bytes: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(bytes).into_owned().collect()
}
fn issue_code(bytes: &[u8]) -> Value {
    let fields = form(bytes);
    if fields["scope"] != "openid profile coding_plan"
        || fields["code_challenge_method"] != "S256"
        || fields["client_id"] != "registered-client"
    {
        return json!({});
    }
    if let Ok(mut value) = CHALLENGE.lock() {
        value.clone_from(&fields["code_challenge"]);
    }
    json!({"state":fields["state"],"user_code":"USER","verification_uri":"https://account.minimaxi.com/confirm","expired_in":1893456000000_i64,"interval":1})
}
fn issue_token(bytes: &[u8]) -> Value {
    let f = form(bytes);
    if f["client_id"] != "registered-client" {
        return json!({});
    }
    if f["grant_type"] == "refresh_token" && f["refresh_token"] == "renew" {
        return json!({"status":"success","access_token":"rotated","expired_in":1893456000000_i64});
    }
    if f["user_code"] != "USER"
        || CHALLENGE.lock().is_ok_and(|c| {
            *c != URL_SAFE_NO_PAD.encode(Sha256::digest(f["code_verifier"].as_bytes()))
        })
    {
        return json!({});
    }
    json!({"status":"success","access_token":"sk-api-oauth","refresh_token":"renew","resource_url":"https://api.minimax.cn","expired_in":1000})
}

#[tokio::test]
async fn minimax_device_checks_pkce_and_uses_grant_product_and_renewal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let db = db(&path, &vault)?;
    let s = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let login = OwnedLogin::new(path, s.endpoints(), Arc::<FakeClock>::clone(&clock), vault);
    let p = Provider::Minimax;
    let start = "/oauth2/device/code";
    s.serve(
        p,
        Method::Post,
        start,
        Route::status(200).responding_with(issue_code),
    );
    s.serve(
        p,
        Method::Post,
        "/oauth2/token",
        Route::status(200).responding_with(issue_token),
    );
    let usage = Route::json(
        200,
        r#"{"model_remains":[{"model_name":"M3","current_interval_total_count":30,"current_interval_usage_count":10}],"base_resp":{"status_code":0}}"#,
    );
    s.serve(
        p,
        Method::Get,
        "/v1/token_plan/remains",
        usage
            .clone()
            .requires_header("authorization", "Bearer sk-api-oauth"),
    );
    s.serve(
        p,
        Method::Get,
        "/v1/token_plan/remains",
        usage.requires_header("authorization", "Bearer rotated"),
    );
    let empty_cards = Route::json(
        200,
        r#"{"cards":[],"total":0,"base_resp":{"status_code":0}}"#,
    );
    s.serve(
        p,
        Method::Get,
        "/backend/account/reset_card/list?page=1&size=20",
        empty_cards
            .clone()
            .requires_header("authorization", "Bearer sk-api-oauth"),
    );
    s.serve(
        p,
        Method::Get,
        "/backend/account/reset_card/list?page=1&size=20",
        empty_cards.requires_header("authorization", "Bearer rotated"),
    );
    let id = drive(&login, UsageProvider::MiniMax, None, true).await??;
    clock.advance(Duration::from_secs(30));
    let row = db.list()?.pop().ok_or("missing")?;
    login.refresh(&row, &CancellationToken::new()).await?;
    let (_, bytes) = db.credential(id)?;
    let stored: Value = serde_json::from_slice(bytes.expose())?;
    assert_eq!(stored["access"], "rotated");
    assert_eq!(stored["refresh"], "renew");
    assert!(stored["expires_at_ms"].as_i64() > Some(clock.now().0 * 1000));
    let (tx, mut rx) = mpsc::channel(2);
    let cancel = CancellationToken::new();
    s.replace(
        p,
        Method::Post,
        start,
        Route::json(200, r#"{"state":"wrong"}"#),
    );
    let input = async {
        for answer in ["minimax@example.com", "registered-client"] {
            if let Some(LoginPrompt::Field { reply, .. }) = rx.recv().await {
                let _sent = reply.send(Secret::new(answer.into()));
            }
        }
    };
    let (result, ()) = tokio::join!(
        login.connect_with_auth(
            UsageProvider::MiniMax,
            Some(UsageAuth::Device),
            Some("cn"),
            None,
            tx,
            &cancel
        ),
        input
    );
    assert!(matches!(
        result,
        Err(LoginError::Provider(
            jackin_usage_provider_core::ProviderError::Decode(
                "MiniMax authorization state mismatch"
            )
        ))
    ));
    assert_eq!(db.list()?.len(), 1);
    assert!(s.mismatches().is_empty(), "{:?}", s.mismatches());
    Ok(())
}

fn jwt_with_claims(claims: &Value) -> Result<String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?);
    Ok(format!("{header}.{payload}.sig"))
}

#[tokio::test]
async fn muse_grok_and_openrouter_refresh_persist_discovered_identities() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut reg = db(&path, &vault)?;
    let write = jackin_core::CriticalWrite::begin();
    let s = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let login = OwnedLogin::new(
        path.clone(),
        s.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::<Vault>::clone(&vault),
    );

    let muse_secret = jackin_core::SecretBytes::new(serde_json::to_vec(&(
        "muse-access",
        Some("muse-refresh"),
        Some(9_999_999_999_i64),
        Option::<&str>::None,
    ))?);
    let muse_id = reg.add(
        &write,
        UsageProvider::Muse,
        None,
        "Muse Code Account",
        &CandidateIdentity::OAuth(None),
        &muse_secret,
    )?;
    s.serve(
        Provider::Muse,
        Method::Post,
        "/muse-code/key",
        Route::json(
            200,
            r#"{"is_subs_active":true,"user_email":"muse@example.com","subs_tier_name":"Muse Code Max Usage","subs_usage":{"window":{"used_percent":0},"weekly":{"used_percent":10}}}"#,
        ),
    );

    let grok_jwt = jwt_with_claims(&json!({"sub":"grok-sub-1","email":"grok@example.com"}))?;
    let grok_secret = jackin_core::SecretBytes::new(serde_json::to_vec(&(
        grok_jwt,
        Some("grok-refresh"),
        Some(9_999_999_999_i64),
        Option::<&str>::None,
    ))?);
    let grok_id = reg.add(
        &write,
        UsageProvider::Grok,
        None,
        "Grok Account",
        &CandidateIdentity::OAuth(None),
        &grok_secret,
    )?;
    s.serve(
        Provider::Grok,
        Method::Get,
        "/v1/billing?format=credits",
        Route::json(200, r#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY","start":"2026-01-01T00:00:00Z","end":"2026-01-08T00:00:00Z"}}}"#),
    );

    let or_key = Secret::new("or-secret-123".to_owned());
    let or_secret = jackin_core::SecretBytes::new(serde_json::to_vec(&(
        Option::<&str>::None,
        or_key.expose(),
    ))?);
    let or_id = reg.add(
        &write,
        UsageProvider::OpenRouter,
        None,
        "OpenRouter Account",
        &CandidateIdentity::api_key(&or_key),
        &or_secret,
    )?;
    s.serve(
        Provider::Openrouter,
        Method::Get,
        "/api/v1/key",
        Route::json(
            200,
            r#"{"data":{"label":"OpenRouter Prod Key","is_management_key":false,"usage_daily":0,"usage_weekly":0,"usage_monthly":0,"byok_usage_daily":0}}"#,
        ),
    );

    for row in reg.list()? {
        login.refresh(&row, &CancellationToken::new()).await?;
    }
    let rows: HashMap<Uuid, _> = reg.list()?.into_iter().map(|r| (r.id, r)).collect();
    assert_eq!(
        rows[&muse_id]
            .email
            .as_ref()
            .map(jackin_usage::accounts::Email::as_str),
        Some("muse@example.com")
    );
    assert_eq!(rows[&muse_id].label, "");
    assert_eq!(
        rows[&grok_id]
            .email
            .as_ref()
            .map(jackin_usage::accounts::Email::as_str),
        Some("grok@example.com")
    );
    assert_eq!(rows[&grok_id].label, "");
    assert_eq!(rows[&or_id].label, "OpenRouter Prod Key");

    let conn = rusqlite::Connection::open(&path)?;
    let stored_identity = |id: Uuid| -> Result<Option<String>> {
        Ok(conn.query_row(
            "SELECT identity FROM accounts WHERE id=?1",
            [id.to_string()],
            |r| r.get(0),
        )?)
    };
    assert_eq!(
        stored_identity(muse_id)?.as_deref(),
        Some("muse:muse@example.com")
    );
    assert_eq!(stored_identity(grok_id)?.as_deref(), Some("grok-sub-1"));

    reg.rename(or_id, "Pinned Custom Key")?;
    clock.advance(Duration::from_secs(30));
    let updated_or = reg
        .list()?
        .into_iter()
        .find(|r| r.id == or_id)
        .ok_or("missing openrouter row")?;
    login
        .refresh(&updated_or, &CancellationToken::new())
        .await?;
    let reloaded_or = reg
        .list()?
        .into_iter()
        .find(|r| r.id == or_id)
        .ok_or("missing openrouter row after refresh")?;
    assert_eq!(reloaded_or.label, "Pinned Custom Key");
    Ok(())
}
