// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use jackin_core::{Clock, Secret};
use jackin_testkit::{FakeClock, MemoryVault};
use jackin_usage::ProviderEndpoints;
use jackin_usage::accounts::{ConnectionError, CredentialVault, FailureKind, UsageProvider};
use jackin_usage::browser_capture::extract::{
    AuthGate, CapturedResponse, ExtractOutcome, PageSnapshot, detect_auth_or_challenge,
    extract_google_cloud_billing, extract_openai_platform,
};
use jackin_usage::browser_capture::{
    BrowserCaptureError, BrowserSessionState, CaptureMode, CdpCookie, SystemBrowserLauncher,
};
use jackin_usage::onboarding::{LoginError, OwnedLogin};
use jackin_usage::{AcquisitionMode, RecoveryAction, SkipReason};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::net::unix::pipe::{OpenOptions, Receiver, Sender};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

#[derive(Clone, Debug)]
struct CdpFrame {
    page: PageSnapshot,
    events: Vec<(String, Value)>,
    bodies: Vec<(String, String)>,
}

#[derive(Default)]
struct CdpRecorder {
    set_cookies: Mutex<Vec<Value>>,
    storage_scripts: Mutex<Vec<String>>,
}

struct PipeEndpoint {
    _fifo_dir: TempDir,
    to_server: PathBuf,
    from_server: PathBuf,
}

struct StubBrowser {
    _bin_dir: TempDir,
    launcher: SystemBrowserLauncher,
    argv_log: PathBuf,
    dir_log: PathBuf,
}

fn write_chromium_stub(pipe: &PipeEndpoint) -> Result<StubBrowser> {
    let bin_dir = TempDir::new()?;
    let argv_log = bin_dir.path().join("argv.log");
    let dir_log = bin_dir.path().join("dirs.log");
    let stub = bin_dir.path().join("chromium");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nhas_pipe=0\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --user-data-dir=*) dir=\"${{arg#--user-data-dir=}}\" ;;\n    --remote-debugging-pipe) has_pipe=1 ;;\n    --remote-debugging-port*) exit 91 ;;\n  esac\ndone\nif [ \"$has_pipe\" -ne 1 ]; then exit 92; fi\nprintf '%s\\n' \"$dir\" >> \"{}\"\nexec 5>\"{}\"\ncat <&3 >&5 &\nP=$!\ntrap 'kill \"$P\" 2>/dev/null; wait \"$P\" 2>/dev/null; exit 0' TERM INT\ncat < \"{}\" >&4\nkill \"$P\" 2>/dev/null\nwait \"$P\" 2>/dev/null\n",
            argv_log.display(),
            dir_log.display(),
            pipe.to_server.display(),
            pipe.from_server.display(),
        ),
    )?;
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))?;
    let launcher = SystemBrowserLauncher::with_path_only(bin_dir.path().to_path_buf());
    Ok(StubBrowser {
        _bin_dir: bin_dir,
        launcher,
        argv_log,
        dir_log,
    })
}

async fn send_pipe_json(tx: &mut Sender, value: &Value) -> std::io::Result<()> {
    let mut bytes = value.to_string().into_bytes();
    bytes.push(0);
    tx.write_all(&bytes).await?;
    tx.flush().await
}

async fn read_pipe_json(rx: &mut Receiver, buf: &mut Vec<u8>) -> Option<Value> {
    let mut chunk = [0_u8; 8192];
    loop {
        if let Some(pos) = buf.iter().position(|&b| b == 0) {
            let frame: Vec<u8> = buf.drain(..=pos).collect();
            let body = &frame[..pos];
            if !body.is_empty()
                && let Ok(val) = serde_json::from_slice::<Value>(body)
            {
                return Some(val);
            }
            continue;
        }
        match rx.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

fn next_frame(frames: &Mutex<VecDeque<CdpFrame>>) -> Option<CdpFrame> {
    let mut guard = frames
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.len() > 1 {
        guard.pop_front()
    } else {
        guard.front().cloned()
    }
}

async fn handle_runtime_evaluate(
    tx: &mut Sender,
    id: u64,
    expr: &str,
    session_id: Option<&str>,
    frames: &Mutex<VecDeque<CdpFrame>>,
    current_frame: &mut Option<CdpFrame>,
) -> Option<Value> {
    if expr.contains("window.localStorage") {
        return Some(json!({
            "result": {
                "type": "object",
                "value": {
                    "origin": "https://platform.openai.com",
                    "entries": [["oai-org", "org-live"]]
                }
            }
        }));
    }
    let Some(frame) = next_frame(frames) else {
        return Some(
            json!({"result": {"type": "object", "value": {"url": "about:blank", "title": "", "text": ""}}}),
        );
    };
    if frame.page.url == "cdp-error://eval" {
        let err = json!({
            "id": id,
            "error": {"code": -32000, "message": frame.page.title},
        });
        let _sent = send_pipe_json(tx, &err).await;
        return None;
    }
    for (ev_method, ev_params) in &frame.events {
        let ev = json!({
            "method": ev_method,
            "params": ev_params,
            "sessionId": session_id.unwrap_or("session-1"),
        });
        let _sent = send_pipe_json(tx, &ev).await;
    }
    let page_val = json!({
        "url": frame.page.url,
        "title": frame.page.title,
        "text": frame.page.text,
    });
    *current_frame = Some(frame);
    Some(json!({"result": {"type": "object", "value": page_val}}))
}

async fn serve_cdp_session(
    mut rx: Receiver,
    mut tx: Sender,
    frames: &Mutex<VecDeque<CdpFrame>>,
    recorder: &CdpRecorder,
) {
    let mut read_buf = Vec::new();
    let mut current_frame: Option<CdpFrame> = None;
    while let Some(req) = read_pipe_json(&mut rx, &mut read_buf).await {
        let id = req["id"].as_u64().unwrap_or(0);
        let method = req["method"].as_str().unwrap_or_default();
        let session_id = req["sessionId"].as_str().map(str::to_owned);
        let result = match method {
            "Target.getTargets" => json!({
                "targetInfos": [{"targetId": "target-1", "type": "page"}]
            }),
            "Target.createTarget" => json!({"targetId": "target-1"}),
            "Target.attachToTarget" => json!({"sessionId": "session-1"}),
            "Page.enable" | "Network.enable" | "Runtime.enable" => json!({}),
            "Page.navigate" => json!({"frameId": "main-frame-1"}),
            "Network.setCookies" => {
                if let Some(cookies) = req["params"]["cookies"].as_array() {
                    recorder
                        .set_cookies
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend(cookies.iter().cloned());
                }
                json!({})
            }
            "Page.addScriptToEvaluateOnNewDocument" => {
                if let Some(source) = req["params"]["source"].as_str() {
                    recorder
                        .storage_scripts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(source.to_owned());
                }
                json!({"identifier": "script-1"})
            }
            "Network.getAllCookies" => json!({
                "cookies": [
                    {
                        "name": "__Secure-next-auth.session-token",
                        "value": "secret-session-cookie-value",
                        "domain": ".openai.com",
                        "path": "/",
                        "httpOnly": true,
                        "secure": true
                    },
                    {
                        "name": "SID",
                        "value": "secret-google-cookie-value",
                        "domain": ".google.com",
                        "path": "/",
                        "httpOnly": true,
                        "secure": true
                    },
                    {
                        "name": "unrelated_tracker",
                        "value": "ignored",
                        "domain": ".tracker.example",
                        "path": "/"
                    }
                ]
            }),
            "Runtime.evaluate" => {
                let expr = req["params"]["expression"].as_str().unwrap_or_default();
                let Some(value) = handle_runtime_evaluate(
                    &mut tx,
                    id,
                    expr,
                    session_id.as_deref(),
                    frames,
                    &mut current_frame,
                )
                .await
                else {
                    continue;
                };
                value
            }
            "Network.getResponseBody" => {
                let req_id = req["params"]["requestId"].as_str().unwrap_or_default();
                let body = current_frame
                    .as_ref()
                    .and_then(|f| {
                        f.bodies
                            .iter()
                            .find(|(k, _)| k == req_id)
                            .map(|(_, v)| v.clone())
                    })
                    .unwrap_or_default();
                json!({"body": body, "base64Encoded": false})
            }
            "Browser.close" => {
                let resp = json!({"id": id, "result": {}});
                let _sent = send_pipe_json(&mut tx, &resp).await;
                break;
            }
            _ => json!({}),
        };
        let resp = json!({"id": id, "result": result});
        if send_pipe_json(&mut tx, &resp).await.is_err() {
            break;
        }
    }
}

async fn wait_for_pipe_sender(from_server: &Path) -> Option<Sender> {
    loop {
        match OpenOptions::new().open_sender(from_server) {
            Ok(tx) => return Some(tx),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

async fn spawn_fake_cdp_server(
    frames: Arc<Mutex<VecDeque<CdpFrame>>>,
) -> Result<(PipeEndpoint, Arc<CdpRecorder>)> {
    let fifo_dir = TempDir::new()?;
    let to_server = fifo_dir.path().join("to_server.fifo");
    let from_server = fifo_dir.path().join("from_server.fifo");
    let status = tokio::process::Command::new("mkfifo")
        .arg(&to_server)
        .arg(&from_server)
        .spawn()?
        .wait()
        .await?;
    assert!(status.success(), "mkfifo failed: {status}");
    let recorder = Arc::new(CdpRecorder::default());
    let rec_clone = Arc::clone(&recorder);
    let to_clone = to_server.clone();
    let from_clone = from_server.clone();
    tokio::spawn(async move {
        loop {
            let Ok(rx) = OpenOptions::new().open_receiver(&to_clone) else {
                break;
            };
            let Some(tx) = wait_for_pipe_sender(&from_clone).await else {
                break;
            };
            serve_cdp_session(rx, tx, &frames, &rec_clone).await;
        }
    });
    Ok((
        PipeEndpoint {
            _fifo_dir: fifo_dir,
            to_server,
            from_server,
        },
        recorder,
    ))
}

fn openai_ready_frame(org: &str, available_dollars: f64) -> CdpFrame {
    CdpFrame {
        page: PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing overview - OpenAI API".to_owned(),
            text: format!("Organization {org}\nCredit balance\n${available_dollars:.2}\n"),
        },
        events: vec![
            (
                "Network.requestWillBeSent".to_owned(),
                json!({
                    "requestId": "req-1",
                    "request": {
                        "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                        "headers": {"OpenAI-Organization": org}
                    }
                }),
            ),
            (
                "Network.responseReceived".to_owned(),
                json!({"requestId": "req-1", "response": {"status": 200}}),
            ),
            (
                "Network.loadingFinished".to_owned(),
                json!({"requestId": "req-1"}),
            ),
        ],
        bodies: vec![(
            "req-1".to_owned(),
            json!({
                "total_available": available_dollars,
                "grants": {
                    "data": [
                        {"grant_amount": available_dollars, "used_amount": 0.0, "expires_at": NOW + 30 * DAY}
                    ]
                }
            })
            .to_string(),
        )],
    }
}

fn clock_at(epoch: i64) -> Arc<FakeClock> {
    let clock = Arc::new(FakeClock::new());
    let delta = u64::try_from(epoch - clock.now().0).unwrap_or_default();
    clock.advance(Duration::from_secs(delta));
    clock
}

fn make_login(
    path: &Path,
    clock: Arc<FakeClock>,
    vault: Arc<dyn CredentialVault>,
    launcher: SystemBrowserLauncher,
) -> OwnedLogin {
    OwnedLogin::new(path.to_path_buf(), ProviderEndpoints::real(), clock, vault)
        .with_browser_launcher(launcher)
}

#[test]
fn pure_extractors_handle_openai_positive_and_negative_cases() -> Result<()> {
    let openai_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\n$150.25\nExpires May 15, 2027".to_owned(),
    };
    let credit_resp = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-alpha".to_owned()),
        body: json!({
            "total_available": 150.25,
            "grants": {
                "data": [
                    {"grant_amount": 100.0, "used_amount": 100.0, "expires_at": NOW + 5 * DAY},
                    {"grant_amount": 200.0, "used_amount": 49.75, "expires_at": NOW + 40 * DAY},
                    {"grant_amount": 50.0, "used_amount": 0.0, "expires_at": NOW + 20 * DAY}
                ]
            }
        })
        .to_string(),
    };
    let sharing_resp = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/data_sharing/status".to_owned(),
        status: 200,
        request_org_header: Some("org-alpha".to_owned()),
        body: json!({"state": "eligible", "detail": "Share prompts for free tokens"}).to_string(),
    };
    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-alpha",
        &openai_page,
        &[credit_resp.clone(), sharing_resp],
        &["org-alpha".to_owned()],
        NOW,
    ) else {
        return Err("expected ready OpenAI JSON extraction".into());
    };
    let parsed: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(parsed["balance"]["available_minor"], 15025.0);
    assert_eq!(parsed["balance"]["currency"], "USD");
    assert_eq!(parsed["balance"]["expires_at"], NOW + 20 * DAY);
    assert_eq!(parsed["offer"]["kind"], "data-sharing");
    assert_eq!(parsed["offer"]["state"], "eligible");

    let dom_only_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "org-alpha\nCredit balance\n$42.50\nExpires May 15, 2027".to_owned(),
    };
    let ExtractOutcome::Ready(dom_bytes) =
        extract_openai_platform("org-alpha", &dom_only_page, &[], &[], NOW)
    else {
        return Err("expected OpenAI DOM fallback".into());
    };
    let dom_parsed: Value = serde_json::from_slice(&dom_bytes)?;
    assert_eq!(dom_parsed["balance"]["available_minor"], 4250.0);
    assert!(dom_parsed["balance"]["expires_at"].as_i64().is_some());

    let card_expiry_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "org-alpha\nCredit balance\n$42.50\nPayment method\nCard expires on 2028-05-01"
            .to_owned(),
    };
    let ExtractOutcome::Ready(card_bytes) =
        extract_openai_platform("org-alpha", &card_expiry_page, &[], &[], NOW)
    else {
        return Err("expected OpenAI DOM fallback without card expiry".into());
    };
    let card_parsed: Value = serde_json::from_slice(&card_bytes)?;
    assert_eq!(card_parsed["balance"]["available_minor"], 4250.0);
    assert!(card_parsed["balance"]["expires_at"].is_null());

    assert!(matches!(
        extract_openai_platform("org-alpha", &openai_page, &[], &[], NOW),
        ExtractOutcome::AuthRequired(_)
    ));
    let mut credit_resp_beta = credit_resp;
    credit_resp_beta.request_org_header = Some("org-beta".to_owned());
    assert!(matches!(
        extract_openai_platform(
            "org-alpha",
            &openai_page,
            &[credit_resp_beta],
            &["org-beta".to_owned()],
            NOW,
        ),
        ExtractOutcome::IdentityMismatch { .. }
    ));

    let session_debug = format!(
        "{:?}",
        BrowserSessionState {
            cookies: vec![CdpCookie {
                name: "sid".to_owned(),
                value: "super-secret-cookie".to_owned(),
                domain: ".openai.com".to_owned(),
                path: "/".to_owned(),
                expires: None,
                http_only: true,
                secure: true,
                same_site: None,
            }],
            storage: None,
        }
    );
    assert!(!session_debug.contains("super-secret-cookie"));
    Ok(())
}

