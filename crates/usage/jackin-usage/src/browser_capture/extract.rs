// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct PageSnapshot {
    pub url: String,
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

pub fn detect_auth_or_challenge(page: &PageSnapshot) -> AuthGate {
    let Ok(url) = Url::parse(&page.url) else {
        return AuthGate::Clear;
    };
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

fn currency_exponent(currency: &str) -> u32 {
    match currency.trim().to_ascii_uppercase().as_str() {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" | "BIF" | "DJF" | "GNF" | "KMF" | "PYG"
        | "RWF" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

fn scale_to_minor(amount: f64, currency: &str) -> f64 {
    let factor = 10_f64.powi(i32::try_from(currency_exponent(currency)).unwrap_or(2));
    (amount * factor).round()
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
