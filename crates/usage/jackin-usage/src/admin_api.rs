// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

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

const DAY_SECS: i64 = 86_400;
pub(crate) const ADMIN_CREDIT_SOURCE: &str = "profile + admin API estimate";

pub(crate) struct DailySpend {
    starting_at: i64,
    minor: f64,
}

type SpendPage = (Vec<DailySpend>, Option<String>);

fn next_page(body: &Value) -> Result<Option<String>, ProviderError> {
    if body["has_more"].as_bool() != Some(true) {
        return Ok(None);
    }
    body["next_page"]
        .as_str()
        .map(str::trim)
        .filter(|page| !page.is_empty())
        .map(|page| Some(page.to_owned()))
        .ok_or(ProviderError::Decode(
            "cost report has more pages but no cursor",
        ))
}

fn parse_anthropic_page(body: &Value, expected_currency: &str) -> Result<SpendPage, ProviderError> {
    let buckets = body["data"].as_array().ok_or(ProviderError::Decode(
        "Anthropic cost report has no data array",
    ))?;
    let mut days = Vec::new();
    for bucket in buckets {
        let results = bucket["results"].as_array().ok_or(ProviderError::Decode(
            "Anthropic cost report bucket has no results",
        ))?;
        if results.is_empty() {
            continue;
        }
        let starting_at = bucket["starting_at"]
            .as_str()
            .and_then(|at| {
                time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok()
            })
            .ok_or(ProviderError::Decode(
                "Anthropic cost report bucket has no valid start",
            ))?
            .unix_timestamp();
        let mut sum = 0.0_f64;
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
        days.push(DailySpend {
            starting_at,
            minor: sum,
        });
    }
    Ok((days, next_page(body)?))
}

fn parse_openai_page(body: &Value, expected_currency: &str) -> Result<SpendPage, ProviderError> {
    let buckets = body["data"].as_array().ok_or(ProviderError::Decode(
        "OpenAI costs response has no data array",
    ))?;
    let scale = credits::minor_scale(expected_currency);
    let mut days = Vec::new();
    for bucket in buckets {
        let results = bucket["results"]
            .as_array()
            .ok_or(ProviderError::Decode("OpenAI costs bucket has no results"))?;
        if results.is_empty() {
            continue;
        }
        let starting_at = bucket["start_time"].as_i64().ok_or(ProviderError::Decode(
            "OpenAI costs bucket has no valid start",
        ))?;
        let mut sum = 0.0_f64;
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
        days.push(DailySpend {
            starting_at,
            minor: sum,
        });
    }
    Ok((days, next_page(body)?))
}