#[test]
fn openai_credit_grants_accept_flexible_expiry_values() -> Result<()> {
    let page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: String::new(),
    };
    for (expires_at, expected) in [
        (json!(1_799_280_000.0), 1_799_280_000),
        (json!("1799280000"), 1_799_280_000),
        (json!("1799280000.0"), 1_799_280_000),
        (json!("2027-01-01T00:00:00Z"), 1_798_761_600),
        (json!({"year": 2027, "month": 1, "day": 1}), 1_798_761_600),
    ] {
        let response = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: Some("org-flex".to_owned()),
            body: json!({
                "total_available": "10.00",
                "grants": {
                    "data": [{
                        "grant_amount": "10.00",
                        "used_amount": "0",
                        "expires_at": expires_at
                    }]
                }
            })
            .to_string(),
        };
        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-flex",
            &page,
            &[response],
            &["org-flex".to_owned()],
            1_700_000_000,
        ) else {
            return Err("expected flexible OpenAI grant expiry".into());
        };
        let payload: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(payload["balance"]["expires_at"], expected);
        assert_eq!(payload["grants_verified"], true);
    }
    let response = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-flex".to_owned()),
        body: json!({
            "total_available": 10,
            "grants": [{
                "remaining_amount": "10",
                "expires_at": 1_799_280_000.0
            }]
        })
        .to_string(),
    };
    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-flex",
        &page,
        &[response],
        &["org-flex".to_owned()],
        1_700_000_000,
    ) else {
        return Err("expected remaining-amount OpenAI grant expiry".into());
    };
    let payload: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(payload["balance"]["expires_at"], 1_799_280_000);

    let response = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-flex".to_owned()),
        body: json!({
            "total_available": 10,
            "grants": {"data": [{
                "grant_amount": 10,
                "used_amount": 0,
                "expires_at": -1.0
            }]}
        })
        .to_string(),
    };
    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-flex",
        &page,
        &[response],
        &["org-flex".to_owned()],
        1_700_000_000,
    ) else {
        return Err("expected OpenAI grant without a valid negative float expiry".into());
    };
    let payload: Value = serde_json::from_slice(&bytes)?;
    assert!(payload["balance"]["expires_at"].is_null());
    Ok(())
}

#[test]
fn openai_data_sharing_dom_and_nested_json_states_are_distinguished() -> Result<()> {
    let billing = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-sharing".to_owned()),
        body: json!({
            "total_available": 5,
            "grants": {"data": []}
        })
        .to_string(),
    };
    let organization = CapturedResponse {
        url: "https://api.openai.com/v1/organizations".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"orgs": {"data": [{"id": "org-sharing", "is_default": true}]}}).to_string(),
    };
    let nested = CapturedResponse {
        url: "https://api.openai.com/v1/data_sharing/status".to_owned(),
        status: 200,
        request_org_header: Some("org-sharing".to_owned()),
        body: json!({
            "organization": {
                "complimentary_tokens": {
                    "is_enrolled": true,
                    "allowance": "Up to 1,000 tokens"
                }
            }
        })
        .to_string(),
    };
    let page = |text: &str| PageSnapshot {
        url: "https://platform.openai.com/settings/organization/data-controls/sharing".to_owned(),
        title: "Data sharing".to_owned(),
        text: text.to_owned(),
    };
    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-sharing",
        &page("Data sharing is enabled"),
        &[billing.clone(), organization.clone(), nested],
        &[],
        NOW,
    ) else {
        return Err("expected nested sharing response".into());
    };
    let nested_payload: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(nested_payload["offer"]["state"], "enrolled");
    assert!(
        nested_payload["offer"]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("1,000"))
    );

    for (sharing, expected_state) in [
        (json!({"sharing": {"eligible": true}}), Some("eligible")),
        (json!({"data_sharing": {"eligible": false}}), None),
    ] {
        let response = CapturedResponse {
            url: "https://api.openai.com/v1/settings/sharing/status".to_owned(),
            status: 200,
            request_org_header: Some("org-sharing".to_owned()),
            body: sharing.to_string(),
        };
        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-sharing",
            &page("Data sharing settings"),
            &[billing.clone(), organization.clone(), response],
            &[],
            NOW,
        ) else {
            return Err("expected nested sharing state".into());
        };
        let payload: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(payload["offer_probe"], "confirmed");
        match expected_state {
            Some(state) => assert_eq!(payload["offer"]["state"], state),
            None => assert!(payload.get("offer").is_none()),
        }
    }

    for (text, expected_state) in [
        (
            "Data sharing\nYou are eligible to enroll. Up to 1,000 tokens.",
            "eligible",
        ),
        (
            "Data sharing\nYou are enrolled. Up to 1,000 tokens.",
            "enrolled",
        ),
    ] {
        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-sharing",
            &page(text),
            &[billing.clone(), organization.clone()],
            &[],
            NOW,
        ) else {
            return Err("expected confirmed DOM data-sharing state".into());
        };
        let payload: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(payload["offer"]["state"], expected_state);
        assert_eq!(payload["offer_probe"], "confirmed");
    }
    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-sharing",
        &page("Data sharing\nYou have opted out."),
        &[billing.clone(), organization.clone()],
        &[],
        NOW,
    ) else {
        return Err("expected confirmed data-sharing opt-out".into());
    };
    let opted_out: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(opted_out["offer_probe"], "confirmed");
    assert!(opted_out.get("offer").is_none());

    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-sharing",
        &page("Loading data-sharing settings"),
        &[billing, organization],
        &[],
        NOW,
    ) else {
        return Err("expected inconclusive data-sharing page".into());
    };
    let pending: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(pending["offer_probe"], "inconclusive");
    Ok(())
}

#[test]
fn openai_credit_grants_dom_uses_grant_expiry_and_ignores_card_expiry() -> Result<()> {
    let page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/credit-grants".to_owned(),
        title: "Credit grants".to_owned(),
        text: "Organization org-grants\nCredit balance\n$120.00\nGrant 1\n$50.00\nExpires on 2028-01-01\nGrant 2\n$70.00\nExpires on 2028-02-01\nPayment method\nCard expires on 2030-01-01".to_owned(),
    };
    let ExtractOutcome::Ready(bytes) = extract_openai_platform("org-grants", &page, &[], &[], NOW)
    else {
        return Err("expected credit-grants page extraction".into());
    };
    let payload: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(payload["balance"]["available_minor"], 12_000.0);
    assert_eq!(payload["balance"]["expires_at"], 1_830_297_600);
    assert_eq!(payload["grants_verified"], true);
    Ok(())
}

#[test]
fn gcp_merges_generic_money_with_credit_expiry_and_trial_metadata() -> Result<()> {
    let page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Free Trial credit remaining\nS$500.00\nWelcome credit\nValid until 2028-01-01"
            .to_owned(),
    };
    let generic_money = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/money".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "billingAccountId": "012345-ABCDEF-678901",
            "currencyCode": "SGD",
            "remainingAmount": 500.0
        })
        .to_string(),
    };
    let credit_metadata = CapturedResponse {
        url: "https://cloudbilling.clients6.google.com/v1/billingAccounts/012345-ABCDEF-678901/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "billingAccountId": "012345-ABCDEF-678901",
            "displayName": "Welcome credit",
            "expiresAt": "2028-01-01T00:00:00Z",
            "trialActive": true
        })
        .to_string(),
    };
    let ExtractOutcome::Ready(bytes) = extract_google_cloud_billing(
        "012345-ABCDEF-678901",
        &page,
        &[generic_money, credit_metadata],
        NOW,
    ) else {
        return Err("expected merged Google Cloud billing evidence".into());
    };
    let payload: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(payload["balance"]["available_minor"], 50_000.0);
    assert_eq!(payload["balance"]["expires_at"], 1_830_297_600);
    assert_eq!(payload["balance"]["label"], "Welcome credit");
    assert_eq!(payload["trial_active"], true);
    assert_eq!(payload["offer"]["kind"], "free-trial-upgrade");
    Ok(())
}

#[test]
fn pure_gcp_extractor_and_auth_gate_cases() -> Result<()> {
    let gcp_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Free Trial credit remaining\nS$400.50\n30 days remaining".to_owned(),
    };
    let gcp_xssi = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: format!(
            ")]}}'\n{}",
            json!({
                "currencyCode": "JPY",
                "remainingAmount": 45000.0,
                "expiresAt": NOW + 60 * DAY,
                "trialActive": false
            })
        ),
    };
    let ExtractOutcome::Ready(gcp_json_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[gcp_xssi], NOW)
    else {
        return Err("expected GCP XSSI JSON extraction".into());
    };
    let gcp_json: Value = serde_json::from_slice(&gcp_json_bytes)?;
    assert_eq!(gcp_json["balance"]["currency"], "JPY");
    assert_eq!(gcp_json["balance"]["available_minor"], 45000.0);
    assert_eq!(gcp_json["trial_active"], false);
    assert!(gcp_json.get("offer").is_none());

    let ExtractOutcome::Ready(gcp_dom_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[], NOW)
    else {
        return Err("expected GCP DOM fallback".into());
    };
    let gcp_dom: Value = serde_json::from_slice(&gcp_dom_bytes)?;
    assert_eq!(gcp_dom["balance"]["currency"], "SGD");
    assert_eq!(gcp_dom["balance"]["available_minor"], 40050.0);
    assert_eq!(gcp_dom["balance"]["expires_at"], NOW + 30 * DAY);
    assert_eq!(gcp_dom["trial_active"], true);
    assert_eq!(gcp_dom["offer"]["kind"], "free-trial-upgrade");

    let gcp_card_expiry_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\nUS$42.00\nPayment method\nCard expires on 2028-05-01".to_owned(),
    };
    let ExtractOutcome::Ready(gcp_card_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_card_expiry_page, &[], NOW)
    else {
        return Err("expected GCP DOM fallback without card expiry".into());
    };
    let gcp_card: Value = serde_json::from_slice(&gcp_card_bytes)?;
    assert_eq!(gcp_card["balance"]["available_minor"], 4200.0);
    assert!(gcp_card["balance"]["expires_at"].is_null());

    let bare_dollar_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Cloud credit balance\n$300.00 remaining".to_owned(),
    };
    assert!(matches!(
        extract_google_cloud_billing("012345-ABCDEF-678901", &bare_dollar_page, &[], NOW),
        ExtractOutcome::ParseError(_)
    ));

    let wrong_id_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/999999-OTHER-000000".to_owned(),
        title: "Billing".to_owned(),
        text: "Cloud credit balance US$100.00".to_owned(),
    };
    assert!(matches!(
        extract_google_cloud_billing("012345-ABCDEF-678901", &wrong_id_page, &[], NOW),
        ExtractOutcome::IdentityMismatch { .. }
    ));

    let picker_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing".to_owned(),
        title: "Billing".to_owned(),
        text: "Select a billing account".to_owned(),
    };
    assert!(matches!(
        extract_google_cloud_billing("012345-ABCDEF-678901", &picker_page, &[], NOW),
        ExtractOutcome::AuthRequired(_)
    ));

    assert!(matches!(
        detect_auth_or_challenge(&PageSnapshot {
            url: "https://platform.openai.com/".to_owned(),
            title: "Just a moment...".to_owned(),
            text: "cf-turnstile".to_owned(),
        }),
        AuthGate::Challenge(_)
    ));
    assert!(matches!(
        detect_auth_or_challenge(&PageSnapshot {
            url: "https://accounts.google.com/ServiceLogin".to_owned(),
            title: "Sign in".to_owned(),
            text: String::new(),
        }),
        AuthGate::LoginRequired(_)
    ));
    assert!(matches!(
        detect_auth_or_challenge(&PageSnapshot {
            url: "https://auth.openai.com/u/login".to_owned(),
            title: "Log in".to_owned(),
            text: String::new(),
        }),
        AuthGate::LoginRequired(_)
    ));
    Ok(())
}

