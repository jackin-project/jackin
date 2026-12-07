// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use serde::Deserialize;
use serde_json::{Value, json};
use time::{Date, Month, PrimitiveDateTime, Time};
use url::Url;

const DAY_SECS: i64 = 86_400;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct PageSnapshot {
    pub url: String,
    pub title: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct CapturedResponse {
    pub url: String,
    pub status: u16,
    pub request_org_header: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthGate {
    Clear,
    LoginRequired(&'static str),
    Challenge(&'static str),
    PermissionDenied(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractOutcome {
    Ready(Vec<u8>),
    Pending,
    AuthRequired(String),
    IdentityMismatch { observed: String },
    ParseError(String),
}

pub(crate) fn parse_https_host(url: &str, expected_host: &str) -> Option<Url> {
    let parsed = Url::parse(url).ok()?;
    (parsed.scheme() == "https"
        && parsed
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(expected_host)))
    .then_some(parsed)
}

pub fn detect_auth_or_challenge(page: &PageSnapshot) -> AuthGate {
    let url_lower = page.url.to_ascii_lowercase();
    let title_lower = page.title.to_ascii_lowercase();
    let text_lower = page.text.to_ascii_lowercase();

    if url_lower.contains("challenges.cloudflare.com")
        || url_lower.contains("/signin/challenge")
        || title_lower.contains("just a moment")
        || text_lower.contains("cf-turnstile")
        || text_lower.contains("verify you are human")
        || text_lower.contains("checking your browser")
    {
        return AuthGate::Challenge(
            "anti-bot verification challenge encountered; complete sign-in interactively",
        );
    }

    if text_lower.contains("recaptcha")
        || text_lower.contains("verify it's you")
        || text_lower.contains("2-step verification")
    {
        return AuthGate::Challenge(
            "account verification challenge encountered; complete sign-in interactively",
        );
    }

    if text_lower.contains("you don't have permission")
        || text_lower.contains("do not have permission")
    {
        return AuthGate::PermissionDenied("account does not have permission to view billing");
    }

    if let Ok(parsed) = Url::parse(&page.url)
        && let Some(host) = parsed.host_str()
    {
        let host_lower = host.to_ascii_lowercase();
        let path_lower = parsed.path().to_ascii_lowercase();
        if host_lower == "auth.openai.com"
            || host_lower == "auth0.openai.com"
            || host_lower == "accounts.google.com"
            || path_lower.contains("servicelogin")
            || path_lower.starts_with("/signin")
            || path_lower.starts_with("/login")
        {
            return AuthGate::LoginRequired("browser session is signed out; sign in again");
        }
    }

    AuthGate::Clear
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

fn strip_xssi(body: &str) -> &str {
    let trimmed = body.trim_start();
    trimmed
        .strip_prefix(")]}'\r\n")
        .or_else(|| trimmed.strip_prefix(")]}'\n"))
        .or_else(|| trimmed.strip_prefix(")]}'"))
        .unwrap_or(trimmed)
}

fn push_unique(ids: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !ids.iter().any(|existing| existing == trimmed) {
        ids.push(trimmed.to_owned());
    }
}

struct OpenAiOrgEvidence {
    member_orgs: Vec<String>,
    default_orgs: Vec<String>,
    active_orgs: Vec<String>,
}

fn parse_openai_api_org_evidence(
    responses: &[CapturedResponse],
    observed_org_headers: &[String],
) -> OpenAiOrgEvidence {
    let mut member_orgs = Vec::new();
    let mut default_orgs = Vec::new();
    let mut active_orgs = Vec::new();
    for header in observed_org_headers {
        push_unique(&mut active_orgs, header);
    }
    for response in responses {
        let Some(parsed_url) = parse_https_host(&response.url, "api.openai.com") else {
            continue;
        };
        if let Some(header) = &response.request_org_header {
            push_unique(&mut active_orgs, header);
        }
        let path_lower = parsed_url.path().to_ascii_lowercase();
        let is_single_org_endpoint =
            path_lower.ends_with("/organization") || path_lower.contains("/organizations/org-");
        let is_org_list_endpoint = !is_single_org_endpoint
            && (path_lower.contains("/organizations")
                || path_lower.contains("/v1/me")
                || path_lower.contains("/onboarding/login"));
        let is_billing_endpoint = path_lower.contains("/dashboard/billing");
        if !(is_org_list_endpoint || is_single_org_endpoint || is_billing_endpoint) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) else {
            continue;
        };
        if let Some(org) = value.get("active_org_id").and_then(Value::as_str) {
            push_unique(&mut member_orgs, org);
            push_unique(&mut active_orgs, org);
        }
        if let Some(org) = value.get("default_org").and_then(Value::as_str) {
            push_unique(&mut member_orgs, org);
            push_unique(&mut default_orgs, org);
        }
        for key in ["org_id", "organization_id"] {
            if let Some(org) = value.get(key).and_then(Value::as_str) {
                push_unique(&mut member_orgs, org);
                if is_single_org_endpoint || is_billing_endpoint {
                    push_unique(&mut active_orgs, org);
                }
            }
        }
        if is_org_list_endpoint || is_single_org_endpoint {
            if let Some(id) = value.get("id").and_then(Value::as_str)
                && id.starts_with("org-")
            {
                push_unique(&mut member_orgs, id);
                if is_single_org_endpoint {
                    push_unique(&mut active_orgs, id);
                }
            }
            if let Some(id) = value["organization"]["id"].as_str()
                && id.starts_with("org-")
            {
                push_unique(&mut member_orgs, id);
                if is_single_org_endpoint {
                    push_unique(&mut active_orgs, id);
                }
            }
        }
        let org_arrays = [
            value["orgs"]["data"].as_array(),
            value["orgs"].as_array(),
            value["organizations"]["data"].as_array(),
            value["organizations"].as_array(),
            is_org_list_endpoint
                .then(|| value["data"].as_array())
                .flatten(),
        ];
        for orgs in org_arrays.into_iter().flatten() {
            record_org_list_entries(orgs, &mut member_orgs, &mut default_orgs);
        }
    }
    OpenAiOrgEvidence {
        member_orgs,
        default_orgs,
        active_orgs,
    }
}

fn record_org_list_entries(
    orgs: &[Value],
    member_orgs: &mut Vec<String>,
    default_orgs: &mut Vec<String>,
) {
    for org in orgs {
        let Some(id) = org["id"]
            .as_str()
            .or_else(|| org["organization_id"].as_str())
        else {
            continue;
        };
        push_unique(member_orgs, id);
        if org["is_default"].as_bool().unwrap_or(false) {
            push_unique(default_orgs, id);
        }
    }
}

fn parse_openai_dom_org_ids(page: &PageSnapshot) -> Vec<String> {
    let mut ids = Vec::new();
    if !is_openai_billing_url(&page.url) {
        return ids;
    }
    for token in page
        .text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    {
        if token.starts_with("org-") && token.len() > 6 {
            push_unique(&mut ids, token);
        }
    }
    ids
}

fn is_openai_billing_url(url: &str) -> bool {
    parse_https_host(url, "platform.openai.com").is_some_and(|parsed| {
        parsed
            .path()
            .to_ascii_lowercase()
            .starts_with("/settings/organization/billing")
    })
}

fn response_matches_org(
    response: &CapturedResponse,
    expected_org: &str,
    any_other_org_seen: bool,
) -> bool {
    match response.request_org_header.as_deref().map(str::trim) {
        Some(org) => org == expected_org,
        None => !any_other_org_seen,
    }
}

fn is_openai_credit_billing_path(path_lower: &str, value: &Value) -> bool {
    path_lower.contains("credit_grants")
        || (path_lower.contains("/dashboard/billing") && value.get("total_available").is_some())
}

fn parse_openai_credit_grants(
    expected_org: &str,
    responses: &[CapturedResponse],
    any_other_org_seen: bool,
    now: i64,
) -> Option<(f64, String, Option<i64>)> {
    for response in responses.iter().rev() {
        if response.status >= 400
            || !response_matches_org(response, expected_org, any_other_org_seen)
        {
            continue;
        }
        let Some(parsed_url) = parse_https_host(&response.url, "api.openai.com") else {
            continue;
        };
        let path_lower = parsed_url.path().to_ascii_lowercase();
        let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) else {
            continue;
        };
        if !is_openai_credit_billing_path(&path_lower, &value) {
            continue;
        }
        let Some(total_available) = value["total_available"].as_f64().or_else(|| {
            value["total_available"]
                .as_str()
                .and_then(|s| s.parse().ok())
        }) else {
            continue;
        };
        if !total_available.is_finite() || total_available < 0.0 {
            continue;
        }
        let currency = value["currency"]
            .as_str()
            .map(str::trim)
            .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_alphabetic()))
            .unwrap_or("USD")
            .to_ascii_uppercase();
        let expires_at = value["grants"]["data"].as_array().and_then(|grants| {
            grants
                .iter()
                .filter_map(|grant| {
                    let amount = grant["grant_amount"].as_f64().unwrap_or(0.0);
                    let used = grant["used_amount"].as_f64().unwrap_or(0.0);
                    let exp = grant["expires_at"].as_i64()?;
                    (amount > used && exp > now).then_some(exp)
                })
                .min()
        });
        let minor = scale_to_minor(total_available, &currency);
        return Some((minor, currency, expires_at));
    }
    None
}

fn parse_openai_data_sharing(
    expected_org: &str,
    responses: &[CapturedResponse],
    any_other_org_seen: bool,
) -> Option<Value> {
    for response in responses.iter().rev() {
        if response.status >= 400
            || !response_matches_org(response, expected_org, any_other_org_seen)
        {
            continue;
        }
        let Some(parsed_url) = parse_https_host(&response.url, "api.openai.com") else {
            continue;
        };
        let path_lower = parsed_url.path().to_ascii_lowercase();
        if !(path_lower.contains("data_sharing") || path_lower.contains("data_controls")) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) else {
            continue;
        };
        let state = value["state"]
            .as_str()
            .filter(|s| matches!(*s, "eligible" | "enrolled" | "claimed"))
            .or_else(|| {
                if value["enrolled"].as_bool().unwrap_or(false)
                    || value["enabled"].as_bool().unwrap_or(false)
                {
                    Some("enrolled")
                } else if value["eligible"].as_bool().unwrap_or(false) {
                    Some("eligible")
                } else {
                    None
                }
            })?;
        let mut offer = json!({
            "kind": "data-sharing",
            "state": state,
        });
        if let Some(v) = value["value"].as_f64() {
            offer["value"] = json!(v);
        }
        if let Some(u) = value["unit"].as_str() {
            offer["unit"] = json!(u);
        }
        if let Some(exp) = value["expires_at"].as_i64() {
            offer["expires_at"] = json!(exp);
        }
        if let Some(detail) = value["detail"].as_str() {
            offer["detail"] = json!(detail);
        }
        return Some(offer);
    }
    None
}

fn is_unrelated_billing_heading(lower: &str) -> bool {
    lower.contains("cost this month")
        || lower.contains("total cost")
        || lower.contains("invoice")
        || lower.contains("billing details")
        || lower.contains("auto-recharge")
        || lower.contains("usage limits")
        || lower.contains("payment method")
        || lower.contains("spending limit")
}

fn collect_bounded_window(lines: &[&str], idx: usize, max_lines: usize) -> String {
    let mut window = Vec::new();
    for candidate in lines.iter().skip(idx).take(max_lines) {
        let cand_lower = candidate.to_ascii_lowercase();
        if !window.is_empty() && is_unrelated_billing_heading(&cand_lower) {
            break;
        }
        window.push(*candidate);
    }
    window.join("\n")
}

fn parse_openai_dom_balance(page: &PageSnapshot, now: i64) -> Option<(f64, String, Option<i64>)> {
    if !is_openai_billing_url(&page.url) {
        return None;
    }
    let lines: Vec<&str> = page
        .text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    for (idx, line) in lines.iter().enumerate() {
        if !line.to_ascii_lowercase().contains("credit balance") {
            continue;
        }
        let joined = collect_bounded_window(&lines, idx, 5);
        if let Some((amount, currency)) = parse_amount_with_currency(&joined, true) {
            let expires_at = parse_expiry_from_text(&joined, now);
            return Some((scale_to_minor(amount, &currency), currency, expires_at));
        }
    }
    None
}

fn latest_billing_org_header(responses: &[CapturedResponse]) -> Option<&str> {
    responses.iter().rev().find_map(|response| {
        let parsed = parse_https_host(&response.url, "api.openai.com")?;
        let path_lower = parsed.path().to_ascii_lowercase();
        if !(path_lower.contains("credit_grants") || path_lower.contains("/dashboard/billing")) {
            return None;
        }
        response
            .request_org_header
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
    })
}

pub fn extract_openai_platform(
    expected_org: &str,
    page: &PageSnapshot,
    responses: &[CapturedResponse],
    observed_org_headers: &[String],
    now: i64,
) -> ExtractOutcome {
    match detect_auth_or_challenge(page) {
        AuthGate::Clear => {}
        AuthGate::LoginRequired(msg)
        | AuthGate::Challenge(msg)
        | AuthGate::PermissionDenied(msg) => {
            return ExtractOutcome::AuthRequired(msg.to_owned());
        }
    }

    if let Some(latest_header) = observed_org_headers.last().map(|s| s.trim())
        && !latest_header.is_empty()
        && latest_header != expected_org
    {
        return ExtractOutcome::IdentityMismatch {
            observed: jackin_core::plain(latest_header),
        };
    }

    if observed_org_headers.is_empty()
        && let Some(billing_header) = latest_billing_org_header(responses)
        && billing_header != expected_org
    {
        return ExtractOutcome::IdentityMismatch {
            observed: jackin_core::plain(billing_header),
        };
    }

    let evidence = parse_openai_api_org_evidence(responses, observed_org_headers);
    let explicit_active_match = evidence.active_orgs.iter().any(|org| org == expected_org);
    if !explicit_active_match
        && !evidence.member_orgs.is_empty()
        && !evidence.member_orgs.iter().any(|org| org == expected_org)
    {
        return ExtractOutcome::IdentityMismatch {
            observed: jackin_core::plain(&evidence.member_orgs[0]),
        };
    }

    let any_other_org_header_seen = observed_org_headers
        .iter()
        .any(|h| !h.trim().is_empty() && h.trim() != expected_org)
        || responses.iter().any(|r| {
            r.request_org_header
                .as_deref()
                .is_some_and(|h| !h.trim().is_empty() && h.trim() != expected_org)
        });
    let any_other_active_org_seen = any_other_org_header_seen
        || evidence
            .active_orgs
            .iter()
            .any(|org| !org.is_empty() && org != expected_org);

    let dom_orgs = if explicit_active_match {
        Vec::new()
    } else {
        parse_openai_dom_org_ids(page)
    };
    let dom_matched = dom_orgs.len() == 1 && dom_orgs[0] == expected_org;
    let dom_conflict = !dom_orgs.is_empty() && !dom_matched;
    if !explicit_active_match && dom_conflict {
        let other = dom_orgs
            .iter()
            .find(|org| org.as_str() != expected_org)
            .cloned()
            .unwrap_or_else(|| dom_orgs[0].clone());
        return ExtractOutcome::IdentityMismatch {
            observed: jackin_core::plain(&other),
        };
    }

    let single_member_match =
        evidence.member_orgs.len() == 1 && evidence.member_orgs[0] == expected_org;
    let default_org_match = evidence.default_orgs.iter().any(|org| org == expected_org);
    let membership_active_match =
        (single_member_match || default_org_match) && !any_other_active_org_seen && !dom_conflict;
    let api_matched = explicit_active_match || membership_active_match;
    let org_matched = api_matched || dom_matched;

    let allow_headerless_fallback = !any_other_active_org_seen
        && (evidence.member_orgs.len() <= 1
            || default_org_match
            || explicit_active_match
            || dom_matched);
    let balance = parse_openai_credit_grants(
        expected_org,
        responses,
        !allow_headerless_fallback || any_other_org_header_seen,
        now,
    )
    .or_else(|| {
        allow_headerless_fallback
            .then(|| parse_openai_dom_balance(page, now))
            .flatten()
    });
    let Some((available_minor, currency, expires_at)) = balance else {
        return ExtractOutcome::Pending;
    };

    if !org_matched {
        return ExtractOutcome::AuthRequired(
            "OpenAI organization identity could not be verified for this billing page".to_owned(),
        );
    }

    let offer = parse_openai_data_sharing(expected_org, responses, any_other_org_header_seen);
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
    });
    if let Some(offer) = offer {
        payload["offer"] = offer;
    }
    match serde_json::to_vec(&payload) {
        Ok(bytes) => ExtractOutcome::Ready(bytes),
        Err(error) => ExtractOutcome::ParseError(error.to_string()),
    }
}

