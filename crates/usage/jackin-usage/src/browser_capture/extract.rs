// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::accounts::UsageProvider;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct PageSnapshot {
    pub url: String,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CapturedResponse {
    pub url: String,
    pub status: u16,
    pub request_method: String,
    pub request_org_header: Option<String>,
    pub request_billing_account_id: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthGate {
    Clear,
    LoginRequired(&'static str),
    Challenge(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractOutcome {
    Ready(Vec<u8>),
    Pending,
    AuthRequired(String),
    IdentityMismatch { observed: String },
    RequestFailed { status: u16 },
    ParseError(String),
}

fn parse_https_host(url: &str, expected_host: &str) -> Option<Url> {
    let parsed = Url::parse(url).ok()?;
    (parsed.scheme() == "https"
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && parsed
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(expected_host)))
    .then_some(parsed)
}

pub(crate) fn is_organization_request(url: &str) -> bool {
    anthropic_console_url(url).is_some_and(|url| anthropic_org_from_path(&url).is_some())
}

pub(crate) fn is_billing_endpoint(provider: UsageProvider, url: &str, method: &str) -> bool {
    match provider {
        UsageProvider::AnthropicPlatform => {
            method == "GET"
                && anthropic_console_url(url).is_some_and(|url| {
                    anthropic_org_from_path(&url)
                        .is_some_and(|(_, suffix)| is_anthropic_credit_suffix(suffix))
                })
        }
        UsageProvider::OpenAiPlatform => {
            method == "GET"
                && parse_https_host(url, "api.openai.com").is_some_and(|url| {
                    is_openai_credit_grants(api_path(&url))
                        || is_openai_data_sharing(api_path(&url))
                })
        }
        UsageProvider::GoogleCloudBilling => {
            Url::parse(url).is_ok_and(|url| google_credit_endpoint(&url, method).is_some())
        }
        _ => false,
    }
}

pub fn detect_auth_or_challenge(page: &PageSnapshot) -> AuthGate {
    if let Ok(url) = Url::parse(&page.url) {
        let path = url.path().to_ascii_lowercase();
        if url.host_str() == Some("challenges.cloudflare.com")
            || path.starts_with("/signin/challenge")
            || path.starts_with("/cdn-cgi/challenge-platform")
        {
            return AuthGate::Challenge(
                "anti-bot verification challenge encountered; complete sign-in interactively",
            );
        }
        if matches!(
            url.host_str(),
            Some("auth.openai.com" | "auth0.openai.com" | "accounts.google.com")
        ) || [
            "/signin",
            "/login",
            "/sign-in",
            "/servicelogin",
            "/onboarding/login",
            "/auth",
            "/sso",
            "/oauth",
        ]
        .iter()
        .any(|prefix| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) {
            return AuthGate::LoginRequired("browser session is signed out; sign in again");
        }
    }
    if let Some(text) = page.text.as_deref() {
        let lower = text.to_ascii_lowercase();
        if lower.contains("verify you are human")
            || lower.contains("checking your browser before accessing")
            || lower.contains("attention required! | cloudflare")
        {
            return AuthGate::Challenge(
                "anti-bot verification challenge encountered; complete sign-in interactively",
            );
        }
        if lower.contains("continue with google")
            || lower.contains("continue with email")
            || lower.contains("sign in to claude")
            || lower.contains("log in to claude")
        {
            return AuthGate::LoginRequired("browser session is signed out; sign in again");
        }
    }
    AuthGate::Clear
}

fn auth_outcome(page: &PageSnapshot) -> Option<ExtractOutcome> {
    match detect_auth_or_challenge(page) {
        AuthGate::Clear => None,
        AuthGate::LoginRequired(message) | AuthGate::Challenge(message) => {
            Some(ExtractOutcome::AuthRequired(message.to_owned()))
        }
    }
}

fn status_outcome(status: u16) -> Option<ExtractOutcome> {
    match status {
        200..=299 => None,
        401 => Some(ExtractOutcome::AuthRequired(
            "browser session is signed out; sign in again".to_owned(),
        )),
        _ => Some(ExtractOutcome::RequestFailed { status }),
    }
}

fn mismatch(observed: &str) -> ExtractOutcome {
    ExtractOutcome::IdentityMismatch {
        observed: jackin_core::plain(observed),
    }
}

fn parse_error(message: &str) -> ExtractOutcome {
    ExtractOutcome::ParseError(message.to_owned())
}

fn ready(payload: &Value) -> ExtractOutcome {
    match serde_json::to_vec(payload) {
        Ok(bytes) => ExtractOutcome::Ready(bytes),
        Err(error) => ExtractOutcome::ParseError(error.to_string()),
    }
}

fn scale_to_minor(amount: f64, currency: &str) -> f64 {
    (amount * crate::credits::minor_scale(currency)).round()
}

fn clean_path(url: &Url) -> &str {
    url.path().strip_suffix('/').unwrap_or(url.path())
}

fn api_path(url: &Url) -> &str {
    let path = clean_path(url);
    path.strip_prefix("/v1")
        .filter(|unversioned| unversioned.starts_with('/'))
        .unwrap_or(path)
}

fn openai_api_url(response: &CapturedResponse) -> Option<Url> {
    if response.request_method != "GET" {
        return None;
    }
    parse_https_host(&response.url, "api.openai.com")
        .filter(|url| url.query().is_none() && url.fragment().is_none())
}

fn is_openai_org(value: &str) -> bool {
    value.strip_prefix("org-").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.as_bytes()[0].is_ascii_alphanumeric()
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    }) && value.len() <= 128
}

fn is_openai_credit_grants(path: &str) -> bool {
    path == "/dashboard/billing/credit_grants"
}

fn is_openai_data_sharing(path: &str) -> bool {
    let segments: Vec<_> = path.trim_start_matches('/').split('/').collect();
    let Some(endpoint) = segments.iter().position(|segment| {
        matches!(
            *segment,
            "data_sharing" | "data_controls" | "complimentary_tokens" | "sharing"
        )
    }) else {
        return false;
    };
    let prefix = &segments[..endpoint];
    let suffix = &segments[endpoint + 1..];
    let allowed_prefix = matches!(
        prefix,
        [] | ["dashboard" | "organization" | "organizations"]
            | ["dashboard", "organization" | "billing"]
    ) || matches!(prefix, ["organization" | "organizations", org] if is_openai_org(org));
    allowed_prefix
        && suffix.iter().all(|segment| {
            matches!(
                *segment,
                "status" | "settings" | "eligibility" | "configuration" | "offers" | "limits"
            )
        })
}

fn currency(value: &str) -> Option<String> {
    (value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .then(|| value.to_ascii_uppercase())
}

fn openai_grant_remaining(value: &Value) -> Option<f64> {
    value["remaining_amount"].as_f64().or_else(|| {
        let granted = value["grant_amount"].as_f64()?;
        let used = value["used_amount"].as_f64().filter(|used| *used >= 0.0)?;
        Some(granted - used)
    })
}

fn rounded_openai_parts(
    known: BTreeMap<i64, f64>,
    currency: &str,
) -> Result<Vec<Value>, &'static str> {
    let mut total = 0.0;
    let mut allocated = 0.0;
    let mut parts = Vec::new();
    for (at, remaining) in known {
        total = crate::credits::checked_add_finite(total, remaining)
            .ok_or("OpenAI credit grants are out of range")?;
        let rounded = scale_to_minor(total, currency);
        if !rounded.is_finite() {
            return Err("OpenAI credit grants are out of range");
        }
        let available = rounded - allocated;
        if !available.is_finite() {
            return Err("OpenAI credit grants are out of range");
        }
        parts.push(json!({"expires_at": at, "available": available}));
        allocated = rounded;
    }
    Ok(parts)
}

fn openai_credit_parts(
    grants: &[Value],
    currency: &str,
    now: i64,
) -> Result<Vec<Value>, &'static str> {
    let mut expired = BTreeMap::<i64, f64>::new();
    let mut open = BTreeMap::<i64, f64>::new();
    let mut parts = Vec::new();
    for grant in grants {
        let Some(at) = grant["expires_at"].as_i64() else {
            continue;
        };
        if let Some(value) = grant.get("currency").filter(|value| !value.is_null())
            && !value
                .as_str()
                .is_some_and(|unit| unit.eq_ignore_ascii_case(currency))
        {
            continue;
        }
        let remaining = openai_grant_remaining(grant);
        if remaining
            .or_else(|| grant["grant_amount"].as_f64())
            .is_none_or(|amount| !amount.is_finite() || amount <= 0.0)
        {
            continue;
        }
        if let Some(remaining) = remaining {
            let bucket = if at <= now {
                expired.entry(at)
            } else {
                open.entry(at)
            };
            let total = bucket.or_default();
            *total = crate::credits::checked_add_finite(*total, remaining)
                .ok_or("OpenAI credit grants are out of range")?;
        } else {
            parts.push(json!({"expires_at": at, "available": null}));
        }
    }
    parts.extend(rounded_openai_parts(expired, currency)?);
    parts.extend(rounded_openai_parts(open, currency)?);
    Ok(parts)
}

