// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_core::{Secret, Timestamp};
use jackin_usage_provider_core::{Auth, Http, ProviderError};
use serde_json::{Value, json};
use url::form_urlencoded::Serializer;

use crate::accounts::{ConnectionError, UsageProvider};
use crate::credits;

const MAX_PAGES: usize = 100;
const ANTHROPIC_COST_REPORT_URL: &str = "https://api.anthropic.com/v1/organizations/cost_report";
const OPENAI_COSTS_URL: &str = "https://api.openai.com/v1/organization/costs";

pub fn validate_admin_key(
    provider: UsageProvider,
    key: &Secret,
) -> Result<Secret, ConnectionError> {
    let prefix = match provider {
        UsageProvider::AnthropicPlatform => "sk-ant-admin",
        UsageProvider::OpenAiPlatform => "sk-admin-",
        _ => return Err(ConnectionError::CredentialKind),
    };
    let trimmed = key.expose().trim();
    if trimmed.len() <= prefix.len()
        || !trimmed.starts_with(prefix)
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(ConnectionError::Invalid);
    }
    Ok(Secret::new(trimmed.to_owned()))
}

fn currency_scale(currency: &str) -> f64 {
    let exp = match currency.trim().to_ascii_uppercase().as_str() {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" | "BIF" | "DJF" | "GNF" | "KMF" | "PYG"
        | "RWF" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    };
    10_f64.powi(exp)
}

