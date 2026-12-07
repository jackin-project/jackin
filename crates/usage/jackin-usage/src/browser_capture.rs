// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod cdp;
pub mod extract;
pub mod profile;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::time::Duration;

use jackin_core::{Clock, plain};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::accounts::UsageProvider;

pub use profile::{BrowserExecutable, SystemBrowserLauncher};

const HEADLESS_TIMEOUT: Duration = Duration::from_secs(60);
const INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(300);
const GCP_REDIRECT_GRACE: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(200);
const EVENT_DRAIN_SLICE: Duration = Duration::from_millis(50);
const MAX_EVENTS_PER_DRAIN: usize = 512;
const MAX_TRACKED_REQUESTS: usize = 256;
const MAX_STORED_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOCAL_STORAGE_BYTES: usize = 64 * 1024;

const SNAPSHOT_JS: &str = "(() => ({ url: String(location.href || ''), title: String(document.title || ''), text: document.body ? String(document.body.innerText || '') : '' }))()";
const HARVEST_STORAGE_JS: &str = "(() => { try { const entries = []; for (let i = 0; i < window.localStorage.length; i++) { const k = window.localStorage.key(i); if (k !== null) { const v = window.localStorage.getItem(k); if (v !== null) entries.push([String(k), String(v)]); } } return { origin: String(location.origin || ''), entries }; } catch (_) { return null; } })()";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    InteractiveLogin,
    Headless,
    AttachExisting,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CdpCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    #[serde(default)]
    pub expires: Option<f64>,
    #[serde(default, rename = "httpOnly")]
    pub http_only: bool,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, rename = "sameSite")]
    pub same_site: Option<String>,
}

impl fmt::Debug for CdpCookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CdpCookie")
            .field("name", &self.name)
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("value", &"<redacted>")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OriginStorage {
    pub origin: String,
    pub entries: Vec<(String, String)>,
}

impl fmt::Debug for OriginStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OriginStorage")
            .field("origin", &self.origin)
            .field("entries", &self.entries.len())
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct BrowserSessionState {
    pub cookies: Vec<CdpCookie>,
    #[serde(default)]
    pub storage: Option<OriginStorage>,
}

impl fmt::Debug for BrowserSessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserSessionState")
            .field("cookies", &self.cookies.len())
            .field("storage", &self.storage)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct BrowserCaptureRequest {
    pub account_id: Uuid,
    pub provider: UsageProvider,
    pub expected_identity: String,
    pub preferred_browser: Option<String>,
    pub mode: CaptureMode,
    pub proxy_url: Option<String>,
    pub session: Option<BrowserSessionState>,
}

#[derive(Clone, Debug)]
pub struct BrowserCaptureOutput {
    pub payload_json: Vec<u8>,
    pub browser: String,
    pub session: BrowserSessionState,
}

#[derive(Debug, Error)]
pub enum BrowserCaptureError {
    #[error(
        "no supported Chromium browser found; install Google Chrome, Chromium, Brave, or Microsoft Edge"
    )]
    BrowserNotFound,
    #[error("{}", plain(.0))]
    AuthRequired(String),
    #[error("{}", plain(.0))]
    Parse(String),
    #[error("{}", plain(.0))]
    Protocol(String),
    #[error("browser capture timed out")]
    Timeout,
    #[error("browser capture cancelled")]
    Cancelled,
    #[error("browser profile directory must be private and user-owned")]
    PrivateProfile,
    #[error("usage proxy with embedded credentials cannot be passed to an isolated browser")]
    UnsupportedProxy,
}

fn allowed_cookie_suffixes(provider: UsageProvider) -> &'static [&'static str] {
    match provider {
        UsageProvider::OpenAiPlatform => &["openai.com", "chatgpt.com", "auth0.com"],
        UsageProvider::GoogleCloudBilling => &["google.com", "googleusercontent.com"],
        _ => &[],
    }
}

fn allowed_storage_origin(provider: UsageProvider) -> Option<&'static str> {
    match provider {
        UsageProvider::OpenAiPlatform => Some("https://platform.openai.com"),
        UsageProvider::GoogleCloudBilling => Some("https://console.cloud.google.com"),
        _ => None,
    }
}

fn is_strict_cookie_host(host: &str) -> bool {
    if host.is_empty()
        || host.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(ch, '/' | '\\' | '?' | '#' | '@' | ':')
        })
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(&format!("https://{host}/")) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && parsed.path() == "/"
        && parsed.host_str() == Some(host)
}

