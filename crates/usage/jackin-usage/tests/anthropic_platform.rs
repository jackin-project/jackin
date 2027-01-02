// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use jackin_core::{Clock, CriticalWrite, Secret, SecretBytes, Timestamp};
use jackin_testkit::{
    FakeClock, MemoryVault, ProcessReply, ScriptedProcessRunner, ScriptedProgram,
};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, FailureKind, UsageProvider,
};
use jackin_usage::browser_capture::extract::{
    CapturedResponse, ExtractOutcome, PageSnapshot, extract_anthropic_platform,
};
use jackin_usage::export::{apply_anthropic_credit_links, export_account};
use jackin_usage::onboarding::{LoginError, OwnedLogin, RefreshTrigger};
use jackin_usage::profile_capture::{ensure_private_profile_dir, profile_dir};
use jackin_usage::view::{self, Note, ViewFilter};
use jackin_usage::{AcquisitionMode, LastOutcome, ProviderEndpoints, SkipReason};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_798_000_000;
const DAY: i64 = 86_400;
const ORG_UUID: &str = "12345678-1234-4123-8123-123456789abc";
const OTHER_ORG_UUID: &str = "87654321-4321-4321-8321-cba987654321";

fn make_clock(now: i64) -> Arc<FakeClock> {
    let clock = Arc::new(FakeClock::new());
    let base = clock.now().0;
    if now > base {
        clock.advance(std::time::Duration::from_secs(
            u64::try_from(now - base).unwrap_or_default(),
        ));
    }
    clock
}

fn registry(path: &Path) -> Result<AccountRegistry> {
    Ok(AccountRegistry::with_vault(path, MemoryVault::shared())?)
}

fn stored_snapshot(path: &Path, id: Uuid) -> Result<Value> {
    registry(path)?
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .and_then(|(_, _, snap)| snap)
        .ok_or_else(|| "missing stored snapshot".into())
}

fn batch_stdout(url: &str, text: &str, requests: Value) -> Vec<u8> {
    serde_json::to_vec(&json!([
        {"index": 0, "success": true, "result": {"url": url}},
        {"index": 1, "success": true, "result": {}},
        {"index": 2, "success": true, "result": {"url": url}},
        {"index": 3, "success": true, "result": {"text": text}},
        {"index": 4, "success": true, "result": {"requests": requests}},
        {"index": 5, "success": true, "result": {}}
    ]))
    .unwrap_or_default()
}

fn anthropic_snapshot(org: &str, captured_at: i64, available_minor: i64, parts: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "source": "browser-snapshot",
        "identity": org,
        "captured_at": captured_at,
        "balance": {
            "available_minor": available_minor,
            "currency": "USD",
            "expires_at": parts[0]["expires_at"],
            "label": "API credit balance",
            "credit_parts": parts
        },
        "grants_verified": true,
        "offer_probe": "inconclusive"
    }))
    .unwrap_or_default()
}

async fn spawn_http_server(
    handler: impl Fn(String, String) -> (u16, Vec<(String, String)>, String) + Send + Sync + 'static,
) -> Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handler = Arc::new(handler);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 8192];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default();
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_owned();
                let headers_part = req.as_ref().to_owned();
                let (status, headers, body) = handler(path, headers_part);
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let mut response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (name, value) in headers {
                    response.push_str(&format!("{name}: {value}\r\n"));
                }
                response.push_str("\r\n");
                response.push_str(&body);
                let _ignored = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    Ok((format!("http://{addr}"), handle))
}

