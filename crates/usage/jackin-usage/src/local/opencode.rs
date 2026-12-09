// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{CaptureLimits, FileSystem, HostPath, Timestamp, capture};

use super::{
    ExtractedProfile, LinkHints, LocalAuthKind, LocalTokenBreakdown, day_windows,
    fingerprint_secret, is_plain_table, normalize_epoch, query_image, top_models_from_map,
};
use crate::accounts::UsageProvider;

const OPENCODE_CAPTURE_LIMITS: CaptureLimits = CaptureLimits {
    database_bytes: 64 * 1024 * 1024,
    log_bytes: 16 * 1024 * 1024,
    image_bytes: 80 * 1024 * 1024,
    deadline: std::time::Duration::from_secs(5),
};

struct OpenCodeDbStats {
    sessions_total: Option<u64>,
    messages_total: Option<u64>,
    tokens_total: Option<u64>,
    tokens_today: Option<u64>,
    tokens_7d: Option<u64>,
    tokens_30d: Option<u64>,
    breakdown_30d: Option<LocalTokenBreakdown>,
    cost_30d_usd: Option<f64>,
    models: BTreeMap<String, u64>,
    last_active: Option<i64>,
    has_auth: bool,
    hints: LinkHints,
}

pub(super) async fn extract(
    fs: &dyn FileSystem,
    dir: &HostPath,
    now: Timestamp,
    utc_offset_secs: i32,
) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();
    out.routing.inferred_provider = Some(UsageProvider::OpenCode);
    let Ok(db_path) = HostPath::parse(&dir.as_path().join("opencode.db")) else {
        return out;
    };
    let Ok(captured) = capture(fs, &db_path, OPENCODE_CAPTURE_LIMITS).await else {
        return out;
    };
    let (today_start, week_start, month_start) = day_windows(now, utc_offset_secs);

    if let Some(res) = query_image(captured.image, move |conn| {
        query_opencode_db(conn, today_start, week_start, month_start)
    })
    .await
    {
        out.metrics.sessions_total = res.sessions_total;
        out.metrics.messages_total = res.messages_total;
        out.metrics.tokens_total = res.tokens_total;
        out.metrics.tokens_today = res.tokens_today;
        out.metrics.tokens_7d = res.tokens_7d;
        out.metrics.tokens_30d = res.tokens_30d;
        out.metrics.breakdown_30d = res.breakdown_30d;
        out.metrics.cost_30d_usd = res.cost_30d_usd;
        out.metrics.top_models = top_models_from_map(res.models);
        out.metrics.last_active = res.last_active.map(normalize_epoch);
        if res.has_auth {
            out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
        }
        out.hints = res.hints;
    }

    out
}