fn gcp_billing_account_from_url(url: &str) -> Option<Result<String, &'static str>> {
    let parsed = parse_https_host(url, "console.cloud.google.com")?;
    let mut segments = parsed.path_segments()?;
    let first = segments.next()?;
    if !first.eq_ignore_ascii_case("billing") {
        return Some(Err("redirected away from Google Cloud Billing"));
    }
    let Some(account_seg) = segments.next().filter(|s| !s.is_empty()) else {
        return Some(Err(
            "Google Cloud Billing redirected to billing account picker",
        ));
    };
    if account_seg.eq_ignore_ascii_case("create") || account_seg.eq_ignore_ascii_case("manage") {
        return Some(Err("Google Cloud Billing redirected to billing setup page"));
    }
    Some(Ok(account_seg.to_owned()))
}

struct GcpReading {
    available_minor: f64,
    currency: String,
    expires_at: Option<i64>,
    trial_active: bool,
}

fn is_gcp_billing_api_url(url: &str) -> bool {
    parse_https_host(url, "console.cloud.google.com")
        .is_some_and(|parsed| parsed.path().to_ascii_lowercase().starts_with("/m/billing"))
        || parse_https_host(url, "cloudbilling.clients6.google.com").is_some()
}

fn parse_proto_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

fn parse_iso_currency(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(str::to_ascii_uppercase)
}