fn domain_allowed(provider: UsageProvider, domain: &str) -> bool {
    let normalized = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    if !is_strict_cookie_host(&normalized) {
        return false;
    }
    allowed_cookie_suffixes(provider)
        .iter()
        .any(|suffix| normalized == *suffix || normalized.ends_with(&format!(".{suffix}")))
}

fn cookie_to_cdp_param(cookie: &CdpCookie) -> Option<Value> {
    let trimmed_domain = cookie.domain.trim();
    let mut obj = if cookie.name.starts_with("__Host-") {
        if trimmed_domain.starts_with('.') || cookie.path != "/" {
            return None;
        }
        let host = trimmed_domain.to_ascii_lowercase();
        if !is_strict_cookie_host(&host) {
            return None;
        }
        json!({
            "name": cookie.name,
            "value": cookie.value,
            "url": format!("https://{host}/"),
            "path": "/",
            "httpOnly": cookie.http_only,
            "secure": true,
        })
    } else {
        let host = trimmed_domain.trim_start_matches('.').to_ascii_lowercase();
        if !is_strict_cookie_host(&host) {
            return None;
        }
        json!({
            "name": cookie.name,
            "value": cookie.value,
            "domain": trimmed_domain,
            "path": cookie.path,
            "httpOnly": cookie.http_only,
            "secure": cookie.secure,
        })
    };
    if let Some(expires) = cookie.expires
        && expires.is_finite()
        && expires > 0.0
    {
        obj["expires"] = json!(expires);
    }
    if let Some(same_site) = &cookie.same_site {
        obj["sameSite"] = json!(same_site);
    }
    Some(obj)
}

fn build_storage_restore_script(storage: &OriginStorage) -> Option<String> {
    if storage.entries.is_empty() {
        return None;
    }
    let origin_lit = serde_json::to_string(&storage.origin).ok()?;
    let entries_lit = serde_json::to_string(&storage.entries).ok()?;
    Some(format!(
        "(() => {{ try {{ if (location.origin === {origin_lit}) {{ for (const [k, v] of {entries_lit}) {{ window.localStorage.setItem(k, v); }} }} }} catch (_) {{}} }})();"
    ))
}

fn filter_storage(provider: UsageProvider, raw: Value) -> Option<OriginStorage> {
    let allowed = allowed_storage_origin(provider)?;
    let origin = raw["origin"].as_str()?;
    if !origin.eq_ignore_ascii_case(allowed) {
        return None;
    }
    let items = raw["entries"].as_array()?;
    let mut entries = Vec::new();
    let mut total_bytes = 0usize;
    for item in items {
        let Some(pair) = item.as_array() else {
            continue;
        };
        if pair.len() != 2 {
            continue;
        }
        let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) else {
            continue;
        };
        let size = k.len().saturating_add(v.len());
        if total_bytes.saturating_add(size) > MAX_LOCAL_STORAGE_BYTES {
            break;
        }
        total_bytes = total_bytes.saturating_add(size);
        entries.push((k.to_owned(), v.to_owned()));
    }
    (!entries.is_empty()).then(|| OriginStorage {
        origin: allowed.to_owned(),
        entries,
    })
}

pub(crate) fn is_valid_identity_segment(expected_identity: &str) -> bool {
    let trimmed = expected_identity.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && !trimmed.contains("..")
        && !trimmed.chars().any(|ch| {
            ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '\\' | '?' | '#' | '%')
        })
}

fn validate_identity_segment(expected_identity: &str) -> Result<(), BrowserCaptureError> {
    if !is_valid_identity_segment(expected_identity) {
        return Err(BrowserCaptureError::Protocol(
            "invalid account identity for browser capture".to_owned(),
        ));
    }
    Ok(())
}

fn entry_url(
    provider: UsageProvider,
    expected_identity: &str,
) -> Result<String, BrowserCaptureError> {
    validate_identity_segment(expected_identity)?;
    match provider {
        UsageProvider::OpenAiPlatform => {
            Ok("https://platform.openai.com/settings/organization/billing/overview".to_owned())
        }
        UsageProvider::GoogleCloudBilling => Ok(format!(
            "https://console.cloud.google.com/billing/{}",
            expected_identity.trim()
        )),
        _ => Err(BrowserCaptureError::Protocol(
            "automated browser capture is supported only for OpenAI Platform and Google Cloud Billing"
                .to_owned(),
        )),
    }
}