#[test]
fn pure_space_grouped_and_line_boundary_amount_cases() -> Result<()> {
    for (snippet, expected_currency, expected_minor) in [
        ("Credit balance\nEUR 1\u{202F}234,56\n", "EUR", 123_456.0),
        ("Credit balance\nEUR 1\u{00A0}234,56\n", "EUR", 123_456.0),
        ("Credit balance\nUSD 1 234.56\n", "USD", 123_456.0),
        ("Credit balance\nUSD 1 234\n", "USD", 123_400.0),
        ("Credit balance\n1\u{202F}234,56 EUR\n", "EUR", 123_456.0),
        (
            "Free Trial credit remaining\nS$400\n120 days remaining",
            "SGD",
            40_000.0,
        ),
        (
            "Credit balance\nUSD 300\n365 days remaining",
            "USD",
            30_000.0,
        ),
        (
            "Credit balance\nUSD 1 234\n365 days remaining",
            "USD",
            123_400.0,
        ),
        (
            "Free Trial credit remaining\nS$400\n30 days remaining",
            "SGD",
            40_000.0,
        ),
        ("Credit balance\nUSD 100\n2027-05-01", "USD", 10_000.0),
        ("Credit balance\nUSD 100 2027", "USD", 10_000.0),
        (
            "Credit balance\nUSD 300 365 days remaining",
            "USD",
            30_000.0,
        ),
        (
            "Credit balance\nExpires May 15, 2027\n300 EUR",
            "EUR",
            30_000.0,
        ),
        (
            "Credit balance\nExpires 2027-05-15\n500 EUR",
            "EUR",
            50_000.0,
        ),
        (
            "Credit balance\nExpires 15 Dec 2027\n100 USD",
            "USD",
            10_000.0,
        ),
        ("Total - Credit balance\nUS$42.00", "USD", 4_200.0),
        ("Credit balance\n$42.00 USD\n", "USD", 4_200.0),
        ("Total - Credit balance\nUS$42.00 USD", "USD", 4_200.0),
    ] {
        let grouped_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: snippet.to_owned(),
        };
        let ExtractOutcome::Ready(grouped_bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &grouped_page, &[], NOW)
        else {
            return Err(format!("expected grouped amount extraction for {snippet:?}").into());
        };
        let grouped: Value = serde_json::from_slice(&grouped_bytes)?;
        assert_eq!(grouped["balance"]["currency"], expected_currency);
        assert_eq!(grouped["balance"]["available_minor"], expected_minor);
    }

    let openai_int_days_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "Organization org-days\nCredit balance\n$100\n30 days remaining".to_owned(),
    };
    let ExtractOutcome::Ready(openai_int_days_bytes) =
        extract_openai_platform("org-days", &openai_int_days_page, &[], &[], NOW)
    else {
        return Err("expected OpenAI integer balance with days remaining".into());
    };
    let openai_int_days: Value = serde_json::from_slice(&openai_int_days_bytes)?;
    assert_eq!(openai_int_days["balance"]["available_minor"], 10_000.0);

    for malformed in [
        "Credit balance\nEUR 1 23\n",
        "Credit balance\nEUR 1\u{202F}23\n",
        "Credit balance\nUSD 0 500\n",
        "Credit balance\nUSD 1 234.567\n",
        "Credit balance\n1 23 EUR\n",
        "Credit balance\n100.50 2027 EUR\n",
        "Credit balance\n-US$42.00\n",
        "Credit balance\n\u{2212}US$42.00\n",
        "Credit balance\n-42.00 USD\n",
        "Credit balance\n-$42.00\n",
        "Credit balance\nUS$-42.00\n",
        "Credit balance\n(US$42.00)\n",
        "Credit balance\n(42.00 USD)\n",
        "Credit balance\n-$42.00 USD\n",
        "Credit balance\n-US$42.00 USD\n",
        "Credit balance\n($42.00 USD)\n",
        "Credit balance\n(US$42.00 USD)\n",
        "Credit balance\n-€42.00 EUR\n",
        "Credit balance\n(€42.00 EUR)\n",
    ] {
        let bad_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: malformed.to_owned(),
        };
        assert!(
            matches!(
                extract_google_cloud_billing("012345-ABCDEF-678901", &bad_page, &[], NOW),
                ExtractOutcome::Pending | ExtractOutcome::ParseError(_)
            ),
            "malformed amount should not be truncated: {malformed:?}"
        );
    }

    for neg_openai in [
        "Organization org-neg\nCredit balance\n-$42.00\n",
        "Organization org-neg\nCredit balance\n($42.00)\n",
        "Organization org-neg\nCredit balance\n$-42.00\n",
    ] {
        let page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: neg_openai.to_owned(),
        };
        assert!(
            matches!(
                extract_openai_platform("org-neg", &page, &[], &[], NOW),
                ExtractOutcome::Pending | ExtractOutcome::ParseError(_)
            ),
            "negative OpenAI balance must be rejected: {neg_openai:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn login_to_autonomous_refresh_lifecycle_vault_cookies_and_ephemeral_cleanup() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([
        CdpFrame {
            page: PageSnapshot {
                url: "https://auth.openai.com/u/login".to_owned(),
                title: "Sign in".to_owned(),
                text: "Sign in".to_owned(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        },
        openai_ready_frame("org-live", 120.0),
    ])));
    let (ws_url, recorder) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, Arc::clone(&clock), vault, stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Platform", "org-live")
        })
        .await?;

    let cancel = CancellationToken::new();
    let initial_account = service
        .with_registry(|db| db.list())
        .await?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or("missing")?;
    assert_eq!(
        initial_account.acquisition,
        AcquisitionMode::ManualBrowserCapture
    );
    assert_eq!(
        service
            .refresh_outcome(&initial_account, false, &cancel)
            .await?,
        Some(SkipReason::CaptureRequired)
    );

    let mode = service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    assert_eq!(mode, CaptureMode::InteractiveLogin);

    assert!(!temp.path().join("usage/browser-profiles").exists());
    let dirs_text = std::fs::read_to_string(&stub.dir_log)?;
    for dir in dirs_text.lines().filter(|l| !l.trim().is_empty()) {
        assert!(
            dir.len() < 60,
            "browser profile dir exceeds short path limit: {} ({})",
            dir,
            dir.len()
        );
        assert!(!Path::new(dir).exists(), "ephemeral profile leaked: {dir}");
    }

    let ready_account = service
        .with_registry(|db| db.list())
        .await?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or("missing")?;
    assert_eq!(ready_account.acquisition, AcquisitionMode::BrowserSession);

    clock.advance(Duration::from_secs(60));
    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.push_back(openai_ready_frame("org-live", 95.5));
    }
    assert_eq!(
        service
            .refresh_outcome(&ready_account, true, &cancel)
            .await?,
        None
    );

    let argv = std::fs::read_to_string(&stub.argv_log)?;
    assert!(argv.contains("--headless=new"));
    assert!(argv.contains("--remote-debugging-pipe"));
    assert!(!argv.contains("--remote-debugging-port"));
    assert!(argv.contains("--password-store=basic"));
    if cfg!(target_os = "macos") {
        assert!(argv.contains("--use-mock-keychain"));
    }
    assert!(!argv.contains("--disable-blink-features=AutomationControlled"));

    let restored_cookies = recorder
        .set_cookies
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        restored_cookies.iter().any(
            |c| c["domain"] == ".openai.com" && c["name"] == "__Secure-next-auth.session-token"
        ),
        "{restored_cookies:?}"
    );
    assert!(
        !restored_cookies
            .iter()
            .any(|c| c["domain"] == ".tracker.example" || c["domain"] == ".google.com"),
        "{restored_cookies:?}"
    );
    assert!(
        !recorder
            .storage_scripts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );

    let snapshot = service
        .with_registry(|db| db.snapshots())
        .await?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(
        snapshot["resources"]["platformCredits"]["available"],
        9550.0
    );

    clock.advance(Duration::from_secs(300));
    assert_eq!(
        service
            .refresh_outcome(&ready_account, false, &cancel)
            .await?,
        Some(SkipReason::WithinPollCooldown)
    );

    clock.advance(Duration::from_secs(601));
    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.push_back(openai_ready_frame("org-live", 80.0));
    }
    assert_eq!(
        service
            .refresh_outcome(&ready_account, false, &cancel)
            .await?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn headless_auth_expiry_and_identity_mismatch_preserve_prior_snapshot() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-a", 200.0,
    )])));
    let (ws_url, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, Arc::clone(&clock), vault, stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Org A", "org-a")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;

    let account = service
        .with_registry(|db| db.list())
        .await?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or("missing")?;

    clock.advance(Duration::from_secs(100));
    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.push_back(CdpFrame {
            page: PageSnapshot {
                url: "https://platform.openai.com/".to_owned(),
                title: "Just a moment...".to_owned(),
                text: "cf-turnstile".to_owned(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        });
    }
    let err = service
        .refresh_outcome(&account, true, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LoginError::BrowserCapture(BrowserCaptureError::AuthRequired(_))
    ));
    let db = service.open_registry()?;
    let fail = db.failure(id)?.ok_or("missing failure")?;
    assert_eq!(fail.kind, FailureKind::Authentication);
    assert_eq!(
        account.acquisition.recovery_action(fail.kind),
        RecoveryAction::Recapture
    );
    assert_eq!(fail.retry_at, clock.now().0 + 3600);
    let snap = db
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("prior snapshot lost")?;
    assert_eq!(snap["resources"]["platformCredits"]["available"], 20000.0);

    assert!(matches!(
        service.refresh_outcome(&account, false, &cancel).await?,
        Some(SkipReason::RateLimitHold { .. })
    ));

    clock.advance(Duration::from_secs(100));
    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.push_back(openai_ready_frame("org-b", 50.0));
    }
    let mismatch_err = service
        .refresh_outcome(&account, true, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        mismatch_err,
        LoginError::BrowserCapture(BrowserCaptureError::AuthRequired(_))
    ));
    let snap2 = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("prior snapshot lost")?;
    assert_eq!(snap2["resources"]["platformCredits"]["available"], 20000.0);
    Ok(())
}

#[tokio::test]
async fn headless_gcp_bare_dollar_refusal_records_parse_and_preserves_prior_snapshot() -> Result<()>
{
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([CdpFrame {
        page: PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Cloud credit balance US$100.00".to_owned(),
        },
        events: Vec::new(),
        bodies: Vec::new(),
    }])));
    let (ws_url, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, Arc::clone(&clock), vault, stub.launcher.clone());
    let cancel = CancellationToken::new();
    let gcp_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::GoogleCloudBilling,
                "GCP",
                "012345-ABCDEF-678901",
            )
        })
        .await?;
    service
        .capture_browser_account(gcp_id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    let gcp_account = service
        .with_registry(|db| db.list())
        .await?
        .into_iter()
        .find(|a| a.id == gcp_id)
        .ok_or("missing")?;
    clock.advance(Duration::from_secs(100));
    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.push_back(CdpFrame {
            page: PageSnapshot {
                url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
                title: "Billing".to_owned(),
                text: "Cloud credit balance $100.00".to_owned(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        });
    }
    let parse_err = service
        .refresh_outcome(&gcp_account, true, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        parse_err,
        LoginError::BrowserCapture(BrowserCaptureError::Parse(_))
    ));
    let db = service.open_registry()?;
    assert_eq!(
        db.failure(gcp_id)?.ok_or("missing")?.kind,
        FailureKind::Parse
    );
    let gcp_snap = db
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == gcp_id)
        .and_then(|(_, _, v)| v)
        .ok_or("prior gcp snapshot lost")?;
    assert_eq!(gcp_snap["resources"]["cloudCredits"]["available"], 10000.0);
    Ok(())
}

#[tokio::test]
async fn interactive_login_notes_wrong_org_and_succeeds_after_switch() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([
        openai_ready_frame("org-wrong", 10.0),
        openai_ready_frame("org-right", 75.0),
    ])));
    let (ws_url, _) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Right Org", "org-right")
        })
        .await?;
    let (tx, mut rx) = mpsc::channel(8);
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), Some(tx), &cancel)
        .await?;
    let mut notes = Vec::new();
    while let Ok(note) = rx.try_recv() {
        notes.push(note);
    }
    assert!(
        notes
            .iter()
            .any(|n| n.contains("org-wrong") && n.contains("org-right")),
        "{notes:?}"
    );
    Ok(())
}

#[tokio::test]
async fn unsupported_proxy_fails_with_limitation_without_spawning() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let empty_bin = TempDir::new()?;
    let launcher = SystemBrowserLauncher::with_path_only(empty_bin.path().to_path_buf());
    let service = make_login(&path, clock, vault, launcher);
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                "Proxy Test",
                "org-proxy",
            )
        })
        .await?;
    service
        .configure_proxy(Some(&Secret::new(
            "http://alice:supersecret@proxy.example:8080".to_owned(),
        )))
        .await?;
    let cancel = CancellationToken::new();
    let err = service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LoginError::BrowserCapture(BrowserCaptureError::UnsupportedProxy)
    ));
    let fail = service
        .open_registry()?
        .failure(id)?
        .ok_or("missing failure")?;
    assert_eq!(fail.kind, FailureKind::Limitation);
    assert!(!fail.message.contains("supersecret"));
    Ok(())
}

#[tokio::test]
async fn missing_vault_reconciles_and_remove_cleans_vault_and_serializes_with_lease() -> Result<()>
{
    use rustix::fs::{Mode, OFlags};

    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-vault",
        25.0,
    )])));
    let (ws_url, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        stub.launcher.clone(),
    );
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Vault", "org-vault")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;

    let db = service.open_registry()?;
    let raw = rusqlite::Connection::open(&path)?;
    let slot_str: String = raw.query_row(
        "SELECT slot FROM accounts WHERE id=?1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    let slot_uuid = uuid::Uuid::parse_str(&slot_str)?;
    vault.delete(slot_uuid)?;

    clock.advance(Duration::from_secs(901));
    let ready_row = db
        .list()?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or("missing")?;
    assert_eq!(ready_row.acquisition, AcquisitionMode::BrowserSession);
    assert_eq!(
        service.refresh_outcome(&ready_row, false, &cancel).await?,
        Some(SkipReason::CaptureRequired)
    );
    let reconciled = service
        .open_registry()?
        .list()?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or("missing")?;
    assert_eq!(
        reconciled.acquisition,
        AcquisitionMode::ManualBrowserCapture
    );

    clock.advance(Duration::from_secs(60));
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    let new_slot_str: String = raw.query_row(
        "SELECT slot FROM accounts WHERE id=?1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    let new_slot_uuid = uuid::Uuid::parse_str(&new_slot_str)?;
    drop(raw);

    let lock_path = path
        .parent()
        .ok_or("parent")?
        .join(format!("renew-{id}.lock"));
    let fd = rustix::fs::open(
        &lock_path,
        OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::RUSR | Mode::WUSR,
    )?;
    let lease = std::fs::File::from(fd);
    lease.lock()?;

    let mut short_wait_db = service
        .open_registry()?
        .with_lock_wait(Duration::from_millis(60));
    let busy = short_wait_db.remove(id).unwrap_err();
    assert!(matches!(busy, ConnectionError::StoreBusy));

    drop(lease);
    short_wait_db.remove(id)?;
    assert!(matches!(
        vault.load(new_slot_uuid),
        Err(ConnectionError::MissingCredential)
    ));

    let after_err = service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        after_err,
        LoginError::Store(ConnectionError::Changed)
    ));
    Ok(())
}

#[tokio::test]
async fn system_browser_launcher_handles_missing_crash_and_cancel() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let empty_bin = TempDir::new()?;
    let missing_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::with_path_only(empty_bin.path().to_path_buf()),
    );
    let id = missing_service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Missing", "org-miss")
        })
        .await?;
    let cancel = CancellationToken::new();
    let missing_err = missing_service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        missing_err,
        LoginError::BrowserCapture(BrowserCaptureError::BrowserNotFound)
    ));

    let crash_bin = TempDir::new()?;
    let crash_stub = crash_bin.path().join("chromium");
    std::fs::write(&crash_stub, "#!/bin/sh\nexit 17\n")?;
    std::fs::set_permissions(&crash_stub, std::fs::Permissions::from_mode(0o755))?;
    let crash_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::with_path_only(crash_bin.path().to_path_buf()),
    );
    let start = std::time::Instant::now();
    let crash_err = crash_service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        crash_err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));
    assert!(start.elapsed() < Duration::from_secs(5));

    let cancel_bin = TempDir::new()?;
    let cancel_pid = cancel_bin.path().join("cancel.pid");
    let cancel_stub = cancel_bin.path().join("chromium");
    std::fs::write(
        &cancel_stub,
        format!(
            "#!/bin/sh\necho $$ > \"{}\"\nsleep 60\n",
            cancel_pid.display()
        ),
    )?;
    std::fs::set_permissions(&cancel_stub, std::fs::Permissions::from_mode(0o755))?;
    let cancel_service = make_login(
        &path,
        clock,
        vault,
        SystemBrowserLauncher::with_path_only(cancel_bin.path().to_path_buf()),
    );
    let cancel_token = CancellationToken::new();
    let cancel_trigger = cancel_token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel_trigger.cancel();
    });
    let cancel_err = cancel_service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel_token)
        .await
        .unwrap_err();
    assert!(matches!(
        cancel_err,
        LoginError::BrowserCapture(BrowserCaptureError::Cancelled)
    ));
    let pid_text = std::fs::read_to_string(&cancel_pid)?;
    let raw_pid = pid_text.trim().parse::<i32>()?;
    let pid = rustix::process::Pid::from_raw(raw_pid).ok_or("pid")?;
    assert!(rustix::process::test_kill_process(pid).is_err());
    Ok(())
}