#[test]
fn anthropic_platform_canonicalizes_identities_and_rejects_invalid_ones() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let mut db = registry(&path)?;
    let id = db.add_browser_snapshot_account(
        UsageProvider::AnthropicPlatform,
        None,
        "Console",
        &ORG_UUID.to_ascii_uppercase(),
    )?;
    assert_eq!(
        db.identities()?.get(&id).map(String::as_str),
        Some(ORG_UUID)
    );
    assert!(matches!(
        db.add_browser_snapshot_account(UsageProvider::AnthropicPlatform, None, "Dup", ORG_UUID,),
        Err(ConnectionError::Duplicate)
    ));
    let org_id = db.add_browser_snapshot_account(
        UsageProvider::AnthropicPlatform,
        None,
        "Org",
        "org-abc123",
    )?;
    assert_eq!(
        db.identities()?.get(&org_id).map(String::as_str),
        Some("org-abc123")
    );
    for invalid in ["", "  ", "user@example.com", "org-..", "org-", "plain"] {
        assert!(
            matches!(
                db.add_browser_snapshot_account(
                    UsageProvider::AnthropicPlatform,
                    None,
                    "Bad",
                    invalid,
                ),
                Err(ConnectionError::Invalid)
            ),
            "{invalid:?}"
        );
    }
    let write = CriticalWrite::begin();
    let secret = SecretBytes::new(b"x".to_vec());
    for bad_kind in [
        CandidateIdentity::OAuth(Some(ORG_UUID.to_owned())),
        CandidateIdentity::api_key(&Secret::new("sk-test".to_owned())),
    ] {
        assert!(matches!(
            db.add(
                &write,
                UsageProvider::AnthropicPlatform,
                None,
                "BadKind",
                &bad_kind,
                &secret
            ),
            Err(ConnectionError::CredentialKind)
        ));
    }
    assert!(UsageProvider::AnthropicPlatform.is_balance_only_provider());
    assert_eq!(
        UsageProvider::AnthropicPlatform.default_acquisition(),
        AcquisitionMode::BrowserCapture
    );
    assert_eq!(
        UsageProvider::AnthropicPlatform.display_name(),
        "Anthropic API"
    );
    Ok(())
}

#[test]
fn anthropic_platform_links_matching_primary_org_without_double_counting_balances() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let mut db = registry(&path)?;
    let write = CriticalWrite::begin();
    let secret = SecretBytes::new(b"claude-token".to_vec());
    let claude_id = db.add_with_snapshot(
        &write,
        UsageProvider::Claude,
        None,
        "Claude Max",
        &CandidateIdentity::OAuth(Some(format!(
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa/{ORG_UUID}"
        ))),
        &secret,
        (
            NOW,
            &json!({
                "plan": "Max",
                "prepaidPrimary": ORG_UUID,
                "resources": {
                    "session": {"kind": "consumption", "unit": "percent", "used": 10.0, "limit": 100.0},
                    "prepaidCredits": {
                        "kind": "balance",
                        "label": "Prepaid credits",
                        "unit": "usd",
                        "exponent": 2,
                        "available": 20000.0,
                        "expires_at": NOW + 10 * DAY,
                        "credit_wallet": ORG_UUID
                    }
                }
            }),
        ),
    )?;
    let other_claude_id = db.add_with_snapshot(
        &write,
        UsageProvider::Claude,
        None,
        "Claude Other",
        &CandidateIdentity::OAuth(Some(format!(
            "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb/{OTHER_ORG_UUID}"
        ))),
        &secret,
        (
            NOW,
            &json!({
                "plan": "Max",
                "resources": {
                    "session": {"kind": "consumption", "unit": "percent", "used": 20.0, "limit": 100.0}
                }
            }),
        ),
    )?;
    let platform_id = db.add_browser_snapshot_account(
        UsageProvider::AnthropicPlatform,
        None,
        "Anthropic Console",
        ORG_UUID,
    )?;
    let (_, platform_snap) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::AnthropicPlatform,
        ORG_UUID,
        &anthropic_snapshot(
            ORG_UUID,
            NOW,
            20000,
            json!([{"available": 20000.0, "expires_at": NOW + 10 * DAY}]),
        ),
        NOW,
        None,
        None,
    )?;
    db.put_snapshot(platform_id, db.version(platform_id)?, NOW, &platform_snap)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let balance_rows = view::balance_rows(&view);
    assert_eq!(balance_rows.len(), 1);
    assert_eq!(balance_rows[0].account_id, platform_id);

    let (_, claude_quota) = view.account(claude_id).ok_or("missing claude")?;
    assert!(claude_quota.notes.iter().any(|note| matches!(
        note,
        Note::SubscriptionCredit {
            linked: true,
            remaining_usd: Some(rem),
            ..
        } if (*rem - 200.0).abs() < 1e-6
    )));
    let (_, other_quota) = view
        .account(other_claude_id)
        .ok_or("missing other claude")?;
    assert!(other_quota.notes.iter().any(|note| matches!(
        note,
        Note::SubscriptionCredit {
            linked: false,
            remaining_usd: None,
            ..
        }
    )));

    let bundle = db.snapshot_bundle()?;
    let mut exported: Vec<_> = bundle
        .entries
        .iter()
        .map(|((account, fetched, payload), _)| {
            export_account(account, *fetched, payload.as_ref(), LastOutcome::Ok, NOW)
        })
        .collect();
    let raw_snaps = bundle
        .entries
        .iter()
        .filter_map(|((account, fetched, payload), _)| {
            payload.as_ref().map(|v| (account.id, (*fetched, v)))
        })
        .collect();
    apply_anthropic_credit_links(&mut exported, &bundle.identities, &raw_snaps, NOW);
    let claude_export = exported
        .iter()
        .find(|entry| entry.account.id == claude_id)
        .ok_or("missing claude export")?;
    assert_eq!(
        claude_export
            .usage
            .as_ref()
            .and_then(|u| u["subscription_api_credit"]["linked"].as_bool()),
        Some(true)
    );
    assert_eq!(
        claude_export
            .usage
            .as_ref()
            .and_then(|u| u["subscription_api_credit"]["remaining_usd"].as_f64()),
        Some(200.0)
    );
    let other_export = exported
        .iter()
        .find(|entry| entry.account.id == other_claude_id)
        .ok_or("missing other export")?;
    assert!(
        other_export
            .usage
            .as_ref()
            .and_then(|u| u["subscription_api_credit"]["linked"].as_bool())
            .is_none()
    );
    Ok(())
}

