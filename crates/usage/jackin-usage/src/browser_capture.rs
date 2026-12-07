// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod cdp;
pub mod extract;
pub mod profile;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use futures::future::BoxFuture;
use jackin_core::{Clock, plain};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::accounts::UsageProvider;

pub use profile::{BrowserExecutable, SystemBrowserLauncher};

const HEADLESS_TIMEOUT: Duration = Duration::from_secs(60);
const INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(200);
const EVENT_DRAIN_SLICE: Duration = Duration::from_millis(50);
const MAX_EVENTS_PER_DRAIN: usize = 128;
const MAX_TRACKED_REQUESTS: usize = 128;
const MAX_STORED_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

const SNAPSHOT_JS: &str = "(() => ({ url: String(location.href || ''), title: String(document.title || ''), text: document.body ? String(document.body.innerText || '') : '' }))()";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    InteractiveLogin,
    Headless,
}

#[derive(Clone, Debug)]
pub struct BrowserCaptureRequest {
    pub account_id: Uuid,
    pub provider: UsageProvider,
    pub expected_identity: String,
    pub profile_dir: PathBuf,
    pub preferred_browser: Option<String>,
    pub mode: CaptureMode,
    pub proxy_url: Option<String>,
}

#[derive(Clone, Debug)]
pub struct BrowserCaptureOutput {
    pub payload_json: Vec<u8>,
    pub browser: String,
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

#[derive(Clone, Debug)]
pub struct LaunchSpec {
    pub profile_dir: PathBuf,
    pub mode: CaptureMode,
    pub preferred_browser: Option<String>,
    pub proxy_url: Option<String>,
}

pub trait BrowserProcessHandle: fmt::Debug + Send {
    fn shutdown(&mut self) -> BoxFuture<'_, ()>;
}

#[derive(Debug)]
pub struct LaunchedBrowser {
    pub ws_url: Url,
    pub browser_name: &'static str,
    pub process: Box<dyn BrowserProcessHandle>,
}

pub trait BrowserLauncher: fmt::Debug + Send + Sync {
    fn launch(
        &self,
        spec: LaunchSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<LaunchedBrowser, BrowserCaptureError>>;
}

fn validate_identity_segment(expected_identity: &str) -> Result<(), BrowserCaptureError> {
    let trimmed = expected_identity.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '\\' | '?' | '#'))
    {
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

struct TrackedRequest {
    url: String,
    status: u16,
    org_header: Option<String>,
}

fn extract_org_header(params: &serde_json::Value) -> Option<String> {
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
    main_frame_id: Option<String>,
    requests: BTreeMap<String, TrackedRequest>,
    responses: VecDeque<extract::CapturedResponse>,
    response_bytes: usize,
    observed_orgs: Vec<String>,
    noted_mismatches: BTreeSet<String>,
}

impl SessionState {
    fn new(main_frame_id: Option<String>) -> Self {
        Self {
            main_frame_id,
            requests: BTreeMap::new(),
            responses: VecDeque::new(),
            response_bytes: 0,
            observed_orgs: Vec::new(),
            noted_mismatches: BTreeSet::new(),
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

    async fn finish_request(
        &mut self,
        client: &mut cdp::CdpClient,
        session_id: &str,
        params: &serde_json::Value,
        deadline: tokio::time::Instant,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        let Some(req_id) = params["requestId"].as_str() else {
            return Ok(());
        };
        let Some(tracked) = self.requests.remove(req_id) else {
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

    async fn drain_events(
        &mut self,
        client: &mut cdp::CdpClient,
        session_id: &str,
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
            if event.session_id.as_deref() != Some(session_id) {
                continue;
            }
            match event.method.as_str() {
                "Page.frameNavigated" => {
                    if event.params["frame"]["parentId"].is_null() {
                        self.main_frame_id = event.params["frame"]["id"]
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| self.main_frame_id.take());
                        self.reset_captured_state();
                    }
                }
                "Page.navigatedWithinDocument" => {
                    let is_main = self
                        .main_frame_id
                        .as_deref()
                        .is_none_or(|main| event.params["frameId"].as_str() == Some(main));
                    if is_main {
                        self.reset_captured_state();
                    }
                }
                "Network.requestWillBeSent" => {
                    let Some(req_id) = event.params["requestId"].as_str() else {
                        continue;
                    };
                    let Some(url) = event.params["request"]["url"].as_str() else {
                        continue;
                    };
                    let org_header = extract_org_header(&event.params);
                    if let Some(org) = &org_header
                        && extract::parse_https_host(url, "api.openai.com").is_some()
                    {
                        self.observed_orgs.push(org.clone());
                    }
                    if is_interesting_url(provider, url)
                        && self.requests.len() < MAX_TRACKED_REQUESTS
                    {
                        self.requests.insert(
                            req_id.to_owned(),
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
                        && let Some(tracked) = self.requests.get_mut(req_id)
                        && let Some(status) = event.params["response"]["status"].as_u64()
                    {
                        tracked.status = u16::try_from(status).unwrap_or(200);
                    }
                }
                "Network.loadingFailed" => {
                    if let Some(req_id) = event.params["requestId"].as_str() {
                        self.requests.remove(req_id);
                    }
                }
                "Network.loadingFinished" => {
                    self.finish_request(client, session_id, &event.params, deadline, cancel)
                        .await?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

pub async fn capture(
    launcher: &dyn BrowserLauncher,
    request: BrowserCaptureRequest,
    clock: &dyn Clock,
    notes: Option<mpsc::Sender<String>>,
    cancel: &CancellationToken,
) -> Result<BrowserCaptureOutput, BrowserCaptureError> {
    let url = entry_url(request.provider, &request.expected_identity)?;
    let spec = LaunchSpec {
        profile_dir: request.profile_dir.clone(),
        mode: request.mode,
        preferred_browser: request.preferred_browser.clone(),
        proxy_url: request.proxy_url.clone(),
    };
    let mut launched = launcher.launch(spec, cancel.clone()).await?;
    let browser = launched.browser_name.to_owned();
    let result = drive_capture(&launched.ws_url, &url, &request, clock, notes, cancel).await;
    launched.process.shutdown().await;
    result.map(|payload_json| BrowserCaptureOutput {
        payload_json,
        browser,
    })
}

async fn drive_capture(
    ws_url: &Url,
    entry_url: &str,
    request: &BrowserCaptureRequest,
    clock: &dyn Clock,
    notes: Option<mpsc::Sender<String>>,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, BrowserCaptureError> {
    let mut client = cdp::CdpClient::connect(ws_url, cancel).await?;
    let result = poll_until_ready(&mut client, entry_url, request, clock, notes, cancel).await;
    client.close_browser().await;
    result
}

fn is_transient_nav_context_error(message: &str) -> bool {
    message.contains("Execution context was destroyed")
        || message.contains("Cannot find context with specified id")
        || message.contains("Inspected target navigated or closed")
}

async fn poll_until_ready(
    client: &mut cdp::CdpClient,
    entry_url: &str,
    request: &BrowserCaptureRequest,
    clock: &dyn Clock,
    notes: Option<mpsc::Sender<String>>,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, BrowserCaptureError> {
    let session_id = client.attach_page(request.mode, cancel).await?;
    client.enable_domains(&session_id, cancel).await?;
    let main_frame_id = client.navigate(&session_id, entry_url, cancel).await?;

    let timeout = match request.mode {
        CaptureMode::Headless => HEADLESS_TIMEOUT,
        CaptureMode::InteractiveLogin => INTERACTIVE_TIMEOUT,
    };
    let deadline = tokio::time::Instant::now() + timeout;
    let mut state = SessionState::new(main_frame_id);

    loop {
        if cancel.is_cancelled() {
            return Err(BrowserCaptureError::Cancelled);
        }
        state
            .drain_events(client, &session_id, request.provider, deadline, cancel)
            .await?;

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
        let page: extract::PageSnapshot = serde_json::from_value(snapshot_val).unwrap_or_default();
        let responses: Vec<extract::CapturedResponse> = state.responses.iter().cloned().collect();
        let now = clock.now().0;

        let outcome = match request.provider {
            UsageProvider::OpenAiPlatform => extract::extract_openai_platform(
                &request.expected_identity,
                &page,
                &responses,
                &state.observed_orgs,
                now,
            ),
            UsageProvider::GoogleCloudBilling => extract::extract_google_cloud_billing(
                &request.expected_identity,
                &page,
                &responses,
                now,
            ),
            _ => {
                return Err(BrowserCaptureError::Protocol(
                    "unsupported provider for browser capture".to_owned(),
                ));
            }
        };

        match outcome {
            extract::ExtractOutcome::Ready(bytes) => return Ok(bytes),
            extract::ExtractOutcome::AuthRequired(reason) => {
                if request.mode == CaptureMode::Headless {
                    return Err(BrowserCaptureError::AuthRequired(reason));
                }
            }
            extract::ExtractOutcome::IdentityMismatch { observed } => {
                if request.mode == CaptureMode::Headless {
                    return Err(BrowserCaptureError::AuthRequired(format!(
                        "profile is signed in to {observed} instead of {}; run jackin usage capture {} --login and switch account",
                        request.expected_identity,
                        request.account_id.hyphenated()
                    )));
                }
                state.reset_captured_state();
                if state.noted_mismatches.insert(observed.clone())
                    && let Some(tx) = &notes
                {
                    let _sent = tx
                        .send(format!(
                            "Browser is showing {observed}; switch to {} to finish setup.",
                            request.expected_identity
                        ))
                        .await;
                }
            }
            extract::ExtractOutcome::ParseError(msg) => {
                return Err(BrowserCaptureError::Parse(msg));
            }
            extract::ExtractOutcome::Pending => {}
        }

        if tokio::time::Instant::now() >= deadline {
            return Err(BrowserCaptureError::Timeout);
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            () = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }
}