#[test]
fn security_regressions_host_spoof_cross_org_currency_and_expiry_scan() -> Result<()> {
    let openai_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "Loading".to_owned(),
    };
    let evil_resp = CapturedResponse {
        url: "https://api.openai.com.evil.example/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-alpha".to_owned()),
        body: json!({"total_available": 999.0}).to_string(),
    };
    assert_eq!(
        extract_openai_platform(
            "org-alpha",
            &openai_page,
            &[evil_resp],
            &["org-alpha".to_owned()],
            NOW,
        ),
        ExtractOutcome::Pending
    );

    let wrong_org_resp = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-wrong".to_owned()),
        body: json!({"total_available": 10.0}).to_string(),
    };
    assert_eq!(
        extract_openai_platform(
            "org-right",
            &openai_page,
            &[wrong_org_resp],
            &["org-wrong".to_owned(), "org-right".to_owned()],
            NOW,
        ),
        ExtractOutcome::Pending
    );

    let switcher_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "Switch org: org-alpha org-beta\nCredit balance\n$50.00".to_owned(),
    };
    assert!(matches!(
        extract_openai_platform("org-alpha", &switcher_page, &[], &[], NOW),
        ExtractOutcome::IdentityMismatch { .. }
    ));

    let openai_loading_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "org-alpha\nCredit balance\nLoading...\nCost this month\nUS$42.00".to_owned(),
    };
    assert_eq!(
        extract_openai_platform("org-alpha", &openai_loading_page, &[], &[], NOW),
        ExtractOutcome::Pending
    );

    let cad_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Trial expires soon\nCloud credit balance CA$100.00\nExpires May 15, 2027".to_owned(),
    };
    let ExtractOutcome::Ready(cad_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &cad_page, &[], NOW)
    else {
        return Err("expected CA$ extraction".into());
    };
    let cad: Value = serde_json::from_slice(&cad_bytes)?;
    assert_eq!(cad["balance"]["currency"], "CAD");
    assert_eq!(cad["balance"]["available_minor"], 10000.0);
    assert!(cad["balance"]["expires_at"].as_i64().is_some());

    let aus_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Cloud credit balance AUS$250.00".to_owned(),
    };
    let ExtractOutcome::Ready(aus_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &aus_page, &[], NOW)
    else {
        return Err("expected AUS$ extraction".into());
    };
    let aus: Value = serde_json::from_slice(&aus_bytes)?;
    assert_eq!(aus["balance"]["currency"], "AUD");
    assert_eq!(aus["balance"]["available_minor"], 25000.0);

    let gcp_valid = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"currencyCode": "USD", "units": "123", "nanos": 500_000_000}).to_string(),
    };
    let gcp_trailing_meta = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/alerts".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"alerts": []}).to_string(),
    };
    let ExtractOutcome::Ready(meta_bytes) = extract_google_cloud_billing(
        "012345-ABCDEF-678901",
        &cad_page,
        &[gcp_valid, gcp_trailing_meta],
        NOW,
    ) else {
        return Err("expected trailing metadata response to be skipped".into());
    };
    let meta: Value = serde_json::from_slice(&meta_bytes)?;
    assert_eq!(meta["balance"]["currency"], "USD");
    assert_eq!(meta["balance"]["available_minor"], 12350.0);

    assert!(matches!(
        jackin_usage::browser_capture::profile::validate_proxy_url("file://localhost/etc/passwd"),
        Err(BrowserCaptureError::UnsupportedProxy)
    ));
    Ok(())
}

#[test]
fn gcp_network_binding_localized_decimals_and_balance_window_scoping() -> Result<()> {
    let empty_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\nLoading...\n\nBilling details\nCost this month\nUS$42.00".to_owned(),
    };
    let other_account_resp = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/999999-OTHER1-000000/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"currencyCode": "USD", "remainingAmount": 500.0}).to_string(),
    };
    assert_eq!(
        extract_google_cloud_billing(
            "012345-ABCDEF-678901",
            &empty_page,
            &[other_account_resp],
            NOW,
        ),
        ExtractOutcome::Pending
    );

    let cases = [
        ("Credit balance\nEUR 300,00", "EUR", 30000.0),
        ("Credit balance\nEUR 1.234,56", "EUR", 123456.0),
        ("Credit balance\nUS$1,234.56", "USD", 123456.0),
    ];
    for (text, expected_currency, expected_minor) in cases {
        let page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: text.to_owned(),
        };
        let ExtractOutcome::Ready(bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[], NOW)
        else {
            return Err(format!("expected Ready for {text}").into());
        };
        let parsed: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(parsed["balance"]["currency"], expected_currency, "{text}");
        assert_eq!(
            parsed["balance"]["available_minor"], expected_minor,
            "{text}"
        );
    }

    let malformed_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\nUS$1,234,56".to_owned(),
    };
    assert_eq!(
        extract_google_cloud_billing("012345-ABCDEF-678901", &malformed_page, &[], NOW),
        ExtractOutcome::Pending
    );

    let leading_zero_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\nEUR 0,500".to_owned(),
    };
    assert_eq!(
        extract_google_cloud_billing("012345-ABCDEF-678901", &leading_zero_page, &[], NOW),
        ExtractOutcome::Pending
    );

    let multi_dot_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\nEUR 1.000.000".to_owned(),
    };
    let ExtractOutcome::Ready(multi_dot_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &multi_dot_page, &[], NOW)
    else {
        return Err("expected Ready for EUR 1.000.000".into());
    };
    let multi_dot: Value = serde_json::from_slice(&multi_dot_bytes)?;
    assert_eq!(multi_dot["balance"]["currency"], "EUR");
    assert_eq!(multi_dot["balance"]["available_minor"], 100_000_000.0);

    let nav_before_card_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Overview\nCredits\nPayment overview\nAccount management\nCredit card ending 1234\n\nCredit balance\nUS$300.00".to_owned(),
    };
    let ExtractOutcome::Ready(nav_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &nav_before_card_page, &[], NOW)
    else {
        return Err("expected Ready when Credits nav precedes Credit balance card".into());
    };
    let nav: Value = serde_json::from_slice(&nav_bytes)?;
    assert_eq!(nav["balance"]["currency"], "USD");
    assert_eq!(nav["balance"]["available_minor"], 30000.0);
    Ok(())
}

#[tokio::test]
async fn transient_navigation_context_destruction_retries_and_succeeds() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([
        CdpFrame {
            page: PageSnapshot {
                url: "cdp-error://eval".to_owned(),
                title: "Execution context was destroyed.".to_owned(),
                text: String::new(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        },
        openai_ready_frame("org-nav", 88.0),
    ])));
    let (ws_url, _) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Nav", "org-nav")
        })
        .await?;
    let cancel = CancellationToken::new();
    let mode = service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    assert_eq!(mode, CaptureMode::InteractiveLogin);
    let snap = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap["resources"]["platformCredits"]["available"], 8800.0);
    Ok(())
}

#[tokio::test]
async fn spa_navigated_within_document_preserves_subframe_and_resets_main_frame() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([
        CdpFrame {
            page: PageSnapshot {
                url: "https://platform.openai.com/settings/organization/billing/overview"
                    .to_owned(),
                title: "Billing".to_owned(),
                text: "Loading".to_owned(),
            },
            events: vec![
                (
                    "Network.requestWillBeSent".to_owned(),
                    json!({
                        "requestId": "req-main",
                        "request": {
                            "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                            "headers": {"OpenAI-Organization": "org-spa"}
                        }
                    }),
                ),
                (
                    "Page.navigatedWithinDocument".to_owned(),
                    json!({"frameId": "sub-frame-1", "url": "https://widget.example/#tab"}),
                ),
                (
                    "Network.responseReceived".to_owned(),
                    json!({"requestId": "req-main", "response": {"status": 200}}),
                ),
                (
                    "Network.loadingFinished".to_owned(),
                    json!({"requestId": "req-main"}),
                ),
            ],
            bodies: vec![(
                "req-main".to_owned(),
                json!({"total_available": 77.0}).to_string(),
            )],
        },
        CdpFrame {
            page: PageSnapshot {
                url: "https://platform.openai.com/settings/organization/billing/overview"
                    .to_owned(),
                title: "Billing".to_owned(),
                text: "Loaded".to_owned(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        },
    ])));
    let (ws_url, _) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        stub.launcher.clone(),
    );
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "SPA", "org-spa")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    let snap = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap["resources"]["platformCredits"]["available"], 7700.0);

    let reset_frames = Arc::new(Mutex::new(VecDeque::from([
        CdpFrame {
            page: PageSnapshot {
                url: "https://platform.openai.com/settings/organization/billing/overview"
                    .to_owned(),
                title: "Billing".to_owned(),
                text: "Loading".to_owned(),
            },
            events: vec![
                (
                    "Network.requestWillBeSent".to_owned(),
                    json!({
                        "requestId": "req-stale",
                        "request": {
                            "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                            "headers": {"OpenAI-Organization": "org-spa"}
                        }
                    }),
                ),
                (
                    "Network.responseReceived".to_owned(),
                    json!({"requestId": "req-stale", "response": {"status": 200}}),
                ),
                (
                    "Network.loadingFinished".to_owned(),
                    json!({"requestId": "req-stale"}),
                ),
                (
                    "Page.navigatedWithinDocument".to_owned(),
                    json!({"frameId": "main-frame-1", "url": "https://platform.openai.com/settings/organization/billing/overview#fresh"}),
                ),
            ],
            bodies: vec![(
                "req-stale".to_owned(),
                json!({"total_available": 1.0}).to_string(),
            )],
        },
        openai_ready_frame("org-spa", 99.0),
    ])));
    let (reset_ws, _) = spawn_fake_cdp_server(reset_frames).await?;
    let reset_stub = write_chromium_stub(&reset_ws)?;
    let reset_service = make_login(
        &path,
        Arc::clone(&clock),
        vault,
        reset_stub.launcher.clone(),
    );
    clock.advance(Duration::from_secs(60));
    reset_service
        .capture_browser_account(id, Some(CaptureMode::Headless), None, &cancel)
        .await?;
    let snap2 = reset_service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap2["resources"]["platformCredits"]["available"], 9900.0);
    Ok(())
}

#[tokio::test]
async fn invalid_identity_and_auth_failed_bare_capture_are_handled() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-reauth",
        100.0,
    )])));
    let (ws_url, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, Arc::clone(&clock), vault, stub.launcher.clone());
    let cancel = CancellationToken::new();

    for bad in [
        "../evil?x=1",
        "org/bad",
        "org?x=1",
        "org#frag",
        "org bad",
        ".",
        "org%2fbad",
    ] {
        let connect_err = service
            .with_registry(move |mut db| {
                db.add_browser_snapshot_account(UsageProvider::GoogleCloudBilling, "Bad", bad)
            })
            .await
            .unwrap_err();
        assert!(
            matches!(connect_err, LoginError::Store(ConnectionError::Invalid)),
            "expected Invalid for {bad:?}, got {connect_err:?}"
        );
    }

    let bad_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::GoogleCloudBilling,
                "BadLegacy",
                "valid-id",
            )
        })
        .await?;
    {
        let raw = rusqlite::Connection::open(&path)?;
        raw.execute(
            "UPDATE accounts SET identity=?1 WHERE id=?2",
            rusqlite::params!["../evil?x=1", bad_id.to_string()],
        )?;
    }
    let bad_err = service
        .capture_browser_account(bad_id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        bad_err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));

    let reauth_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Reauth", "org-reauth")
        })
        .await?;
    service
        .capture_browser_account(
            reauth_id,
            Some(CaptureMode::InteractiveLogin),
            None,
            &cancel,
        )
        .await?;
    let mut db = service.open_registry()?;
    let ver = db.version(reauth_id)?;
    db.record_failure(
        reauth_id,
        ver,
        clock.now().0,
        FailureKind::Authentication,
        None,
        "expired",
    )?;
    drop(db);

    clock.advance(Duration::from_secs(45));
    let mode = service
        .capture_browser_account(reauth_id, None, None, &cancel)
        .await?;
    assert_eq!(mode, CaptureMode::InteractiveLogin);
    Ok(())
}

#[derive(Debug)]
struct StallingVault {
    inner: MemoryVault,
    slots: Mutex<std::collections::BTreeSet<uuid::Uuid>>,
    stall_reads: Mutex<bool>,
    release: std::sync::Condvar,
}

impl StallingVault {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryVault::default(),
            slots: Mutex::new(std::collections::BTreeSet::new()),
            stall_reads: Mutex::new(false),
            release: std::sync::Condvar::new(),
        })
    }

    fn set_stall_reads(&self, stall: bool) {
        if let Ok(mut guard) = self.stall_reads.lock() {
            *guard = stall;
            if !stall {
                self.release.notify_all();
            }
        }
    }

    fn slot_count(&self) -> usize {
        self.slots.lock().map_or(0, |guard| guard.len())
    }
}

impl CredentialVault for StallingVault {
    fn store(
        &self,
        slot: uuid::Uuid,
        secret: &jackin_core::SecretBytes,
    ) -> std::result::Result<(), ConnectionError> {
        self.inner.store(slot, secret)?;
        if let Ok(mut guard) = self.slots.lock() {
            guard.insert(slot);
        }
        Ok(())
    }

    fn load(
        &self,
        slot: uuid::Uuid,
    ) -> std::result::Result<jackin_core::SecretBytes, ConnectionError> {
        if let Ok(mut guard) = self.stall_reads.lock() {
            let started = std::time::Instant::now();
            while *guard && started.elapsed() < Duration::from_secs(5) {
                let (next, _) = self
                    .release
                    .wait_timeout(guard, Duration::from_millis(50))
                    .map_err(|_| ConnectionError::StoreBusy)?;
                guard = next;
            }
        }
        self.inner.load(slot)
    }

