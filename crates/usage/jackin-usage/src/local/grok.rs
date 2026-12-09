// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{FileKind, FileSystem, HostPath, Timestamp};
use serde::Deserialize;
use serde::de::IgnoredAny;

use super::{ExtractedProfile, LocalAuthKind, jwt_email, read_regular_text};
use crate::accounts::UsageProvider;

#[derive(Deserialize)]
struct GrokAuthEntry {
    key: Option<String>,
    email: Option<String>,
}

pub(super) async fn extract(
    fs: &dyn FileSystem,
    dir: &HostPath,
    _now: Timestamp,
    _utc_offset_secs: i32,
) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();
    out.routing.inferred_provider = Some(UsageProvider::Grok);

    let mut sessions_count: Option<u64> = None;
    if let Ok(sessions_dir) = HostPath::parse(&dir.as_path().join("sessions"))
        && let Ok(entries) = fs.list(&sessions_dir).await
    {
        let count = entries
            .iter()
            .filter(|e| matches!(e.kind, FileKind::File | FileKind::Dir))
            .count() as u64;
        if count > 0 {
            sessions_count = Some(count);
        }
    }

    if let Some(raw) = read_regular_text(fs, dir, "active_sessions.json").await
        && let Ok(active) = serde_json::from_str::<Vec<IgnoredAny>>(&raw)
    {
        let active_count = active.len() as u64;
        if active_count > 0 {
            sessions_count = Some(sessions_count.unwrap_or(0).max(active_count));
        }
    }
    out.metrics.sessions_total = sessions_count;

    if let Some(raw) = read_regular_text(fs, dir, "auth.json").await
        && let Ok(entries) = serde_json::from_str::<BTreeMap<String, GrokAuthEntry>>(&raw)
    {
        for (key, entry) in entries {
            if let Some(account_id) = key.strip_prefix("https://auth.x.ai::")
                && !account_id.trim().is_empty()
            {
                out.hints.account_id = Some(account_id.trim().to_owned());
                out.hints.email = entry
                    .email
                    .map(|e| e.trim().to_owned())
                    .filter(|e| !e.is_empty())
                    .or_else(|| entry.key.as_deref().and_then(jwt_email));
                out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
                break;
            }
        }
    }

    out
}
