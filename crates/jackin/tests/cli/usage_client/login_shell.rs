// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jackin_testkit::seed_usage_profile;
use jackin_usage::accounts::DATABASE_PATH;
use jackin_usage_client::{
    ALLOWED_VARIABLES, CancellationToken, ClientConfig, ClientError, Environment, Install,
    InstallSource, LoginEnv, ProbeFailure, locate_in, locate_in_at, read_overview,
};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tokio::time::{Instant, sleep, timeout};

use super::{link_jackin, sandboxed, subdir};

const LOGIN: &str =
    "echo 'xdg_config=/login/config'\necho 'xdg_cache=/login/cache'\necho jackin_probe=end";
const WATCHDOG: Duration = Duration::from_secs(30);

fn login_env() -> LoginEnv {
    LoginEnv::Probed {
        xdg_config: Some(PathBuf::from("/login/config")),
        xdg_cache: Some(PathBuf::from("/login/cache")),
    }
}

fn unavailable(reason: ProbeFailure) -> LoginEnv {
    LoginEnv::Unavailable { reason }
}

fn script(path: &Path, body: &str, mode: u32) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

fn login_shell(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("login-shell");
    script(&path, body, 0o755);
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
    timeout(
        WATCHDOG,
        locate_in(environment, config, &CancellationToken::new()),
    )
    .await
    .expect("locate is bounded")
}

fn runs(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("runs")).map_or(0, |text| text.lines().count())
}

fn counting(dir: &Path, rest: &str) -> String {
    format!("echo run >> '{}/runs'\n{rest}", dir.display())
}

fn recorded_pid(dir: &Path, name: &str) -> Pid {
    let text = std::fs::read_to_string(dir.join(name)).expect("pid file");
    Pid::from_raw(text.trim().parse().expect("pid")).expect("pid")
}

async fn gone(pid: Pid) -> bool {
    for _ in 0..300 {
        if matches!(test_kill_process(pid), Err(Errno::SRCH)) {
            return true;
        }
        sleep(Duration::from_millis(10)).await;
    }
    false
}

fn known_jackin(root: &Path) -> PathBuf {
    let known = subdir(root, "known");
    link_jackin(&known);
    known
}

#[tokio::test]
async fn the_login_shell_runs_once_and_finds_jackin_as_a_last_resort() {
    let root = tempfile::tempdir().expect("tempdir");
    let wrapper = sandboxed(root.path());
    let shell = login_shell(
        root.path(),
        &counting(
            root.path(),
            &format!(
                "echo 'alias jackin=x'\necho '/rc/banner/not-jackin'\necho 'jackin_path={}'\n{LOGIN}",
                wrapper.display()
            ),
        ),
    );
    let environment = environment(&[], shell);
    let first = find(&environment, &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(first.path(), wrapper);
    assert_eq!(first.source(), InstallSource::LoginShell);
    assert_eq!(first.login(), &login_env());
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
    assert_eq!(install.path(), expected);
    assert_eq!(install.source(), InstallSource::KnownDir);
    assert_eq!(install.login(), &login_env());
}

#[tokio::test]
async fn an_override_still_carries_the_login_shell_environment() {
    let root = tempfile::tempdir().expect("tempdir");
    let shell = login_shell(root.path(), LOGIN);
    let config = ClientConfig {
        binary_override: Some(sandboxed(root.path())),
        ..ClientConfig::default()
    };
    let install = find(&environment(&[], shell), &config)
        .await
        .expect("install");
    assert_eq!(install.source(), InstallSource::Override);
    assert_eq!(install.login(), &login_env());
}

#[tokio::test]
async fn explicit_xdg_with_a_known_binary_leaves_the_login_shell_alone() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let shell = login_shell(root.path(), &counting(root.path(), LOGIN));
    let config = ClientConfig {
        binary_override: None,
        xdg_config_home: Some(root.path().join("config")),
        xdg_cache_home: Some(root.path().join("cache")),
        ..ClientConfig::default()
    };
    let install = find(&environment(&[&known], shell), &config)
        .await
        .expect("install");
    assert_eq!(
        install.login(),
        &LoginEnv::Probed {
            xdg_config: None,
            xdg_cache: None
        }
    );
    assert_eq!(runs(root.path()), 0);
}