#[test]
fn extract_anthropic_handles_json_dom_timezone_auth_mismatch_and_parse_errors() -> Result<()> {
    let page = PageSnapshot {
        url: "https://platform.claude.com/settings/billing".to_owned(),
        text: Some(
            "Credit balance\n$0.00\n$200.00 promotional credit available\nPromotional credits\n$200.00\nJan 2, 2027 at 7:48 AM GMT+7\n$0.00\nExpired\nDec 1, 2026 at 7:48 AM GMT+7"
                .to_owned(),
        ),
    };
    let ExtractOutcome::Ready(bytes) = extract_anthropic_platform(ORG_UUID, &page, &[], NOW) else {
        return Err("expected Ready from DOM text".into());
    };
    let payload: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(payload["identity"], ORG_UUID);
    assert_eq!(payload["balance"]["available_minor"], 20000.0);
    assert_eq!(payload["balance"]["expires_at"], 1_798_850_880);
    assert_eq!(payload["grants_verified"], true);
    assert_eq!(
        payload["balance"]["credit_parts"].as_array().map(Vec::len),
        Some(1)
    );

    let json_resp = CapturedResponse {
        url: format!("https://platform.claude.com/api/organizations/{ORG_UUID}/prepaid/credits"),
        status: 200,
        request_method: "GET".to_owned(),
        request_org_header: None,
        request_billing_account_id: None,
        body: json!({
            "amount": 15000,
            "currency": "USD",
            "promo_tranches": [
                {"remaining_amount_minor_units": 5000, "expires_at": NOW - DAY},
                {"remaining_amount_minor_units": 15000, "expires_at": NOW + 5 * DAY}
            ]
        })
        .to_string(),
    };
    let ExtractOutcome::Ready(json_bytes) =
        extract_anthropic_platform(ORG_UUID, &page, &[json_resp], NOW)
    else {
        return Err("expected Ready from JSON response".into());
    };
    let json_payload: Value = serde_json::from_slice(&json_bytes)?;
    assert_eq!(json_payload["balance"]["available_minor"], 15000.0);
    assert_eq!(json_payload["balance"]["expires_at"], NOW + 5 * DAY);

    let wrong_org = CapturedResponse {
        url: format!(
            "https://platform.claude.com/api/organizations/{OTHER_ORG_UUID}/prepaid/credits"
        ),
        status: 200,
        request_method: "GET".to_owned(),
        request_org_header: None,
        request_billing_account_id: None,
        body: json!({"amount": 100, "currency": "USD"}).to_string(),
    };
    assert!(matches!(
        extract_anthropic_platform(ORG_UUID, &page, &[wrong_org], NOW),
        ExtractOutcome::IdentityMismatch { .. }
    ));

    for text in [
        "Continue with Google\nContinue with email",
        "Verify you are human",
    ] {
        let auth_page = PageSnapshot {
            url: "https://platform.claude.com/settings/billing".to_owned(),
            text: Some(text.to_owned()),
        };
        assert!(matches!(
            extract_anthropic_platform(ORG_UUID, &auth_page, &[], NOW),
            ExtractOutcome::AuthRequired(_)
        ));
    }

    for (status, expected_auth) in [(401_u16, true), (429_u16, false), (503_u16, false)] {
        let resp = CapturedResponse {
            url: format!(
                "https://platform.claude.com/api/organizations/{ORG_UUID}/prepaid/credits"
            ),
            status,
            request_method: "GET".to_owned(),
            request_org_header: None,
            request_billing_account_id: None,
            body: String::new(),
        };
        let outcome = extract_anthropic_platform(ORG_UUID, &page, &[resp], NOW);
        if expected_auth {
            assert!(matches!(outcome, ExtractOutcome::AuthRequired(_)));
        } else {
            assert!(matches!(
                outcome,
                ExtractOutcome::RequestFailed { status: observed } if observed == status
            ));
        }
    }

    for bad_text in [
        "Credit balance\n-$5.00",
        "Credit balance\n$10.00\nPromotional credits\n€20.00\nJan 2, 2027 at 7:48 AM GMT+7",
        "Credit balance\n$0.00\n$200.00 promotional credit available\nPromotional credits\n$200.00\nExpires not-a-date",
    ] {
        let bad_page = PageSnapshot {
            url: "https://platform.claude.com/settings/billing".to_owned(),
            text: Some(bad_text.to_owned()),
        };
        assert!(
            matches!(
                extract_anthropic_platform(ORG_UUID, &bad_page, &[], NOW),
                ExtractOutcome::ParseError(_)
            ),
            "{bad_text}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn profile_capture_enforces_0700_rejects_symlinks_and_preserves_prior_on_failures()
-> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = make_clock(NOW);
    let runner = Arc::new(ScriptedProcessRunner::new());
    let runner_clone = Arc::clone(&runner);
    let runner_dyn: Arc<dyn jackin_core::ProcessRunner> = runner_clone;
    let service = OwnedLogin::new(
        path.clone(),
        ProviderEndpoints::real(),
        clock,
        MemoryVault::shared(),
    )
    .with_runner(runner_dyn);

    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::AnthropicPlatform,
                None,
                "Console",
                ORG_UUID,
            )
        })
        .await?;
    let dir = ensure_private_profile_dir(&path, id)?;
    assert_eq!(std::fs::metadata(&dir)?.permissions().mode() & 0o777, 0o700);

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--session"],
        ProcessReply::exited(
            0,
            &batch_stdout(
                "https://platform.claude.com/settings/billing",
                "Credit balance\n$0.00\n$200.00 promotional credit available\nPromotional credits\n$200.00\nJan 2, 2027 at 7:48 AM GMT+7",
                json!([]),
            ),
            b"",
        ),
    );
    let cancel = CancellationToken::new();
    service.capture_browser_account(id, None, &cancel).await?;
    assert_eq!(runner.seen().len(), 1);
    let before = stored_snapshot(&path, id)?;
    assert_eq!(
        before["resources"]["platformCredits"]["credit_source"],
        "profile"
    );

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--session"],
        ProcessReply::exited(
            0,
            &batch_stdout(
                "https://platform.claude.com/login",
                "Continue with Google",
                json!([]),
            ),
            b"",
        ),
    );
    let Err(auth_err) = service.capture_browser_account(id, None, &cancel).await else {
        return Err("expected auth required error".into());
    };
    assert!(
        auth_err
            .to_string()
            .contains(&format!("jackin usage login {id}")),
        "{auth_err}"
    );
    let after_auth = stored_snapshot(&path, id)?;
    assert_eq!(after_auth, before);

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--session"],
        ProcessReply::exited(1, b"", b"boom"),
    );
    assert!(
        service
            .capture_browser_account(id, None, &cancel)
            .await
            .is_err()
    );

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--session"],
        ProcessReply::spawn("agent-browser not found"),
    );
    assert!(matches!(
        service.capture_browser_account(id, None, &cancel).await,
        Err(LoginError::Capture(_))
    ));

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--session"],
        ProcessReply::timeout(),
    );
    assert!(matches!(
        service.capture_browser_account(id, None, &cancel).await,
        Err(LoginError::Timeout)
    ));

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--session"],
        ProcessReply::exited(0, b"{malformed", b""),
    );
    assert!(
        service
            .capture_browser_account(id, None, &cancel)
            .await
            .is_err()
    );

    let oversized = vec![b' '; jackin_usage::profile_capture::MAX_CAPTURE_STDOUT_BYTES + 1];
    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--session"],
        ProcessReply::exited(0, &oversized, b""),
    );
    assert!(
        service
            .capture_browser_account(id, None, &cancel)
            .await
            .is_err()
    );

    let after_failures = stored_snapshot(&path, id)?;
    assert_eq!(after_failures, before);

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
    assert!(matches!(
        ensure_private_profile_dir(&path, id),
        Err(ConnectionError::Private)
    ));

    let symlink_id = Uuid::new_v4();
    let target = temp.path().join("outside");
    std::fs::create_dir(&target)?;
    std::os::unix::fs::symlink(&target, profile_dir(&path, symlink_id)?)?;
    assert!(matches!(
        ensure_private_profile_dir(&path, symlink_id),
        Err(ConnectionError::Private)
    ));
    Ok(())
}