fn is_interesting_url(provider: UsageProvider, url: &str) -> bool {
    match provider {
        UsageProvider::OpenAiPlatform => extract::parse_https_host(url, "api.openai.com")
            .is_some_and(|parsed| {
                let path = parsed.path().to_ascii_lowercase();
                path.contains("credit_grants")
                    || path.contains("data_sharing")
                    || path.contains("data_controls")
                    || path.contains("/organizations")
                    || path.contains("/organization")
                    || path.contains("/dashboard/billing")
                    || path.contains("/v1/me")
                    || path.contains("/onboarding/login")
            }),
        UsageProvider::GoogleCloudBilling => {
            extract::parse_https_host(url, "console.cloud.google.com")
                .is_some_and(|parsed| parsed.path().to_ascii_lowercase().starts_with("/m/billing"))
                || extract::parse_https_host(url, "cloudbilling.clients6.google.com").is_some()
        }
        _ => false,
    }
}

fn is_gcp_redirect_url(provider: UsageProvider, url: &str) -> bool {
    if provider != UsageProvider::GoogleCloudBilling {
        return false;
    }
    let Some(parsed) = extract::parse_https_host(url, "console.cloud.google.com") else {
        return false;
    };
    let path = parsed.path().trim_end_matches('/').to_ascii_lowercase();
    path == "/welcome" || path.starts_with("/welcome/") || path == "/billing"
}

struct TrackedRequest {
    url: String,
    status: u16,
    org_header: Option<String>,
}

fn extract_org_header(params: &Value) -> Option<String> {
    params["request"]["headers"]
        .as_object()?
        .iter()
        .find_map(|(k, v)| {
            k.eq_ignore_ascii_case("openai-organization")
                .then(|| v.as_str().map(str::to_owned))
                .flatten()
        })
}

struct SessionState {
    root_session_id: String,
    root_target_id: String,
    root_detached: bool,
    main_frame_id: Option<String>,
    tracked_targets: BTreeSet<String>,
    target_to_session: BTreeMap<String, String>,
    active_sessions: BTreeSet<String>,
    child_iframe_sessions: BTreeSet<String>,
    requests: BTreeMap<(String, String), TrackedRequest>,
    responses: VecDeque<extract::CapturedResponse>,
    response_bytes: usize,
    observed_orgs: Vec<String>,
    noted_mismatches: BTreeSet<String>,
    noted_status: BTreeSet<String>,
}

impl SessionState {
    fn new(root_session_id: String, root_target_id: String, main_frame_id: Option<String>) -> Self {
        let mut tracked_targets = BTreeSet::new();
        tracked_targets.insert(root_target_id.clone());
        let mut target_to_session = BTreeMap::new();
        target_to_session.insert(root_target_id.clone(), root_session_id.clone());
        let mut active_sessions = BTreeSet::new();
        active_sessions.insert(root_session_id.clone());
        Self {
            root_session_id,
            root_target_id,
            root_detached: false,
            main_frame_id,
            tracked_targets,
            target_to_session,
            active_sessions,
            child_iframe_sessions: BTreeSet::new(),
            requests: BTreeMap::new(),
            responses: VecDeque::new(),
            response_bytes: 0,
            observed_orgs: Vec::new(),
            noted_mismatches: BTreeSet::new(),
            noted_status: BTreeSet::new(),
        }
    }

    fn reset_captured_state(&mut self) {
        self.requests.clear();
        self.responses.clear();
        self.response_bytes = 0;
        self.observed_orgs.clear();
    }

    fn push_response(&mut self, response: extract::CapturedResponse) {
        let len = response.body.len();
        if len > MAX_STORED_RESPONSE_BYTES {
            return;
        }
        while self.response_bytes.saturating_add(len) > MAX_STORED_RESPONSE_BYTES {
            let Some(evicted) = self.responses.pop_front() else {
                break;
            };
            self.response_bytes = self.response_bytes.saturating_sub(evicted.body.len());
        }
        self.response_bytes = self.response_bytes.saturating_add(len);
        self.responses.push_back(response);
    }