fn openai_org_conflict<'a>(value: &'a Value, expected: &str) -> Option<&'a str> {
    ["active_org_id", "org_id", "organization_id"]
        .iter()
        .filter_map(|key| value[*key].as_str())
        .find(|organization| *organization != expected)
}

enum OfferProbe {
    Confirmed(Option<Value>),
    Inconclusive,
}

fn openai_offer(value: &Value) -> OfferProbe {
    let state = value["state"].as_str().map(str::to_ascii_lowercase);
    let enrolled = ["enrolled", "enabled", "is_enrolled", "share_data"]
        .iter()
        .find_map(|key| value[*key].as_bool());
    let eligible = value["eligible"].as_bool();
    let resolved = match state.as_deref() {
        Some(state @ ("eligible" | "enrolled" | "claimed")) => state,
        Some("not_enrolled" | "not enrolled") if eligible == Some(true) => "eligible",
        Some(
            "opted_out" | "opted-out" | "optedout" | "disabled" | "not_enrolled" | "not enrolled"
            | "not eligible" | "not_eligible",
        ) => return OfferProbe::Confirmed(None),
        _ if enrolled == Some(true) => "enrolled",
        _ if eligible == Some(true) => "eligible",
        Some("none") => return OfferProbe::Confirmed(None),
        _ if enrolled == Some(false) || eligible == Some(false) => {
            return OfferProbe::Confirmed(None);
        }
        _ => return OfferProbe::Inconclusive,
    };
    let mut offer = json!({"kind": "data-sharing", "state": resolved});
    if let Some(expires_at) = value["expires_at"].as_i64() {
        offer["expires_at"] = json!(expires_at);
    }
    if let Some(value) = value["value"].as_f64().filter(|value| *value >= 0.0) {
        offer["value"] = json!(value);
    }
    if let Some(unit @ ("tokens" | "tokens/day")) = value["unit"].as_str() {
        offer["unit"] = json!(unit);
    }
    OfferProbe::Confirmed(Some(offer))
}

fn openai_data_sharing(responses: &[CapturedResponse], expected_org: &str) -> OfferProbe {
    let value = responses.iter().rev().find_map(|response| {
        let url = openai_api_url(response)?;
        if !is_openai_data_sharing(api_path(&url))
            || !(200..300).contains(&response.status)
            || response.request_org_header.as_deref() != Some(expected_org)
        {
            return None;
        }
        serde_json::from_str::<Value>(&response.body).ok()
    });
    match value {
        Some(value) if openai_org_conflict(&value, expected_org).is_none() => openai_offer(&value),
        _ => OfferProbe::Inconclusive,
    }
}