fn parse_proto_money(value: &Value) -> Option<(f64, String)> {
    let obj = value.as_object()?;
    let currency = obj
        .get("currencyCode")
        .or_else(|| obj.get("currency_code"))
        .or_else(|| obj.get("currency"))
        .and_then(parse_iso_currency)?;
    let has_units = obj.get("units").is_some_and(|v| !v.is_null());
    let has_nanos = obj.get("nanos").is_some_and(|v| !v.is_null());
    if !has_units && !has_nanos {
        return None;
    }
    let units = match obj.get("units") {
        Some(v) if !v.is_null() => parse_proto_i64(v)?,
        _ => 0,
    };
    let nanos = match obj.get("nanos") {
        Some(v) if !v.is_null() => parse_proto_i64(v)?,
        _ => 0,
    };
    if units < 0 || !(0..1_000_000_000).contains(&nanos) {
        return None;
    }
    let major = (units as f64) + (nanos as f64) / 1_000_000_000.0;
    let minor = scale_to_minor(major, &currency);
    (minor.is_finite() && minor >= 0.0).then_some((minor, currency))
}

fn normalized_key(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_preferred_gcp_balance_key(key: &str) -> bool {
    matches!(
        normalized_key(key).as_str(),
        "remainingamount"
            | "remainingbalance"
            | "remainingcredit"
            | "remainingcredits"
            | "availableamount"
            | "availablebalance"
            | "availablecredit"
            | "availablecredits"
            | "creditbalance"
            | "balance"
            | "remaining"
    )
}

fn is_excluded_gcp_money_key(key: &str) -> bool {
    let norm = normalized_key(key);
    norm.contains("used")
        || norm.contains("spent")
        || norm.contains("cost")
        || norm.contains("original")
        || norm.contains("initial")
        || norm.contains("charge")
        || norm.contains("tax")
        || norm.contains("subtotal")
        || norm.contains("discount")
        || norm.contains("budget")
        || norm.contains("threshold")
}

fn parse_flat_gcp_money(value: &Value) -> Option<(f64, String)> {
    let currency = value
        .get("currencyCode")
        .or_else(|| value.get("currency_code"))
        .or_else(|| value.get("currency"))
        .and_then(parse_iso_currency)?;
    let available_minor = if let Some(minor) = value["available_minor"].as_f64() {
        minor
    } else if let Some(amount) = value["remainingAmount"]
        .as_f64()
        .or_else(|| value["available"].as_f64())
    {
        scale_to_minor(amount, &currency)
    } else {
        return parse_proto_money(value);
    };
    (available_minor.is_finite() && available_minor >= 0.0).then_some((available_minor, currency))
}

enum GcpMoneySearch {
    Found(f64, String),
    Ambiguous,
    NotFound,
}

fn collect_gcp_money_array<F>(items: &[Value], depth: usize, search: F) -> GcpMoneySearch
where
    F: Fn(&Value, usize) -> GcpMoneySearch + Copy,
{
    let mut sum_currency: Option<String> = None;
    let mut sum_minor = 0.0_f64;
    for item in items {
        match search(item, depth + 1) {
            GcpMoneySearch::Found(minor, currency) => match &sum_currency {
                None => {
                    sum_currency = Some(currency);
                    sum_minor = minor;
                }
                Some(existing) if existing == &currency => {
                    sum_minor += minor;
                }
                Some(_) => return GcpMoneySearch::Ambiguous,
            },
            GcpMoneySearch::Ambiguous => return GcpMoneySearch::Ambiguous,
            GcpMoneySearch::NotFound => {}
        }
    }
    sum_currency.map_or(GcpMoneySearch::NotFound, |currency| {
        GcpMoneySearch::Found(sum_minor, currency)
    })
}

fn find_preferred_gcp_money(value: &Value, depth: usize) -> GcpMoneySearch {
    if depth > 12 {
        return GcpMoneySearch::NotFound;
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if !is_preferred_gcp_balance_key(k) {
                    continue;
                }
                if let Some((minor, currency)) = parse_proto_money(v) {
                    return GcpMoneySearch::Found(minor, currency);
                }
                match find_preferred_gcp_money(v, depth + 1) {
                    GcpMoneySearch::NotFound => {}
                    other => return other,
                }
            }
            for (k, v) in map {
                if is_preferred_gcp_balance_key(k) || is_excluded_gcp_money_key(k) {
                    continue;
                }
                match find_preferred_gcp_money(v, depth + 1) {
                    GcpMoneySearch::NotFound => {}
                    other => return other,
                }
            }
            GcpMoneySearch::NotFound
        }
        Value::Array(items) => collect_gcp_money_array(items, depth, find_preferred_gcp_money),
        _ => GcpMoneySearch::NotFound,
    }
}