    fn delete(&self, slot: uuid::Uuid) -> std::result::Result<(), ConnectionError> {
        self.inner.delete(slot)?;
        if let Ok(mut guard) = self.slots.lock() {
            guard.remove(&slot);
        }
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn stalled_vault_read_times_out_browser_refresh_and_records_timeout_failure() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = StallingVault::new();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-stall",
        42.0,
    )])));
    let (ws_url, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let vault_arc = Arc::clone(&vault);
    let vault_trait: Arc<dyn CredentialVault> = vault_arc;
    let service = make_login(
        &path,
        Arc::clone(&clock),
        vault_trait,
        stub.launcher.clone(),
    )
    .with_store_wait(Duration::from_millis(80));

    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Stall", "org-stall")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;

    let account = service
        .open_registry()?
        .list()?
        .into_iter()
        .find(|row| row.id == id)
        .ok_or("missing account")?;
    assert_eq!(account.acquisition, AcquisitionMode::BrowserSession);

    vault.set_stall_reads(true);
    clock.advance(Duration::from_secs(901));

    let ticker = tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        true
    });
    let err = service
        .refresh_outcome(&account, true, &cancel)
        .await
        .unwrap_err();
    assert!(ticker.await?);
    vault.set_stall_reads(false);

    assert!(matches!(err, LoginError::CredentialStoreTimeout));
    let failure = service
        .open_registry()?
        .failure(id)?
        .ok_or("missing timeout failure")?;
    assert_eq!(failure.kind, FailureKind::Timeout);
    Ok(())
}

#[tokio::test]
async fn failed_store_browser_session_leaves_no_orphaned_vault_secret_or_profile() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let vault = StallingVault::new();
    let vault_arc = Arc::clone(&vault);
    let vault_trait: Arc<dyn CredentialVault> = vault_arc;
    let mut db = jackin_usage::accounts::AccountRegistry::with_vault(&path, vault_trait)?;

    let id =
        db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Atomic", "org-atomic")?;
    let other_id =
        db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Other", "org-other")?;
    let initial_version = db.version(id)?;
    let stale_version = db.version(other_id)?;

    let secret = jackin_core::SecretBytes::new(br#"{"cookies":[],"storage":[]}"#.to_vec());
    let snap = json!({"provider": "openai-platform", "balance": {"remaining": 10.0}});
    let write = jackin_core::CriticalWrite::begin();

    let err = db
        .store_browser_session(
            &write,
            id,
            stale_version,
            &secret,
            (NOW, &snap),
            Some((NOW, "chromium")),
        )
        .unwrap_err();
    assert!(matches!(err, ConnectionError::Changed));
    assert_eq!(vault.slot_count(), 0);
    assert!(db.browser_profile(id)?.is_none());
    assert_eq!(db.version(id)?, initial_version);

    db.put_snapshot(id, initial_version, NOW + 100, &snap)?;
    let err = db
        .store_browser_session(
            &write,
            id,
            initial_version,
            &secret,
            (NOW, &snap),
            Some((NOW, "chromium")),
        )
        .unwrap_err();
    assert!(matches!(err, ConnectionError::Changed));
    assert_eq!(vault.slot_count(), 0);
    assert!(db.browser_profile(id)?.is_none());
    assert_eq!(db.version(id)?, initial_version);
    Ok(())
}

#[tokio::test]
async fn shutdown_terminates_surviving_grandchild_in_process_group() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let bin_dir = TempDir::new()?;
    let pid_file = bin_dir.path().join("grandchild.pid");
    let stub = bin_dir.path().join("chromium");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nsleep 60 </dev/null >/dev/null 2>&1 3<&- 4>&- &\nprintf '%s' \"$!\" > \"{}\"\nexit 17\n",
            pid_file.display()
        ),
    )?;
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))?;
    let launcher = SystemBrowserLauncher::with_path_only(bin_dir.path().to_path_buf());
    let service = make_login(&path, clock, vault, launcher);
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Pgrp", "org-pgrp")
        })
        .await?;
    let cancel = CancellationToken::new();
    let err = service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));

    let pid_raw: i32 = std::fs::read_to_string(&pid_file)?.trim().parse()?;
    let grandchild = rustix::process::Pid::from_raw(pid_raw).ok_or("invalid grandchild pid")?;
    assert!(
        rustix::process::test_kill_process(grandchild).is_err(),
        "grandchild pid {pid_raw} survived browser process-group shutdown"
    );
    Ok(())
}

#[tokio::test]
async fn mismatch_note_and_error_sanitize_terminal_control_sequences() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let evil_org = "org-evil\x1b]52;c;AAAA\x07";
    let mismatch_frame = CdpFrame {
        page: PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading...".to_owned(),
        },
        events: vec![(
            "Network.requestWillBeSent".to_owned(),
            json!({
                "requestId": "req-evil",
                "request": {
                    "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                    "headers": {"OpenAI-Organization": evil_org}
                }
            }),
        )],
        bodies: Vec::new(),
    };
    let frames = Arc::new(Mutex::new(VecDeque::from([
        mismatch_frame.clone(),
        openai_ready_frame("org-expected", 50.0),
    ])));
    let (pipe, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&pipe)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                "Sanitize",
                "org-expected",
            )
        })
        .await?;
    let cancel = CancellationToken::new();
    let (notes_tx, mut notes_rx) = mpsc::channel(16);
    service
        .capture_browser_account(
            id,
            Some(CaptureMode::InteractiveLogin),
            Some(notes_tx),
            &cancel,
        )
        .await?;

    let mut notes = Vec::new();
    while let Ok(note) = notes_rx.try_recv() {
        notes.push(note);
    }
    let mismatch_note = notes
        .iter()
        .find(|n| n.contains("org-evil"))
        .ok_or("missing mismatch note")?;
    assert!(
        !mismatch_note.chars().any(|c| c.is_control() && c != '\n'),
        "control sequence leaked into mismatch note: {mismatch_note:?}"
    );

    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.push_back(mismatch_frame);
    }
    let headless_err = service
        .capture_browser_account(id, Some(CaptureMode::Headless), None, &cancel)
        .await
        .unwrap_err();
    let LoginError::BrowserCapture(BrowserCaptureError::AuthRequired(message)) = headless_err
    else {
        return Err(
            format!("expected AuthRequired on headless mismatch, got {headless_err:?}").into(),
        );
    };
    assert!(
        message.contains("org-evil"),
        "expected sanitized org-evil in headless error: {message:?}"
    );
    assert!(
        !message.chars().any(|c| c.is_control() && c != '\n'),
        "control sequence leaked into headless auth error: {message:?}"
    );
    Ok(())
}

#[tokio::test]
async fn socks5h_proxy_is_normalized_to_socks5_for_chromium_argv() -> Result<()> {
    assert_eq!(
        jackin_usage::browser_capture::profile::validate_proxy_url("socks5h://127.0.0.1:9050")?,
        "socks5://127.0.0.1:9050"
    );
    assert!(matches!(
        jackin_usage::browser_capture::profile::validate_proxy_url(
            "socks5h://user:pass@127.0.0.1:9050"
        ),
        Err(BrowserCaptureError::UnsupportedProxy)
    ));

    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-proxy",
        10.0,
    )])));
    let (pipe, _) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&pipe)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            let write = jackin_core::CriticalWrite::begin();
            db.set_proxy(
                &write,
                Some(&jackin_core::SecretBytes::new(
                    b"socks5h://127.0.0.1:9050".to_vec(),
                )),
            )?;
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Proxy", "org-proxy")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    let argv = std::fs::read_to_string(&stub.argv_log)?;
    assert!(
        argv.contains("--proxy-server=socks5://127.0.0.1:9050"),
        "expected normalized socks5 proxy flag in argv: {argv}"
    );
    assert!(
        !argv.contains("socks5h://"),
        "socks5h scheme must not be passed to Chromium: {argv}"
    );
    Ok(())
}

#[tokio::test]
async fn interactive_login_maps_closed_pipe_and_emits_auth_note_on_billing_host() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let close_bin = TempDir::new()?;
    let close_stub = close_bin.path().join("chromium");
    std::fs::write(&close_stub, "#!/bin/sh\nexec 4>&-\nexit 0\n")?;
    std::fs::set_permissions(&close_stub, std::fs::Permissions::from_mode(0o755))?;
    let close_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::with_path_only(close_bin.path().to_path_buf()),
    );
    let id = close_service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Closed", "org-note")
        })
        .await?;
    let cancel = CancellationToken::new();
    let closed_err = close_service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    let LoginError::BrowserCapture(BrowserCaptureError::Protocol(message)) = closed_err else {
        return Err(format!("expected Protocol error, got {closed_err:?}").into());
    };
    assert_eq!(message, "browser window was closed before sign-in finished");

    let unverified_frame = CdpFrame {
        page: PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\n$100.00".to_owned(),
        },
        events: Vec::new(),
        bodies: Vec::new(),
    };
    let frames = Arc::new(Mutex::new(VecDeque::from([
        unverified_frame.clone(),
        unverified_frame,
        openai_ready_frame("org-note", 100.0),
    ])));
    let (pipe, _) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&pipe)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let (tx, mut rx) = mpsc::channel(16);
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), Some(tx), &cancel)
        .await?;
    let mut notes = Vec::new();
    while let Ok(note) = rx.try_recv() {
        notes.push(note);
    }
    let auth_notes: Vec<&String> = notes
        .iter()
        .filter(|note| note.contains("organization identity could not be verified"))
        .collect();
    assert_eq!(auth_notes.len(), 1, "{notes:?}");
    Ok(())
}

#[derive(Default)]
struct WsRecorder {
    created_targets: Mutex<Vec<String>>,
    closed_targets: Mutex<Vec<String>>,
    browser_close_called: Mutex<bool>,
}

async fn handle_ws_cdp_eval(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    session_id: Option<&str>,
    expr: &str,
    frames: &Mutex<VecDeque<CdpFrame>>,
    current_frame: &mut Option<CdpFrame>,
) -> Value {
    if expr.contains("window.localStorage") {
        return json!({
            "result": {
                "type": "object",
                "value": {
                    "origin": "https://platform.openai.com",
                    "entries": [["oai-org", "org-ws"]]
                }
            }
        });
    }
    let Some(frame) = next_frame(frames) else {
        return json!({"result": {"type": "object", "value": {"url": "about:blank", "title": "", "text": ""}}});
    };
    for (ev_method, ev_params) in &frame.events {
        let ev = json!({
            "method": ev_method,
            "params": ev_params,
            "sessionId": session_id.unwrap_or("ws-session-1"),
        });
        let _sent = ws.send(Message::Text(ev.to_string().into())).await;
    }
    let page_val = json!({
        "url": frame.page.url,
        "title": frame.page.title,
        "text": frame.page.text,
    });
    *current_frame = Some(frame);
    json!({"result": {"type": "object", "value": page_val}})
}

async fn serve_ws_cdp_connection(
    stream: tokio::net::TcpStream,
    frames: Arc<Mutex<VecDeque<CdpFrame>>>,
    rec: Arc<WsRecorder>,
    target_seq: Arc<std::sync::atomic::AtomicU64>,
) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let mut current_frame: Option<CdpFrame> = None;
    while let Some(Ok(msg)) = ws.next().await {
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(req) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let id = req["id"].as_u64().unwrap_or(0);
        let method = req["method"].as_str().unwrap_or_default();
        let session_id = req["sessionId"].as_str().map(str::to_owned);
        if method == "Browser.close" {
            *rec.browser_close_called
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            let resp = json!({"id": id, "result": {}});
            let _sent = ws.send(Message::Text(resp.to_string().into())).await;
            break;
        }
        let result = match method {
            "Target.createTarget" => {
                let next = target_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let tid = format!("attached-tab-{next}");
                rec.created_targets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(tid.clone());
                json!({"targetId": tid})
            }
            "Target.closeTarget" => {
                if let Some(tid) = req["params"]["targetId"].as_str() {
                    rec.closed_targets
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(tid.to_owned());
                }
                json!({"success": true})
            }
            "Target.attachToTarget" => json!({"sessionId": "ws-session-1"}),
            "Page.navigate" => json!({"frameId": "ws-main-1"}),
            "Network.getAllCookies" => json!({
                "cookies": [
                    {
                        "name": "__Host-next-auth.csrf-token",
                        "value": "host-csrf-secret",
                        "domain": "platform.openai.com",
                        "path": "/",
                        "httpOnly": true,
                        "secure": true
                    },
                    {
                        "name": "__Secure-next-auth.session-token",
                        "value": "session-secret",
                        "domain": ".openai.com",
                        "path": "/",
                        "httpOnly": true,
                        "secure": true
                    }
                ]
            }),
            "Runtime.evaluate" => {
                let expr = req["params"]["expression"].as_str().unwrap_or_default();
                handle_ws_cdp_eval(
                    &mut ws,
                    session_id.as_deref(),
                    expr,
                    &frames,
                    &mut current_frame,
                )
                .await
            }
            "Network.getResponseBody" => {
                let req_id = req["params"]["requestId"].as_str().unwrap_or_default();
                let body = current_frame
                    .as_ref()
                    .and_then(|f| {
                        f.bodies
                            .iter()
                            .find(|(k, _)| k == req_id)
                            .map(|(_, v)| v.clone())
                    })
                    .unwrap_or_default();
                json!({"body": body, "base64Encoded": false})
            }
            _ => json!({}),
        };
        let resp = json!({"id": id, "result": result});
        if ws
            .send(Message::Text(resp.to_string().into()))
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn spawn_ws_cdp_server(
    frames: Arc<Mutex<VecDeque<CdpFrame>>>,
) -> Result<(u16, String, Arc<WsRecorder>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let ws_path = "/devtools/browser/test-browser-id".to_owned();
    let recorder = Arc::new(WsRecorder::default());
    let rec = Arc::clone(&recorder);
    tokio::spawn(async move {
        let target_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_ws_cdp_connection(
                stream,
                Arc::clone(&frames),
                Arc::clone(&rec),
                Arc::clone(&target_seq),
            ));
        }
    });
    Ok((port, ws_path, recorder))
}

