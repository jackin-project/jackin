// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::path::Path;

use jackin_core::{
    CriticalWrite, EnvSnapshot, FileMode, FileSystem, HostPath, SecretBytes, Timestamp,
};
use jackin_testkit::{MemFs, MemoryVault};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, DATABASE_PATH, Email, EmailSource, UsageProvider,
};
use jackin_usage::local::{
    DiscoveryOrigin, LinkMatchKind, LocalAuthKind, LocalTool, scan_local_profiles,
};
use jackin_usage::view::local::{
    LocalReportFilter, linked_profiles_footer_lines, local_report, overview_rollup_lines,
};
use jackin_usage::view::render::{Ctx, plain};
use tempfile::TempDir;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: Timestamp = Timestamp(1_795_534_620);
const OFFSET: i32 = 0;

fn host(path: &str) -> Result<HostPath> {
    Ok(HostPath::parse(Path::new(path))?)
}

async fn write_mem(fs: &MemFs, path: &str, bytes: &[u8]) -> Result<()> {
    let p = host(path)?;
    if let Some(parent) = p.as_path().parent() {
        fs.create_dir_all(&HostPath::parse(parent)?).await?;
    }
    fs.write_new(&p, bytes, FileMode(0o600)).await?;
    Ok(())
}

fn sqlite_bytes(sql: &str) -> Result<Vec<u8>> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join("test.sqlite");
    let conn = rusqlite::Connection::open(&db_path)?;
    conn.execute_batch(sql)?;
    drop(conn);
    Ok(std::fs::read(&db_path)?)
}

fn env_with(pairs: &[(&str, &str)]) -> EnvSnapshot {
    EnvSnapshot::from_pairs(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    )
}

#[tokio::test]
async fn discovers_multi_profile_dirs_env_and_zshrc_aliases_without_secrets() -> Result<()> {
    let fs = MemFs::new();
    let home = host("/Users/tester")?;
    fs.create_dir_all(&home).await?;

    write_mem(
        &fs,
        "/Users/tester/.claude/stats-cache.json",
        br#"{"totalSessions": 12, "totalMessages": 80, "dailyActivity": [{"date": "2026-11-20"}], "dailyModelTokens": [{"date": "2026-11-20", "tokensByModel": {"claude-sonnet-4-5": 150000}}]}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude2/settings.json",
        br#"{"model": "claude-opus-4-5", "env": {"ANTHROPIC_BASE_URL": "https://api.moonshot.ai/anthropic", "ANTHROPIC_AUTH_TOKEN": "CANARY_ANTHROPIC_AUTH_TOKEN"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude-kimi/settings.json",
        br#"{"env": {"ANTHROPIC_BASE_URL": "https://api.moonshot.ai/v1"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.codex2/config.toml",
        b"model = \"gpt-5-codex\"\nmodel_provider = \"openai\"\n",
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.omp/profiles/work/agent/agent.db",
        &sqlite_bytes(
            "CREATE TABLE client_usage (requests INTEGER, input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER, cost_usd REAL, recorded_at INTEGER, provider TEXT, model TEXT);
             INSERT INTO client_usage VALUES (5, 1000, 500, 200, 0, 0.25, 1795500000, 'anthropic', 'claude-sonnet-4-5');
             CREATE TABLE model_usage (last_used_at INTEGER);
             INSERT INTO model_usage VALUES (1795500000);
             CREATE TABLE auth_credentials (provider TEXT, credential_type TEXT, data TEXT);
             INSERT INTO auth_credentials VALUES ('anthropic', 'api_key', 'CANARY_OMP_AUTH_DATA');",
        )?,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.pi-openrouter-muse/agent/settings.json",
        br#"{"defaultProvider": "openrouter", "defaultModel": "muse-1", "baseUrl": "https://openrouter.ai/api/v1"}"#,
    )
    .await?;

    write_mem(
        &fs,
        "/Users/tester/.zshrc",
        br#"
alias claude='CLAUDE_CONFIG_DIR=~/.claude claude'
alias claude2='CLAUDE_CONFIG_DIR=~/.claude2 ANTHROPIC_AUTH_TOKEN=op://Private/Kimi/key claude'
omp-work() {
  ANTHROPIC_API_KEY="$(op read op://Private/Claude/key)" omp --profile work
}
"#,
    )
    .await?;

    let env = env_with(&[("CLAUDE_CONFIG_DIR", "/Users/tester/.claude2")]);
    let inv = scan_local_profiles(&fs, &env, &home, NOW, OFFSET, None, false).await;

    let claude1 = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude")
        .ok_or("missing ~/.claude")?;
    assert_eq!(claude1.tool, LocalTool::ClaudeCode);
    assert_eq!(claude1.aliases, vec!["claude"]);
    assert_eq!(claude1.metrics.sessions_total, Some(12));
    assert_eq!(claude1.metrics.tokens_30d, Some(150_000));

    let claude2 = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude2")
        .ok_or("missing ~/.claude2")?;
    assert!(claude2.active_in_env);
    assert!(claude2.origins.contains(&DiscoveryOrigin::ActiveEnv));
    assert!(claude2.origins.contains(&DiscoveryOrigin::ShellAlias));
    assert_eq!(claude2.aliases, vec!["claude2"]);
    assert_eq!(claude2.routing.auth_kind, LocalAuthKind::ShellInjected);
    assert_eq!(claude2.routing.inferred_provider, Some(UsageProvider::Kimi));

    let omp_work = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.omp/profiles/work")
        .ok_or("missing ~/.omp/profiles/work")?;
    assert_eq!(omp_work.tool, LocalTool::Omp);
    assert_eq!(omp_work.aliases, vec!["omp-work"]);
    assert_eq!(omp_work.routing.auth_kind, LocalAuthKind::ShellInjected);
    assert_eq!(omp_work.metrics.tokens_30d, Some(1700));

    let debug_str = format!("{inv:?}");
    let json_str = serde_json::to_string(&inv)?;
    assert!(!debug_str.contains("CANARY_"));
    assert!(!json_str.contains("CANARY_"));
    assert!(!debug_str.contains("op://"));
    assert!(!json_str.contains("op://"));
    Ok(())
}

