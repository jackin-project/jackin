// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-License-Identifier: Apache-2.0 AND MIT

use jackin_usage_provider_core::{Auth, Http, ProviderError, json_integer, json_number};
use serde_json::{Value, json};
use time::{PlainDateTime, macros::format_description};

use crate::view::observed::{Fact, confirm};

pub(crate) const INVENTORY: &str =
    "https://api.z.ai/api/biz/customer-package-reset/list?targetType=PERSONAL";
pub(crate) const BOOSTER: &str = "https://api.z.ai/api/biz/boosterPack/usage/remaining";
pub(super) async fn read(
    http: &Http,
    key: &str,
    now: i64,
    previous: Option<&Value>,
    manual: bool,
) -> Result<Value, ProviderError> {
    let body = http
        .get(
            "https://api.z.ai/api/monitor/usage/quota/limit",
            Auth::Bearer(key),
            &[],
        )
        .await?;
    if body["success"] != true || json_integer(&body["code"]) != Some(200) {
        return Err(if body["code"] == 401 {
            ProviderError::Unauthorized
        } else if body["msg"]
            .as_str()
            .is_some_and(|s| s.to_lowercase().contains("coding plan"))
        {
            ProviderError::Unsupported("no active GLM Coding Plan")
        } else {
            ProviderError::Decode("GLM quota read failed")
        });
    }
    let invalid = ProviderError::Decode("invalid GLM Coding Plan quota");
    let rows = body.get("data").unwrap_or(&body)["limits"]
        .as_array()
        .ok_or(invalid.clone())?;
    let mut resources = serde_json::Map::new();
    for row in rows {
        let name = row["type"].as_str().or_else(|| row["name"].as_str());
        let resets = json_integer(&row["nextResetTime"]).map(|n| n / 1000);
        let (id, used, limit, unit, seconds) = match name {
            Some("TIME_LIMIT") => (
                "webSearches",
                json_number(&row["currentValue"]),
                json_number(&row["usage"]),
                "searches",
                2_592_000,
            ),
            Some("TOKENS_LIMIT" | "CREDIT_LIMIT") => {
                let Some(n) = json_integer(&row["number"]).filter(|n| *n > 0) else {
                    continue;
                };
                let seconds = match json_integer(&row["unit"]) {
                    Some(3) => 3600,
                    Some(4) => 86400,
                    Some(5) => 2_592_000,
                    Some(6) => 604800,
                    _ => continue,
                };
                let span = n.checked_mul(seconds).ok_or(invalid.clone())?;
                (
                    if span < 86400 { "session" } else { "weekly" },
                    json_number(&row["percentage"]).map(|n| n.clamp(0.0, 100.0)),
                    Some(100.0),
                    "percent",
                    span,
                )
            }
            _ => continue,
        };
        let used = used
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or(invalid.clone())?;
        let limit = limit
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or(invalid.clone())?;
        resources.insert(
            id.into(),
            json!({"kind":"consumption","unit":unit,"used":used,"limit":limit,
            "remaining":(limit-used).max(0.0),"window_seconds":seconds,"resets_at":resets}),
        );
    }
    let mut out = json!({"resources":resources});
    let previous = previous.unwrap_or(&Value::Null);
    if previous["resources"]["boosterPack"].is_object() {
        out["resources"]["boosterPack"] = previous["resources"]["boosterPack"].clone();
    }
    let ttl = if manual { 1800 } else { 3600 };
    let due = previous["secondaryReadAt"]
        .as_i64()
        .is_none_or(|t| now.saturating_sub(t) >= ttl);
    if due {
        let subscription = http
            .get(
                "https://api.z.ai/api/biz/subscription/list",
                Auth::Bearer(key),
                &[],
            )
            .await;
        let inventory_body = http.get(INVENTORY, Auth::Bearer(key), &[]).await;
        match &subscription {
            Ok(body) => {
                if let Some(plan) = body
                    .pointer("/data/0/productName")
                    .and_then(Value::as_str)
                    .and_then(crate::quota::normalize_plan_name)
                {
                    out["plan"] = json!(plan);
                    confirm(&mut out, Fact::Plan);
                }
            }
            Err(_) => {
                if let Some(plan) = previous.get("plan") {
                    out["plan"] = plan.clone();
                }
            }
        }
        let resets_read = match &inventory_body {
            Ok(body) => match inventory(body, now) {
                Ok(rows) => {
                    out["resets"] = json!(rows);
                    confirm(&mut out, Fact::SavedResets);
                    true
                }
                Err(_) => false,
            },
            Err(_) => false,
        };
        if !resets_read && let Some(resets) = previous.get("resets") {
            out["resets"] = resets.clone();
        }
        store_booster(&http.get(BOOSTER, Auth::Bearer(key), &[]).await, &mut out);
        if subscription.is_ok() && resets_read {
            out["secondaryReadAt"] = json!(now);
        } else if let Some(read_at) = previous.get("secondaryReadAt") {
            out["secondaryReadAt"] = read_at.clone();
        }
    } else {
        for k in ["secondaryReadAt", "plan", "resets"] {
            if let Some(v) = previous.get(k) {
                out[k] = v.clone();
            }
        }
    }
    if let Some(rows) = out["resets"].as_array_mut() {
        rows.retain(|r| r["expiresAt"].as_i64().is_some_and(|at| at > now));
        mark_earliest(rows);
        out["resources"]["rateLimitResets"] =
            json!({"kind":"balance","unit":"resets","available":rows.len()});
    }
    if out["resources"]["boosterPack"]["resets_at"]
        .as_i64()
        .is_some_and(|at| at <= now)
        && let Some(resources) = out["resources"].as_object_mut()
    {
        resources.remove("boosterPack");
    }
    Ok(out)
}

