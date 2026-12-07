// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
use tokio::net::unix::pipe::{OpenOptions, Receiver, Sender};
use tokio::sync::mpsc;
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

    let bad_id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::GoogleCloudBilling, "Bad", "../evil?x=1")
        })
        .await?;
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
