// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_usage_provider_boundless::{
    FALLBACK_WINDOW_ID, FALLBACK_WINDOW_LABEL, MAX_QUOTA_WINDOWS, Region, read,
};
use jackin_usage_provider_core::{Http, ProviderError};
use serde_json::{Map, Value, json};

use crate::credits;
use crate::view::observed::{Fact, confirm};

fn unique_key(
    resources: &Map<String, Value>,
    next_suffix: &mut BTreeMap<String, usize>,
    base: &str,
) -> String {
    if !resources.contains_key(base) {
        return base.to_owned();
    }
    let suffix = next_suffix.entry(base.to_owned()).or_insert(2);
    loop {
        let candidate = format!("{base}-{suffix}");
        *suffix += 1;
        if !resources.contains_key(&candidate) {
            return candidate;
        }
    }
}

pub(super) async fn read_snapshot(
    http: &Http,
    region: Region,
    key: &str,
) -> Result<Value, ProviderError> {
    let usage = read(http, region, key).await?;
    let windows = usage.accounts.iter().fold(0usize, |count, account| {
        count.saturating_add(account.windows.len())
    });
    if windows > MAX_QUOTA_WINDOWS {
        return Err(ProviderError::Decode("too many Boundless quota windows"));
    }
    let mut resources = Map::new();
    let mut next_suffix = BTreeMap::new();
    for account in &usage.accounts {
        for window in &account.windows {
            let base = window.id.trim();
            let base = if base.is_empty() {
                FALLBACK_WINDOW_ID
            } else {
                base
            };
            let id = unique_key(&resources, &mut next_suffix, base);
            let used = window.used_percent;
            let label = if window.label.trim().is_empty() {
                FALLBACK_WINDOW_LABEL.to_owned()
            } else {
                credits::sanitized_label(&window.label)
            };
            let mut resource = json!({
                "kind": "consumption",
                "unit": "percent",
                "used": used,
                "limit": 100.0,
                "remaining": (100.0 - used).clamp(0.0, 100.0),
                "label": label,
            });
            if let Some(deadline) = usage.credits.plan.as_ref().and_then(|plan| plan.period_end) {
                resource["resets_at"] = json!(deadline);
            }
            resources.insert(id, resource);
        }
    }
    let minor = usage.credits.balance_minor()?;
    if minor != 0 {
        let id = unique_key(&resources, &mut next_suffix, "balance");
        resources.insert(
            id,
            json!({
                "kind": "balance",
                "unit": usage.credits.currency.to_ascii_lowercase(),
                "currency": usage.credits.currency.clone(),
                "exponent": 2,
                "available": minor,
                "label": "Balance",
            }),
        );
    }
    let mut snapshot = json!({
        "region": region.as_str(),
        "authMethod": "key",
        "currency": usage.credits.currency,
        "resources": resources,
    });
    if let Some(plan) = &usage.credits.plan {
        if let Some(name) = &plan.name {
            snapshot["plan"] = json!(credits::sanitized_label(name));
            confirm(&mut snapshot, Fact::Plan);
        }
        if let Some(status) = &plan.status {
            snapshot["plan_status"] = json!(credits::sanitized_label(status));
        }
        if let Some(overage) = plan.overage {
            snapshot["overage"] = json!(overage);
        }
        if let Some(team_credits) = plan.team_credits {
            let minor = team_credits
                .rounded_i64(2)
                .ok_or(ProviderError::OUT_OF_RANGE)?;
            snapshot["team_credits"] = json!(credits::format_minor(minor));
        }
    }
    if snapshot["plan"].is_null()
        && let Some(label) = usage
            .accounts
            .iter()
            .find_map(|account| account.label.as_ref())
    {
        snapshot["plan"] = json!(credits::sanitized_label(label));
    }
    Ok(snapshot)
}
