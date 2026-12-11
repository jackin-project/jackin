// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use jackin_usage_client::{
    AccountId, CancellationToken, ClientConfig, ClientError, Environment, Install, InstallSource,
    RefreshScope, TerminalAction, locate_in, read_details, read_overview, refresh, terminal_script,
};

use super::{copy_jackin, link_jackin, link_to, sandboxed, subdir};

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

fn overriding(path: PathBuf) -> ClientConfig {
    ClientConfig {
        binary_override: Some(path),
        ..ClientConfig::default()
    }
}

#[tokio::test]
async fn the_override_wins_over_every_other_source() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    let own = subdir(root.path(), "own");
    link_jackin(&known);
    let chosen = link_jackin(&own);
    let install = find(&environment(&[&known], &[]), &overriding(chosen.clone()))
        .await
        .expect("install");
    assert_eq!(install.path(), chosen);
    assert_eq!(install.source(), InstallSource::Override);
    assert!(!install.version().is_empty());
}

#[tokio::test]
async fn a_bad_override_is_reported_instead_of_falling_back() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    link_jackin(&known);
    let missing = root.path().join("absent");
    assert_eq!(
        find(&environment(&[&known], &[]), &overriding(missing.clone()))
            .await
            .err(),
        Some(ClientError::OverrideMissing { path: missing })
    );
}

#[tokio::test]
async fn a_relative_override_is_rejected_instead_of_checked_in_one_place_and_run_from_another() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    link_jackin(&known);
    for relative in ["jackin", "bin/jackin", "./jackin"] {
        let result = find(
            &environment(&[&known], &[]),
            &overriding(PathBuf::from(relative)),
        )
        .await;
        assert!(
            matches!(&result, Err(ClientError::InvalidConfig { path, .. }) if path == Path::new(relative)),
            "{relative}: {result:?}"
        );
    }
}

#[tokio::test]
async fn known_directories_come_before_path_and_keep_their_order() {
    let root = tempfile::tempdir().expect("tempdir");
    let first = subdir(root.path(), "first");
    let second = subdir(root.path(), "second");
    let path = subdir(root.path(), "path");
    let expected = link_jackin(&second);
    link_jackin(&path);
    let found = find(
        &environment(&[&first, &second], &[&path]),
        &ClientConfig::default(),
    )
    .await
    .expect("install");
    assert_eq!(found.path(), expected);
    assert_eq!(found.source(), InstallSource::KnownDir);
}

#[tokio::test]
async fn path_entries_are_used_in_order_and_relative_entries_are_ignored() {
    let root = tempfile::tempdir().expect("tempdir");
    let early = subdir(root.path(), "early");
    let late = subdir(root.path(), "late");
    let expected = link_jackin(&early);
    link_jackin(&late);
    let relative = PathBuf::from("relative");
    let found = find(
        &environment(&[], &[&relative, &early, &late]),
        &ClientConfig::default(),
    )
    .await
    .expect("install");
    assert_eq!(found.path(), expected);
    assert_eq!(found.source(), InstallSource::Path);
}

#[tokio::test]
async fn candidates_writable_by_group_or_others_are_skipped_and_reported() {
    let root = tempfile::tempdir().expect("tempdir");
    let loose = subdir(root.path(), "loose");
    let safe = subdir(root.path(), "safe");
    copy_jackin(&loose, 0o775);
    assert!(matches!(
        find(&environment(&[&loose], &[]), &ClientConfig::default())
            .await
            .err(),
        Some(ClientError::NotExecutable { .. })
    ));
    let expected = link_jackin(&safe);
    let found = find(
        &environment(&[&loose, &safe], &[]),
        &ClientConfig::default(),
    )
    .await
    .expect("install");
    assert_eq!(found.path(), expected);
}