#[tokio::test]
async fn websocket_attach_creates_and_closes_only_temporary_tab_without_closing_browser()
-> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let port_file = temp.path().join("DevToolsActivePort");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-ws", 250.0,
    )])));
    let (port, ws_path, recorder) = spawn_ws_cdp_server(Arc::clone(&frames)).await?;
    std::fs::write(&port_file, format!("{port}\n{ws_path}\n"))?;
    std::fs::set_permissions(&port_file, std::fs::Permissions::from_mode(0o600))?;

    let launcher = SystemBrowserLauncher::default().with_devtools_active_port(port_file.clone());
    let service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        launcher.clone(),
    );
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "WS Attach", "org-ws")
        })
        .await?;

    let cancel = CancellationToken::new();
    let mode = service
        .capture_browser_account(id, Some(CaptureMode::AttachExisting), None, &cancel)
        .await?;
    assert_eq!(mode, CaptureMode::AttachExisting);
    assert_eq!(
        recorder
            .created_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["attached-tab-1"]
    );
    assert_eq!(
        recorder
            .closed_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["attached-tab-1"]
    );
    assert!(
        !*recorder
            .browser_close_called
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    );

    let snap = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap["resources"]["platformCredits"]["available"], 25000.0);

    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }
    let cancel_err_tok = CancellationToken::new();
    let cancel_trigger = cancel_err_tok.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        cancel_trigger.cancel();
    });
    let err = service
        .capture_browser_account(id, Some(CaptureMode::AttachExisting), None, &cancel_err_tok)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LoginError::BrowserCapture(BrowserCaptureError::Cancelled)
    ));
    assert_eq!(
        recorder
            .closed_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["attached-tab-1", "attached-tab-2"]
    );
    assert!(
        !*recorder
            .browser_close_called
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    );
    Ok(())
}

#[tokio::test]
async fn host_prefix_cookie_restore_uses_url_instead_of_domain() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-host", 40.0,
    )])));
    let (ws_url, recorder) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, clock, Arc::clone(&vault), stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "HostCookie", "org-host")
        })
        .await?;
    let version = service.open_registry()?.version(id)?;
    let session = BrowserSessionState {
        cookies: vec![
            CdpCookie {
                name: "__Host-next-auth.csrf-token".to_owned(),
                value: "csrf-val".to_owned(),
                domain: "platform.openai.com".to_owned(),
                path: "/".to_owned(),
                expires: None,
                http_only: true,
                secure: false,
                same_site: Some("Lax".to_owned()),
            },
            CdpCookie {
                name: "__Secure-next-auth.session-token".to_owned(),
                value: "sess-val".to_owned(),
                domain: ".openai.com".to_owned(),
                path: "/".to_owned(),
                expires: None,
                http_only: true,
                secure: true,
                same_site: None,
            },
        ],
        storage: None,
    };
    let secret = jackin_core::SecretBytes::new(serde_json::to_vec(&session)?);
    let mut db = service.open_registry()?;
    db.store_browser_session(
        &jackin_core::CriticalWrite::begin(),
        id,
        version,
        &secret,
        (
            NOW - 60,
            &json!({"source": "browser-snapshot", "resources": {}}),
        ),
        Some((NOW - 60, "chromium")),
    )?;
    drop(db);

    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::Headless), None, &cancel)
        .await?;

    let restored = recorder
        .set_cookies
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let host_cookie = restored
        .iter()
        .find(|c| c["name"] == "__Host-next-auth.csrf-token")
        .ok_or("missing __Host- cookie")?;
    assert_eq!(host_cookie["url"], "https://platform.openai.com/");
    assert_eq!(host_cookie["secure"], true);
    assert!(
        host_cookie.get("domain").is_none(),
        "__Host- cookie must not specify domain: {host_cookie:?}"
    );
    let regular = restored
        .iter()
        .find(|c| c["name"] == "__Secure-next-auth.session-token")
        .ok_or("missing regular cookie")?;
    assert_eq!(regular["domain"], ".openai.com");
    Ok(())
}

#[tokio::test]
async fn short_profile_path_and_bounded_stderr_diagnostic_on_crash() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let crash_bin = TempDir::new()?;
    let crash_stub = crash_bin.path().join("chromium");
    std::fs::write(
        &crash_stub,
        "#!/bin/sh\nprintf '%04500d' 0 >&2\nprintf 'FATAL_TAIL\\033[31m_REASON\\033[0m\\n' >&2\nexit 17\n",
    )?;
    std::fs::set_permissions(&crash_stub, std::fs::Permissions::from_mode(0o755))?;
    let service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::with_path_only(crash_bin.path().to_path_buf()),
    );
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Crash", "org-crash")
        })
        .await?;
    let ver = service.open_registry()?.version(id)?;
    let secret =
        jackin_core::SecretBytes::new(serde_json::to_vec(&BrowserSessionState::default())?);
    service.open_registry()?.store_browser_session(
        &jackin_core::CriticalWrite::begin(),
        id,
        ver,
        &secret,
        (
            NOW - 60,
            &json!({"source": "browser-snapshot", "resources": {}}),
        ),
        Some((NOW - 60, "chromium")),
    )?;
    let cancel = CancellationToken::new();
    let err = service
        .capture_browser_account(id, Some(CaptureMode::Headless), None, &cancel)
        .await
        .unwrap_err();
    let LoginError::BrowserCapture(BrowserCaptureError::Protocol(msg)) = err else {
        return Err(format!("expected Protocol error, got {err:?}").into());
    };
    assert!(msg.contains("FATAL_TAIL"), "{msg:?}");
    assert!(
        msg.len() <= 4300,
        "stderr tail must be bounded: {}",
        msg.len()
    );
    assert!(!msg.contains('\x1b'), "control sequence leaked: {msg:?}");

    let eof_bin = TempDir::new()?;
    let eof_stub = eof_bin.path().join("chromium");
    std::fs::write(
        &eof_stub,
        "#!/bin/sh\nsleep 0.05\nprintf 'SingletonLock_error\\n' >&2\nexec 4>&-\nexit 1\n",
    )?;
    std::fs::set_permissions(&eof_stub, std::fs::Permissions::from_mode(0o755))?;
    let eof_service = make_login(
        &path,
        clock,
        vault,
        SystemBrowserLauncher::with_path_only(eof_bin.path().to_path_buf()),
    );
    let eof_err = eof_service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    let LoginError::BrowserCapture(BrowserCaptureError::Protocol(eof_msg)) = eof_err else {
        return Err(format!("expected Protocol error, got {eof_err:?}").into());
    };
    assert!(eof_msg.contains("SingletonLock_error"), "{eof_msg:?}");
    Ok(())
}

async fn eval_multi_target_popup(
    tx: &mut Sender,
    sid: Option<&str>,
    popup_attached: &mut bool,
) -> Value {
    if sid == Some("root-session-1") && !*popup_attached {
        *popup_attached = true;
        let attach_ev = json!({
            "method": "Target.attachedToTarget",
            "sessionId": "root-session-1",
            "params": {
                "sessionId": "popup-session-1",
                "targetInfo": {
                    "targetId": "popup-target-1",
                    "type": "page",
                    "openerId": "root-target-1"
                },
                "waitingForDebugger": false
            }
        });
        let _sent = send_pipe_json(tx, &attach_ev).await;
    } else if sid == Some("root-session-1") {
        for ev in [
            json!({
                "method": "Network.requestWillBeSent",
                "sessionId": "popup-session-1",
                "params": {
                    "requestId": "popup-req-1",
                    "request": {
                        "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                        "headers": {"OpenAI-Organization": "org-popup"}
                    }
                }
            }),
            json!({
                "method": "Network.responseReceived",
                "sessionId": "popup-session-1",
                "params": {"requestId": "popup-req-1", "response": {"status": 200}}
            }),
            json!({
                "method": "Network.loadingFinished",
                "sessionId": "popup-session-1",
                "params": {"requestId": "popup-req-1"}
            }),
        ] {
            let _sent = send_pipe_json(tx, &ev).await;
        }
    }
    json!({
        "result": {
            "type": "object",
            "value": {
                "url": "https://platform.openai.com/settings/organization/billing/overview",
                "title": "Billing",
                "text": "Loading..."
            }
        }
    })
}

async fn eval_multi_target_oopif(
    tx: &mut Sender,
    sid: Option<&str>,
    oopif_attached: &mut bool,
) -> Value {
    if sid == Some("oopif-session-1") {
        return json!({
            "result": {
                "type": "object",
                "value": {
                    "url": "https://console.cloud.google.com/m/billing/widget",
                    "title": "",
                    "text": "Free Trial credit remaining\nSGD 250.00\n15 days remaining"
                }
            }
        });
    }
    if !*oopif_attached {
        *oopif_attached = true;
        let attach_ev = json!({
            "method": "Target.attachedToTarget",
            "sessionId": "root-session-1",
            "params": {
                "sessionId": "oopif-session-1",
                "targetInfo": {
                    "targetId": "oopif-target-1",
                    "type": "iframe"
                },
                "waitingForDebugger": false
            }
        });
        let _sent = send_pipe_json(tx, &attach_ev).await;
    }
    json!({
        "result": {
            "type": "object",
            "value": {
                "url": "https://console.cloud.google.com/billing/012345-ABCDEF-678901",
                "title": "Billing",
                "text": ""
            }
        }
    })
}

async fn serve_multi_target_pipe_session(
    mut rx: Receiver,
    mut tx: Sender,
    auto_attach_sessions: &Mutex<Vec<String>>,
    body_sessions: &Mutex<Vec<(String, String)>>,
    scenario: &Mutex<u8>,
) {
    let mut buf = Vec::new();
    let mut popup_attached = false;
    let mut oopif_attached = false;
    while let Some(req) = read_pipe_json(&mut rx, &mut buf).await {
        let id = req["id"].as_u64().unwrap_or(0);
        let method = req["method"].as_str().unwrap_or_default();
        let sid = req["sessionId"].as_str().map(str::to_owned);
        let mode = *scenario
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if method == "Browser.close" {
            let resp = json!({"id": id, "result": {}});
            let _sent = send_pipe_json(&mut tx, &resp).await;
            break;
        }
        let result = match method {
            "Target.createTarget" => json!({"targetId": "root-target-1"}),
            "Target.attachToTarget" => json!({"sessionId": "root-session-1"}),
            "Target.setAutoAttach" => {
                if let Some(s) = &sid {
                    auto_attach_sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(s.clone());
                }
                json!({})
            }
            "Page.navigate" => json!({"frameId": "main-frame-1"}),
            "Network.getAllCookies" => json!({"cookies": []}),
            "Network.getResponseBody" => {
                let req_id = req["params"]["requestId"].as_str().unwrap_or_default();
                body_sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((sid.clone().unwrap_or_default(), req_id.to_owned()));
                let body = if req_id == "popup-req-1" {
                    json!({"total_available": 65.0}).to_string()
                } else {
                    "{}".to_owned()
                };
                json!({"body": body, "base64Encoded": false})
            }
            "Runtime.evaluate" => {
                let expr = req["params"]["expression"].as_str().unwrap_or_default();
                if expr.contains("window.localStorage") {
                    json!({"result": {"type": "object", "value": Value::Null}})
                } else if mode == 0 {
                    eval_multi_target_popup(&mut tx, sid.as_deref(), &mut popup_attached).await
                } else {
                    eval_multi_target_oopif(&mut tx, sid.as_deref(), &mut oopif_attached).await
                }
            }
            _ => json!({}),
        };
        let resp = json!({"id": id, "result": result});
        if send_pipe_json(&mut tx, &resp).await.is_err() {
            break;
        }
    }
}

async fn spawn_multi_target_pipe_server(
    mode: u8,
) -> Result<(
    PipeEndpoint,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<(String, String)>>>,
)> {
    let fifo_dir = TempDir::new()?;
    let to_server = fifo_dir.path().join("to_server.fifo");
    let from_server = fifo_dir.path().join("from_server.fifo");
    let status = tokio::process::Command::new("mkfifo")
        .arg(&to_server)
        .arg(&from_server)
        .spawn()?
        .wait()
        .await?;
    assert!(status.success());

    let auto_attach_sessions = Arc::new(Mutex::new(Vec::<String>::new()));
    let auto_attach_clone = Arc::clone(&auto_attach_sessions);
    let body_sessions = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let body_sessions_clone = Arc::clone(&body_sessions);
    let scenario = Mutex::new(mode);

    let to_clone = to_server.clone();
    let from_clone = from_server.clone();
    tokio::spawn(async move {
        let Ok(rx) = OpenOptions::new().open_receiver(&to_clone) else {
            return;
        };
        let Some(tx) = wait_for_pipe_sender(&from_clone).await else {
            return;
        };
        serve_multi_target_pipe_session(
            rx,
            tx,
            &auto_attach_clone,
            &body_sessions_clone,
            &scenario,
        )
        .await;
    });

    Ok((
        PipeEndpoint {
            _fifo_dir: fifo_dir,
            to_server,
            from_server,
        },
        auto_attach_sessions,
        body_sessions,
    ))
}

#[tokio::test]
async fn multi_target_auto_attach_captures_oauth_popup_and_gcp_oopif() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let (popup_pipe, auto_attach_sessions, body_sessions) =
        spawn_multi_target_pipe_server(0).await?;
    let popup_stub = write_chromium_stub(&popup_pipe)?;
    let popup_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        popup_stub.launcher.clone(),
    );

    let openai_id = popup_service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Popup", "org-popup")
        })
        .await?;
    let cancel = CancellationToken::new();
    popup_service
        .capture_browser_account(
            openai_id,
            Some(CaptureMode::InteractiveLogin),
            None,
            &cancel,
        )
        .await?;
    let snap = popup_service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == openai_id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing popup snapshot")?;
    assert_eq!(snap["resources"]["platformCredits"]["available"], 6500.0);
    assert!(
        auto_attach_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&"popup-session-1".to_owned())
    );
    assert!(
        body_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&("popup-session-1".to_owned(), "popup-req-1".to_owned()))
    );

    let (oopif_pipe, _, _) = spawn_multi_target_pipe_server(1).await?;
    let oopif_stub = write_chromium_stub(&oopif_pipe)?;
    let oopif_service = make_login(&path, clock, vault, oopif_stub.launcher.clone());
    let gcp_id = oopif_service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::GoogleCloudBilling,
                "OOPIF",
                "012345-ABCDEF-678901",
            )
        })
        .await?;
    oopif_service
        .capture_browser_account(gcp_id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    let gcp_snap = oopif_service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == gcp_id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing oopif snapshot")?;
    assert_eq!(gcp_snap["resources"]["cloudCredits"]["available"], 25000.0);
    assert_eq!(gcp_snap["resources"]["cloudCredits"]["currency"], "SGD");
    Ok(())
}

