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

fn parse_openai_org_ids(
    page: &PageSnapshot,
    responses: &[CapturedResponse],
    observed_org_headers: &[String],
) -> Vec<String> {
    let mut ids = Vec::new();

    for header in observed_org_headers {
        push_unique(&mut ids, header);
    }

    for response in responses {
        if let Some(header) = &response.request_org_header {
            push_unique(&mut ids, header);
        }
        let lower_url = response.url.to_ascii_lowercase();
        if !(lower_url.contains("/organizations")
            || lower_url.contains("/v1/me")
            || lower_url.contains("/onboarding/login"))
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) else {
            continue;
        };
        for key in ["default_org", "org_id", "organization_id", "active_org_id"] {
            if let Some(org) = value.get(key).and_then(Value::as_str) {
                push_unique(&mut ids, org);
            }
        }
        if let Some(orgs) = value["orgs"]["data"]
            .as_array()
            .or_else(|| value["data"].as_array())
        {
            for org in orgs {
                if org["is_default"].as_bool().unwrap_or(false)
                    && let Some(id) = org["id"].as_str()
                {
                    push_unique(&mut ids, id);
                }
            }
            if ids.is_empty()
                && orgs.len() == 1
                && let Some(id) = orgs[0]["id"].as_str()
            {
                push_unique(&mut ids, id);
            }
        }
    }

    if ids.is_empty() && is_openai_billing_url(&page.url) {
        for token in page
            .text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        {
            if token.starts_with("org-") && token.len() > 6 {
                push_unique(&mut ids, token);
            }
        }
    }

    ids
}

fn is_openai_billing_url(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    parsed
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("platform.openai.com"))
        && parsed
            .path()
            .to_ascii_lowercase()
            .starts_with("/settings/organization/billing")
}

