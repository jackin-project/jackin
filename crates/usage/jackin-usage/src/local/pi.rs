// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{FileKind, FileSystem, HostPath};
use serde::Deserialize;

use super::{
    ExtractedProfile, LocalAuthKind, classify_endpoint_url, classify_provider_name,
    read_regular_text,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PiSettings {
    default_provider: Option<String>,
    default_model: Option<String>,
    base_url: Option<String>,
}

pub(super) async fn extract(fs: &dyn FileSystem, dir: &HostPath) -> ExtractedProfile {
    let mut out = ExtractedProfile::default();

    let agent_dir = HostPath::parse(&dir.as_path().join("agent")).ok();
    for (base, file_name) in [
        (Some(dir), "settings.json"),
        (agent_dir.as_ref(), "settings.json"),
    ] {
        let Some(base_dir) = base else {
            continue;
        };
        if let Some(raw) = read_regular_text(fs, base_dir, file_name).await
            && let Ok(settings) = serde_json::from_str::<PiSettings>(&raw)
        {
            if out.routing.default_model.is_none() {
                out.routing.default_model = settings.default_model.filter(|s| !s.trim().is_empty());
            }
            if out.routing.inferred_provider.is_none()
                && let Some(p) = settings.default_provider.as_deref()
            {
                out.routing.inferred_provider = classify_provider_name(p);
            }
            if out.routing.endpoint_host.is_none()
                && let Some(url) = settings.base_url.as_deref()
                && let Some((host, provider)) = classify_endpoint_url(url)
            {
                out.routing.endpoint_host = Some(host);
                if out.routing.inferred_provider.is_none() {
                    out.routing.inferred_provider = provider;
                }
                out.routing.auth_kind = LocalAuthKind::CustomEndpoint;
            }
        }
    }

    if let Some(agent_dir) = &agent_dir
        && let Ok(sessions_dir) = HostPath::parse(&agent_dir.as_path().join("sessions"))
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

    out
}
