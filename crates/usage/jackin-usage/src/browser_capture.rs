// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod cdp;
pub mod extract;
pub mod profile;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use futures::future::BoxFuture;
use jackin_core::plain;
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
    pub now: i64,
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

fn entry_url(
    provider: UsageProvider,
    expected_identity: &str,
) -> Result<String, BrowserCaptureError> {
    match provider {
        UsageProvider::OpenAiPlatform => {
            Ok("https://platform.openai.com/settings/organization/billing/overview".to_owned())
        }
        UsageProvider::GoogleCloudBilling => {
            Ok(format!("https://console.cloud.google.com/billing/{expected_identity}"))
        }
        _ => Err(BrowserCaptureError::Protocol(
            "automated browser capture is supported only for OpenAI Platform and Google Cloud Billing"
                .to_owned(),
        )),
    }
}

fn is_interesting_url(provider: UsageProvider, url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    match provider {
        UsageProvider::OpenAiPlatform => {
            lower.contains("api.openai.com")
                && (lower.contains("credit_grants")
                    || lower.contains("data_sharing")
                    || lower.contains("data_controls")
                    || lower.contains("/organizations")
                    || lower.contains("/v1/me")
                    || lower.contains("/onboarding/login"))
        }
        UsageProvider::GoogleCloudBilling => {
            lower.contains("console.cloud.google.com/m/billing")
                || lower.contains("cloudbilling.clients6.google.com")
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
    requests: BTreeMap<String, TrackedRequest>,
    responses: Vec<extract::CapturedResponse>,
    observed_orgs: Vec<String>,
    noted_mismatches: BTreeSet<String>,
}

impl SessionState {
    fn new() -> Self {
        Self {
            requests: BTreeMap::new(),
            responses: Vec::new(),
            observed_orgs: Vec::new(),
            noted_mismatches: BTreeSet::new(),
        }
    }

    async fn drain_events(
        &mut self,
        client: &mut cdp::CdpClient,
        session_id: &str,
        provider: UsageProvider,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        while let Some(event) = client.next_event(EVENT_DRAIN_SLICE, cancel).await? {
            if event.session_id.as_deref() != Some(session_id) {
                continue;
            }
            match event.method.as_str() {
                "Network.requestWillBeSent" => {
                    let Some(req_id) = event.params["requestId"].as_str() else {
                        continue;
                    };
                    let Some(url) = event.params["request"]["url"].as_str() else {
                        continue;
                    };
                    let org_header = extract_org_header(&event.params);
                    if let Some(org) = &org_header
                        && !self.observed_orgs.iter().any(|existing| existing == org)
                    {
                        self.observed_orgs.push(org.clone());
                    }
                    if is_interesting_url(provider, url) {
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
                "Network.loadingFinished" => {
                    if let Some(req_id) = event.params["requestId"].as_str()
                        && let Some(tracked) = self.requests.remove(req_id)
                        && let Some(body) =
                            client.get_response_body(session_id, req_id, cancel).await?
                    {
                        self.responses.push(extract::CapturedResponse {
                            url: tracked.url,
                            status: tracked.status,
                            request_org_header: tracked.org_header,
                            body,
                        });
                    }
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
    let result = drive_capture(&launched.ws_url, &url, &request, notes, cancel).await;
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
    notes: Option<mpsc::Sender<String>>,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, BrowserCaptureError> {
    let mut client = cdp::CdpClient::connect(ws_url, cancel).await?;
    let result = poll_until_ready(&mut client, entry_url, request, notes, cancel).await;
    client.close_browser().await;
    result
}

async fn poll_until_ready(
    client: &mut cdp::CdpClient,
    entry_url: &str,
    request: &BrowserCaptureRequest,
    notes: Option<mpsc::Sender<String>>,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, BrowserCaptureError> {
    let session_id = client.attach_page(request.mode, cancel).await?;
    client.enable_domains(&session_id, cancel).await?;
    client.navigate(&session_id, entry_url, cancel).await?;

    let timeout = match request.mode {
        CaptureMode::Headless => HEADLESS_TIMEOUT,
        CaptureMode::InteractiveLogin => INTERACTIVE_TIMEOUT,
    };
    let deadline = tokio::time::Instant::now() + timeout;
    let mut state = SessionState::new();

    loop {
        if cancel.is_cancelled() {
            return Err(BrowserCaptureError::Cancelled);
        }
        state
            .drain_events(client, &session_id, request.provider, cancel)
            .await?;

        let snapshot_val = client
            .evaluate_json(&session_id, SNAPSHOT_JS, cancel)
            .await?;
        let page: extract::PageSnapshot = serde_json::from_value(snapshot_val).unwrap_or_default();

        let outcome = match request.provider {
            UsageProvider::OpenAiPlatform => extract::extract_openai_platform(
                &request.expected_identity,
                &page,
                &state.responses,
                &state.observed_orgs,
                request.now,
            ),
            UsageProvider::GoogleCloudBilling => extract::extract_google_cloud_billing(
                &request.expected_identity,
                &page,
                &state.responses,
                request.now,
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