fn openai_credit_response<'a>(
    expected_org: &str,
    responses: &'a [CapturedResponse],
) -> Result<&'a CapturedResponse, ExtractOutcome> {
    let mut scoped_success = None;
    let mut scoped_failure = None;
    let mut missing_org = false;
    for response in responses.iter().rev().filter(|response| {
        openai_api_url(response).is_some_and(|url| is_openai_credit_grants(api_path(&url)))
    }) {
        let org = response.request_org_header.as_deref();
        if let Some(failure) = status_outcome(response.status) {
            if org == Some(expected_org) {
                scoped_failure.get_or_insert(failure);
            }
            continue;
        }
        match org {
            Some(org) if org != expected_org => return Err(mismatch(org)),
            Some(_) => {
                scoped_success.get_or_insert(response);
            }
            None => missing_org = true,
        }
    }
    scoped_success.ok_or_else(|| {
        scoped_failure.unwrap_or_else(|| {
            if missing_org {
                parse_error("OpenAI credit grants response is missing its request organization")
            } else {
                ExtractOutcome::Pending
            }
        })
    })
}

pub fn extract_openai_platform(
    expected_org: &str,
    page: &PageSnapshot,
    responses: &[CapturedResponse],
    now: i64,
) -> ExtractOutcome {
    if let Some(outcome) = auth_outcome(page) {
        return outcome;
    }
    if parse_https_host(&page.url, "platform.openai.com").is_none() {
        return ExtractOutcome::Pending;
    }
    let response = match openai_credit_response(expected_org, responses) {
        Ok(response) => response,
        Err(outcome) => return outcome,
    };

    let Ok(value) = serde_json::from_str::<Value>(&response.body) else {
        return parse_error("OpenAI credit grants response is not valid JSON");
    };
    if let Some(other) = openai_org_conflict(&value, expected_org) {
        return mismatch(other);
    }
    let Some(total_available) = value["total_available"]
        .as_f64()
        .filter(|total_available| *total_available >= 0.0)
    else {
        return parse_error("OpenAI credit grants response has no valid available balance");
    };
    let currency = value["currency"]
        .as_str()
        .and_then(currency)
        .unwrap_or_else(|| "USD".to_owned());
    let available_minor = scale_to_minor(total_available, &currency);
    if !available_minor.is_finite() {
        return parse_error("OpenAI credit grants balance is out of range");
    }
    let grants = value["grants"].as_array();
    let credit_parts = match openai_credit_parts(grants.map_or(&[], Vec::as_slice), &currency, now)
    {
        Ok(parts) => crate::credits::bound_raw_parts(parts, now),
        Err(message) => return parse_error(message),
    };
    let expires_at = credit_parts
        .iter()
        .filter_map(|part| part["expires_at"].as_i64())
        .filter(|at| *at > now)
        .min();
    let mut payload = json!({
        "source": "browser-snapshot",
        "identity": expected_org,
        "captured_at": now,
        "balance": {
            "available_minor": available_minor,
            "currency": currency,
            "expires_at": expires_at,
            "label": "API credit balance",
        },
        "trial_active": false,
        "grants_verified": grants.is_some() || total_available == 0.0,
        "offer_probe": "inconclusive",
    });
    if grants.is_some() {
        payload["balance"]["credit_parts"] = json!(credit_parts);
    }
    if let OfferProbe::Confirmed(offer) = openai_data_sharing(responses, expected_org) {
        payload["offer_probe"] = json!("confirmed");
        if let Some(offer) = offer {
            payload["offer"] = offer;
        }
    }
    ready(&payload)
}

fn google_page_account(url: &str) -> Result<Option<String>, ExtractOutcome> {
    let Some(url) = parse_https_host(url, "console.cloud.google.com") else {
        return Ok(None);
    };
    let mut segments = url.path().split('/').skip(1);
    if segments.next() != Some("billing") {
        return Ok(None);
    }
    match segments.next().filter(|account| !account.is_empty()) {
        Some("create" | "manage") => Err(ExtractOutcome::AuthRequired(
            "Google Cloud Billing redirected to billing setup page".to_owned(),
        )),
        Some(account) => Ok(Some(account.to_ascii_uppercase())),
        None => Err(ExtractOutcome::AuthRequired(
            "Google Cloud Billing redirected to billing account picker".to_owned(),
        )),
    }
}

fn is_credit_rpc(operation: &str) -> bool {
    matches!(
        operation,
        "GetBillingAccountCredit"
            | "GetBillingAccountCredits"
            | "GetBillingAccountCreditBalance"
            | "GetCreditBalance"
            | "GetCredits"
            | "ListBillingAccountCredits"
            | "ListCredits"
    )
}

enum GoogleCreditEndpoint<'a> {
    Account(&'a str),
    Rpc,
}