    async fn register_child_session(
        &mut self,
        client: &mut cdp::CdpClient,
        child_session_id: String,
        target_id: Option<&str>,
        target_type: Option<&str>,
        waiting_for_debugger: bool,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        if let Some(tid) = target_id {
            self.tracked_targets.insert(tid.to_owned());
            self.target_to_session
                .insert(tid.to_owned(), child_session_id.clone());
        }
        if !self.active_sessions.insert(child_session_id.clone()) {
            return Ok(());
        }
        if target_type == Some("iframe") {
            self.child_iframe_sessions.insert(child_session_id.clone());
        }
        client
            .enable_child_domains(&child_session_id, cancel)
            .await?;
        if waiting_for_debugger {
            client
                .call_optional(
                    Some(&child_session_id),
                    "Runtime.runIfWaitingForDebugger",
                    json!({}),
                    cancel,
                )
                .await?;
        }
        Ok(())
    }

    async fn handle_target_attached(
        &mut self,
        client: &mut cdp::CdpClient,
        parent_session_id: Option<&str>,
        params: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        let Some(child_sid) = params["sessionId"].as_str() else {
            return Ok(());
        };
        let target_info = &params["targetInfo"];
        let target_id = target_info["targetId"].as_str();
        let target_type = target_info["type"].as_str();
        let opener_id = target_info["openerId"].as_str();
        if let Some(kind) = target_type
            && !matches!(kind, "page" | "iframe" | "webview")
        {
            return Ok(());
        }
        let from_tracked_session =
            parent_session_id.is_some_and(|sid| self.active_sessions.contains(sid));
        let from_tracked_opener = opener_id.is_some_and(|op| self.tracked_targets.contains(op));
        let known_target = target_id.is_some_and(|tid| self.tracked_targets.contains(tid));
        if !from_tracked_session && !from_tracked_opener && !known_target {
            return Ok(());
        }
        let waiting = params["waitingForDebugger"].as_bool().unwrap_or(false);
        self.register_child_session(
            client,
            child_sid.to_owned(),
            target_id,
            target_type,
            waiting,
            cancel,
        )
        .await
    }

    async fn handle_target_created(
        &mut self,
        client: &mut cdp::CdpClient,
        params: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        let target_info = &params["targetInfo"];
        let Some(target_id) = target_info["targetId"].as_str() else {
            return Ok(());
        };
        let target_type = target_info["type"].as_str();
        if let Some(kind) = target_type
            && !matches!(kind, "page" | "iframe" | "webview")
        {
            return Ok(());
        }
        let opener_known = target_info["openerId"]
            .as_str()
            .is_some_and(|op| self.tracked_targets.contains(op));
        if !opener_known || self.target_to_session.contains_key(target_id) {
            return Ok(());
        }
        self.tracked_targets.insert(target_id.to_owned());
        if let Some(child_sid) = client.attach_target_optional(target_id, cancel).await? {
            self.register_child_session(
                client,
                child_sid,
                Some(target_id),
                target_type,
                false,
                cancel,
            )
            .await?;
        }
        Ok(())
    }

    fn handle_target_detached(&mut self, params: &Value) {
        let Some(sid) = params["sessionId"].as_str() else {
            return;
        };
        if sid == self.root_session_id {
            self.root_detached = true;
            return;
        }
        self.active_sessions.remove(sid);
        self.child_iframe_sessions.remove(sid);
        self.target_to_session.retain(|_, v| v != sid);
        self.requests.retain(|(req_sid, _), _| req_sid != sid);
    }

    fn handle_target_destroyed(&mut self, params: &Value) {
        let Some(tid) = params["targetId"].as_str() else {
            return;
        };
        if tid == self.root_target_id {
            self.root_detached = true;
        }
    }

    async fn finish_request(
        &mut self,
        client: &mut cdp::CdpClient,
        session_id: &str,
        params: &Value,
        deadline: tokio::time::Instant,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        let Some(req_id) = params["requestId"].as_str() else {
            return Ok(());
        };
        let Some(tracked) = self
            .requests
            .remove(&(session_id.to_owned(), req_id.to_owned()))
        else {
            return Ok(());
        };
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Some(body) = client
            .get_response_body(session_id, req_id, left, cancel)
            .await?
        {
            self.push_response(extract::CapturedResponse {
                url: tracked.url,
                status: tracked.status,
                request_org_header: tracked.org_header,
                body,
            });
        }
        Ok(())
    }

