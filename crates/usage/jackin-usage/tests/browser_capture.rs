// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use jackin_testkit::{FakeClock, MemoryVault};
use jackin_usage::ProviderEndpoints;
use jackin_usage::accounts::{AccountRegistry, UsageProvider};
use jackin_usage::browser_capture::{
    AttachMode, BrowserAttachDiscovery, BrowserAttachTarget, BrowserBatchOutcome,
    BrowserCaptureError, capture_batch, capture_single,
};
use jackin_usage::onboarding::{OwnedLogin, RefreshTrigger};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, accept_async};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Clone, Copy)]
enum Scenario {
    OpenAiOrgSwitch,
    OpenAiGrantsBeforeMembership,
    OpenAiDomHeadline,
    GoogleCloudStages,
    GoogleCloudNetworkMetadata,
    GcpRedirectGrace,
    SignInFirstContext,
    SignedOut,
    Waiting,
}

#[derive(Default)]
struct MockState {
    contexts: Vec<Option<String>>,
    current_urls: HashMap<String, String>,
    session_targets: HashMap<String, String>,
    target_contexts: HashMap<String, Option<String>>,
    page_reads: HashMap<String, usize>,
    created: Vec<Value>,
    closed: Vec<String>,
    fetch_expressions: Vec<String>,
    browser_close_calls: usize,
    created_notify: Option<Arc<Notify>>,
    response_bodies: HashMap<String, String>,
    fetch_status: u16,
    fetch_body: Option<Value>,
    transient_nav_errors: VecDeque<String>,
}

struct Harness {
    temp: TempDir,
    active_port: std::path::PathBuf,
    discovery: BrowserAttachDiscovery,
    state: Arc<Mutex<MockState>>,
    task: tokio::task::JoinHandle<()>,
}

impl Harness {
    async fn start(scenario: Scenario, contexts: Vec<Option<String>>) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let temp = TempDir::new()?;
        let active_port = temp.path().join("DevToolsActivePort");
        std::fs::write(&active_port, format!("{port}\n/devtools/browser\n"))?;
        std::fs::set_permissions(&active_port, std::fs::Permissions::from_mode(0o600))?;
        let state = Arc::new(Mutex::new(MockState {
            contexts,
            ..MockState::default()
        }));
        let task_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if let Ok(socket) = accept_async(stream).await {
                    serve(socket, Arc::clone(&task_state), scenario).await;
                }
            }
        });
        Ok(Self {
            temp,
            active_port: active_port.clone(),
            discovery: BrowserAttachDiscovery::default().with_devtools_active_port(active_port),
            state,
            task,
        })
    }

    fn created(&self) -> Vec<Value> {
        lock_state(&self.state).created.clone()
    }

    fn closed(&self) -> Vec<String> {
        lock_state(&self.state).closed.clone()
    }
}

fn lock_state(state: &Mutex<MockState>) -> MutexGuard<'_, MockState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn respond(socket: &mut WebSocketStream<TcpStream>, id: u64, result: Value) -> Option<()> {
    socket
        .send(Message::Text(
            json!({"id": id, "result": result}).to_string().into(),
        ))
        .await
        .ok()?;
    Some(())
}

async fn respond_error(socket: &mut WebSocketStream<TcpStream>, id: u64, message: &str) {
    let _sent = socket
        .send(Message::Text(
            json!({"id": id, "error": {"message": message}})
                .to_string()
                .into(),
        ))
        .await;
}

async fn event(
    socket: &mut WebSocketStream<TcpStream>,
    session_id: &str,
    method: &str,
    params: Value,
) -> Option<()> {
    socket
        .send(Message::Text(
            json!({"sessionId": session_id, "method": method, "params": params})
                .to_string()
                .into(),
        ))
        .await
        .ok()?;
    Some(())
}

async fn serve(
    mut socket: WebSocketStream<TcpStream>,
    state: Arc<Mutex<MockState>>,
    scenario: Scenario,
) {
    let mut target_number = 0_u64;
    while let Some(Ok(message)) = socket.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(request) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(id) = request["id"].as_u64() else {
            continue;
        };
        let method = request["method"].as_str().unwrap_or_default();
        handle_request(
            &mut socket,
            &state,
            scenario,
            &request,
            id,
            method,
            &mut target_number,
        )
        .await;
    }
}

async fn handle_request(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Arc<Mutex<MockState>>,
    scenario: Scenario,
    request: &Value,
    id: u64,
    method: &str,
    target_number: &mut u64,
) {
    let params = &request["params"];
    let session = request["sessionId"].as_str().unwrap_or_default();
    match method {
        "Target.getTargets" => get_targets(socket, state, id).await,
        "Target.createTarget" => create_target(socket, state, params, id, target_number).await,
        "Target.attachToTarget" => attach_target(socket, state, params, id).await,
        "Target.closeTarget" => close_target(socket, state, params, id).await,
        "Browser.close" => {
            lock_state(state).browser_close_calls += 1;
            let _sent = respond(socket, id, json!({})).await;
        }
        "Page.enable" | "Network.enable" | "Runtime.enable" => {
            let _sent = respond(socket, id, json!({})).await;
        }
        "Page.navigate" => navigate(socket, state, scenario, params, session, id).await,
        "Network.getResponseBody" => response_body(socket, state, params, id).await,
        "Runtime.evaluate" => runtime_evaluate(socket, state, scenario, params, session, id).await,
        _ => {
            let _sent = respond(socket, id, json!({})).await;
        }
    }
}

async fn get_targets(socket: &mut WebSocketStream<TcpStream>, state: &Mutex<MockState>, id: u64) {
    let contexts = lock_state(state).contexts.clone();
    let infos: Vec<_> = contexts
        .into_iter()
        .enumerate()
        .map(|(index, context)| {
            let mut target = json!({
                "targetId": format!("existing-{index}"),
                "type": "page",
                "url": "chrome://newtab/",
            });
            if let Some(context) = context {
                target["browserContextId"] = json!(context);
            }
            target
        })
        .collect();
    let _sent = respond(socket, id, json!({"targetInfos": infos})).await;
}

