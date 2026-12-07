// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use jackin_core::{EnvName, EnvSnapshot, FileIdentity, FileKind, FileSystem, HostPath};

use super::zsh::{ZshTarget, scan_zshrc};
use super::{DiscoveryOrigin, LocalTool, MAX_PROFILES, ProfileCandidate};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DedupKey {
    Identity(FileIdentity),
    Path(String),
}

pub(super) async fn discover_candidates(
    fs: &dyn FileSystem,
    env: &EnvSnapshot,
    home: &HostPath,
) -> Vec<ProfileCandidate> {
    let mut by_key: BTreeMap<DedupKey, ProfileCandidate> = BTreeMap::new();

    if let Ok(entries) = fs.list(home).await {
        for entry in entries {
            if !is_dir_entry(fs, home, &entry.name, entry.kind).await {
                continue;
            }
            if let Some((tool, name)) = classify_home_entry(&entry.name)
                && let Ok(path) = HostPath::parse(&home.as_path().join(&entry.name))
            {
                if tool == LocalTool::Omp {
                    discover_omp_root(fs, &path, &mut by_key, DiscoveryOrigin::HomeScan, false)
                        .await;
                } else {
                    insert_candidate(
                        fs,
                        &mut by_key,
                        tool,
                        name,
                        path,
                        DiscoveryOrigin::HomeScan,
                        false,
                    )
                    .await;
                }
            }
        }
    }

    let config_root = env_dir(env, "XDG_CONFIG_HOME")
        .or_else(|| HostPath::parse(&home.as_path().join(".config")).ok());
    let data_root = env_dir(env, "XDG_DATA_HOME")
        .or_else(|| HostPath::parse(&home.as_path().join(".local/share")).ok());

    discover_xdg_tool(
        fs,
        &mut by_key,
        LocalTool::OpenCode,
        data_root.as_ref(),
        config_root.as_ref(),
        "opencode",
    )
    .await;
    discover_xdg_tool(
        fs,
        &mut by_key,
        LocalTool::Amp,
        config_root.as_ref(),
        data_root.as_ref(),
        "amp",
    )
    .await;

    for (var, tool) in [
        ("CLAUDE_CONFIG_DIR", LocalTool::ClaudeCode),
        ("CODEX_HOME", LocalTool::Codex),
        ("PI_CODING_AGENT_DIR", LocalTool::Pi),
        ("OMP_HOME", LocalTool::Omp),
    ] {
        if let Some(path) = env_dir(env, var)
            && dir_exists(fs, &path).await
        {
            if tool == LocalTool::Omp {
                discover_omp_root(fs, &path, &mut by_key, DiscoveryOrigin::ActiveEnv, true).await;
            } else {
                let name = basename_or(&path, tool.as_str());
                insert_candidate(
                    fs,
                    &mut by_key,
                    tool,
                    name,
                    path,
                    DiscoveryOrigin::ActiveEnv,
                    true,
                )
                .await;
            }
        }
    }

    let zsh_hints = scan_zshrc(fs, home).await;
    for hint in zsh_hints {
        let path = match hint.target {
            ZshTarget::Path(p) => p,
            ZshTarget::OmpProfile(profile_name) => {
                let omp_root = env_dir(env, "OMP_HOME")
                    .or_else(|| HostPath::parse(&home.as_path().join(".omp")).ok());
                let Some(root) = omp_root else {
                    continue;
                };
                let Ok(p) = HostPath::parse(&root.as_path().join("profiles").join(&profile_name))
                else {
                    continue;
                };
                p
            }
        };
        if !dir_exists(fs, &path).await {
            continue;
        }
        let name = basename_or(&path, hint.tool.as_str());
        let key = dedup_key(fs, &path).await;
        let entry = by_key.entry(key).or_insert_with(|| ProfileCandidate {
            tool: hint.tool,
            name,
            path,
            aliases: BTreeSet::new(),
            origins: Vec::new(),
            active_in_env: false,
            shell_injected: false,
            shell_model: None,
            shell_base_url: None,
        });
        entry.aliases.insert(hint.alias);
        if !entry.origins.contains(&DiscoveryOrigin::ShellAlias) {
            entry.origins.push(DiscoveryOrigin::ShellAlias);
        }
        if hint.shell_injected {
            entry.shell_injected = true;
        }
        if entry.shell_model.is_none() {
            entry.shell_model = hint.model;
        }
        if entry.shell_base_url.is_none() {
            entry.shell_base_url = hint.base_url;
        }
    }

    by_key.into_values().take(MAX_PROFILES).collect()
}

