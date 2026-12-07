// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{FileKind, FileSystem, HostPath, Timestamp};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};

use super::{ExtractedProfile, LocalAuthKind, read_regular_text};
use crate::accounts::UsageProvider;

struct TopLevelKeys(Vec<String>);

impl<'de> serde::Deserialize<'de> for TopLevelKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct KeysVisitor;
        impl<'de> Visitor<'de> for KeysVisitor {
            type Value = TopLevelKeys;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut keys = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    let _: IgnoredAny = map.next_value()?;
                    keys.push(key);
                }
                Ok(TopLevelKeys(keys))
            }
        }
        deserializer.deserialize_map(KeysVisitor)
    }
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
        && let Ok(TopLevelKeys(keys)) = serde_json::from_str::<TopLevelKeys>(&raw)
    {
        for key in keys {
            if let Some(account_id) = key.strip_prefix("https://auth.x.ai::")
                && !account_id.trim().is_empty()
            {
                out.hints.account_id = Some(account_id.trim().to_owned());
                out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
                break;
            }
        }
    }

    out
}