async fn create_target(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    params: &Value,
    id: u64,
    target_number: &mut u64,
) {
    *target_number += 1;
    let target_id = format!("tab-{target_number}");
    let notify = {
        let mut guard = lock_state(state);
        guard.created.push(params.clone());
        guard.target_contexts.insert(
            target_id.clone(),
            params["browserContextId"].as_str().map(str::to_owned),
        );
        guard.current_urls.insert(
            target_id.clone(),
            params["url"].as_str().unwrap_or_default().to_owned(),
        );
        guard.created_notify.clone()
    };
    let _sent = respond(socket, id, json!({"targetId": target_id})).await;
    if let Some(notify) = notify {
        notify.notify_one();
    }
}

async fn attach_target(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    params: &Value,
    id: u64,
) {
    let target_id = params["targetId"].as_str().unwrap_or_default().to_owned();
    let session_id = format!("session-{target_id}");
    lock_state(state)
        .session_targets
        .insert(session_id.clone(), target_id);
    let _sent = respond(socket, id, json!({"sessionId": session_id})).await;
}

async fn close_target(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    params: &Value,
    id: u64,
) {
    lock_state(state)
        .closed
        .push(params["targetId"].as_str().unwrap_or_default().to_owned());
    let _sent = respond(socket, id, json!({"success": true})).await;
}

