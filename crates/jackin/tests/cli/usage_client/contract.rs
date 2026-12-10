// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use jackin_testkit::seed_usage_profile;
use jackin_usage::accounts::DATABASE_PATH;
use jackin_usage_client::{
    AccountId, CancellationToken, ClientConfig, ClientError, Install, InstallSource, Label,
    ProviderId, RefreshScope, SUPPORTED_SCHEMA, TerminalAction, check, locate, read_details,
    read_overview, refresh, terminal_script,
};
use uuid::Uuid;

use super::{jackin, subdir};

const ACCOUNT: Uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);

fn sandboxed(root: &Path) -> PathBuf {
    let home = subdir(root, "home");
    let bin = subdir(root, "bin");
    let path = bin.join("jackin");
    let body = format!(
        "#!/bin/sh\nexec /usr/bin/env -i PATH=/usr/bin:/bin HOME='{home}' /bin/sh -c '\
[ -n \"$1\" ] && export XDG_CONFIG_HOME=\"$1\"; \
[ -n \"$2\" ] && export XDG_CACHE_HOME=\"$2\"; \
shift 2; exec \"$@\"' sh \"${{XDG_CONFIG_HOME-}}\" \"${{XDG_CACHE_HOME-}}\" '{real}' \"$@\"\n",
        home = home.display(),
        real = jackin().display(),
    );
    std::fs::write(&path, body).expect("write wrapper");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

fn config(root: &Path) -> ClientConfig {
    ClientConfig {
        binary_override: Some(sandboxed(root)),
        xdg_config_home: Some(root.join("config")),
        xdg_cache_home: Some(root.join("cache")),
    }
}

async fn installed(config: &ClientConfig) -> Install {
    locate(config, &CancellationToken::new())
        .await
        .expect("the built jackin matches the version line the client expects")
}

fn rejected(error: ClientError) -> String {
    let ClientError::Rejected { stderr } = error else {
        panic!("expected Rejected, got {error:?}");
    };
    stderr
}

#[tokio::test]
async fn the_client_locates_the_built_binary_and_reads_an_empty_overview() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let install = installed(&config).await;
    assert_eq!(install.source(), InstallSource::Override);
    assert!(!install.version().is_empty());
    let snapshot = read_overview(&install, &config, &CancellationToken::new())
        .await
        .expect("usage --json exits 4 with a schema 3 document");
    assert!(!snapshot.has_usage);
    assert!(snapshot.accounts.is_empty());
    assert!(!snapshot.providers.is_empty());
}

#[tokio::test]
async fn the_xdg_directories_of_the_config_reach_the_binary_through_the_public_reads() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let database = root.path().join("config/jackin").join(DATABASE_PATH);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock");
    let seeded = seed_usage_profile(&database, i64::try_from(now.as_secs()).expect("secs"), true)
        .expect("seed");
    let install = installed(&config).await;
    let cancel = CancellationToken::new();
    let overview = read_overview(&install, &config, &cancel)
        .await
        .expect("overview");
    assert_eq!(overview.accounts.len(), seeded.len());
    assert!(overview.has_usage);
    let refreshed = refresh(
        &install,
        &config,
        &RefreshScope::Account(AccountId::new(ACCOUNT)),
        &cancel,
    )
    .await
    .expect_err("the account is unknown to the seeded config");
    assert_eq!(rejected(refreshed), "no matching usage account");
    let details = read_details(&install, &config, None, &cancel)
        .await
        .expect("details");
    assert_eq!(details.len(), seeded.len());
}

#[tokio::test]
async fn an_unknown_provider_is_rejected_with_the_real_stderr() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let install = installed(&config).await;
    let scope = RefreshScope::Provider(ProviderId::parse("nope").expect("provider"));
    let error = refresh(&install, &config, &scope, &CancellationToken::new())
        .await
        .expect_err("jackin rejects an unknown provider");
    let stderr = rejected(error);
    assert!(stderr.starts_with("unknown usage provider"), "{stderr}");
}

#[tokio::test]
async fn an_unscoped_refresh_of_an_empty_host_decodes_the_summary_document() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let install = installed(&config).await;
    let snapshot = refresh(
        &install,
        &config,
        &RefreshScope::All,
        &CancellationToken::new(),
    )
    .await
    .expect("usage refresh --json exits 4 with a schema 3 document");
    assert!(!snapshot.has_usage);
    assert!(snapshot.summary.is_some());
}

