// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::{Binary, STDERR_CAP, Spec, Survivors, Unusable, run};
use crate::locate::{ClientConfig, Install, LoginEnv};
use crate::{ClientError, CredentialVariable, read_overview};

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

fn heartbeat(dir: &Path) -> String {
    format!(
        "(while :; do echo . >> {}; sleep 0.05; done) &",
        pid_in(dir, "beat")
    )
}

fn beats(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("beat")).map_or(0, |text| text.len())
}

async fn still_beating(dir: &Path) -> bool {
    let before = beats(dir);
    sleep(Duration::from_millis(500)).await;
    beats(dir) > before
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
        "(trap '' PIPE; while :; do echo noise 2>/dev/null; echo . >> {}; sleep 0.05; done) &\necho $! > {}\necho marker\nexit 0",
        pid_in(dir.path(), "beat"),
        pid_in(dir.path(), "job")
    );
    for survivors in [Survivors::Sweep, Survivors::SpareIf(|_| true)] {
        let mut spec = sh(&body, BOUND, Duration::from_millis(200));
        spec.survivors = survivors;
        let output = timeout(BOUND + BOUND, run(&spec, &CancellationToken::new()))
            .await
            .expect("bounded")
            .unwrap_or_else(|error| panic!("{survivors:?}: {error:?}"));
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("marker"));
        let job = recorded_pid(dir.path(), "job").await;
        if matches!(survivors, Survivors::Sweep) {
            assert!(gone(job).await, "a swept run left its job");
        } else {
            assert!(
                still_beating(dir.path()).await,
                "a spared run must not signal the job"
            );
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
        "trap 'exit 0' INT\n(trap '' INT; while :; do echo . >> {}; sleep 0.05; done) &\necho $! > {}\nwait",
        pid_in(dir.path(), "beat"),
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
    sleep(Duration::from_millis(700)).await;
    assert!(
        still_beating(dir.path()).await,
        "the descendant must still run in the grace"
    );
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
async fn a_leader_that_exits_just_before_the_timeout_is_not_a_timeout_when_a_job_holds_stdout() {
    let body = "(exec sleep 20) &\nsleep 0.8\necho marker";
    let spec = sh(body, Duration::from_secs(1), Duration::from_secs(1));
    let output = run(&spec, &CancellationToken::new())
        .await
        .expect("the leader finished inside the timeout");
    assert!(String::from_utf8_lossy(&output.stdout).contains("marker"));
}

#[tokio::test]
async fn a_spared_run_returns_the_output_and_leaves_a_job_that_holds_stdout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "{}\necho $! > {}\necho out",
        heartbeat(dir.path()),
        pid_in(dir.path(), "job")
    );
    let mut spec = sh(&body, BOUND, Duration::from_secs(5));
    spec.survivors = Survivors::SpareIf(|_| true);
    let output = run(&spec, &CancellationToken::new()).await.expect("output");
    assert_eq!(output.stdout, b"out\n");
    let job = recorded_pid(dir.path(), "job").await;
    assert!(
        still_beating(dir.path()).await,
        "a spared run must not signal the job"
    );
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
    spec.survivors = Survivors::SpareIf(|_| true);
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
        spec.survivors = Survivors::SpareIf(|_| true);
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
    assert!(
        matches!(
            Binary::check(&program),
            Err(Unusable::Refused(ClientError::NotExecutable { .. }))
        ),
        "a group-writable directory of a group other than admin or wheel is refused"
    );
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

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

fn tool_in(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("mkdir");
    let tool = dir.join("tool");
    std::fs::copy("/bin/sh", &tool).expect("copy");
    chmod(&tool, 0o755);
    tool
}

fn refused(result: Result<Binary, Unusable>) -> bool {
    matches!(
        result,
        Err(Unusable::Refused(ClientError::NotExecutable { .. }))
    )
}

#[test]
fn an_ancestor_anyone_can_write_refuses_the_binary_however_far_up_it_is() {
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("a/b/c"));
    Binary::check(&tool).expect("private ancestors are trusted");
    chmod(&root.path().join("a"), 0o777);
    assert!(refused(Binary::check(&tool)));
    chmod(&root.path().join("a"), 0o1777);
    Binary::check(&tool).expect("a sticky ancestor is trusted");
    chmod(&root.path().join("a"), 0o755);
}

#[test]
fn a_group_writable_ancestor_of_another_group_is_refused_even_when_this_user_owns_it() {
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("a/b"));
    chmod(&root.path().join("a"), 0o775);
    assert!(refused(Binary::check(&tool)));
    chmod(&root.path().join("a"), 0o1775);
    Binary::check(&tool).expect("a sticky ancestor is trusted");
    chmod(&root.path().join("a"), 0o755);
}

#[test]
fn every_hop_of_a_symlink_chain_is_checked() {
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("safe"));
    let open = root.path().join("open");
    std::fs::create_dir(&open).expect("mkdir");
    let hop = open.join("hop");
    std::os::unix::fs::symlink(&tool, &hop).expect("symlink");
    let entry = root.path().join("entry");
    std::os::unix::fs::symlink(&hop, &entry).expect("symlink");
    Binary::check(&entry).expect("a chain through private directories is trusted");
    chmod(&open, 0o777);
    assert!(refused(Binary::check(&entry)));
    chmod(&open, 0o755);
}

