// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-License-Identifier: Apache-2.0 AND MIT

use jackin_usage_provider_core::{ProviderError, json_number};
use serde_json::{Map, Value, json};
use time::{Date, Duration, OffsetDateTime};

use super::{INVALID, Read};

const REFRESH_SECONDS: i64 = 3600;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Report {
    Counts,
    Team,
    Enterprise,
}

impl Report {
    fn endpoint(self) -> (&'static str, &'static str) {
        match self {
            Self::Counts => (
                "analytics/daily-workspace-usage-counts",
                "group_by=day&workspace_user=true",
            ),
            Self::Team => (
                "usage/daily-workspace-user-token-usage-breakdown",
                "group_by=day",
            ),
            Self::Enterprise => ("usage/daily-workspace-user-credit-usage", "breakdown=model"),
        }
    }

    fn workspace(plan: &str) -> Option<Self> {
        match plan.to_ascii_lowercase().as_str() {
            "team"
            | "self_serve_business_prolite"
            | "self_serve_business_usage_based"
            | "sci"
            | "sci_plus" => Some(Self::Team),
            "business"
            | "ent26"
            | "enterprise_cbp_automation"
            | "enterprise_cbp_usage_based"
            | "enterprise"
            | "edu"
            | "edu_plus"
            | "edu_pro" => Some(Self::Enterprise),
            _ => None,
        }
    }
}

pub(super) async fn read(ctx: &Read<'_>, headers: &[(&str, &str)], plan: &str, out: &mut Value) {
    let Ok(today) = OffsetDateTime::from_unix_timestamp(ctx.now).map(OffsetDateTime::date) else {
        return;
    };
    let span: Vec<String> = (0..30)
        .filter_map(|n| today.checked_sub(Duration::days(n)))
        .map(|d| d.to_string())
        .collect();
    if span.len() != 30 {
        return;
    }
    let counts = ledger(ctx, headers, Report::Counts, today, &span, "counts").await;
    let credits = if let Some(report) = Report::workspace(plan) {
        Some(ledger(ctx, headers, report, today, &span, "credits").await)
    } else {
        None
    };
    let mut ranges = Map::new();
    for (name, range) in [
        ("today", &span[..1]),
        ("yesterday", &span[1..2]),
        ("last30", &span[..]),
    ] {
        let mut sums = json!({});
        let mut observed = 0;
        for d in range {
            if let Some(day) = counts["days"].get(d) {
                observed += 1;
                merge(&mut sums, day);
                if let Some(supplement) = credits.as_ref().and_then(|v| v["days"].get(d)) {
                    merge(&mut sums, supplement);
                }
            }
        }
        sums["observedDays"] = json!(observed);
        sums["expectedDays"] = json!(range.len());
        ranges.insert(name.into(), sums);
    }
    out["history"] = json!({"counts":counts,"ranges":ranges});
    if let Some(credits) = credits {
        out["history"]["credits"] = credits;
    }
}

async fn ledger(
    ctx: &Read<'_>,
    headers: &[(&str, &str)],
    report: Report,
    today: Date,
    span: &[String],
    key: &str,
) -> Value {
    let mut result = ctx.prior["history"][key]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut days = match result.remove("days") {
        Some(Value::Object(days)) => days,
        _ => Map::new(),
    };
    days.retain(|d, _| span.contains(d));
    let today_key = &span[0];
    let prior_today = result.get("today").and_then(Value::as_str);
    let recent = |at| ctx.now.saturating_sub(at) < REFRESH_SECONDS;
    let held = if let Some(at) = result.get("retryAt").and_then(Value::as_i64) {
        ctx.now < at
    } else {
        !ctx.manual
            && (result
                .get("attemptAt")
                .and_then(Value::as_i64)
                .is_some_and(|at| {
                    recent(at)
                        && OffsetDateTime::from_unix_timestamp(at).is_ok_and(|t| t.date() == today)
                })
                || (prior_today == Some(today_key)
                    && result
                        .get("readAt")
                        .and_then(Value::as_i64)
                        .is_some_and(recent)))
    };
    if !held {
        let due: Vec<_> = span
            .iter()
            .enumerate()
            .filter(|(i, d)| *i < 2 || !days.contains_key(*d) || prior_today == Some(*d))
            .map(|(_, d)| d)
            .collect();
        let (path, query) = report.endpoint();
        let url = format!(
            "https://chatgpt.com/backend-api/wham/{path}?start_date={}&end_date={today_key}&{query}",
            due.last().unwrap_or(&today_key)
        );
        result.remove("attemptAt");
        result.remove("retryAt");
        match ctx
            .get(&url, headers)
            .await
            .and_then(|body| parse(&body, report).ok_or(INVALID))
        {
            Ok((mut readings, quiet)) => {
                for day in due {
                    days.insert(
                        day.clone(),
                        readings.remove(day).unwrap_or_else(|| quiet.clone()),
                    );
                }
                result.insert("readAt".into(), json!(ctx.now));
                result.insert("today".into(), json!(today_key));
            }
            Err(ProviderError::RateLimited {
                retry_after_seconds,
            }) => {
                let seconds =
                    i64::try_from(retry_after_seconds.unwrap_or(3600)).unwrap_or(i64::MAX);
                result.insert("retryAt".into(), json!(ctx.now.saturating_add(seconds)));
            }
            Err(_) => {
                result.insert("attemptAt".into(), json!(ctx.now));
            }
        }
    }
    result.insert("days".into(), Value::Object(days));
    Value::Object(result)
}