fn google_credit_endpoint<'a>(url: &'a Url, method: &str) -> Option<GoogleCreditEndpoint<'a>> {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let segments: Vec<_> = clean_path(url).strip_prefix('/')?.split('/').collect();
    let versioned = matches!(segments.first(), Some(&("v1" | "v1alpha" | "v1beta")));
    let host = url.host_str()?;
    match (host, method, segments.as_slice()) {
        ("console.cloud.google.com", "GET", ["m", "billing", account, "credit" | "credits"]) => {
            Some(GoogleCreditEndpoint::Account(account))
        }
        (
            "cloudbilling.clients6.google.com",
            "GET",
            [_, "billingAccounts", account, "credit" | "credits"],
        ) if versioned => Some(GoogleCreditEndpoint::Account(account)),
        ("cloudbilling.clients6.google.com", "GET" | "POST", [_, "billingAccounts", resource])
            if versioned =>
        {
            resource
                .strip_suffix(":getCreditBalance")
                .map(GoogleCreditEndpoint::Account)
        }
        ("cloudbilling.clients6.google.com", "POST", [_, "CloudBilling", operation])
            if versioned && is_credit_rpc(operation) =>
        {
            Some(GoogleCreditEndpoint::Rpc)
        }
        (
            "cloudbilling.clients6.google.com",
            "POST",
            [
                "$rpc",
                "google.internal.cloudbilling.v1.CloudBilling"
                | "google.cloud.billing.v1.CloudBilling",
                operation,
            ],
        ) if is_credit_rpc(operation) => Some(GoogleCreditEndpoint::Rpc),
        (
            "cloudconsole-pa.clients6.google.com",
            "POST",
            [
                "v3",
                "entityServices",
                "FreetrialEntityService",
                "schemas",
                "FREETRIAL_GRAPHQL:batchGraphql",
            ],
        ) => Some(GoogleCreditEndpoint::Rpc),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleCreditSnapshot {
    #[serde(rename = "billingAccountIds", default)]
    billing_account_ids: Vec<String>,
    #[serde(rename = "remainingAmount")]
    remaining_amount: Option<CreditAmount>,
    #[serde(rename = "currencyCode")]
    currency_code: Option<String>,
    #[serde(default)]
    credits: Vec<GoogleCredit>,
    expires_at: Option<i64>,
    trial_active: Option<bool>,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoogleCredit {
    #[serde(rename = "remainingAmount")]
    remaining_amount: CreditAmount,
    #[serde(rename = "currencyCode")]
    currency_code: Option<String>,
    expires_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum CreditAmount {
    Major(f64),
    Proto(ProtoMoney),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtoMoney {
    #[serde(rename = "currencyCode")]
    currency_code: String,
    units: Option<u64>,
    nanos: Option<u32>,
}

impl CreditAmount {
    fn minor(&self, code: Option<&str>) -> Option<(f64, String)> {
        let (major, code) = match self {
            Self::Major(major) => (*major, currency(code?)?),
            Self::Proto(money) => {
                let code = currency(&money.currency_code)?;
                if money.units.is_none() && money.nanos.is_none() {
                    return None;
                }
                let units = money.units.unwrap_or_default();
                let nanos = money.nanos.unwrap_or_default();
                if units > 9_007_199_254_740_991 || nanos >= 1_000_000_000 {
                    return None;
                }
                (units as f64 + f64::from(nanos) / 1_000_000_000.0, code)
            }
        };
        let minor = scale_to_minor(major, &code);
        (major >= 0.0 && minor.is_finite()).then_some((minor, code))
    }
}

fn google_credit_total(snapshot: &GoogleCreditSnapshot) -> Option<(f64, String)> {
    if let Some(remaining) = &snapshot.remaining_amount {
        if !snapshot.credits.is_empty() {
            return None;
        }
        return remaining.minor(snapshot.currency_code.as_deref());
    }
    let mut credits = snapshot.credits.iter();
    let first = credits.next()?;
    let (mut total, code) = first
        .remaining_amount
        .minor(first.currency_code.as_deref())?;
    for credit in credits {
        let (amount, currency) = credit
            .remaining_amount
            .minor(credit.currency_code.as_deref())?;
        if currency != code {
            return None;
        }
        total += amount;
    }
    total.is_finite().then_some((total, code))
}

pub fn extract_google_cloud_billing(
    expected_billing_id: &str,
    page: &PageSnapshot,
    responses: &[CapturedResponse],
    now: i64,
) -> ExtractOutcome {
    if let Some(outcome) = auth_outcome(page) {
        return outcome;
    }
    match google_page_account(&page.url) {
        Ok(Some(account)) if account != expected_billing_id => return mismatch(&account),
        Ok(Some(_)) => {}
        Ok(None) => return ExtractOutcome::Pending,
        Err(outcome) => return outcome,
    }

    let Some((response, path_account)) = responses.iter().rev().find_map(|response| {
        let url = Url::parse(&response.url).ok()?;
        let account = match google_credit_endpoint(&url, &response.request_method)? {
            GoogleCreditEndpoint::Account(account) => Some(account.to_ascii_uppercase()),
            GoogleCreditEndpoint::Rpc => None,
        };
        Some((response, account))
    }) else {
        return ExtractOutcome::Pending;
    };
    if let Some(account) = path_account
        && account != expected_billing_id
    {
        return mismatch(&account);
    }
    match response.request_billing_account_id.as_deref() {
        Some(account) if account != expected_billing_id => return mismatch(account),
        Some(_) => {}
        None => {
            return parse_error("Google Cloud credit response is missing its request account ID");
        }
    }
    if let Some(outcome) = status_outcome(response.status) {
        return outcome;
    }
    let Ok(snapshot) = serde_json::from_str::<GoogleCreditSnapshot>(&response.body) else {
        return parse_error("Google Cloud credit response has invalid snapshot fields");
    };
    if let Some(other) = snapshot
        .billing_account_ids
        .iter()
        .find(|id| *id != expected_billing_id)
    {
        return mismatch(other);
    }
    let Some((available_minor, currency)) = google_credit_total(&snapshot) else {
        return parse_error("Google Cloud credit response has no valid available balance");
    };
    let expiry = snapshot
        .expires_at
        .into_iter()
        .chain(
            snapshot
                .credits
                .iter()
                .filter_map(|credit| credit.expires_at),
        )
        .filter(|expiry| *expiry > now)
        .min();
    let parts: Vec<_> = snapshot
        .credits
        .iter()
        .filter_map(|credit| {
            let at = credit.expires_at?;
            let (amount, _) = credit
                .remaining_amount
                .minor(credit.currency_code.as_deref())?;
            (amount > 0.0).then(|| json!({"available": amount, "expires_at": at}))
        })
        .collect();
    let parts = crate::credits::bound_raw_parts(parts, now);
    let trial_active = snapshot.trial_active.unwrap_or(false);
    let label = snapshot
        .label
        .as_deref()
        .filter(|label| matches!(*label, "Welcome credit" | "Free Trial credit"))
        .unwrap_or("Cloud credit balance");
    let mut payload = json!({
        "source": "browser-snapshot",
        "identity": expected_billing_id,
        "captured_at": now,
        "balance": {
            "available_minor": available_minor,
            "currency": currency,
            "expires_at": expiry,
            "label": label,
        },
        "trial_active": trial_active,
        "grants_verified": expiry.is_some() || !parts.is_empty(),
        "offer_probe": if snapshot.trial_active.is_some() { "confirmed" } else { "inconclusive" },
    });
    if !parts.is_empty() {
        payload["balance"]["credit_parts"] = json!(parts);
    }
    if trial_active {
        payload["offer"] = json!({"kind": "free-trial-upgrade", "state": "eligible"});
    }
    ready(&payload)
}

fn anthropic_console_url(url: &str) -> Option<Url> {
    parse_https_host(url, "platform.claude.com")
        .or_else(|| parse_https_host(url, "console.anthropic.com"))
}

fn anthropic_org_from_path(url: &Url) -> Option<(&str, &str)> {
    let path = clean_path(url);
    let rest = path
        .strip_prefix("/api/organizations/")
        .or_else(|| path.strip_prefix("/organizations/"))?;
    let (org, suffix) = rest.split_once('/').unwrap_or((rest, ""));
    (!org.is_empty()).then_some((org, suffix))
}

fn is_anthropic_credit_suffix(suffix: &str) -> bool {
    matches!(
        suffix,
        "prepaid/credits"
            | "credits"
            | "billing/credits"
            | "billing/credit_balance"
            | "promotional_credits"
            | "billing/promotional_credits"
    )
}

fn anthropic_org_conflict<'a>(value: &'a Value, expected: &str) -> Option<&'a str> {
    [
        "active_org_id",
        "org_id",
        "organization_id",
        "organization_uuid",
        "uuid",
    ]
    .iter()
    .filter_map(|key| value[*key].as_str())
    .find(|org| {
        crate::browser_capture::canonical_anthropic_org(org)
            .is_none_or(|canonical| canonical != expected)
    })
}

fn parse_month(word: &str) -> Option<time::Month> {
    use time::Month;
    match word.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(Month::January),
        "feb" | "february" => Some(Month::February),
        "mar" | "march" => Some(Month::March),
        "apr" | "april" => Some(Month::April),
        "may" => Some(Month::May),
        "jun" | "june" => Some(Month::June),
        "jul" | "july" => Some(Month::July),
        "aug" | "august" => Some(Month::August),
        "sep" | "sept" | "september" => Some(Month::September),
        "oct" | "october" => Some(Month::October),
        "nov" | "november" => Some(Month::November),
        "dec" | "december" => Some(Month::December),
        _ => None,
    }
}

fn parse_gmt_offset(token: &str) -> Option<time::UtcOffset> {
    let upper = token.trim().to_ascii_uppercase();
    if upper == "UTC" || upper == "GMT" || upper == "Z" {
        return Some(time::UtcOffset::UTC);
    }
    let rest = upper
        .strip_prefix("GMT")
        .or_else(|| upper.strip_prefix("UTC"))?;
    let (sign, digits) = if let Some(after) = rest.strip_prefix('+') {
        (1_i8, after)
    } else {
        let after = rest.strip_prefix('-')?;
        (-1_i8, after)
    };
    let (hours, minutes) = match digits.split_once(':') {
        Some((h, m)) => (h.parse::<i8>().ok()?, m.parse::<i8>().ok()?),
        None => (digits.parse::<i8>().ok()?, 0_i8),
    };
    if !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) {
        return None;
    }
    time::UtcOffset::from_hms(sign * hours, sign * minutes, 0).ok()
}

