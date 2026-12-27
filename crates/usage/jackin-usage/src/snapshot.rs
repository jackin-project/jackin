// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::plain;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::accounts::{FailureKind, UsageProvider};

#[derive(Debug, Error)]
#[error("{}", plain(.message))]
pub struct SnapshotImportError {
    pub kind: FailureKind,
    pub message: String,
}

impl SnapshotImportError {
    fn parse(message: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Parse,
            message: message.into(),
        }
    }

    fn auth(message: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Authentication,
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
struct CapturePayload {
    source: String,
    identity: Option<String>,
    captured_at: i64,
    balance: Option<CaptureBalance>,
    offer: Option<CaptureOffer>,
    #[serde(default)]
    trial_active: bool,
    #[serde(default)]
    grants_verified: Option<bool>,
    #[serde(default)]
    offer_probe: Option<String>,
}

#[derive(Deserialize)]
struct CaptureBalance {
    available_minor: f64,
    currency: String,
    expires_at: Option<i64>,
    label: Option<String>,
    credit_parts: Option<Vec<CaptureCreditPart>>,
}

#[derive(Deserialize, Serialize)]
struct CaptureCreditPart {
    available: f64,
    expires_at: i64,
}

#[derive(Deserialize)]
struct CaptureOffer {
    kind: String,
    state: String,
    value: Option<f64>,
    unit: Option<String>,
    expires_at: Option<i64>,
    detail: Option<String>,
}

fn currency_exponent(currency: &str) -> Option<u32> {
    let code = currency.trim().to_ascii_uppercase();
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    Some(match code.as_str() {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" | "BIF" | "DJF" | "GNF" | "KMF" | "PYG"
        | "RWF" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    })
}

pub const MAX_FUTURE_SKEW_SECS: i64 = 300;

fn insert_balance(
    resources: &mut serde_json::Map<String, Value>,
    provider: UsageProvider,
    claude_org: Option<uuid::Uuid>,
    primary_org: Option<uuid::Uuid>,
    captured_at: i64,
    balance: &CaptureBalance,
) -> Result<(), SnapshotImportError> {
    if !balance.available_minor.is_finite() || balance.available_minor < 0.0 {
        return Err(SnapshotImportError::parse(
            "capture payload balance is invalid",
        ));
    }
    let Some(exponent) = currency_exponent(&balance.currency) else {
        return Err(SnapshotImportError::parse(
            "capture payload balance currency is invalid",
        ));
    };
    let currency = balance.currency.trim().to_ascii_uppercase();
    let label = balance.label.as_deref().filter(|l| !l.trim().is_empty());
    if let Some(org) = claude_org {
        let is_primary = primary_org == Some(org);
        let default_label = if is_primary {
            "Prepaid credits".to_owned()
        } else {
            format!("Prepaid · {}", &org.to_string()[..8])
        };
        let mut resource = json!({
            "kind": "balance",
            "unit": currency.to_ascii_lowercase(),
            "available": balance.available_minor,
            "exponent": exponent,
            "label": label.unwrap_or(&default_label),
            "captured_at": captured_at,
        });
        if let Some(at) = balance.expires_at {
            resource["expires_at"] = json!(at);
        }
        if is_primary {
            resources.insert("prepaidCredits".to_owned(), resource);
        } else {
            resources.insert(format!("prepaidCredits/{org}"), resource);
        }
    } else {
        let (key, default_label) = match provider {
            UsageProvider::OpenAiPlatform => ("platformCredits", "API credit balance"),
            _ => ("cloudCredits", "Cloud credit balance"),
        };
        let mut resource = json!({
            "kind": "balance",
            "unit": currency.to_ascii_lowercase(),
            "currency": currency,
            "available": balance.available_minor,
            "exponent": exponent,
            "label": label.unwrap_or(default_label),
        });
        resource["expires_at"] = match balance.expires_at {
            Some(at) => json!(at),
            None => Value::Null,
        };
        if provider == UsageProvider::OpenAiPlatform
            && let Some(parts) = &balance.credit_parts
        {
            let valid = parts.iter().all(|part| {
                part.expires_at > captured_at && part.available.is_finite() && part.available > 0.0
            }) && parts.iter().map(|part| part.available).sum::<f64>()
                <= balance.available_minor;
            let parts = if valid { parts.as_slice() } else { &[] };
            if let Some(at) = parts.iter().map(|part| part.expires_at).min() {
                resource["expires_at"] = json!(at);
            } else if balance.expires_at.is_some() {
                resource["amount_at_risk_verified"] = json!(false);
            }
            resource["credit_parts"] = json!(parts);
        }
        resources.insert(key.to_owned(), resource);
    }
    Ok(())
}

pub fn build_snapshot(
    provider: UsageProvider,
    expected_identity: &str,
    payload: &[u8],
    now: i64,
    last_fetched_at: Option<i64>,
    primary_org: Option<uuid::Uuid>,
) -> Result<(i64, Value), SnapshotImportError> {
    let parsed: CapturePayload = serde_json::from_slice(payload)
        .map_err(|_| SnapshotImportError::parse("capture payload is not valid JSON"))?;
    if parsed.source != "browser-snapshot" {
        return Err(SnapshotImportError::parse(
            "capture payload source is not browser-snapshot",
        ));
    }
    if parsed.captured_at <= 0 {
        return Err(SnapshotImportError::parse(
            "capture payload has no valid captured_at",
        ));
    }
    if parsed.captured_at > now.saturating_add(MAX_FUTURE_SKEW_SECS) {
        return Err(SnapshotImportError::parse(
            "capture payload captured_at is in the future; check the capture clock and re-run jackin usage capture",
        ));
    }
    if last_fetched_at.is_some_and(|fetched_at| parsed.captured_at < fetched_at) {
        return Err(SnapshotImportError::parse(
            "capture payload captured_at is not newer than the existing snapshot; re-run jackin usage capture with a fresh capture",
        ));
    }
    let identity = parsed
        .identity
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            SnapshotImportError::auth(
                "capture payload has no account identity; re-run jackin usage capture for the right account",
            )
        })?;
    let claude_org = if provider == UsageProvider::Claude {
        Some(uuid::Uuid::parse_str(identity).map_err(|_| {
            SnapshotImportError::auth(
                "capture payload identity is not a prepaid organization UUID; re-run jackin usage capture for the right organization",
            )
        })?)
    } else {
        if identity != expected_identity {
            return Err(SnapshotImportError::auth(
                "captured account does not match this account; re-run jackin usage capture for the right account",
            ));
        }
        None
    };
    let mut resources = serde_json::Map::new();
    if let Some(balance) = &parsed.balance {
        insert_balance(
            &mut resources,
            provider,
            claude_org,
            primary_org,
            parsed.captured_at,
            balance,
        )?;
    }
    if let Some(offer) = &parsed.offer {
        if !matches!(offer.state.as_str(), "eligible" | "claimed" | "enrolled") {
            return Err(SnapshotImportError::parse(
                "capture payload offer state is invalid",
            ));
        }
        let entry = match (provider, offer.kind.as_str()) {
            (UsageProvider::OpenAiPlatform, "data-sharing") => {
                Some(("dataSharing", "Data-sharing free tokens"))
            }
            (UsageProvider::GoogleCloudBilling, "free-trial-upgrade") if parsed.trial_active => {
                Some(("freeTrial", "Free trial upgrade"))
            }
            (UsageProvider::GoogleCloudBilling, "free-trial-upgrade") => None,
            _ => {
                return Err(SnapshotImportError::parse(
                    "capture payload offer kind is not supported for this provider",
                ));
            }
        };
        if let Some((key, label)) = entry {
            let mut resource = json!({
                "kind": "offer",
                "state": offer.state,
                "label": label,
            });
            if let Some(value) = offer.value {
                resource["value"] = json!(value);
            }
            if let Some(unit) = &offer.unit {
                resource["unit"] = json!(unit);
            }
            if let Some(at) = offer.expires_at {
                resource["expires_at"] = json!(at);
            }
            if let Some(detail) = &offer.detail {
                resource["detail"] = json!(detail);
            }
            resources.insert(key.to_owned(), resource);
        }
    }
    Ok((
        parsed.captured_at,
        json!({
            "captured_at": parsed.captured_at,
            "source": "browser-snapshot",
            "identity": identity,
            "grants_verified": parsed.grants_verified.unwrap_or(false),
            "offer_probe": parsed.offer_probe.as_deref().unwrap_or("inconclusive"),
            "resources": Value::Object(resources),
        }),
    ))
}

