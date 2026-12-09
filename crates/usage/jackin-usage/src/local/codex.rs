// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{CaptureLimits, FileSystem, HostPath, Timestamp, capture};
use serde::Deserialize;

use super::{
    ExtractedProfile, LocalAuthKind, classify_endpoint_url, classify_provider_name, day_windows,
    fingerprint_secret, is_plain_table, jwt_email, normalize_epoch, parse_rfc3339_or_epoch,
    query_image, read_regular_text, top_models_from_map,
};
use crate::accounts::UsageProvider;

const CODEX_CAPTURE_LIMITS: CaptureLimits = CaptureLimits {
    database_bytes: 64 * 1024 * 1024,
    log_bytes: 16 * 1024 * 1024,
    image_bytes: 80 * 1024 * 1024,
    deadline: std::time::Duration::from_secs(5),
};

#[derive(Deserialize)]
struct CodexAuth {
    auth_mode: Option<String>,
    #[serde(rename = "OPENAI_API_KEY")]
    openai_api_key: Option<String>,
    tokens: Option<CodexAuthTokens>,
}

#[derive(Deserialize)]
struct CodexAuthTokens {
    account_id: Option<String>,
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct CodexConfig {
    model: Option<String>,
    model_provider: Option<String>,
    #[serde(default)]
    model_providers: BTreeMap<String, CodexModelProvider>,
}

#[derive(Deserialize)]
struct CodexModelProvider {
    base_url: Option<String>,
}

#[derive(Deserialize)]
struct CodexSessionIndexRow {
    updated_at: Option<String>,
}

pub(super) async fn extract(
    fs: &dyn FileSystem,
    dir: &HostPath,
    now: Timestamp,
    utc_offset_secs: i32,
) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();

    if let Some(state_db) = find_highest_state_db(fs, dir).await
        && let Ok(captured) = capture(fs, &state_db, CODEX_CAPTURE_LIMITS).await
    {
        let (today_start, week_start, month_start) = day_windows(now, utc_offset_secs);
        if let Some(metrics) = query_image(captured.image, move |conn| {
            if !is_plain_table(conn, "threads") {
                return Ok(None);
            }
            let (sessions, tokens_total, max_updated, tokens_today, tokens_7d, tokens_30d): (
                i64,
                i64,
                Option<i64>,
                i64,
                i64,
                i64,
            ) = conn.query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(tokens_used), 0),
                    MAX(CASE WHEN updated_at > 1000000000000 THEN updated_at / 1000 ELSE updated_at END),
                    COALESCE(SUM(CASE WHEN (CASE WHEN updated_at > 1000000000000 THEN updated_at / 1000 ELSE updated_at END) >= ?1 THEN tokens_used ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN (CASE WHEN updated_at > 1000000000000 THEN updated_at / 1000 ELSE updated_at END) >= ?2 THEN tokens_used ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN (CASE WHEN updated_at > 1000000000000 THEN updated_at / 1000 ELSE updated_at END) >= ?3 THEN tokens_used ELSE 0 END), 0)
                 FROM threads",
                [today_start, week_start, month_start],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )?;
            let mut models: BTreeMap<String, u64> = BTreeMap::new();
            let mut stmt = conn.prepare(
                "SELECT COALESCE(NULLIF(model, ''), model_provider), COALESCE(SUM(tokens_used), 0)
                 FROM threads
                 WHERE COALESCE(NULLIF(model, ''), model_provider) IS NOT NULL
                 GROUP BY 1",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let model: String = row.get(0)?;
                let used: i64 = row.get(1)?;
                if !model.trim().is_empty() && used > 0 {
                    let slot = models.entry(model).or_default();
                    *slot = slot.saturating_add(used.max(0).cast_unsigned());
                }
            }
            Ok(Some((
                sessions.max(0).cast_unsigned(),
                tokens_total.max(0).cast_unsigned(),
                max_updated.map(normalize_epoch),
                tokens_today.max(0).cast_unsigned(),
                tokens_7d.max(0).cast_unsigned(),
                tokens_30d.max(0).cast_unsigned(),
                models,
            )))
        })
        .await
        .flatten()
        {
            out.metrics.sessions_total = Some(metrics.0);
            out.metrics.tokens_total = Some(metrics.1);
            out.metrics.last_active = metrics.2;
            out.metrics.tokens_today = Some(metrics.3);
            out.metrics.tokens_7d = Some(metrics.4);
            out.metrics.tokens_30d = Some(metrics.5);
            out.metrics.top_models = top_models_from_map(metrics.6);
        }
    } else if let Some(raw) = read_regular_text(fs, dir, "session_index.jsonl").await {
        let mut count: u64 = 0;
        let mut last_active: Option<Timestamp> = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            count += 1;
            if let Ok(row) = serde_json::from_str::<CodexSessionIndexRow>(trimmed)
                && let Some(ts) = row.updated_at.as_deref().and_then(parse_rfc3339_or_epoch)
            {
                last_active = Some(last_active.map_or(ts, |prev| prev.max(ts)));
            }
        }
        if count > 0 {
            out.metrics.sessions_total = Some(count);
        }
        out.metrics.last_active = last_active;
    }

    if let Some(raw) = read_regular_text(fs, dir, "auth.json").await {
        apply_auth_json(&mut out, &raw);
    }

    if let Some(raw) = read_regular_text(fs, dir, "config.toml").await
        && let Ok(cfg) = toml::from_str::<CodexConfig>(&raw)
    {
        out.routing.default_model = cfg.model.filter(|s| !s.trim().is_empty());
        if let Some(provider_id) = cfg
            .model_provider
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(provider_cfg) = cfg.model_providers.get(provider_id)
                && let Some(base_url) = provider_cfg.base_url.as_deref()
                && let Some((host, provider)) = classify_endpoint_url(base_url)
            {
                out.routing.endpoint_host = Some(host);
                out.routing.inferred_provider = provider
                    .or_else(|| classify_provider_name(provider_id))
                    .or(out.routing.inferred_provider);
                if matches!(out.routing.auth_kind, LocalAuthKind::Unauthenticated) {
                    out.routing.auth_kind = LocalAuthKind::CustomEndpoint;
                }
            } else if let Some(provider) = classify_provider_name(provider_id) {
                out.routing.inferred_provider = Some(provider);
            }
        }
    }

    out
}

