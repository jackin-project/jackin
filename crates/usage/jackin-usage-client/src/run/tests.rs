// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::{Spec, run};
use crate::ClientError;

const SHORT: Duration = Duration::from_secs(3);
const BOUND: Duration = Duration::from_secs(20);

fn script(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("jackin");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

fn spec(path: PathBuf, timeout: Duration, grace: Duration) -> Spec {
    let mut spec = Spec::new(path, Vec::new(), timeout);
    spec.grace = grace;
    spec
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
    panic!("the child never recorded {name}");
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

#[tokio::test]
async fn timeout_returns_after_sigint_when_the_child_exits_on_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = script(
        dir.path(),
        &format!(
            "echo $$ > '{}/pid'\ntrap 'exit 0' INT\nsleep 30",
            dir.path().display()
        ),
    );
    let started = Instant::now();
    let result = timeout(
        BOUND,
        run(
            &spec(program, SHORT, Duration::from_secs(5)),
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
async fn timeout_escalates_to_sigkill_for_a_child_that_ignores_sigint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = script(
        dir.path(),
        &format!(
            "trap '' INT\nsleep 30 &\necho $! > '{d}/child'\necho $$ > '{d}/pid'\nwait",
            d = dir.path().display()
        ),
    );
    let result = timeout(
        BOUND,
        run(
            &spec(program, SHORT, Duration::from_millis(200)),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("the SIGKILL step must end a child that ignores SIGINT");
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(gone(recorded_pid(dir.path(), "pid").await).await);
    assert!(gone(recorded_pid(dir.path(), "child").await).await);
}

#[tokio::test]
async fn timeout_sweeps_descendants_that_outlive_a_leader_that_exited_on_sigint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = script(
        dir.path(),
        &format!(
            "trap 'exit 0' INT\nsleep 30 &\necho $! > '{d}/child'\nwait",
            d = dir.path().display()
        ),
    );
    let result = timeout(
        BOUND,
        run(
            &spec(program, SHORT, Duration::from_millis(200)),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("bounded");
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    assert!(gone(recorded_pid(dir.path(), "child").await).await);
}

#[tokio::test]
async fn a_leader_that_already_exited_is_never_signalled_through_its_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = script(
        dir.path(),
        &format!(
            "sleep 30 &\necho $! > '{d}/child'\nexit 0",
            d = dir.path().display()
        ),
    );
    let result = timeout(
        BOUND,
        run(
            &spec(
                program,
                Duration::from_millis(500),
                Duration::from_millis(200),
            ),
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("bounded");
    assert!(matches!(result, Err(ClientError::Timeout { .. })));
    let child = recorded_pid(dir.path(), "child").await;
    let pid = Pid::from_raw(child).expect("pid");
    sleep(Duration::from_millis(300)).await;
    assert!(
        !matches!(test_kill_process(pid), Err(Errno::SRCH)),
        "the leader was reaped, so its group must not be signalled"
    );
    kill_process(pid, Signal::KILL).expect("clean up the straggler");
    assert!(gone(child).await);
}

#[tokio::test]
async fn cancel_stops_a_child_that_ignores_sigint_after_the_grace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = script(
        dir.path(),
        &format!(
            "trap '' INT\necho $$ > '{}/pid'\nsleep 30",
            dir.path().display()
        ),
    );
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let runner = tokio::spawn(async move {
        run(
            &spec(program, Duration::from_secs(60), Duration::from_millis(200)),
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
    let program = script(
        dir.path(),
        &format!(
            "trap '' INT\nsleep 30 &\necho $! > '{d}/child'\necho $$ > '{d}/pid'\nwait",
            d = dir.path().display()
        ),
    );
    let runner = tokio::spawn(async move {
        run(
            &spec(program, Duration::from_secs(60), Duration::from_secs(5)),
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
async fn a_finished_child_returns_its_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = script(dir.path(), "echo done");
    let output = run(
        &spec(program, SHORT, Duration::from_secs(5)),
        &CancellationToken::new(),
    )
    .await
    .expect("output");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"done\n");
}