#[tokio::test]
async fn a_hung_login_shell_never_hides_a_binary_that_discovery_found() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let shell = login_shell(root.path(), "sleep 30");
    let environment = environment(&[&known], shell);
    for config in [
        ClientConfig::default(),
        ClientConfig {
            binary_override: Some(sandboxed(root.path())),
            ..ClientConfig::default()
        },
    ] {
        let install = find(&environment, &config)
            .await
            .expect("a slow rc is not an error");
        assert_eq!(install.login(), &unavailable(ProbeFailure::Timeout));
    }
}

#[tokio::test]
async fn a_login_rc_that_takes_two_and_a_half_seconds_is_still_read() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let shell = login_shell(root.path(), &format!("sleep 2.5\n{LOGIN}"));
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("a slow rc is not an error");
    assert_eq!(install.login(), &login_env());
}

#[tokio::test]
async fn a_hung_probe_that_ignores_sigint_still_ends_and_is_unavailable() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let shell = login_shell(root.path(), "trap '' INT\nsleep 30");
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(install.login(), &unavailable(ProbeFailure::Timeout));
}

#[tokio::test]
async fn a_timed_out_probe_is_remembered_so_a_hung_rc_is_not_spawned_on_every_call() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let shell = login_shell(root.path(), &counting(root.path(), "sleep 30"));
    let environment = environment(&[&known], shell);
    for _ in 0..3 {
        let install = find(&environment, &ClientConfig::default())
            .await
            .expect("install");
        assert_eq!(install.login(), &unavailable(ProbeFailure::Timeout));
    }
    assert_eq!(runs(root.path()), 1);
}

#[tokio::test]
async fn a_timed_out_probe_leaves_no_process_of_the_hung_rc_behind() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let dir = root.path().display();
    let shell = login_shell(
        root.path(),
        &format!("sleep 30 &\necho $! > '{dir}/a'\nsleep 30 &\necho $! > '{dir}/b'\nwait"),
    );
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(install.login(), &unavailable(ProbeFailure::Timeout));
    for name in ["a", "b"] {
        assert!(
            gone(recorded_pid(root.path(), name)).await,
            "{name} survived"
        );
    }
}

#[tokio::test]
async fn cancelling_a_probe_leaves_no_process_of_the_hung_rc_behind() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let dir = root.path().display();
    let shell = login_shell(
        root.path(),
        &format!("sleep 30 &\necho $! > '{dir}/a'\nwait"),
    );
    let environment = environment(&[&known], shell);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let task =
        tokio::spawn(
            async move { locate_in(&environment, &ClientConfig::default(), &cancel).await },
        );
    let deadline = Instant::now() + WATCHDOG;
    while !root.path().join("a").exists() {
        assert!(
            Instant::now() < deadline,
            "the login shell never recorded its job"
        );
        sleep(Duration::from_millis(10)).await;
    }
    sleep(Duration::from_millis(50)).await;
    trigger.cancel();
    let result = timeout(WATCHDOG, task)
        .await
        .expect("bounded")
        .expect("join");
    assert_eq!(result.err(), Some(ClientError::Cancelled));
    assert!(gone(recorded_pid(root.path(), "a")).await);
}

fn beats(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("beat")).map_or(0, |text| text.len())
}

#[tokio::test]
async fn a_background_job_of_the_login_rc_survives_a_successful_probe() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let dir = root.path().display();
    let shell = login_shell(
        root.path(),
        &format!(
            "(while :; do echo . >> '{dir}/beat'; sleep 0.05; done) &\necho $! > '{dir}/job'\n{LOGIN}"
        ),
    );
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(install.login(), &login_env());
    let before = beats(root.path());
    sleep(Duration::from_millis(500)).await;
    let survived = beats(root.path()) > before;
    kill_process(recorded_pid(root.path(), "job"), Signal::KILL).unwrap_or_default();
    assert!(survived, "the probe signalled the rc background job");
}