fn parse_anthropic_page(
    body: &Value,
    expected_currency: &str,
) -> Result<(f64, Option<String>), ProviderError> {
    let buckets = body["data"].as_array().ok_or(ProviderError::Decode(
        "Anthropic cost report has no data array",
    ))?;
    let mut sum = 0.0_f64;
    for bucket in buckets {
        let Some(results) = bucket["results"].as_array() else {
            continue;
        };
        for item in results {
            if let Some(code) = item["currency"].as_str()
                && !code.eq_ignore_ascii_case(expected_currency)
            {
                return Err(ProviderError::Decode(
                    "Anthropic cost report currency mismatch",
                ));
            }
            let raw = item.get("amount").ok_or(ProviderError::Decode(
                "Anthropic cost report entry is missing amount",
            ))?;
            let cents = match raw {
                Value::String(text) => text.trim().parse::<f64>().ok(),
                Value::Number(number) => number.as_f64(),
                _ => None,
            }
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or(ProviderError::Decode(
                "Anthropic cost report amount is invalid",
            ))?;
            sum = credits::checked_add_finite(sum, cents).ok_or(ProviderError::OUT_OF_RANGE)?;
        }
    }
    let next = if body["has_more"].as_bool() == Some(true) {
        body["next_page"]
            .as_str()
            .map(str::trim)
            .filter(|page| !page.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    Ok((sum, next))
}

fn parse_openai_page(
    body: &Value,
    expected_currency: &str,
) -> Result<(f64, Option<String>), ProviderError> {
    let buckets = body["data"].as_array().ok_or(ProviderError::Decode(
        "OpenAI costs response has no data array",
    ))?;
    let scale = currency_scale(expected_currency);
    let mut sum = 0.0_f64;
    for bucket in buckets {
        let Some(results) = bucket["results"].as_array() else {
            continue;
        };
        for item in results {
            let amount = &item["amount"];
            if let Some(code) = amount["currency"].as_str()
                && !code.eq_ignore_ascii_case(expected_currency)
            {
                return Err(ProviderError::Decode(
                    "OpenAI costs response currency mismatch",
                ));
            }
            let major = match &amount["value"] {
                Value::Number(number) => number.as_f64(),
                Value::String(text) => text.trim().parse::<f64>().ok(),
                _ => None,
            }
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or(ProviderError::Decode(
                "OpenAI costs response amount is invalid",
            ))?;
            let minor = (major * scale).round();
            if !minor.is_finite() {
                return Err(ProviderError::OUT_OF_RANGE);
            }
            sum = credits::checked_add_finite(sum, minor).ok_or(ProviderError::OUT_OF_RANGE)?;
        }
    }
    let next = if body["has_more"].as_bool() == Some(true) {
        body["next_page"]
            .as_str()
            .map(str::trim)
            .filter(|page| !page.is_empty())
            .map(str::to_owned)
    } else {
        None
    };
    Ok((sum, next))
}

pub(crate) async fn fetch_spend_minor(
    provider: UsageProvider,
    http: &Http,
    key: &Secret,
    currency: &str,
    starting_at: i64,
    ending_at: i64,
) -> Result<f64, ProviderError> {
    if ending_at <= starting_at {
        return Ok(0.0);
    }
    let mut total_minor = 0.0_f64;
    let mut page: Option<String> = None;
    let mut seen_pages = BTreeSet::new();
    for _ in 0..MAX_PAGES {
        let (url, auth, headers): (String, Auth<'_>, &[(&str, &str)]) = match provider {
            UsageProvider::AnthropicPlatform => {
                let mut query = Serializer::new(String::new());
                query.append_pair("starting_at", &Timestamp(starting_at).rfc3339());
                query.append_pair("ending_at", &Timestamp(ending_at).rfc3339());
                query.append_pair("bucket_width", "1d");
                if let Some(cursor) = page.as_deref() {
                    query.append_pair("page", cursor);
                }
                (
                    format!("{ANTHROPIC_COST_REPORT_URL}?{}", query.finish()),
                    Auth::Header {
                        name: "x-api-key",
                        value: key.expose(),
                    },
                    &[("anthropic-version", "2023-06-01")],
                )
            }
            UsageProvider::OpenAiPlatform => {
                let mut query = Serializer::new(String::new());
                query.append_pair("start_time", &starting_at.to_string());
                query.append_pair("end_time", &ending_at.to_string());
                query.append_pair("bucket_width", "1d");
                if let Some(cursor) = page.as_deref() {
                    query.append_pair("page", cursor);
                }
                (
                    format!("{OPENAI_COSTS_URL}?{}", query.finish()),
                    Auth::Bearer(key.expose()),
                    &[],
                )
            }
            _ => {
                return Err(ProviderError::Unsupported(
                    "Admin API spend refresh is only supported for Anthropic API and OpenAI API",
                ));
            }
        };
        let body = http.get(&url, auth, headers).await?;
        let (page_minor, next_page) = match provider {
            UsageProvider::AnthropicPlatform => parse_anthropic_page(&body, currency)?,
            UsageProvider::OpenAiPlatform => parse_openai_page(&body, currency)?,
            _ => {
                return Err(ProviderError::Unsupported(
                    "Admin API spend refresh is only supported for Anthropic API and OpenAI API",
                ));
            }
        };
        total_minor = credits::checked_add_finite(total_minor, page_minor)
            .ok_or(ProviderError::OUT_OF_RANGE)?;
        let Some(cursor) = next_page else {
            return Ok(total_minor);
        };
        if !seen_pages.insert(cursor.clone()) {
            return Err(ProviderError::Decode(
                "cost report pagination cursor repeated",
            ));
        }
        page = Some(cursor);
    }
    Err(ProviderError::Decode(
        "cost report pagination exceeded page limit",
    ))
}

pub(crate) fn apply_spend_delta(snapshot: &Value, spend_minor: f64, now: i64) -> Option<Value> {
    if !spend_minor.is_finite() || spend_minor < 0.0 {
        return None;
    }
    let mut updated = snapshot.clone();
    let resource = updated.pointer_mut("/resources/platformCredits")?;
    let baseline = resource["baseline_available_minor"]
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)?;
    let remaining_total = (baseline - spend_minor).max(0.0);
    resource["available"] = json!(remaining_total);
    if let Some(baseline_parts) = resource
        .get("baseline_credit_parts")
        .and_then(Value::as_array)
        .cloned()
    {
        let mut active: Vec<(i64, f64)> = baseline_parts
            .iter()
            .filter_map(|part| {
                let at = part["expires_at"].as_i64()?;
                let avail = part["available"]
                    .as_f64()
                    .filter(|value| value.is_finite() && *value > 0.0)?;
                (at > now).then_some((at, avail))
            })
            .collect();
        active.sort_by_key(|(at, _)| *at);
        let mut to_drain = spend_minor;
        let mut remaining_parts = Vec::new();
        for (at, avail) in active {
            if remaining_total <= 0.0 {
                break;
            }
            if to_drain >= avail {
                to_drain -= avail;
            } else {
                let left = avail - to_drain;
                to_drain = 0.0;
                if left > 0.0 {
                    remaining_parts.push(json!({"expires_at": at, "available": left}));
                }
            }
        }
        let next_expiry = remaining_parts
            .first()
            .and_then(|part| part["expires_at"].as_i64());
        resource["credit_parts"] = Value::Array(remaining_parts);
        resource["expires_at"] = match next_expiry {
            Some(at) => json!(at),
            None => Value::Null,
        };
        if let Some(obj) = resource.as_object_mut() {
            match next_expiry {
                Some(at) => {
                    obj.insert("next_expires_at".to_owned(), json!(at));
                }
                None => {
                    obj.remove("next_expires_at");
                }
            }
        }
    } else if remaining_total <= 0.0 {
        resource["expires_at"] = Value::Null;
        if let Some(obj) = resource.as_object_mut() {
            obj.remove("next_expires_at");
        }
    }
    resource["credit_source"] = json!("profile + admin API");
    resource["admin_synced_at"] = json!(now);
    Some(updated)
}
