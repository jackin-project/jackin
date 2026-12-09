// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;
use std::time::Duration;

use jackin_testkit::{PtyCommand, TestResult, guard_within, wait_for_process_exit};
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(60);
const ENTER_SCREEN: &str = "\x1b[?1049h";
const LEAVE_SCREEN: &str = "\x1b[?1049l";

fn config(home: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut text = String::new();
    for name in ["alpha", "beta"] {
        let dir = home.join("code").join(name);
        std::fs::create_dir_all(&dir)?;
        text.push_str(&format!(
            "[workspaces.{name}]\npath = \"{}\"\n\n",
            dir.display()
        ));
    }
    let directory = home.join(".config/jackin");
    std::fs::create_dir_all(&directory)?;
    std::fs::write(directory.join("config.toml"), text)?;
    Ok(())
}

fn shell(home: &Path, script: &str) -> PtyCommand {
    PtyCommand::new("/bin/sh")
        .args(&["-c", script])
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &home.display().to_string())
        .env("TERM", "xterm-256color")
        .env("JACKIN_NO_MOTION", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .cwd(home)
}

fn jackin() -> &'static str {
    env!("CARGO_BIN_EXE_jackin")
}

#[tokio::test]
async fn jackin_with_no_arguments_opens_the_console_on_a_terminal_and_quit_restores_it()
-> TestResult {
    guard_within(LIMIT, async {
        let home = TempDir::new()?;
        config(home.path())?;
        let script = format!(
            "before=$(stty -g); {} ; code=$?; after=$(stty -g); \
             if [ \"$before\" = \"$after\" ]; then echo RESTORED:$code; else echo CHANGED:$code; fi",
            jackin()
        );
        let mut run = shell(home.path(), &script).spawn()?;
        run.wait_for(ENTER_SCREEN).await?;
        let screen = run.wait_for("beta").await?;
        assert!(screen.contains("alpha"), "{screen:?}");
        run.send(b"q")?;
        let done = run.wait_for("RESTORED:").await?;
        assert!(done.contains("RESTORED:0"), "{done:?}");
        let entered = done.find(ENTER_SCREEN).ok_or("no alternate screen")?;
        let left = done.rfind(LEAVE_SCREEN).ok_or("the screen was not left")?;
        assert!(entered < left, "{done:?}");
        assert_eq!(run.exit_code().await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn jackin_with_no_arguments_prints_help_when_stdout_is_not_a_terminal() -> TestResult {
    guard_within(LIMIT, async {
        let home = TempDir::new()?;
        config(home.path())?;
        let script = format!("{} > help.txt; echo EXIT:$?; cat help.txt", jackin());
        let mut run = shell(home.path(), &script).spawn()?;
        let seen = run.wait_for("Usage").await?;
        assert!(seen.contains("EXIT:0"), "{seen:?}");
        assert!(!seen.contains(ENTER_SCREEN), "{seen:?}");
        assert_eq!(run.exit_code().await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn jackin_with_no_arguments_prints_help_when_stdin_is_not_a_terminal() -> TestResult {
    guard_within(LIMIT, async {
        let home = TempDir::new()?;
        config(home.path())?;
        let script = format!("{} < /dev/null; echo EXIT:$?", jackin());
        let mut run = shell(home.path(), &script).spawn()?;
        let seen = run.wait_for("EXIT:").await?;
        assert!(seen.contains("Usage"), "{seen:?}");
        assert!(seen.contains("EXIT:0"), "{seen:?}");
        assert!(!seen.contains(ENTER_SCREEN), "{seen:?}");
        assert_eq!(run.exit_code().await?, 0);
        Ok(())
    })
    .await
}

struct ChildGuard(Option<rustix::process::Pid>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            let _unused = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
}

async fn run_pty_hangup_case(controlling_tty: bool) -> TestResult {
    let home = TempDir::new()?;
    config(home.path())?;
    let mut holder = tokio::process::Command::new("/usr/bin/env")
        .arg(std::env::current_exe()?)
        .args([
            "--exact",
            "console::jackin_exits_when_pty_master_closes",
            "--nocapture",
        ])
        .env(
            "JACKIN_TEST_PTY_HOLDER",
            if controlling_tty { "1" } else { "0" },
        )
        .env("JACKIN_TEST_HOME", home.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = holder.stdout.take().ok_or("missing holder stdout")?;
    let mut lines = tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(stdout));
    let mut ready = None;
    while let Some(line) = lines.next_line().await? {
        if let Some(pid_text) = line.trim().strip_prefix("READY:") {
            ready = Some(pid_text.to_owned());
            break;
        }
    }
    let raw_pid: u32 = ready.ok_or("holder exited without READY:<pid>")?.parse()?;
    let pid = i32::try_from(raw_pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .ok_or("invalid child pid")?;
    let mut child_guard = ChildGuard(Some(pid));

    drop(holder.stdin.take());
    let holder_status = holder.wait().await?;
    assert!(holder_status.success(), "holder failed: {holder_status}");

    if wait_for_process_exit(raw_pid, Duration::from_secs(5)).await? {
        child_guard.0 = None;
        return Ok(());
    }
    Err(format!(
        "jackin (pid {raw_pid}, controlling_tty={controlling_tty}) lingered past 5s after PTY master closed"
    )
    .into())
}

#[tokio::test]
async fn jackin_exits_when_pty_master_closes() -> TestResult {
    if let Ok(controlling) = std::env::var("JACKIN_TEST_PTY_HOLDER") {
        let home =
            Path::new(&std::env::var_os("JACKIN_TEST_HOME").ok_or("missing JACKIN_TEST_HOME")?)
                .to_path_buf();
        let run = PtyCommand::new(jackin())
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home.display().to_string())
            .env("TERM", "xterm-256color")
            .env("JACKIN_NO_MOTION", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .cwd(&home)
            .controlling_tty(controlling == "1")
            .spawn()?;
        run.wait_for(ENTER_SCREEN).await?;
        run.wait_for("beta").await?;
        let pid = run.process_id().ok_or("missing jackin pid")?;
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            let mut out = std::io::stdout().lock();
            std::io::Write::write_all(&mut out, format!("READY:{pid}\n").as_bytes())?;
            std::io::Write::flush(&mut out)?;
            drop(out);
            let mut buf = [0_u8; 1];
            let _unused = std::io::Read::read(&mut std::io::stdin(), &mut buf)?;
            Ok(())
        })
        .await??;
        #[expect(
            clippy::exit,
            reason = "exit immediately to close all PTY master fds without Drop killing jackin or sending VEOF"
        )]
        std::process::exit(0);
    }

    guard_within(LIMIT, async {
        run_pty_hangup_case(true).await?;
        run_pty_hangup_case(false).await?;
        Ok(())
    })
    .await
}