async fn discover_omp_root(
    fs: &dyn FileSystem,
    omp_root: &HostPath,
    by_key: &mut BTreeMap<DedupKey, ProfileCandidate>,
    origin: DiscoveryOrigin,
    active_in_env: bool,
) {
    if let Ok(agent_dir) = HostPath::parse(&omp_root.as_path().join("agent"))
        && dir_exists(fs, &agent_dir).await
    {
        insert_candidate(
            fs,
            by_key,
            LocalTool::Omp,
            "default".to_owned(),
            omp_root.clone(),
            origin,
            active_in_env,
        )
        .await;
    }
    if let Ok(profiles_dir) = HostPath::parse(&omp_root.as_path().join("profiles"))
        && let Ok(entries) = fs.list(&profiles_dir).await
    {
        for entry in entries {
            if is_dir_entry(fs, &profiles_dir, &entry.name, entry.kind).await
                && let Ok(profile_path) = HostPath::parse(&profiles_dir.as_path().join(&entry.name))
            {
                insert_candidate(
                    fs,
                    by_key,
                    LocalTool::Omp,
                    entry.name,
                    profile_path,
                    origin,
                    active_in_env,
                )
                .await;
            }
        }
    }
}

async fn discover_xdg_tool(
    fs: &dyn FileSystem,
    by_key: &mut BTreeMap<DedupKey, ProfileCandidate>,
    tool: LocalTool,
    primary_root: Option<&HostPath>,
    secondary_root: Option<&HostPath>,
    subdir: &str,
) {
    for root in [primary_root, secondary_root].into_iter().flatten() {
        if let Ok(path) = HostPath::parse(&root.as_path().join(subdir))
            && dir_exists(fs, &path).await
        {
            insert_candidate(
                fs,
                by_key,
                tool,
                subdir.to_owned(),
                path,
                DiscoveryOrigin::HomeScan,
                false,
            )
            .await;
            break;
        }
    }
}

async fn insert_candidate(
    fs: &dyn FileSystem,
    by_key: &mut BTreeMap<DedupKey, ProfileCandidate>,
    tool: LocalTool,
    name: String,
    path: HostPath,
    origin: DiscoveryOrigin,
    active_in_env: bool,
) {
    let key = dedup_key(fs, &path).await;
    let entry = by_key.entry(key).or_insert_with(|| ProfileCandidate {
        tool,
        name,
        path,
        aliases: BTreeSet::new(),
        origins: Vec::new(),
        active_in_env: false,
        shell_injected: false,
        shell_model: None,
        shell_base_url: None,
    });
    if !entry.origins.contains(&origin) {
        entry.origins.push(origin);
    }
    if active_in_env {
        entry.active_in_env = true;
    }
}

async fn dedup_key(fs: &dyn FileSystem, path: &HostPath) -> DedupKey {
    if let Ok(Some(identity)) = fs.identity(path).await {
        return DedupKey::Identity(identity);
    }
    if let Ok(Some(canonical)) = fs.canonicalize(path).await {
        return DedupKey::Path(canonical.as_path().to_string_lossy().into_owned());
    }
    DedupKey::Path(path.as_path().to_string_lossy().into_owned())
}

async fn is_dir_entry(fs: &dyn FileSystem, parent: &HostPath, name: &str, kind: FileKind) -> bool {
    match kind {
        FileKind::Dir => true,
        FileKind::Symlink => {
            if let Ok(p) = HostPath::parse(&parent.as_path().join(name)) {
                matches!(fs.stat_following(&p).await, Ok(Some(FileKind::Dir)))
            } else {
                false
            }
        }
        _ => false,
    }
}

async fn dir_exists(fs: &dyn FileSystem, path: &HostPath) -> bool {
    matches!(fs.stat_following(path).await, Ok(Some(FileKind::Dir)))
}

fn env_dir(env: &EnvSnapshot, key: &str) -> Option<HostPath> {
    let name = EnvName::parse(key).ok()?;
    let raw = env.get(&name)?.trim();
    if raw.is_empty() {
        return None;
    }
    HostPath::parse(std::path::Path::new(raw)).ok()
}

fn basename_or(path: &HostPath, fallback: &str) -> String {
    path.as_path()
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

fn classify_home_entry(name: &str) -> Option<(LocalTool, String)> {
    if name == ".claude.json" {
        return None;
    }
    for (prefix, tool) in [
        (".claude", LocalTool::ClaudeCode),
        (".codex", LocalTool::Codex),
        (".pi", LocalTool::Pi),
        (".omp", LocalTool::Omp),
        (".grok", LocalTool::Grok),
        (".minimax", LocalTool::MiniMax),
        (".kimi", LocalTool::Kimi),
        (".cursor", LocalTool::Cursor),
    ] {
        if name == prefix {
            return Some((tool, "default".to_owned()));
        }
        if tool == LocalTool::Cursor || tool == LocalTool::Omp {
            continue;
        }
        if let Some(rest) = name.strip_prefix(prefix) {
            if let Some(stripped) = rest.strip_prefix('-') {
                if !stripped.is_empty() {
                    return Some((tool, stripped.to_owned()));
                }
            } else if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return Some((tool, name.trim_start_matches('.').to_owned()));
            }
        }
    }
    None
}