#[tokio::test]
async fn extracts_codex_and_opencode_and_skips_corrupt_files_and_a_cursor_directory() -> Result<()>
{
    let fs = MemFs::new();
    let home = host("/Users/tester")?;
    fs.create_dir_all(&home).await?;

    write_mem(
        &fs,
        "/Users/tester/.codex/state_5.sqlite",
        &sqlite_bytes(
            "CREATE TABLE threads (id TEXT, tokens_used INTEGER, updated_at INTEGER, model TEXT, model_provider TEXT);
             INSERT INTO threads VALUES ('t1', 42000, 1795500000, 'gpt-5-codex', 'openai');
             INSERT INTO threads VALUES ('t2', 8000, 1790000000, 'o3', 'openai');",
        )?,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.dotfiles/codex-auth.json",
        br#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"CANARY_OPENAI_KEY","tokens":{"access_token":"CANARY_ACCESS","refresh_token":"CANARY_REFRESH","id_token":"CANARY_ID","account_id":"acct_123"}}"#,
    )
    .await?;
    fs.link(
        &host("/Users/tester/.codex/auth.json")?,
        &host("/Users/tester/.dotfiles/codex-auth.json")?,
    );

    write_mem(
        &fs,
        "/Users/tester/.local/share/opencode/opencode.db",
        &sqlite_bytes(
            "CREATE TABLE session_v2 (id TEXT, tokens_input INTEGER, tokens_output INTEGER, tokens_reasoning INTEGER, tokens_cache_read INTEGER, tokens_cache_write INTEGER, cost REAL, time_updated INTEGER, model TEXT);
             INSERT INTO session_v2 VALUES ('s1', 5000, 2000, 1000, 500, 0, 0.42, 1795500000, 'claude-sonnet-4-5');
             CREATE TABLE session_message (id TEXT);
             INSERT INTO session_message VALUES ('m1'), ('m2');
             CREATE TABLE auth (provider TEXT, value TEXT);
             INSERT INTO auth VALUES ('opencode', 'CANARY_OPENCODE_CREDENTIAL_VALUE');",
        )?,
    )
    .await?;

    write_mem(
        &fs,
        "/Users/tester/.cursor/ai-tracking/ai-code-tracking.db",
        &sqlite_bytes(
            "CREATE TABLE conversation_summaries (id TEXT, updatedAt INTEGER, model TEXT);
             INSERT INTO conversation_summaries VALUES ('c1', 1795500000, 'claude-4-sonnet');
             CREATE TABLE ai_code_hashes (requestId TEXT);
             INSERT INTO ai_code_hashes VALUES ('r1'), ('r2');",
        )?,
    )
    .await?;

    write_mem(
        &fs,
        "/Users/tester/.claude-corrupt/.claude.json",
        b"{not valid json",
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude-corrupt/stats-cache.json",
        b"{corrupt",
    )
    .await?;

    let inv = scan_local_profiles(
        &fs,
        &EnvSnapshot::default(),
        &home,
        NOW,
        OFFSET,
        None,
        false,
    )
    .await;

    let codex = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.codex")
        .ok_or("missing ~/.codex")?;
    assert_eq!(codex.routing.auth_kind, LocalAuthKind::OAuthSubscription);
    assert_eq!(codex.metrics.sessions_total, Some(2));
    assert_eq!(codex.metrics.tokens_total, Some(50_000));
    assert_eq!(codex.metrics.tokens_30d, Some(42_000));

    let opencode = inv
        .profiles
        .iter()
        .find(|p| p.tool == LocalTool::OpenCode)
        .ok_or("missing opencode")?;
    assert_eq!(opencode.metrics.sessions_total, Some(1));
    assert_eq!(opencode.metrics.messages_total, Some(2));
    assert_eq!(opencode.metrics.tokens_30d, Some(8500));

    assert!(
        inv.profiles.iter().all(|p| p.display_path != "~/.cursor"),
        "a left over Cursor directory is not a profile"
    );

    let corrupt = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude-corrupt")
        .ok_or("missing ~/.claude-corrupt")?;
    assert_eq!(corrupt.metrics.sessions_total, None);

    let json_str = serde_json::to_string(&inv)?;
    assert!(!json_str.contains("CANARY_"));
    Ok(())
}

