// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{CaptureLimits, FileSystem, HostPath, Timestamp, capture};

use super::{
    ExtractedProfile, LocalAuthKind, is_plain_table, normalize_epoch, query_image,
    top_models_from_map,
};

const CURSOR_CAPTURE_LIMITS: CaptureLimits = CaptureLimits {
    database_bytes: 64 * 1024 * 1024,
    log_bytes: 16 * 1024 * 1024,
    image_bytes: 80 * 1024 * 1024,
    deadline: std::time::Duration::from_secs(5),
};

pub(super) async fn extract(
    fs: &dyn FileSystem,
    dir: &HostPath,
    _now: Timestamp,
    _utc_offset_secs: i32,
) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();

    let Ok(db_path) = HostPath::parse(
        &dir.as_path()
            .join("ai-tracking")
            .join("ai-code-tracking.db"),
    ) else {
        return out;
    };
    let Ok(captured) = capture(fs, &db_path, CURSOR_CAPTURE_LIMITS).await else {
        return out;
    };

    if let Some(res) = query_image(captured.image, move |conn| {
        let mut sessions_total: Option<u64> = None;
        let mut messages_total: Option<u64> = None;
        let mut last_active: Option<i64> = None;
        let mut models: BTreeMap<String, u64> = BTreeMap::new();

        if is_plain_table(conn, "conversation_summaries") {
            let (count, max_updated): (i64, Option<i64>) = conn.query_row(
                "SELECT COUNT(*), MAX(updatedAt) FROM conversation_summaries",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            sessions_total = Some(count.max(0).cast_unsigned());
            last_active = max_updated;

            let mut stmt = conn.prepare(
                "SELECT model, COUNT(*) FROM conversation_summaries WHERE model IS NOT NULL GROUP BY model",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let model: String = row.get(0)?;
                let cnt: i64 = row.get(1)?;
                if !model.trim().is_empty() && cnt > 0 {
                    let slot = models.entry(model).or_default();
                    *slot = slot.saturating_add(cnt.max(0).cast_unsigned());
                }
            }
        }

        if is_plain_table(conn, "ai_code_hashes")
            && let Ok(reqs) = conn.query_row(
                "SELECT COUNT(DISTINCT requestId) FROM ai_code_hashes",
                [],
                |row| row.get::<_, i64>(0),
            )
        {
            messages_total = Some(reqs.max(0).cast_unsigned());
        }

        Ok((sessions_total, messages_total, last_active, models))
    })
    .await
    {
        out.metrics.sessions_total = res.0;
        out.metrics.messages_total = res.1;
        out.metrics.last_active = res.2.map(normalize_epoch);
        out.metrics.top_models = top_models_from_map(res.3);
        if res.0.is_some_and(|c| c > 0) {
            out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
        }
    }

    out
}
