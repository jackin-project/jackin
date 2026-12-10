// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::{Binary, Inherit, SNAPSHOT_TIMEOUT, STDERR_CAP, Spec, Survivors, Unusable, run, spec};
use crate::ClientError;
use crate::locate::{ClientConfig, Install, LoginEnv, ProbeFailure};

const SHORT: Duration = Duration::from_secs(3);
const BOUND: Duration = Duration::from_secs(20);
const GRACE_NEVER_REACHED: Duration = Duration::from_secs(3600);

fn sh(body: &str, timeout: Duration, grace: Duration) -> Spec {
    let mut spec = Spec::new(
        Binary::check(Path::new("/bin/sh")).expect("sh"),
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
    let result = timeout(
        BOUND,
        run(
            &sh(&body, SHORT, GRACE_NEVER_REACHED),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("bounded");
    assert!(matches!(result, Err(ClientError::Timeout { after }) if after == SHORT));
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
async fn a_grandchild_holding_stdout_after_the_leader_exited_zero_gives_the_output_and_is_swept() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "sleep 30 &\necho $! > {}\necho out\nexit 0",
        pid_in(dir.path(), "child")
    );
    let output = timeout(
        BOUND,
        run(
            &sh(&body, BOUND, Duration::from_millis(200)),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("bounded")
    .expect("the leader exited 0, so its output stands");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"out\n");
    assert!(gone(recorded_pid(dir.path(), "child").await).await);
}

#[tokio::test]
async fn a_chatty_background_job_cannot_keep_a_finished_run_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "(while :; do echo noise; sleep 0.05; done) &\necho $! > {}\necho marker\nexit 0",
        pid_in(dir.path(), "job")
    );
    for survivors in [Survivors::Sweep, Survivors::Spare] {
        let mut spec = sh(&body, BOUND, Duration::from_millis(200));
        spec.survivors = survivors;
        let output = timeout(BOUND + BOUND, run(&spec, &CancellationToken::new()))
            .await
            .expect("bounded")
            .unwrap_or_else(|error| panic!("{survivors:?}: {error:?}"));
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("marker"));
        let job = recorded_pid(dir.path(), "job").await;
        if survivors == Survivors::Sweep {
            assert!(gone(job).await, "a swept run left its job");
        } else {
            assert!(alive(job), "a spared run must not signal the job");
            if let Some(pid) = Pid::from_raw(job) {
                kill_process(pid, Signal::KILL).unwrap_or_default();
            }
        }
    }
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
async fn cancel_ends_a_program_that_exits_on_sigint_without_waiting_for_the_grace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap 'exit 130' INT\nmkfifo {fifo}\necho $$ > {pid}\nread line < {fifo}",
        fifo = pid_in(dir.path(), "gate"),
        pid = pid_in(dir.path(), "pid")
    );
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let runner = tokio::spawn(async move {
        run(
            &sh(&body, Duration::from_secs(60), GRACE_NEVER_REACHED),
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
async fn a_spared_run_returns_the_output_and_leaves_a_job_that_holds_stdout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "sleep 30 &\necho $! > {}\necho out",
        pid_in(dir.path(), "job")
    );
    let mut spec = sh(&body, BOUND, Duration::from_secs(5));
    spec.survivors = Survivors::Spare;
    let output = run(&spec, &CancellationToken::new()).await.expect("output");
    assert_eq!(output.stdout, b"out\n");
    let job = recorded_pid(dir.path(), "job").await;
    assert!(alive(job), "a spared run must not signal the job");
    if let Some(pid) = Pid::from_raw(job) {
        kill_process(pid, Signal::KILL).unwrap_or_default();
    }
}

#[tokio::test]
async fn a_spared_run_that_times_out_sweeps_the_whole_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap '' INT\nsleep 30 &\necho $! > {}\necho $$ > {}\nwait",
        pid_in(dir.path(), "job"),
        pid_in(dir.path(), "pid")
    );
    let mut spec = sh(
        &body,
        Duration::from_millis(400),
        Duration::from_millis(200),
    );
    spec.survivors = Survivors::Spare;
    let result = timeout(BOUND, run(&spec, &CancellationToken::new()))
        .await
        .expect("bounded");
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(gone(recorded_pid(dir.path(), "pid").await).await);
    assert!(gone(recorded_pid(dir.path(), "job").await).await);
}