async fn spawn_admin_servers(
    mode: Arc<AtomicUsize>,
) -> Result<(
    String,
    String,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
)> {
    let (anthropic_base, server_a) = spawn_http_server(move |path, req| {
        let current = mode.load(Ordering::SeqCst);
        if current == 1 {
            return (401, vec![], json!({"error": "unauthorized"}).to_string());
        }
        if current == 2 {
            return (
                429,
                vec![("Retry-After".to_owned(), "120".to_owned())],
                json!({"error": "rate_limited"}).to_string(),
            );
        }
        if current == 3 {
            return (500, vec![], json!({"error": "server_error"}).to_string());
        }
        assert!(
            req.to_ascii_lowercase()
                .contains("x-api-key: sk-ant-admin-test")
        );
        if path.contains("page=p2") {
            (
                200,
                vec![],
                json!({
                    "data": [{"results": [{"amount": "1000.00", "currency": "USD"}]}],
                    "has_more": false
                })
                .to_string(),
            )
        } else {
            (
                200,
                vec![],
                json!({
                    "data": [{"results": [{"amount": "5000.00", "currency": "USD"}]}],
                    "has_more": true,
                    "next_page": "p2"
                })
                .to_string(),
            )
        }
    })
    .await?;
    let (openai_base, server_o) = spawn_http_server(move |path, req| {
        assert!(
            req.to_ascii_lowercase()
                .contains("authorization: bearer sk-admin-test")
        );
        if path.contains("page=o2") {
            (
                200,
                vec![],
                json!({
                    "data": [{"results": [{"amount": {"value": 12.5, "currency": "usd"}}]}],
                    "has_more": false
                })
                .to_string(),
            )
        } else {
            (
                200,
                vec![],
                json!({
                    "data": [{"results": [{"amount": {"value": 25.0, "currency": "usd"}}]}],
                    "has_more": true,
                    "next_page": "o2"
                })
                .to_string(),
            )
        }
    })
    .await?;
    Ok((anthropic_base, openai_base, server_a, server_o))
}

