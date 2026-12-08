// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod attach;
mod cdp;
pub mod extract;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use jackin_core::{Clock, plain};
use serde_json::Value;
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::accounts::UsageProvider;

pub use attach::BrowserAttachDiscovery;

const OPPORTUNISTIC_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const INTERACTIVE_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CONTEXTS: usize = 6;
const MAX_TRACKED_REQUESTS: usize = 256;
const MAX_STORED_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const SNAPSHOT_JS: &str = "(() => ({ url: String(location.href || ''), title: String(document.title || ''), text: document.body ? String(document.body.innerText || '') : '' }))()";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachMode {
    Interactive,
    Opportunistic,
}

#[derive(Clone, Debug)]
pub struct BrowserAttachTarget {
    pub account_id: Uuid,
    pub provider: UsageProvider,
    pub identity: String,
}

#[derive(Clone, Debug)]
pub struct CaptureOutput {
    pub payload: Vec<u8>,
    pub observed_identity: String,
    pub grants_verified: bool,
    pub offer_inconclusive: bool,
    pub captured_at: i64,
}

#[derive(Clone, Debug)]
pub enum BrowserBatchOutcome {
    Captured(CaptureOutput),
    Skipped(crate::state::SkipReason),
    Failed(BrowserCaptureError),
}

#[derive(Clone, Debug, Error)]
pub enum BrowserCaptureError {
    #[error("no running Chrome remote debugging session found; enable remote debugging and retry")]
    BrowserNotConnected,
    #[error("sign in to the provider in the connected browser and retry")]
    BrowserSignInRequired,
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
}

impl BrowserCaptureError {
    fn is_sign_in(&self) -> bool {
        matches!(self, Self::BrowserSignInRequired | Self::AuthRequired(_))
    }
}

pub fn is_valid_identity_segment(identity: &str) -> bool {
    !identity.is_empty()
        && identity.len() <= 128
        && identity
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !identity.contains("..")
}

fn entry_url(provider: UsageProvider, identity: &str) -> Result<String, BrowserCaptureError> {
    let normalized_identity = identity
        .strip_prefix("billingAccounts/")
        .unwrap_or(identity);
    if !is_valid_identity_segment(normalized_identity) {
        return Err(BrowserCaptureError::Protocol(
            "provider identity is invalid".to_owned(),
        ));
    }
    match provider {
        UsageProvider::OpenAiPlatform if identity.starts_with("org-") => Ok(
            "https://platform.openai.com/settings/organization/billing/credit-grants".to_owned(),
        ),
        UsageProvider::GoogleCloudBilling => Ok(format!(
            "https://console.cloud.google.com/billing/{normalized_identity}"
        )),
        _ => Err(BrowserCaptureError::Protocol(
            "unsupported browser capture identity".to_owned(),
        )),
    }
}

#[derive(Clone)]
struct TrackedRequest {
    url: String,
    status: u16,
    org_header: Option<String>,
}

struct SessionState {
    provider: UsageProvider,
    requests: BTreeMap<String, TrackedRequest>,
    responses: Vec<extract::CapturedResponse>,
    response_bytes: usize,
    observed_orgs: Vec<String>,
    page: extract::PageSnapshot,
    openai: Option<extract::OpenAiAccumulator>,
    gcp: Option<extract::GcpAccumulator>,
    authorization: Option<Zeroizing<String>>,
}

impl SessionState {
    fn new(target: &BrowserAttachTarget) -> Self {
        Self {
            provider: target.provider,
            requests: BTreeMap::new(),
            responses: Vec::new(),
            response_bytes: 0,
            observed_orgs: Vec::new(),
            page: extract::PageSnapshot::default(),
            openai: (target.provider == UsageProvider::OpenAiPlatform).then(|| {
                extract::OpenAiAccumulator {
                    expected_org: target.identity.clone(),
                    verified_org: false,
                    api_grants_verified: false,
                    fallback_used: false,
                    balance: None,
                    data_sharing: extract::OfferProbe::Pending,
                }
            }),
            gcp: (target.provider == UsageProvider::GoogleCloudBilling).then(|| {
                extract::GcpAccumulator {
                    expected_billing_id: target
                        .identity
                        .trim_start_matches("billingAccounts/")
                        .to_owned(),
                    verified_account: false,
                    balance: None,
                    trial_active: None,
                    credits_page_visited: false,
                }
            }),
            authorization: None,
        }
    }