#[tokio::test]
async fn links_profiles_to_registry_accounts_and_renders_reports_without_leaking_email()
-> Result<()> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join(DATABASE_PATH);
    let mut reg = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
    let write = CriticalWrite::begin();
    let secret = SecretBytes::new(b"{}".to_vec());
    let claude_acct_id = reg.add(
        &write,
        UsageProvider::Claude,
        None,
        "work-claude",
        &CandidateIdentity::OAuth(Some("alice@example.com".to_owned())),
        &secret,
    )?;
    let _kimi_acct_id = reg.add(
        &write,
        UsageProvider::Kimi,
        None,
        "kimi-team",
        &CandidateIdentity::OAuth(Some("kimi-1".to_owned())),
        &secret,
    )?;

    let fs = MemFs::new();
    let home = host("/Users/tester")?;
    fs.create_dir_all(&home).await?;

    write_mem(
        &fs,
        "/Users/tester/.claude/.claude.json",
        br#"{"oauthAccount":{"accountUuid":"u-1","organizationUuid":"o-1","emailAddress":"ALICE@example.com"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude/stats-cache.json",
        br#"{"totalSessions": 10, "dailyModelTokens": [{"date": "2026-11-20", "tokensByModel": {"claude-sonnet-4-5": 250000}}]}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude-kimi/settings.json",
        br#"{"env": {"ANTHROPIC_BASE_URL": "https://api.moonshot.ai/anthropic"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.pi-dormant/settings.json",
        br#"{"defaultModel": "gpt-4o"}"#,
    )
    .await?;

    let inv = scan_local_profiles(
        &fs,
        &EnvSnapshot::default(),
        &home,
        NOW,
        OFFSET,
        Some(&reg),
        false,
    )
    .await;

    let claude = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude")
        .ok_or("missing ~/.claude")?;
    let linked_claude = claude.linked.as_ref().ok_or("expected claude link")?;
    assert_eq!(linked_claude.account_id, claude_acct_id);
    assert_eq!(linked_claude.match_kind, LinkMatchKind::Email);
    assert_eq!(linked_claude.label, "no email · work-claude");

    let kimi = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude-kimi")
        .ok_or("missing ~/.claude-kimi")?;
    assert!(kimi.linked.is_none());

    let json_str = serde_json::to_string(&inv)?;
    assert!(!json_str.contains("alice@example.com"));
    assert!(!json_str.contains("ALICE@example.com"));

    let ctx = Ctx::new(120);
    let rollup = plain(&overview_rollup_lines(&inv, &ctx));
    assert!(rollup.contains("Local profiles"));
    assert!(rollup.contains("3 discovered"));
    assert!(rollup.contains("jackin usage local"));

    let footer = plain(&linked_profiles_footer_lines(&inv, claude_acct_id, &ctx));
    assert!(footer.contains("local profiles ~/.claude"));
    assert!(footer.contains("10 sessions"));

    let collapsed = plain(&local_report(&inv, &LocalReportFilter::default(), &ctx));
    assert!(collapsed.contains("Claude Code"));
    assert!(collapsed.contains("+1 dormant profile: ~/.claude-kimi"));
    assert!(collapsed.contains("--all to expand"));

    let expanded = plain(&local_report(
        &inv,
        &LocalReportFilter {
            all: true,
            ..Default::default()
        },
        &ctx,
    ));
    assert!(expanded.contains("~/.claude-kimi"));
    assert!(!expanded.contains("--all to expand"));

    let concealed = scan_local_profiles(
        &fs,
        &EnvSnapshot::default(),
        &home,
        NOW,
        OFFSET,
        Some(&reg),
        true,
    )
    .await;
    let concealed_claude = concealed
        .profiles
        .iter()
        .find(|p| p.tool == LocalTool::ClaudeCode && p.linked.is_some())
        .ok_or("missing concealed claude profile")?;
    assert!(!concealed_claude.display_path.contains(".claude"));
    assert_ne!(
        concealed_claude.linked.as_ref().map(|l| l.label.as_str()),
        Some("work-claude")
    );
    Ok(())
}

