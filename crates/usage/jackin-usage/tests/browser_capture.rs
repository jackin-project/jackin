// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{SinkExt, StreamExt};
use jackin_core::{Clock, Secret};
use jackin_testkit::{FakeClock, MemoryVault};
use jackin_usage::ProviderEndpoints;
use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::browser_capture::extract::{
    AuthGate, CapturedResponse, ExtractOutcome, PageSnapshot, detect_auth_or_challenge,
    extract_google_cloud_billing, extract_openai_platform,
};
use jackin_usage::browser_capture::{
    BrowserCaptureError, BrowserLauncher, BrowserProcessHandle, CaptureMode, LaunchSpec,
    LaunchedBrowser, SystemBrowserLauncher,
};
use jackin_usage::onboarding::{LoginError, OwnedLogin};
use jackin_usage::{AcquisitionMode, RecoveryAction, SkipReason};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use url::Url;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

#[derive(Clone, Debug)]
struct CdpFrame {
    page: PageSnapshot,
    events: Vec<(String, Value)>,
    bodies: Vec<(String, String)>,
}

#[derive(Debug)]
struct NoopProcess;

impl BrowserProcessHandle for NoopProcess {
    fn shutdown(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

#[derive(Debug)]
struct FakeCdpLauncher {
    ws_url: Url,
    launches: Arc<Mutex<Vec<LaunchSpec>>>,
}

impl FakeCdpLauncher {
    fn new(ws_url: Url) -> Self {
        Self {
            ws_url,
            launches: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl BrowserLauncher for FakeCdpLauncher {
    fn launch(
        &self,
        spec: LaunchSpec,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, std::result::Result<LaunchedBrowser, BrowserCaptureError>> {
        let ws_url = self.ws_url.clone();
        let launches = Arc::clone(&self.launches);
        Box::pin(async move {
            jackin_usage::browser_capture::profile::ensure_private_dir(&spec.profile_dir)?;
            if let Ok(mut guard) = launches.lock() {
                guard.push(spec);
            }
            Ok(LaunchedBrowser {
                ws_url,
                browser_name: "chromium",
                process: Box::new(NoopProcess),
            })
        })
    }
}

async fn serve_cdp_client(stream: tokio::net::TcpStream, frames: Arc<Mutex<VecDeque<CdpFrame>>>) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let mut current_frame: Option<CdpFrame> = None;
    while let Some(Ok(msg)) = ws.next().await {
        let Message::Text(text) = msg else {
            continue;
        };
        let Ok(req) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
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
            "Runtime.evaluate" => {
                let frame = {
                    let mut guard = frames
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.len() > 1 {
                        guard.pop_front()
                    } else {
                        guard.front().cloned()
                    }
                };
                if let Some(frame) = frame {
                    if frame.page.url == "cdp-error://eval" {
                        let err = json!({
                            "id": id,
                            "error": {"code": -32000, "message": frame.page.title},
                        });
                        let _sent = ws.send(Message::Text(err.to_string().into())).await;
                        continue;
                    }
                    for (ev_method, ev_params) in &frame.events {
                        let ev = json!({
                            "method": ev_method,
                            "params": ev_params,
                            "sessionId": session_id.as_deref().unwrap_or("session-1"),
                        });
                        let _sent = ws.send(Message::Text(ev.to_string().into())).await;
                    }
                    let page_val = json!({
                        "url": frame.page.url,
                        "title": frame.page.title,
                        "text": frame.page.text,
                    });
                    current_frame = Some(frame);
                    json!({"result": {"type": "object", "value": page_val}})
                } else {
                    json!({"result": {"type": "object", "value": {"url": "about:blank", "title": "", "text": ""}}})
                }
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
                let _sent = ws.send(Message::Text(resp.to_string().into())).await;
                break;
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

async fn spawn_fake_cdp_server(frames: Arc<Mutex<VecDeque<CdpFrame>>>) -> Result<Url> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_cdp_client(stream, Arc::clone(&frames)));
        }
    });
    Ok(Url::parse(&format!(
        "ws://127.0.0.1:{port}/devtools/browser/test"
    ))?)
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
    launcher: Arc<dyn BrowserLauncher>,
) -> OwnedLogin {
    OwnedLogin::new(
        path.to_path_buf(),
        ProviderEndpoints::real(),
        clock,
        MemoryVault::shared(),
    )
    .with_browser_launcher(launcher)
}

#[test]
fn pure_extractors_handle_openai_and_gcp_positive_and_negative_cases() -> Result<()> {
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
        text: "org-alpha\nCredit balance\n$42.50\nExpires 2027-06-01".to_owned(),
    };
    let ExtractOutcome::Ready(dom_bytes) =
        extract_openai_platform("org-alpha", &dom_only_page, &[], &[], NOW)
    else {
        return Err("expected OpenAI DOM fallback".into());
    };
    let dom_parsed: Value = serde_json::from_slice(&dom_bytes)?;
    assert_eq!(dom_parsed["balance"]["available_minor"], 4250.0);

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

#[tokio::test]
async fn login_to_autonomous_refresh_lifecycle_and_cooldown() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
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
    let ws_url = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, Arc::clone(&clock), launcher);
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
async fn headless_auth_expiry_identity_mismatch_and_bare_dollar_preserve_prior_snapshot()
-> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-a", 200.0,
    )])));
    let ws_url = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, Arc::clone(&clock), launcher);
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
        let mut guard = frames.lock().unwrap();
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
        let mut guard = frames.lock().unwrap();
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
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let frames = Arc::new(Mutex::new(VecDeque::from([CdpFrame {
        page: PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Cloud credit balance US$100.00".to_owned(),
        },
        events: Vec::new(),
        bodies: Vec::new(),
    }])));
    let ws_url = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, Arc::clone(&clock), launcher);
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
        let mut guard = frames.lock().unwrap();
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
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let frames = Arc::new(Mutex::new(VecDeque::from([
        openai_ready_frame("org-wrong", 10.0),
        openai_ready_frame("org-right", 75.0),
    ])));
    let ws_url = spawn_fake_cdp_server(frames).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, Arc::clone(&clock), launcher);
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
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-proxy",
        50.0,
    )])));
    let ws_url = spawn_fake_cdp_server(frames).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let launches = Arc::clone(&launcher.launches);
    let service = make_login(&path, Arc::clone(&clock), launcher);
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
    assert!(launches.lock().unwrap().is_empty());
    let fail = service
        .open_registry()?
        .failure(id)?
        .ok_or("missing failure")?;
    assert_eq!(fail.kind, FailureKind::Limitation);
    assert!(!fail.message.contains("supersecret"));
    Ok(())
}