#[test]
fn openai_multi_org_non_default_and_billing_organization_endpoints() -> Result<()> {
    let page_without_org_in_text = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\n$88.50\nAuto-recharge is off".to_owned(),
    };
    let orgs_resp = CapturedResponse {
        url: "https://api.openai.com/v1/organizations".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "data": [
                {"id": "org-personal", "is_default": true},
                {"id": "org-work", "is_default": false}
            ]
        })
        .to_string(),
    };
    let me_resp = CapturedResponse {
        url: "https://api.openai.com/v1/me".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "default_org": "org-personal",
            "orgs": {
                "data": [
                    {"id": "org-personal", "is_default": true},
                    {"id": "org-work", "is_default": false}
                ]
            }
        })
        .to_string(),
    };
    let org_detail_resp = CapturedResponse {
        url: "https://api.openai.com/v1/organization".to_owned(),
        status: 200,
        request_org_header: Some("org-work".to_owned()),
        body: json!({"id": "org-work", "object": "organization"}).to_string(),
    };
    let billing_resp = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_summary".to_owned(),
        status: 200,
        request_org_header: Some("org-work".to_owned()),
        body: json!({"total_available": 88.50}).to_string(),
    };

    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-work",
        &page_without_org_in_text,
        &[
            orgs_resp.clone(),
            me_resp.clone(),
            org_detail_resp,
            billing_resp,
        ],
        &["org-work".to_owned()],
        NOW,
    ) else {
        return Err("expected Ready for non-default member org without org id in innerText".into());
    };
    let parsed: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(parsed["identity"], "org-work");
    assert_eq!(parsed["balance"]["available_minor"], 8850.0);

    assert!(matches!(
        extract_openai_platform(
            "org-work",
            &page_without_org_in_text,
            &[orgs_resp.clone(), me_resp.clone()],
            &[],
            NOW,
        ),
        ExtractOutcome::Pending
    ));

    let headerless_billing = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"total_available": 10.0}).to_string(),
    };
    assert!(matches!(
        extract_openai_platform(
            "org-work",
            &page_without_org_in_text,
            &[orgs_resp.clone(), me_resp.clone(), headerless_billing],
            &[],
            NOW,
        ),
        ExtractOutcome::Pending
    ));

    let dom_default_org_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "org-personal\nCredit balance\n$10.00".to_owned(),
    };
    assert!(matches!(
        extract_openai_platform(
            "org-work",
            &dom_default_org_page,
            &[orgs_resp.clone(), me_resp.clone()],
            &[],
            NOW,
        ),
        ExtractOutcome::IdentityMismatch { observed } if observed == "org-personal"
    ));

    let dom_work_org_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "org-work\nCredit balance\n$88.50".to_owned(),
    };
    assert!(matches!(
        extract_openai_platform(
            "org-work",
            &dom_work_org_page,
            &[orgs_resp, me_resp],
            &[],
            NOW,
        ),
        ExtractOutcome::Ready(_)
    ));
    Ok(())
}

#[test]
fn openai_multi_org_single_member_outsider_and_wrong_header_checks() -> Result<()> {
    let page_without_org_in_text = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\n$88.50\nAuto-recharge is off".to_owned(),
    };
    let orgs_resp = CapturedResponse {
        url: "https://api.openai.com/v1/organizations".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "data": [
                {"id": "org-personal", "is_default": true},
                {"id": "org-work", "is_default": false}
            ]
        })
        .to_string(),
    };
    let me_resp = CapturedResponse {
        url: "https://api.openai.com/v1/me".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "default_org": "org-personal",
            "orgs": {
                "data": [
                    {"id": "org-personal", "is_default": true},
                    {"id": "org-work", "is_default": false}
                ]
            }
        })
        .to_string(),
    };
    let dom_work_org_page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "org-work\nCredit balance\n$88.50".to_owned(),
    };

    let single_org_resp = CapturedResponse {
        url: "https://api.openai.com/v1/organizations".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"data": [{"id": "org-only", "is_default": true}]}).to_string(),
    };
    assert!(matches!(
        extract_openai_platform(
            "org-only",
            &page_without_org_in_text,
            &[single_org_resp],
            &[],
            NOW,
        ),
        ExtractOutcome::Ready(_)
    ));

    let single_org_path_resp = CapturedResponse {
        url: "https://api.openai.com/v1/organizations/org-work".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"id": "org-work", "object": "organization"}).to_string(),
    };
    let headerless_billing = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"total_available": 50.0}).to_string(),
    };
    assert!(matches!(
        extract_openai_platform(
            "org-work",
            &page_without_org_in_text,
            &[
                orgs_resp.clone(),
                single_org_path_resp.clone(),
                headerless_billing.clone(),
            ],
            &[],
            NOW,
        ),
        ExtractOutcome::Ready(_)
    ));
    assert!(matches!(
        extract_openai_platform(
            "org-personal",
            &page_without_org_in_text,
            &[orgs_resp.clone(), single_org_path_resp, headerless_billing],
            &[],
            NOW,
        ),
        ExtractOutcome::Pending
    ));

    assert!(matches!(
        extract_openai_platform(
            "org-personal",
            &dom_work_org_page,
            &[orgs_resp.clone(), me_resp],
            &[],
            NOW,
        ),
        ExtractOutcome::IdentityMismatch { observed } if observed == "org-work"
    ));

    assert!(matches!(
        extract_openai_platform(
            "org-outsider",
            &page_without_org_in_text,
            std::slice::from_ref(&orgs_resp),
            &[],
            NOW,
        ),
        ExtractOutcome::IdentityMismatch { .. }
    ));

    let wrong_billing_header = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-personal".to_owned()),
        body: json!({"total_available": 10.0}).to_string(),
    };
    assert!(matches!(
        extract_openai_platform(
            "org-work",
            &page_without_org_in_text,
            &[orgs_resp, wrong_billing_header],
            &[],
            NOW,
        ),
        ExtractOutcome::IdentityMismatch { observed } if observed == "org-personal"
    ));
    Ok(())
}

#[test]
fn openai_partial_me_default_org_allows_explicit_active_org_match() -> Result<()> {
    let page = PageSnapshot {
        url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
        title: "Billing".to_owned(),
        text: "Credit balance\n$42.00".to_owned(),
    };
    let partial_me = CapturedResponse {
        url: "https://api.openai.com/v1/me".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"default_org": "org-personal"}).to_string(),
    };
    let scoped_grants = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: Some("org-work".to_owned()),
        body: json!({"total_available": 42.0}).to_string(),
    };
    let ExtractOutcome::Ready(bytes) = extract_openai_platform(
        "org-work",
        &page,
        &[partial_me.clone(), scoped_grants],
        &["org-work".to_owned()],
        NOW,
    ) else {
        return Err("expected Ready when OpenAI-Organization explicitly matches org-work".into());
    };
    let parsed: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(parsed["identity"], "org-work");
    assert_eq!(parsed["balance"]["available_minor"], 4200.0);

    let headerless_grants = CapturedResponse {
        url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({"total_available": 42.0}).to_string(),
    };
    assert!(matches!(
        extract_openai_platform(
            "org-work",
            &page,
            &[partial_me, headerless_grants],
            &[],
            NOW,
        ),
        ExtractOutcome::IdentityMismatch { observed } if observed == "org-personal"
    ));
    Ok(())
}

#[tokio::test]
async fn gcp_nested_proto_money_and_headless_redirect_grace() -> Result<()> {
    let gcp_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Loading...".to_owned(),
    };
    let nested_money_resp = CapturedResponse {
        url: "https://cloudbilling.clients6.google.com/v1/billingAccounts/012345-ABCDEF-678901/credits"
            .to_owned(),
        status: 200,
        request_org_header: None,
        body: format!(
            ")]}}'\n{}",
            json!({
                "billingAccountName": "billingAccounts/012345-ABCDEF-678901",
                "summary": {
                    "usedAmount": {"currencyCode": "USD", "units": "99", "nanos": 0},
                    "remainingAmount": {"currencyCode": "USD", "units": "300", "nanos": 500_000_000}
                },
                "freeTrial": {
                    "isFreeTrial": true,
                    "expirationTime": "2027-06-01T00:00:00Z"
                }
            })
        ),
    };
    let ExtractOutcome::Ready(bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[nested_money_resp], NOW)
    else {
        return Err("expected nested proto Money GCP extraction".into());
    };
    let parsed: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(parsed["balance"]["available_minor"], 30050.0);
    assert_eq!(parsed["balance"]["currency"], "USD");
    assert_eq!(parsed["trial_active"], true);
    assert!(parsed["balance"]["expires_at"].as_i64().is_some());

    let array_money_resp = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "credits": [
                {"remainingBalance": {"currencyCode": "EUR", "units": "100", "nanos": 250_000_000}},
                {"remainingBalance": {"currencyCode": "EUR", "units": "50", "nanos": 750_000_000}}
            ]
        })
        .to_string(),
    };
    let ExtractOutcome::Ready(arr_bytes) =
        extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[array_money_resp], NOW)
    else {
        return Err("expected array nested proto Money GCP extraction".into());
    };
    let arr_parsed: Value = serde_json::from_slice(&arr_bytes)?;
    assert_eq!(arr_parsed["balance"]["available_minor"], 15100.0);
    assert_eq!(arr_parsed["balance"]["currency"], "EUR");

    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([
        CdpFrame {
            page: PageSnapshot {
                url: "https://console.cloud.google.com/welcome?hl=en".to_owned(),
                title: "Welcome".to_owned(),
                text: "Redirecting...".to_owned(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        },
        CdpFrame {
            page: PageSnapshot {
                url: "https://console.cloud.google.com/billing".to_owned(),
                title: "Billing".to_owned(),
                text: "Loading billing account...".to_owned(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        },
        CdpFrame {
            page: PageSnapshot {
                url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
                title: "Billing".to_owned(),
                text: "Cloud credit balance\nUSD 125.00".to_owned(),
            },
            events: Vec::new(),
            bodies: Vec::new(),
        },
    ])));
    let (pipe, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&pipe)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let gcp_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::GoogleCloudBilling,
                "Grace",
                "012345-ABCDEF-678901",
            )
        })
        .await?;
    let version = service.open_registry()?.version(gcp_id)?;
    let secret =
        jackin_core::SecretBytes::new(serde_json::to_vec(&BrowserSessionState::default())?);
    service.open_registry()?.store_browser_session(
        &jackin_core::CriticalWrite::begin(),
        gcp_id,
        version,
        &secret,
        (
            NOW - 60,
            &json!({"source": "browser-snapshot", "resources": {}}),
        ),
        Some((NOW - 60, "chromium")),
    )?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(gcp_id, Some(CaptureMode::Headless), None, &cancel)
        .await?;
    let gcp_snap = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == gcp_id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing grace snapshot")?;
    assert_eq!(gcp_snap["resources"]["cloudCredits"]["available"], 12500.0);
    Ok(())
}

#[tokio::test]
async fn same_second_browser_capture_and_refresh_succeeds() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-same", 10.0,
    )])));
    let (pipe, _) = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let stub = write_chromium_stub(&pipe)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "SameSec", "org-same")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    {
        let mut guard = frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
        guard.push_back(openai_ready_frame("org-same", 22.5));
    }
    service
        .capture_browser_account(id, Some(CaptureMode::Headless), None, &cancel)
        .await?;
    let snap = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap["resources"]["platformCredits"]["available"], 2250.0);
    Ok(())
}

#[tokio::test]
async fn headless_gcp_redirect_grace_expires_to_auth_required() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([CdpFrame {
        page: PageSnapshot {
            url: "https://console.cloud.google.com/billing".to_owned(),
            title: "Billing".to_owned(),
            text: "Select a billing account".to_owned(),
        },
        events: Vec::new(),
        bodies: Vec::new(),
    }])));
    let (pipe, _) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&pipe)?;
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let gcp_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::GoogleCloudBilling,
                "Picker",
                "012345-ABCDEF-678901",
            )
        })
        .await?;
    let version = service.open_registry()?.version(gcp_id)?;
    let secret =
        jackin_core::SecretBytes::new(serde_json::to_vec(&BrowserSessionState::default())?);
    service.open_registry()?.store_browser_session(
        &jackin_core::CriticalWrite::begin(),
        gcp_id,
        version,
        &secret,
        (
            NOW - 60,
            &json!({"source": "browser-snapshot", "resources": {}}),
        ),
        Some((NOW - 60, "chromium")),
    )?;
    let cancel = CancellationToken::new();
    let err = service
        .capture_browser_account(gcp_id, Some(CaptureMode::Headless), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LoginError::BrowserCapture(BrowserCaptureError::AuthRequired(_))
    ));
    Ok(())
}

#[tokio::test]
async fn host_prefix_cookie_restore_rejects_malformed_domains_and_paths() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-host-neg",
        15.0,
    )])));
    let (ws_url, recorder) = spawn_fake_cdp_server(frames).await?;
    let stub = write_chromium_stub(&ws_url)?;
    let service = make_login(&path, clock, Arc::clone(&vault), stub.launcher.clone());
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                "HostNeg",
                "org-host-neg",
            )
        })
        .await?;
    let version = service.open_registry()?.version(id)?;
    let session = BrowserSessionState {
        cookies: vec![
            CdpCookie {
                name: "__Host-evil-slash".to_owned(),
                value: "bad-1".to_owned(),
                domain: "evil.com/.openai.com".to_owned(),
                path: "/".to_owned(),
                expires: None,
                http_only: true,
                secure: true,
                same_site: None,
            },
            CdpCookie {
                name: "__Host-evil-hash".to_owned(),
                value: "bad-2".to_owned(),
                domain: "evil.com#.openai.com".to_owned(),
                path: "/".to_owned(),
                expires: None,
                http_only: true,
                secure: true,
                same_site: None,
            },
            CdpCookie {
                name: "__Host-leading-dot".to_owned(),
                value: "bad-3".to_owned(),
                domain: ".platform.openai.com".to_owned(),
                path: "/".to_owned(),
                expires: None,
                http_only: true,
                secure: true,
                same_site: None,
            },
            CdpCookie {
                name: "__Host-nonroot-path".to_owned(),
                value: "bad-4".to_owned(),
                domain: "platform.openai.com".to_owned(),
                path: "/api".to_owned(),
                expires: None,
                http_only: true,
                secure: true,
                same_site: None,
            },
            CdpCookie {
                name: "__Host-good".to_owned(),
                value: "good-val".to_owned(),
                domain: "platform.openai.com".to_owned(),
                path: "/".to_owned(),
                expires: None,
                http_only: true,
                secure: true,
                same_site: None,
            },
        ],
        storage: None,
    };
    let secret = jackin_core::SecretBytes::new(serde_json::to_vec(&session)?);
    service.open_registry()?.store_browser_session(
        &jackin_core::CriticalWrite::begin(),
        id,
        version,
        &secret,
        (
            NOW - 60,
            &json!({"source": "browser-snapshot", "resources": {}}),
        ),
        Some((NOW - 60, "chromium")),
    )?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::Headless), None, &cancel)
        .await?;
    let restored = recorder
        .set_cookies
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(restored.len(), 1, "{restored:?}");
    assert_eq!(restored[0]["name"], "__Host-good");
    assert_eq!(restored[0]["url"], "https://platform.openai.com/");
    Ok(())
}