fn apply_auth_json(out: &mut ExtractedProfile, raw: &str) {
    let Ok(auth) = serde_json::from_str::<CodexAuth>(raw) else {
        return;
    };
    if let Some(tokens) = auth.tokens {
        if let Some(account_id) = tokens.account_id.filter(|s| !s.trim().is_empty()) {
            out.hints.account_id = Some(account_id.trim().to_owned());
        }
        if let Some(id_token) = tokens.id_token.as_deref() {
            out.hints.email = jwt_email(id_token);
        }
    }
    if let Some(api_key) = auth.openai_api_key.as_deref() {
        out.hints.key_fingerprint = fingerprint_secret(api_key);
    }
    match auth.auth_mode.as_deref().map(str::trim) {
        Some("chatgpt" | "oauth") => {
            out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
            out.routing.inferred_provider = Some(UsageProvider::ChatGpt);
        }
        Some("api_key" | "apikey") => {
            out.routing.auth_kind = LocalAuthKind::ApiKey;
            out.routing.inferred_provider = Some(UsageProvider::ChatGpt);
        }
        _ if out.hints.account_id.is_some() => {
            out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
            out.routing.inferred_provider = Some(UsageProvider::ChatGpt);
        }
        _ => {}
    }
}

async fn find_highest_state_db(fs: &dyn FileSystem, dir: &HostPath) -> Option<HostPath> {
    let entries = fs.list(dir).await.ok()?;
    let mut best: Option<(u64, String)> = None;
    for entry in entries {
        if let Some(rest) = entry.name.strip_prefix("state_")
            && let Some(num_str) = rest.strip_suffix(".sqlite")
            && let Ok(num) = num_str.parse::<u64>()
            && best.as_ref().is_none_or(|(prev, _)| num > *prev)
        {
            best = Some((num, entry.name));
        }
    }
    let (_, name) = best?;
    HostPath::parse(&dir.as_path().join(name)).ok()
}