#[tokio::test]
async fn profile_dir_permissions_cleanup_and_reconciliation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-perm", 25.0,
    )])));
    let ws_url = spawn_fake_cdp_server(frames).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, Arc::clone(&clock), launcher);
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Perm", "org-perm")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;

    let db = service.open_registry()?;
    let profile_dir = db.browser_profile_dir(id);
    let parent_dir = profile_dir.parent().ok_or("parent")?;
    assert_eq!(
        std::fs::metadata(parent_dir)?.permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&profile_dir)?.permissions().mode() & 0o777,
        0o700
    );

    std::fs::remove_dir_all(&profile_dir)?;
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

    std::fs::create_dir_all(&profile_dir)?;
    std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o755))?;
    let perm_err = service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        perm_err,
        LoginError::BrowserCapture(BrowserCaptureError::PrivateProfile)
    ));
    std::fs::set_permissions(&profile_dir, std::fs::Permissions::from_mode(0o700))?;

    let mut db = service.open_registry()?;
    db.remove(id)?;
    assert!(!profile_dir.exists());
    Ok(())
}

#[tokio::test]
async fn system_browser_launcher_spawns_stub_validates_argv_and_handles_cancel_and_crash()
-> Result<()> {
    let empty_bin = tempfile::tempdir()?;
    let missing_launcher = SystemBrowserLauncher::with_path_only(empty_bin.path().to_path_buf());
    let profile_root = tempfile::tempdir()?;
    let profile_dir = profile_root.path().join("browser-profiles").join("acct-1");
    let cancel = CancellationToken::new();
    let missing_err = missing_launcher
        .launch(
            LaunchSpec {
                profile_dir: profile_dir.clone(),
                mode: CaptureMode::Headless,
                preferred_browser: None,
                proxy_url: None,
            },
            cancel.clone(),
        )
        .await
        .unwrap_err();
    assert!(matches!(missing_err, BrowserCaptureError::BrowserNotFound));

    let crash_bin = tempfile::tempdir()?;
    let crash_stub = crash_bin.path().join("chromium");
    std::fs::write(&crash_stub, "#!/bin/sh\nexit 17\n")?;
    std::fs::set_permissions(&crash_stub, std::fs::Permissions::from_mode(0o755))?;
    let crash_launcher = SystemBrowserLauncher::with_path_only(crash_bin.path().to_path_buf());
    let start = std::time::Instant::now();
    let crash_err = crash_launcher
        .launch(
            LaunchSpec {
                profile_dir: profile_dir.clone(),
                mode: CaptureMode::Headless,
                preferred_browser: None,
                proxy_url: None,
            },
            cancel.clone(),
        )
        .await
        .unwrap_err();
    assert!(matches!(crash_err, BrowserCaptureError::Protocol(_)));
    assert!(start.elapsed() < Duration::from_secs(5));

    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-stub", 10.0,
    )])));
    let ws_url = spawn_fake_cdp_server(frames).await?;
    let port = ws_url.port().ok_or("port")?;
    let ws_path = ws_url.path();
    let good_bin = tempfile::tempdir()?;
    let argv_dump = good_bin.path().join("argv.txt");
    let pid_dump = good_bin.path().join("pid.txt");
    let good_stub = good_bin.path().join("chromium");
    std::fs::write(
        &good_stub,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\necho $$ > \"{}\"\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --user-data-dir=*) dir=\"${{arg#--user-data-dir=}}\" ;;\n  esac\ndone\nprintf '%s\\n%s\\n' \"{port}\" \"{ws_path}\" > \"$dir/DevToolsActivePort\"\nsleep 30\n",
            argv_dump.display(),
            pid_dump.display()
        ),
    )?;
    std::fs::set_permissions(&good_stub, std::fs::Permissions::from_mode(0o755))?;
    let good_launcher = SystemBrowserLauncher::with_path_only(good_bin.path().to_path_buf());
    let mut launched = good_launcher
        .launch(
            LaunchSpec {
                profile_dir: profile_dir.clone(),
                mode: CaptureMode::Headless,
                preferred_browser: None,
                proxy_url: None,
            },
            cancel.clone(),
        )
        .await?;
    let argv = std::fs::read_to_string(&argv_dump)?;
    assert!(argv.contains(&format!("--user-data-dir={}", profile_dir.display())));
    assert!(argv.contains("--headless=new"));
    assert!(argv.contains("--remote-debugging-port=0"));
    assert!(argv.contains("--password-store=basic"));
    if cfg!(target_os = "macos") {
        assert!(argv.contains("--use-mock-keychain"));
    }
    assert!(!argv.contains("--disable-blink-features=AutomationControlled"));
    assert_eq!(
        std::fs::metadata(profile_dir.parent().ok_or("parent")?)?
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&profile_dir)?.permissions().mode() & 0o777,
        0o700
    );
    launched.process.shutdown().await;

    let cancel_bin = tempfile::tempdir()?;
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
    let cancel_launcher = SystemBrowserLauncher::with_path_only(cancel_bin.path().to_path_buf());
    let cancel_token = CancellationToken::new();
    let cancel_trigger = cancel_token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel_trigger.cancel();
    });
    let cancel_err = cancel_launcher
        .launch(
            LaunchSpec {
                profile_dir: profile_dir.clone(),
                mode: CaptureMode::Headless,
                preferred_browser: None,
                proxy_url: None,
            },
            cancel_token,
        )
        .await
        .unwrap_err();
    assert!(matches!(cancel_err, BrowserCaptureError::Cancelled));
    if let Ok(pid_text) = std::fs::read_to_string(&cancel_pid)
        && let Ok(raw_pid) = pid_text.trim().parse::<i32>()
        && let Some(pid) = rustix::process::Pid::from_raw(raw_pid)
    {
        assert!(rustix::process::test_kill_process(pid).is_err());
    }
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
async fn spa_navigated_within_document_preserves_subframe_and_resets_main_frame() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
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
    let ws_url = spawn_fake_cdp_server(frames).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, Arc::clone(&clock), launcher);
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
    let reset_ws = spawn_fake_cdp_server(reset_frames).await?;
    let reset_service = make_login(
        &path,
        Arc::clone(&clock),
        Arc::new(FakeCdpLauncher::new(reset_ws)),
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
async fn remove_serializes_with_renewal_lease_and_blocks_post_remove_recreation() -> Result<()> {
    use jackin_usage::accounts::ConnectionError;
    use rustix::fs::{Mode, OFlags};

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-rm", 50.0,
    )])));
    let ws_url = spawn_fake_cdp_server(frames).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, clock, launcher);
    let id = service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Rm", "org-rm")
        })
        .await?;
    let cancel = CancellationToken::new();
    service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await?;

    let db = service.open_registry()?;
    let profile_dir = db.browser_profile_dir(id);
    assert!(profile_dir.is_dir());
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
    drop(db);

    let mut short_wait_db = service
        .open_registry()?
        .with_lock_wait(Duration::from_millis(60));
    let busy = short_wait_db.remove(id).unwrap_err();
    assert!(matches!(busy, ConnectionError::StoreBusy));
    assert!(profile_dir.is_dir());
    assert!(short_wait_db.list()?.iter().any(|row| row.id == id));

    drop(lease);
    short_wait_db.remove(id)?;
    assert!(!profile_dir.exists());

    let after_err = service
        .capture_browser_account(id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        after_err,
        LoginError::Store(ConnectionError::Changed)
    ));
    assert!(!profile_dir.exists());
    Ok(())
}