fn find_any_gcp_money(value: &Value, depth: usize) -> GcpMoneySearch {
    if depth > 12 {
        return GcpMoneySearch::NotFound;
    }
    if let Some((minor, currency)) = parse_proto_money(value) {
        return GcpMoneySearch::Found(minor, currency);
    }
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if is_excluded_gcp_money_key(k) {
                    continue;
                }
                match find_any_gcp_money(v, depth + 1) {
                    GcpMoneySearch::NotFound => {}
                    other => return other,
                }
            }
            GcpMoneySearch::NotFound
        }
        Value::Array(items) => collect_gcp_money_array(items, depth, find_any_gcp_money),
        _ => GcpMoneySearch::NotFound,
    }
}

fn parse_gcp_timestamp(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value.as_str().and_then(|s| {
            time::OffsetDateTime::parse(s.trim(), &time::format_description::well_known::Rfc3339)
                .ok()
                .map(time::OffsetDateTime::unix_timestamp)
        })
    })
}

fn find_gcp_expiry(value: &Value, depth: usize) -> Option<i64> {
    if depth > 12 {
        return None;
    }
    match value {
        Value::Object(map) => {
            for key in [
                "expires_at",
                "expiresAt",
                "expirationTime",
                "expiration_time",
            ] {
                if let Some(ts) = map.get(key).and_then(parse_gcp_timestamp) {
                    return Some(ts);
                }
            }
            map.values().find_map(|v| find_gcp_expiry(v, depth + 1))
        }
        Value::Array(items) => items
            .iter()
            .filter_map(|v| find_gcp_expiry(v, depth + 1))
            .min(),
        _ => None,
    }
}