fn parse_openai_credit_grants(
    responses: &[CapturedResponse],
    now: i64,
) -> Option<(f64, String, Option<i64>)> {
    for response in responses.iter().rev() {
        if response.status >= 400 || !response.url.to_ascii_lowercase().contains("credit_grants") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) else {
            continue;
        };
        let Some(total_available) = value["total_available"].as_f64() else {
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

fn parse_openai_data_sharing(responses: &[CapturedResponse]) -> Option<Value> {
    for response in responses.iter().rev() {
        let lower = response.url.to_ascii_lowercase();
        if response.status >= 400
            || !(lower.contains("data_sharing") || lower.contains("data_controls"))
        {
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
    let idx = lines
        .iter()
        .position(|line| line.to_ascii_lowercase().contains("credit balance"))?;
    let window = &lines[idx..lines.len().min(idx + 5)];
    let joined = window.join(" ");
    let (amount, currency) = parse_amount_with_currency(&joined, true)?;
    let expires_at = parse_expiry_from_text(&page.text, now);
    Some((scale_to_minor(amount, &currency), currency, expires_at))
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

    let observed_orgs = parse_openai_org_ids(page, responses, observed_org_headers);
    let org_matched = observed_orgs.iter().any(|org| org == expected_org);
    if !observed_orgs.is_empty() && !org_matched {
        return ExtractOutcome::IdentityMismatch {
            observed: observed_orgs[0].clone(),
        };
    }

    let balance =
        parse_openai_credit_grants(responses, now).or_else(|| parse_openai_dom_balance(page, now));
    let Some((available_minor, currency, expires_at)) = balance else {
        return ExtractOutcome::Pending;
    };

    if !org_matched {
        return ExtractOutcome::AuthRequired(
            "OpenAI organization identity could not be verified for this billing page".to_owned(),
        );
    }

    let offer = parse_openai_data_sharing(responses);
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
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    if !host.eq_ignore_ascii_case("console.cloud.google.com") {
        return None;
    }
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

fn parse_gcp_network(responses: &[CapturedResponse]) -> Option<GcpReading> {
    for response in responses.iter().rev() {
        let lower = response.url.to_ascii_lowercase();
        if response.status >= 400
            || !(lower.contains("console.cloud.google.com/m/billing")
                || lower.contains("cloudbilling.clients6.google.com"))
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(strip_xssi(&response.body)) else {
            continue;
        };
        let currency = value["currencyCode"]
            .as_str()
            .or_else(|| value["currency"].as_str())
            .map(str::trim)
            .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_alphabetic()))
            .map(str::to_ascii_uppercase)?;
        let available_minor = if let Some(minor) = value["available_minor"].as_f64() {
            minor
        } else if let Some(amount) = value["remainingAmount"]
            .as_f64()
            .or_else(|| value["available"].as_f64())
        {
            scale_to_minor(amount, &currency)
        } else if let Some(units) = value["units"].as_i64() {
            let nanos = value["nanos"].as_i64().unwrap_or(0);
            let major = (units as f64) + (nanos as f64) / 1_000_000_000.0;
            scale_to_minor(major, &currency)
        } else {
            continue;
        };
        if !available_minor.is_finite() || available_minor < 0.0 {
            continue;
        }
        let expires_at = value["expires_at"]
            .as_i64()
            .or_else(|| value["expiresAt"].as_i64());
        let trial_active = value["trial_active"]
            .as_bool()
            .or_else(|| value["trialActive"].as_bool())
            .or_else(|| value["isFreeTrial"].as_bool())
            .unwrap_or(false);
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

fn parse_gcp_dom(page: &PageSnapshot, now: i64) -> Result<Option<GcpReading>, String> {
    if page.text.trim().is_empty() {
        return Ok(None);
    }
    let lower = page.text.to_ascii_lowercase();
    let has_billing_cue = lower.contains("credit")
        || lower.contains("remaining")
        || lower.contains("free trial")
        || lower.contains("balance");
    if !has_billing_cue {
        return Ok(None);
    }

    let reading = if let Some((amount, currency)) = parse_amount_with_currency(&page.text, false) {
        Some((scale_to_minor(amount, &currency), currency))
    } else if has_bare_dollar_amount(&page.text) {
        if let Some(iso) = corroborating_iso_currency(&page.text) {
            parse_amount_with_currency(&page.text, true)
                .map(|(amount, _)| (scale_to_minor(amount, &iso), iso))
        } else {
            return Err(
                "ambiguous currency symbol '$' without ISO currency code on Google Cloud Billing page"
                    .to_owned(),
            );
        }
    } else {
        None
    };

    let Some((available_minor, currency)) = reading else {
        return Ok(None);
    };
    let expires_at = parse_expiry_from_text(&page.text, now);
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
                return ExtractOutcome::IdentityMismatch { observed };
            }
        }
    }

    let reading = match parse_gcp_network(responses) {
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

fn parse_number_prefix(s: &str) -> Option<f64> {
    let trimmed = s.trim_start();
    let mut end = 0;
    let mut saw_digit = false;
    let mut saw_dot = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_ascii_digit() {
            saw_digit = true;
            end = idx + ch.len_utf8();
        } else if ch == ',' && saw_digit && !saw_dot {
            end = idx + ch.len_utf8();
        } else if ch == '.' && !saw_dot {
            saw_dot = true;
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if !saw_digit {
        return None;
    }
    let clean: String = trimmed[..end].chars().filter(|&c| c != ',').collect();
    clean
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

fn has_bare_dollar_amount(text: &str) -> bool {
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'$' {
            let prev_alpha = idx > 0 && bytes[idx - 1].is_ascii_alphabetic();
            if !prev_alpha && parse_number_prefix(&text[idx + 1..]).is_some() {
                return true;
            }
        }
    }
    false
}

fn parse_amount_with_currency(text: &str, allow_bare_dollar: bool) -> Option<(f64, String)> {
    const PREFIXES: [(&str, &str); 10] = [
        ("US$", "USD"),
        ("S$", "SGD"),
        ("SG$", "SGD"),
        ("A$", "AUD"),
        ("CA$", "CAD"),
        ("NZ$", "NZD"),
        ("HK$", "HKD"),
        ("€", "EUR"),
        ("£", "GBP"),
        ("¥", "JPY"),
    ];
    for (prefix, iso) in PREFIXES {
        for (idx, _) in text.match_indices(prefix) {
            if let Some(amount) = parse_number_prefix(&text[idx + prefix.len()..]) {
                return Some((amount, iso.to_owned()));
            }
        }
    }

    const ISO_CODES: [&str; 11] = [
        "USD", "SGD", "EUR", "GBP", "JPY", "AUD", "CAD", "NZD", "HKD", "CHF", "INR",
    ];
    for iso in ISO_CODES {
        for (idx, _) in text.match_indices(iso) {
            let before_ok = idx == 0 || !text.as_bytes()[idx - 1].is_ascii_alphabetic();
            let after_idx = idx + iso.len();
            let after_ok =
                after_idx == text.len() || !text.as_bytes()[after_idx].is_ascii_alphabetic();
            if before_ok
                && after_ok
                && let Some(amount) = parse_number_prefix(&text[after_idx..])
            {
                return Some((amount, iso.to_owned()));
            }
        }
    }

    let tokens: Vec<&str> = text.split_whitespace().collect();
    for pair in tokens.windows(2) {
        let code = pair[1].trim_matches(|c: char| !c.is_ascii_alphabetic());
        if ISO_CODES.contains(&code)
            && let Some(amount) = parse_number_prefix(pair[0])
        {
            return Some((amount, code.to_owned()));
        }
    }

    if allow_bare_dollar {
        for (idx, _) in text.match_indices('$') {
            if let Some(amount) = parse_number_prefix(&text[idx + 1..]) {
                return Some((amount, "USD".to_owned()));
            }
        }
    }
    None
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
        if let Some(idx) = lower.find(marker) {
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