fn snapshot_of(path: &Path, id: Uuid, msg: &str) -> Result<Value> {
    registry(path)?
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .and_then(|(_, _, snap)| snap)
        .ok_or_else(|| msg.into())
}

async fn assert_admin_errors_and_reset(
    service: &OwnedLogin,
    path: &Path,
    anthropic_id: Uuid,
    account: &jackin_usage::accounts::ConnectedAccount,
    mode: &AtomicUsize,
    t2: i64,
    cancel: &CancellationToken,
) -> Result<()> {
    for (code, expected_kind) in [
        (1_usize, FailureKind::Authentication),
        (3_usize, FailureKind::Service),
        (2_usize, FailureKind::RateLimited),
    ] {
        mode.store(code, Ordering::SeqCst);
        let res = service
            .refresh_browser_accounts(
                std::slice::from_ref(account),
                RefreshTrigger::Manual,
                cancel,
            )
            .await;
        assert!(matches!(res.get(&anthropic_id), Some(Err(_))));
        let db = registry(path)?;
        assert_eq!(
            db.failure(anthropic_id)?.ok_or("missing failure")?.kind,
            expected_kind
        );
        let preserved = snapshot_of(path, anthropic_id, "missing preserved snapshot")?;
        assert_eq!(
            preserved["resources"]["platformCredits"]["available"],
            14000.0
        );
        assert_eq!(
            preserved["resources"]["platformCredits"]["credit_parts"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
    }

    let held = service
        .refresh_browser_accounts(
            std::slice::from_ref(account),
            RefreshTrigger::Manual,
            cancel,
        )
        .await;
    assert!(matches!(
        held.get(&anthropic_id),
        Some(Err(LoginError::Wait(_)))
    ));

    mode.store(0, Ordering::SeqCst);
    service
        .import_browser_snapshot(
            anthropic_id,
            &anthropic_snapshot(
                ORG_UUID,
                NOW,
                30000,
                json!([{"available": 30000.0, "expires_at": t2}]),
            ),
        )
        .await?;
    let reset = snapshot_of(path, anthropic_id, "missing reset snapshot")?;
    assert_eq!(
        reset["resources"]["platformCredits"]["baseline_available_minor"],
        30000.0
    );
    assert_eq!(
        reset["resources"]["platformCredits"]["credit_source"],
        "profile"
    );
    Ok(())
}

async fn seed_admin_accounts(service: &OwnedLogin, t1: i64, t2: i64) -> Result<(Uuid, Uuid, Uuid)> {
    let anthropic_id = service
        .with_registry(|mut db| {
            let id = db.add_browser_snapshot_account(
                UsageProvider::AnthropicPlatform,
                None,
                "Anthropic",
                ORG_UUID,
            )?;
            db.set_admin_key(
                &CriticalWrite::begin(),
                id,
                &Secret::new("sk-ant-admin-test".to_owned()),
            )?;
            Ok(id)
        })
        .await?;
    let openai_id = service
        .with_registry(|mut db| {
            let id = db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                None,
                "OpenAI",
                "org-openai-test",
            )?;
            db.set_admin_key(
                &CriticalWrite::begin(),
                id,
                &Secret::new("sk-admin-test".to_owned()),
            )?;
            Ok(id)
        })
        .await?;
    let no_key_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::AnthropicPlatform,
                None,
                "NoKey",
                "org-nokey",
            )
        })
        .await?;
    service
        .import_browser_snapshot(
            anthropic_id,
            &anthropic_snapshot(
                ORG_UUID,
                NOW - 60,
                20000,
                json!([
                    {"available": 5000.0, "expires_at": t1},
                    {"available": 15000.0, "expires_at": t2}
                ]),
            ),
        )
        .await?;
    service
        .import_browser_snapshot(
            openai_id,
            &anthropic_snapshot(
                "org-openai-test",
                NOW - 60,
                10000,
                json!([{"available": 10000.0, "expires_at": t2}]),
            ),
        )
        .await?;
    Ok((anthropic_id, openai_id, no_key_id))
}

