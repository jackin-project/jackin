// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jackin_core::{Clock, CriticalWrite, Provider, SecretBytes};
use jackin_testkit::{FakeClock, Method, Route, UsageServer};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, Email, EmailSource, UsageProvider,
};
use jackin_usage::onboarding::OwnedLogin;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Result, Vault, db};

fn jwt(payload: Value) -> String {
    format!(
        "e30.{}.example",
        URL_SAFE_NO_PAD.encode(payload.to_string())
    )
}

fn login_service(
    path: &Path,
    server: &UsageServer,
    clock: &Arc<FakeClock>,
    vault: &Arc<Vault>,
) -> OwnedLogin {
    OwnedLogin::new(
        path.to_path_buf(),
        server.endpoints(),
        Arc::<FakeClock>::clone(clock),
        Arc::<Vault>::clone(vault),
    )
}

fn account_row(
    registry: &AccountRegistry,
    id: Uuid,
) -> Result<jackin_usage::accounts::ConnectedAccount> {
    registry
        .list()?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| format!("missing account {id}").into())
}

async fn verify_claude_and_opencode_emails(
    path: &Path,
    registry: &mut AccountRegistry,
    server: &UsageServer,
    clock: &Arc<FakeClock>,
    vault: &Arc<Vault>,
) -> Result<(Uuid, Uuid, Uuid, Uuid)> {
    let now = clock.now().0;
    let cancel = CancellationToken::new();
    let w = CriticalWrite::begin();
    let token = |access: &str, org: &str| -> Result<SecretBytes> {
        Ok(SecretBytes::new(serde_json::to_vec(&(
            access,
            Option::<String>::None,
            Some(now + 3600),
            org,
        ))?))
    };
    let claude_bad_id = registry.add_with_snapshot(
        &w,
        UsageProvider::Claude,
        None,
        "ClaudeTeam",
        &CandidateIdentity::OAuth(Some("org-bad".into())),
        &token("claude-bad-access", "org-bad")?,
        (now - 600, &json!({"planReadAt": now - 10, "resources": {}})),
    )?;
    let claude_ok_id = registry.add_with_snapshot(
        &w,
        UsageProvider::Claude,
        None,
        "ClaudeNick",
        &CandidateIdentity::OAuth(Some("org-ok".into())),
        &token("claude-ok-access", "org-ok")?,
        (now - 600, &json!({"planReadAt": now - 10, "resources": {}})),
    )?;
    server.serve(
        Provider::Claude,
        Method::Get,
        "/api/oauth/usage",
        Route::json(200, r#"{"five_hour":{"utilization":25}}"#),
    );
    server.serve(
        Provider::Claude,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        Route::status(403),
    );
    server.serve(
        Provider::Claude,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    server.serve(
        Provider::Claude,
        Method::Get,
        "/api/oauth/profile",
        Route::json(200, r#"{"account":{"uuid":"u-bad","email":"not-an-email"},"organization":{"uuid":"org-bad"}}"#)
            .requires_header("authorization", "Bearer claude-bad-access"),
    );
    login_service(path, server, clock, vault)
        .refresh(&account_row(registry, claude_bad_id)?, &cancel)
        .await?;
    server.replace(
        Provider::Claude,
        Method::Get,
        "/api/oauth/profile",
        Route::json(200, r#"{"account":{"uuid":"u-ok","email":"CLAUDE@EXAMPLE.COM"},"organization":{"uuid":"org-ok"}}"#)
            .requires_header("authorization", "Bearer claude-ok-access"),
    );
    login_service(path, server, clock, vault)
        .refresh(&account_row(registry, claude_ok_id)?, &cancel)
        .await?;

    let opencode_bad_id = registry.add_with_snapshot(
        &w,
        UsageProvider::OpenCode,
        None,
        "WorkBad",
        &CandidateIdentity::OAuth(Some("oc-bad".into())),
        &token("oc-bad-access", "org-oc-bad")?,
        (now - 600, &json!({"planReadAt": now - 10, "resources": {}})),
    )?;
    let opencode_ok_id = registry.add_with_snapshot(
        &w,
        UsageProvider::OpenCode,
        None,
        "Work",
        &CandidateIdentity::OAuth(Some("oc-ok".into())),
        &token("oc-ok-access", "work")?,
        (now - 600, &json!({"planReadAt": now - 10, "resources": {}})),
    )?;
    server.serve(
        Provider::Opencode,
        Method::Get,
        "/zen/go/v1/usage",
        Route::json(
            200,
            r#"{"usage":{"rolling":{"percent":10,"resetsAt":"2026-01-01T05:00:00Z"},"weekly":{"percent":20,"resetsAt":"2026-01-08T00:00:00Z"},"monthly":{"percent":30,"resetsAt":"2026-02-01T00:00:00Z"}}}"#,
        )
        .reply_header("Date", "Thu, 1 Jan 2026 00:00:00 GMT"),
    );
    server.serve(
        Provider::Opencode,
        Method::Get,
        "/console/api/go/status",
        Route::json(200, r#"{"product":"go-plus"}"#),
    );
    server.serve(
        Provider::Opencode,
        Method::Get,
        "/console/api/user",
        Route::json(200, r#"{"email":"bad email"}"#).requires_header("x-org-id", "org-oc-bad"),
    );
    login_service(path, server, clock, vault)
        .refresh(&account_row(registry, opencode_bad_id)?, &cancel)
        .await?;
    server.replace(
        Provider::Opencode,
        Method::Get,
        "/console/api/user",
        Route::json(200, r#"{"email":"OPENCODE@EXAMPLE.COM"}"#).requires_header("x-org-id", "work"),
    );
    login_service(path, server, clock, vault)
        .refresh(&account_row(registry, opencode_ok_id)?, &cancel)
        .await?;
    Ok((claude_bad_id, claude_ok_id, opencode_bad_id, opencode_ok_id))
}

async fn verify_chatgpt_and_antigravity_emails(
    path: &Path,
    registry: &mut AccountRegistry,
    server: &UsageServer,
    clock: &Arc<FakeClock>,
    vault: &Arc<Vault>,
) -> Result<(Uuid, Uuid)> {
    let now = clock.now().0;
    let cancel = CancellationToken::new();
    let w = CriticalWrite::begin();
    let codex_id = registry.add(
        &w,
        UsageProvider::ChatGpt,
        None,
        "CodexNick",
        &CandidateIdentity::OAuth(Some("acct-renew".into())),
        &SecretBytes::new(serde_json::to_vec(&(
            "old-codex-access",
            Some("codex-refresh-token"),
            Some(now + 60),
            "acct-renew",
        ))?),
    )?;
    let id_token = jwt(json!({"email": "codex.renew@example.com"}));
    server.serve(
        Provider::Codex,
        Method::Post,
        "/oauth/token",
        Route::json(
            200,
            &json!({
                "access_token": "new-codex-access",
                "refresh_token": "new-codex-refresh",
                "expires_in": 3600,
                "id_token": id_token,
            })
            .to_string(),
        ),
    );
    server.serve(
        Provider::Codex,
        Method::Get,
        "/backend-api/wham/usage",
        Route::json(
            200,
            r#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":10.0}}}"#,
        )
        .requires_header("authorization", "Bearer new-codex-access"),
    );
    server.serve(
        Provider::Codex,
        Method::Get,
        "/backend-api/wham/rate-limit-reset-credits",
        Route::status(404),
    );
    server.serve(
        Provider::Codex,
        Method::Get,
        "/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-03&end_date=2026-01-01&group_by=day&workspace_user=true",
        Route::status(404),
    );
    login_service(path, server, clock, vault)
        .refresh(&account_row(registry, codex_id)?, &cancel)
        .await?;

    let ag_id = registry.add(
        &w,
        UsageProvider::Antigravity,
        None,
        "AgNick",
        &CandidateIdentity::OAuth(Some("subject-no-email".into())),
        &SecretBytes::new(serde_json::to_vec(&json!({
            "product": "antigravity",
            "access": "ag-access-1",
            "refresh": null,
            "expires_at": null,
        }))?),
    )?;
    server.serve(
        Provider::Antigravity,
        Method::Post,
        "/production/v1internal:loadCodeAssist",
        Route::json(
            200,
            r#"{"cloudaicompanionProject":"proj-1","currentTier":{"id":"g1-ultra-tier"}}"#,
        ),
    );
    let summary = r#"{"groups":[{"displayName":"Gemini","buckets":[{"bucketId":"gemini-5h","remainingFraction":0.9,"resetTime":"2027-03-02T14:00:00Z"}]}]}"#;
    server.serve(
        Provider::Antigravity,
        Method::Post,
        "/production/v1internal:retrieveUserQuotaSummary",
        Route::json(200, summary),
    );
    server.serve(
        Provider::Antigravity,
        Method::Post,
        "/daily/v1internal:retrieveUserQuotaSummary",
        Route::json(200, summary),
    );
    server.serve(
        Provider::Antigravity,
        Method::Get,
        "/userinfo?alt=json",
        Route::json(
            200,
            r#"{"id":"subject-no-email","email":"Antigravity.Refresh@example.com"}"#,
        )
        .requires_header("authorization", "Bearer ag-access-1"),
    );
    login_service(path, server, clock, vault)
        .refresh(&account_row(registry, ag_id)?, &cancel)
        .await?;
    Ok((codex_id, ag_id))
}

#[tokio::test]
async fn provider_refresh_backfills_claude_opencode_chatgpt_and_antigravity_emails_and_ignores_malformed()
-> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let clock = Arc::new(FakeClock::new());
    let server = UsageServer::start().await?;

    let (claude_bad_id, claude_ok_id, opencode_bad_id, opencode_ok_id) =
        verify_claude_and_opencode_emails(&path, &mut registry, &server, &clock, &vault).await?;
    let (codex_id, ag_id) =
        verify_chatgpt_and_antigravity_emails(&path, &mut registry, &server, &clock, &vault)
            .await?;

    let after = registry.list()?;
    let by_id = |id| after.iter().find(|r| r.id == id);

    let claude_bad = by_id(claude_bad_id).ok_or("claude_bad after")?;
    assert_eq!(claude_bad.email, None);
    assert_eq!(claude_bad.label, "ClaudeTeam");

    let claude_ok = by_id(claude_ok_id).ok_or("claude_ok after")?;
    assert_eq!(
        claude_ok.email.as_ref().map(Email::as_str),
        Some("claude@example.com")
    );
    assert_eq!(claude_ok.email_source, Some(EmailSource::Provider));
    assert_eq!(claude_ok.label, "ClaudeNick");

    let opencode_bad = by_id(opencode_bad_id).ok_or("opencode_bad after")?;
    assert_eq!(opencode_bad.email, None);
    assert_eq!(opencode_bad.label, "WorkBad");

    let opencode_ok = by_id(opencode_ok_id).ok_or("opencode_ok after")?;
    assert_eq!(
        opencode_ok.email.as_ref().map(Email::as_str),
        Some("opencode@example.com")
    );
    assert_eq!(opencode_ok.email_source, Some(EmailSource::Provider));
    assert_eq!(opencode_ok.label, "Work");

    let codex = by_id(codex_id).ok_or("codex after")?;
    assert_eq!(
        codex.email.as_ref().map(Email::as_str),
        Some("codex.renew@example.com")
    );
    assert_eq!(codex.email_source, Some(EmailSource::Provider));

    let ag = by_id(ag_id).ok_or("antigravity after")?;
    assert_eq!(
        ag.email.as_ref().map(Email::as_str),
        Some("antigravity.refresh@example.com")
    );
    assert_eq!(ag.email_source, Some(EmailSource::Provider));
    assert_eq!(ag.label, "AgNick");
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

fn mirrored_claude_api_call(raw: &[u8]) -> Value {
    let req: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    if req["method"] != "GET" {
        return json!({"status_code": 405, "body": "{}"});
    }
    let auth_index = req["auth_index"].as_str().unwrap_or("");
    let url = req["url"].as_str().unwrap_or("");
    let (status_code, body) = match (url, auth_index) {
        ("https://api.anthropic.com/api/oauth/usage", "1" | "2") => {
            (200, json!({"five_hour": {"utilization": 25}}))
        }
        (
            "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1"
            | "https://api.anthropic.com/api/oauth/organizations",
            "1" | "2",
        ) => (403, json!({})),
        ("https://api.anthropic.com/api/oauth/profile", "1") => (
            200,
            json!({
                "account": {"uuid": "u-1", "email": "Mirrored.Claude@example.com"},
                "organization": {"uuid": "org-1"},
            }),
        ),
        ("https://api.anthropic.com/api/oauth/profile", "2") => (
            200,
            json!({
                "account": {"uuid": "u-2", "email": "not-an-email"},
                "organization": {"uuid": "org-2"},
            }),
        ),
        _ => (404, json!({})),
    };
    json!({"status_code": status_code, "body": body.to_string()})
}

#[tokio::test]
async fn mirrored_claude_hub_refresh_persists_profile_email_and_strips_snapshot_field() -> Result<()>
{
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let registry = db(&path, &vault)?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let cancel = CancellationToken::new();
    let server = UsageServer::start().await?;

    server.serve(
        Provider::Claude,
        Method::Get,
        "/v0/management/auth-files",
        Route::json(
            200,
            r#"{"files":[
                {"id":"mirror-good","provider":"claude","auth_index":"1","account":"WorkMirror"},
                {"id":"mirror-bad","provider":"claude","auth_index":"2","account":"BadMirror"}
            ]}"#,
        )
        .requires_header("authorization", "Bearer hub-token"),
    );
    server.serve(
        Provider::Claude,
        Method::Post,
        "/v0/management/api-call",
        Route::json(200, "")
            .requires_header("authorization", "Bearer hub-token")
            .responding_with(mirrored_claude_api_call),
    );

    let service = login_service(&path, &server, &clock, &vault);
    service
        .connect_hub(
            &format!("{}/management.html", server.provider_base(Provider::Claude)),
            &jackin_core::Secret::new("hub-token".into()),
            None,
            &cancel,
        )
        .await?;

    let rows = registry.list()?;
    let good_id = rows
        .iter()
        .find(|row| row.label == "WorkMirror")
        .ok_or("missing mirror-good")?
        .id;
    let bad_id = rows
        .iter()
        .find(|row| row.label == "BadMirror")
        .ok_or("missing mirror-bad")?
        .id;

    let good_version = registry.version(good_id)?;
    registry.put_snapshot(
        good_id,
        good_version,
        now - 600,
        &json!({"planReadAt": now - 10, "resources": {}}),
    )?;

    service
        .refresh(&account_row(&registry, bad_id)?, &cancel)
        .await?;
    service
        .refresh_if_due(&account_row(&registry, good_id)?, false, &cancel)
        .await?;

    let snapshots = registry.snapshots()?;
    let (bad_account, _, bad_snapshot) = snapshots
        .iter()
        .find(|(row, _, _)| row.id == bad_id)
        .ok_or("missing bad snapshot")?;
    assert_eq!(bad_account.email, None);
    assert_eq!(bad_account.email_source, None);
    let bad_obj = bad_snapshot
        .as_ref()
        .and_then(Value::as_object)
        .ok_or("bad snapshot object")?;
    assert!(bad_obj.contains_key("planReadAt"));
    assert!(!bad_obj.contains_key("accountEmail"));

    let (good_account, _, good_snapshot) = snapshots
        .iter()
        .find(|(row, _, _)| row.id == good_id)
        .ok_or("missing good snapshot")?;
    assert_eq!(
        good_account.email.as_ref().map(Email::as_str),
        Some("mirrored.claude@example.com")
    );
    assert_eq!(good_account.email_source, Some(EmailSource::Provider));
    assert_eq!(good_account.label, "WorkMirror");
    let good_obj = good_snapshot
        .as_ref()
        .and_then(Value::as_object)
        .ok_or("good snapshot object")?;
    assert!(!good_obj.contains_key("accountEmail"));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}
