// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage_provider_core::{Http, ProviderError};
use jackin_usage_provider_minimax::{Region, ResetCard, fetch_reset_cards};
use serde_json::{Map, Value, json};

const SECONDARY_TTL_SECONDS: i64 = 3600;

pub(crate) async fn read(
    http: &Http,
    region: Region,
    key: &str,
    oauth: bool,
    now: Timestamp,
    previous: Option<&Value>,
    manual: bool,
) -> Result<Value, ProviderError> {
    if !oauth && key.starts_with("sk-api-") {
        return balance(http, region, key).await;
    }
    let mut out = plan(http, region, key, oauth).await?;
    if !oauth {
        return Ok(out);
    }
    let previous = previous.unwrap_or(&Value::Null);
    let due = manual
        || previous["secondaryReadAt"]
            .as_i64()
            .is_none_or(|at| now.0.saturating_sub(at) >= SECONDARY_TTL_SECONDS);
    if due {
        match fetch_reset_cards(http, region, key, now.0).await {
            Ok(cards) => {
                out["resets"] = json!(rows(&cards, region));
                out["secondaryReadAt"] = json!(now.0);
            }
            Err(error) if keeps_previous(&error) => {
                for field in ["resets", "secondaryReadAt"] {
                    if let Some(value) = previous.get(field) {
                        out[field] = value.clone();
                    }
                }
            }
            Err(_) => {
                if let Some(resets) = previous.get("resets") {
                    out["resets"] = resets.clone();
                }
                out["secondaryReadAt"] = json!(now.0);
            }
        }
    } else {
        for field in ["secondaryReadAt", "resets"] {
            if let Some(value) = previous.get(field) {
                out[field] = value.clone();
            }
        }
    }
    if let Some(rows) = out.get_mut("resets").and_then(Value::as_array_mut) {
        rows.retain(|row| row["expiresAt"].as_i64().is_some_and(|at| at > now.0));
    }
    if let Some(rows) = out["resets"].as_array()
        && !rows.is_empty()
    {
        out["resources"]["rateLimitResets"] =
            json!({"kind":"balance","unit":"resets","available":rows.len()});
    }
    Ok(out)
}

fn keeps_previous(error: &ProviderError) -> bool {
    match error {
        ProviderError::Network(_) | ProviderError::RateLimited { .. } => true,
        ProviderError::Status(status) => (500..600).contains(status),
        _ => false,
    }
}

pub(crate) fn rows(cards: &[ResetCard], region: Region) -> Vec<Value> {
    let name = match region {
        Region::China => "cn",
        Region::Global => "global",
    };
    cards
        .iter()
        .map(|card| {
            json!({"id": card.id, "kind": "full", "region": name, "remaining": 1, "usable": true,
                "expiresAt": card.expires_at, "sourceType": card.source_type,
                "outBizNo": card.out_biz_no})
        })
        .collect()
}

async fn balance(http: &Http, region: Region, key: &str) -> Result<Value, ProviderError> {
    let balance = jackin_usage_provider_minimax::fetch_balance(http, region, key).await?;
    let mut resources = Map::new();
    for (label, amount, exponent) in balance.amounts {
        let id = if label == "Available" {
            "totalAvailable".to_owned()
        } else {
            label.to_lowercase().replace(' ', "_")
        };
        resources.insert(
            format!("balance/{id}"),
            json!({"label":label,"kind":"balance","unit":"monetary units","exponent":exponent,"available":amount}),
        );
    }
    Ok(
        json!({"resources":resources,"label":"MiniMax Balance","authMethod":"key","region":match region {Region::China=>"cn",Region::Global=>"global"},"balanceAlertsEnabled":balance.alerts}),
    )
}

async fn plan(http: &Http, region: Region, key: &str, oauth: bool) -> Result<Value, ProviderError> {
    let models = if oauth {
        jackin_usage_provider_minimax::fetch_oauth_plan(http, region, key).await?
    } else {
        jackin_usage_provider_minimax::fetch_plan(http, region, key).await?
    };
    let mut resources = Map::new();
    for model in models {
        for (id, window, boost) in [
            ("interval", model.interval, None),
            ("weekly", model.weekly, model.weekly_boost_permille),
        ] {
            if window.status.is_none()
                && window.total.is_none()
                && window.remaining_percent.is_none()
                && window.starts_at_ms.is_none()
                && window.ends_at_ms.is_none()
                && window.remaining_ms.is_none()
            {
                continue;
            }
            let state = match (model.excluded_from_plan, window.status) {
                (true, _) => "not_in_plan",
                (_, Some(2)) => "exhausted",
                (_, Some(3)) => "unlimited",
                (_, Some(1)) => "limited",
                _ => "unreported",
            };
            let reported_percent = window
                .remaining_percent
                .or_else(|| (window.status == Some(2)).then_some(0.0));
            let effective_percent =
                reported_percent.map(|p| p * boost.unwrap_or(1000) as f64 / 1000.0);
            let quota = json!({"kind":"consumption","model":model.model_name,"window":id,"unit":"count","status":state,
               "limit":window.total,"remaining":window.remaining_count,"remaining_percent":effective_percent,"base_remaining_percent":reported_percent,
               "boost_permille":boost,"used":window.total.zip(window.remaining_count).map(|(n,r)| n-r),
               "starts_at":window.starts_at_ms.map(|t|t/1000),"resets_at":window.ends_at_ms.map(|t|t/1000),
               "remaining_ms":window.remaining_ms});
            resources.insert(format!("{}/{id}", model.model_name), quota);
        }
    }
    Ok(
        json!({"resources":resources,"authMethod":"key","region":match region {Region::China=>"cn",Region::Global=>"global"}}),
    )
}
