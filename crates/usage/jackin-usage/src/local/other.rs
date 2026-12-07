// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{FileKind, FileSystem, HostPath};
use serde::Deserialize;

use super::{ExtractedProfile, LocalAuthKind, LocalTool, classify_endpoint_url, read_regular_text};
use crate::accounts::UsageProvider;

#[derive(Deserialize)]
struct KimiConfig {
    default_model: Option<String>,
    providers: Option<std::collections::BTreeMap<String, KimiProvider>>,
}

#[derive(Deserialize)]
struct KimiProvider {
    base_url: Option<String>,
}

#[derive(Deserialize)]
struct MiniMaxConfigState {
    region: Option<String>,
}

pub(super) async fn extract(
    fs: &dyn FileSystem,
    tool: LocalTool,
    dir: &HostPath,
) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();
    match tool {
        LocalTool::Kimi => {
            out.routing.inferred_provider = Some(UsageProvider::Kimi);
            if let Some(raw) = read_regular_text(fs, dir, "config.toml").await
                && let Ok(cfg) = toml::from_str::<KimiConfig>(&raw)
            {
                out.routing.default_model = cfg.default_model.filter(|s| !s.trim().is_empty());
                if let Some(providers) = cfg.providers
                    && let Some(p) = providers.get("managed:kimi-code")
                {
                    out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
                    if let Some(base_url) = p.base_url.as_deref()
                        && let Some((host, _)) = classify_endpoint_url(base_url)
                    {
                        out.routing.endpoint_host = Some(host);
                    }
                }
            }
            if let Ok(sessions_dir) = HostPath::parse(&dir.as_path().join("sessions"))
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
        }
        LocalTool::MiniMax => {
            out.routing.inferred_provider = Some(UsageProvider::MiniMax);
            if let Some(raw) = read_regular_text(fs, dir, ".config-state.json").await
                && let Ok(state) = serde_json::from_str::<MiniMaxConfigState>(&raw)
            {
                out.routing.region = state.region.filter(|s| !s.trim().is_empty());
            }
            if out.routing.region.is_none()
                && let Ok(auth_dir) = HostPath::parse(&dir.as_path().join("auth"))
                && let Ok(entries) = fs.list(&auth_dir).await
            {
                for entry in entries {
                    let lower = entry.name.to_ascii_lowercase();
                    if lower.contains("cn") {
                        out.routing.region = Some("cn".to_owned());
                        out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
                        break;
                    } else if lower.contains("en") || lower.contains("global") {
                        out.routing.region = Some("en".to_owned());
                        out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
                        break;
                    }
                }
            }
        }
        LocalTool::Amp => {
            if let Some(raw) = read_regular_text(fs, dir, "device-id.json").await
                && !raw.trim().is_empty()
            {
                out.routing.auth_kind = LocalAuthKind::OAuthSubscription;
            }
        }
        _ => {}
    }
    out
}