#[tokio::test]
async fn rejects_cross_provider_email_collision_and_clears_oauth_hints_on_custom_base_url()
-> Result<()> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join(DATABASE_PATH);
    let mut reg = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
    let write = CriticalWrite::begin();
    let secret = SecretBytes::new(b"{}".to_vec());
    let claude_id = reg.add(
        &write,
        UsageProvider::Claude,
        None,
        "claude-main",
        &CandidateIdentity::OAuth(Some("alice@example.com".to_owned())),
        &secret,
    )?;
    let _chatgpt_id = reg.add(
        &write,
        UsageProvider::ChatGpt,
        None,
        "codex-main",
        &CandidateIdentity::OAuth(Some("alice@example.com".to_owned())),
        &secret,
    )?;
    let _kimi_id = reg.add(
        &write,
        UsageProvider::Kimi,
        None,
        "kimi-main",
        &CandidateIdentity::OAuth(Some("kimi-user".to_owned())),
        &secret,
    )?;

    let fs = MemFs::new();
    let home = host("/Users/tester")?;
    fs.create_dir_all(&home).await?;

    write_mem(
        &fs,
        "/Users/tester/.claude/.claude.json",
        br#"{"oauthAccount":{"emailAddress":"alice@example.com"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude-kimi/.claude.json",
        br#"{"oauthAccount":{"emailAddress":"alice@example.com"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude-kimi/settings.json",
        br#"{"env":{"ANTHROPIC_BASE_URL":"https://api.moonshot.ai/anthropic"}}"#,
    )
    .await?;

    let inv = scan_local_profiles(
        &fs,
        &EnvSnapshot::default(),
        &home,
        NOW,
        OFFSET,
        Some(&reg),
        false,
    )
    .await;

    let claude = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude")
        .ok_or("missing ~/.claude")?;
    assert_eq!(
        claude.linked.as_ref().map(|l| l.account_id),
        Some(claude_id)
    );

    let claude_kimi = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude-kimi")
        .ok_or("missing ~/.claude-kimi")?;
    assert!(claude_kimi.linked.is_none());

    let concealed = scan_local_profiles(
        &fs,
        &EnvSnapshot::default(),
        &home,
        NOW,
        OFFSET,
        Some(&reg),
        true,
    )
    .await;
    for p in &concealed.profiles {
        assert!(!p.display_path.contains("kimi"));
        assert!(!p.name.contains("kimi"));
        assert!(p.aliases.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn clamps_today_claude_activity_handles_ms_epochs_sanitizes_ansi_and_blocks_omp_traversal()
-> Result<()> {
    let fs = MemFs::new();
    let home = host("/Users/tester")?;
    fs.create_dir_all(&home).await?;

    let early_today = Timestamp(1_795_161_600);
    write_mem(
        &fs,
        "/Users/tester/.claude/stats-cache.json",
        br#"{"totalSessions": 1, "dailyActivity": [{"date": "2026-11-20"}], "dailyModelTokens": [{"date": "2026-11-20", "tokensByModel": {"\u001b[31mclaude-sonnet\u001b[0m": 500}}], "modelUsage": {"claude-sonnet": {"inputTokens": 999999, "outputTokens": 1, "costUSD": 42.0}}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.codex/state_5.sqlite",
        &sqlite_bytes(
            "CREATE TABLE threads (id TEXT, tokens_used INTEGER, updated_at INTEGER, model TEXT, model_provider TEXT);
             INSERT INTO threads VALUES ('old', 9000, 1700000000000, 'o1', 'openai');",
        )?,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.codex-corrupt/state_1.sqlite",
        b"not a sqlite database",
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.omp-custom/profiles/team/agent/agent.db",
        &sqlite_bytes(
            "CREATE TABLE client_usage (requests INTEGER, input_tokens INTEGER, output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER, cost_usd REAL, recorded_at INTEGER, provider TEXT, model TEXT);
             INSERT INTO client_usage VALUES (2, 100, 50, 0, 0, 0.01, 1700000000000, 'anthropic', 'claude');",
        )?,
    )
    .await?;
    write_mem(&fs, "/Users/tester/.claude-work/settings.json", b"{}").await?;
    write_mem(&fs, "/Users/tester/outside/settings.json", b"{}").await?;
    write_mem(
        &fs,
        "/Users/tester/.zshrc",
        br"
alias work='CLAUDE_CONFIG_DIR=${HOME}/.claude-work claude'
alias evil='omp --profile /Users/tester/outside'
alias evil2='omp --profile ../outside'
",
    )
    .await?;

    let env = env_with(&[("OMP_HOME", "/Users/tester/.omp-custom")]);
    let inv = scan_local_profiles(&fs, &env, &home, early_today, 0, None, false).await;

    let claude = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude")
        .ok_or("missing ~/.claude")?;
    assert_eq!(claude.metrics.last_active, Some(early_today));
    assert!(claude.metrics.breakdown_30d.is_none());
    assert!(claude.metrics.cost_30d_usd.is_none());
    assert!(
        claude
            .metrics
            .top_models
            .iter()
            .all(|(m, _)| !m.contains('\u{1b}'))
    );

    let codex = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.codex")
        .ok_or("missing ~/.codex")?;
    assert_eq!(codex.metrics.tokens_total, Some(9000));
    assert_eq!(codex.metrics.tokens_30d, Some(0));

    let omp_team = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.omp-custom/profiles/team")
        .ok_or("missing ~/.omp-custom/profiles/team")?;
    assert!(omp_team.active_in_env);
    assert_eq!(omp_team.metrics.tokens_30d, Some(0));

    let work = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude-work")
        .ok_or("missing ~/.claude-work")?;
    assert_eq!(work.aliases, vec!["work"]);

    assert!(
        !inv.profiles
            .iter()
            .any(|p| p.display_path.contains("outside"))
    );
    Ok(())
}

#[tokio::test]
async fn strict_linking_matches_composite_identities_and_api_key_fingerprints_without_forcing()
-> Result<()> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join(DATABASE_PATH);
    let mut reg = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
    let write = CriticalWrite::begin();
    let secret = SecretBytes::new(b"{}".to_vec());
    let kimi_key = jackin_core::Secret::new("sk-kimi-secret-123".to_owned());

    let claude_acct_id = reg.add(
        &write,
        UsageProvider::Claude,
        None,
        "Claude Account",
        &CandidateIdentity::OAuth(Some("acct-uuid-1/org-uuid-1".to_owned())),
        &secret,
    )?;
    let codex_acct_id = reg.add(
        &write,
        UsageProvider::ChatGpt,
        None,
        "ChatGPT Account",
        &CandidateIdentity::OAuth(Some("chatgpt-acct-9/dev@example.com".to_owned())),
        &secret,
    )?;
    let kimi_acct_id = reg.add(
        &write,
        UsageProvider::Kimi,
        None,
        "Kimi Code",
        &CandidateIdentity::api_key(&kimi_key),
        &secret,
    )?;
    let zai_acct_id = reg.add(
        &write,
        UsageProvider::Zai,
        None,
        "Z.AI Account",
        &CandidateIdentity::api_key(&jackin_core::Secret::new("zai-secret-other".to_owned())),
        &secret,
    )?;
    let _ = zai_acct_id;

    let fs = MemFs::new();
    let home = host("/Users/tester")?;
    fs.create_dir_all(&home).await?;

    write_mem(
        &fs,
        "/Users/tester/.claude/.claude.json",
        br#"{"oauthAccount":{"accountUuid":"acct-uuid-1","organizationUuid":"org-uuid-1"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.codex/auth.json",
        br#"{"auth_mode":"chatgpt","tokens":{"account_id":"chatgpt-acct-9"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude-kimi/settings.json",
        br#"{"env":{"ANTHROPIC_BASE_URL":"https://api.moonshot.ai/anthropic","ANTHROPIC_AUTH_TOKEN":"sk-kimi-secret-123"}}"#,
    )
    .await?;
    write_mem(
        &fs,
        "/Users/tester/.claude-zai/settings.json",
        br#"{"env":{"ANTHROPIC_BASE_URL":"https://api.z.ai/api/anthropic","ANTHROPIC_AUTH_TOKEN":"zai-wrong-key"}}"#,
    )
    .await?;

    let inv = scan_local_profiles(
        &fs,
        &EnvSnapshot::default(),
        &home,
        NOW,
        OFFSET,
        Some(&reg),
        false,
    )
    .await;

    let claude = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude")
        .ok_or("missing ~/.claude")?;
    assert_eq!(
        claude.linked.as_ref().map(|l| (l.account_id, l.match_kind)),
        Some((claude_acct_id, LinkMatchKind::AccountId))
    );

    let codex = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.codex")
        .ok_or("missing ~/.codex")?;
    assert_eq!(
        codex.linked.as_ref().map(|l| (l.account_id, l.match_kind)),
        Some((codex_acct_id, LinkMatchKind::AccountId))
    );

    let kimi = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude-kimi")
        .ok_or("missing ~/.claude-kimi")?;
    assert_eq!(
        kimi.linked.as_ref().map(|l| (l.account_id, l.match_kind)),
        Some((kimi_acct_id, LinkMatchKind::ApiKey))
    );

    let zai = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.claude-zai")
        .ok_or("missing ~/.claude-zai")?;
    assert!(zai.linked.is_none());

    let json_str = serde_json::to_string(&inv)?;
    assert!(!json_str.contains("sk-kimi-secret-123"));
    assert!(!json_str.contains("zai-wrong-key"));
    Ok(())
}

#[tokio::test]
async fn linking_preserves_email_match_when_account_label_matches_own_email() -> Result<()> {
    let dir = TempDir::new()?;
    let db_path = dir.path().join(DATABASE_PATH);
    let mut reg = AccountRegistry::with_vault(&db_path, MemoryVault::shared())?;
    let write = CriticalWrite::begin();
    let secret = SecretBytes::new(b"{}".to_vec());

    let email = Email::parse("dev@example.com").ok_or("valid email")?;
    let codex_id = reg.add(
        &write,
        UsageProvider::ChatGpt,
        Some((&email, EmailSource::Provider)),
        "dev@example.com",
        &CandidateIdentity::OAuth(Some("chatgpt-acct-9/dev@example.com".to_owned())),
        &secret,
    )?;

    let fs = MemFs::new();
    let home = host("/Users/tester")?;
    fs.create_dir_all(&home).await?;
    let header = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        br#"{"alg":"none"}"#,
    );
    let payload = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        br#"{"email":"dev@example.com"}"#,
    );
    let auth_json =
        format!(r#"{{"auth_mode":"chatgpt","tokens":{{"id_token":"{header}.{payload}.sig"}}}}"#);
    write_mem(&fs, "/Users/tester/.codex/auth.json", auth_json.as_bytes()).await?;

    let inv = scan_local_profiles(
        &fs,
        &EnvSnapshot::default(),
        &home,
        NOW,
        OFFSET,
        Some(&reg),
        false,
    )
    .await;
    let codex = inv
        .profiles
        .iter()
        .find(|p| p.display_path == "~/.codex")
        .ok_or("missing ~/.codex")?;
    assert_eq!(
        codex.linked.as_ref().map(|l| (l.account_id, l.match_kind)),
        Some((codex_id, LinkMatchKind::Email))
    );
    Ok(())
}
