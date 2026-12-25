// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_provider_core::{ProviderError, parse_iso_epoch};
use serde::Deserialize;
use serde_json::{Map, Value, json};

const SESSION: i64 = 5 * 60 * 60;
const WEEK: i64 = 7 * 24 * 60 * 60;
const WINDOWS: [(&str, &str, i64); 4] = [
    ("gemini-5h", "Session", SESSION),
    ("gemini-weekly", "Weekly", WEEK),
    ("3p-5h", "Claude Session", SESSION),
    ("3p-weekly", "Claude Weekly", WEEK),
];
const ARGON_GROUP: &str = "Gemini 4 Argon";
const ARGON_ID: &str = "gemini-argon-wtu-weekly";
const ARGON_LABEL: &str = "Argon Weekly";
const PAID: [(&str, &str); 3] = [
    ("g1-pro-tier", "Google AI Pro"),
    ("g1-ultra-tier", "Google AI Ultra"),
    ("g1-ultra-lite-tier", "Google AI Ultra Lite"),
];

#[derive(Deserialize)]
struct LoadEnvelope {
    #[serde(rename = "cloudaicompanionProject")]
    project: Option<String>,
    #[serde(rename = "currentTier")]
    current_tier: Option<Tier>,
    #[serde(rename = "paidTier")]
    paid_tier: Option<Tier>,
}

#[derive(Deserialize)]
struct Tier {
    id: Option<String>,
    name: Option<String>,
}

fn load_envelope(body: &Value) -> Option<LoadEnvelope> {
    serde_json::from_value(body.clone()).ok()
}

pub(crate) fn plan_name(body: &Value) -> Option<String> {
    let envelope = load_envelope(body)?;
    if let Some(id) = envelope
        .paid_tier
        .as_ref()
        .and_then(|tier| tier.id.as_deref())
        && let Some((_, name)) = PAID.iter().find(|(key, _)| *key == id)
    {
        return Some((*name).to_owned());
    }
    envelope
        .paid_tier
        .and_then(|tier| tier.name)
        .or_else(|| envelope.current_tier.and_then(|tier| tier.name))
        .and_then(|name| format_plan(&name))
}

pub(crate) fn project_id(body: &Value) -> Option<String> {
    load_envelope(body)?
        .project
        .filter(|value| !value.is_empty())
}

pub(crate) fn is_complete(body: &Value) -> bool {
    let Some(groups) = groups(body) else {
        return false;
    };
    let present: Vec<&str> = shared_buckets(&groups)
        .filter(|bucket| finite_fraction(bucket).is_some())
        .filter_map(bucket_id)
        .collect();
    WINDOWS
        .iter()
        .all(|(id, _, _)| present.iter().any(|found| found == id))
}

pub(crate) fn merge(bodies: &[Value]) -> Result<Map<String, Value>, ProviderError> {
    let lists: Vec<Vec<&Value>> = bodies.iter().filter_map(groups).collect();
    if lists.is_empty() {
        return Err(ProviderError::Decode(
            "Antigravity quota summary has no groups",
        ));
    }
    let mut pooled: Vec<(&str, f64, Option<i64>)> = Vec::new();
    for list in &lists {
        for bucket in shared_buckets(list) {
            let Some(id) = bucket_id(bucket).filter(|id| window_id(id).is_some()) else {
                continue;
            };
            if pooled.iter().any(|(found, _, _)| *found == id) {
                continue;
            }
            let Some(fraction) = finite_fraction(bucket) else {
                continue;
            };
            pooled.push((id, fraction, reset_of(bucket)));
        }
    }
    let argon = lists.iter().find_map(|list| argon_window(list));
    let mut resources = Map::new();
    for (id, label, period) in WINDOWS.iter().take(2) {
        insert_window(&mut resources, &pooled, id, label, *period);
    }
    if let Some(window) = argon {
        resources.insert(ARGON_ID.to_owned(), window);
    }
    for (id, label, period) in WINDOWS.iter().skip(2) {
        insert_window(&mut resources, &pooled, id, label, *period);
    }
    Ok(resources)
}

pub(crate) fn holds_banked_resets(bodies: &[Value]) -> bool {
    bodies
        .iter()
        .flat_map(|body| [body, &body["response"]])
        .flat_map(|summary| [&summary["bankedResets"], &summary["banked_resets"]])
        .any(|banked| banked.as_array().is_some_and(|banked| !banked.is_empty()))
}

