// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jackin_usage_client::{
    CancellationToken, ClientConfig, ClientError, Environment, Install, InstallSource, LoginEnv,
    locate_in,
};
use rustix::process::{Pid, Signal, kill_process, test_kill_process};

use super::{jackin, link_jackin, subdir};

const LOGIN: &str = "echo 'xdg_config=/login/config'\necho 'xdg_cache=/login/cache'";

fn login_env() -> LoginEnv {
    LoginEnv {
        xdg_config_home: Some(PathBuf::from("/login/config")),
        xdg_cache_home: Some(PathBuf::from("/login/cache")),
    }
}

fn login_shell(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("login-shell");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write shell");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

fn environment(known: &[&Path], shell: PathBuf) -> Environment {
    Environment {
        known_dirs: known.iter().map(|dir| dir.to_path_buf()).collect(),
        path_dirs: Vec::new(),
        login_shell: Some(shell),
    }
}

async fn find(environment: &Environment, config: &ClientConfig) -> Result<Install, ClientError> {
    locate_in(environment, config, &CancellationToken::new()).await
}

fn runs(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("runs")).map_or(0, |text| text.lines().count())
}

fn recorded_pid(dir: &Path, name: &str) -> Pid {
    let text = std::fs::read_to_string(dir.join(name)).expect("pid file");
    Pid::from_raw(text.trim().parse().expect("pid")).expect("pid")
}

#[tokio::test]
async fn the_login_shell_runs_once_and_finds_jackin_as_a_last_resort() {
    let root = tempfile::tempdir().expect("tempdir");
    let shell = login_shell(
        root.path(),
        &format!(
            "echo run >> '{}/runs'\necho 'alias jackin=x'\necho '/rc/banner/not-jackin'\necho 'jackin_path={}'\n{LOGIN}",
            root.path().display(),
            jackin().display()
        ),
    );
    let environment = environment(&[], shell);
    let first = find(&environment, &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(first.path, jackin());
    assert_eq!(first.source, InstallSource::LoginShell);
    assert_eq!(first.login, login_env());
    let second = find(&environment, &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(second, first);
    assert_eq!(runs(root.path()), 1);
}

#[tokio::test]
async fn a_binary_found_in_a_known_directory_still_carries_the_login_shell_environment() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    let expected = link_jackin(&known);
    let shell = login_shell(root.path(), LOGIN);
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(install.path, expected);
    assert_eq!(install.source, InstallSource::KnownDir);
    assert_eq!(install.login, login_env());
}

#[tokio::test]
async fn an_override_still_carries_the_login_shell_environment() {
    let root = tempfile::tempdir().expect("tempdir");
    let shell = login_shell(root.path(), LOGIN);
    let config = ClientConfig {
        binary_override: Some(jackin()),
        ..ClientConfig::default()
    };
    let install = find(&environment(&[], shell), &config)
        .await
        .expect("install");
    assert_eq!(install.source, InstallSource::Override);
    assert_eq!(install.login, login_env());
}

#[tokio::test]
async fn explicit_xdg_with_an_override_leaves_the_login_shell_alone() {
    let root = tempfile::tempdir().expect("tempdir");
    let shell = login_shell(
        root.path(),
        &format!("echo run >> '{}/runs'\n{LOGIN}", root.path().display()),
    );
    let config = ClientConfig {
        binary_override: Some(jackin()),
        xdg_config_home: Some(root.path().join("config")),
        xdg_cache_home: Some(root.path().join("cache")),
    };
    let install = find(&environment(&[], shell), &config)
        .await
        .expect("install");
    assert_eq!(install.login, LoginEnv::default());
    assert_eq!(runs(root.path()), 0);
}

#[tokio::test]
async fn a_timed_out_probe_is_its_own_error_and_is_not_cached() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    link_jackin(&known);
    let flag = root.path().join("flag");
    let shell = login_shell(
        root.path(),
        &format!(
            "if [ -e '{flag}' ]; then\n{LOGIN}\nelse\ntouch '{flag}'\nsleep 6\nfi",
            flag = flag.display()
        ),
    );
    let environment = environment(&[&known], shell);
    let started = Instant::now();
    let slow = find(&environment, &ClientConfig::default()).await;
    assert!(
        matches!(slow, Err(ClientError::LoginShellTimeout { after }) if after == Duration::from_secs(3)),
        "{slow:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    let retry = find(&environment, &ClientConfig::default())
        .await
        .expect("a later locate succeeds once the shell is fast");
    assert_eq!(retry.login, login_env());
}

#[tokio::test]
async fn a_hung_probe_that_ignores_sigint_is_bounded_by_three_seconds_in_total() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    link_jackin(&known);
    let shell = login_shell(root.path(), "trap '' INT\nsleep 8");
    let started = Instant::now();
    let result = find(&environment(&[&known], shell), &ClientConfig::default()).await;
    assert!(matches!(result, Err(ClientError::LoginShellTimeout { .. })));
    assert!(
        started.elapsed() < Duration::from_millis(4200),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_background_job_of_the_login_rc_survives_the_probe_and_locate_returns_at_once() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    link_jackin(&known);
    let shell = login_shell(
        root.path(),
        &format!(
            "sleep 30 &\necho $! > '{}/job'\n{LOGIN}",
            root.path().display()
        ),
    );
    let started = Instant::now();
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(install.login, login_env());
    let job = recorded_pid(root.path(), "job");
    let survived = test_kill_process(job).is_ok();
    kill_process(job, Signal::KILL).unwrap_or_default();
    assert!(survived, "the probe signalled the rc background job");
}

#[tokio::test]
async fn an_unusable_login_shell_means_no_login_environment_and_never_hides_jackin() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = subdir(root.path(), "known");
    let expected = link_jackin(&known);
    let install = find(
        &environment(&[&known], root.path().join("no-such-shell")),
        &ClientConfig::default(),
    )
    .await
    .expect("install");
    assert_eq!(install.path, expected);
    assert_eq!(install.login, LoginEnv::default());
}