fn parse_console_datetime(raw: &str) -> Option<i64> {
    let trimmed = raw.trim().trim_end_matches('.');
    if let Ok(dt) =
        time::OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339)
    {
        return Some(dt.unix_timestamp());
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() < 6 {
        return None;
    }
    let month = parse_month(tokens[0])?;
    let day = tokens[1].trim_end_matches(',').parse::<u8>().ok()?;
    let year = tokens[2].trim_end_matches(',').parse::<i32>().ok()?;
    if !tokens[3].eq_ignore_ascii_case("at") {
        return None;
    }
    let (hour_str, minute_str) = tokens[4].split_once(':')?;
    let mut hour = hour_str.parse::<u8>().ok()?;
    let minute = minute_str.parse::<u8>().ok()?;
    if !(1..=12).contains(&hour) || minute >= 60 {
        return None;
    }
    match tokens[5].to_ascii_uppercase().as_str() {
        "AM" => {
            if hour == 12 {
                hour = 0;
            }
        }
        "PM" => {
            if hour != 12 {
                hour += 12;
            }
        }
        _ => return None,
    }
    let offset_token = tokens.get(6)?;
    let offset = parse_gmt_offset(offset_token)?;
    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    let clock = time::Time::from_hms(hour, minute, 0).ok()?;
    Some(
        time::PrimitiveDateTime::new(date, clock)
            .assume_offset(offset)
            .unix_timestamp(),
    )
}

fn parse_json_epoch_strict(value: &Value) -> Result<Option<i64>, &'static str> {
    match value {
        Value::Null => Ok(None),
        Value::Number(number) => number
            .as_i64()
            .map(Some)
            .ok_or("Anthropic credit expiry timestamp is invalid"),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            parse_console_datetime(trimmed)
                .map(Some)
                .ok_or("Anthropic credit expiry date could not be parsed")
        }
        _ => Err("Anthropic credit expiry timestamp is invalid"),
    }
}

