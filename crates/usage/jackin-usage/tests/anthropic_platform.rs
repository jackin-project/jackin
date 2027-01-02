// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use jackin_core::{Clock, CriticalWrite, Secret, SecretBytes, Timestamp};
use jackin_testkit::{
    FakeClock, MemoryVault, ProcessReply, ScriptedProcessRunner, ScriptedProgram, SeenCall,
    SeenStdin,
};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, FailureKind, UsageProvider,
};
use jackin_usage::browser_capture::extract::{
    CapturedResponse, ExtractOutcome, PageSnapshot, extract_anthropic_platform,
};
use jackin_usage::export::{apply_anthropic_credit_links, export_account};
use jackin_usage::onboarding::{LoginError, OwnedLogin, RefreshPath, RefreshTrigger};
use jackin_usage::profile_capture::{ensure_private_profile_dir, profile_dir, profile_ready};
use jackin_usage::view::{self, Note, ViewFilter};
use jackin_usage::{AcquisitionMode, LastOutcome, ProviderEndpoints, SkipReason};
use jackin_usage_provider_core::ProviderError;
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

#[derive(Clone)]
struct FakePage {
    url: String,
    text: String,
    requests: Vec<Value>,
    profile_ignored: bool,
}

impl FakePage {
    fn new(url: &str, text: &str) -> Self {
        Self {
            url: url.to_owned(),
            text: text.to_owned(),
            requests: Vec::new(),
            profile_ignored: false,
        }
    }

    fn step(&self, command: &[Value]) -> std::result::Result<Value, &'static str> {
        let word = |index: usize| command.get(index).and_then(Value::as_str);
        Ok(match (word(0), word(1)) {
            (Some("open"), _) if self.profile_ignored => json!({"lifecycle": {"settings": {
                "changes": [{"option": "profile", "effect": "ignored"}]
            }}}),
            (Some("get"), Some("url")) => json!({"url": self.url}),
            (Some("get"), Some("text")) => json!({"text": self.text}),
            (Some("network"), Some("requests")) => {
                let listed: Vec<Value> = self
                    .requests
                    .iter()
                    .cloned()
                    .map(|mut request| {
                        if let Some(fields) = request.as_object_mut() {
                            fields.remove("responseBody");
                            fields.remove("postData");
                        }
                        request
                    })
                    .collect();
                json!({"requests": listed})
            }
            (Some("network"), Some("request")) => self
                .requests
                .iter()
                .find(|request| request["requestId"].as_str() == word(2))
                .cloned()
                .ok_or("Request not found")?,
            _ => json!({}),
        })
    }
}

const ANTHROPIC_BILLING: &str = "https://platform.claude.com/settings/billing";

fn org_request(org: &str, status: u16) -> Value {
    json!({
        "requestId": format!("org-{status}-{org}"), "method": "GET", "status": status,
        "url": format!("https://platform.claude.com/api/organizations/{org}/members?limit=1")
    })
}

fn org_response(org: &str, status: u16) -> CapturedResponse {
    CapturedResponse {
        url: format!("https://platform.claude.com/api/organizations/{org}/members"),
        status,
        request_method: "GET".to_owned(),
        request_org_header: None,
        request_billing_account_id: None,
        body: String::new(),
    }
}

fn anthropic_page(text: &str) -> FakePage {
    let mut page = FakePage::new(ANTHROPIC_BILLING, text);
    page.requests = vec![org_request(ORG_UUID, 200)];
    page
}

fn install_browser(runner: &ScriptedProcessRunner, page: FakePage) {
    runner.expect_fn(ScriptedProgram::AgentBrowser, &["--config"], move |call| {
        let SeenStdin::Bytes(stdin) = &call.stdin else {
            return ProcessReply::exited(0, b"", b"");
        };
        let commands: Vec<Vec<Value>> = serde_json::from_slice(stdin).unwrap_or_default();
        let mut code = 0;
        let rows: Vec<Value> = commands
            .iter()
            .enumerate()
            .map(|(index, command)| match page.step(command) {
                Ok(result) => json!({"index": index, "success": true, "result": result}),
                Err(error) => {
                    code = 1;
                    json!({"index": index, "success": false, "error": error})
                }
            })
            .collect();
        ProcessReply::exited(code, &serde_json::to_vec(&rows).unwrap_or_default(), b"")
    });
}

fn stdin_text(call: &SeenCall) -> String {
    match &call.stdin {
        SeenStdin::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        _ => String::new(),
    }
}