fn find_gcp_trial_active(value: &Value, depth: usize) -> bool {
    if depth > 12 {
        return false;
    }
    match value {
        Value::Object(map) => {
            for key in [
                "trial_active",
                "trialActive",
                "isFreeTrial",
                "freeTrialActive",
            ] {
                if let Some(active) = map.get(key).and_then(Value::as_bool) {
                    return active;
                }
            }
            map.values().any(|v| find_gcp_trial_active(v, depth + 1))
        }
        Value::Array(items) => items.iter().any(|v| find_gcp_trial_active(v, depth + 1)),
        _ => false,
    }
}

fn gcp_response_matches_account(expected_billing_id: &str, response: &CapturedResponse) -> bool {
    let expected = expected_billing_id.trim().to_ascii_lowercase();
    if expected.is_empty() {
        return false;
    }
    let url_lower = response.url.to_ascii_lowercase();
    let body_lower = response.body.to_ascii_lowercase();
    if let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) {
        for key in [
            "billingAccountId",
            "billing_account_id",
            "billingAccountName",
        ] {
            if let Some(found) = value.get(key).and_then(Value::as_str) {
                let normalized = found
                    .trim()
                    .strip_prefix("billingAccounts/")
                    .unwrap_or(found.trim());
                if !normalized.eq_ignore_ascii_case(&expected) {
                    return false;
                }
            }
        }
    }
    url_lower.contains(&expected) || body_lower.contains(&expected)
}

fn parse_gcp_network(
    expected_billing_id: &str,
    responses: &[CapturedResponse],
) -> Option<GcpReading> {
    for response in responses.iter().rev() {
        if response.status >= 400
            || !is_gcp_billing_api_url(&response.url)
            || !gcp_response_matches_account(expected_billing_id, response)
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) else {
            continue;
        };
        let money = if let Some(flat) = parse_flat_gcp_money(&value) {
            Some(flat)
        } else {
            match find_preferred_gcp_money(&value, 0) {
                GcpMoneySearch::Found(minor, currency) => Some((minor, currency)),
                GcpMoneySearch::Ambiguous => None,
                GcpMoneySearch::NotFound => match find_any_gcp_money(&value, 0) {
                    GcpMoneySearch::Found(minor, currency) => Some((minor, currency)),
                    GcpMoneySearch::Ambiguous | GcpMoneySearch::NotFound => None,
                },
            }
        };
        let Some((available_minor, currency)) = money else {
            continue;
        };
        if !available_minor.is_finite() || available_minor < 0.0 {
            continue;
        }
        let expires_at = find_gcp_expiry(&value, 0);
        let trial_active = find_gcp_trial_active(&value, 0);
        return Some(GcpReading {
            available_minor,
            currency,
            expires_at,
            trial_active,
        });
    }
    None
}

fn corroborating_iso_currency(text: &str) -> Option<String> {
    for token in text.split(|c: char| !c.is_ascii_alphabetic()) {
        if matches!(
            token,
            "USD" | "SGD" | "EUR" | "GBP" | "JPY" | "AUD" | "CAD" | "NZD" | "HKD" | "CHF" | "INR"
        ) {
            return Some(token.to_owned());
        }
    }
    None
}

fn gcp_balance_windows(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut windows = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("credit card")
            || !(lower.contains("credit") || lower.contains("free trial"))
        {
            continue;
        }
        let joined = collect_bounded_window(&lines, idx, 4);
        if !joined.is_empty() {
            windows.push(joined);
        }
    }
    windows
}

fn parse_gcp_dom(page: &PageSnapshot, now: i64) -> Result<Option<GcpReading>, String> {
    if page.text.trim().is_empty() {
        return Ok(None);
    }
    let lower = page.text.to_ascii_lowercase();
    let windows = gcp_balance_windows(&page.text);
    if windows.is_empty() {
        return Ok(None);
    }

    let mut reading = None;
    let mut selected_window = None;
    let mut ambiguous_bare_dollar = false;
    for focused in &windows {
        if let Some((amount, currency)) = parse_amount_with_currency(focused, false) {
            reading = Some((scale_to_minor(amount, &currency), currency));
            selected_window = Some(focused.as_str());
            break;
        }
        if !has_bare_dollar_amount(focused) {
            continue;
        }
        if let Some(iso) =
            corroborating_iso_currency(focused).or_else(|| corroborating_iso_currency(&page.text))
        {
            if let Some((amount, _)) = parse_amount_with_currency(focused, true) {
                reading = Some((scale_to_minor(amount, &iso), iso));
                selected_window = Some(focused.as_str());
                break;
            }
        } else {
            ambiguous_bare_dollar = true;
        }
    }
    if reading.is_none() && ambiguous_bare_dollar {
        return Err(
            "ambiguous currency symbol '$' without ISO currency code on Google Cloud Billing page"
                .to_owned(),
        );
    }

    let Some((available_minor, currency)) = reading else {
        return Ok(None);
    };
    let expires_at = selected_window.and_then(|window| parse_expiry_from_text(window, now));
    let trial_active = lower.contains("free trial")
        && !lower.contains("trial ended")
        && !lower.contains("trial expired");
    Ok(Some(GcpReading {
        available_minor,
        currency,
        expires_at,
        trial_active,
    }))
}