fn query_opencode_db(
    conn: &rusqlite::Connection,
    today_start: i64,
    week_start: i64,
    month_start: i64,
) -> rusqlite::Result<OpenCodeDbStats> {
    let mut stats = OpenCodeDbStats {
        sessions_total: None,
        messages_total: None,
        tokens_total: None,
        tokens_today: None,
        tokens_7d: None,
        tokens_30d: None,
        breakdown_30d: None,
        cost_30d_usd: None,
        models: BTreeMap::new(),
        last_active: None,
        has_auth: false,
        hints: LinkHints::default(),
    };

    if is_plain_table(conn, "session_v2") {
        struct SessionV2Row {
            count: i64,
            total: i64,
            today: i64,
            week: i64,
            month: i64,
            inp: i64,
            outp: i64,
            cr: i64,
            cw: i64,
            reas: i64,
            cost: f64,
            max_updated: Option<i64>,
        }
        let row = conn.query_row(
            "SELECT
                COUNT(*),
                COALESCE(SUM(tokens_input + tokens_output + tokens_reasoning + tokens_cache_read + tokens_cache_write), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?1 THEN tokens_input + tokens_output + tokens_reasoning + tokens_cache_read + tokens_cache_write ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?2 THEN tokens_input + tokens_output + tokens_reasoning + tokens_cache_read + tokens_cache_write ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?3 THEN tokens_input + tokens_output + tokens_reasoning + tokens_cache_read + tokens_cache_write ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?3 THEN tokens_input ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?3 THEN tokens_output ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?3 THEN tokens_cache_read ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?3 THEN tokens_cache_write ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?3 THEN tokens_reasoning ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (CASE WHEN time_updated > 1000000000000 THEN time_updated / 1000 ELSE time_updated END) >= ?3 THEN cost ELSE 0.0 END), 0.0),
                MAX(time_updated)
             FROM session_v2",
            [today_start, week_start, month_start],
            |row| {
                Ok(SessionV2Row {
                    count: row.get(0)?,
                    total: row.get(1)?,
                    today: row.get(2)?,
                    week: row.get(3)?,
                    month: row.get(4)?,
                    inp: row.get(5)?,
                    outp: row.get(6)?,
                    cr: row.get(7)?,
                    cw: row.get(8)?,
                    reas: row.get(9)?,
                    cost: row.get(10)?,
                    max_updated: row.get(11)?,
                })
            },
        )?;
        stats.sessions_total = Some(row.count.max(0).cast_unsigned());
        stats.tokens_total = Some(row.total.max(0).cast_unsigned());
        stats.tokens_today = Some(row.today.max(0).cast_unsigned());
        stats.tokens_7d = Some(row.week.max(0).cast_unsigned());
        stats.tokens_30d = Some(row.month.max(0).cast_unsigned());
        stats.breakdown_30d = Some(LocalTokenBreakdown {
            input: row.inp.max(0).cast_unsigned(),
            output: row.outp.max(0).cast_unsigned(),
            cache_read: row.cr.max(0).cast_unsigned(),
            cache_write: row.cw.max(0).cast_unsigned(),
            reasoning: row.reas.max(0).cast_unsigned(),
        });
        if row.cost > 0.0 {
            stats.cost_30d_usd = Some(row.cost);
        }
        stats.last_active = row.max_updated;

        let mut stmt = conn.prepare(
            "SELECT model, COALESCE(SUM(tokens_input + tokens_output + tokens_reasoning + tokens_cache_read + tokens_cache_write), 0)
             FROM session_v2
             WHERE model IS NOT NULL
             GROUP BY model",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let model: String = row.get(0)?;
            let used: i64 = row.get(1)?;
            if !model.trim().is_empty() && used > 0 {
                let slot = stats.models.entry(model).or_default();
                *slot = slot.saturating_add(used.cast_unsigned());
            }
        }
    }

    if is_plain_table(conn, "session_message")
        && let Ok(msgs) = conn.query_row("SELECT COUNT(*) FROM session_message", [], |r| {
            r.get::<_, i64>(0)
        })
    {
        stats.messages_total = Some(msgs.max(0).cast_unsigned());
    }

    stats.has_auth = is_plain_table(conn, "auth")
        && conn
            .query_row("SELECT COUNT(*) FROM auth", [], |r| r.get::<_, i64>(0))
            .is_ok_and(|c| c > 0);
    if stats.has_auth
        && let Ok(mut stmt) = conn.prepare("SELECT provider, data FROM auth")
        && let Ok(mut rows) = stmt.query([])
    {
        while let Ok(Some(row)) = rows.next() {
            let provider: String = row.get(0).unwrap_or_default();
            let data: String = row.get(1).unwrap_or_default();
            if provider == "opencode"
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&data)
            {
                if stats.hints.org_id.is_none() {
                    stats.hints.org_id = val
                        .pointer("/metadata/orgID")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if stats.hints.key_fingerprint.is_none() {
                    stats.hints.key_fingerprint = val
                        .get("key")
                        .and_then(|v| v.as_str())
                        .and_then(fingerprint_secret);
                }
            }
        }
    }

    Ok(stats)
}
