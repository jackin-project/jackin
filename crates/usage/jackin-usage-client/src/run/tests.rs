// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::{Reach, SNAPSHOT_TIMEOUT, STDERR_CAP, Spec, run, spec};
use crate::ClientError;
use crate::locate::{ClientConfig, Install, InstallSource, LoginEnv};

const SHORT: Duration = Duration::from_secs(3);
const BOUND: Duration = Duration::from_secs(20);

fn sh(body: &str, timeout: Duration, grace: Duration) -> Spec {
    let mut spec = Spec::new(
        PathBuf::from("/bin/sh"),
        vec!["-c".to_owned(), format!("{body}\n:")],
        timeout,
    );
    spec.grace = grace;
    spec
}

fn pid_in(dir: &Path, name: &str) -> String {
    format!("'{}/{name}'", dir.display())
}

async fn recorded_pid(dir: &Path, name: &str) -> i32 {
    let path = dir.join(name);
    for _ in 0..1500 {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("the program never recorded {name}");
}

async fn gone(pid: i32) -> bool {
    let Some(pid) = Pid::from_raw(pid) else {
        return true;
    };
    for _ in 0..300 {
        if matches!(test_kill_process(pid), Err(Errno::SRCH)) {
            return true;
        }
        sleep(Duration::from_millis(10)).await;
    }
    false
}

fn alive(pid: i32) -> bool {
    Pid::from_raw(pid).is_some_and(|pid| test_kill_process(pid).is_ok())
}

#[tokio::test]
async fn timeout_returns_after_sigint_when_the_program_exits_on_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "echo $$ > {}\ntrap 'exit 0' INT\nsleep 30",
        pid_in(dir.path(), "pid")
    );
    let started = Instant::now();
    let result = timeout(
        BOUND,
        run(
            &sh(&body, SHORT, Duration::from_secs(5)),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("bounded");
    assert!(matches!(result, Err(ClientError::Timeout { after }) if after == SHORT));
    assert!(started.elapsed() < SHORT + Duration::from_secs(4));
    assert!(gone(recorded_pid(dir.path(), "pid").await).await);
}

#[tokio::test]
async fn timeout_escalates_to_sigkill_for_a_program_that_ignores_sigint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap '' INT\nsleep 30 &\necho $! > {}\necho $$ > {}\nwait",
        pid_in(dir.path(), "child"),
        pid_in(dir.path(), "pid")
    );
    let result = timeout(
        BOUND,
        run(
            &sh(&body, SHORT, Duration::from_millis(200)),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("the SIGKILL step must end a program that ignores SIGINT");
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(gone(recorded_pid(dir.path(), "pid").await).await);
    assert!(gone(recorded_pid(dir.path(), "child").await).await);
}

#[tokio::test]
async fn timeout_sweeps_descendants_that_outlive_a_leader_that_exited_on_sigint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap 'exit 0' INT\nsleep 30 &\necho $! > {}\nwait",
        pid_in(dir.path(), "child")
    );
    let result = timeout(
        BOUND,
        run(
            &sh(&body, SHORT, Duration::from_millis(200)),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("bounded");
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(gone(recorded_pid(dir.path(), "child").await).await);
}

#[tokio::test]
async fn timeout_sweeps_a_grandchild_holding_stdout_after_the_leader_already_exited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "sleep 30 &\necho $! > {}\nexit 0",
        pid_in(dir.path(), "child")
    );
    let result = timeout(
        BOUND,
        run(
            &sh(
                &body,
                Duration::from_millis(500),
                Duration::from_millis(200),
            ),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("bounded");
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(gone(recorded_pid(dir.path(), "child").await).await);
}

#[tokio::test]
async fn cancel_stops_a_program_that_ignores_sigint_after_the_grace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap '' INT\necho $$ > {}\nsleep 30",
        pid_in(dir.path(), "pid")
    );
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let runner = tokio::spawn(async move {
        run(
            &sh(&body, Duration::from_secs(60), Duration::from_millis(200)),
            &cancel,
        )
        .await
    });
    let pid = recorded_pid(dir.path(), "pid").await;
    trigger.cancel();
    let result = timeout(BOUND, runner)
        .await
        .expect("bounded")
        .expect("join");
    assert!(matches!(result, Err(ClientError::Cancelled)));
    assert!(gone(pid).await);
}