#[tokio::test]
async fn admin_api_drains_fifo_idempotently_with_zero_browser_calls_and_keeps_snapshot_on_errors()
-> Result<()> {
    let mode = Arc::new(AtomicUsize::new(0));
    let (anthropic_base, openai_base, server_a, server_o) =
        spawn_admin_servers(Arc::clone(&mode)).await?;

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = make_clock(NOW);
    let runner = Arc::new(ScriptedProcessRunner::new());
    let endpoints = ProviderEndpoints::real()
        .with_anthropic_billing_base(anthropic_base)
        .with_openai_billing_base(openai_base);
    let clock_clone = Arc::clone(&clock);
    let clock_dyn: Arc<dyn Clock> = clock_clone;
    let runner_clone = Arc::clone(&runner);
    let runner_dyn: Arc<dyn jackin_core::ProcessRunner> = runner_clone;
    let service = OwnedLogin::new(path.clone(), endpoints, clock_dyn, MemoryVault::shared())
        .with_runner(runner_dyn);

    let t1 = NOW + 5 * DAY;
    let t2 = NOW + 20 * DAY;
    let (anthropic_id, openai_id, no_key_id) = seed_admin_accounts(&service, t1, t2).await?;

    let accounts = registry(&path)?.list()?;
    let cancel = CancellationToken::new();
    let results = service
        .refresh_browser_accounts(&accounts, RefreshTrigger::Scheduled, &cancel)
        .await;
    assert_eq!(runner.seen().len(), 0);
    assert!(matches!(results.get(&anthropic_id), Some(Ok(None))));
    assert!(matches!(results.get(&openai_id), Some(Ok(None))));
    assert!(matches!(
        results.get(&no_key_id),
        Some(Ok(Some(SkipReason::BrowserOnDemandOnly)))
    ));

    let after_first = snapshot_of(&path, anthropic_id, "missing anthropic snapshot")?;
    assert_eq!(
        after_first["resources"]["platformCredits"]["available"],
        14000.0
    );
    assert_eq!(
        after_first["resources"]["platformCredits"]["expires_at"],
        t2
    );
    assert_eq!(
        after_first["resources"]["platformCredits"]["credit_source"],
        "profile + admin API"
    );
    assert_eq!(
        after_first["resources"]["platformCredits"]["baseline_available_minor"],
        20000.0
    );

    let after_openai = snapshot_of(&path, openai_id, "missing openai snapshot")?;
    assert_eq!(
        after_openai["resources"]["platformCredits"]["available"],
        6250.0
    );

    let admin_accounts: Vec<_> = accounts
        .iter()
        .filter(|a| a.id == anthropic_id || a.id == openai_id)
        .cloned()
        .collect();
    let second = service
        .refresh_browser_accounts(&admin_accounts, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(second.get(&anthropic_id), Some(Ok(None))));
    let after_second = snapshot_of(&path, anthropic_id, "missing second snapshot")?;
    assert_eq!(
        after_second["resources"]["platformCredits"]["available"],
        14000.0
    );
    assert_eq!(runner.seen().len(), 0);

    let no_key_account = accounts
        .iter()
        .find(|a| a.id == no_key_id)
        .ok_or("missing no_key account")?;
    let _no_key_res = service
        .refresh_browser_accounts(
            std::slice::from_ref(no_key_account),
            RefreshTrigger::Manual,
            &cancel,
        )
        .await;
    assert_eq!(runner.seen().len(), 1);

    let account = accounts
        .iter()
        .find(|a| a.id == anthropic_id)
        .ok_or("missing anthropic account")?;
    assert_admin_errors_and_reset(&service, &path, anthropic_id, account, &mode, t2, &cancel)
        .await?;

    server_a.abort();
    server_o.abort();
    Ok(())
}