#[test]
fn a_directory_that_cannot_be_searched_means_not_installed_there() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("locked"));
    chmod(&root.path().join("locked"), 0o000);
    let result = Binary::check(&tool);
    chmod(&root.path().join("locked"), 0o755);
    assert!(
        matches!(result, Err(Unusable::Inaccessible(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_binary_that_stops_being_trusted_is_refused_at_the_next_spawn() {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("bin");
    let tool = tool_in(&dir);
    let checked = Binary::check(&tool).expect("trusted at first");
    let spec = Spec::new(checked, vec!["-c".to_owned(), ":".to_owned()], SHORT);
    run(&spec, &CancellationToken::new())
        .await
        .expect("a trusted binary runs");
    chmod(&dir, 0o777);
    let result = run(&spec, &CancellationToken::new()).await;
    assert!(
        matches!(result, Err(ClientError::NotExecutable { .. })),
        "{result:?}"
    );
    chmod(&dir, 0o755);
    chmod(&tool, 0o775);
    let result = run(&spec, &CancellationToken::new()).await;
    assert!(
        matches!(result, Err(ClientError::NotExecutable { .. })),
        "{result:?}"
    );
    chmod(&tool, 0o755);
    std::fs::remove_file(&tool).expect("remove");
    let result = run(&spec, &CancellationToken::new()).await;
    assert!(
        matches!(result, Err(ClientError::NotInstalled { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn an_install_that_stops_being_trusted_cannot_be_read() {
    let root = tempfile::tempdir().expect("tempdir");
    let tool = tool_in(&root.path().join("bin"));
    chmod(&tool, 0o775);
    let install = Install::fixture(
        tool.to_str().expect("utf8"),
        LoginEnv::Probed {
            xdg_config: None,
            xdg_cache: None,
        },
    );
    let result = read_overview(
        &install,
        &ClientConfig::default(),
        &CancellationToken::new(),
    )
    .await;
    assert!(
        matches!(result, Err(ClientError::NotExecutable { .. })),
        "{result:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn output_written_before_the_drain_deadline_is_kept_when_the_reader_was_starved() {
    let runs: Vec<_> = (0..16)
        .map(|_| {
            tokio::spawn(async {
                let spec = sh(
                    "(sleep 0.15; printf late) &\nexit 0",
                    BOUND,
                    Duration::from_secs(5),
                );
                run(&spec, &CancellationToken::new()).await
            })
        })
        .collect();
    let starver = tokio::spawn(async {
        sleep(Duration::from_millis(100)).await;
        let until = std::time::Instant::now() + Duration::from_millis(600);
        while std::time::Instant::now() < until {
            std::hint::spin_loop();
        }
    });
    for run in runs {
        let output = run.await.expect("join").expect("the leader exited 0");
        assert_eq!(output.stdout, b"late");
    }
    starver.await.expect("join");
}

#[cfg(target_os = "macos")]
mod acl {
    use std::process::Command;

    use super::{Binary, chmod, refused, tool_in};

    fn grant(path: &std::path::Path, rule: &str) {
        let status = Command::new("/bin/chmod")
            .args(["+a", rule])
            .arg(path)
            .status()
            .expect("chmod");
        assert!(status.success(), "chmod +a {rule}");
    }

    #[test]
    fn a_write_acl_for_everyone_on_the_binary_or_any_ancestor_refuses_the_binary() {
        let root = tempfile::tempdir().expect("tempdir");
        let tool = tool_in(&root.path().join("a/b"));
        Binary::check(&tool).expect("no ACL");
        grant(&tool, "everyone allow write");
        assert!(refused(Binary::check(&tool)));
        Command::new("/bin/chmod")
            .args(["-N"])
            .arg(&tool)
            .status()
            .expect("chmod -N");
        Binary::check(&tool).expect("ACL removed");
        for rule in ["everyone allow add_file", "everyone allow delete_child"] {
            let ancestor = root.path().join("a");
            grant(&ancestor, rule);
            assert!(refused(Binary::check(&tool)), "{rule}");
            Command::new("/bin/chmod")
                .args(["-N"])
                .arg(&ancestor)
                .status()
                .expect("chmod -N");
        }
        chmod(&root.path().join("a"), 0o755);
        Binary::check(&tool).expect("clean again");
    }

    #[test]
    fn a_directory_that_can_only_be_searched_and_a_binary_that_can_only_be_executed_are_accepted() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("a");
        let tool = tool_in(&dir);
        chmod(&tool, 0o311);
        chmod(&dir, 0o311);
        let result = Binary::check(&tool);
        chmod(&dir, 0o755);
        chmod(&tool, 0o755);
        result.expect("a runnable binary in a search-only directory");
    }

    #[test]
    fn a_read_acl_or_an_admin_write_acl_is_trusted() {
        let root = tempfile::tempdir().expect("tempdir");
        let tool = tool_in(&root.path().join("a"));
        grant(&tool, "everyone allow read,execute");
        grant(&tool, "group:admin allow write");
        Binary::check(&tool).expect("read grant and admin write grant");
    }
}

#[tokio::test]
async fn the_credential_variables_of_the_config_reach_the_run_and_nothing_else_does() {
    assert_eq!(
        std::env::var("NEXTEST").as_deref(),
        Ok("1"),
        "run the tests with cargo nextest"
    );
    let install = Install::fixture(
        "/usr/bin/env",
        LoginEnv::Probed {
            xdg_config: None,
            xdg_cache: None,
        },
    );
    let printed = |config: ClientConfig| {
        let install = install.clone();
        async move {
            let output = run(
                &super::spec(&install, &config, Vec::new(), SHORT),
                &CancellationToken::new(),
            )
            .await
            .expect("output");
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
    };
    let closed = printed(ClientConfig::default()).await;
    assert!(!closed.lines().any(|line| line.starts_with("NEXTEST=")));
    let open = printed(ClientConfig {
        credential_variables: vec![CredentialVariable::parse("NEXTEST").expect("name")],
        ..ClientConfig::default()
    })
    .await;
    assert!(open.lines().any(|line| line == "NEXTEST=1"));
    assert!(!open.lines().any(|line| line.starts_with("NEXTEST_RUN_ID=")));
}
