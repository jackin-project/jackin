// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{FileSystem, HostPath, OMP_CAPTURE_LIMITS, Timestamp, capture};

use super::{
    ExtractedProfile, LocalAuthKind, LocalTokenBreakdown, classify_provider_name, day_windows,
    is_plain_table, normalize_epoch, query_image, top_models_from_map,
};
use crate::accounts::UsageProvider;

struct OmpDbStats {
    requests_total: Option<u64>,
    tokens_total: Option<u64>,
    tokens_today: Option<u64>,
    tokens_7d: Option<u64>,
    tokens_30d: Option<u64>,
    breakdown_30d: Option<LocalTokenBreakdown>,
    cost_30d_usd: Option<f64>,
    models: BTreeMap<String, u64>,
    last_active: Option<i64>,
    providers: Vec<String>,
}

pub(super) async fn extract(
    fs: &dyn FileSystem,
    dir: &HostPath,
    now: Timestamp,
    utc_offset_secs: i32,
) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();
    let Ok(db_path) = HostPath::parse(&dir.as_path().join("agent").join("agent.db")) else {
        return out;
    };
    let Ok(captured) = capture(fs, &db_path, OMP_CAPTURE_LIMITS).await else {
        return out;
    };
    let (today_start, week_start, month_start) = day_windows(now, utc_offset_secs);

    if let Some(res) = query_image(captured.image, move |conn| {
        query_omp_db(conn, today_start, week_start, month_start)
    })
    .await
    {
        out.metrics.messages_total = res.requests_total;
        out.metrics.tokens_total = res.tokens_total;
        out.metrics.tokens_today = res.tokens_today;
        out.metrics.tokens_7d = res.tokens_7d;
        out.metrics.tokens_30d = res.tokens_30d;
        out.metrics.breakdown_30d = res.breakdown_30d;
        out.metrics.cost_30d_usd = res.cost_30d_usd;
        out.metrics.top_models = top_models_from_map(res.models);
        out.metrics.last_active = res.last_active.map(normalize_epoch);

        if let Some(provider_name) = res.providers.first() {
            if let Some(provider) = classify_provider_name(provider_name) {
                out.routing.inferred_provider = Some(provider);
            }
            out.routing.auth_kind = if res
                .providers
                .iter()
                .any(|p| p == "anthropic" || p == "openai")
            {
                LocalAuthKind::OAuthSubscription
            } else {
                LocalAuthKind::ApiKey
            };
        }
    }

    if out.routing.inferred_provider.is_none() {
        out.routing.inferred_provider = infer_omp_profile_provider(dir);
    }

    out
}

fn query_omp_db(
    conn: &rusqlite::Connection,
    today_start: i64,
    week_start: i64,
    month_start: i64,
) -> rusqlite::Result<OmpDbStats> {
    let mut stats = OmpDbStats {
        requests_total: None,
        tokens_total: None,
        tokens_today: None,
        tokens_7d: None,
        tokens_30d: None,
        breakdown_30d: None,
        cost_30d_usd: None,
        models: BTreeMap::new(),
        last_active: None,
        providers: Vec::new(),
    };

    if is_plain_table(conn, "client_usage") {
        struct ClientUsageRow {
            reqs: i64,
            total: i64,
            today: i64,
            week: i64,
            month: i64,
            inp: i64,
            outp: i64,
            cr: i64,
            cw: i64,
            cost: f64,
            max_rec: Option<i64>,
        }
        let row = conn.query_row(
            "SELECT
                COALESCE(SUM(requests), 0),
                COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?1 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?2 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?3 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?3 THEN input_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?3 THEN output_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?3 THEN cache_read_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?3 THEN cache_write_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END) >= ?3 THEN cost_usd ELSE 0.0 END), 0.0),
                MAX(CASE WHEN recorded_at > 1000000000000 THEN recorded_at / 1000 ELSE recorded_at END)
             FROM client_usage",
            [today_start, week_start, month_start],
            |row| {
                Ok(ClientUsageRow {
                    reqs: row.get(0)?,
                    total: row.get(1)?,
                    today: row.get(2)?,
                    week: row.get(3)?,
                    month: row.get(4)?,
                    inp: row.get(5)?,
                    outp: row.get(6)?,
                    cr: row.get(7)?,
                    cw: row.get(8)?,
                    cost: row.get(9)?,
                    max_rec: row.get(10)?,
                })
            },
        )?;
        if row.reqs > 0 {
            stats.requests_total = Some(row.reqs.cast_unsigned());
        }
        if row.total > 0 || row.reqs > 0 {
            stats.tokens_total = Some(row.total.max(0).cast_unsigned());
            stats.tokens_today = Some(row.today.max(0).cast_unsigned());
            stats.tokens_7d = Some(row.week.max(0).cast_unsigned());
            stats.tokens_30d = Some(row.month.max(0).cast_unsigned());
            stats.breakdown_30d = Some(LocalTokenBreakdown {
                input: row.inp.max(0).cast_unsigned(),
                output: row.outp.max(0).cast_unsigned(),
                cache_read: row.cr.max(0).cast_unsigned(),
                cache_write: row.cw.max(0).cast_unsigned(),
                reasoning: 0,
            });
            if row.cost > 0.0 {
                stats.cost_30d_usd = Some(row.cost);
            }
        }
        if let Some(ts) = row.max_rec {
            stats.last_active = Some(stats.last_active.map_or(ts, |prev| prev.max(ts)));
        }

        let mut stmt = conn.prepare(
            "SELECT provider, model, COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens), 0)
             FROM client_usage
             GROUP BY provider, model",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let provider: Option<String> = row.get(0)?;
            let model: Option<String> = row.get(1)?;
            let used: i64 = row.get(2)?;
            if let Some(p) = provider.filter(|s| !s.trim().is_empty())
                && !stats.providers.contains(&p)
            {
                stats.providers.push(p);
            }
            if let Some(m) = model.filter(|s| !s.trim().is_empty())
                && used > 0
            {
                let slot = stats.models.entry(m).or_default();
                *slot = slot.saturating_add(used.cast_unsigned());
            }
        }
    }

    if is_plain_table(conn, "model_usage")
        && let Ok(Some(max_used)) = conn.query_row(
            "SELECT MAX(CASE WHEN last_used_at > 1000000000000 THEN last_used_at / 1000 ELSE last_used_at END) FROM model_usage",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )
    {
        stats.last_active = Some(
            stats
                .last_active
                .map_or(max_used, |prev| prev.max(max_used)),
        );
    }

    if is_plain_table(conn, "auth_credentials") {
        let mut stmt = conn
            .prepare("SELECT DISTINCT provider FROM auth_credentials WHERE provider IS NOT NULL")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let provider: String = row.get(0)?;
            if !provider.trim().is_empty() && !stats.providers.contains(&provider) {
                stats.providers.push(provider);
            }
        }
    }

    Ok(stats)
}

fn infer_omp_profile_provider(dir: &HostPath) -> Option<UsageProvider> {
    let name = dir.as_path().file_name()?.to_str()?.to_ascii_lowercase();
    for (needle, provider) in [
        ("kimi", UsageProvider::Kimi),
        ("zai", UsageProvider::Zai),
        ("minimax", UsageProvider::MiniMax),
        ("mimo", UsageProvider::Mimo),
        ("openrouter", UsageProvider::OpenRouter),
        ("boundless", UsageProvider::Boundless),
        ("anthropic", UsageProvider::Claude),
        ("openai", UsageProvider::ChatGpt),
    ] {
        if name.contains(needle) {
            return Some(provider);
        }
    }
    None
}