pub(crate) fn inventory(v: &Value, now: i64) -> Result<Vec<Value>, ProviderError> {
    const INVALID: ProviderError = ProviderError::Decode("invalid GLM reset inventory");
    if v["success"] == false {
        return Err(INVALID);
    }
    let data = v["data"].as_object().ok_or(INVALID)?;
    let mut rows = Vec::new();
    for (key, kind, wire) in [
        ("fiveHourResets", "session", "FIVE_HOUR"),
        ("weekResets", "weekly", "WEEK"),
    ] {
        let Some(records) = data.get(key) else {
            continue;
        };
        for item in records.as_array().ok_or(INVALID)? {
            if !item.is_object() {
                return Err(INVALID);
            }
            if item["available"] != true {
                continue;
            }
            let id = item["recordId"].as_i64().ok_or(INVALID)?;
            let date = item["expireTime"].as_str().ok_or(INVALID)?;
            let expiry = naive_utc8(date).ok_or(INVALID)?;
            let grant = item["grantType"]
                .as_str()
                .filter(|g| !g.is_empty())
                .ok_or(INVALID)?;
            if expiry > now {
                rows.push(json!({"id":id,"kind":kind,"resetType":wire,"grantType":grant,"expiresAt":expiry,"remaining":1}));
            }
        }
    }
    rows.sort_by_key(|r| (r["expiresAt"].as_i64(), r["id"].as_i64()));
    mark_earliest(&mut rows);
    Ok(rows)
}

fn store_booster(read: &Result<Value, ProviderError>, out: &mut Value) {
    let Some(pack) = read.as_ref().ok().map(booster) else {
        return;
    };
    match pack {
        Ok(Some(pack)) => out["resources"]["boosterPack"] = pack,
        Ok(None) => {
            if let Some(resources) = out["resources"].as_object_mut() {
                resources.remove("boosterPack");
            }
        }
        Err(_) => {}
    }
}

fn naive_utc8(date: &str) -> Option<i64> {
    let format = format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    let expiry = PlainDateTime::parse(date, format).ok()?;
    (expiry.format(format).ok()? == date).then(|| expiry.assume_utc().unix_timestamp() - 8 * 3600)
}

fn booster(body: &Value) -> Result<Option<Value>, ProviderError> {
    const INVALID: ProviderError = ProviderError::Decode("invalid GLM booster pack response");
    if body["success"] != true || !body["data"].is_object() {
        return Err(INVALID);
    }
    let data = &body["data"];
    let percent = match &data["remainingPercent"] {
        Value::Null => return Ok(None),
        value => json_number(value).ok_or(INVALID)?,
    };
    if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
        return Err(INVALID);
    }
    let expiry = match data.get("nearestExpireTime") {
        None | Some(Value::Null) => None,
        Some(Value::String(date)) => Some(naive_utc8(date).ok_or(INVALID)?),
        Some(_) => return Err(INVALID),
    };
    Ok(Some(
        json!({"kind":"consumption","unit":"percent","limit":100,
        "used":100.0 - percent,"remaining":percent,"resets_at":expiry,
        "unused_packs":json_integer(&data["unusedPackCount"])}),
    ))
}

fn mark_earliest(rows: &mut [Value]) {
    let mut seen = std::collections::BTreeSet::new();
    for r in rows {
        r["usable"] = json!(seen.insert(r["kind"].as_str().unwrap_or_default().to_owned()));
    }
}
