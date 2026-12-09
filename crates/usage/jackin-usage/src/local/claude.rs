// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{FileKind, FileSystem, HostPath, Timestamp};
use serde::Deserialize;
use time::Date;

use super::{
    ExtractedProfile, LinkHints, LocalAuthKind, LocalMetrics, SECONDS_PER_DAY,
    classify_endpoint_url, day_windows, fingerprint_secret, read_regular_text, top_models_from_map,
};
use crate::accounts::UsageProvider;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeStatsCache {
    total_sessions: Option<u64>,
    total_messages: Option<u64>,
    #[serde(default)]
    daily_activity: Vec<ClaudeDailyActivity>,
    #[serde(default)]
    daily_model_tokens: Vec<ClaudeDailyModelTokens>,
    #[serde(default)]
    model_usage: BTreeMap<String, ClaudeModelUsage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeDailyActivity {
    date: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeDailyModelTokens {
    date: String,
    #[serde(default)]
    tokens_by_model: BTreeMap<String, u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeModelUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeDotJson {
    oauth_account: Option<ClaudeOAuthAccount>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeOAuthAccount {
    account_uuid: Option<String>,
    organization_uuid: Option<String>,
    email_address: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeSettings {
    model: Option<String>,
    env: Option<ClaudeSettingsEnv>,
}

#[derive(Deserialize)]
struct ClaudeSettingsEnv {
    #[serde(rename = "ANTHROPIC_MODEL")]
    anthropic_model: Option<String>,
    #[serde(rename = "ANTHROPIC_BASE_URL")]
    anthropic_base_url: Option<String>,
    #[serde(rename = "ANTHROPIC_AUTH_TOKEN")]
    anthropic_auth_token: Option<String>,
    #[serde(rename = "ANTHROPIC_API_KEY")]
    anthropic_api_key: Option<String>,
}

pub(super) async fn extract(
    fs: &dyn FileSystem,
    dir: &HostPath,
    now: Timestamp,
    utc_offset_secs: i32,
) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();

    if let Some(raw) = read_regular_text(fs, dir, "stats-cache.json").await
        && let Ok(stats) = serde_json::from_str::<ClaudeStatsCache>(&raw)
    {
        out.metrics = metrics_from_stats(stats, now, utc_offset_secs);
    } else if let Ok(sessions_dir) = HostPath::parse(&dir.as_path().join("sessions"))
        && let Ok(entries) = fs.list(&sessions_dir).await
    {
        let count = entries
            .iter()
            .filter(|e| matches!(e.kind, FileKind::File | FileKind::Dir))
            .count() as u64;
        if count > 0 {
            out.metrics.sessions_total = Some(count);
        }
    }

    if let Some(raw) = read_regular_text(fs, dir, ".claude.json").await
        && let Ok(dot) = serde_json::from_str::<ClaudeDotJson>(&raw)
        && let Some(oauth) = dot.oauth_account
    {
        out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
        out.routing.inferred_provider = Some(UsageProvider::Claude);
        out.hints.account_id = oauth.account_uuid.filter(|s| !s.trim().is_empty());
        out.hints.org_id = oauth.organization_uuid.filter(|s| !s.trim().is_empty());
        out.hints.email = oauth.email_address.filter(|s| !s.trim().is_empty());
    }

    if let Some(raw) = read_regular_text(fs, dir, "settings.json").await
        && let Ok(settings) = serde_json::from_str::<ClaudeSettings>(&raw)
    {
        let model = settings
            .env
            .as_ref()
            .and_then(|env| env.anthropic_model.as_deref())
            .or(settings.model.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if model.is_some() {
            out.routing.default_model = model;
        }
        if let Some(base_url) = settings
            .env
            .as_ref()
            .and_then(|env| env.anthropic_base_url.as_deref())
            && let Some((host, provider)) = classify_endpoint_url(base_url)
        {
            out.routing.endpoint_host = Some(host);
            out.routing.inferred_provider = provider.or(out.routing.inferred_provider);
            if provider.is_some_and(|p| p != UsageProvider::Claude) {
                out.hints = LinkHints::default();
            }
            if matches!(out.routing.auth_kind, LocalAuthKind::Unauthenticated) {
                out.routing.auth_kind = LocalAuthKind::CustomEndpoint;
            }
        }
        if let Some(token) = settings.env.as_ref().and_then(|env| {
            env.anthropic_auth_token
                .as_deref()
                .or(env.anthropic_api_key.as_deref())
        }) && let Some(fp) = fingerprint_secret(token)
        {
            out.hints.key_fingerprint = Some(fp);
            if matches!(out.routing.auth_kind, LocalAuthKind::Unauthenticated) {
                out.routing.auth_kind = LocalAuthKind::ApiKey;
            }
        }
    }

    out
}

fn metrics_from_stats(
    stats: ClaudeStatsCache,
    now: Timestamp,
    utc_offset_secs: i32,
) -> LocalMetrics {
    let (today_start, week_start, month_start) = day_windows(now, utc_offset_secs);
    let mut tokens_today: u64 = 0;
    let mut tokens_7d: u64 = 0;
    let mut tokens_30d: u64 = 0;
    let mut has_daily_tokens = false;
    let mut model_totals_30d: BTreeMap<String, u64> = BTreeMap::new();
    let mut last_active: Option<Timestamp> = None;

    for activity in &stats.daily_activity {
        if let Some(ts) = parse_yyyy_mm_dd(&activity.date, utc_offset_secs) {
            let clamped = ts.min(now);
            last_active = Some(last_active.map_or(clamped, |prev| prev.max(clamped)));
        }
    }

    for entry in &stats.daily_model_tokens {
        let Some(ts) = parse_yyyy_mm_dd(&entry.date, utc_offset_secs) else {
            continue;
        };
        let clamped = ts.min(now);
        last_active = Some(last_active.map_or(clamped, |prev| prev.max(clamped)));
        let day_sum: u64 = entry
            .tokens_by_model
            .values()
            .copied()
            .fold(0u64, u64::saturating_add);
        has_daily_tokens = true;
        if clamped.0 >= today_start {
            tokens_today = tokens_today.saturating_add(day_sum);
        }
        if clamped.0 >= week_start {
            tokens_7d = tokens_7d.saturating_add(day_sum);
        }
        if clamped.0 >= month_start {
            tokens_30d = tokens_30d.saturating_add(day_sum);
            for (model, count) in &entry.tokens_by_model {
                let slot = model_totals_30d.entry(model.clone()).or_default();
                *slot = slot.saturating_add(*count);
            }
        }
    }

    let mut tokens_total: u64 = 0;
    let mut all_model_totals: BTreeMap<String, u64> = BTreeMap::new();
    let has_model_usage = !stats.model_usage.is_empty();
    for (model, usage) in stats.model_usage {
        let total = usage
            .input_tokens
            .saturating_add(usage.output_tokens)
            .saturating_add(usage.cache_read_input_tokens)
            .saturating_add(usage.cache_creation_input_tokens);
        tokens_total = tokens_total.saturating_add(total);
        all_model_totals.insert(model, total);
    }

    let top_models = if model_totals_30d.is_empty() {
        top_models_from_map(all_model_totals)
    } else {
        top_models_from_map(model_totals_30d)
    };

    LocalMetrics {
        sessions_total: stats.total_sessions,
        messages_total: stats.total_messages,
        tokens_today: has_daily_tokens.then_some(tokens_today),
        tokens_7d: has_daily_tokens.then_some(tokens_7d),
        tokens_30d: has_daily_tokens.then_some(tokens_30d),
        tokens_total: has_model_usage.then_some(tokens_total),
        breakdown_30d: None,
        cost_30d_usd: None,
        top_models,
        last_active,
    }
}

fn parse_yyyy_mm_dd(raw: &str, utc_offset_secs: i32) -> Option<Timestamp> {
    let format = time::macros::format_description!("[year]-[month]-[day]");
    let date = Date::parse(raw.trim(), &format).ok()?;
    let midnight = date.midnight().assume_utc().unix_timestamp();
    Some(Timestamp(
        midnight
            .saturating_add(SECONDS_PER_DAY - 1)
            .saturating_sub(i64::from(utc_offset_secs)),
    ))
}