#[tokio::test]
async fn cancel_returns_quickly_when_the_program_exits_on_sigint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap 'exit 130' INT\necho $$ > {}\nsleep 30",
        pid_in(dir.path(), "pid")
    );
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let runner = tokio::spawn(async move {
        run(
            &sh(&body, Duration::from_secs(60), Duration::from_secs(5)),
            &cancel,
        )
        .await
    });
    let pid = recorded_pid(dir.path(), "pid").await;
    let started = Instant::now();
    trigger.cancel();
    let result = timeout(BOUND, runner)
        .await
        .expect("bounded")
        .expect("join");
    assert!(matches!(result, Err(ClientError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(gone(pid).await);
}

#[tokio::test]
async fn dropping_the_future_kills_the_whole_process_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap '' INT\nsleep 30 &\necho $! > {}\necho $$ > {}\nwait",
        pid_in(dir.path(), "child"),
        pid_in(dir.path(), "pid")
    );
    let runner = tokio::spawn(async move {
        run(
            &sh(&body, Duration::from_secs(60), Duration::from_secs(5)),
            &CancellationToken::new(),
        )
        .await
    });
    let pid = recorded_pid(dir.path(), "pid").await;
    let child = recorded_pid(dir.path(), "child").await;
    runner.abort();
    assert!(gone(pid).await);
    assert!(gone(child).await);
}

#[tokio::test]
async fn dropping_the_future_in_the_grace_after_the_leader_exited_kills_the_descendant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap 'exit 0' INT\n(trap '' INT; sleep 30) &\necho $! > {}\nwait",
        pid_in(dir.path(), "child")
    );
    let runner = tokio::spawn(async move {
        run(
            &sh(&body, Duration::from_millis(300), Duration::from_secs(30)),
            &CancellationToken::new(),
        )
        .await
    });
    let child = recorded_pid(dir.path(), "child").await;
    sleep(Duration::from_millis(1200)).await;
    assert!(alive(child), "the descendant must still run in the grace");
    runner.abort();
    assert!(gone(child).await, "the descendant outlived the dropped run");
}

#[tokio::test]
async fn a_finished_program_returns_its_output() {
    let output = run(
        &sh("echo done", SHORT, Duration::from_secs(5)),
        &CancellationToken::new(),
    )
    .await
    .expect("output");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"done\n");
}

#[tokio::test]
async fn stdin_is_closed_and_color_is_off() {
    let output = run(
        &sh(
            "printf '%s|' \"$NO_COLOR\"; cat | wc -c",
            SHORT,
            Duration::from_secs(5),
        ),
        &CancellationToken::new(),
    )
    .await
    .expect("output");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).replace(' ', ""),
        "1|0\n"
    );
}

#[tokio::test]
async fn spec_environment_reaches_the_program() {
    let mut spec = sh(
        "printf '%s' \"$XDG_CONFIG_HOME\"",
        SHORT,
        Duration::from_secs(5),
    );
    spec.env.push(("XDG_CONFIG_HOME", "/xdg/config".into()));
    let output = run(&spec, &CancellationToken::new()).await.expect("output");
    assert_eq!(output.stdout, b"/xdg/config");
}

#[tokio::test]
async fn stdout_over_the_cap_is_too_large() {
    let mut spec = sh("head -c 4096 /dev/zero", SHORT, Duration::from_secs(5));
    spec.stdout_cap = 1024;
    let result = run(&spec, &CancellationToken::new()).await;
    assert!(matches!(
        result,
        Err(ClientError::OutputTooLarge { limit: 1024 })
    ));
}

#[tokio::test]
async fn stderr_is_cut_at_its_cap_without_failing_the_run() {
    let output = run(
        &sh(
            "head -c 100000 /dev/zero | tr '\\0' x >&2; exit 3",
            SHORT,
            Duration::from_secs(5),
        ),
        &CancellationToken::new(),
    )
    .await
    .expect("output");
    assert_eq!(output.stderr.len(), STDERR_CAP);
}