    async fn handle_event(
        &mut self,
        client: &mut cdp::CdpClient,
        event: cdp::CdpEvent,
        provider: UsageProvider,
        deadline: tokio::time::Instant,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        match event.method.as_str() {
            "Target.attachedToTarget" => {
                self.handle_target_attached(
                    client,
                    event.session_id.as_deref(),
                    &event.params,
                    cancel,
                )
                .await?;
                return Ok(());
            }
            "Target.targetCreated" => {
                self.handle_target_created(client, &event.params, cancel)
                    .await?;
                return Ok(());
            }
            "Target.detachedFromTarget" => {
                self.handle_target_detached(&event.params);
                return Ok(());
            }
            "Target.targetDestroyed" => {
                self.handle_target_destroyed(&event.params);
                return Ok(());
            }
            _ => {}
        }
        let Some(sid) = event
            .session_id
            .as_deref()
            .filter(|sid| self.active_sessions.contains(*sid))
            .map(str::to_owned)
        else {
            return Ok(());
        };
        match event.method.as_str() {
            "Page.frameNavigated" => {
                if sid == self.root_session_id && event.params["frame"]["parentId"].is_null() {
                    self.main_frame_id = event.params["frame"]["id"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| self.main_frame_id.take());
                    self.reset_captured_state();
                }
            }
            "Page.navigatedWithinDocument" => {
                let is_main = sid == self.root_session_id
                    && self
                        .main_frame_id
                        .as_deref()
                        .is_none_or(|main| event.params["frameId"].as_str() == Some(main));
                if is_main {
                    self.reset_captured_state();
                }
            }
            "Network.requestWillBeSent" => {
                let Some(req_id) = event.params["requestId"].as_str() else {
                    return Ok(());
                };
                let Some(url) = event.params["request"]["url"].as_str() else {
                    return Ok(());
                };
                let org_header = extract_org_header(&event.params);
                if let Some(org) = &org_header
                    && extract::parse_https_host(url, "api.openai.com").is_some()
                {
                    self.observed_orgs.push(org.clone());
                }
                if is_interesting_url(provider, url) && self.requests.len() < MAX_TRACKED_REQUESTS {
                    self.requests.insert(
                        (sid, req_id.to_owned()),
                        TrackedRequest {
                            url: url.to_owned(),
                            status: 200,
                            org_header,
                        },
                    );
                }
            }
            "Network.responseReceived" => {
                if let Some(req_id) = event.params["requestId"].as_str()
                    && let Some(tracked) = self.requests.get_mut(&(sid, req_id.to_owned()))
                    && let Some(status) = event.params["response"]["status"].as_u64()
                {
                    tracked.status = u16::try_from(status).unwrap_or(200);
                }
            }
            "Network.loadingFailed" => {
                if let Some(req_id) = event.params["requestId"].as_str() {
                    self.requests.remove(&(sid, req_id.to_owned()));
                }
            }
            "Network.loadingFinished" => {
                self.finish_request(client, &sid, &event.params, deadline, cancel)
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn drain_queued_events(
        &mut self,
        client: &mut cdp::CdpClient,
        provider: UsageProvider,
        deadline: tokio::time::Instant,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        for _ in 0..MAX_EVENTS_PER_DRAIN {
            let Some(event) = client.next_queued_event() else {
                break;
            };
            self.handle_event(client, event, provider, deadline, cancel)
                .await?;
        }
        Ok(())
    }

    async fn drain_events(
        &mut self,
        client: &mut cdp::CdpClient,
        provider: UsageProvider,
        deadline: tokio::time::Instant,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        for _ in 0..MAX_EVENTS_PER_DRAIN {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(BrowserCaptureError::Timeout);
            }
            let slice = remaining.min(EVENT_DRAIN_SLICE);
            let Some(event) = client.next_event(slice, cancel).await? else {
                break;
            };
            self.handle_event(client, event, provider, deadline, cancel)
                .await?;
        }
        Ok(())
    }
}

pub async fn capture(
    launcher: &SystemBrowserLauncher,
    request: BrowserCaptureRequest,
    clock: &dyn Clock,
    notes: Option<mpsc::Sender<String>>,
    cancel: &CancellationToken,
) -> Result<BrowserCaptureOutput, BrowserCaptureError> {
    let url = entry_url(request.provider, &request.expected_identity)?;
    if request.mode == CaptureMode::AttachExisting {
        let endpoints = launcher
            .discover_attach_candidates(request.preferred_browser.as_deref(), cancel)
            .await?;
        let mut last_error = None;
        let mut connected = None;
        for endpoint in endpoints {
            match cdp::CdpClient::connect_websocket(&endpoint.ws_url, cancel).await {
                Ok(client) => {
                    connected = Some((client, endpoint.browser_name));
                    break;
                }
                Err(BrowserCaptureError::Cancelled) => return Err(BrowserCaptureError::Cancelled),
                Err(error) => {
                    last_error = Some(error);
                }
            }
        }
        let Some((mut client, browser_name)) = connected else {
            return Err(last_error.unwrap_or_else(|| {
                BrowserCaptureError::Protocol(
                    "failed to connect to Chrome DevTools WebSocket".to_owned(),
                )
            }));
        };
        let browser = browser_name.to_owned();
        let result = poll_until_ready(&mut client, &url, &request, clock, notes, cancel).await;
        client.close_attached_tab().await;
        drop(client);
        return result.map(|(payload_json, session)| BrowserCaptureOutput {
            payload_json,
            browser,
            session,
        });
    }
    let launched = launcher
        .launch(
            request.mode,
            request.preferred_browser.as_deref(),
            request.proxy_url.as_deref(),
            cancel,
        )
        .await?;
    let browser = launched.browser_name.to_owned();
    let mut process = launched.process;
    let mut client = cdp::CdpClient::from_pipes(launched.tx, launched.rx);
    let result = poll_until_ready(&mut client, &url, &request, clock, notes, cancel).await;
    client.close_browser().await;
    drop(client);
    process.shutdown().await;
    let clean_exit = process.exited_cleanly();
    let diag = match &result {
        Err(BrowserCaptureError::Protocol(message))
            if message == "browser closed DevTools connection" && !clean_exit =>
        {
            Some(process.stderr_tail().await)
        }
        _ => None,
    };
    result
        .map(|(payload_json, session)| BrowserCaptureOutput {
            payload_json,
            browser,
            session,
        })
        .map_err(|error| match (request.mode, error, diag) {
            (_, BrowserCaptureError::Protocol(_), Some(detail)) if !detail.is_empty() => {
                BrowserCaptureError::Protocol(format!(
                    "browser closed DevTools connection: {detail}"
                ))
            }
            (CaptureMode::InteractiveLogin, BrowserCaptureError::Protocol(message), _)
                if message == "browser closed DevTools connection" =>
            {
                BrowserCaptureError::Protocol(
                    "browser window was closed before sign-in finished".to_owned(),
                )
            }
            (_, other, _) => other,
        })
}

fn is_transient_nav_context_error(message: &str) -> bool {
    message.contains("Execution context was destroyed")
        || message.contains("Cannot find context with specified id")
        || message.contains("Inspected target navigated or closed")
}

async fn restore_session(
    client: &mut cdp::CdpClient,
    session_id: &str,
    provider: UsageProvider,
    session: &BrowserSessionState,
    cancel: &CancellationToken,
) -> Result<(), BrowserCaptureError> {
    let cookies: Vec<Value> = session
        .cookies
        .iter()
        .filter(|cookie| domain_allowed(provider, &cookie.domain))
        .filter_map(cookie_to_cdp_param)
        .collect();
    client.set_cookies(session_id, &cookies, cancel).await?;
    if let Some(storage) = &session.storage
        && allowed_storage_origin(provider)
            .is_some_and(|allowed| storage.origin.eq_ignore_ascii_case(allowed))
        && let Some(script) = build_storage_restore_script(storage)
    {
        client
            .add_script_on_new_document(session_id, &script, cancel)
            .await?;
    }
    Ok(())
}

async fn harvest_session(
    client: &mut cdp::CdpClient,
    session_id: &str,
    provider: UsageProvider,
    remaining: Duration,
    cancel: &CancellationToken,
) -> Result<BrowserSessionState, BrowserCaptureError> {
    let raw_cookies = client
        .get_all_cookies(session_id, remaining, cancel)
        .await?;
    let cookies: Vec<CdpCookie> = raw_cookies
        .into_iter()
        .filter_map(|val| serde_json::from_value::<CdpCookie>(val).ok())
        .filter(|cookie| domain_allowed(provider, &cookie.domain))
        .collect();
    let storage = match client
        .evaluate_json(session_id, HARVEST_STORAGE_JS, remaining, cancel)
        .await
    {
        Ok(val) => filter_storage(provider, val),
        Err(BrowserCaptureError::Cancelled) => return Err(BrowserCaptureError::Cancelled),
        Err(_) => None,
    };
    Ok(BrowserSessionState { cookies, storage })
}

fn is_allowed_iframe_url(provider: UsageProvider, url: &str) -> bool {
    let Some(parsed) = url::Url::parse(url).ok().filter(|u| u.scheme() == "https") else {
        return false;
    };
    let path_lower = parsed.path().to_ascii_lowercase();
    if path_lower.contains("/recaptcha") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    match provider {
        UsageProvider::OpenAiPlatform => host_lower == "platform.openai.com",
        UsageProvider::GoogleCloudBilling => {
            host_lower == "console.cloud.google.com" || host_lower.ends_with(".cloud.google.com")
        }
        _ => false,
    }
}

async fn collect_child_iframe_text(
    client: &mut cdp::CdpClient,
    state: &SessionState,
    provider: UsageProvider,
    page: &mut extract::PageSnapshot,
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> Result<(), BrowserCaptureError> {
    let iframe_sessions: Vec<String> = state.child_iframe_sessions.iter().cloned().collect();
    for iframe_sid in iframe_sessions {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(BrowserCaptureError::Timeout);
        }
        let Some(val) = client
            .evaluate_json_optional(&iframe_sid, SNAPSHOT_JS, remaining, cancel)
            .await?
        else {
            continue;
        };
        let child: extract::PageSnapshot = serde_json::from_value(val).unwrap_or_default();
        if is_allowed_iframe_url(provider, &child.url) && !child.text.trim().is_empty() {
            if !page.text.is_empty() {
                page.text.push('\n');
            }
            page.text.push_str(&child.text);
        }
    }
    Ok(())
}

fn should_defer_gcp_redirect(
    request: &BrowserCaptureRequest,
    page: &extract::PageSnapshot,
    started_at: tokio::time::Instant,
) -> bool {
    request.mode == CaptureMode::Headless
        && started_at.elapsed() < GCP_REDIRECT_GRACE
        && is_gcp_redirect_url(request.provider, &page.url)
        && matches!(
            extract::detect_auth_or_challenge(page),
            extract::AuthGate::Clear
        )
}

async fn poll_until_ready(
    client: &mut cdp::CdpClient,
    entry_url: &str,
    request: &BrowserCaptureRequest,
    clock: &dyn Clock,
    notes: Option<mpsc::Sender<String>>,
    cancel: &CancellationToken,
) -> Result<(Vec<u8>, BrowserSessionState), BrowserCaptureError> {
    let (session_id, target_id) = client.attach_page(request.mode, cancel).await?;
    client.enable_domains(&session_id, cancel).await?;
    if let Some(session) = &request.session {
        restore_session(client, &session_id, request.provider, session, cancel).await?;
    }
    let main_frame_id = client.navigate(&session_id, entry_url, cancel).await?;

    let timeout = match request.mode {
        CaptureMode::Headless => HEADLESS_TIMEOUT,
        CaptureMode::InteractiveLogin | CaptureMode::AttachExisting => INTERACTIVE_TIMEOUT,
    };
    let started_at = tokio::time::Instant::now();
    let deadline = started_at + timeout;
    let mut state = SessionState::new(session_id.clone(), target_id, main_frame_id);

    loop {
        if cancel.is_cancelled() {
            return Err(BrowserCaptureError::Cancelled);
        }
        state
            .drain_events(client, request.provider, deadline, cancel)
            .await?;
        if state.root_detached {
            return Err(BrowserCaptureError::Protocol(
                "attached browser tab was closed before capture finished".to_owned(),
            ));
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(BrowserCaptureError::Timeout);
        }
        let snapshot_val = match client
            .evaluate_json(&session_id, SNAPSHOT_JS, remaining, cancel)
            .await
        {
            Ok(value) => value,
            Err(BrowserCaptureError::Protocol(message))
                if is_transient_nav_context_error(&message) =>
            {
                state
                    .drain_queued_events(client, request.provider, deadline, cancel)
                    .await?;
                if state.root_detached {
                    return Err(BrowserCaptureError::Protocol(
                        "attached browser tab was closed before capture finished".to_owned(),
                    ));
                }
                let wait = POLL_INTERVAL.min(remaining);
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
                    () = tokio::time::sleep(wait) => {}
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut page: extract::PageSnapshot =
            serde_json::from_value(snapshot_val).unwrap_or_default();
        collect_child_iframe_text(
            client,
            &state,
            request.provider,
            &mut page,
            deadline,
            cancel,
        )
        .await?;
        state
            .drain_queued_events(client, request.provider, deadline, cancel)
            .await?;
        let responses: Vec<extract::CapturedResponse> = state.responses.iter().cloned().collect();
        let now = clock.now().0;
        let outcome =
            evaluate_extract_outcome(request, &page, &responses, &state.observed_orgs, now)?;

        match outcome {
            extract::ExtractOutcome::Ready(bytes) => {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                let harvested =
                    harvest_session(client, &session_id, request.provider, left, cancel).await?;
                return Ok((bytes, harvested));
            }
            extract::ExtractOutcome::AuthRequired(reason) => {
                handle_auth_required(
                    request,
                    &page,
                    started_at,
                    &mut state,
                    notes.as_ref(),
                    reason,
                )
                .await?;
            }
            extract::ExtractOutcome::IdentityMismatch { observed } => {
                handle_identity_mismatch(request, &mut state, notes.as_ref(), &observed).await?;
            }
            extract::ExtractOutcome::ParseError(msg) => {
                return Err(BrowserCaptureError::Parse(msg));
            }
            extract::ExtractOutcome::Pending => {}
        }

        if tokio::time::Instant::now() >= deadline {
            return Err(BrowserCaptureError::Timeout);
        }
        sleep_poll_interval(cancel).await?;
    }
}

async fn sleep_poll_interval(cancel: &CancellationToken) -> Result<(), BrowserCaptureError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(BrowserCaptureError::Cancelled),
        () = tokio::time::sleep(POLL_INTERVAL) => Ok(()),
    }
}

fn evaluate_extract_outcome(
    request: &BrowserCaptureRequest,
    page: &extract::PageSnapshot,
    responses: &[extract::CapturedResponse],
    observed_orgs: &[String],
    now: i64,
) -> Result<extract::ExtractOutcome, BrowserCaptureError> {
    match request.provider {
        UsageProvider::OpenAiPlatform => Ok(extract::extract_openai_platform(
            &request.expected_identity,
            page,
            responses,
            observed_orgs,
            now,
        )),
        UsageProvider::GoogleCloudBilling => Ok(extract::extract_google_cloud_billing(
            &request.expected_identity,
            page,
            responses,
            now,
        )),
        _ => Err(BrowserCaptureError::Protocol(
            "unsupported provider for browser capture".to_owned(),
        )),
    }
}

async fn handle_auth_required(
    request: &BrowserCaptureRequest,
    page: &extract::PageSnapshot,
    started_at: tokio::time::Instant,
    state: &mut SessionState,
    notes: Option<&mpsc::Sender<String>>,
    reason: String,
) -> Result<(), BrowserCaptureError> {
    if should_defer_gcp_redirect(request, page, started_at) {
        return Ok(());
    }
    if request.mode == CaptureMode::Headless {
        return Err(BrowserCaptureError::AuthRequired(reason));
    }
    let on_billing_host = match request.provider {
        UsageProvider::OpenAiPlatform => {
            extract::parse_https_host(&page.url, "platform.openai.com").is_some()
        }
        UsageProvider::GoogleCloudBilling => {
            extract::parse_https_host(&page.url, "console.cloud.google.com").is_some()
        }
        _ => false,
    };
    if on_billing_host
        && state.noted_status.insert(reason.clone())
        && let Some(tx) = notes
    {
        let _sent = tx.send(reason).await;
    }
    Ok(())
}

async fn handle_identity_mismatch(
    request: &BrowserCaptureRequest,
    state: &mut SessionState,
    notes: Option<&mpsc::Sender<String>>,
    observed: &str,
) -> Result<(), BrowserCaptureError> {
    let safe_observed = plain(observed);
    let safe_expected = plain(&request.expected_identity);
    if request.mode == CaptureMode::Headless {
        return Err(BrowserCaptureError::AuthRequired(format!(
            "profile is signed in to {safe_observed} instead of {safe_expected}; run jackin usage capture {} --login and switch account",
            request.account_id.hyphenated()
        )));
    }
    state.reset_captured_state();
    if state.noted_mismatches.insert(safe_observed.clone())
        && let Some(tx) = notes
    {
        let _sent = tx
            .send(format!(
                "Browser is showing {safe_observed}; switch to {safe_expected} to finish setup."
            ))
            .await;
    }
    Ok(())
}