pub(crate) async fn fetch_daily_spend(
    provider: UsageProvider,
    http: &Http,
    key: &Secret,
    currency: &str,
    captured_at: i64,
    now: i64,
) -> Result<Vec<DailySpend>, ProviderError> {
    let starting_at = captured_at - captured_at.rem_euclid(DAY_SECS);
    let ending_at = now - now.rem_euclid(DAY_SECS) + DAY_SECS;
    if ending_at <= starting_at {
        return Ok(Vec::new());
    }
    let mut days = Vec::new();
    let mut page: Option<String> = None;
    let mut seen_pages = BTreeSet::new();
    for _ in 0..MAX_PAGES {
        let (url, auth, headers): (String, Auth<'_>, &[(&str, &str)]) = match provider {
            UsageProvider::AnthropicPlatform => {
                let mut query = Serializer::new(String::new());
                query.append_pair("starting_at", &Timestamp(starting_at).rfc3339());
                query.append_pair("ending_at", &Timestamp(ending_at).rfc3339());
                query.append_pair("bucket_width", "1d");
                query.append_pair("limit", "31");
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
                query.append_pair("limit", "31");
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
        let (page_days, cursor) = match provider {
            UsageProvider::AnthropicPlatform => parse_anthropic_page(&body, currency)?,
            UsageProvider::OpenAiPlatform => parse_openai_page(&body, currency)?,
            _ => {
                return Err(ProviderError::Unsupported(
                    "Admin API spend refresh is only supported for Anthropic API and OpenAI API",
                ));
            }
        };
        days.extend(page_days);
        let Some(cursor) = cursor else {
            days.sort_by_key(|day: &DailySpend| day.starting_at);
            return Ok(days);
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

fn capture_day_bounds(captured_at: i64) -> (i64, i64) {
    let start = captured_at - captured_at.rem_euclid(DAY_SECS);
    (start, start + DAY_SECS)
}

fn on_capture_day(starting_at: i64, captured_at: i64) -> bool {
    let (start, end) = capture_day_bounds(captured_at);
    starting_at >= start && starting_at < end
}

pub(crate) fn capture_day_spend(days: &[DailySpend], captured_at: i64) -> Option<f64> {
    let mut total = 0.0_f64;
    for day in days {
        if on_capture_day(day.starting_at, captured_at) {
            total = credits::checked_add_finite(total, day.minor)?;
        }
    }
    Some(total)
}

pub(crate) fn record_baseline_spend(
    snapshot: &Value,
    days: &[DailySpend],
    captured_at: i64,
) -> Option<Value> {
    let mut updated = snapshot.clone();
    let resource = updated.pointer_mut("/resources/platformCredits")?;
    let total = capture_day_spend(days, captured_at)?;
    resource["baseline_spend_minor"] = json!(total);
    Some(updated)
}

pub(crate) fn apply_spend_delta(snapshot: &Value, days: &[DailySpend], now: i64) -> Option<Value> {
    let mut updated = snapshot.clone();
    let resource = updated.pointer_mut("/resources/platformCredits")?;
    let baseline = resource["baseline_available_minor"]
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)?;
    let captured_at = resource["captured_at"]
        .as_i64()
        .or_else(|| snapshot["captured_at"].as_i64())?;
    let baseline_spend = resource["baseline_spend_minor"]
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(0.0);
    let mut parts: Vec<(i64, f64)> = resource["baseline_credit_parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| {
            let at = part["expires_at"].as_i64()?;
            let avail = part["available"]
                .as_f64()
                .filter(|value| value.is_finite() && *value > 0.0)?;
            Some((at, avail))
        })
        .collect();
    parts.sort_by_key(|(at, _)| *at);
    let mut spend = 0.0_f64;
    for day in days {
        let day_spend = if on_capture_day(day.starting_at, captured_at) {
            (day.minor - baseline_spend).max(0.0)
        } else {
            day.minor
        };
        spend = credits::checked_add_finite(spend, day_spend)?;
        let mut to_drain = day_spend;
        for (at, left) in &mut parts {
            if *at > day.starting_at {
                let drained = left.min(to_drain);
                *left -= drained;
                to_drain -= drained;
            }
        }
    }
    let (expired, active): (Vec<_>, Vec<_>) = parts
        .into_iter()
        .filter(|(_, left)| *left > 0.0)
        .partition(|(at, _)| *at <= now);
    let unused_expired: f64 = expired.iter().map(|(_, left)| left).sum();
    let remaining_total = (baseline - spend - unused_expired).max(0.0);
    resource["available"] = json!(remaining_total);
    let listed = |parts: &[(i64, f64)]| -> Value {
        parts
            .iter()
            .map(|(at, left)| json!({"expires_at": at, "available": left}))
            .collect()
    };
    if resource["baseline_credit_parts"].is_array() {
        let baseline_expiries: BTreeSet<i64> = resource["baseline_credit_parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["expires_at"].as_i64())
            .collect();
        let mut history: BTreeMap<i64, f64> = resource["expired_parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| Some((part["expires_at"].as_i64()?, part["available"].as_f64()?)))
            .filter(|(at, _)| !baseline_expiries.contains(at))
            .collect();
        history.extend(expired);
        if history.is_empty() {
            resource.as_object_mut()?.remove("expired_parts");
        } else {
            resource["expired_parts"] = listed(&history.into_iter().collect::<Vec<_>>());
        }
    } else if !expired.is_empty() {
        let mut history: BTreeMap<i64, f64> = resource["expired_parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| Some((part["expires_at"].as_i64()?, part["available"].as_f64()?)))
            .collect();
        history.extend(expired);
        resource["expired_parts"] = listed(&history.into_iter().collect::<Vec<_>>());
    }
    if resource["baseline_credit_parts"].is_array() {
        let active = if remaining_total > 0.0 {
            active
        } else {
            Vec::new()
        };
        let next_expiry = active.first().map(|(at, _)| *at);
        resource["credit_parts"] = listed(&active);
        resource["expires_at"] = json!(next_expiry);
        let fields = resource.as_object_mut()?;
        match next_expiry {
            Some(at) => fields.insert("next_expires_at".to_owned(), json!(at)),
            None => fields.remove("next_expires_at"),
        };
    } else if remaining_total <= 0.0 {
        resource["expires_at"] = Value::Null;
        resource.as_object_mut()?.remove("next_expires_at");
    }
    resource["credit_source"] = json!(ADMIN_CREDIT_SOURCE);
    resource["admin_synced_at"] = json!(now);
    Some(updated)
}