#[tokio::test]
async fn the_login_shell_xdg_directory_reaches_the_binary_when_the_config_names_none() {
    let root = tempfile::tempdir().expect("tempdir");
    let wrapper = sandboxed(root.path());
    let database = root.path().join("config/jackin").join(DATABASE_PATH);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock");
    let seeded = seed_usage_profile(&database, i64::try_from(now.as_secs()).expect("secs"), true)
        .expect("seed");
    let shell = login_shell(
        root.path(),
        &format!(
            "echo 'xdg_config={dir}/config'\necho 'xdg_cache={dir}/cache'\necho jackin_probe=end",
            dir = root.path().display()
        ),
    );
    let config = ClientConfig {
        binary_override: Some(wrapper),
        ..ClientConfig::default()
    };
    let install = find(&environment(&[], shell), &config)
        .await
        .expect("install");
    assert_eq!(
        install.login(),
        &LoginEnv::Probed {
            xdg_config: Some(root.path().join("config")),
            xdg_cache: Some(root.path().join("cache")),
        }
    );
    let overview = read_overview(&install, &config, &CancellationToken::new())
        .await
        .expect("overview");
    assert_eq!(overview.accounts.len(), seeded.len());
    assert!(overview.has_usage);
}

#[tokio::test]
async fn a_chatty_rc_background_job_cannot_hold_a_finished_probe_open() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let shell = login_shell(
        root.path(),
        &format!(
            "(while :; do echo noise; sleep 0.05; done) &\necho $! > '{}/job'\n{LOGIN}",
            root.path().display()
        ),
    );
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    kill_process(recorded_pid(root.path(), "job"), Signal::KILL).unwrap_or_default();
    assert_eq!(install.login(), &login_env());
}

#[tokio::test]
async fn a_failed_probe_is_unavailable_with_its_reason_and_is_never_cached() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    for (body, reason) in [
        ("exit 1", ProbeFailure::NonZeroExit),
        (&format!("{LOGIN}\nexit 3"), ProbeFailure::NonZeroExit),
        ("echo 'jackin_path=/x/jackin'", ProbeFailure::NoMarker),
        ("", ProbeFailure::NoMarker),
    ] {
        let dir = subdir(root.path(), &format!("shell-{reason:?}-{}", body.len()));
        let shell = login_shell(&dir, &counting(&dir, body));
        let environment = environment(&[&known], shell);
        for _ in 0..2 {
            let install = find(&environment, &ClientConfig::default())
                .await
                .expect("a failed probe never hides jackin");
            assert_eq!(install.login(), &unavailable(reason), "{body:?}");
        }
        assert_eq!(runs(&dir), 2, "{body:?}: a failure must not be cached");
    }
}

#[tokio::test]
async fn a_login_shell_that_cannot_be_trusted_is_not_run() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let loose = subdir(root.path(), "loose");
    let writable = login_shell(&loose, &counting(&loose, LOGIN));
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    let unwritable_dir = subdir(root.path(), "open-dir");
    let in_open_dir = login_shell(&unwritable_dir, &counting(&unwritable_dir, LOGIN));
    std::fs::set_permissions(&unwritable_dir, std::fs::Permissions::from_mode(0o777))
        .expect("chmod");
    let relative_dir = subdir(root.path(), "relative");
    let by_relative_path = login_shell(&relative_dir, &counting(&relative_dir, LOGIN));
    let relative = PathBuf::from(format!(
        "{}{}",
        "../".repeat(40),
        by_relative_path
            .display()
            .to_string()
            .trim_start_matches('/')
    ));
    for (shell, dir) in [
        (writable, &loose),
        (in_open_dir, &unwritable_dir),
        (relative, &relative_dir),
        (root.path().join("absent"), &root.path().to_path_buf()),
    ] {
        let install = find(
            &environment(&[&known], shell.clone()),
            &ClientConfig::default(),
        )
        .await
        .expect("install");
        assert_eq!(
            install.login(),
            &unavailable(ProbeFailure::SpawnFailed),
            "{}",
            shell.display()
        );
        assert_eq!(runs(dir), 0, "{} was run", shell.display());
    }
}

#[tokio::test]
async fn no_login_shell_at_all_is_unavailable_and_never_hides_jackin() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let environment = Environment {
        known_dirs: vec![known],
        path_dirs: Vec::new(),
        login_shell: None,
    };
    let install = find(&environment, &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(install.login(), &unavailable(ProbeFailure::SpawnFailed));
}