fn parse_anthropic_minor_value(value: &Value) -> Result<Option<f64>, &'static str> {
    let inner = if value["amount"].is_object() {
        &value["amount"]
    } else {
        value
    };
    let candidate = [
        "remaining_amount_minor_units",
        "remaining_minor",
        "balance_minor",
        "amount_minor",
        "total_minor",
    ]
    .iter()
    .find_map(|key| inner.get(*key).filter(|v| !v.is_null()))
    .or_else(|| {
        value
            .get("amount")
            .filter(|v| v.is_number() || v.is_string())
    });
    let Some(raw) = candidate else {
        return Ok(None);
    };
    let parsed = match raw {
        Value::Number(num) => num.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|amount| amount.is_finite())
    .ok_or("Anthropic credit amount is invalid")?;
    if parsed < 0.0 {
        return Err("Anthropic credit amount cannot be negative");
    }
    Ok(Some(parsed))
}

fn parse_anthropic_json_response(
    expected_org: &str,
    response: &CapturedResponse,
    now: i64,
) -> ExtractOutcome {
    if let Some(failure) = status_outcome(response.status) {
        return failure;
    }
    let Ok(value) = serde_json::from_str::<Value>(&response.body) else {
        return parse_error("Anthropic credit response is not valid JSON");
    };
    if let Some(other) = anthropic_org_conflict(&value, expected_org) {
        return mismatch(other);
    }
    let container = if value["prepaid"].is_object() {
        &value["prepaid"]
    } else {
        &value
    };
    let tranches: Vec<&Value> = ["tranches", "promo_tranches"]
        .iter()
        .flat_map(|key| container[*key].as_array().into_iter().flatten())
        .collect();
    let entries: Vec<&Value> = ["credits", "grants", "items", "balances"]
        .iter()
        .find_map(|key| container[*key].as_array())
        .map_or_default(|rows| rows.iter().collect());
    let rows = if tranches.is_empty() {
        &entries
    } else {
        &tranches
    };
    let has_list = [
        "tranches",
        "promo_tranches",
        "credits",
        "grants",
        "items",
        "balances",
    ]
    .iter()
    .any(|key| container[*key].is_array());
    let currency = container["currency"]
        .as_str()
        .or_else(|| container["balance"]["currency"].as_str())
        .or_else(|| {
            rows.iter().find_map(|row| {
                row["currency"]
                    .as_str()
                    .or_else(|| row["amount"]["currency"].as_str())
            })
        })
        .and_then(currency)
        .unwrap_or_else(|| "USD".to_owned());
    let mut active_parts = Vec::new();
    let mut active_sum = 0.0_f64;
    let mut grants_valid = has_list;
    for row in rows {
        if let Some(row_currency) = row["currency"]
            .as_str()
            .or_else(|| row["amount"]["currency"].as_str())
            && !row_currency.eq_ignore_ascii_case(&currency)
        {
            return parse_error("Anthropic credit response mixes currencies");
        }
        let amount = match parse_anthropic_minor_value(row) {
            Ok(Some(amount)) => amount,
            Ok(None) => {
                grants_valid = false;
                continue;
            }
            Err(message) => return parse_error(message),
        };
        let expires_at = match ["expires_at", "expiry_at", "expiresAt", "ends_at"]
            .iter()
            .find_map(|key| row.get(*key).filter(|v| !v.is_null()))
            .map(parse_json_epoch_strict)
            .transpose()
        {
            Ok(Some(Some(at))) => at,
            Ok(None | Some(None)) => {
                if amount > 0.0 {
                    active_sum = match crate::credits::checked_add_finite(active_sum, amount) {
                        Some(sum) => sum,
                        None => return parse_error("Anthropic credit balance is out of range"),
                    };
                }
                continue;
            }
            Err(message) => return parse_error(message),
        };
        if amount > 0.0 && expires_at > now {
            active_sum = match crate::credits::checked_add_finite(active_sum, amount) {
                Some(sum) => sum,
                None => return parse_error("Anthropic credit balance is out of range"),
            };
            active_parts.push(json!({"available": amount, "expires_at": expires_at}));
        }
    }
    let explicit_total = match parse_anthropic_minor_value(container) {
        Ok(Some(total)) => Some(total),
        Ok(None) => match parse_anthropic_minor_value(&container["balance"]) {
            Ok(Some(total)) => Some(total),
            Ok(None) => match container.get("total_available").filter(|v| !v.is_null()) {
                Some(raw) => match raw
                    .as_f64()
                    .filter(|major| major.is_finite() && *major >= 0.0)
                {
                    Some(major) => Some(scale_to_minor(major, &currency)),
                    None => return parse_error("Anthropic credit balance is invalid"),
                },
                None => None,
            },
            Err(message) => return parse_error(message),
        },
        Err(message) => return parse_error(message),
    };
    if explicit_total.is_some_and(|total| !total.is_finite() || total < 0.0) {
        return parse_error("Anthropic credit balance cannot be negative");
    }
    let available_minor = match explicit_total {
        Some(total) => total,
        None if has_list && grants_valid => active_sum,
        None if has_list => {
            return parse_error("Anthropic credit response has an incomplete grant list");
        }
        None => return parse_error("Anthropic credit response has no valid available balance"),
    };
    let credit_parts = crate::credits::bound_raw_parts(active_parts, now);
    let expires_at = credit_parts
        .iter()
        .filter_map(|part| part["expires_at"].as_i64())
        .filter(|at| *at > now)
        .min();
    let grants_verified = (has_list && grants_valid && active_sum <= available_minor + 1e-6)
        || available_minor == 0.0;
    let mut payload = json!({
        "source": "browser-snapshot",
        "identity": expected_org,
        "captured_at": now,
        "balance": {
            "available_minor": available_minor,
            "currency": currency,
            "expires_at": expires_at,
            "label": "API credit balance",
        },
        "trial_active": false,
        "grants_verified": grants_verified,
        "offer_probe": "inconclusive",
    });
    if has_list {
        payload["balance"]["credit_parts"] = json!(credit_parts);
    }
    ready(&payload)
}