#[tokio::test]
async fn dropping_a_spared_run_in_flight_kills_the_whole_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "trap '' INT\nsleep 30 &\necho $! > {}\necho $$ > {}\nwait",
        pid_in(dir.path(), "job"),
        pid_in(dir.path(), "pid")
    );
    let runner = tokio::spawn(async move {
        let mut spec = sh(&body, Duration::from_secs(60), Duration::from_secs(5));
        spec.survivors = Survivors::Spare;
        run(&spec, &CancellationToken::new()).await
    });
    let pid = recorded_pid(dir.path(), "pid").await;
    let job = recorded_pid(dir.path(), "job").await;
    runner.abort();
    assert!(gone(pid).await);
    assert!(gone(job).await);
}

#[tokio::test]
async fn a_spawn_needs_an_absolute_executable_that_nobody_else_can_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("absent");
    assert!(matches!(Binary::check(&missing), Err(Unusable::Absent)));
    let plain = dir.path().join("plain");
    std::fs::write(&plain, "text").expect("write");
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    assert!(matches!(
        Binary::check(&plain),
        Err(Unusable::Refused(ClientError::NotExecutable { .. }))
    ));
    assert!(matches!(
        Binary::check(Path::new("sh")),
        Err(Unusable::Refused(ClientError::NotExecutable { .. }))
    ));
    let loose = dir.path().join("loose");
    std::fs::create_dir(&loose).expect("mkdir");
    let program = loose.join("tool");
    std::fs::copy("/bin/sh", &program).expect("copy");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    Binary::check(&program).expect("a private directory is trusted");
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    Binary::check(&program).expect("a group-writable directory is trusted, as Homebrew's is");
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o1777)).expect("chmod");
    Binary::check(&program).expect("a sticky world-writable directory is trusted");
    for mode in [0o777, 0o757] {
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(mode)).expect("chmod");
        assert!(
            matches!(
                Binary::check(&program),
                Err(Unusable::Refused(ClientError::NotExecutable { .. }))
            ),
            "{mode:o}"
        );
    }
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[tokio::test]
async fn an_allowlisted_run_sees_only_the_allowlisted_environment() {
    let mut spec = sh("env", BOUND, Duration::from_secs(5));
    spec.inherit = Inherit::Allowlist;
    spec.env.push(("XDG_CONFIG_HOME", "/xdg/config".into()));
    let output = run(&spec, &CancellationToken::new()).await.expect("output");
    let text = String::from_utf8_lossy(&output.stdout);
    let keys: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect();
    assert!(keys.contains(&"XDG_CONFIG_HOME") && keys.contains(&"NO_COLOR"));
    let shell_added = ["PWD", "OLDPWD", "SHLVL", "_"];
    for key in keys {
        assert!(
            ALLOWED.contains(&key) || key.starts_with("LC_") || shell_added.contains(&key),
            "{key} leaked into the probe environment"
        );
    }
}

const ALLOWED: [&str; 11] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TMPDIR",
    "TERM",
    "NO_COLOR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
];

fn installed(login: LoginEnv) -> Install {
    Install::fixture("/usr/local/bin/jackin", login)
}

fn xdg(spec: &Spec) -> Vec<(&'static str, String)> {
    spec.env
        .iter()
        .map(|(key, value)| (*key, value.to_string_lossy().into_owned()))
        .collect()
}

#[test]
fn the_login_environment_of_the_install_is_passed_to_the_child() {
    let login = LoginEnv::Probed {
        xdg_config: Some("/login/config".into()),
        xdg_cache: Some("/login/cache".into()),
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
    let login = LoginEnv::Probed {
        xdg_config: Some("/login/config".into()),
        xdg_cache: Some("/login/cache".into()),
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
    for login in [
        LoginEnv::Probed {
            xdg_config: None,
            xdg_cache: None,
        },
        LoginEnv::Unavailable {
            reason: ProbeFailure::Timeout,
        },
    ] {
        let built = spec(
            &installed(login),
            &ClientConfig::default(),
            Vec::new(),
            SNAPSHOT_TIMEOUT,
        );
        assert!(built.env.is_empty());
    }
}

#[test]
fn an_unavailable_login_probe_still_lets_explicit_config_through() {
    let config = ClientConfig {
        binary_override: None,
        xdg_config_home: Some("/explicit".into()),
        xdg_cache_home: None,
    };
    let built = spec(
        &installed(LoginEnv::Unavailable {
            reason: ProbeFailure::NonZeroExit,
        }),
        &config,
        Vec::new(),
        SNAPSHOT_TIMEOUT,
    );
    assert_eq!(
        xdg(&built),
        vec![("XDG_CONFIG_HOME", "/explicit".to_owned())]
    );
}