#[tokio::test]
async fn a_candidate_in_a_directory_that_anyone_can_write_is_skipped_and_reported() {
    let root = tempfile::tempdir().expect("tempdir");
    let open = subdir(root.path(), "open");
    let safe = subdir(root.path(), "safe");
    let program = copy_jackin(&open, 0o755);
    for mode in [0o757, 0o777] {
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(mode)).expect("chmod");
        let result = find(&environment(&[&open], &[]), &ClientConfig::default()).await;
        assert!(
            matches!(result, Err(ClientError::NotExecutable { .. })),
            "{mode:o}: {result:?}"
        );
    }
    let expected = link_jackin(&safe);
    let found = find(&environment(&[&open, &safe], &[]), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(found.path(), expected);
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    let result = find(&environment(&[&open], &[]), &ClientConfig::default()).await;
    assert!(
        matches!(result, Err(ClientError::NotExecutable { .. })),
        "a group-writable directory of the user's own group is refused: {result:?}"
    );
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o1775)).expect("chmod");
    let found = find(&environment(&[&open], &[]), &ClientConfig::default())
        .await
        .expect("a sticky group-writable directory is accepted");
    assert_eq!(found.path(), program);
}

#[tokio::test]
async fn non_executable_files_are_not_candidates() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = subdir(root.path(), "dir");
    copy_jackin(&dir, 0o644);
    assert!(matches!(
        find(&environment(&[&dir], &[]), &ClientConfig::default())
            .await
            .err(),
        Some(ClientError::NotExecutable { .. })
    ));
}

#[tokio::test]
async fn a_program_that_is_not_jackin_is_rejected() {
    let root = tempfile::tempdir().expect("tempdir");
    for (index, program) in ["/usr/bin/true", "/usr/bin/false"].into_iter().enumerate() {
        let dir = subdir(root.path(), &format!("d{index}"));
        link_to(&dir, Path::new(program));
        let result = find(&environment(&[&dir], &[]), &ClientConfig::default()).await;
        assert!(
            matches!(result, Err(ClientError::NotJackin { .. })),
            "{program}: {result:?}"
        );
    }
}