    fn begin_stage(&mut self) {
        self.requests.clear();
        self.responses.clear();
        self.response_bytes = 0;
        self.observed_orgs.clear();
        self.page = extract::PageSnapshot::default();
        self.authorization = None;
    }
}

fn is_interesting_request(provider: UsageProvider, url: &str) -> bool {
    match provider {
        UsageProvider::OpenAiPlatform => extract::parse_https_host(url, "api.openai.com").is_some(),
        UsageProvider::GoogleCloudBilling => {
            url.starts_with("https://console.cloud.google.com/m/billing")
                || url.starts_with("https://cloudbilling.clients6.google.com/")
        }
        _ => false,
    }
}

fn request_header(params: &Value, name: &str) -> Option<String> {
    params["request"]["headers"]
        .as_object()?
        .iter()
        .find_map(|(key, value)| {
            key.eq_ignore_ascii_case(name)
                .then(|| value.as_str().map(str::to_owned))
                .flatten()
        })
}

async fn drain_events(
    client: &mut cdp::CdpClient,
    session_id: &str,
    state: &mut SessionState,
    cancel: &CancellationToken,
) -> Result<(), BrowserCaptureError> {
    while let Some(event) = client.next_queued_event() {
        handle_event(client, session_id, state, event, cancel).await?;
    }
    while let Some(event) = client.next_event(Duration::from_millis(1), cancel).await? {
        handle_event(client, session_id, state, event, cancel).await?;
    }
    Ok(())
}