#[tokio::test]
async fn only_a_path_named_jackin_is_taken_from_the_login_shell() {
    let root = tempfile::tempdir().expect("tempdir");
    let other = root.path().join("other");
    script(&other, "echo 'jackin 1.0.0'", 0o755);
    let shell = login_shell(
        root.path(),
        &format!("echo 'jackin_path={}'\n{LOGIN}", other.display()),
    );
    let result = find(&environment(&[], shell), &ClientConfig::default()).await;
    assert!(
        matches!(result, Err(ClientError::NotInstalled { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn the_probes_run_with_an_allowlisted_environment() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let record = root.path().join("env");
    let shell = login_shell(
        root.path(),
        &format!("env > '{}'\n{LOGIN}", record.display()),
    );
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    assert_eq!(install.login(), &login_env());
    let text = std::fs::read_to_string(&record).expect("env output");
    let shell_added = ["PWD", "OLDPWD", "SHLVL", "_"];
    let keys: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect();
    assert!(keys.contains(&"PATH"), "{keys:?}");
    for key in keys {
        assert!(
            ALLOWED_VARIABLES.contains(&key)
                || key == "NO_COLOR"
                || key.starts_with("LC_")
                || shell_added.contains(&key),
            "{key} leaked into the login shell probe"
        );
    }
}

#[tokio::test]
async fn a_failed_probe_leaves_no_job_of_the_rc_alive() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let dir = root.path().display();
    let shell = login_shell(
        root.path(),
        &format!("(while :; do echo . >> '{dir}/beat'; sleep 0.05; done) &\nexit 3"),
    );
    let environment = environment(&[&known], shell);
    for _ in 0..2 {
        let install = find(&environment, &ClientConfig::default())
            .await
            .expect("install");
        assert_eq!(install.login(), &unavailable(ProbeFailure::NonZeroExit));
    }
    sleep(Duration::from_millis(200)).await;
    let before = beats(root.path());
    sleep(Duration::from_millis(500)).await;
    assert_eq!(
        beats(root.path()),
        before,
        "a job of a failed probe is still running"
    );
}

#[tokio::test]
async fn a_timeout_is_remembered_for_sixty_seconds_and_then_probed_again() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let shell = login_shell(root.path(), &counting(root.path(), "sleep 30"));
    let environment = environment(&[&known], shell);
    let start = Instant::now();
    let window = Duration::from_secs(60);
    for (at, expected_runs) in [
        (start, 1),
        (start + window - Duration::from_millis(1), 1),
        (start + window, 2),
    ] {
        let install = timeout(
            WATCHDOG,
            locate_in_at(
                &environment,
                &ClientConfig::default(),
                &CancellationToken::new(),
                at,
            ),
        )
        .await
        .expect("bounded")
        .expect("install");
        assert_eq!(install.login(), &unavailable(ProbeFailure::Timeout));
        assert_eq!(runs(root.path()), expected_runs);
    }
}

#[tokio::test]
async fn a_csh_login_shell_is_not_probed_and_the_refusal_is_remembered() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    for name in ["csh", "tcsh"] {
        let dir = subdir(root.path(), name);
        let shell = dir.join(name);
        script(&shell, &counting(&dir, LOGIN), 0o755);
        let environment = environment(&[&known], shell);
        for _ in 0..2 {
            let install = find(&environment, &ClientConfig::default())
                .await
                .expect("a csh login shell never hides jackin");
            assert_eq!(
                install.login(),
                &unavailable(ProbeFailure::UnsupportedShell)
            );
        }
        assert_eq!(runs(&dir), 0, "{name} must not run");
    }
}

#[tokio::test]
async fn an_rc_that_exits_close_to_the_timeout_is_probed_even_when_a_job_holds_the_pipes() {
    let root = tempfile::tempdir().expect("tempdir");
    let known = known_jackin(root.path());
    let dir = root.path().display();
    let shell = login_shell(
        root.path(),
        &format!("(exec sleep 20) &\necho $! > '{dir}/job'\nsleep 2.6\n{LOGIN}"),
    );
    let install = find(&environment(&[&known], shell), &ClientConfig::default())
        .await
        .expect("install");
    kill_process(recorded_pid(root.path(), "job"), Signal::KILL).unwrap_or_default();
    assert_eq!(install.login(), &login_env());
}
