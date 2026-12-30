// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

pub mod claude;
pub mod codex;
pub mod discover;
pub mod grok;
pub mod link;
pub mod omp;
pub mod opencode;
pub mod other;
pub mod pi;
pub mod zsh;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::stream::{self, StreamExt};
use jackin_core::{
    EnvSnapshot, FileSystem, HostPath, RepoPath, STORE_LENGTH_LIMIT, STORE_PRAGMAS,
    STORE_QUERY_DEADLINE, STORE_QUERY_STEP, StoreImage, Timestamp, run_bounded,
};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use crate::accounts::{AccountRegistry, UsageProvider};

const MAX_PROFILES: usize = 256;
const PROFILE_CONCURRENCY: usize = 8;
const PROFILE_DEADLINE: Duration = Duration::from_secs(2);
const MAX_CONFIG_BYTES: usize = 512 * 1024;
const SECONDS_PER_DAY: i64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LocalTool {
    ClaudeCode,
    Codex,
    Omp,
    Pi,
    OpenCode,
    Grok,
    Kimi,
    MiniMax,
    Amp,
}

impl LocalTool {
    pub const ALL: [Self; 9] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::Omp,
        Self::Pi,
        Self::OpenCode,
        Self::Grok,
        Self::Kimi,
        Self::MiniMax,
        Self::Amp,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Omp => "omp",
            Self::Pi => "pi",
            Self::OpenCode => "opencode",
            Self::Grok => "grok",
            Self::Kimi => "kimi",
            Self::MiniMax => "minimax",
            Self::Amp => "amp",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Omp => "OMP",
            Self::Pi => "Pi",
            Self::OpenCode => "OpenCode",
            Self::Grok => "Grok",
            Self::Kimi => "Kimi",
            Self::MiniMax => "MiniMax",
            Self::Amp => "Amp",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "claude" | "claude-code" | "claudecode" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "omp" => Some(Self::Omp),
            "pi" => Some(Self::Pi),
            "opencode" | "open-code" => Some(Self::OpenCode),
            "grok" => Some(Self::Grok),
            "kimi" => Some(Self::Kimi),
            "minimax" | "mini-max" => Some(Self::MiniMax),
            "amp" => Some(Self::Amp),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiscoveryOrigin {
    HomeScan,
    ActiveEnv,
    ShellAlias,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LocalAuthKind {
    OAuthSubscription,
    ApiKey,
    CustomEndpoint,
    ShellInjected,
    Unauthenticated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalRouting {
    pub auth_kind: LocalAuthKind,
    pub inferred_provider: Option<UsageProvider>,
    pub endpoint_host: Option<String>,
    pub default_model: Option<String>,
    pub region: Option<String>,
}

impl Default for LocalRouting {
    fn default() -> Self {
        Self {
            auth_kind: LocalAuthKind::Unauthenticated,
            inferred_provider: None,
            endpoint_host: None,
            default_model: None,
            region: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalTokenBreakdown {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalMetrics {
    pub sessions_total: Option<u64>,
    pub messages_total: Option<u64>,
    pub tokens_today: Option<u64>,
    pub tokens_7d: Option<u64>,
    pub tokens_30d: Option<u64>,
    pub tokens_total: Option<u64>,
    pub breakdown_30d: Option<LocalTokenBreakdown>,
    pub cost_30d_usd: Option<f64>,
    pub top_models: Vec<(String, u64)>,
    pub last_active: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedAccount {
    pub account_id: Uuid,
    pub provider: UsageProvider,
    pub label: String,
    pub match_kind: LinkMatchKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkMatchKind {
    AccountId,
    Email,
    OrgId,
    ApiKey,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalProfile {
    pub id: String,
    pub tool: LocalTool,
    pub name: String,
    pub display_path: String,
    pub aliases: Vec<String>,
    pub origins: Vec<DiscoveryOrigin>,
    pub active_in_env: bool,
    pub routing: LocalRouting,
    pub metrics: LocalMetrics,
    pub linked: Option<LinkedAccount>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalInventory {
    pub generated_at: Timestamp,
    pub profiles: Vec<LocalProfile>,
}

impl Default for LocalInventory {
    fn default() -> Self {
        Self {
            generated_at: Timestamp(0),
            profiles: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct LinkHints {
    pub account_id: Option<String>,
    pub org_id: Option<String>,
    pub email: Option<String>,
    pub key_fingerprint: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ExtractedProfile {
    pub routing: LocalRouting,
    pub metrics: LocalMetrics,
    pub hints: LinkHints,
}

#[derive(Clone, Debug)]
pub(super) struct ProfileCandidate {
    pub tool: LocalTool,
    pub name: String,
    pub path: HostPath,
    pub aliases: BTreeSet<String>,
    pub origins: Vec<DiscoveryOrigin>,
    pub active_in_env: bool,
    pub shell_injected: bool,
    pub shell_model: Option<String>,
    pub shell_base_url: Option<String>,
}

pub fn scan_local_profiles<'a>(
    fs: &'a dyn FileSystem,
    env: &'a EnvSnapshot,
    home: &'a HostPath,
    now: Timestamp,
    utc_offset_secs: i32,
    registry: Option<&AccountRegistry>,
    conceal_names: bool,
) -> impl Future<Output = LocalInventory> + Send + 'a {
    let link_index = link::LinkIndex::build(registry, conceal_names);
    async move {
        let candidates = discover::discover_candidates(fs, env, home).await;
        let mut profiles: Vec<LocalProfile> =
            stream::iter(candidates.into_iter().take(MAX_PROFILES))
                .map(|candidate| {
                    let link_index = &link_index;
                    async move {
                        let extracted = tokio::time::timeout(
                            PROFILE_DEADLINE,
                            extract_candidate(fs, &candidate, now, utc_offset_secs),
                        )
                        .await
                        .unwrap_or_default();
                        build_profile(candidate, extracted, home, link_index)
                    }
                })
                .buffer_unordered(PROFILE_CONCURRENCY)
                .collect()
                .await;
        profiles.sort_by(|a, b| {
            a.tool
                .cmp(&b.tool)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.display_path.cmp(&b.display_path))
        });
        if conceal_names {
            for (idx, profile) in profiles.iter_mut().enumerate() {
                let num = idx + 1;
                profile.name = format!("profile-{num}");
                profile.display_path = format!("~/{} #{num}", profile.tool.as_str());
                profile.id = format!("{}:{}", profile.tool.as_str(), profile.name);
                profile.aliases.clear();
            }
        }
        LocalInventory {
            generated_at: now,
            profiles,
        }
    }
}

async fn extract_candidate(
    fs: &dyn FileSystem,
    candidate: &ProfileCandidate,
    now: Timestamp,
    utc_offset_secs: i32,
) -> ExtractedProfile {
    let mut extracted = match candidate.tool {
        LocalTool::ClaudeCode => claude::extract(fs, &candidate.path, now, utc_offset_secs).await,
        LocalTool::Codex => codex::extract(fs, &candidate.path, now, utc_offset_secs).await,
        LocalTool::Omp => omp::extract(fs, &candidate.path, now, utc_offset_secs).await,
        LocalTool::OpenCode => opencode::extract(fs, &candidate.path, now, utc_offset_secs).await,
        LocalTool::Grok => grok::extract(fs, &candidate.path, now, utc_offset_secs).await,
        LocalTool::Pi => pi::extract(fs, &candidate.path).await,
        LocalTool::Kimi | LocalTool::MiniMax | LocalTool::Amp => {
            other::extract(fs, candidate.tool, &candidate.path).await
        }
    };
    if candidate.shell_injected {
        extracted.routing.auth_kind = LocalAuthKind::ShellInjected;
    }
    if extracted.routing.default_model.is_none() {
        extracted.routing.default_model = candidate.shell_model.clone();
    }
    if extracted.routing.endpoint_host.is_none()
        && let Some(raw_url) = candidate.shell_base_url.as_deref()
        && let Some((host, provider)) = classify_endpoint_url(raw_url)
    {
        extracted.routing.endpoint_host = Some(host);
        if let Some(prov) = provider {
            if candidate.tool == LocalTool::ClaudeCode && prov != UsageProvider::Claude {
                extracted.hints = LinkHints::default();
            }
            extracted.routing.inferred_provider = Some(prov);
        }
        if matches!(extracted.routing.auth_kind, LocalAuthKind::Unauthenticated) {
            extracted.routing.auth_kind = LocalAuthKind::CustomEndpoint;
        }
    }
    extracted
}

fn build_profile(
    candidate: ProfileCandidate,
    mut extracted: ExtractedProfile,
    home: &HostPath,
    link_index: &link::LinkIndex,
) -> LocalProfile {
    let display_path = jackin_core::plain(format_display_path(&candidate.path, home));
    let name = jackin_core::plain(&candidate.name);
    let id = format!("{}:{display_path}", candidate.tool.as_str());
    let linked = link_index.resolve(&extracted.hints, extracted.routing.inferred_provider);
    extracted.routing.endpoint_host = extracted
        .routing
        .endpoint_host
        .map(|s| jackin_core::plain(&s));
    extracted.routing.default_model = extracted
        .routing
        .default_model
        .map(|s| jackin_core::plain(&s));
    extracted.routing.region = extracted.routing.region.map(|s| jackin_core::plain(&s));
    extracted.metrics.top_models = extracted
        .metrics
        .top_models
        .into_iter()
        .map(|(m, c)| (jackin_core::plain(&m), c))
        .collect();
    let mut origins = candidate.origins;
    origins.sort_by_key(|origin| match origin {
        DiscoveryOrigin::ActiveEnv => 0,
        DiscoveryOrigin::ShellAlias => 1,
        DiscoveryOrigin::HomeScan => 2,
    });
    origins.dedup();
    LocalProfile {
        id,
        tool: candidate.tool,
        name,
        display_path,
        aliases: candidate
            .aliases
            .into_iter()
            .map(|a| jackin_core::plain(&a))
            .collect(),
        origins,
        active_in_env: candidate.active_in_env,
        routing: extracted.routing,
        metrics: extracted.metrics,
        linked,
    }
}

pub(super) fn format_display_path(path: &HostPath, home: &HostPath) -> String {
    let raw = path.as_path();
    let home_raw = home.as_path();
    if raw == home_raw {
        return "~".to_owned();
    }
    if let Ok(rel) = raw.strip_prefix(home_raw) {
        let rel_str = rel.to_string_lossy();
        if rel_str.is_empty() {
            return "~".to_owned();
        }
        return format!("~/{rel_str}");
    }
    raw.to_string_lossy().into_owned()
}

pub(super) fn classify_endpoint_url(raw: &str) -> Option<(String, Option<UsageProvider>)> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let provider = classify_host(&host);
    Some((host, provider))
}

pub(super) fn classify_host(host: &str) -> Option<UsageProvider> {
    let lower = host.to_ascii_lowercase();
    if lower == "api.moonshot.ai" || lower.ends_with(".moonshot.ai") || lower == "api.kimi.com" {
        Some(UsageProvider::Kimi)
    } else if lower == "api.z.ai" || lower.ends_with(".z.ai") || lower == "open.bigmodel.cn" {
        Some(UsageProvider::Zai)
    } else if lower == "api.minimax.io"
        || lower.ends_with(".minimax.io")
        || lower == "api.minimaxi.com"
    {
        Some(UsageProvider::MiniMax)
    } else if lower == "api.xiaomimimo.com" || lower.ends_with(".xiaomimimo.com") {
        Some(UsageProvider::Mimo)
    } else if lower == "openrouter.ai" || lower.ends_with(".openrouter.ai") {
        Some(UsageProvider::OpenRouter)
    } else if lower == "api.inference.boundless.network"
        || lower == "api.eu.inference.boundless.network"
        || lower.ends_with(".inference.boundless.network")
    {
        Some(UsageProvider::Boundless)
    } else if lower == "api.anthropic.com" {
        Some(UsageProvider::Claude)
    } else if lower == "api.openai.com" || lower == "chatgpt.com" {
        Some(UsageProvider::ChatGpt)
    } else if lower == "api.x.ai" || lower.ends_with(".x.ai") {
        Some(UsageProvider::Grok)
    } else {
        None
    }
}

pub(super) fn classify_provider_name(name: &str) -> Option<UsageProvider> {
    match name.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => Some(UsageProvider::Claude),
        "openai" | "codex" | "chatgpt" => Some(UsageProvider::ChatGpt),
        "kimi" | "moonshot" | "kimi-for-coding" => Some(UsageProvider::Kimi),
        "zai" | "z.ai" | "z-ai" | "zhipu" => Some(UsageProvider::Zai),
        "minimax" => Some(UsageProvider::MiniMax),
        "mimo" => Some(UsageProvider::Mimo),
        "openrouter" => Some(UsageProvider::OpenRouter),
        "boundless" => Some(UsageProvider::Boundless),
        "opencode" => Some(UsageProvider::OpenCode),
        "grok" | "xai" => Some(UsageProvider::Grok),
        "muse" => Some(UsageProvider::Muse),
        "antigravity" | "google" => Some(UsageProvider::Antigravity),
        _ => None,
    }
}

pub(super) async fn read_regular_text(
    fs: &dyn FileSystem,
    dir: &HostPath,
    file_name: &str,
) -> Option<String> {
    let joined = HostPath::parse(&dir.as_path().join(file_name)).ok()?;
    let target = fs.canonicalize(&joined).await.ok()??;
    let parent = HostPath::parse(target.as_path().parent()?).ok()?;
    let name = target.as_path().file_name()?.to_str()?;
    let repo_path = RepoPath::parse(name).ok()?;
    let result = fs
        .read_regular(&parent, &repo_path, MAX_CONFIG_BYTES)
        .await
        .ok()?;
    let regular = result.ok()?;
    if regular.bytes.len() > MAX_CONFIG_BYTES {
        return None;
    }
    String::from_utf8(regular.bytes).ok()
}

pub(super) fn day_windows(now: Timestamp, utc_offset_secs: i32) -> (i64, i64, i64) {
    let local_secs = now.0.saturating_add(i64::from(utc_offset_secs));
    let start_of_today_local = local_secs.div_euclid(SECONDS_PER_DAY) * SECONDS_PER_DAY;
    let today_start = start_of_today_local.saturating_sub(i64::from(utc_offset_secs));
    let week_start = now.0.saturating_sub(7 * SECONDS_PER_DAY);
    let month_start = now.0.saturating_sub(30 * SECONDS_PER_DAY);
    (today_start, week_start, month_start)
}

pub(super) fn top_models_from_map(counts: BTreeMap<String, u64>) -> Vec<(String, u64)> {
    let mut items: Vec<(String, u64)> = counts.into_iter().filter(|(_, v)| *v > 0).collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items.truncate(5);
    items
}

pub(super) async fn query_image<T, Work>(image: StoreImage, work: Work) -> Option<T>
where
    T: Send + 'static,
    Work: FnOnce(&rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static,
{
    let connection = rusqlite::Connection::open_in_memory().ok()?;
    connection.execute_batch(STORE_PRAGMAS).ok()?;
    connection
        .set_limit(
            rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
            STORE_LENGTH_LIMIT,
        )
        .ok()?;
    let done = run_bounded(STORE_QUERY_DEADLINE, move |mut budget| {
        let mut connection = connection;
        connection.progress_handler(STORE_QUERY_STEP, Some(move || budget.spent()))?;
        let mut image = image;
        let length = image.as_slice().len();
        connection.deserialize_read_exact(
            "main",
            std::io::Cursor::new(image.as_slice()),
            length,
            true,
        )?;
        image.wipe();
        connection.authorizer(Some(store_policy))?;
        work(&connection)
    })
    .await;
    done.ok().and_then(Result::ok)
}

fn store_policy(context: AuthContext<'_>) -> Authorization {
    match context.action {
        AuthAction::Select | AuthAction::Function { .. } | AuthAction::Read { .. }
            if context.accessor.is_none() =>
        {
            Authorization::Allow
        }
        _ => Authorization::Deny,
    }
}

pub(super) fn is_plain_table(connection: &rusqlite::Connection, name: &str) -> bool {
    connection
        .query_row(
            "SELECT type, sql FROM sqlite_schema WHERE name = ?1 COLLATE NOCASE",
            [name],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .is_ok_and(|(kind, sql)| {
            kind == "table"
                && !sql.is_some_and(|sql| {
                    sql.trim_start()
                        .to_ascii_uppercase()
                        .starts_with("CREATE VIRTUAL")
                })
        })
}

pub(super) fn parse_rfc3339_or_epoch(raw: &str) -> Option<Timestamp> {
    let trimmed = raw.trim();
    if let Ok(num) = trimmed.parse::<i64>() {
        return Some(Timestamp(if num > 1_000_000_000_000 {
            num / 1000
        } else {
            num
        }));
    }
    time::OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|dt| Timestamp(dt.unix_timestamp()))
}

pub(super) fn normalize_epoch(raw: i64) -> Timestamp {
    if raw > 1_000_000_000_000 {
        Timestamp(raw / 1000)
    } else {
        Timestamp(raw)
    }
}

pub(super) fn fingerprint_secret(secret: &str) -> Option<String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(URL_SAFE_NO_PAD.encode(Sha256::digest(trimmed.as_bytes())))
}

pub(super) fn jwt_email(token: &str) -> Option<String> {
    let claims = crate::grants::claims(token.trim())?;
    crate::grants::field(&claims, "/email")
}