#[tokio::test]
async fn scoped_refreshes_are_accepted_and_rejected_for_the_missing_account() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let install = installed(&config).await;
    let cancel = CancellationToken::new();
    let provider = RefreshScope::Provider(ProviderId::parse("claude").expect("provider"));
    let account = RefreshScope::Account(AccountId::new(ACCOUNT));
    for scope in [provider, account] {
        let error = refresh(&install, &config, &scope, &cancel)
            .await
            .expect_err("no account is connected");
        assert_eq!(rejected(error), "no matching usage account", "{scope:?}");
    }
}

#[tokio::test]
async fn details_are_accepted_with_and_without_an_account() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let install = installed(&config).await;
    let cancel = CancellationToken::new();
    let details = read_details(&install, &config, None, &cancel)
        .await
        .expect("usage details --json exits 4 with a schema 3 document");
    assert!(details.is_empty());
    let error = read_details(&install, &config, Some(AccountId::new(ACCOUNT)), &cancel)
        .await
        .expect_err("no account is connected");
    assert_eq!(rejected(error), "no matching usage account");
}

#[test]
fn a_provider_id_that_the_cli_would_read_as_a_flag_never_reaches_it() {
    for text in ["-x", "--help", "-"] {
        assert!(ProviderId::parse(text).is_err(), "{text:?}");
    }
}

async fn run_script(config: &ClientConfig, action: &TerminalAction) -> (Option<i32>, String) {
    let install = installed(config).await;
    let script = terminal_script(&install, config, action).expect("script");
    let root = tempfile::tempdir().expect("tempdir");
    let file = root.path().join(&script.file_name);
    std::fs::write(&file, &script.body).expect("write");
    let out = root.path().join("stderr");
    let status = tokio::process::Command::new("/bin/sh")
        .arg(&file)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.path().join("home"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&out).expect("stderr file"))
        .status()
        .await
        .expect("sh");
    assert!(!file.exists(), "the script removes itself");
    (
        status.code(),
        std::fs::read_to_string(&out).expect("stderr"),
    )
}

#[tokio::test]
async fn every_terminal_action_is_a_command_the_real_cli_parses() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let account = AccountId::new(ACCOUNT);
    let actions = [
        TerminalAction::Connect {
            provider: ProviderId::parse("nope").expect("provider"),
        },
        TerminalAction::Reconnect { account },
        TerminalAction::ReplaceKey { account },
        TerminalAction::Rename {
            account,
            label: Label::parse("Work laptop").expect("label"),
        },
        TerminalAction::Remove { account },
        TerminalAction::Redeem {
            account,
            reset: NonZeroU32::new(3).expect("non zero"),
        },
    ];
    for action in actions {
        let (code, stderr) = run_script(&config, &action).await;
        assert_ne!(code, Some(0), "{action:?}");
        assert!(
            stderr.starts_with("error: ") && !stderr.contains("Usage:"),
            "{action:?}: the real CLI refused the argv: {stderr}"
        );
    }
}

#[tokio::test]
async fn check_locates_the_built_binary_and_proves_the_schema_it_reads() {
    let root = tempfile::tempdir().expect("tempdir");
    let config = config(root.path());
    let checked = check(&config, &CancellationToken::new())
        .await
        .expect("the built jackin answers usage --json");
    assert_eq!(checked.schema, SUPPORTED_SCHEMA);
    assert_eq!(checked.install.path(), root.path().join("bin/jackin"));
    assert_eq!(checked.install.source(), InstallSource::Override);
}

#[tokio::test]
async fn check_reports_a_missing_override_and_a_relative_xdg_directory_as_such() {
    let root = tempfile::tempdir().expect("tempdir");
    let missing = root.path().join("absent");
    let config = ClientConfig {
        binary_override: Some(missing.clone()),
        ..ClientConfig::default()
    };
    assert_eq!(
        check(&config, &CancellationToken::new()).await.err(),
        Some(ClientError::OverrideMissing { path: missing })
    );
    let config = ClientConfig {
        binary_override: Some(sandboxed(root.path())),
        xdg_config_home: Some("config".into()),
        ..ClientConfig::default()
    };
    assert!(matches!(
        check(&config, &CancellationToken::new()).await.err(),
        Some(ClientError::InvalidConfig { .. })
    ));
}

#[tokio::test]
async fn reads_refuse_a_relative_xdg_directory_instead_of_running_jackin_against_it() {
    let root = tempfile::tempdir().expect("tempdir");
    let good = config(root.path());
    let install = installed(&good).await;
    let bad = ClientConfig {
        xdg_cache_home: Some("cache".into()),
        ..good
    };
    assert!(matches!(
        read_overview(&install, &bad, &CancellationToken::new())
            .await
            .err(),
        Some(ClientError::InvalidConfig { .. })
    ));
}