fn insert_window(
    resources: &mut Map<String, Value>,
    pooled: &[(&str, f64, Option<i64>)],
    id: &str,
    label: &str,
    period: i64,
) {
    if let Some((_, fraction, reset)) = pooled.iter().find(|(found, _, _)| *found == id) {
        resources.insert(id.to_owned(), window(label, period, *fraction, *reset));
    }
}

fn argon_window(groups: &[&Value]) -> Option<Value> {
    let argon: Vec<_> = groups
        .iter()
        .copied()
        .filter(|group| text(group.get("displayName")) == Some(ARGON_GROUP))
        .collect();
    if argon.is_empty() {
        return None;
    }
    let buckets: Vec<&Value> = argon.iter().flat_map(|group| buckets(group)).collect();
    let weekly: Vec<&Value> = buckets
        .iter()
        .copied()
        .filter(|bucket| text(bucket.get("window")) == Some("weekly"))
        .collect();
    if weekly.len() != 1 {
        return None;
    }
    let bucket = weekly[0];
    bucket_id(bucket).filter(|id| !id.is_empty() && window_id(id).is_none())?;
    if matches!(
        disabled(bucket),
        DisabledFlag::Disabled | DisabledFlag::Invalid
    ) {
        return None;
    }
    let fraction = finite_fraction(bucket)?;
    Some(window(ARGON_LABEL, WEEK, fraction, reset_of(bucket)))
}

fn window(label: &str, period: i64, fraction: f64, reset: Option<i64>) -> Value {
    let mut resource = json!({
        "label": label,
        "kind": "quota",
        "unit": "percent",
        "remaining_fraction": fraction.clamp(0.0, 1.0),
        "window_seconds": period,
    });
    if let Some(reset) = reset {
        resource["resets_at"] = reset.into();
    }
    resource
}

fn groups(body: &Value) -> Option<Vec<&Value>> {
    let response_groups = match body.get("response") {
        None | Some(Value::Null) => None,
        Some(Value::Object(response)) => match response.get("groups") {
            None | Some(Value::Null) => None,
            Some(Value::Array(groups)) => Some(groups),
            Some(_) => return None,
        },
        Some(_) => return None,
    };
    let groups = match response_groups {
        Some(groups) => groups,
        None => match body.get("groups") {
            None | Some(Value::Null) => return None,
            Some(Value::Array(groups)) => groups,
            Some(_) => return None,
        },
    };
    let mut checked = Vec::with_capacity(groups.len());
    for group in groups {
        if !group.is_object() {
            return None;
        }
        match group.get("buckets") {
            None | Some(Value::Null | Value::Array(_)) => {}
            Some(_) => return None,
        }
        checked.push(group);
    }
    Some(checked)
}

fn shared_buckets<'a>(groups: &'a [&'a Value]) -> impl Iterator<Item = &'a Value> {
    groups
        .iter()
        .filter_map(|group| (text(group.get("displayName")) != Some(ARGON_GROUP)).then_some(*group))
        .flat_map(buckets)
}

fn buckets(group: &Value) -> impl Iterator<Item = &Value> {
    group
        .get("buckets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn bucket_id(bucket: &Value) -> Option<&str> {
    text(bucket.get("bucketId"))
}

fn window_id(id: &str) -> Option<&'static str> {
    WINDOWS
        .iter()
        .find(|(key, _, _)| *key == id)
        .map(|(key, _, _)| *key)
}

fn finite_fraction(bucket: &Value) -> Option<f64> {
    bucket
        .get("remainingFraction")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

fn reset_of(bucket: &Value) -> Option<i64> {
    text(bucket.get("resetTime")).and_then(parse_iso_epoch)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DisabledFlag {
    Unset,
    Enabled,
    Disabled,
    Invalid,
}

fn disabled(bucket: &Value) -> DisabledFlag {
    match bucket.get("disabled") {
        None | Some(Value::Null) => DisabledFlag::Unset,
        Some(Value::Bool(true)) => DisabledFlag::Disabled,
        Some(Value::Bool(false)) => DisabledFlag::Enabled,
        Some(_) => DisabledFlag::Invalid,
    }
}

fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

fn format_plan(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for (needle, label) in [
        ("ultra lite", "Google AI Ultra Lite"),
        ("ultra", "Google AI Ultra"),
        ("pro", "Google AI Pro"),
    ] {
        if lower.contains(needle) {
            return Some(label.to_owned());
        }
    }
    Some(title_case(trimmed))
}

fn title_case(text: &str) -> String {
    text.split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    let mut out = String::new();
                    out.extend(first.to_uppercase());
                    out.push_str(chars.as_str());
                    out
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
