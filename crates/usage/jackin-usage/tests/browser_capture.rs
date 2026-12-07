// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, MutexGuard};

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
    GoogleCloudStages,
    SignedOut,
    Waiting,
}

#[derive(Default)]
struct MockState {
    contexts: Vec<Option<String>>,
    current_urls: HashMap<String, String>,
    session_targets: HashMap<String, String>,
    created: Vec<Value>,
    closed: Vec<String>,
    fetch_expressions: Vec<String>,
    browser_close_calls: usize,
    created_notify: Option<Arc<Notify>>,
    response_bodies: HashMap<String, String>,
}

struct Harness {
    _temp: TempDir,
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
            if let Ok((stream, _)) = listener.accept().await
                && let Ok(socket) = accept_async(stream).await
            {
                serve(socket, task_state, scenario).await;
            }
        });
        Ok(Self {
            _temp: temp,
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
    let _sent = respond(socket, id, json!({"frameId": "frame-main"})).await;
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
                "headers": {"Authorization": "Bearer transient-capture-token"}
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
        lock_state(state).fetch_expressions.push(expression);
        let body = json!({
            "total_available": 20.0,
            "grants": {"data": [{"grant_amount": 20.0, "used_amount": 0.0, "expires_at": 1_900_000_000}]}
        });
        let _sent = respond(
            socket,
            id,
            json!({"result": {"value": {"status": 200, "body": body}}}),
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
        let page = page_for(scenario, &url);
        let _sent = respond(socket, id, json!({"result": {"value": page}})).await;
    }
}

fn page_for(scenario: Scenario, current_url: &str) -> Value {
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
    assert_eq!(payload["offer"]["state"], "enrolled");
    assert!(!result.offer_inconclusive);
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