fn assert_isolated_and_closed(calls: &[SeenCall]) {
    let session = |call: &SeenCall| {
        call.args
            .iter()
            .position(|arg| arg == "--session")
            .and_then(|at| call.args.get(at + 1))
            .cloned()
    };
    for call in calls {
        assert_eq!(call.env_remove_prefixes, ["AGENT_BROWSER_"]);
        assert!(call.args.iter().any(|arg| arg == "--no-auto-connect"));
        assert_eq!(session(call), calls.first().and_then(session));
        if let Some(at) = call.args.iter().position(|arg| arg == "--profile") {
            let id = session(call)
                .and_then(|name| name.strip_prefix("jackin-usage-").map(str::to_owned));
            assert!(
                id.is_some_and(|id| call
                    .args
                    .get(at + 1)
                    .is_some_and(|dir| dir.ends_with(&format!("/profiles/{id}")))),
                "{:?}",
                call.args
            );
        }
    }
    assert_eq!(
        calls
            .last()
            .and_then(|call| call.args.last())
            .map(String::as_str),
        Some("close")
    );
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
                let Ok((status, headers, body)) =
                    tokio::task::spawn_blocking(move || handler(path, headers_part)).await
                else {
                    return;
                };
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
    let prefixed = db.add_browser_snapshot_account(
        UsageProvider::AnthropicPlatform,
        None,
        "Prefixed",
        &format!("org-{OTHER_ORG_UUID}"),
    )?;
    assert_eq!(
        db.identities()?.get(&prefixed).map(String::as_str),
        Some(OTHER_ORG_UUID)
    );
    assert!(matches!(
        db.add_browser_snapshot_account(
            UsageProvider::AnthropicPlatform,
            None,
            "Bare",
            OTHER_ORG_UUID,
        ),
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

fn seed_linked_accounts(db: &mut AccountRegistry) -> Result<(Uuid, Uuid, Uuid)> {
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
    Ok((claude_id, other_claude_id, platform_id))
}

fn snapshot_maps(
    bundle: &jackin_usage::accounts::SnapshotBundle,
) -> std::collections::BTreeMap<Uuid, (Option<i64>, &Value)> {
    bundle
        .entries
        .iter()
        .filter_map(|((account, fetched, payload), _)| {
            payload
                .as_ref()
                .map(|value| (account.id, (*fetched, value)))
        })
        .collect()
}

fn authorized_link_accounts(
    bundle: &jackin_usage::accounts::SnapshotBundle,
) -> Vec<(Uuid, UsageProvider)> {
    bundle
        .authorized(&ViewFilter::default())
        .map(|(_, ((account, _, _), _))| (account.id, account.provider))
        .collect()
}

#[test]
fn anthropic_platform_links_matching_primary_org_without_double_counting_balances() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let mut db = registry(&path)?;
    let (claude_id, other_claude_id, platform_id) = seed_linked_accounts(&mut db)?;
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
            read_at: Some(Timestamp(NOW)),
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
    let raw_snaps = snapshot_maps(&bundle);
    let link_accounts = authorized_link_accounts(&bundle);
    apply_anthropic_credit_links(
        &mut exported,
        &bundle.identities,
        &raw_snaps,
        &link_accounts,
        NOW,
    );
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
fn claude_provider_filter_keeps_anthropic_credit_links() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let mut db = registry(&path)?;
    let (claude_id, _, _) = seed_linked_accounts(&mut db)?;
    let filter = ViewFilter {
        provider: Some(UsageProvider::Claude),
        ..ViewFilter::default()
    };
    let filtered = view::build(&db, &filter, Timestamp(NOW), 0)?;
    let (_, filtered_claude) = filtered
        .account(claude_id)
        .ok_or("missing filtered claude")?;
    assert!(filtered_claude.notes.iter().any(|note| matches!(
        note,
        Note::SubscriptionCredit {
            linked: true,
            remaining_usd: Some(rem),
            ..
        } if (*rem - 200.0).abs() < 1e-6
    )));
    let bundle = db.snapshot_bundle()?;
    let mut filtered_export: Vec<_> = bundle
        .selected(&filter)
        .map(|(_, ((account, fetched, payload), _))| {
            export_account(account, *fetched, payload.as_ref(), LastOutcome::Ok, NOW)
        })
        .collect();
    apply_anthropic_credit_links(
        &mut filtered_export,
        &bundle.identities,
        &snapshot_maps(&bundle),
        &authorized_link_accounts(&bundle),
        NOW,
    );
    assert_eq!(
        filtered_export[0]
            .usage
            .as_ref()
            .and_then(|u| u["subscription_api_credit"]["linked"].as_bool()),
        Some(true)
    );
    Ok(())
}

#[test]
fn extract_anthropic_dom_needs_an_observed_org_and_dated_grants() -> Result<()> {
    let page = PageSnapshot {
        url: ANTHROPIC_BILLING.to_owned(),
        text: Some("Credit balance\n$10.00".to_owned()),
    };
    let seen = [org_response(ORG_UUID, 200)];
    for (responses, mismatched) in [
        (vec![], false),
        (vec![org_response(ORG_UUID, 403)], false),
        (vec![org_response(OTHER_ORG_UUID, 200)], true),
        (
            vec![
                org_response(ORG_UUID, 200),
                org_response(OTHER_ORG_UUID, 200),
            ],
            true,
        ),
    ] {
        let outcome = extract_anthropic_platform(ORG_UUID, &page, &responses, NOW);
        if mismatched {
            assert!(matches!(outcome, ExtractOutcome::IdentityMismatch { .. }));
        } else {
            assert_eq!(outcome, ExtractOutcome::Pending);
        }
    }
    let undated = PageSnapshot {
        url: ANTHROPIC_BILLING.to_owned(),
        text: Some("Credit balance\n$0.00\nPromotional credits\n$50.00".to_owned()),
    };
    let empty = PageSnapshot {
        url: ANTHROPIC_BILLING.to_owned(),
        text: Some("Credit balance\n$0.00".to_owned()),
    };
    for (zero, verified) in [(&undated, false), (&empty, true)] {
        let ExtractOutcome::Ready(bytes) = extract_anthropic_platform(ORG_UUID, zero, &seen, NOW)
        else {
            return Err("expected Ready for a zero balance".into());
        };
        let payload: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(payload["balance"]["available_minor"], 0.0);
        assert_eq!(payload["grants_verified"], verified);
    }
    let loading = PageSnapshot {
        url: ANTHROPIC_BILLING.to_owned(),
        text: Some("Credit balance\nLoading…".to_owned()),
    };
    assert_eq!(
        extract_anthropic_platform(ORG_UUID, &loading, &seen, NOW),
        ExtractOutcome::Pending
    );
    for text in [
        "Credit balance\nLoading…\nPromotional credits\n$50.00\nJan 2, 2027 at 7:48 AM GMT+7",
        "Credit balance\nLoading…\n$200.00 promotional credit available",
        "Credit balance\n$200.00 promotional credit available",
    ] {
        let partial = PageSnapshot {
            url: ANTHROPIC_BILLING.to_owned(),
            text: Some(text.to_owned()),
        };
        assert_eq!(
            extract_anthropic_platform(ORG_UUID, &partial, &seen, NOW),
            ExtractOutcome::Pending
        );
    }
    Ok(())
}

#[test]
fn extract_anthropic_json_rejects_incomplete_grant_lists_without_a_total() -> Result<()> {
    let page = PageSnapshot {
        url: ANTHROPIC_BILLING.to_owned(),
        text: Some("Credit balance\n$10.00".to_owned()),
    };
    for body in [
        json!({"credits":[{"remaining_minor":1000},{"remaining_minor":null}]}),
        json!({"credits":[{"remaining_minor":null},{"remaining_minor":null}]}),
    ] {
        let response = CapturedResponse {
            url: format!(
                "https://platform.claude.com/api/organizations/{ORG_UUID}/prepaid/credits"
            ),
            status: 200,
            request_method: "GET".to_owned(),
            request_org_header: None,
            request_billing_account_id: None,
            body: body.to_string(),
        };
        assert!(matches!(
            extract_anthropic_platform(ORG_UUID, &page, &[response], NOW),
            ExtractOutcome::ParseError(_)
        ));
    }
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
    let seen = [org_response(ORG_UUID, 200)];
    let ExtractOutcome::Ready(bytes) = extract_anthropic_platform(ORG_UUID, &page, &seen, NOW)
    else {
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

    let accented = PageSnapshot {
        url: "https://platform.claude.com/settings/billing".to_owned(),
        text: Some("Credit balance\ncaf\u{e9} $10.00".to_owned()),
    };
    let ExtractOutcome::Ready(accented_bytes) =
        extract_anthropic_platform(ORG_UUID, &accented, &seen, NOW)
    else {
        return Err("expected Ready from non-ASCII DOM text".into());
    };
    let accented_payload: Value = serde_json::from_slice(&accented_bytes)?;
    assert_eq!(accented_payload["balance"]["available_minor"], 1000.0);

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
                extract_anthropic_platform(ORG_UUID, &bad_page, &seen, NOW),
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

    install_browser(
        &runner,
        anthropic_page(
            "Credit balance\n$0.00\n$200.00 promotional credit available\nPromotional credits\n$200.00\nJan 2, 2027 at 7:48 AM GMT+7",
        ),
    );
    let cancel = CancellationToken::new();
    service.capture_browser_account(id, None, &cancel).await?;
    assert_eq!(runner.seen().len(), 2);
    let before = stored_snapshot(&path, id)?;
    assert_eq!(
        before["resources"]["platformCredits"]["credit_source"],
        "profile"
    );

    install_browser(
        &runner,
        FakePage::new("https://platform.claude.com/login", "Continue with Google"),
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
        &["--config"],
        ProcessReply::exited(1, b"", b"boom"),
    );
    assert!(
        service
            .capture_browser_account(id, None, &cancel)
            .await
            .map(drop)
            .is_err()
    );

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--config"],
        ProcessReply::spawn("agent-browser not found"),
    );
    assert!(matches!(
        service.capture_browser_account(id, None, &cancel).await,
        Err(LoginError::Capture(_))
    ));

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--config"],
        ProcessReply::timeout(),
    );
    assert!(matches!(
        service.capture_browser_account(id, None, &cancel).await,
        Err(LoginError::Timeout)
    ));

    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--config"],
        ProcessReply::exited(0, b"{malformed", b""),
    );
    assert!(
        service
            .capture_browser_account(id, None, &cancel)
            .await
            .map(drop)
            .is_err()
    );

    let oversized = vec![b' '; jackin_usage::profile_capture::MAX_CAPTURE_STDOUT_BYTES + 1];
    runner.expect(
        ScriptedProgram::AgentBrowser,
        &["--config"],
        ProcessReply::exited(0, &oversized, b""),
    );
    assert!(
        service
            .capture_browser_account(id, None, &cancel)
            .await
            .map(drop)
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

fn today() -> String {
    Timestamp(NOW - NOW % DAY).rfc3339()
}

async fn spawn_admin_servers(
    mode: Arc<AtomicUsize>,
    spend: Arc<AtomicUsize>,
) -> Result<(
    String,
    String,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
)> {
    let anthropic_spend = Arc::clone(&spend);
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
        let live = anthropic_spend.load(Ordering::SeqCst) != 0;
        if path.contains("page=p2") {
            (
                200,
                vec![],
                json!({
                    "data": [{"starting_at": today(), "results": [{"amount": if live { "1000.00" } else { "0.00" }, "currency": "USD"}]}],
                    "has_more": false
                })
                .to_string(),
            )
        } else {
            (
                200,
                vec![],
                json!({
                    "data": [{"starting_at": today(), "results": [{"amount": if live { "5000.00" } else { "0.00" }, "currency": "USD"}]}],
                    "has_more": true,
                    "next_page": "p2"
                })
                .to_string(),
            )
        }
    })
    .await?;
    let openai_spend = Arc::clone(&spend);
    let (openai_base, server_o) = spawn_http_server(move |path, req| {
        assert!(
            req.to_ascii_lowercase()
                .contains("authorization: bearer sk-admin-test")
        );
        let live = openai_spend.load(Ordering::SeqCst) != 0;
        if path.contains("page=o2") {
            (
                200,
                vec![],
                json!({
                    "data": [{"start_time": NOW, "results": [{"amount": {"value": if live { 12.5 } else { 0.0 }, "currency": "usd"}}]}],
                    "has_more": false
                })
                .to_string(),
            )
        } else {
            (
                200,
                vec![],
                json!({
                    "data": [{"start_time": NOW, "results": [{"amount": {"value": if live { 25.0 } else { 0.0 }, "currency": "usd"}}]}],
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
    let spend = Arc::new(AtomicUsize::new(0));
    let (anthropic_base, openai_base, server_a, server_o) =
        spawn_admin_servers(Arc::clone(&mode), Arc::clone(&spend)).await?;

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
    spend.store(1, Ordering::SeqCst);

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
        "profile + admin API estimate"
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
    assert_eq!(runner.seen().len(), 2);

    let account = accounts
        .iter()
        .find(|a| a.id == anthropic_id)
        .ok_or("missing anthropic account")?;
    install_browser(
        &runner,
        FakePage::new("https://platform.claude.com/login", "Continue with Google"),
    );
    assert_admin_errors_and_reset(&service, &path, anthropic_id, account, &mode, t2, &cancel)
        .await?;

    server_a.abort();
    server_o.abort();
    Ok(())
}

struct Harness {
    _temp: tempfile::TempDir,
    path: std::path::PathBuf,
    runner: Arc<ScriptedProcessRunner>,
    service: OwnedLogin,
}

fn harness(endpoints: ProviderEndpoints) -> Result<Harness> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let runner = Arc::new(ScriptedProcessRunner::new());
    let runner_clone = Arc::clone(&runner);
    let runner_dyn: Arc<dyn jackin_core::ProcessRunner> = runner_clone;
    let service = OwnedLogin::new(
        path.clone(),
        endpoints,
        make_clock(NOW),
        MemoryVault::shared(),
    )
    .with_runner(runner_dyn);
    Ok(Harness {
        _temp: temp,
        path,
        runner,
        service,
    })
}

async fn add_account(
    service: &OwnedLogin,
    provider: UsageProvider,
    identity: &str,
) -> Result<Uuid> {
    let identity = identity.to_owned();
    Ok(service
        .with_registry(move |mut db| {
            db.add_browser_snapshot_account(provider, None, "Account", &identity)
        })
        .await?)
}

#[tokio::test]
async fn google_profile_capture_reads_request_bodies_and_fails_closed_on_ignored_profile()
-> Result<()> {
    const BILLING: &str = "012345-ABCDEF-678901";
    let test = harness(ProviderEndpoints::real())?;
    let id = add_account(&test.service, UsageProvider::GoogleCloudBilling, BILLING).await?;
    let mut page = FakePage::new(
        &format!("https://console.cloud.google.com/billing/{BILLING}"),
        "Billing",
    );
    page.requests = vec![
        json!({
            "requestId": "1.1", "method": "GET", "status": 200,
            "url": "https://console.cloud.google.com/m/telemetry",
            "responseBody": "{}"
        }),
        json!({
            "requestId": "1.2", "method": "GET", "status": 200,
            "url": format!("https://cloudbilling.clients6.google.com/v1/billingAccounts/{BILLING}/credits?key=abc"),
            "responseBody": format!(")]}}'\n{{\"billingAccountIds\":[\"{BILLING}\"],\"remainingAmount\":12.5,\"currencyCode\":\"USD\"}}")
        }),
    ];
    install_browser(&test.runner, page.clone());
    let cancel = CancellationToken::new();
    test.service
        .login_browser_account(id, async { true }, &cancel)
        .await?;
    let before_capture = test.runner.seen().len();
    let path = test
        .service
        .capture_browser_account(id, None, &cancel)
        .await?;
    assert_eq!(path, RefreshPath::Profile);
    let snapshot = stored_snapshot(&test.path, id)?;
    assert_eq!(snapshot["resources"]["cloudCredits"]["available"], 1250.0);
    let calls = test.runner.seen().split_off(before_capture);
    assert_isolated_and_closed(&calls);
    assert!(calls.iter().any(|call| stdin_text(call).contains("1.2")));
    assert!(!calls.iter().any(|call| stdin_text(call).contains("1.1")));

    page.profile_ignored = true;
    page.requests[1]["responseBody"] = json!("{}");
    install_browser(&test.runner, page);
    let before_ignored = test.runner.seen().len();
    let Err(error) = test
        .service
        .capture_browser_account(id, None, &cancel)
        .await
    else {
        return Err("expected the ignored profile to fail".into());
    };
    assert!(
        error.to_string().contains("ignored the isolated profile"),
        "{error}"
    );
    assert_eq!(stored_snapshot(&test.path, id)?, snapshot);
    assert_isolated_and_closed(&test.runner.seen().split_off(before_ignored));
    Ok(())
}

#[tokio::test]
async fn refused_billing_detail_records_the_failure_and_keeps_the_snapshot() -> Result<()> {
    let test = harness(ProviderEndpoints::real())?;
    let id = add_account(&test.service, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    let billing = "https://platform.claude.com/settings/billing";
    let cancel = CancellationToken::new();
    install_browser(&test.runner, anthropic_page("Credit balance\n$10.00"));
    test.service
        .capture_browser_account(id, None, &cancel)
        .await?;
    let before = stored_snapshot(&test.path, id)?;
    for (status, kind) in [
        (401, FailureKind::Authentication),
        (429, FailureKind::RateLimited),
    ] {
        let mut page = FakePage::new(billing, "Credit balance\n$99.00");
        page.requests = vec![json!({
            "requestId": "2.1", "method": "GET", "status": status,
            "url": format!("https://platform.claude.com/api/organizations/{ORG_UUID}/prepaid/credits")
        })];
        install_browser(&test.runner, page);
        assert!(
            test.service
                .capture_browser_account(id, None, &cancel)
                .await
                .map(drop)
                .is_err()
        );
        let db = registry(&test.path)?;
        assert_eq!(db.failure(id)?.ok_or("missing failure")?.kind, kind);
        assert_eq!(stored_snapshot(&test.path, id)?, before);
    }
    Ok(())
}

#[tokio::test]
async fn only_a_verified_sign_in_switches_an_account_to_the_profile() -> Result<()> {
    let test = harness(ProviderEndpoints::real())?;
    let id = add_account(
        &test.service,
        UsageProvider::OpenAiPlatform,
        "org-openai-test",
    )
    .await?;
    let cancel = CancellationToken::new();
    install_browser(
        &test.runner,
        FakePage::new("https://platform.openai.com/login", "Log in"),
    );
    assert!(matches!(
        test.service
            .login_browser_account(id, async { true }, &cancel)
            .await,
        Err(LoginError::Capture(_))
    ));
    assert_isolated_and_closed(&test.runner.seen());
    assert!(matches!(
        test.service
            .login_browser_account(id, async { false }, &cancel)
            .await,
        Err(LoginError::Cancelled)
    ));
    assert_isolated_and_closed(&test.runner.seen());
    assert!(!profile_ready(&test.path, id));
    let calls = test.runner.seen().len();
    let Err(extension) = test
        .service
        .capture_browser_account(id, None, &cancel)
        .await
    else {
        return Err("expected the unconnected extension path".into());
    };
    assert!(extension.to_string().contains("extension"), "{extension}");
    assert_eq!(test.runner.seen().len(), calls);

    install_browser(
        &test.runner,
        FakePage::new(
            "https://platform.openai.com/settings/organization/billing/overview",
            "Billing",
        ),
    );
    test.service
        .login_browser_account(id, async { true }, &cancel)
        .await?;
    assert!(profile_ready(&test.path, id));
    assert_isolated_and_closed(&test.runner.seen());
    Ok(())
}

#[tokio::test]
async fn spend_drains_a_grant_only_before_it_lapses_and_unused_credit_leaves_the_balance()
-> Result<()> {
    let captured = NOW - 5 * DAY;
    let day = captured - captured % DAY;
    let lapses = day + 2 * DAY;
    let query = format!(
        "starting_at={}&ending_at={}",
        Timestamp(day).rfc3339(),
        Timestamp(NOW - NOW % DAY + DAY).rfc3339()
    )
    .replace(':', "%3A");
    let (base, server) = spawn_http_server(move |path, _| {
        if !path.contains(&query) || !path.contains("limit=31") {
            return (500, vec![], String::new());
        }
        let bucket = |at: i64, cents: &str| {
            json!({"starting_at": Timestamp(at).rfc3339(), "results": [{"amount": cents, "currency": "USD"}]})
        };
        (
            200,
            vec![],
            json!({"data": [bucket(day, "1000"), bucket(day + 3 * DAY, "2000")], "has_more": false})
                .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = add_account(&test.service, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    test.service
        .with_registry(move |mut db| {
            db.set_admin_key(
                &CriticalWrite::begin(),
                id,
                &Secret::new("sk-ant-admin-test".to_owned()),
            )
        })
        .await?;
    test.service
        .import_browser_snapshot(
            id,
            &anthropic_snapshot(
                ORG_UUID,
                captured,
                20000,
                json!([
                    {"available": 5000.0, "expires_at": lapses},
                    {"available": 10000.0, "expires_at": NOW + 20 * DAY}
                ]),
            ),
        )
        .await?;

    let shown = |now: i64| -> Result<String> {
        let db = registry(&test.path)?;
        let view = view::build(&db, &ViewFilter::default(), Timestamp(now), 0)?;
        Ok(view::balance_rows(&view)
            .first()
            .ok_or("missing balance row")?
            .balance
            .clone())
    };
    assert!(shown(captured)?.contains("200"), "{}", shown(captured)?);
    assert!(shown(NOW)?.contains("200"), "{}", shown(NOW)?);

    let account = registry(&test.path)?.list()?;
    let cancel = CancellationToken::new();
    for _ in 0..2 {
        let results = test
            .service
            .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
            .await;
        assert!(matches!(results.get(&id), Some(Ok(None))));
        let snapshot = stored_snapshot(&test.path, id)?;
        let resource = &snapshot["resources"]["platformCredits"];
        assert_eq!(resource["available"], 13000.0);
        assert_eq!(
            resource["expired_parts"],
            json!([{"available": 5000.0, "expires_at": lapses}])
        );
    }
    assert!(shown(NOW)?.contains("130"), "{}", shown(NOW)?);
    let later = NOW + 21 * DAY;
    assert!(shown(later)?.starts_with("50 USD"), "{}", shown(later)?);
    server.abort();
    Ok(())
}

#[test]
fn removing_an_account_deletes_only_its_private_profile() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let mut db = registry(&path)?;
    let add = |db: &mut AccountRegistry, org: &str| {
        db.add_browser_snapshot_account(UsageProvider::AnthropicPlatform, None, org, org)
    };
    let removed = add(&mut db, "org-removed")?;
    let kept = add(&mut db, "org-kept")?;
    let linked = add(&mut db, "org-linked")?;
    let removed_dir = ensure_private_profile_dir(&path, removed)?;
    std::fs::write(removed_dir.join("Cookies"), b"cookie")?;
    let kept_dir = ensure_private_profile_dir(&path, kept)?;
    let outside = temp.path().join("outside");
    std::fs::create_dir(&outside)?;
    std::fs::write(outside.join("keep"), b"keep")?;
    std::os::unix::fs::symlink(&outside, profile_dir(&path, linked)?)?;

    db.remove(removed)?;
    assert!(!removed_dir.exists());
    assert!(kept_dir.exists());
    assert!(matches!(db.remove(linked), Err(ConnectionError::Private)));
    assert!(db.list()?.iter().any(|account| account.id == linked));
    assert!(outside.join("keep").exists());
    Ok(())
}

async fn admin_account(test: &Harness, provider: UsageProvider, identity: &str) -> Result<Uuid> {
    let id = add_account(&test.service, provider, identity).await?;
    let key = match provider {
        UsageProvider::OpenAiPlatform => "sk-admin-test",
        _ => "sk-ant-admin-test",
    };
    test.service
        .with_registry(move |mut db| {
            db.set_admin_key(&CriticalWrite::begin(), id, &Secret::new(key.to_owned()))
        })
        .await?;
    test.service
        .import_browser_snapshot(
            id,
            &anthropic_snapshot(
                identity,
                NOW - 60,
                20000,
                json!([{"available": 20000.0, "expires_at": NOW + 20 * DAY}]),
            ),
        )
        .await?;
    Ok(id)
}

#[tokio::test]
async fn an_incomplete_cost_report_fails_and_keeps_the_snapshot() -> Result<()> {
    let good = json!({"starting_at": today(), "results": [{"amount": "700", "currency": "USD"}]});
    for (provider, identity, report) in [
        (
            UsageProvider::AnthropicPlatform,
            ORG_UUID,
            json!({"data": [good], "has_more": true}),
        ),
        (
            UsageProvider::AnthropicPlatform,
            ORG_UUID,
            json!({"data": [good, {"starting_at": today()}], "has_more": false}),
        ),
        (
            UsageProvider::OpenAiPlatform,
            "org-openai-test",
            json!({"data": [{"start_time": NOW}], "has_more": false}),
        ),
    ] {
        let body = report.to_string();
        let healthy = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let served_healthy = Arc::clone(&healthy);
        let healthy_anthropic = json!({
            "data": [{"starting_at": today(), "results": [{"amount": "0.00", "currency": "USD"}]}],
            "has_more": false
        })
        .to_string();
        let healthy_openai = json!({
            "data": [{"start_time": NOW, "results": [{"amount": {"value": 0.0, "currency": "usd"}}]}],
            "has_more": false
        })
        .to_string();
        let (base, server) = spawn_http_server(move |path, _| {
            match (
                served_healthy.load(Ordering::SeqCst),
                path.contains("cost_report"),
            ) {
                (true, true) => (200, vec![], healthy_anthropic.clone()),
                (true, false) => (200, vec![], healthy_openai.clone()),
                (false, _) => (200, vec![], body.clone()),
            }
        })
        .await?;
        let endpoints = ProviderEndpoints::real()
            .with_anthropic_billing_base(base.clone())
            .with_openai_billing_base(base);
        let test = harness(endpoints)?;
        let id = admin_account(&test, provider, identity).await?;
        healthy.store(false, Ordering::SeqCst);
        let before = stored_snapshot(&test.path, id)?;
        let account = registry(&test.path)?.list()?;
        let results = test
            .service
            .refresh_browser_accounts(&account, RefreshTrigger::Manual, &CancellationToken::new())
            .await;
        assert!(matches!(
            results.get(&id),
            Some(Err(LoginError::Provider(_)))
        ));
        assert_eq!(stored_snapshot(&test.path, id)?, before);
        server.abort();
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_admin_key_falls_back_to_the_profile_only_on_manual_refresh() -> Result<()> {
    let status = Arc::new(AtomicUsize::new(200));
    let served = Arc::clone(&status);
    let (base, server) = spawn_http_server(move |path, _| {
        let status = u16::try_from(served.load(Ordering::SeqCst)).unwrap_or(500);
        if status == 200 {
            let body = if path.contains("cost_report") {
                json!({
                    "data": [{"starting_at": today(), "results": [{"amount": "0.00", "currency": "USD"}]}],
                    "has_more": false
                })
            } else {
                json!({
                    "data": [{"start_time": NOW, "results": [{"amount": {"value": 0.0, "currency": "usd"}}]}],
                    "has_more": false
                })
            };
            return (status, vec![], body.to_string());
        }
        (status, vec![], json!({"error": "refused"}).to_string())
    })
    .await?;
    let endpoints = ProviderEndpoints::real()
        .with_anthropic_billing_base(base.clone())
        .with_openai_billing_base(base);
    let test = harness(endpoints)?;
    let id = admin_account(&test, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    status.store(401, Ordering::SeqCst);
    install_browser(&test.runner, anthropic_page("Credit balance\n$33.00"));
    let cancel = CancellationToken::new();
    let account = registry(&test.path)?.list()?;

    test.service
        .refresh_browser_accounts(&account, RefreshTrigger::Scheduled, &cancel)
        .await;
    assert_eq!(
        registry(&test.path)?
            .failure(id)?
            .ok_or("missing failure")?
            .kind,
        FailureKind::Authentication
    );
    assert!(test.runner.seen().is_empty());

    status.store(500, Ordering::SeqCst);
    test.service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(test.runner.seen().is_empty());

    status.store(401, Ordering::SeqCst);
    let results = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    let snapshot = stored_snapshot(&test.path, id)?;
    assert_eq!(
        snapshot["resources"]["platformCredits"]["available"],
        3300.0
    );
    assert_eq!(
        snapshot["resources"]["platformCredits"]["credit_source"],
        "profile"
    );
    assert!(registry(&test.path)?.failure(id)?.is_none());
    assert_eq!(
        test.service
            .capture_browser_account(id, None, &cancel)
            .await?,
        RefreshPath::AdminApi
    );

    status.store(200, Ordering::SeqCst);
    let openai = admin_account(&test, UsageProvider::OpenAiPlatform, "org-openai-test").await?;
    let openai_snapshot = stored_snapshot(&test.path, openai)?;
    assert_eq!(
        openai_snapshot["resources"]["platformCredits"]["baseline_spend_minor"],
        0.0
    );
    status.store(401, Ordering::SeqCst);
    let calls = test.runner.seen().len();
    let only_openai: Vec<_> = registry(&test.path)?
        .list()?
        .into_iter()
        .filter(|row| row.id == openai)
        .collect();
    let results = test
        .service
        .refresh_browser_accounts(&only_openai, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(
        results.get(&openai),
        Some(Err(LoginError::Provider(ProviderError::Unauthorized)))
    ));
    assert_eq!(
        registry(&test.path)?
            .failure(openai)?
            .ok_or("missing failure")?
            .kind,
        FailureKind::Authentication
    );
    assert_eq!(stored_snapshot(&test.path, openai)?, openai_snapshot);
    assert_eq!(test.runner.seen().len(), calls);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn same_day_pre_capture_spend_does_not_drain_the_browser_baseline() -> Result<()> {
    let spend = Arc::new(AtomicUsize::new(1000));
    let served = Arc::clone(&spend);
    let (base, server) = spawn_http_server(move |_, _| {
        let cents = served.load(Ordering::SeqCst);
        (
            200,
            vec![],
            json!({
                "data": [{"starting_at": today(), "results": [{"amount": format!("{cents}.00"), "currency": "USD"}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    let after_import = stored_snapshot(&test.path, id)?;
    assert_eq!(
        after_import["resources"]["platformCredits"]["available"],
        20000.0
    );
    assert_eq!(
        after_import["resources"]["platformCredits"]["baseline_spend_minor"],
        1000.0
    );
    let account = registry(&test.path)?.list()?;
    let cancel = CancellationToken::new();
    let results = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    let after_refresh = stored_snapshot(&test.path, id)?;
    assert_eq!(
        after_refresh["resources"]["platformCredits"]["available"],
        20000.0
    );
    spend.store(1500, Ordering::SeqCst);
    let later = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(later.get(&id), Some(Ok(None))));
    let drained = stored_snapshot(&test.path, id)?;
    assert_eq!(
        drained["resources"]["platformCredits"]["available"],
        19500.0
    );
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admin_refresh_does_not_overwrite_a_concurrent_baseline_capture() -> Result<()> {
    let seen = Arc::new(AtomicUsize::new(0));
    let entered = Arc::clone(&seen);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let hold = Arc::clone(&gate);
    let (base, server) = spawn_http_server(move |_, _| {
        if entered.fetch_add(1, Ordering::SeqCst) > 0 {
            let (lock, ready) = hold.as_ref();
            let mut released = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*released {
                released = ready
                    .wait(released)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        (
            200,
            vec![],
            json!({
                "data": [{"starting_at": today(), "results": [{"amount": "0.00", "currency": "USD"}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    let account = registry(&test.path)?.list()?;
    let service = test.service.clone();
    let refresh = tokio::spawn(async move {
        service
            .refresh_browser_accounts(&account, RefreshTrigger::Manual, &CancellationToken::new())
            .await
    });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while seen.load(Ordering::SeqCst) < 2 {
        if tokio::time::Instant::now() > deadline {
            return Err("admin refresh did not reach the cost report".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let import_service = test.service.clone();
    let import = tokio::spawn(async move {
        import_service
            .import_browser_snapshot(
                id,
                &anthropic_snapshot(
                    ORG_UUID,
                    NOW,
                    30000,
                    json!([{"available": 30000.0, "expires_at": NOW + 20 * DAY}]),
                ),
            )
            .await
    });
    let path = test.path.clone();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let baseline =
            stored_snapshot(&path, id)?["resources"]["platformCredits"]["baseline_available_minor"]
                .as_f64();
        if baseline == Some(30000.0) {
            break;
        }
        if tokio::time::Instant::now() > deadline {
            return Err("concurrent capture did not store the new baseline".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    {
        let (lock, ready) = gate.as_ref();
        let mut released = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *released = true;
        ready.notify_all();
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), import)
        .await
        .map_err(|_| "concurrent capture import hung")???;
    let refresh_result = tokio::time::timeout(std::time::Duration::from_secs(5), refresh)
        .await
        .map_err(|_| "admin refresh hung")??;
    assert!(matches!(refresh_result.get(&id), Some(Err(_))));
    let snapshot = stored_snapshot(&test.path, id)?;
    assert_eq!(
        snapshot["resources"]["platformCredits"]["baseline_available_minor"],
        30000.0
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn explicit_openai_capture_stays_on_the_extension_path() -> Result<()> {
    let (base, server) = spawn_http_server(move |_, _| {
        (
            200,
            vec![],
            json!({
                "data": [{"start_time": NOW, "results": [{"amount": {"value": 0.0, "currency": "usd"}}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_openai_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::OpenAiPlatform, "org-openai-test").await?;
    let before = stored_snapshot(&test.path, id)?;
    let Err(error) = test
        .service
        .capture_browser_account(id, None, &CancellationToken::new())
        .await
    else {
        return Err("expected explicit capture to require the extension".into());
    };
    assert!(error.to_string().contains("extension"), "{error}");
    assert_eq!(stored_snapshot(&test.path, id)?, before);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn replacing_an_admin_key_clears_the_authentication_hold() -> Result<()> {
    let status = Arc::new(AtomicUsize::new(200));
    let served = Arc::clone(&status);
    let replaced = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let served_replaced = Arc::clone(&replaced);
    let (base, server) = spawn_http_server(move |_, req| {
        if served.load(Ordering::SeqCst) == 401 {
            return (401, vec![], json!({"error": "unauthorized"}).to_string());
        }
        if served_replaced.load(Ordering::SeqCst) {
            assert!(
            req.to_ascii_lowercase()
                .contains("x-api-key: sk-ant-admin-replaced")
        );
        }
        (
            200,
            vec![],
            json!({
                "data": [{"starting_at": today(), "results": [{"amount": "0.00", "currency": "USD"}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    status.store(401, Ordering::SeqCst);
    let account = registry(&test.path)?.list()?;
    let cancel = CancellationToken::new();
    test.service
        .refresh_browser_accounts(&account, RefreshTrigger::Scheduled, &cancel)
        .await;
    assert_eq!(
        registry(&test.path)?
            .failure(id)?
            .ok_or("missing failure")?
            .kind,
        FailureKind::Authentication
    );
    test.service
        .with_registry(move |mut db| {
            db.set_admin_key(
                &CriticalWrite::begin(),
                id,
                &Secret::new("sk-ant-admin-replaced".to_owned()),
            )
        })
        .await?;
    assert!(registry(&test.path)?.failure(id)?.is_none());
    replaced.store(true, Ordering::SeqCst);
    status.store(200, Ordering::SeqCst);
    let results = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Scheduled, &cancel)
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn later_pre_expiry_spend_removes_a_recomputed_expiry_loss() -> Result<()> {
    let captured = NOW - 5 * DAY;
    let day = captured - captured % DAY;
    let lapses = day + 2 * DAY;
    let pre_expiry_day = day + DAY;
    let spend = Arc::new(AtomicUsize::new(0));
    let served = Arc::clone(&spend);
    let (base, server) = spawn_http_server(move |_, _| {
        let cents = served.load(Ordering::SeqCst);
        let bucket = |at: i64, amount: usize| {
            json!({"starting_at": Timestamp(at).rfc3339(), "results": [{"amount": format!("{amount}.00"), "currency": "USD"}]})
        };
        let data = if cents == 0 {
            json!([bucket(day, 0)])
        } else {
            json!([bucket(day, 0), bucket(pre_expiry_day, cents)])
        };
        (
            200,
            vec![],
            json!({"data": data, "has_more": false}).to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = add_account(&test.service, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    test.service
        .with_registry(move |mut db| {
            db.set_admin_key(
                &CriticalWrite::begin(),
                id,
                &Secret::new("sk-ant-admin-test".to_owned()),
            )
        })
        .await?;
    test.service
        .import_browser_snapshot(
            id,
            &anthropic_snapshot(
                ORG_UUID,
                captured,
                15000,
                json!([
                    {"available": 3000.0, "expires_at": captured - DAY},
                    {"available": 5000.0, "expires_at": lapses},
                    {"available": 10000.0, "expires_at": NOW + 20 * DAY}
                ]),
            ),
        )
        .await?;
    let imported = stored_snapshot(&test.path, id)?;
    assert_eq!(
        imported["resources"]["platformCredits"]["expired_parts"],
        json!([{"available": 3000.0, "expires_at": captured - DAY}])
    );
    let account = registry(&test.path)?.list()?;
    let cancel = CancellationToken::new();
    let results = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    let after_expiry = stored_snapshot(&test.path, id)?;
    assert_eq!(
        after_expiry["resources"]["platformCredits"]["expired_parts"],
        json!([
            {"available": 3000.0, "expires_at": captured - DAY},
            {"available": 5000.0, "expires_at": lapses}
        ])
    );
    spend.store(5000, Ordering::SeqCst);
    let results = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    let after_spend = stored_snapshot(&test.path, id)?;
    assert_eq!(
        after_spend["resources"]["platformCredits"]["expired_parts"],
        json!([{"available": 3000.0, "expires_at": captured - DAY}])
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn forced_browser_failure_does_not_hold_scheduled_admin_refresh() -> Result<()> {
    let (base, server) = spawn_http_server(move |_, _| {
        (
            200,
            vec![],
            json!({
                "data": [{"start_time": NOW, "results": [{"amount": {"value": 0.0, "currency": "usd"}}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_openai_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::OpenAiPlatform, "org-openai-test").await?;
    let usage = test.path.parent().ok_or("missing usage directory")?;
    std::fs::write(usage.join("browser-bridge"), b"not-a-directory")?;
    let before = stored_snapshot(&test.path, id)?;
    let Err(error) = test
        .service
        .capture_browser_account(id, None, &CancellationToken::new())
        .await
    else {
        return Err("expected forced browser capture to fail".into());
    };
    assert!(!error.to_string().is_empty(), "{error}");
    assert_eq!(stored_snapshot(&test.path, id)?, before);
    assert!(registry(&test.path)?.failure(id)?.is_none());
    let account = registry(&test.path)?.list()?;
    let results = test
        .service
        .refresh_browser_accounts(
            &account,
            RefreshTrigger::Scheduled,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn forced_profile_capture_failure_does_not_hold_scheduled_admin_refresh() -> Result<()> {
    let (base, server) = spawn_http_server(move |_, _| {
        (
            200,
            vec![],
            json!({
                "data": [{"starting_at": today(), "results": [{"amount": "0.00", "currency": "USD"}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    install_browser(
        &test.runner,
        FakePage::new("https://platform.claude.com/login", "Continue with Google"),
    );
    let before = stored_snapshot(&test.path, id)?;
    let Err(error) = test
        .service
        .capture_browser_account(id, None, &CancellationToken::new())
        .await
    else {
        return Err("expected forced profile capture to fail".into());
    };
    assert!(!error.to_string().is_empty(), "{error}");
    assert_eq!(stored_snapshot(&test.path, id)?, before);
    assert!(registry(&test.path)?.failure(id)?.is_none());
    let account = registry(&test.path)?.list()?;
    let results = test
        .service
        .refresh_browser_accounts(
            &account,
            RefreshTrigger::Scheduled,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn admin_refresh_without_a_capture_time_spend_baseline_requires_a_fresh_capture() -> Result<()>
{
    let spend = Arc::new(AtomicUsize::new(2000));
    let served = Arc::clone(&spend);
    let (base, server) = spawn_http_server(move |_, _| {
        let cents = served.load(Ordering::SeqCst);
        (
            200,
            vec![],
            json!({
                "data": [{"starting_at": today(), "results": [{"amount": format!("{cents}.00"), "currency": "USD"}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = add_account(&test.service, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    let cancel = CancellationToken::new();
    install_browser(&test.runner, anthropic_page("Credit balance\n$100.00"));
    assert_eq!(
        test.service
            .capture_browser_account(id, None, &cancel)
            .await?,
        RefreshPath::Profile
    );
    let captured = stored_snapshot(&test.path, id)?;
    assert_eq!(
        captured["resources"]["platformCredits"]["available"],
        10000.0
    );
    assert_eq!(
        captured["resources"]["platformCredits"]["baseline_available_minor"],
        10000.0
    );
    assert_eq!(
        captured["resources"]["platformCredits"]["baseline_spend_minor"],
        Value::Null
    );

    test.service
        .with_registry(move |mut db| {
            db.set_admin_key(
                &CriticalWrite::begin(),
                id,
                &Secret::new("sk-ant-admin-test".to_owned()),
            )
        })
        .await?;
    let account = registry(&test.path)?.list()?;
    let manual = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    match manual.get(&id) {
        Some(Err(LoginError::Capture(message))) => {
            assert!(message.contains("fresh browser baseline"), "{message}");
        }
        other => return Err(format!("expected a fresh-capture error, got {other:?}").into()),
    }
    assert_eq!(stored_snapshot(&test.path, id)?, captured);

    let scheduled = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Scheduled, &cancel)
        .await;
    assert!(matches!(
        scheduled.get(&id),
        Some(Ok(Some(SkipReason::BrowserOnDemandOnly)))
    ));
    assert_eq!(stored_snapshot(&test.path, id)?, captured);

    install_browser(&test.runner, anthropic_page("Credit balance\n$80.00"));
    assert_eq!(
        test.service
            .capture_browser_account(id, None, &cancel)
            .await?,
        RefreshPath::AdminApi
    );
    let recaptured = stored_snapshot(&test.path, id)?;
    assert_eq!(
        recaptured["resources"]["platformCredits"]["available"],
        8000.0
    );
    assert_eq!(
        recaptured["resources"]["platformCredits"]["baseline_spend_minor"],
        2000.0
    );
    spend.store(2500, Ordering::SeqCst);
    let refreshed = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    assert!(matches!(refreshed.get(&id), Some(Ok(None))));
    assert_eq!(
        stored_snapshot(&test.path, id)?["resources"]["platformCredits"]["available"],
        7500.0
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn admin_refresh_without_a_capture_time_spend_baseline_stays_refused_on_later_days()
-> Result<()> {
    let captured_at = NOW - 5 * DAY;
    let capture_day = captured_at - captured_at % DAY;
    let next_day = capture_day + DAY;
    let bucket = |at: i64, cents: usize| json!({"starting_at": Timestamp(at).rfc3339(), "results": [{"amount": format!("{cents}.00"), "currency": "USD"}]});
    let body = json!({
        "data": [bucket(capture_day, 2000), bucket(next_day, 1000), bucket(NOW - NOW % DAY, 500)],
        "has_more": false
    })
    .to_string();
    let (base, server) = spawn_http_server(move |_, _| (200, vec![], body.clone())).await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = add_account(&test.service, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    test.service
        .import_browser_snapshot(
            id,
            &anthropic_snapshot(
                ORG_UUID,
                captured_at,
                10000,
                json!([{"available": 10000.0, "expires_at": NOW + 20 * DAY}]),
            ),
        )
        .await?;
    let captured = stored_snapshot(&test.path, id)?;
    assert_eq!(
        captured["resources"]["platformCredits"]["baseline_spend_minor"],
        Value::Null
    );
    test.service
        .with_registry(move |mut db| {
            db.set_admin_key(
                &CriticalWrite::begin(),
                id,
                &Secret::new("sk-ant-admin-test".to_owned()),
            )
        })
        .await?;
    let account = registry(&test.path)?.list()?;
    let cancel = CancellationToken::new();
    let manual = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Manual, &cancel)
        .await;
    match manual.get(&id) {
        Some(Err(LoginError::Capture(message))) => assert_eq!(
            *message,
            format!(
                "capture a fresh browser baseline now that the Admin API key is attached; run jackin usage capture {id}"
            )
        ),
        other => return Err(format!("expected a fresh-capture error, got {other:?}").into()),
    }
    assert_eq!(stored_snapshot(&test.path, id)?, captured);
    let scheduled = test
        .service
        .refresh_browser_accounts(&account, RefreshTrigger::Scheduled, &cancel)
        .await;
    assert!(matches!(
        scheduled.get(&id),
        Some(Ok(Some(SkipReason::BrowserOnDemandOnly)))
    ));
    assert_eq!(stored_snapshot(&test.path, id)?, captured);
    server.abort();
    Ok(())
}

#[tokio::test]
async fn forced_profile_failed_capture_does_not_hold_scheduled_admin_refresh() -> Result<()> {
    let (base, server) = spawn_http_server(move |_, _| {
        (
            200,
            vec![],
            json!({
                "data": [{"starting_at": today(), "results": [{"amount": "0.00", "currency": "USD"}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    let mut page = FakePage::new(ANTHROPIC_BILLING, "Credit balance\n$99.00");
    page.requests = vec![org_request(OTHER_ORG_UUID, 200)];
    install_browser(&test.runner, page);
    let before = stored_snapshot(&test.path, id)?;
    let Err(error) = test
        .service
        .capture_browser_account(id, None, &CancellationToken::new())
        .await
    else {
        return Err("expected forced profile capture to fail".into());
    };
    assert!(!error.to_string().is_empty(), "{error}");
    assert_eq!(stored_snapshot(&test.path, id)?, before);
    assert!(registry(&test.path)?.failure(id)?.is_none());
    let account = registry(&test.path)?.list()?;
    let results = test
        .service
        .refresh_browser_accounts(
            &account,
            RefreshTrigger::Scheduled,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn forced_import_failure_does_not_hold_scheduled_admin_refresh() -> Result<()> {
    let (base, server) = spawn_http_server(move |_, _| {
        (
            200,
            vec![],
            json!({
                "data": [{"starting_at": today(), "results": [{"amount": "0.00", "currency": "USD"}]}],
                "has_more": false
            })
            .to_string(),
        )
    })
    .await?;
    let test = harness(ProviderEndpoints::real().with_anthropic_billing_base(base))?;
    let id = admin_account(&test, UsageProvider::AnthropicPlatform, ORG_UUID).await?;
    let before = stored_snapshot(&test.path, id)?;
    let Err(error) = test
        .service
        .import_browser_snapshot(
            id,
            &anthropic_snapshot(
                OTHER_ORG_UUID,
                NOW,
                9900,
                json!([{"available": 9900.0, "expires_at": NOW + 20 * DAY}]),
            ),
        )
        .await
    else {
        return Err("expected forced import to fail".into());
    };
    assert!(!error.to_string().is_empty(), "{error}");
    assert_eq!(stored_snapshot(&test.path, id)?, before);
    assert!(registry(&test.path)?.failure(id)?.is_none());
    let account = registry(&test.path)?.list()?;
    let results = test
        .service
        .refresh_browser_accounts(
            &account,
            RefreshTrigger::Scheduled,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(results.get(&id), Some(Ok(None))));
    server.abort();
    Ok(())
}