fn canonical_day(raw: &str) -> Option<&str> {
    let day = raw.get(..10)?;
    if raw.len() != 10 && !matches!(raw.as_bytes().get(10), Some(b'T' | b' ')) {
        return None;
    }
    let parsed = Date::parse(
        day,
        time::macros::format_description!("[year]-[month]-[day]"),
    )
    .ok()?;
    let formatted = parsed
        .format(time::macros::format_description!("[year]-[month]-[day]"))
        .ok()?;
    (formatted == day).then_some(day)
}

fn parse(body: &Value, report: Report) -> Option<(Map<String, Value>, Value)> {
    let mut days = Map::new();
    for record in body["data"].as_array()? {
        let date = canonical_day(record["date"].as_str()?)?;
        let mut day = json!({});
        match report {
            Report::Counts => {
                let totals = &record["totals"];
                day["totals"]["turns"] = json!(nonnegative(&totals["turns"])?);
                for (src, dst) in [
                    ("text_total_tokens", "tokens"),
                    ("uncached_text_input_tokens", "inputTokens"),
                    ("cached_text_input_tokens", "cacheReadTokens"),
                    ("text_output_tokens", "outputTokens"),
                ] {
                    if !totals[src].is_null() {
                        day["totals"][dst] = json!(nonnegative(&totals[src])?);
                    }
                }
                counted_models(&mut day, record);
            }
            Report::Team | Report::Enterprise => {
                let values = match report {
                    Report::Team => &record["premium_usage_values"]["credit_usage_credits"],
                    _ => &record["values"],
                };
                let Some(amounts) = values.as_object() else {
                    if values.is_null() {
                        return Some((Map::new(), json!({})));
                    }
                    return None;
                };
                let mut total = 0.0;
                for (name, value) in amounts {
                    let amount = json_number(value)?;
                    total += amount;
                    if report == Report::Enterprise {
                        add(&mut day["byModel"][name]["credits"], amount);
                    }
                }
                day["totals"]["credits"] = json!(total);
                if report == Report::Team {
                    charged_models(&mut day, record);
                }
            }
        }
        merge(days.entry(date).or_insert(json!({})), &day);
    }
    Some((
        days,
        if report == Report::Counts {
            json!({})
        } else {
            json!({"totals":{"credits":0}})
        },
    ))
}

fn counted_models(day: &mut Value, record: &Value) {
    for model in record["models"].as_array().into_iter().flatten() {
        let name = model["model"].as_str().unwrap_or("Unknown");
        for (src, dst) in [("turns", "turns"), ("text_total_tokens", "tokens")] {
            if let Some(n) = nonnegative(&model[src]) {
                add(&mut day["byModel"][name][dst], n);
            }
        }
    }
}

fn charged_models(day: &mut Value, record: &Value) {
    for model in record["models"].as_array().into_iter().flatten() {
        if let Some(credits) = json_number(&model["on_demand_credits"]) {
            let name = model["model"].as_str().unwrap_or("Unknown");
            add(&mut day["byModel"][name]["credits"], credits);
        }
    }
}

fn nonnegative(v: &Value) -> Option<f64> {
    json_number(v).filter(|n| *n >= 0.0)
}
fn add(value: &mut Value, n: f64) {
    *value = json!(value.as_f64().unwrap_or(0.0) + n);
}
fn merge(out: &mut Value, day: &Value) {
    if let Some(fields) = day.as_object() {
        for (key, value) in fields {
            if let Some(n) = value.as_f64() {
                add(&mut out[key], n);
            } else if value.is_object() {
                merge(&mut out[key], value);
            }
        }
    }
}