pub fn extract_google_cloud_billing(
    expected_billing_id: &str,
    page: &PageSnapshot,
    responses: &[CapturedResponse],
    now: i64,
) -> ExtractOutcome {
    match detect_auth_or_challenge(page) {
        AuthGate::Clear => {}
        AuthGate::LoginRequired(msg)
        | AuthGate::Challenge(msg)
        | AuthGate::PermissionDenied(msg) => {
            return ExtractOutcome::AuthRequired(msg.to_owned());
        }
    }

    match gcp_billing_account_from_url(&page.url) {
        None => return ExtractOutcome::Pending,
        Some(Err(reason)) => return ExtractOutcome::AuthRequired(reason.to_owned()),
        Some(Ok(observed)) => {
            if !observed.eq_ignore_ascii_case(expected_billing_id) {
                return ExtractOutcome::IdentityMismatch {
                    observed: jackin_core::plain(&observed),
                };
            }
        }
    }

    let reading = match parse_gcp_network(expected_billing_id, responses) {
        Some(r) => r,
        None => match parse_gcp_dom(page, now) {
            Ok(Some(r)) => r,
            Ok(None) => return ExtractOutcome::Pending,
            Err(msg) => return ExtractOutcome::ParseError(msg),
        },
    };

    let mut payload = json!({
        "source": "browser-snapshot",
        "identity": expected_billing_id,
        "captured_at": now,
        "balance": {
            "available_minor": reading.available_minor,
            "currency": reading.currency,
            "expires_at": reading.expires_at,
            "label": "Cloud credit balance",
        },
        "trial_active": reading.trial_active,
    });
    if reading.trial_active {
        payload["offer"] = json!({
            "kind": "free-trial-upgrade",
            "state": "eligible",
        });
    }
    match serde_json::to_vec(&payload) {
        Ok(bytes) => ExtractOutcome::Ready(bytes),
        Err(error) => ExtractOutcome::ParseError(error.to_string()),
    }
}

