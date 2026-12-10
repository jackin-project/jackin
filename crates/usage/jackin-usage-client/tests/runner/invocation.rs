// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::{Path, PathBuf};
use std::time::Duration;

use jackin_usage_client::{
    AccountId, CancellationToken, ClientConfig, ClientError, ProviderId, RefreshScope,
    read_details, read_overview, refresh,
};
use uuid::Uuid;

use crate::support::{DETAILS, REFRESH, USAGE, config, install, jackin, process_gone};

const ACCOUNT: Uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);

fn recorder(dir: &Path, document: &str) -> PathBuf {
    std::fs::write(dir.join("document.json"), document).expect("document");
    jackin(
        dir,
        &format!(
            "d='{}'\nprintf '%s\\n' \"$@\" > \"$d/argv\"\nprintf '%s|%s|%s\\n' \"$NO_COLOR\" \"$XDG_CONFIG_HOME\" \"$XDG_CACHE_HOME\" > \"$d/env\"\nn=$(cat | wc -c)\necho \"$n\" > \"$d/stdin\"\ncat \"$d/document.json\"",
            dir.display()
        ),
    )
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name)).expect("recorded file")
}

#[tokio::test]
async fn the_overview_runs_usage_json_with_a_closed_stdin_and_no_color() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = install(recorder(dir.path(), USAGE));
    read_overview(&script, &config(), &CancellationToken::new())
        .await
        .expect("snapshot");
    assert_eq!(read(dir.path(), "argv"), "usage\n--json\n");
    assert_eq!(read(dir.path(), "stdin").trim(), "0");
    assert!(read(dir.path(), "env").starts_with("1|"));
}

#[tokio::test]
async fn xdg_overrides_from_the_config_reach_the_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = install(recorder(dir.path(), USAGE));
    let config = ClientConfig {
        binary_override: None,
        xdg_config_home: Some(PathBuf::from("/xdg/config")),
        xdg_cache_home: Some(PathBuf::from("/xdg/cache")),
    };
    read_overview(&script, &config, &CancellationToken::new())
        .await
        .expect("snapshot");
    assert_eq!(read(dir.path(), "env"), "1|/xdg/config|/xdg/cache\n");
}

#[tokio::test]
async fn refresh_scopes_map_to_the_matching_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = install(recorder(dir.path(), REFRESH));
    let cancel = CancellationToken::new();
    let provider = ProviderId::parse("claude").expect("provider");
    let account = AccountId::new(ACCOUNT);
    let cases = [
        (RefreshScope::All, "usage\nrefresh\n--json\n".to_owned()),
        (
            RefreshScope::Provider(provider),
            "usage\nrefresh\n--json\n--provider\nclaude\n".to_owned(),
        ),
        (
            RefreshScope::Account(account),
            format!("usage\nrefresh\n--json\n--account\n{ACCOUNT}\n"),
        ),
    ];
    for (scope, argv) in cases {
        refresh(&script, &config(), &scope, &cancel)
            .await
            .expect("snapshot");
        assert_eq!(read(dir.path(), "argv"), argv);
    }
}

#[tokio::test]
async fn details_pass_the_account_only_when_given() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = install(recorder(dir.path(), DETAILS));
    let cancel = CancellationToken::new();
    read_details(&script, &config(), None, &cancel)
        .await
        .expect("details");
    assert_eq!(read(dir.path(), "argv"), "usage\ndetails\n--json\n");
    read_details(&script, &config(), Some(AccountId::new(ACCOUNT)), &cancel)
        .await
        .expect("details");
    assert_eq!(
        read(dir.path(), "argv"),
        format!("usage\ndetails\n--json\n--account\n{ACCOUNT}\n")
    );
}

#[tokio::test]
async fn cancelling_sends_sigint_to_the_child_and_nothing_survives() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("pid");
    let script = jackin(
        dir.path(),
        &format!(
            "echo $$ > '{}'\ntrap 'exit 130' INT\nsleep 30",
            pid_file.display()
        ),
    );
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let watcher = tokio::spawn({
        let pid_file = pid_file.clone();
        async move {
            while !pid_file.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            trigger.cancel();
        }
    });
    let started = std::time::Instant::now();
    let result = read_overview(&install(script), &config(), &cancel).await;
    watcher.await.expect("watcher");
    assert_eq!(result.err(), Some(ClientError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(4));
    let pid: i32 = read(dir.path(), "pid").trim().parse().expect("pid");
    assert!(
        process_gone(pid).await,
        "the child outlived the cancellation"
    );
}