async fn handle_event(
    client: &mut cdp::CdpClient,
    session_id: &str,
    state: &mut SessionState,
    event: cdp::CdpEvent,
    cancel: &CancellationToken,
) -> Result<(), BrowserCaptureError> {
    if event.session_id.as_deref() != Some(session_id) {
        return Ok(());
    }
    match event.method.as_str() {
        "Network.requestWillBeSent" => {
            let Some(request_id) = event.params["requestId"].as_str() else {
                return Ok(());
            };
            let Some(url) = event.params["request"]["url"].as_str() else {
                return Ok(());
            };
            let org_header = request_header(&event.params, "openai-organization");
            if state.provider == UsageProvider::OpenAiPlatform
                && extract::parse_https_host(url, "api.openai.com").is_some()
                && let Some(org) = &org_header
            {
                state.observed_orgs.push(org.clone());
            }
            if state.provider == UsageProvider::OpenAiPlatform
                && extract::parse_https_host(url, "api.openai.com").is_some()
                && let Some(authorization) = request_header(&event.params, "authorization")
                    .filter(|header| header.starts_with("Bearer "))
            {
                state.authorization = Some(Zeroizing::new(authorization));
            }
            if is_interesting_request(state.provider, url)
                && (state.requests.contains_key(request_id)
                    || state.requests.len() < MAX_TRACKED_REQUESTS)
            {
                state.requests.insert(
                    request_id.to_owned(),
                    TrackedRequest {
                        url: url.to_owned(),
                        status: 200,
                        org_header,
                    },
                );
            }
        }
        "Network.responseReceived" => {
            if let Some(request_id) = event.params["requestId"].as_str()
                && let Some(request) = state.requests.get_mut(request_id)
                && let Some(status) = event.params["response"]["status"].as_u64()
            {
                request.status = u16::try_from(status).unwrap_or(200);
            }
        }
        "Network.loadingFailed" => {
            if let Some(request_id) = event.params["requestId"].as_str() {
                state.requests.remove(request_id);
            }
        }
        "Network.loadingFinished" => {
            let Some(request_id) = event.params["requestId"].as_str() else {
                return Ok(());
            };
            if let Some(request) = state.requests.remove(request_id)
                && let Some(body) = client
                    .get_response_body(session_id, request_id, cancel)
                    .await?
            {
                let captured = extract::CapturedResponse {
                    url: request.url,
                    status: request.status,
                    request_org_header: request.org_header,
                    body,
                };
                let body_len = captured.body.len();
                if body_len <= MAX_STORED_RESPONSE_BYTES {
                    store_response(state, captured);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn store_response(state: &mut SessionState, response: extract::CapturedResponse) {
    let body_len = response.body.len();
    while state.response_bytes.saturating_add(body_len) > MAX_STORED_RESPONSE_BYTES {
        if state.responses.is_empty() {
            break;
        }
        let removed = state.responses.remove(0);
        state.response_bytes = state.response_bytes.saturating_sub(removed.body.len());
    }
    state.response_bytes += body_len;
    state.responses.push(response);
}

async fn read_page(
    client: &mut cdp::CdpClient,
    session_id: &str,
    state: &mut SessionState,
    cancel: &CancellationToken,
) -> Result<extract::PageSnapshot, BrowserCaptureError> {
    drain_events(client, session_id, state, cancel).await?;
    let value = client
        .evaluate_json_async(session_id, SNAPSHOT_JS, Duration::from_secs(2), cancel)
        .await?;
    let page: extract::PageSnapshot = serde_json::from_value(value).unwrap_or_default();
    state.page = page.clone();
    Ok(page)
}

fn verify_openai_org(state: &mut SessionState) -> Result<(), BrowserCaptureError> {
    let accumulator = state
        .openai
        .as_mut()
        .ok_or_else(|| BrowserCaptureError::Protocol("OpenAI accumulator is missing".to_owned()))?;
    let verification = extract::verify_openai_org_evidence(
        &accumulator.expected_org,
        &state.page,
        &state.responses,
        &state.observed_orgs,
    );
    accumulator.verified_org |= verification.verified;
    Ok(())
}

fn step_state(state: &mut SessionState, now: i64) -> Result<(), BrowserCaptureError> {
    if state.openai.is_some() {
        verify_openai_org(state)?;
        if let Some(accumulator) = &mut state.openai {
            extract::step_openai_accumulator(
                accumulator,
                &state.page,
                &state.responses,
                &state.observed_orgs,
                now,
            );
        }
    }
    if let Some(accumulator) = &mut state.gcp {
        if let Some(id) = gcp_billing_id_from_url(&state.page.url)
            && !id.eq_ignore_ascii_case(&accumulator.expected_billing_id)
        {
            return Err(BrowserCaptureError::AuthRequired(
                "Google Cloud billing page belongs to a different account".to_owned(),
            ));
        }
        if gcp_billing_id_from_url(&state.page.url)
            .is_some_and(|id| id.eq_ignore_ascii_case(&accumulator.expected_billing_id))
            && matches!(
                extract::detect_auth_or_challenge(&state.page),
                extract::AuthGate::Clear
            )
        {
            accumulator.verified_account = true;
        }
        extract::step_gcp_accumulator(accumulator, &state.page, &state.responses, now)
            .map_err(BrowserCaptureError::Parse)?;
    }
    Ok(())
}

fn gcp_billing_id_from_url(url: &str) -> Option<String> {
    let parsed = extract::parse_https_host(url, "console.cloud.google.com")?;
    let mut segments = parsed.path_segments()?;
    if segments.next()?.eq_ignore_ascii_case("billing") {
        segments.next().map(str::to_owned)
    } else {
        None
    }
}

struct StagePlan<'a> {
    url: &'a str,
    settle: Duration,
    stop_on_offer: bool,
}

fn is_transient_nav_context_error(message: &str) -> bool {
    [
        "Execution context was destroyed",
        "Cannot find context with specified id",
        "Inspected target navigated or closed",
    ]
    .iter()
    .any(|fragment| message.contains(fragment))
}

async fn stage(
    client: &mut cdp::CdpClient,
    session_id: &str,
    state: &mut SessionState,
    plan: StagePlan<'_>,
    clock: &dyn Clock,
    cancel: &CancellationToken,
) -> Result<(), BrowserCaptureError> {
    client.navigate(session_id, plan.url, cancel).await?;
    let deadline = tokio::time::Instant::now() + plan.settle;
    loop {
        if cancel.is_cancelled() {
            return Err(BrowserCaptureError::Cancelled);
        }
        let page = match read_page(client, session_id, state, cancel).await {
            Ok(page) => page,
            Err(BrowserCaptureError::Protocol(message))
                if is_transient_nav_context_error(&message)
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
                    () = tokio::time::sleep(POLL_INTERVAL) => {}
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        if matches!(
            extract::detect_auth_or_challenge(&page),
            extract::AuthGate::LoginRequired(_)
                | extract::AuthGate::Challenge(_)
                | extract::AuthGate::PermissionDenied(_)
        ) {
            return Err(BrowserCaptureError::BrowserSignInRequired);
        }
        step_state(state, clock.now().0)?;
        if plan.stop_on_offer
            && state
                .openai
                .as_ref()
                .is_some_and(|acc| matches!(acc.data_sharing, extract::OfferProbe::Confirmed(_)))
        {
            return Ok(());
        }
        if !plan.stop_on_offer
            && state.openai.as_ref().is_some_and(|acc| {
                let verification = extract::verify_openai_org_evidence(
                    &acc.expected_org,
                    &state.page,
                    &state.responses,
                    &state.observed_orgs,
                );
                acc.verified_org
                    && acc.api_grants_verified
                    && !verification.any_other_active_org_seen
            })
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            () = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }
}

fn payload_output(
    payload: Vec<u8>,
    target: &BrowserAttachTarget,
) -> Result<CaptureOutput, BrowserCaptureError> {
    let value: Value = serde_json::from_slice(&payload)
        .map_err(|_| BrowserCaptureError::Parse("capture payload is invalid JSON".to_owned()))?;
    Ok(CaptureOutput {
        payload,
        observed_identity: value["identity"]
            .as_str()
            .unwrap_or(&target.identity)
            .to_owned(),
        grants_verified: value["grants_verified"].as_bool().unwrap_or(false),
        offer_inconclusive: value["offer_probe"].as_str() != Some("confirmed"),
        captured_at: value["captured_at"].as_i64().unwrap_or(0),
    })
}

async fn capture_tab(
    client: &mut cdp::CdpClient,
    target: &BrowserAttachTarget,
    context: Option<&str>,
    background: bool,
    clock: &dyn Clock,
    cancel: &CancellationToken,
) -> Result<CaptureOutput, BrowserCaptureError> {
    let start_url = entry_url(target.provider, &target.identity)?;
    let target_id = client
        .create_target(&start_url, context, background, cancel)
        .await?;
    let result = async {
        let session_id = client.attach_target(&target_id, cancel).await?;
        client.enable_domains(&session_id, cancel).await?;
        let mut state = SessionState::new(target);
        match target.provider {
            UsageProvider::OpenAiPlatform => {
                capture_openai_stages(
                    client,
                    &session_id,
                    target,
                    &start_url,
                    &mut state,
                    clock,
                    cancel,
                )
                .await
            }
            UsageProvider::GoogleCloudBilling => {
                capture_gcp_stages(
                    client,
                    &session_id,
                    target,
                    &start_url,
                    &mut state,
                    clock,
                    cancel,
                )
                .await
            }
            _ => Err(BrowserCaptureError::Protocol(
                "unsupported browser capture provider".to_owned(),
            )),
        }
    }
    .await;
    client.close_attached_tab(&target_id).await;
    result
}

async fn capture_openai_stages(
    client: &mut cdp::CdpClient,
    session_id: &str,
    target: &BrowserAttachTarget,
    start_url: &str,
    state: &mut SessionState,
    clock: &dyn Clock,
    cancel: &CancellationToken,
) -> Result<CaptureOutput, BrowserCaptureError> {
    stage(
        client,
        session_id,
        state,
        StagePlan {
            url: start_url,
            settle: Duration::from_secs(5),
            stop_on_offer: false,
        },
        clock,
        cancel,
    )
    .await?;
    openai_org_fallback(client, session_id, target, state, clock, cancel).await?;
    state.begin_stage();
    stage(
        client,
        session_id,
        state,
        StagePlan {
            url: "https://platform.openai.com/settings/organization/data-controls/sharing",
            settle: Duration::from_secs(8),
            stop_on_offer: true,
        },
        clock,
        cancel,
    )
    .await?;
    let accumulator = state
        .openai
        .as_ref()
        .ok_or_else(|| BrowserCaptureError::Protocol("OpenAI accumulator is missing".to_owned()))?;
    match extract::finalize_openai_accumulator(accumulator, clock.now().0) {
        extract::ExtractOutcome::Ready(payload) => payload_output(payload, target),
        extract::ExtractOutcome::AuthRequired(_) => Err(BrowserCaptureError::BrowserSignInRequired),
        extract::ExtractOutcome::ParseError(message) => Err(BrowserCaptureError::Parse(message)),
        _ => Err(BrowserCaptureError::Parse(
            "OpenAI billing evidence was incomplete".to_owned(),
        )),
    }
}

async fn openai_org_fallback(
    client: &mut cdp::CdpClient,
    session_id: &str,
    target: &BrowserAttachTarget,
    state: &mut SessionState,
    clock: &dyn Clock,
    cancel: &CancellationToken,
) -> Result<(), BrowserCaptureError> {
    let auth = state.authorization.take();
    let evidence = extract::parse_openai_api_org_evidence(&state.responses, &state.observed_orgs);
    let dom_orgs = extract::parse_openai_dom_org_ids(&state.page);
    let ui_shows_other_org = evidence
        .active_orgs
        .iter()
        .any(|org| org != &target.identity)
        || dom_orgs.iter().any(|org| org != &target.identity);
    if !ui_shows_other_org {
        return Ok(());
    }
    if !evidence
        .member_orgs
        .iter()
        .any(|org| org == &target.identity)
    {
        return Err(BrowserCaptureError::AuthRequired(
            "the selected OpenAI organization is not available in this browser account".to_owned(),
        ));
    }
    let Some(auth) = auth else {
        return Err(BrowserCaptureError::AuthRequired(
            "switch the OpenAI organization to capture the selected account".to_owned(),
        ));
    };
    let expression = openai_credit_fetch_expression(auth.as_str(), &target.identity)?;
    drop(auth);
    let fetched = client
        .evaluate_json_async(session_id, &expression, Duration::from_secs(5), cancel)
        .await?;
    drop(expression);
    let status = fetched["status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok())
        .filter(|status| (100..400).contains(status))
        .ok_or_else(|| {
            BrowserCaptureError::AuthRequired(
                "OpenAI returned an error for the selected organization".to_owned(),
            )
        })?;
    let body = fetched
        .get("body")
        .filter(|body| body.is_object())
        .ok_or_else(|| {
            BrowserCaptureError::AuthRequired(
                "OpenAI returned an invalid grants response for the selected organization"
                    .to_owned(),
            )
        })?;
    let response = extract::CapturedResponse {
        url: "https://api.openai.com/dashboard/billing/credit_grants".to_owned(),
        status,
        request_org_header: Some(target.identity.clone()),
        body: body.to_string(),
    };
    if extract::parse_openai_credit_grants(
        &target.identity,
        std::slice::from_ref(&response),
        false,
        clock.now().0,
    )
    .is_none()
    {
        return Err(BrowserCaptureError::AuthRequired(
            "OpenAI returned no grants for the selected organization".to_owned(),
        ));
    }
    state.responses.push(response);
    if let Some(accumulator) = &mut state.openai {
        accumulator.fallback_used = true;
        accumulator.verified_org = true;
    }
    step_state(state, clock.now().0)
}

async fn capture_gcp_stages(
    client: &mut cdp::CdpClient,
    session_id: &str,
    target: &BrowserAttachTarget,
    start_url: &str,
    state: &mut SessionState,
    clock: &dyn Clock,
    cancel: &CancellationToken,
) -> Result<CaptureOutput, BrowserCaptureError> {
    stage(
        client,
        session_id,
        state,
        StagePlan {
            url: start_url,
            settle: Duration::from_secs(4),
            stop_on_offer: false,
        },
        clock,
        cancel,
    )
    .await?;
    let needs_credits = state.gcp.as_ref().is_some_and(|accumulator| {
        accumulator
            .balance
            .as_ref()
            .is_none_or(|balance| balance.expires_at.is_none())
    });
    if needs_credits {
        state.begin_stage();
        let billing_id = target.identity.trim_start_matches("billingAccounts/");
        let credits_url = format!("https://console.cloud.google.com/billing/{billing_id}/credits");
        stage(
            client,
            session_id,
            state,
            StagePlan {
                url: &credits_url,
                settle: Duration::from_secs(6),
                stop_on_offer: false,
            },
            clock,
            cancel,
        )
        .await?;
    }
    let accumulator = state.gcp.as_ref().ok_or_else(|| {
        BrowserCaptureError::Protocol("Google Cloud accumulator is missing".to_owned())
    })?;
    match extract::finalize_gcp_accumulator(accumulator, clock.now().0) {
        extract::ExtractOutcome::Ready(payload) => payload_output(payload, target),
        extract::ExtractOutcome::AuthRequired(_) => Err(BrowserCaptureError::BrowserSignInRequired),
        extract::ExtractOutcome::ParseError(message) => Err(BrowserCaptureError::Parse(message)),
        _ => Err(BrowserCaptureError::Parse(
            "Google Cloud billing evidence was incomplete".to_owned(),
        )),
    }
}

fn openai_credit_fetch_expression(
    token: &str,
    expected_org: &str,
) -> Result<Zeroizing<String>, BrowserCaptureError> {
    let token = Zeroizing::new(serde_json::to_string(token).map_err(|_| {
        BrowserCaptureError::Protocol("could not encode authorization header".to_owned())
    })?);
    let organization = serde_json::to_string(expected_org)
        .map_err(|_| BrowserCaptureError::Protocol("could not encode organization".to_owned()))?;
    Ok(Zeroizing::new(format!(
        "(async () => {{ const response = await fetch('https://api.openai.com/dashboard/billing/credit_grants', {{ credentials: 'include', headers: {{ Authorization: {}, 'OpenAI-Organization': {organization} }} }}); let body = null; try {{ body = await response.json(); }} catch (_) {{}} return {{ status: response.status, body }}; }})()",
        token.as_str()
    )))
}

fn contexts(targets: &[cdp::TargetInfo]) -> Vec<Option<String>> {
    let values: BTreeSet<String> = targets
        .iter()
        .filter(|target| {
            !target.target_id.is_empty()
                && matches!(target.target_type.as_str(), "page" | "background_page")
                && !target.url.starts_with("devtools://")
        })
        .filter_map(|target| target.browser_context_id.clone())
        .collect();
    if values.is_empty() {
        vec![None]
    } else {
        values.into_iter().take(MAX_CONTEXTS).map(Some).collect()
    }
}

async fn connect(
    discovery: &BrowserAttachDiscovery,
    mode: AttachMode,
    cancel: &CancellationToken,
) -> Result<cdp::CdpClient, BrowserCaptureError> {
    let endpoints = discovery.discover(cancel).await?;
    let timeout = match mode {
        AttachMode::Interactive => INTERACTIVE_CONNECT_TIMEOUT,
        AttachMode::Opportunistic => OPPORTUNISTIC_CONNECT_TIMEOUT,
    };
    let mut last_error = None;
    for endpoint in endpoints {
        match cdp::CdpClient::connect_websocket(&endpoint.ws_url, timeout, cancel).await {
            Ok(client) => return Ok(client),
            Err(BrowserCaptureError::Cancelled) => return Err(BrowserCaptureError::Cancelled),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or(BrowserCaptureError::BrowserNotConnected))
}

pub async fn capture_single(
    discovery: &BrowserAttachDiscovery,
    target: &BrowserAttachTarget,
    mode: AttachMode,
    clock: &dyn Clock,
    cancel: &CancellationToken,
) -> Result<CaptureOutput, BrowserCaptureError> {
    let mut client = connect(discovery, mode, cancel).await?;
    let browser_targets = client.list_targets(cancel).await?;
    let contexts = contexts(&browser_targets);
    let mut result = Err(BrowserCaptureError::BrowserSignInRequired);
    for context in &contexts {
        result = capture_tab(
            &mut client,
            target,
            context.as_deref(),
            false,
            clock,
            cancel,
        )
        .await;
        if result.is_ok()
            || !result
                .as_ref()
                .err()
                .is_some_and(BrowserCaptureError::is_sign_in)
        {
            break;
        }
    }
    result
}

pub async fn capture_batch(
    discovery: &BrowserAttachDiscovery,
    targets: &[BrowserAttachTarget],
    mode: AttachMode,
    clock: &dyn Clock,
    cancel: &CancellationToken,
) -> BTreeMap<Uuid, BrowserBatchOutcome> {
    let mut outcomes = BTreeMap::new();
    if targets.is_empty() {
        return outcomes;
    }
    let mut client = match connect(discovery, mode, cancel).await {
        Ok(client) => client,
        Err(error) => {
            let outcome = classify_error(error);
            return targets
                .iter()
                .map(|target| (target.account_id, outcome.clone()))
                .collect();
        }
    };
    let browser_targets = match client.list_targets(cancel).await {
        Ok(targets) => targets,
        Err(error) => {
            let outcome = classify_error(error);
            return targets
                .iter()
                .map(|target| (target.account_id, outcome.clone()))
                .collect();
        }
    };
    let contexts = contexts(&browser_targets);
    for target in targets {
        if cancel.is_cancelled() {
            outcomes.insert(
                target.account_id,
                BrowserBatchOutcome::Failed(BrowserCaptureError::Cancelled),
            );
            continue;
        }
        let mut result = Err(BrowserCaptureError::BrowserSignInRequired);
        for context in &contexts {
            result =
                capture_tab(&mut client, target, context.as_deref(), true, clock, cancel).await;
            if result.is_ok()
                || !result
                    .as_ref()
                    .err()
                    .is_some_and(BrowserCaptureError::is_sign_in)
            {
                break;
            }
        }
        outcomes.insert(
            target.account_id,
            match result {
                Ok(output) => BrowserBatchOutcome::Captured(output),
                Err(error) => classify_error(error),
            },
        );
    }
    outcomes
}

fn classify_error(error: BrowserCaptureError) -> BrowserBatchOutcome {
    match error {
        BrowserCaptureError::BrowserNotConnected => {
            BrowserBatchOutcome::Skipped(crate::state::SkipReason::BrowserNotConnected)
        }
        BrowserCaptureError::BrowserSignInRequired | BrowserCaptureError::AuthRequired(_) => {
            BrowserBatchOutcome::Skipped(crate::state::SkipReason::BrowserSignInRequired)
        }
        BrowserCaptureError::Timeout | BrowserCaptureError::Protocol(_) => {
            BrowserBatchOutcome::Skipped(crate::state::SkipReason::BrowserNotConnected)
        }
        other => BrowserBatchOutcome::Failed(other),
    }
}