fn valid_grouped_int(part: &str, sep: char) -> bool {
    let mut groups = part.split(sep);
    let Some(first) = groups.next() else {
        return false;
    };
    if first.is_empty()
        || first.len() > 3
        || first.starts_with('0')
        || !first.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let mut count = 0usize;
    for group in groups {
        if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count > 0
}

fn is_group_space(ch: char) -> bool {
    matches!(ch, ' ' | '\u{00A0}' | '\u{202F}' | '\u{2009}')
}

fn valid_space_grouped_int(int_part: &str) -> bool {
    let Some(sep) = int_part.chars().find(|&c| is_group_space(c)) else {
        return false;
    };
    if int_part.chars().any(|c| is_group_space(c) && c != sep) {
        return false;
    }
    let mut parts = int_part.split(sep);
    let Some(first) = parts.next() else {
        return false;
    };
    if !(1..=3).contains(&first.len())
        || first.starts_with('0')
        || !first.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let mut count = 0usize;
    for part in parts {
        if part.len() != 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count >= 1
}

fn valid_fraction(frac: &str) -> bool {
    (1..=2).contains(&frac.len()) && frac.bytes().all(|b| b.is_ascii_digit())
}

fn normalize_space_grouped_token(token: &str, commas: usize, dots: usize) -> Option<String> {
    if commas + dots > 1 {
        return None;
    }
    if commas == 0 && dots == 0 {
        if valid_space_grouped_int(token) {
            return Some(token.chars().filter(|c| !is_group_space(*c)).collect());
        }
        return None;
    }
    let sep = if commas == 1 { ',' } else { '.' };
    let (int_part, frac) = token.split_once(sep)?;
    if valid_space_grouped_int(int_part) && valid_fraction(frac) {
        let digits: String = int_part.chars().filter(|c| !is_group_space(*c)).collect();
        return Some(format!("{digits}.{frac}"));
    }
    None
}

fn normalize_number_token(token: &str) -> Option<String> {
    if token.is_empty() {
        return None;
    }
    if token.bytes().all(|b| b.is_ascii_digit()) {
        return Some(token.to_owned());
    }
    let commas = token.matches(',').count();
    let dots = token.matches('.').count();
    if token.chars().any(is_group_space) {
        return normalize_space_grouped_token(token, commas, dots);
    }
    if commas > 0 && dots > 0 {
        if dots == 1
            && let Some((int_part, frac)) = token.split_once('.')
            && valid_grouped_int(int_part, ',')
            && valid_fraction(frac)
        {
            return Some(format!("{}.{frac}", int_part.replace(',', "")));
        }
        if commas == 1
            && let Some((int_part, frac)) = token.split_once(',')
            && valid_grouped_int(int_part, '.')
            && valid_fraction(frac)
        {
            return Some(format!("{}.{frac}", int_part.replace('.', "")));
        }
        return None;
    }
    if commas > 0 {
        if commas == 1
            && let Some((int_part, frac)) = token.split_once(',')
            && !int_part.is_empty()
            && int_part.bytes().all(|b| b.is_ascii_digit())
            && valid_fraction(frac)
        {
            return Some(format!("{int_part}.{frac}"));
        }
        if valid_grouped_int(token, ',') {
            return Some(token.replace(',', ""));
        }
        return None;
    }
    if dots == 1
        && let Some((int_part, frac)) = token.split_once('.')
        && !int_part.is_empty()
        && int_part.bytes().all(|b| b.is_ascii_digit())
        && valid_fraction(frac)
    {
        return Some(token.to_owned());
    }
    if dots > 1 && valid_grouped_int(token, '.') {
        return Some(token.replace('.', ""));
    }
    None
}

fn is_counter_unit_word(word: &str) -> bool {
    matches!(
        word,
        "day"
            | "days"
            | "week"
            | "weeks"
            | "month"
            | "months"
            | "year"
            | "years"
            | "hour"
            | "hours"
            | "min"
            | "mins"
            | "minute"
            | "minutes"
    )
}

fn ascii_space_starts_separate_number(after_space: &str) -> bool {
    let digit_len = after_space.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len == 4 {
        return true;
    }
    let rest = &after_space[digit_len..];
    if rest.starts_with('-') || rest.starts_with('/') {
        return true;
    }
    if let Some(after_ws) = rest.strip_prefix(' ') {
        let word = after_ws
            .trim_start_matches(' ')
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or_default();
        if is_counter_unit_word(&word.to_ascii_lowercase()) {
            return true;
        }
    }
    false
}

fn parse_number_prefix_span(s: &str) -> Option<(f64, usize)> {
    let trimmed = s.trim_start();
    let leading = s.len() - trimmed.len();
    let mut end = 0;
    let mut seen_sep = false;
    let mut iter = trimmed.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if ch.is_ascii_digit() {
            end = idx + ch.len_utf8();
        } else if ch == ',' || ch == '.' {
            seen_sep = true;
            end = idx + ch.len_utf8();
        } else if !seen_sep
            && end > 0
            && is_group_space(ch)
            && iter.peek().is_some_and(|(_, next)| next.is_ascii_digit())
        {
            if ch == ' ' && ascii_space_starts_separate_number(&trimmed[idx + 1..]) {
                break;
            }
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let raw = trimmed[..end].trim_end_matches(['.', ',']);
    let normalized = normalize_number_token(raw)?;
    let amount = normalized
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)?;
    Some((amount, leading + raw.len()))
}

fn is_minus_sign(ch: char) -> bool {
    matches!(ch, '-' | '\u{2212}')
}

fn has_leading_negative_sign(text: &str, start: usize) -> bool {
    let before = &text[..start];
    let Some(last) = before.chars().next_back() else {
        return false;
    };
    if is_minus_sign(last) {
        return true;
    }
    if is_group_space(last) {
        let without_spaces = before.trim_end_matches(is_group_space);
        if let Some(sign) = without_spaces.chars().next_back()
            && is_minus_sign(sign)
        {
            let before_sign = &without_spaces[..without_spaces.len() - sign.len_utf8()];
            let preceded_by_word = before_sign
                .trim_end_matches(is_group_space)
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
            return !preceded_by_word;
        }
    }
    false
}

fn is_accounting_parenthesized(text: &str, start: usize, end: usize) -> bool {
    let before_paren = text[..start]
        .trim_end_matches(is_group_space)
        .ends_with('(');
    if !before_paren {
        return false;
    }
    let after = text[end..].trim_start_matches(is_group_space);
    if after.starts_with(')') {
        return true;
    }
    let after_iso = after
        .trim_start_matches(|c: char| c.is_ascii_uppercase())
        .trim_start_matches(is_group_space);
    after.len() != after_iso.len() && after_iso.starts_with(')')
}

fn is_negative_or_parenthesized(text: &str, start: usize, end: usize) -> bool {
    has_leading_negative_sign(text, start) || is_accounting_parenthesized(text, start, end)
}

fn strip_preceding_currency_prefix(text: &str, digit_pos: usize) -> usize {
    const SYMBOLS: [&str; 12] = [
        "AUS$", "CA$", "HK$", "NZ$", "SG$", "US$", "A$", "S$", "€", "£", "¥", "$",
    ];
    let before = text[..digit_pos].trim_end_matches(is_group_space);
    for sym in SYMBOLS {
        if let Some(stripped) = before.strip_suffix(sym) {
            let sym_start = stripped.len();
            let needs_alpha_boundary = sym.as_bytes()[0].is_ascii_alphabetic();
            if !needs_alpha_boundary || preceding_is_non_alpha(text, sym_start) {
                return sym_start;
            }
        }
    }
    digit_pos
}

fn extract_trailing_number_token(before: &str) -> Option<(usize, &str)> {
    let trimmed = before.trim_end_matches(is_group_space);
    if !trimmed.bytes().last().is_some_and(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut start = trimmed.len();
    let chars: Vec<(usize, char)> = trimmed.char_indices().collect();
    let mut i = chars.len();
    while i > 0 {
        i -= 1;
        let (c_idx, ch) = chars[i];
        let prev_digit = i > 0 && chars[i - 1].1.is_ascii_digit();
        let next_digit = i + 1 < chars.len() && chars[i + 1].1.is_ascii_digit();
        let keep = ch.is_ascii_digit()
            || ((ch == ',' || ch == '.') && prev_digit)
            || (is_group_space(ch) && prev_digit && next_digit);
        if keep {
            start = c_idx;
        } else {
            break;
        }
    }
    Some((start, &trimmed[start..]))
}

fn preceding_is_non_alpha(text: &str, idx: usize) -> bool {
    idx == 0 || !text.as_bytes()[idx - 1].is_ascii_alphabetic()
}

fn has_bare_dollar_amount(text: &str) -> bool {
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'$'
            && preceding_is_non_alpha(text, idx)
            && let Some((_, span)) = parse_number_prefix_span(&text[idx + 1..])
            && !is_negative_or_parenthesized(text, idx, idx + 1 + span)
        {
            return true;
        }
    }
    false
}

fn parse_amount_with_currency(text: &str, allow_bare_dollar: bool) -> Option<(f64, String)> {
    const PREFIXES: [(&str, &str); 11] = [
        ("AUS$", "AUD"),
        ("CA$", "CAD"),
        ("HK$", "HKD"),
        ("NZ$", "NZD"),
        ("SG$", "SGD"),
        ("US$", "USD"),
        ("A$", "AUD"),
        ("S$", "SGD"),
        ("€", "EUR"),
        ("£", "GBP"),
        ("¥", "JPY"),
    ];
    const ISO_CODES: [&str; 11] = [
        "USD", "SGD", "EUR", "GBP", "JPY", "AUD", "CAD", "NZD", "HKD", "CHF", "INR",
    ];

    let mut best: Option<(usize, usize, f64, String)> = None;
    let mut record = |pos: usize, specificity: usize, amount: f64, iso: &str| {
        let replace = match &best {
            None => true,
            Some((best_pos, best_spec, _, _)) => {
                pos < *best_pos || (pos == *best_pos && specificity > *best_spec)
            }
        };
        if replace {
            best = Some((pos, specificity, amount, iso.to_owned()));
        }
    };

    for (prefix, iso) in PREFIXES {
        let needs_alpha_boundary = prefix.as_bytes()[0].is_ascii_alphabetic();
        for (idx, _) in text.match_indices(prefix) {
            if needs_alpha_boundary && !preceding_is_non_alpha(text, idx) {
                continue;
            }
            let after_idx = idx + prefix.len();
            if let Some((amount, span)) = parse_number_prefix_span(&text[after_idx..])
                && !is_negative_or_parenthesized(text, idx, after_idx + span)
            {
                record(idx, prefix.len(), amount, iso);
            }
        }
    }

    for iso in ISO_CODES {
        for (idx, _) in text.match_indices(iso) {
            let after_idx = idx + iso.len();
            let after_ok =
                after_idx == text.len() || !text.as_bytes()[after_idx].is_ascii_alphabetic();
            if !preceding_is_non_alpha(text, idx) || !after_ok {
                continue;
            }
            if let Some((amount, span)) = parse_number_prefix_span(&text[after_idx..])
                && !is_negative_or_parenthesized(text, idx, after_idx + span)
            {
                record(idx, iso.len(), amount, iso);
            }
            if let Some((pos, candidate)) = extract_trailing_number_token(&text[..idx]) {
                let prefix_start = strip_preceding_currency_prefix(text, pos);
                if !is_negative_or_parenthesized(text, pos, after_idx)
                    && !is_negative_or_parenthesized(text, prefix_start, after_idx)
                    && let Some(normalized) = normalize_number_token(candidate)
                    && let Ok(amount) = normalized.parse::<f64>()
                    && amount.is_finite()
                    && amount >= 0.0
                {
                    record(prefix_start, iso.len(), amount, iso);
                }
            }
        }
    }

    if allow_bare_dollar {
        for (idx, _) in text.match_indices('$') {
            if preceding_is_non_alpha(text, idx)
                && let Some((amount, span)) = parse_number_prefix_span(&text[idx + 1..])
                && !is_negative_or_parenthesized(text, idx, idx + 1 + span)
            {
                record(idx, 1, amount, "USD");
            }
        }
    }

    best.map(|(_, _, amount, iso)| (amount, iso))
}

fn parse_month(name: &str) -> Option<Month> {
    match name.to_ascii_lowercase().trim_end_matches('.') {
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

fn parse_date_epoch(fragment: &str) -> Option<i64> {
    let trimmed = fragment.trim();
    let first = trimmed.split_whitespace().next()?;
    let iso_parts: Vec<&str> = first.split('-').collect();
    if iso_parts.len() == 3
        && let (Ok(y), Ok(m), Ok(d)) = (
            iso_parts[0].parse::<i32>(),
            iso_parts[1].parse::<u8>(),
            iso_parts[2]
                .trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u8>(),
        )
        && let Ok(month) = Month::try_from(m)
        && let Ok(date) = Date::from_calendar_date(y, month, d)
    {
        return Some(
            PrimitiveDateTime::new(date, Time::MIDNIGHT)
                .assume_utc()
                .unix_timestamp(),
        );
    }

    let words: Vec<&str> = trimmed
        .split_whitespace()
        .take(3)
        .map(|w| w.trim_matches(|c: char| c == ',' || c == '.'))
        .collect();
    if words.len() == 3 {
        if let (Some(month), Ok(day), Ok(year)) = (
            parse_month(words[0]),
            words[1].parse::<u8>(),
            words[2].parse::<i32>(),
        ) && let Ok(date) = Date::from_calendar_date(year, month, day)
        {
            return Some(
                PrimitiveDateTime::new(date, Time::MIDNIGHT)
                    .assume_utc()
                    .unix_timestamp(),
            );
        }
        if let (Ok(day), Some(month), Ok(year)) = (
            words[0].parse::<u8>(),
            parse_month(words[1]),
            words[2].parse::<i32>(),
        ) && let Ok(date) = Date::from_calendar_date(year, month, day)
        {
            return Some(
                PrimitiveDateTime::new(date, Time::MIDNIGHT)
                    .assume_utc()
                    .unix_timestamp(),
            );
        }
    }
    None
}

fn parse_expiry_from_text(text: &str, now: i64) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    for marker in ["expires on ", "expires "] {
        for (idx, _) in lower.match_indices(marker) {
            let after = &text[idx + marker.len()..];
            if let Some(epoch) = parse_date_epoch(after) {
                return Some(epoch);
            }
        }
    }
    let words: Vec<&str> = lower.split_whitespace().collect();
    for window in words.windows(3) {
        if (window[1] == "days" || window[1] == "day")
            && (window[2].starts_with("remaining") || window[2].starts_with("left"))
            && let Ok(days) = window[0].parse::<i64>()
            && days >= 0
        {
            return Some(now.saturating_add(days.saturating_mul(DAY_SECS)));
        }
    }
    None
}