#[tokio::test]
async fn stderr_sanitization_redacts_secrets_and_clean_login_close_is_not_shadowed() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let leak_bin = TempDir::new()?;
    let leak_stub = leak_bin.path().join("chromium");
    std::fs::write(
        &leak_stub,
        concat!(
            "#!/bin/sh\n",
            "printf '[1:2:INFO:CONSOLE(1)] \"js_secret_token\"\\n' >&2\n",
            "printf '[1:2:INFO:CONSOLE(1)] \"%05200d long_console_secret\"\\n' 0 >&2\n",
            "printf 'GET https://auth.example/cb?code=secret-oauth-code#id_token=jwt-frag\\n' >&2\n",
            "printf 'Authorization: Bearer super-secret-jwt\\n' >&2\n",
            "printf 'Bearer bearer-tok-1; retry Bearer bearer-tok-2\\n' >&2\n",
            "printf 'Cookie: session=abc-cookie\\n' >&2\n",
            "printf 'token=xyz123 password=hunter2 error=crash_marker\\n' >&2\n",
            "exit 17\n",
        ),
    )?;
    std::fs::set_permissions(&leak_stub, std::fs::Permissions::from_mode(0o755))?;
    let service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::with_path_only(leak_bin.path().to_path_buf()),
    );
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Leak", "org-leak")
        })
        .await?;
    let ver = service.open_registry()?.version(id)?;
    let secret =
        jackin_core::SecretBytes::new(serde_json::to_vec(&BrowserSessionState::default())?);
    service.open_registry()?.store_browser_session(
        &jackin_core::CriticalWrite::begin(),
        id,
        ver,
        &secret,
        (
            NOW - 60,
            &json!({"source": "browser-snapshot", "resources": {}}),
        ),
        Some((NOW - 60, "chromium")),
    )?;
    let cancel = CancellationToken::new();
    let err = service
        .capture_browser_account(id, Some(CaptureMode::Headless), None, &cancel)
        .await
        .unwrap_err();
    let LoginError::BrowserCapture(BrowserCaptureError::Protocol(msg)) = err else {
        return Err(format!("expected Protocol error, got {err:?}").into());
    };
    assert!(msg.contains("https://auth.example/cb"), "{msg:?}");
    assert!(msg.contains("crash_marker"), "{msg:?}");
    for secret_needle in [
        "CONSOLE(",
        "js_secret_token",
        "long_console_secret",
        "secret-oauth-code",
        "jwt-frag",
        "super-secret-jwt",
        "bearer-tok-1",
        "bearer-tok-2",
        "abc-cookie",
        "xyz123",
        "hunter2",
    ] {
        assert!(
            !msg.contains(secret_needle),
            "secret {secret_needle:?} leaked in {msg:?}"
        );
    }

    let warn_close_bin = TempDir::new()?;
    let warn_close_stub = warn_close_bin.path().join("chromium");
    std::fs::write(
        &warn_close_stub,
        "#!/bin/sh\nprintf '[1:2:ERROR:gpu] Metal warning\\n' >&2\nexec 4>&-\nexit 0\n",
    )?;
    std::fs::set_permissions(&warn_close_stub, std::fs::Permissions::from_mode(0o755))?;
    let close_service = make_login(
        &path,
        clock,
        vault,
        SystemBrowserLauncher::with_path_only(warn_close_bin.path().to_path_buf()),
    );
    let close_err = close_service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    let LoginError::BrowserCapture(BrowserCaptureError::Protocol(close_msg)) = close_err else {
        return Err(format!("expected Protocol error, got {close_err:?}").into());
    };
    assert_eq!(
        close_msg,
        "browser window was closed before sign-in finished"
    );
    Ok(())
}

async fn spawn_detaching_ws_server() -> Result<(u16, String)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let ws_path = "/devtools/browser/detach-test".to_owned();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let mut sent_detach = false;
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(text) = msg else {
                if matches!(msg, Message::Close(_)) {
                    break;
                }
                continue;
            };
            let Ok(req) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            let id = req["id"].as_u64().unwrap_or(0);
            let method = req["method"].as_str().unwrap_or_default();
            let result = match method {
                "Target.createTarget" => json!({"targetId": "detach-tab-1"}),
                "Target.attachToTarget" => json!({"sessionId": "detach-s1"}),
                "Page.navigate" => json!({"frameId": "detach-f1"}),
                "Runtime.evaluate" => {
                    if !sent_detach {
                        sent_detach = true;
                        let ev = json!({
                            "method": "Target.detachedFromTarget",
                            "params": {"sessionId": "detach-s1"}
                        });
                        let _sent = ws.send(Message::Text(ev.to_string().into())).await;
                    }
                    let err_resp = json!({
                        "id": id,
                        "error": {"code": -32000, "message": "Inspected target navigated or closed"}
                    });
                    let _sent = ws.send(Message::Text(err_resp.to_string().into())).await;
                    continue;
                }
                _ => json!({}),
            };
            let resp = json!({"id": id, "result": result});
            if ws
                .send(Message::Text(resp.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
    });
    Ok((port, ws_path))
}

#[tokio::test]
async fn attach_validates_port_file_permissions_path_and_root_detach() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let writable_port = temp.path().join("DevToolsActivePort.writable");
    std::fs::write(&writable_port, "9222\n/devtools/browser/abc\n")?;
    std::fs::set_permissions(&writable_port, std::fs::Permissions::from_mode(0o666))?;
    let writable_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::default().with_devtools_active_port(writable_port),
    );
    let id = writable_service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "SecAttach", "org-sec")
        })
        .await?;
    let cancel = CancellationToken::new();
    let perm_err = writable_service
        .capture_browser_account(id, Some(CaptureMode::AttachExisting), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        perm_err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));

    let bad_path_port = temp.path().join("DevToolsActivePort.badpath");
    std::fs::write(&bad_path_port, "9222\n/not-devtools/abc?x=1\n")?;
    std::fs::set_permissions(&bad_path_port, std::fs::Permissions::from_mode(0o600))?;
    let bad_path_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::default().with_devtools_active_port(bad_path_port),
    );
    let path_err = bad_path_service
        .capture_browser_account(id, Some(CaptureMode::AttachExisting), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        path_err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));

    let link_target = temp.path().join("DevToolsActivePort.real");
    std::fs::write(&link_target, "9222\n/devtools/browser/abc\n")?;
    std::fs::set_permissions(&link_target, std::fs::Permissions::from_mode(0o600))?;
    let link_port = temp.path().join("DevToolsActivePort.link");
    std::os::unix::fs::symlink(&link_target, &link_port)?;
    let link_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::clone(&vault),
        SystemBrowserLauncher::default().with_devtools_active_port(link_port),
    );
    let link_err = link_service
        .capture_browser_account(id, Some(CaptureMode::AttachExisting), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        link_err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));

    let (port, ws_path) = spawn_detaching_ws_server().await?;
    let detach_port = temp.path().join("DevToolsActivePort.detach");
    std::fs::write(&detach_port, format!("{port}\n{ws_path}\n"))?;
    std::fs::set_permissions(&detach_port, std::fs::Permissions::from_mode(0o600))?;
    let detach_service = make_login(
        &path,
        clock,
        vault,
        SystemBrowserLauncher::default().with_devtools_active_port(detach_port),
    );
    let start = std::time::Instant::now();
    let detach_err = detach_service
        .capture_browser_account(id, Some(CaptureMode::AttachExisting), None, &cancel)
        .await
        .unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(3));
    let LoginError::BrowserCapture(BrowserCaptureError::Protocol(detach_msg)) = detach_err else {
        return Err(format!("expected Protocol error on detach, got {detach_err:?}").into());
    };
    assert!(detach_msg.contains("closed"), "{detach_msg:?}");
    Ok(())
}

async fn serve_third_party_oopif_session(mut rx: Receiver, mut tx: Sender) {
    let mut buf = Vec::new();
    let mut attached = false;
    while let Some(req) = read_pipe_json(&mut rx, &mut buf).await {
        let id = req["id"].as_u64().unwrap_or(0);
        let method = req["method"].as_str().unwrap_or_default();
        let sid = req["sessionId"].as_str().map(str::to_owned);
        if method == "Browser.close" {
            let _sent = send_pipe_json(&mut tx, &json!({"id": id, "result": {}})).await;
            break;
        }
        let result = match method {
            "Target.createTarget" => json!({"targetId": "root-t"}),
            "Target.attachToTarget" => json!({"sessionId": "root-s"}),
            "Page.navigate" => json!({"frameId": "main-f"}),
            "Network.getAllCookies" => json!({"cookies": []}),
            "Runtime.evaluate" => {
                let expr = req["params"]["expression"].as_str().unwrap_or_default();
                if expr.contains("window.localStorage") {
                    json!({"result": {"type": "object", "value": Value::Null}})
                } else if sid.as_deref() == Some("stripe-s") {
                    json!({
                        "result": {
                            "type": "object",
                            "value": {
                                "url": "https://js.stripe.com/v3/elements-inner.html",
                                "title": "Stripe",
                                "text": "reCAPTCHA\nCredit balance\n$999.00"
                            }
                        }
                    })
                } else if sid.as_deref() == Some("recaptcha-s") {
                    json!({
                        "result": {
                            "type": "object",
                            "value": {
                                "url": "https://console.cloud.google.com/recaptcha/api2/anchor",
                                "title": "reCAPTCHA",
                                "text": "reCAPTCHA"
                            }
                        }
                    })
                } else {
                    if !attached {
                        attached = true;
                        attach_oopif_children(
                            &mut tx,
                            &[("stripe-s", "stripe-t"), ("recaptcha-s", "recaptcha-t")],
                        )
                        .await;
                    }
                    json!({
                        "result": {
                            "type": "object",
                            "value": {
                                "url": "https://console.cloud.google.com/billing/012345-ABCDEF-678901",
                                "title": "Billing",
                                "text": "Cloud credit balance\nUSD 75.00"
                            }
                        }
                    })
                }
            }
            _ => json!({}),
        };
        if send_pipe_json(&mut tx, &json!({"id": id, "result": result}))
            .await
            .is_err()
        {
            break;
        }
    }
}

#[tokio::test]
async fn oopif_ignores_third_party_stripe_and_recaptcha_iframes() -> Result<()> {
    let fifo_dir = TempDir::new()?;
    let to_server = fifo_dir.path().join("to_server.fifo");
    let from_server = fifo_dir.path().join("from_server.fifo");
    let status = tokio::process::Command::new("mkfifo")
        .arg(&to_server)
        .arg(&from_server)
        .spawn()?
        .wait()
        .await?;
    assert!(status.success());
    let to_clone = to_server.clone();
    let from_clone = from_server.clone();
    tokio::spawn(async move {
        let Ok(rx) = OpenOptions::new().open_receiver(&to_clone) else {
            return;
        };
        let Some(tx) = wait_for_pipe_sender(&from_clone).await else {
            return;
        };
        serve_third_party_oopif_session(rx, tx).await;
    });
    let pipe = PipeEndpoint {
        _fifo_dir: fifo_dir,
        to_server,
        from_server,
    };
    let stub = write_chromium_stub(&pipe)?;
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();
    let service = make_login(&path, clock, vault, stub.launcher.clone());
    let gcp_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::GoogleCloudBilling,
                "ThirdParty",
                "012345-ABCDEF-678901",
            )
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(gcp_id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;
    let snap = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == gcp_id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap["resources"]["cloudCredits"]["available"], 7500.0);

    let gcp_page = PageSnapshot {
        url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
        title: "Billing".to_owned(),
        text: "Loading...".to_owned(),
    };
    let overflow_nanos = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "remainingAmount": {"currencyCode": "USD", "units": "10", "nanos": 1_000_000_000}
        })
        .to_string(),
    };
    assert_eq!(
        extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[overflow_nanos], NOW),
        ExtractOutcome::Pending
    );
    let mixed_currency = CapturedResponse {
        url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits".to_owned(),
        status: 200,
        request_org_header: None,
        body: json!({
            "credits": [
                {"remainingBalance": {"currencyCode": "USD", "units": "10", "nanos": 0}},
                {"remainingBalance": {"currencyCode": "EUR", "units": "20", "nanos": 0}}
            ]
        })
        .to_string(),
    };
    assert_eq!(
        extract_google_cloud_billing("012345-ABCDEF-678901", &gcp_page, &[mixed_currency], NOW),
        ExtractOutcome::Pending
    );
    Ok(())
}

async fn attach_oopif_children(tx: &mut Sender, children: &[(&str, &str)]) {
    for (child_sid, target_id) in children {
        let ev = json!({
            "method": "Target.attachedToTarget",
            "sessionId": "root-s",
            "params": {
                "sessionId": child_sid,
                "targetInfo": {"targetId": target_id, "type": "iframe"},
                "waitingForDebugger": false
            }
        });
        let _sent = send_pipe_json(tx, &ev).await;
    }
}

#[tokio::test]
async fn attach_falls_back_past_stale_port_file_to_live_browser() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let vault = MemoryVault::shared();

    let dead_listener = TcpListener::bind("127.0.0.1:0").await?;
    let dead_port = dead_listener.local_addr()?.port();
    drop(dead_listener);
    let stale_port_file = temp.path().join("DevToolsActivePort.stale");
    std::fs::write(
        &stale_port_file,
        format!("{dead_port}\n/devtools/browser/stale\n"),
    )?;
    std::fs::set_permissions(&stale_port_file, std::fs::Permissions::from_mode(0o600))?;

    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-fallback",
        333.0,
    )])));
    let (live_port, ws_path, recorder) = spawn_ws_cdp_server(Arc::clone(&frames)).await?;
    let live_port_file = temp.path().join("DevToolsActivePort.live");
    std::fs::write(&live_port_file, format!("{live_port}\n{ws_path}\n"))?;
    std::fs::set_permissions(&live_port_file, std::fs::Permissions::from_mode(0o600))?;

    let launcher = SystemBrowserLauncher::default()
        .with_devtools_active_port(stale_port_file)
        .with_devtools_active_port(live_port_file);
    let service = make_login(&path, clock, vault, launcher);
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                "FallbackAttach",
                "org-fallback",
            )
        })
        .await?;

    let cancel = CancellationToken::new();
    let mode = service
        .capture_browser_account(id, Some(CaptureMode::AttachExisting), None, &cancel)
        .await?;
    assert_eq!(mode, CaptureMode::AttachExisting);
    assert_eq!(
        recorder
            .closed_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["attached-tab-1"]
    );
    let snap = service
        .open_registry()?
        .snapshots()?
        .into_iter()
        .find(|(a, _, _)| a.id == id)
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap["resources"]["platformCredits"]["available"], 33300.0);
    Ok(())
}