pub fn merge_browser_snapshot(
    existing: Option<&Value>,
    incoming: &Value,
    _now: i64,
    grants_verified: bool,
    offer_inconclusive: bool,
) -> Value {
    let mut merged = incoming.clone();
    let Some(existing) = existing else {
        return merged;
    };
    let identity_matches = incoming["identity"]
        .as_str()
        .is_some_and(|incoming_identity| {
            existing["identity"]
                .as_str()
                .is_some_and(|existing_identity| existing_identity == incoming_identity)
        });
    if !identity_matches {
        return merged;
    }
    let Some(incoming_resources) = merged["resources"].as_object_mut() else {
        return merged;
    };
    if offer_inconclusive {
        for key in ["dataSharing", "freeTrial"] {
            if let Some(resource) = existing["resources"].get(key) {
                incoming_resources.insert(key.to_owned(), resource.clone());
            }
        }
    }
    if !grants_verified {
        for key in ["platformCredits", "cloudCredits"] {
            let Some(incoming_balance) = incoming_resources.get_mut(key) else {
                continue;
            };
            let Some(existing_balance) = existing["resources"].get(key) else {
                continue;
            };
            if incoming_balance["credit_parts"]
                .as_array()
                .is_some_and(|parts| !parts.is_empty())
                || incoming_balance["unit"] != existing_balance["unit"]
                || incoming_balance["available"]
                    .as_f64()
                    .zip(existing_balance["available"].as_f64())
                    .is_none_or(|(new, old)| {
                        new > old && !existing_balance["credit_parts"].is_array()
                    })
            {
                continue;
            }
            retain_deadlines(existing_balance, incoming_balance);
            if incoming_balance["credit_parts"].is_array() {
                incoming_balance["credit_parts_observed_at"] =
                    existing_balance["credit_parts_observed_at"]
                        .as_i64()
                        .or_else(|| existing_balance["captured_at"].as_i64())
                        .or_else(|| existing["captured_at"].as_i64())
                        .map_or(Value::Null, |at| json!(at));
            }
        }
    }
    merged
}

pub(crate) fn retain_deadlines(previous: &Value, incoming: &mut Value) {
    let mut parts = previous["credit_parts"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let deadlines = [
        previous["expires_at"].as_i64(),
        incoming["expires_at"].as_i64(),
    ];
    if parts.is_empty() && (deadlines[0].is_none() || deadlines[0] == deadlines[1]) {
        return;
    }
    for at in deadlines.into_iter().flatten() {
        if !parts
            .iter()
            .any(|part| part["expires_at"].as_i64() == Some(at))
        {
            parts.push(json!({"available": incoming["available"], "expires_at": at}));
        }
    }
    if let Some(first) = parts
        .iter()
        .filter_map(|part| part["expires_at"].as_i64())
        .min()
    {
        incoming["expires_at"] = json!(first);
        incoming["amount_at_risk_verified"] = json!(false);
        if parts.len() > 1 || previous["credit_parts"].is_array() {
            incoming["credit_parts"] = Value::Array(parts);
        }
    }
}