#[tokio::test]
async fn transient_navigation_context_destruction_retries_and_succeeds() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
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
    let ws_url = spawn_fake_cdp_server(frames).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, clock, launcher);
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
async fn non_loopback_ws_symlink_identity_and_auth_failed_bare_capture_are_handled() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let clock = clock_at(NOW);
    let ssrf_launcher = Arc::new(FakeCdpLauncher::new(Url::parse(
        "ws://169.254.169.254:9222/devtools/browser/ssrf",
    )?));
    let ssrf_service = make_login(&path, Arc::clone(&clock), ssrf_launcher);
    let ssrf_id = ssrf_service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "SSRF", "org-ssrf")
        })
        .await?;
    let cancel = CancellationToken::new();
    let ssrf_err = ssrf_service
        .capture_browser_account(ssrf_id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        ssrf_err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));

    let bad_id = ssrf_service
        .with_registry(|mut db| {
            db.add_browser_snapshot_account(UsageProvider::GoogleCloudBilling, "Bad", "../evil?x=1")
        })
        .await?;
    let bad_err = ssrf_service
        .capture_browser_account(bad_id, Some(CaptureMode::InteractiveLogin), None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(
        bad_err,
        LoginError::BrowserCapture(BrowserCaptureError::Protocol(_))
    ));

    let sym_root = tempfile::tempdir()?;
    let profiles_dir = sym_root.path().join("browser-profiles");
    std::fs::create_dir_all(&profiles_dir)?;
    std::fs::set_permissions(&profiles_dir, std::fs::Permissions::from_mode(0o700))?;
    let dangling = profiles_dir.join("acct-symlink");
    std::os::unix::fs::symlink(sym_root.path().join("nonexistent-target"), &dangling)?;
    assert!(matches!(
        jackin_usage::browser_capture::profile::ensure_private_dir(&dangling),
        Err(BrowserCaptureError::PrivateProfile)
    ));

    let frames = Arc::new(Mutex::new(VecDeque::from([openai_ready_frame(
        "org-reauth",
        100.0,
    )])));
    let ws_url = spawn_fake_cdp_server(Arc::clone(&frames)).await?;
    let launcher = Arc::new(FakeCdpLauncher::new(ws_url));
    let service = make_login(&path, Arc::clone(&clock), launcher);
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