#[derive(Clone, Debug)]
struct ParsedMoney {
    minor: f64,
    currency: &'static str,
}

fn scan_money_tokens(line: &str) -> Result<Vec<ParsedMoney>, &'static str> {
    let mut results = Vec::new();
    let bytes = line.as_bytes();
    let mut index = 0_usize;
    while index < bytes.len() {
        if !line.is_char_boundary(index) {
            index += 1;
            continue;
        }
        let negative_prefix = bytes[index] == b'-'
            && index + 1 < bytes.len()
            && matches!(bytes[index + 1], b'$' | 0xE2 | 0xC2);
        let start_sym = if negative_prefix { index + 1 } else { index };
        let (currency, sym_len, preceded_neg) = if bytes[start_sym] == b'$' {
            (
                "USD",
                1,
                negative_prefix || (index > 0 && bytes[index - 1] == b'-'),
            )
        } else if line[start_sym..].starts_with('€') {
            ("EUR", '€'.len_utf8(), negative_prefix)
        } else if line[start_sym..].starts_with('£') {
            ("GBP", '£'.len_utf8(), negative_prefix)
        } else if line[start_sym..].starts_with('¥') {
            ("JPY", '¥'.len_utf8(), negative_prefix)
        } else {
            index += 1;
            continue;
        };
        let mut cursor = start_sym + sym_len;
        let inner_neg = bytes.get(cursor) == Some(&b'-');
        if inner_neg {
            cursor += 1;
        }
        let num_start = cursor;
        while cursor < bytes.len()
            && (bytes[cursor].is_ascii_digit() || matches!(bytes[cursor], b',' | b'.'))
        {
            cursor += 1;
        }
        let raw_num = &line[num_start..cursor];
        if raw_num.is_empty() || !raw_num.bytes().any(|b| b.is_ascii_digit()) {
            index = cursor;
            continue;
        }
        if preceded_neg || inner_neg {
            return Err("Anthropic credit balance cannot be negative");
        }
        let normalized = raw_num.replace(',', "");
        let major = normalized
            .parse::<f64>()
            .ok()
            .filter(|val| val.is_finite() && *val >= 0.0)
            .ok_or("Anthropic credit balance amount is invalid")?;
        let minor = scale_to_minor(major, currency);
        if !minor.is_finite() {
            return Err("Anthropic credit balance amount is out of range");
        }
        results.push(ParsedMoney { minor, currency });
        index = cursor;
    }
    Ok(results)
}

fn find_expiry_date_in_line(line: &str) -> Result<Option<i64>, &'static str> {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    let candidate = if let Some(pos) = lower.find("expires ") {
        Some(trimmed[pos + "expires ".len()..].trim())
    } else if let Some(pos) = lower.find("expiring ") {
        Some(trimmed[pos + "expiring ".len()..].trim())
    } else if lower.contains(" at ")
        && [
            "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        ]
        .iter()
        .any(|month| {
            lower
                .split_whitespace()
                .next()
                .is_some_and(|first| first.starts_with(month))
        })
    {
        Some(trimmed)
    } else {
        None
    };
    let Some(candidate) = candidate else {
        return Ok(None);
    };
    let slice = candidate
        .split('·')
        .next()
        .unwrap_or(candidate)
        .trim()
        .trim_start_matches("on ")
        .trim();
    if let Some(parsed) = parse_console_datetime(slice) {
        return Ok(Some(parsed));
    }
    Err("Anthropic promotional credit expiry date could not be parsed")
}

fn cash_amount_on_heading_or_next(
    heading: &str,
    next: Option<&str>,
    mut first_amount: impl FnMut(&str) -> Result<Option<f64>, &'static str>,
) -> Result<Option<f64>, &'static str> {
    let found = first_amount(heading)?;
    match (found, next) {
        (Some(amount), _) => Ok(Some(amount)),
        (None, Some(next_line)) => {
            let lower = next_line.to_ascii_lowercase();
            if lower.contains("promotional credit") && lower.contains("available") {
                Ok(None)
            } else {
                first_amount(next_line)
            }
        }
        (None, None) => Ok(None),
    }
}

fn anthropic_dom_balance_pending(
    saw_billing_section: bool,
    saw_cash_balance_heading: bool,
    cash_minor: Option<f64>,
    promo_available_minor: Option<f64>,
    promo_parts_empty: bool,
) -> bool {
    !saw_billing_section
        || (saw_cash_balance_heading && cash_minor.is_none())
        || (cash_minor.is_none() && promo_available_minor.is_none() && promo_parts_empty)
}