async fn navigate(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    scenario: Scenario,
    params: &Value,
    session: &str,
    id: u64,
) {
    let delayed_openai_membership = matches!(scenario, Scenario::OpenAiGrantsBeforeMembership)
        && params["url"]
            .as_str()
            .is_some_and(|url| url.contains("/credit-grants"));
    let target_id = lock_state(state)
        .session_targets
        .get(session)
        .cloned()
        .unwrap_or_default();
    lock_state(state).current_urls.insert(
        target_id,
        params["url"].as_str().unwrap_or_default().to_owned(),
    );
    if matches!(scenario, Scenario::OpenAiOrgSwitch)
        && params["url"]
            .as_str()
            .is_some_and(|url| url.contains("/credit-grants"))
    {
        send_org_events(socket, state, session).await;
    }
    if delayed_openai_membership {
        send_openai_grants_before_membership(socket, state, session).await;
    }
    if matches!(scenario, Scenario::GoogleCloudNetworkMetadata)
        && params["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("/billing/012345-ABCDEF-678901"))
    {
        send_gcp_metadata_event(socket, state, session).await;
    }
    let _sent = respond(socket, id, json!({"frameId": "frame-main"})).await;
    if delayed_openai_membership {
        send_openai_membership_completion(socket, session).await;
    }
}

async fn send_org_events(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    session: &str,
) {
    let response_body = json!({
        "orgs": {"data": [{"id": "org-expected"}, {"id": "org-other", "is_default": true}]},
        "active_org_id": "org-other"
    })
    .to_string();
    lock_state(state)
        .response_bodies
        .insert("org-list".to_owned(), response_body);
    let _sent = event(
        socket,
        session,
        "Network.requestWillBeSent",
        json!({
            "requestId": "org-list",
            "request": {
                "url": "https://api.openai.com/v1/organizations",
                "headers": {
                    "Authorization": "Bearer transient-capture-token",
                    "OpenAI-Organization": "org-other"
                }
            }
        }),
    )
    .await;
    let _sent = event(
        socket,
        session,
        "Network.responseReceived",
        json!({"requestId": "org-list", "response": {"status": 200}}),
    )
    .await;
    let _sent = event(
        socket,
        session,
        "Network.loadingFinished",
        json!({"requestId": "org-list"}),
    )
    .await;
}

async fn send_openai_grants_before_membership(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    session: &str,
) {
    let org_body = json!({
        "orgs": {"data": [{"id": "org-expected"}, {"id": "org-other", "is_default": true}]},
        "active_org_id": "org-other"
    })
    .to_string();
    lock_state(state)
        .response_bodies
        .insert("org-list".to_owned(), org_body);
    let _sent = event(
        socket,
        session,
        "Network.requestWillBeSent",
        json!({
            "requestId": "org-list",
            "request": {
                "url": "https://api.openai.com/v1/organizations",
                "headers": {
                    "Authorization": "Bearer transient-capture-token",
                    "OpenAI-Organization": "org-other"
                }
            }
        }),
    )
    .await;
    let grants_body = json!({
        "total_available": 99.0,
        "grants": {"data": [{"grant_amount": 99.0, "used_amount": 0.0, "expires_at": 1_900_000_000}]}
    })
    .to_string();
    lock_state(state)
        .response_bodies
        .insert("expected-grants".to_owned(), grants_body);
    for (method, params) in [
        (
            "Network.requestWillBeSent",
            json!({
                "requestId": "expected-grants",
                "request": {
                    "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                    "headers": {"OpenAI-Organization": "org-expected"}
                }
            }),
        ),
        (
            "Network.responseReceived",
            json!({"requestId": "expected-grants", "response": {"status": 200}}),
        ),
        (
            "Network.loadingFinished",
            json!({"requestId": "expected-grants"}),
        ),
    ] {
        let _sent = event(socket, session, method, params).await;
    }
}

async fn send_openai_membership_completion(socket: &mut WebSocketStream<TcpStream>, session: &str) {
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _sent = event(
        socket,
        session,
        "Network.responseReceived",
        json!({"requestId": "org-list", "response": {"status": 200}}),
    )
    .await;
    let _sent = event(
        socket,
        session,
        "Network.loadingFinished",
        json!({"requestId": "org-list"}),
    )
    .await;
}

async fn send_gcp_metadata_event(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    session: &str,
) {
    let response_body = json!({
        "trialActive": true,
        "expirationTime": 1_900_000_000,
        "description": "Welcome credit"
    })
    .to_string();
    lock_state(state)
        .response_bodies
        .insert("gcp-metadata".to_owned(), response_body);
    let _sent = event(
        socket,
        session,
        "Network.requestWillBeSent",
        json!({
            "requestId": "gcp-metadata",
            "request": {
                "url": "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits",
                "headers": {}
            }
        }),
    )
    .await;
    let _sent = event(
        socket,
        session,
        "Network.responseReceived",
        json!({"requestId": "gcp-metadata", "response": {"status": 200}}),
    )
    .await;
    let _sent = event(
        socket,
        session,
        "Network.loadingFinished",
        json!({"requestId": "gcp-metadata"}),
    )
    .await;
}

async fn response_body(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    params: &Value,
    id: u64,
) {
    let body = lock_state(state)
        .response_bodies
        .get(params["requestId"].as_str().unwrap_or_default())
        .cloned()
        .unwrap_or_else(|| "{}".to_owned());
    let _sent = respond(socket, id, json!({"body": body, "base64Encoded": false})).await;
}

async fn runtime_evaluate(
    socket: &mut WebSocketStream<TcpStream>,
    state: &Mutex<MockState>,
    scenario: Scenario,
    params: &Value,
    session: &str,
    id: u64,
) {
    let expression = params["expression"].as_str().unwrap_or_default().to_owned();
    if expression.starts_with("(async ()") {
        let (status, body) = {
            let mut guard = lock_state(state);
            guard.fetch_expressions.push(expression);
            (
                if guard.fetch_status == 0 { 200 } else { guard.fetch_status },
                guard.fetch_body.clone().unwrap_or_else(|| json!({
                    "total_available": 20.0,
                    "grants": {"data": [{"grant_amount": 20.0, "used_amount": 0.0, "expires_at": 1_900_000_000}]}
                })),
            )
        };
        let _sent = respond(
            socket,
            id,
            json!({"result": {"value": {"status": status, "body": body}}}),
        )
        .await;
    } else {
        let target_id = lock_state(state)
            .session_targets
            .get(session)
            .cloned()
            .unwrap_or_default();
        let url = lock_state(state)
            .current_urls
            .get(&target_id)
            .cloned()
            .unwrap_or_default();
        let context = lock_state(state)
            .target_contexts
            .get(&target_id)
            .cloned()
            .flatten();
        let page_read = {
            let mut guard = lock_state(state);
            let count = guard.page_reads.entry(target_id).or_default();
            *count += 1;
            *count
        };
        let transient_nav_error = lock_state(state).transient_nav_errors.pop_front();
        if let Some(message) = transient_nav_error {
            respond_error(socket, id, &message).await;
            return;
        }
        let page = page_for(scenario, &url, context.as_deref(), page_read);
        let _sent = respond(socket, id, json!({"result": {"value": page}})).await;
    }
}

fn page_for(
    scenario: Scenario,
    current_url: &str,
    context: Option<&str>,
    page_read: usize,
) -> Value {
    match scenario {
        Scenario::OpenAiOrgSwitch if current_url.contains("/data-controls/sharing") => json!({
            "url": current_url,
            "title": "Data sharing",
            "text": "Data sharing\nYou are enrolled\nPrompts and completions",
        }),
        Scenario::OpenAiOrgSwitch => json!({
            "url": current_url,
            "title": "Credit grants",
            "text": "org-other\nCredit balance\nUS$10.00",
        }),
        Scenario::OpenAiGrantsBeforeMembership
            if current_url.contains("/data-controls/sharing") =>
        {
            json!({
                "url": current_url,
                "title": "Data sharing",
                "text": "Data sharing\nYou are enrolled\nPrompts and completions",
            })
        }
        Scenario::OpenAiGrantsBeforeMembership => json!({
            "url": current_url,
            "title": "Credit grants",
            "text": "org-other\nCredit balance\nUS$10.00",
        }),
        Scenario::OpenAiDomHeadline if current_url.contains("/data-controls/sharing") => json!({
            "url": current_url,
            "title": "Data sharing",
            "text": "Data sharing\nYou are eligible\nPrompts and completions",
        }),
        Scenario::OpenAiDomHeadline => json!({
            "url": current_url,
            "title": "Credit grants",
            "text": "org-expected\nCredit balance\nUS$10.00",
        }),
        Scenario::GoogleCloudNetworkMetadata if current_url.contains("/credits") => json!({
            "url": current_url,
            "title": "Credits",
            "text": "Credit balance\nUS$80.00",
        }),
        Scenario::GoogleCloudNetworkMetadata => json!({
            "url": current_url,
            "title": "Billing",
            "text": "Free Trial credit remaining\nUS$80.00",
        }),
        Scenario::GcpRedirectGrace if current_url.contains("/credits") => json!({
            "url": current_url,
            "title": "Credits",
            "text": "Cloud credit balance USD 125.00\nExpires May 15, 2027",
        }),
        Scenario::GcpRedirectGrace if page_read == 1 => json!({
            "url": "https://console.cloud.google.com/welcome?hl=en",
            "title": "Welcome",
            "text": "Redirecting...",
        }),
        Scenario::GcpRedirectGrace => json!({
            "url": current_url,
            "title": "Billing",
            "text": "Cloud credit balance\nUSD 125.00",
        }),
        Scenario::SignInFirstContext => {
            if context == Some("profile-a") {
                json!({"url": "https://accounts.google.com/", "title": "Sign in", "text": "Sign in"})
            } else if current_url.contains("/credits") {
                json!({"url": current_url, "title": "Credits", "text": "Cloud credit balance US$80.00\nExpires May 15, 2027"})
            } else {
                json!({"url": current_url, "title": "Billing", "text": "Free trial\nCloud credit balance US$100.00"})
            }
        }
        Scenario::GoogleCloudStages if current_url.contains("/credits") => json!({
            "url": current_url,
            "title": "Credits",
            "text": "Cloud credit balance US$80.00\nExpires May 15, 2027",
        }),
        Scenario::GoogleCloudStages => json!({
            "url": current_url,
            "title": "Billing",
            "text": "Free trial\nCloud credit balance US$100.00",
        }),
        Scenario::SignedOut => json!({
            "url": "https://accounts.google.com/",
            "title": "Sign in",
            "text": "Sign in",
        }),
        Scenario::Waiting => json!({
            "url": current_url,
            "title": "Billing",
            "text": "Loading...",
        }),
    }
}

fn target(provider: UsageProvider, identity: &str) -> BrowserAttachTarget {
    BrowserAttachTarget {
        account_id: Uuid::new_v4(),
        provider,
        identity: identity.to_owned(),
    }
}

fn test_clock() -> FakeClock {
    FakeClock::new()
}

#[tokio::test]
async fn openai_stages_keep_verified_balance_and_fetch_for_expected_member_org() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiOrgSwitch, vec![]).await?;
    let account = target(UsageProvider::OpenAiPlatform, "org-expected");
    let result = capture_single(
        &harness.discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    let payload: Value = serde_json::from_slice(&result.payload)?;
    assert_eq!(payload["identity"], "org-expected");
    assert_eq!(payload["balance"]["available_minor"], 2000.0);
    assert!(payload.get("offer").is_none());
    assert_eq!(payload["offer_probe"], "inconclusive");
    assert!(result.offer_inconclusive);
    assert!(!String::from_utf8_lossy(&result.payload).contains("transient-capture-token"));
    let state = lock_state(&harness.state);
    assert_eq!(state.fetch_expressions.len(), 1);
    assert!(state.fetch_expressions[0].contains("transient-capture-token"));
    assert!(state.fetch_expressions[0].contains("org-expected"));
    assert_eq!(state.created.len(), 1);
    assert_eq!(state.created[0]["background"], false);
    assert_eq!(state.closed, vec!["tab-1"]);
    assert_eq!(state.browser_close_calls, 0);
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn openai_waits_for_membership_after_expected_grants_and_other_org_header() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiGrantsBeforeMembership, vec![]).await?;
    let account = target(UsageProvider::OpenAiPlatform, "org-expected");
    let result = capture_single(
        &harness.discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    let payload: Value = serde_json::from_slice(&result.payload)?;
    assert_eq!(payload["identity"], "org-expected");
    assert_eq!(payload["balance"]["available_minor"], 2000.0);
    assert_eq!(payload["offer_probe"], "inconclusive");
    assert_eq!(lock_state(&harness.state).fetch_expressions.len(), 1);
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn openai_dom_headline_waits_for_api_grants_settle_window() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiDomHeadline, vec![]).await?;
    let account = target(UsageProvider::OpenAiPlatform, "org-expected");
    let started = Instant::now();
    let result = capture_single(
        &harness.discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    assert!(started.elapsed() >= Duration::from_secs(4));
    let payload: Value = serde_json::from_slice(&result.payload)?;
    assert_eq!(payload["identity"], "org-expected");
    assert_eq!(payload["balance"]["available_minor"], 1000.0);
    assert_eq!(payload["grants_verified"], false);
    assert_eq!(payload["offer_probe"], "confirmed");
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn transient_navigation_context_error_retries_page_read() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiDomHeadline, vec![]).await?;
    lock_state(&harness.state).transient_nav_errors = VecDeque::from([
        "Execution context was destroyed".to_owned(),
        "Cannot find context with specified id".to_owned(),
        "Inspected target navigated or closed".to_owned(),
    ]);
    let result = capture_single(
        &harness.discovery,
        &target(UsageProvider::OpenAiPlatform, "org-expected"),
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert!(result.is_ok(), "{result:?}");
    assert!(
        lock_state(&harness.state)
            .page_reads
            .values()
            .any(|reads| *reads > 3)
    );
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn unrelated_protocol_error_does_not_retry_page_read() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiDomHeadline, vec![]).await?;
    lock_state(&harness.state)
        .transient_nav_errors
        .push_back("unrelated protocol error".to_owned());
    assert!(matches!(
        capture_single(
            &harness.discovery,
            &target(UsageProvider::OpenAiPlatform, "org-expected"),
            AttachMode::Interactive,
            &test_clock(),
            &CancellationToken::new(),
        )
        .await,
        Err(BrowserCaptureError::Protocol(message)) if message == "unrelated protocol error"
    ));
    assert!(
        lock_state(&harness.state)
            .page_reads
            .values()
            .all(|reads| *reads == 1)
    );
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn openai_org_fallback_rejects_error_status_and_non_object_body() -> TestResult {
    for (status, body) in [
        (
            403,
            json!({
                "total_available": 20.0,
                "grants": {"data": [{"grant_amount": 20.0, "used_amount": 0.0, "expires_at": 1_900_000_000}]}
            }),
        ),
        (200, json!(["not", "an", "object"])),
    ] {
        let harness = Harness::start(Scenario::OpenAiOrgSwitch, vec![]).await?;
        {
            let mut state = lock_state(&harness.state);
            state.fetch_status = status;
            state.fetch_body = Some(body);
        }
        let account = target(UsageProvider::OpenAiPlatform, "org-expected");
        assert!(matches!(
            capture_single(
                &harness.discovery,
                &account,
                AttachMode::Interactive,
                &test_clock(),
                &CancellationToken::new(),
            )
            .await,
            Err(BrowserCaptureError::AuthRequired(_))
        ));
        assert_eq!(lock_state(&harness.state).fetch_expressions.len(), 1);
        harness.task.abort();
    }
    Ok(())
}

