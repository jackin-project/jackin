// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::{Path, PathBuf};

use jackin_usage_client::{
    CancellationToken, ClientConfig, ClientError, Environment, Install, InstallSource, locate_in,
};

use crate::support::{executable, version_script};

fn subdir(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn environment(known: &[&Path], path: &[&Path]) -> Environment {
    Environment {
        known_dirs: known.iter().map(|dir| dir.to_path_buf()).collect(),
        path_dirs: path.iter().map(|dir| dir.to_path_buf()).collect(),
        login_shell: None,
    }
}

async fn find(environment: &Environment, config: &ClientConfig) -> Result<Install, ClientError> {
    locate_in(environment, config, &CancellationToken::new()).await
}

#[tokio::test]
async fn the_override_wins_over_every_other_source() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    let own = subdir(root.path(), "own");
    version_script(&known, "jackin 1.0.0");
    let chosen = version_script(&own, "jackin 9.9.9 (abcdef12)");
    let config = ClientConfig {
        binary_override: Some(chosen.clone()),
        ..ClientConfig::default()
    };
    let install = find(&environment(&[&known], &[]), &config)
        .await
        .expect("install");
    assert_eq!(
        install,
        Install {
            path: chosen,
            version: "9.9.9".to_owned(),
            commit: Some("abcdef12".to_owned()),
            source: InstallSource::Override,
        }
    );
}

#[tokio::test]
async fn a_bad_override_is_reported_instead_of_falling_back() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    version_script(&known, "jackin 1.0.0");
    let missing = root.path().join("absent");
    let config = ClientConfig {
        binary_override: Some(missing.clone()),
        ..ClientConfig::default()
    };
    assert_eq!(
        find(&environment(&[&known], &[]), &config).await.err(),
        Some(ClientError::NotInstalled {
            searched: vec![missing]
        })
    );
}

#[tokio::test]
async fn known_directories_come_before_path_and_keep_their_order() {
    let root = tempfile::tempdir().expect("tempdir");
    let first = subdir(root.path(), "first");
    let second = subdir(root.path(), "second");
    let path = subdir(root.path(), "path");
    version_script(&second, "jackin 2.0.0");
    version_script(&path, "jackin 3.0.0");
    let found = find(
        &environment(&[&first, &second], &[&path]),
        &ClientConfig::default(),
    )
    .await
    .expect("install");
    assert_eq!(found.version, "2.0.0");
    assert_eq!(found.source, InstallSource::KnownDir);
}

#[tokio::test]
async fn path_entries_are_used_in_order_and_relative_entries_are_ignored() {
    let root = tempfile::tempdir().expect("tempdir");
    let early = subdir(root.path(), "early");
    let late = subdir(root.path(), "late");
    version_script(&early, "jackin 4.0.0 (0123456)");
    version_script(&late, "jackin 5.0.0");
    let relative = PathBuf::from("relative");
    let found = find(
        &environment(&[], &[&relative, &early, &late]),
        &ClientConfig::default(),
    )
    .await
    .expect("install");
    assert_eq!(found.version, "4.0.0");
    assert_eq!(found.commit.as_deref(), Some("0123456"));
    assert_eq!(found.source, InstallSource::Path);
}

#[tokio::test]
async fn candidates_writable_by_group_or_others_are_skipped_and_reported() {
    let root = tempfile::tempdir().expect("tempdir");
    let loose = subdir(root.path(), "loose");
    let safe = subdir(root.path(), "safe");
    executable(&loose, "jackin", 0o775, "echo 'jackin 1.0.0'");
    assert!(matches!(
        find(&environment(&[&loose], &[]), &ClientConfig::default())
            .await
            .err(),
        Some(ClientError::NotExecutable { .. })
    ));
    version_script(&safe, "jackin 2.0.0");
    let found = find(
        &environment(&[&loose, &safe], &[]),
        &ClientConfig::default(),
    )
    .await
    .expect("install");
    assert_eq!(found.version, "2.0.0");
}

#[tokio::test]
async fn non_executable_files_are_not_candidates() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = subdir(root.path(), "dir");
    executable(&dir, "jackin", 0o644, "echo 'jackin 1.0.0'");
    assert!(matches!(
        find(&environment(&[&dir], &[]), &ClientConfig::default())
            .await
            .err(),
        Some(ClientError::NotExecutable { .. })
    ));
}

#[tokio::test]
async fn a_binary_that_is_not_jackin_is_rejected_for_every_wrong_version_line() {
    let root = tempfile::tempdir().expect("tempdir");
    let lines = [
        "other 1.0.0",
        "jackin",
        "jackin ",
        "jackin 1.0.0 (xyz1234)",
        "jackin 1.0.0 (abc12)",
        "jackin 1.0.0 (ABCDEF12)",
        "jackin 1.0.0 (abcdef123)",
        "jackin 1.0.0 extra",
        "jackin 1.0.0 (abcdef12) trailing",
    ];
    for (index, line) in lines.iter().enumerate() {
        let dir = subdir(root.path(), &format!("d{index}"));
        version_script(&dir, line);
        let result = find(&environment(&[&dir], &[]), &ClientConfig::default()).await;
        assert!(
            matches!(result, Err(ClientError::NotJackin { .. })),
            "{line:?}: {result:?}"
        );
    }
}

#[tokio::test]
async fn a_failing_version_probe_is_not_jackin() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = subdir(root.path(), "dir");
    executable(&dir, "jackin", 0o755, "echo 'jackin 1.0.0'\nexit 1");
    assert!(matches!(
        find(&environment(&[&dir], &[]), &ClientConfig::default())
            .await
            .err(),
        Some(ClientError::NotJackin { .. })
    ));
}

#[tokio::test]
async fn a_later_good_candidate_beats_an_earlier_impostor() {
    let root = tempfile::tempdir().expect("tempdir");
    let fake = subdir(root.path(), "fake");
    let real = subdir(root.path(), "real");
    version_script(&fake, "not jackin");
    version_script(&real, "jackin 6.0.0");
    let found = find(&environment(&[], &[&fake, &real]), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(found.version, "6.0.0");
}

#[tokio::test]
async fn nothing_found_lists_every_searched_path_once() {
    let root = tempfile::tempdir().expect("tempdir");
    let one = subdir(root.path(), "one");
    let two = subdir(root.path(), "two");
    assert_eq!(
        find(
            &environment(&[&one, &two], &[&two]),
            &ClientConfig::default()
        )
        .await
        .err(),
        Some(ClientError::NotInstalled {
            searched: vec![one.join("jackin"), two.join("jackin")]
        })
    );
}

#[tokio::test]
async fn cancellation_stops_the_search() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = subdir(root.path(), "dir");
    version_script(&dir, "jackin 1.0.0");
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert_eq!(
        locate_in(
            &environment(&[&dir], &[]),
            &ClientConfig::default(),
            &cancel
        )
        .await
        .err(),
        Some(ClientError::Cancelled)
    );
}