#[tokio::test]
async fn a_missing_program_is_not_installed_and_a_plain_file_is_not_executable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("absent");
    let result = run(
        &Spec::new(missing.clone(), Vec::new(), SHORT),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        result,
        Err(ClientError::NotInstalled { searched }) if searched == vec![missing]
    ));
    let plain = dir.path().join("plain");
    std::fs::write(&plain, "text").expect("write");
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let result = run(
        &Spec::new(plain, Vec::new(), SHORT),
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(result, Err(ClientError::NotExecutable { .. })));
}

#[tokio::test]
async fn an_already_cancelled_token_never_starts_the_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("started");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let body = format!("touch {}", pid_in(dir.path(), "started"));
    let result = run(&sh(&body, SHORT, Duration::from_secs(5)), &cancel).await;
    assert!(matches!(result, Err(ClientError::Cancelled)));
    assert!(!marker.exists());
}

#[tokio::test]
async fn leader_reach_returns_without_waiting_for_a_background_job_holding_stdout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "sleep 30 &\necho $! > {}\necho out",
        pid_in(dir.path(), "job")
    );
    let mut spec = sh(&body, SHORT, Duration::from_secs(5));
    spec.reach = Reach::Leader;
    let started = Instant::now();
    let output = run(&spec, &CancellationToken::new()).await.expect("output");
    assert_eq!(output.stdout, b"out\n");
    assert!(started.elapsed() < Duration::from_secs(2));
    let job = recorded_pid(dir.path(), "job").await;
    assert!(alive(job), "a leader-only run must not signal the job");
    if let Some(pid) = Pid::from_raw(job) {
        kill_process(pid, Signal::KILL).unwrap_or_default();
    }
}

#[tokio::test]
async fn leader_reach_bounds_a_hung_leader_without_touching_its_children() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap '' INT\nsleep 4 &\necho $! > {}\nwait",
        pid_in(dir.path(), "job")
    );
    let mut spec = sh(
        &body,
        Duration::from_millis(400),
        Duration::from_millis(400),
    );
    spec.reach = Reach::Leader;
    let started = Instant::now();
    let result = run(&spec, &CancellationToken::new()).await;
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(started.elapsed() < Duration::from_secs(3));
    let job = recorded_pid(dir.path(), "job").await;
    assert!(alive(job));
    if let Some(pid) = Pid::from_raw(job) {
        kill_process(pid, Signal::KILL).unwrap_or_default();
    }
}

fn installed(login: LoginEnv) -> Install {
    Install {
        path: PathBuf::from("/usr/local/bin/jackin"),
        version: "1.0.0".to_owned(),
        commit: None,
        source: InstallSource::Override,
        login,
    }
}

fn xdg(spec: &Spec) -> Vec<(&'static str, String)> {
    spec.env
        .iter()
        .map(|(key, value)| (*key, value.to_string_lossy().into_owned()))
        .collect()
}

#[test]
fn the_login_environment_of_the_install_is_passed_to_the_child() {
    let login = LoginEnv {
        xdg_config_home: Some("/login/config".into()),
        xdg_cache_home: Some("/login/cache".into()),
    };
    let built = spec(
        &installed(login),
        &ClientConfig::default(),
        Vec::new(),
        SNAPSHOT_TIMEOUT,
    );
    assert_eq!(
        xdg(&built),
        vec![
            ("XDG_CONFIG_HOME", "/login/config".to_owned()),
            ("XDG_CACHE_HOME", "/login/cache".to_owned()),
        ]
    );
}

#[test]
fn explicit_config_beats_the_login_environment_per_variable() {
    let login = LoginEnv {
        xdg_config_home: Some("/login/config".into()),
        xdg_cache_home: Some("/login/cache".into()),
    };
    let config = ClientConfig {
        binary_override: None,
        xdg_config_home: Some("/explicit".into()),
        xdg_cache_home: None,
    };
    let built = spec(&installed(login), &config, Vec::new(), SNAPSHOT_TIMEOUT);
    assert_eq!(
        xdg(&built),
        vec![
            ("XDG_CONFIG_HOME", "/explicit".to_owned()),
            ("XDG_CACHE_HOME", "/login/cache".to_owned()),
        ]
    );
}

#[test]
fn no_xdg_source_means_no_xdg_variable() {
    let built = spec(
        &installed(LoginEnv::default()),
        &ClientConfig::default(),
        Vec::new(),
        SNAPSHOT_TIMEOUT,
    );
    assert!(built.env.is_empty());
}