#[tokio::test]
async fn google_cloud_stages_preserve_trial_while_credits_add_expiry() -> TestResult {
    let harness = Harness::start(Scenario::GoogleCloudStages, vec![]).await?;
    let account = target(UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901");
    let result = capture_single(
        &harness.discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    let payload: Value = serde_json::from_slice(&result.payload)?;
    assert_eq!(payload["identity"], "012345-ABCDEF-678901");
    assert_eq!(payload["balance"]["available_minor"], 8000.0);
    assert!(payload["balance"]["expires_at"].as_i64().is_some());
    assert_eq!(payload["trial_active"], true);
    assert_eq!(payload["offer"]["kind"], "free-trial-upgrade");
    assert_eq!(harness.closed(), vec!["tab-1"]);
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn google_cloud_network_metadata_survives_dom_balance_and_later_reading() -> TestResult {
    let harness = Harness::start(Scenario::GoogleCloudNetworkMetadata, vec![]).await?;
    let account = target(UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901");
    let result = capture_single(
        &harness.discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    let payload: Value = serde_json::from_slice(&result.payload)?;
    assert_eq!(payload["balance"]["label"], "Welcome credit");
    assert_eq!(payload["balance"]["expires_at"], 1_900_000_000);
    assert_eq!(payload["trial_active"], true);
    assert_eq!(payload["grants_verified"], true);
    assert_eq!(payload["offer"]["kind"], "free-trial-upgrade");
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn google_cloud_attach_survives_welcome_redirect_before_billing() -> TestResult {
    let harness = Harness::start(Scenario::GcpRedirectGrace, vec![]).await?;
    let account = target(UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901");
    let result = capture_single(
        &harness.discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    let payload: Value = serde_json::from_slice(&result.payload)?;
    assert_eq!(payload["identity"], "012345-ABCDEF-678901");
    assert_eq!(payload["balance"]["available_minor"], 12500.0);
    assert!(payload["balance"]["expires_at"].as_i64().is_some());
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn capture_single_retries_sign_in_failure_in_other_browser_contexts() -> TestResult {
    let harness = Harness::start(
        Scenario::SignInFirstContext,
        vec![Some("profile-a".to_owned()), Some("profile-b".to_owned())],
    )
    .await?;
    let account = target(UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901");
    let result = capture_single(
        &harness.discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    let payload: Value = serde_json::from_slice(&result.payload)?;
    assert_eq!(payload["identity"], "012345-ABCDEF-678901");
    let created = harness.created();
    assert_eq!(created.len(), 2);
    assert_eq!(created[0]["browserContextId"], "profile-a");
    assert_eq!(created[1]["browserContextId"], "profile-b");
    assert_eq!(harness.closed(), vec!["tab-1", "tab-2"]);
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn attach_falls_back_past_stale_port_file_to_live_browser() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiDomHeadline, vec![]).await?;
    let dead_listener = TcpListener::bind("127.0.0.1:0").await?;
    let dead_port = dead_listener.local_addr()?.port();
    drop(dead_listener);
    let stale_port = harness.temp.path().join("DevToolsActivePort.stale");
    std::fs::write(
        &stale_port,
        format!("{dead_port}\n/devtools/browser/stale\n"),
    )?;
    std::fs::set_permissions(&stale_port, std::fs::Permissions::from_mode(0o600))?;
    let discovery = BrowserAttachDiscovery::default()
        .with_devtools_active_port(stale_port)
        .with_devtools_active_port(harness.active_port.clone());
    let account = target(UsageProvider::OpenAiPlatform, "org-expected");
    let output = capture_single(
        &discovery,
        &account,
        AttachMode::Interactive,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await?;
    let payload: Value = serde_json::from_slice(&output.payload)?;
    assert_eq!(payload["identity"], "org-expected");
    assert_eq!(harness.closed(), vec!["tab-1"]);
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn attach_validates_port_file_permissions_path_and_root_detach() -> TestResult {
    let temp = TempDir::new()?;
    let account = target(UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901");
    for (filename, contents, mode) in [
        ("writable", "9222\n/devtools/browser/abc\n", 0o622),
        ("bad-path", "9222\n/not-devtools/abc?x=1\n", 0o600),
    ] {
        let path = temp.path().join(filename);
        std::fs::write(&path, contents)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
        let discovery = BrowserAttachDiscovery::default().with_devtools_active_port(path);
        assert!(matches!(
            capture_single(
                &discovery,
                &account,
                AttachMode::Interactive,
                &test_clock(),
                &CancellationToken::new(),
            )
            .await,
            Err(BrowserCaptureError::Protocol(_))
        ));
    }

    let symlink_target = temp.path().join("port-real");
    std::fs::write(&symlink_target, "9222\n/devtools/browser/abc\n")?;
    std::fs::set_permissions(&symlink_target, std::fs::Permissions::from_mode(0o600))?;
    let symlink = temp.path().join("port-link");
    std::os::unix::fs::symlink(&symlink_target, &symlink)?;
    let discovery = BrowserAttachDiscovery::default().with_devtools_active_port(symlink);
    assert!(matches!(
        capture_single(
            &discovery,
            &account,
            AttachMode::Interactive,
            &test_clock(),
            &CancellationToken::new(),
        )
        .await,
        Err(BrowserCaptureError::Protocol(_))
    ));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let server = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut socket) = accept_async(stream).await else {
            return;
        };
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let Ok(request) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(id) = request["id"].as_u64() else {
                continue;
            };
            let result = match request["method"].as_str().unwrap_or_default() {
                "Target.getTargets" => json!({"targetInfos": []}),
                "Target.createTarget" => json!({"targetId": "detach-tab"}),
                "Target.attachToTarget" => json!({"sessionId": "detach-session"}),
                "Page.navigate" => json!({"frameId": "detach-frame"}),
                "Runtime.evaluate" => break,
                _ => json!({}),
            };
            if respond(&mut socket, id, result).await.is_none() {
                break;
            }
        }
    });
    let detach_port = temp.path().join("port-detach");
    std::fs::write(&detach_port, format!("{port}\n/devtools/browser/detach\n"))?;
    std::fs::set_permissions(&detach_port, std::fs::Permissions::from_mode(0o600))?;
    let discovery = BrowserAttachDiscovery::default().with_devtools_active_port(detach_port);
    assert!(matches!(
        capture_single(
            &discovery,
            &account,
            AttachMode::Interactive,
            &test_clock(),
            &CancellationToken::new(),
        )
        .await,
        Err(BrowserCaptureError::Protocol(_))
    ));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn same_second_browser_capture_and_refresh_succeeds() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiDomHeadline, vec![]).await?;
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let mut registry = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        "Same second",
        "org-expected",
    )?;
    drop(registry);
    let service = OwnedLogin::new(
        path.clone(),
        ProviderEndpoints::real(),
        Arc::new(test_clock()),
        vault,
    )
    .with_browser_attach_discovery(harness.discovery.clone());
    let cancel = CancellationToken::new();
    service.capture_browser_account(id, None, &cancel).await?;
    service.capture_browser_account(id, None, &cancel).await?;
    let registry = AccountRegistry::with_vault(&path, MemoryVault::shared())?;
    let snapshot = registry
        .snapshots()?
        .into_iter()
        .find(|(account, _, _)| account.id == id)
        .and_then(|(_, _, snapshot)| snapshot)
        .ok_or("missing browser snapshot")?;
    assert_eq!(
        snapshot["resources"]["platformCredits"]["available"],
        1000.0
    );
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn superseded_batch_snapshot_is_ignored_without_failure() -> TestResult {
    let harness = Harness::start(Scenario::OpenAiDomHeadline, vec![]).await?;
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.db");
    let clock = Arc::new(test_clock());
    clock.advance(Duration::from_secs(1000));
    let fetched_at = jackin_core::Clock::now(clock.as_ref()).0 + 1;
    let service = OwnedLogin::new(
        path.clone(),
        ProviderEndpoints::real(),
        clock,
        MemoryVault::shared(),
    )
    .with_browser_attach_discovery(harness.discovery.clone());
    let existing = json!({
        "identity": "org-expected",
        "resources": {
            "platformCredits": {
                "kind": "balance",
                "available": 5000.0,
                "unit": "usd",
                "exponent": 2
            }
        }
    });
    let persisted = existing.clone();
    let id = service
        .with_registry(move |mut db| {
            let id = db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                "Platform",
                "org-expected",
            )?;
            let version = db.version(id)?;
            db.put_snapshot(id, version, fetched_at, &persisted)?;
            Ok(id)
        })
        .await?;
    let account = service
        .open_registry()?
        .list()?
        .into_iter()
        .find(|account| account.id == id)
        .ok_or("missing browser account")?;
    let outcomes = service
        .refresh_browser_accounts(
            std::slice::from_ref(&account),
            RefreshTrigger::Manual,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(outcomes.get(&id), Some(Ok(None))));
    let db = service.open_registry()?;
    assert!(db.failure(id)?.is_none());
    let (_, fetched, payload) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .ok_or("missing browser snapshot")?;
    assert_eq!(fetched, Some(fetched_at));
    assert_eq!(payload, Some(existing));
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn batch_uses_six_unique_open_contexts_and_falls_back_to_default_context() -> TestResult {
    let contexts = (0..8)
        .map(|index| Some(format!("context-{index}")))
        .collect();
    let harness = Harness::start(Scenario::SignedOut, contexts).await?;
    let account = target(UsageProvider::OpenAiPlatform, "org-expected");
    let outcomes = capture_batch(
        &harness.discovery,
        std::slice::from_ref(&account),
        AttachMode::Opportunistic,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        outcomes.get(&account.account_id),
        Some(BrowserBatchOutcome::Skipped(
            jackin_usage::SkipReason::BrowserSignInRequired
        ))
    ));
    let created = harness.created();
    assert_eq!(created.len(), 6);
    let contexts: Vec<_> = created
        .iter()
        .filter_map(|params| params["browserContextId"].as_str())
        .collect();
    assert_eq!(
        contexts,
        vec![
            "context-0",
            "context-1",
            "context-2",
            "context-3",
            "context-4",
            "context-5"
        ]
    );
    assert!(created.iter().all(|params| params["background"] == true));
    assert_eq!(harness.closed().len(), 6);
    harness.task.abort();

    let fallback = Harness::start(Scenario::SignedOut, vec![None, None]).await?;
    let outcomes = capture_batch(
        &fallback.discovery,
        std::slice::from_ref(&account),
        AttachMode::Opportunistic,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        outcomes.get(&account.account_id),
        Some(BrowserBatchOutcome::Skipped(
            jackin_usage::SkipReason::BrowserSignInRequired
        ))
    ));
    assert_eq!(fallback.created().len(), 1);
    assert!(fallback.created()[0].get("browserContextId").is_none());
    fallback.task.abort();
    Ok(())
}

#[tokio::test]
async fn signed_out_refresh_is_skipped_without_recording_a_failure() -> TestResult {
    let harness = Harness::start(Scenario::SignedOut, vec![None]).await?;
    let temp = TempDir::new()?;
    let path = temp.path().join("usage/accounts.db");
    let mut registry = AccountRegistry::with_vault(&path, MemoryVault::shared())?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        "Platform",
        "org-expected",
    )?;
    let service = OwnedLogin::new(
        path.clone(),
        ProviderEndpoints::real(),
        Arc::new(FakeClock::new()),
        MemoryVault::shared(),
    )
    .with_browser_attach_discovery(harness.discovery.clone());
    let account = registry
        .list()?
        .into_iter()
        .find(|account| account.id == id)
        .ok_or("missing browser account")?;
    let outcomes = service
        .refresh_browser_accounts(
            std::slice::from_ref(&account),
            RefreshTrigger::Manual,
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(
        outcomes.get(&id),
        Some(Ok(Some(jackin_usage::SkipReason::BrowserSignInRequired)))
    ));
    assert!(registry.failure(id)?.is_none());
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn cancelled_batch_closes_the_created_tab_without_closing_chrome() -> TestResult {
    let harness = Harness::start(Scenario::Waiting, vec![]).await?;
    let created_notify = Arc::new(Notify::new());
    lock_state(&harness.state).created_notify = Some(Arc::clone(&created_notify));
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let discovery = harness.discovery.clone();
        let cancel = cancel.clone();
        async move {
            capture_single(
                &discovery,
                &target(UsageProvider::OpenAiPlatform, "org-expected"),
                AttachMode::Interactive,
                &test_clock(),
                &cancel,
            )
            .await
        }
    });
    created_notify.notified().await;
    cancel.cancel();
    assert!(matches!(task.await?, Err(BrowserCaptureError::Cancelled)));
    assert_eq!(harness.closed(), vec!["tab-1"]);
    assert_eq!(lock_state(&harness.state).browser_close_calls, 0);
    harness.task.abort();
    Ok(())
}

#[tokio::test]
async fn refused_devtools_connection_is_a_browser_not_connected_skip() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    drop(listener);
    let temp = TempDir::new()?;
    let active_port = temp.path().join("DevToolsActivePort");
    std::fs::write(&active_port, format!("{port}\n/devtools/browser\n"))?;
    std::fs::set_permissions(&active_port, std::fs::Permissions::from_mode(0o600))?;
    let discovery = BrowserAttachDiscovery::default().with_devtools_active_port(active_port);
    let account = target(UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901");
    let outcomes = capture_batch(
        &discovery,
        std::slice::from_ref(&account),
        AttachMode::Opportunistic,
        &test_clock(),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        outcomes.get(&account.account_id),
        Some(BrowserBatchOutcome::Skipped(
            jackin_usage::SkipReason::BrowserNotConnected
        ))
    ));
    Ok(())
}

mod restored_extraction_regressions {
    use std::error::Error;

    use jackin_usage::browser_capture::extract::{
        AuthGate, CapturedResponse, ExtractOutcome, PageSnapshot, detect_auth_or_challenge,
        extract_google_cloud_billing, extract_openai_platform,
    };
    use serde_json::{Value, json};

    type Result<T> = std::result::Result<T, Box<dyn Error>>;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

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
            body: json!({"state": "eligible", "detail": "Share prompts for free tokens"})
                .to_string(),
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

        let headline_only_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/credit-grants"
                .to_owned(),
            title: "Credit grants".to_owned(),
            text: "org-alpha\nCredit balance\n$42.50".to_owned(),
        };
        let ExtractOutcome::Ready(headline_bytes) =
            extract_openai_platform("org-alpha", &headline_only_page, &[], &[], NOW)
        else {
            return Err("expected headline-only OpenAI DOM balance".into());
        };
        let headline: Value = serde_json::from_slice(&headline_bytes)?;
        assert_eq!(headline["grants_verified"], false);
        let grants_page = PageSnapshot {
            text: "org-alpha\nCredit balance\n$42.50\nGrant expires May 15, 2027".to_owned(),
            ..headline_only_page.clone()
        };
        let ExtractOutcome::Ready(grants_bytes) =
            extract_openai_platform("org-alpha", &grants_page, &[], &[], NOW)
        else {
            return Err("expected OpenAI DOM grant expiry row".into());
        };
        let grants: Value = serde_json::from_slice(&grants_bytes)?;
        assert_eq!(grants["grants_verified"], true);

        assert!(matches!(
            extract_openai_platform("org-alpha", &openai_page, &[], &[], NOW),
            ExtractOutcome::Pending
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
    fn openai_data_sharing_api_preserves_offer_value_and_unit() -> Result<()> {
        let page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\n$20.00".to_owned(),
        };
        let grants = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/billing/credit_grants".to_owned(),
            status: 200,
            request_org_header: Some("org-alpha".to_owned()),
            body: json!({"total_available": 20.0}).to_string(),
        };
        let offer = CapturedResponse {
            url: "https://api.openai.com/v1/dashboard/data_sharing/status".to_owned(),
            status: 200,
            request_org_header: Some("org-alpha".to_owned()),
            body: json!({"state": "eligible", "value": 1_000_000, "unit": "tokens"}).to_string(),
        };
        let ExtractOutcome::Ready(bytes) = extract_openai_platform(
            "org-alpha",
            &page,
            &[grants, offer],
            &["org-alpha".to_owned()],
            NOW,
        ) else {
            return Err("expected OpenAI data-sharing extraction".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(value["offer"]["value"], 1_000_000.0);
        assert_eq!(value["offer"]["unit"], "tokens");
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
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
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
                url: "https://platform.openai.com/settings/organization/billing/overview"
                    .to_owned(),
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
    #[test]
    fn security_regressions_host_spoof_cross_org_currency_and_expiry_scan() -> Result<()> {
        let openai_page = PageSnapshot {
            url: "https://platform.openai.com/settings/organization/billing/overview".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading".to_owned(),
        };
        let evil_resp = CapturedResponse {
            url: "https://api.openai.com.evil.example/v1/dashboard/billing/credit_grants"
                .to_owned(),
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
            text: "Trial expires soon\nCloud credit balance CA$100.00\nExpires May 15, 2027"
                .to_owned(),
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
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({"currencyCode": "USD", "units": "123", "nanos": 500_000_000}).to_string(),
        };
        let gcp_trailing_meta = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/alerts"
                .to_owned(),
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

        Ok(())
    }
    #[test]
    fn gcp_network_binding_localized_decimals_and_balance_window_scoping() -> Result<()> {
        let empty_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Credit balance\nLoading...\n\nBilling details\nCost this month\nUS$42.00"
                .to_owned(),
        };
        let other_account_resp = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/999999-OTHER1-000000/credits"
                .to_owned(),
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
            return Err(
                "expected Ready for non-default member org without org id in innerText".into(),
            );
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

        let conflicting_defaults = CapturedResponse {
            url: "https://api.openai.com/v1/organizations".to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "data": [
                    {"id": "org-personal", "is_default": true},
                    {"id": "org-work", "is_default": true}
                ]
            })
            .to_string(),
        };
        assert!(matches!(
            extract_openai_platform(
                "org-work",
                &page_without_org_in_text,
                &[conflicting_defaults],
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
            return Err(
                "expected Ready when OpenAI-Organization explicitly matches org-work".into(),
            );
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
    async fn gcp_nested_proto_money_arrays_and_picker_redirect_gate() -> Result<()> {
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
        let ExtractOutcome::Ready(bytes) = extract_google_cloud_billing(
            "012345-ABCDEF-678901",
            &gcp_page,
            &[nested_money_resp],
            NOW,
        ) else {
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
        let ExtractOutcome::Ready(arr_bytes) = extract_google_cloud_billing(
            "012345-ABCDEF-678901",
            &gcp_page,
            &[array_money_resp],
            NOW,
        ) else {
            return Err("expected array nested proto Money GCP extraction".into());
        };
        let arr_parsed: Value = serde_json::from_slice(&arr_bytes)?;
        assert_eq!(arr_parsed["balance"]["available_minor"], 15100.0);
        assert_eq!(arr_parsed["balance"]["currency"], "EUR");
        let picker_page = PageSnapshot {
            url: "https://console.cloud.google.com/billing".to_owned(),
            title: "Billing".to_owned(),
            text: "Select a billing account".to_owned(),
        };
        assert!(matches!(
            extract_google_cloud_billing("012345-ABCDEF-678901", &picker_page, &[], NOW),
            ExtractOutcome::AuthRequired(_)
        ));
        Ok(())
    }

    #[test]
    fn gcp_expiry_accepts_float_rfc3339_integer_and_proto_date_values() -> Result<()> {
        let page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading".to_owned(),
        };
        for (expiry, expected) in [
            (json!(1_900_000_000.75), 1_900_000_000),
            (json!("2030-03-17T17:46:40Z"), 1_900_000_000),
            (json!(1_900_000_000_i64), 1_900_000_000),
            (json!({"year": 2030, "month": 3, "day": 17}), 1_899_936_000),
        ] {
            let response = CapturedResponse {
                url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                    .to_owned(),
                status: 200,
                request_org_header: None,
                body: json!({
                    "remainingAmount": {
                        "currencyCode": "USD",
                        "units": "123",
                        "nanos": 500_000_000
                    },
                    "expirationTime": expiry
                })
                .to_string(),
            };
            let ExtractOutcome::Ready(bytes) =
                extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[response], NOW)
            else {
                return Err("expected GCP timestamp response to be ready".into());
            };
            let value: Value = serde_json::from_slice(&bytes)?;
            assert_eq!(value["balance"]["expires_at"], expected);
        }
        let expired = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "remainingAmount": {
                    "currencyCode": "USD",
                    "units": "123",
                    "nanos": 500_000_000
                },
                "expirationTime": 1_700_000_000
            })
            .to_string(),
        };
        let ExtractOutcome::Ready(bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[expired], NOW)
        else {
            return Err("expected expired GCP grant balance to remain ready".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert!(value["balance"]["expires_at"].is_null());
        assert_eq!(value["grants_verified"], false);
        Ok(())
    }

    #[test]
    fn gcp_uses_newest_balance_and_trial_metadata_across_responses() -> Result<()> {
        let page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Loading".to_owned(),
        };
        let older = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "remainingAmount": {"currencyCode": "USD", "units": 100},
                "expirationTime": NOW + 1000,
                "trialActive": true
            })
            .to_string(),
        };
        let newer = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "remainingAmount": {"currencyCode": "USD", "units": 80},
                "expirationTime": NOW + 2000,
                "trialActive": false
            })
            .to_string(),
        };
        let ExtractOutcome::Ready(bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[older, newer], NOW)
        else {
            return Err("expected GCP network extraction".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(value["balance"]["available_minor"], 8000.0);
        assert_eq!(value["balance"]["expires_at"], NOW + 1000);
        assert_eq!(value["trial_active"], false);
        Ok(())
    }

    #[test]
    fn gcp_dom_balance_keeps_network_expiry_trial_and_credit_label() -> Result<()> {
        let page = PageSnapshot {
            url: "https://console.cloud.google.com/billing/012345-ABCDEF-678901".to_owned(),
            title: "Billing".to_owned(),
            text: "Free Trial credit remaining\nUS$80.00".to_owned(),
        };
        let metadata = CapturedResponse {
            url: "https://console.cloud.google.com/m/billing/012345-ABCDEF-678901/credits"
                .to_owned(),
            status: 200,
            request_org_header: None,
            body: json!({
                "trialActive": true,
                "expirationTime": 1_900_000_000,
                "description": "Welcome credit"
            })
            .to_string(),
        };
        let ExtractOutcome::Ready(bytes) =
            extract_google_cloud_billing("012345-ABCDEF-678901", &page, &[metadata], NOW)
        else {
            return Err("expected GCP DOM balance with network metadata".into());
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(value["balance"]["available_minor"], 8000.0);
        assert_eq!(value["balance"]["expires_at"], 1_900_000_000);
        assert_eq!(value["balance"]["label"], "Welcome credit");
        assert_eq!(value["trial_active"], true);
        assert_eq!(value["grants_verified"], true);
        Ok(())
    }
}