#[tokio::test]
async fn a_later_good_candidate_beats_an_earlier_impostor() {
    let root = tempfile::tempdir().expect("tempdir");
    let fake = subdir(root.path(), "fake");
    let real = subdir(root.path(), "real");
    link_to(&fake, Path::new("/usr/bin/true"));
    let expected = link_jackin(&real);
    let found = find(&environment(&[], &[&fake, &real]), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(found.path(), expected);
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
    link_jackin(&dir);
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

#[tokio::test]
async fn the_built_binary_reports_the_version_line_the_client_parses() {
    let root = tempfile::tempdir().expect("tempdir");
    let found = find(&environment(&[], &[]), &overriding(sandboxed(root.path())))
        .await
        .expect("install");
    assert_eq!(found.source(), InstallSource::Override);
    assert!(
        found
            .commit()
            .is_none_or(|hash| (7..=8).contains(&hash.len()))
    );
}

#[tokio::test]
async fn relative_xdg_directories_are_rejected_before_anything_runs() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    link_jackin(&known);
    for (config, setting) in [
        (
            ClientConfig {
                xdg_config_home: Some(PathBuf::from("config")),
                ..ClientConfig::default()
            },
            "the XDG config home",
        ),
        (
            ClientConfig {
                xdg_cache_home: Some(PathBuf::from("./cache")),
                ..ClientConfig::default()
            },
            "the XDG cache home",
        ),
    ] {
        let result = find(&environment(&[&known], &[]), &config).await;
        assert!(
            matches!(&result, Err(ClientError::InvalidConfig { setting: found, .. }) if *found == setting),
            "{setting}: {result:?}"
        );
    }
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[tokio::test]
async fn a_directory_that_cannot_be_searched_is_not_installed_there_and_the_search_goes_on() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let root = tempfile::tempdir().expect("tempdir");
    let locked = subdir(root.path(), "locked");
    let safe = subdir(root.path(), "safe");
    copy_jackin(&locked, 0o755);
    let expected = link_jackin(&safe);
    chmod(&locked, 0o000);
    let alone = find(&environment(&[&locked], &[]), &ClientConfig::default()).await;
    let then_safe = find(
        &environment(&[&locked, &safe], &[]),
        &ClientConfig::default(),
    )
    .await;
    let overridden = find(&environment(&[], &[]), &overriding(locked.join("jackin"))).await;
    chmod(&locked, 0o755);
    assert_eq!(
        alone.err(),
        Some(ClientError::NotInstalled {
            searched: vec![locked.join("jackin")]
        })
    );
    assert_eq!(then_safe.expect("install").path(), expected);
    assert!(matches!(
        overridden.err(),
        Some(ClientError::NotExecutable { .. })
    ));
}

#[tokio::test]
async fn a_candidate_below_a_directory_anyone_can_write_is_refused_however_far_up_it_is() {
    let root = tempfile::tempdir().expect("tempdir");
    let top = subdir(root.path(), "top");
    let dir = subdir(&top, "middle/bin");
    copy_jackin(&dir, 0o755);
    find(&environment(&[&dir], &[]), &ClientConfig::default())
        .await
        .expect("private ancestors are trusted");
    chmod(&top, 0o777);
    let result = find(&environment(&[&dir], &[]), &ClientConfig::default()).await;
    chmod(&top, 0o755);
    assert!(
        matches!(result, Err(ClientError::NotExecutable { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn an_install_is_checked_again_before_every_run_and_before_a_script() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = subdir(root.path(), "bin");
    copy_jackin(&dir, 0o755);
    let config = ClientConfig {
        xdg_config_home: Some(subdir(root.path(), "config")),
        xdg_cache_home: Some(subdir(root.path(), "cache")),
        ..ClientConfig::default()
    };
    let found = find(&environment(&[&dir], &[]), &config)
        .await
        .expect("install");
    let cancel = CancellationToken::new();
    let action = TerminalAction::Remove {
        account: AccountId::new(uuid::Uuid::nil()),
    };
    read_overview(&found, &config, &cancel)
        .await
        .expect("a trusted install runs");
    terminal_script(&found, &config, &action).expect("a trusted install gets a script");
    chmod(&dir, 0o777);
    let overview = read_overview(&found, &config, &cancel).await.err();
    let refreshed = refresh(&found, &config, &RefreshScope::All, &cancel)
        .await
        .err();
    let details = read_details(&found, &config, None, &cancel).await.err();
    let script = terminal_script(&found, &config, &action).err();
    chmod(&dir, 0o755);
    for error in [overview, refreshed, details, script] {
        assert!(
            matches!(error, Some(ClientError::NotExecutable { .. })),
            "{error:?}"
        );
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_candidate_with_a_write_acl_for_everyone_is_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = subdir(root.path(), "bin");
    let program = copy_jackin(&dir, 0o755);
    find(&environment(&[&dir], &[]), &ClientConfig::default())
        .await
        .expect("a candidate without an ACL is trusted");
    let status = std::process::Command::new("/bin/chmod")
        .args(["+a", "everyone allow write"])
        .arg(&program)
        .status()
        .expect("chmod");
    assert!(status.success());
    let result = find(&environment(&[&dir], &[]), &ClientConfig::default()).await;
    assert!(
        matches!(result, Err(ClientError::NotExecutable { .. })),
        "{result:?}"
    );
}

#[test]
fn every_default_credential_variable_of_a_catalog_tuple_reaches_the_child() {
    for tuple in &jackin_core::TUPLES {
        if let Some(name) = tuple.credential_env() {
            assert!(
                jackin_usage_client::ALLOWED_VARIABLES.contains(&name),
                "{name} of {} is not in the allowlist",
                tuple.id
            );
        }
    }
}
