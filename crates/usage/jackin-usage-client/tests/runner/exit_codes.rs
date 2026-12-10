// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage_client::{
    CancellationToken, ClientError, RefreshScope, read_details, read_overview, refresh,
};

use crate::support::{DETAILS, EMPTY, REFRESH, USAGE, config, emit, install, jackin};

async fn overview(
    script: std::path::PathBuf,
) -> Result<jackin_usage_client::Snapshot, ClientError> {
    read_overview(&install(script), &config(), &CancellationToken::new()).await
}

#[tokio::test]
async fn exit_zero_with_a_schema_three_document_returns_the_snapshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snapshot = overview(emit(dir.path(), "usage", USAGE, 0))
        .await
        .expect("snapshot");
    assert!(snapshot.has_usage);
    assert!(!snapshot.accounts.is_empty());
}

#[tokio::test]
async fn exit_one_on_refresh_keeps_the_failure_summary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = install(emit(dir.path(), "refresh", REFRESH, 1));
    let snapshot = refresh(
        &script,
        &config(),
        &RefreshScope::All,
        &CancellationToken::new(),
    )
    .await
    .expect("snapshot");
    assert!(snapshot.summary.is_some());
}

#[tokio::test]
async fn exit_four_with_a_document_means_nothing_fetched_yet() {
    let dir = tempfile::tempdir().expect("tempdir");
    let snapshot = overview(emit(dir.path(), "empty", EMPTY, 4))
        .await
        .expect("snapshot");
    assert!(!snapshot.has_usage);
    assert!(snapshot.accounts.is_empty());
}

#[tokio::test]
async fn details_decode_for_exit_zero_and_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    for exit in [0, 1] {
        let script = install(emit(dir.path(), "details", DETAILS, exit));
        let details = read_details(&script, &config(), None, &CancellationToken::new())
            .await
            .expect("details");
        assert!(!details.is_empty());
    }
}

#[tokio::test]
async fn other_schema_versions_are_a_mismatch_for_every_exit_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (found, exit) in [(2, 0), (4, 1), (4, 4)] {
        let document = USAGE.replacen("\"schema\": 3", &format!("\"schema\": {found}"), 1);
        assert_eq!(
            overview(emit(dir.path(), "usage", &document, exit))
                .await
                .err(),
            Some(ClientError::SchemaMismatch { found, expected: 3 })
        );
    }
}

#[tokio::test]
async fn exit_zero_with_truncated_output_is_an_invalid_document() {
    let dir = tempfile::tempdir().expect("tempdir");
    let result = overview(emit(dir.path(), "usage", &USAGE[..USAGE.len() / 2], 0)).await;
    assert!(matches!(result, Err(ClientError::InvalidDocument { .. })));
}

#[tokio::test]
async fn exit_two_is_rejected_with_the_stripped_stderr() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = jackin(
        dir.path(),
        "echo 'error: unknown usage provider' >&2\nexit 2",
    );
    assert_eq!(
        overview(script).await.err(),
        Some(ClientError::Rejected {
            stderr: "unknown usage provider".to_owned()
        })
    );
}

#[tokio::test]
async fn exit_three_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = jackin(dir.path(), "echo 'error: not allowed' >&2\nexit 3");
    assert_eq!(
        overview(script).await.err(),
        Some(ClientError::Refused {
            stderr: "not allowed".to_owned()
        })
    );
}

#[tokio::test]
async fn exit_one_hundred_thirty_is_cancelled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = jackin(dir.path(), "exit 130");
    assert_eq!(overview(script).await.err(), Some(ClientError::Cancelled));
}

#[tokio::test]
async fn other_exits_without_a_document_fail_with_the_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    for code in [1, 4, 7] {
        let script = jackin(dir.path(), &format!("echo 'error: boom' >&2\nexit {code}"));
        assert_eq!(
            overview(script).await.err(),
            Some(ClientError::Failed {
                code,
                stderr: "boom".to_owned()
            })
        );
    }
}

#[tokio::test]
async fn a_child_killed_by_a_signal_fails_with_the_shell_style_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = jackin(dir.path(), "kill -9 $$");
    assert_eq!(
        overview(script).await.err(),
        Some(ClientError::Failed {
            code: 137,
            stderr: String::new()
        })
    );
}

#[tokio::test]
async fn stderr_is_truncated_stripped_of_controls_and_never_fails_the_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = jackin(
        dir.path(),
        "printf 'error: a\\033[31mb\\n\\tc' >&2\nhead -c 100000 /dev/zero | tr '\\0' x >&2\nexit 3",
    );
    let Err(ClientError::Refused { stderr }) = overview(script).await else {
        panic!("expected Refused");
    };
    assert!(stderr.starts_with("a[31mb  c"), "{stderr}");
    assert!(stderr.len() <= 4096);
    assert!(!stderr.chars().any(char::is_control));
}

#[tokio::test]
async fn stdout_over_the_cap_is_too_large() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = jackin(dir.path(), "head -c 17000000 /dev/zero");
    assert_eq!(
        overview(script).await.err(),
        Some(ClientError::OutputTooLarge {
            limit: 16 * 1024 * 1024
        })
    );
}

#[tokio::test]
async fn a_missing_binary_is_not_installed_and_a_plain_file_is_not_executable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("absent");
    assert_eq!(
        overview(missing.clone()).await.err(),
        Some(ClientError::NotInstalled {
            searched: vec![missing]
        })
    );
    let plain = dir.path().join("plain");
    std::fs::write(&plain, "text").expect("write");
    assert!(matches!(
        overview(plain).await.err(),
        Some(ClientError::NotExecutable { .. })
    ));
}

#[tokio::test]
async fn an_already_cancelled_token_never_starts_the_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("started");
    let script = jackin(dir.path(), &format!("touch '{}'", marker.display()));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = read_overview(&install(script), &config(), &cancel).await;
    assert_eq!(result.err(), Some(ClientError::Cancelled));
    assert!(!marker.exists());
}