fn parse_anthropic_dom_text(expected_org: &str, text: &str, now: i64) -> ExtractOutcome {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut saw_billing_section = false;
    let mut saw_cash_balance_heading = false;
    let mut seen_currency: Option<&'static str> = None;
    let mut record_currency = |code: &'static str| -> Result<(), &'static str> {
        if let Some(existing) = seen_currency {
            if existing != code {
                return Err("Anthropic billing page mixes currencies");
            }
        } else {
            seen_currency = Some(code);
        }
        Ok(())
    };
    let mut first_amount = |text: &str| -> Result<Option<f64>, &'static str> {
        let tokens = scan_money_tokens(text)?;
        let Some(first) = tokens.first() else {
            return Ok(None);
        };
        record_currency(first.currency)?;
        Ok(Some(first.minor))
    };
    let mut cash_minor: Option<f64> = None;
    let mut promo_available_minor: Option<f64> = None;
    let mut promo_section = false;
    let mut pending_amount: Option<f64> = None;
    let mut promo_parts: Vec<(i64, f64)> = Vec::new();
    let mut saw_missing_grant_date = false;
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        if lower == "promotional credits" || lower.starts_with("promotional credits ") {
            saw_billing_section = true;
            promo_section = true;
            continue;
        }
        if lower == "credit balance" || lower.starts_with("credit balance ") {
            saw_billing_section = true;
            saw_cash_balance_heading = true;
            match cash_amount_on_heading_or_next(
                line,
                lines.get(idx + 1).copied(),
                &mut first_amount,
            ) {
                Ok(Some(amount)) => cash_minor = Some(amount),
                Ok(None) => {}
                Err(message) => return parse_error(message),
            }
            continue;
        }
        if lower.contains("promotional credit") && lower.contains("available") {
            saw_billing_section = true;
            match first_amount(line) {
                Ok(Some(amount)) => promo_available_minor = Some(amount),
                Ok(None) => {}
                Err(message) => return parse_error(message),
            }
            continue;
        }
        if !promo_section {
            continue;
        }
        if matches!(
            lower.as_str(),
            "payment methods" | "invoices" | "billing history" | "auto-reload" | "spend limit"
        ) {
            promo_section = false;
            continue;
        }
        let amount = match first_amount(line) {
            Ok(amount) => amount,
            Err(message) => return parse_error(message),
        };
        if let Some(amount) = amount {
            pending_amount = Some(amount);
        }
        match find_expiry_date_in_line(line) {
            Ok(Some(expires_at)) => {
                if let Some(amount) = pending_amount.take()
                    && amount > 0.0
                    && expires_at > now
                {
                    promo_parts.push((expires_at, amount));
                }
            }
            Ok(None) => {
                if amount.is_none() && lower.contains("expired") {
                    pending_amount = None;
                }
            }
            Err(message) => return parse_error(message),
        }
    }
    if pending_amount.is_some_and(|amount| amount > 0.0) {
        saw_missing_grant_date = true;
    }
    if anthropic_dom_balance_pending(
        saw_billing_section,
        saw_cash_balance_heading,
        cash_minor,
        promo_available_minor,
        promo_parts.is_empty(),
    ) {
        return ExtractOutcome::Pending;
    }
    let currency = seen_currency.unwrap_or("USD");
    let active_promo_sum = promo_parts.iter().try_fold(0.0_f64, |sum, (_, amount)| {
        crate::credits::checked_add_finite(sum, *amount)
    });
    let Some(active_promo_sum) = active_promo_sum else {
        return parse_error("Anthropic promotional credits are out of range");
    };
    let promo_total = promo_available_minor.unwrap_or(active_promo_sum);
    let Some(available_minor) =
        crate::credits::checked_add_finite(cash_minor.unwrap_or(0.0), promo_total)
    else {
        return parse_error("Anthropic credit balance is out of range");
    };
    let raw_parts: Vec<Value> = promo_parts
        .iter()
        .map(|(expires_at, amount)| json!({"available": amount, "expires_at": expires_at}))
        .collect();
    let credit_parts = crate::credits::bound_raw_parts(raw_parts, now);
    let expires_at = promo_parts.iter().map(|(at, _)| *at).min();
    let grants_verified = !saw_missing_grant_date
        && (available_minor == 0.0
            || promo_total == 0.0
            || (active_promo_sum - promo_total).abs() <= 0.5);
    let mut payload = json!({
        "source": "browser-snapshot",
        "identity": expected_org,
        "captured_at": now,
        "balance": {
            "available_minor": available_minor,
            "currency": currency,
            "expires_at": expires_at,
            "label": "API credit balance",
        },
        "trial_active": false,
        "grants_verified": grants_verified,
        "offer_probe": "inconclusive",
    });
    if !credit_parts.is_empty() || promo_total == 0.0 {
        payload["balance"]["credit_parts"] = json!(credit_parts);
    }
    ready(&payload)
}

pub fn extract_anthropic_platform(
    expected_org: &str,
    page: &PageSnapshot,
    responses: &[CapturedResponse],
    now: i64,
) -> ExtractOutcome {
    let Some(expected_org) = crate::browser_capture::canonical_anthropic_org(expected_org) else {
        return parse_error("expected Anthropic organization ID is invalid");
    };
    if let Some(outcome) = auth_outcome(page) {
        return outcome;
    }
    let Some(page_url) = anthropic_console_url(&page.url) else {
        return ExtractOutcome::Pending;
    };
    if let Some((path_org, _)) = anthropic_org_from_path(&page_url) {
        let matches = crate::browser_capture::canonical_anthropic_org(path_org)
            .is_some_and(|canonical| canonical == expected_org);
        if !matches {
            return mismatch(path_org);
        }
    }
    for response in responses.iter().rev() {
        if response.request_method != "GET" {
            continue;
        }
        let Some(url) = anthropic_console_url(&response.url) else {
            continue;
        };
        let Some((resp_org, suffix)) = anthropic_org_from_path(&url) else {
            continue;
        };
        if !is_anthropic_credit_suffix(suffix) {
            continue;
        }
        let matches = crate::browser_capture::canonical_anthropic_org(resp_org)
            .is_some_and(|canonical| canonical == expected_org);
        if !matches {
            return mismatch(resp_org);
        }
        return parse_anthropic_json_response(&expected_org, response, now);
    }
    let mut observed_expected = anthropic_org_from_path(&page_url).is_some();
    for response in responses
        .iter()
        .filter(|response| (200..300).contains(&response.status))
    {
        let Some(url) = anthropic_console_url(&response.url) else {
            continue;
        };
        let Some((org, _)) = anthropic_org_from_path(&url) else {
            continue;
        };
        match crate::browser_capture::canonical_anthropic_org(org) {
            Some(canonical) if canonical == expected_org => observed_expected = true,
            _ => return mismatch(org),
        }
    }
    match page.text.as_deref() {
        Some(text) if observed_expected => parse_anthropic_dom_text(&expected_org, text, now),
        _ => ExtractOutcome::Pending,
    }
}
