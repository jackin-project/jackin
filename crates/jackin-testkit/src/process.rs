// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::{Instant, sleep};

const POLL: Duration = Duration::from_millis(25);

fn ps_output_means_exited(success: bool, stdout: &[u8]) -> bool {
    if !success {
        return true;
    }
    let text = String::from_utf8_lossy(stdout);
    let stat = text.trim();
    stat.is_empty() || stat.starts_with(['Z', 'z'])
}

pub async fn run_env_output(
    program: &Path,
    args: &[&str],
    env: &[(&str, &OsStr)],
) -> io::Result<Output> {
    let mut command = Command::new("/usr/bin/env");
    command.arg(program).args(args).kill_on_drop(true);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().await
}

pub async fn wait_for_process_exit(pid: u32, limit: Duration) -> io::Result<bool> {
    let pid_arg = pid.to_string();
    let deadline = Instant::now() + limit;
    loop {
        let output = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid_arg])
            .output()
            .await?;
        if ps_output_means_exited(output.status.success(), &output.stdout) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_output_recognizes_reaped_zombie_and_live_states() {
        assert!(ps_output_means_exited(false, b"S+\n"));
        assert!(ps_output_means_exited(true, b""));
        assert!(ps_output_means_exited(true, b"   \n"));
        assert!(ps_output_means_exited(true, b"Z\n"));
        assert!(ps_output_means_exited(true, b" Z+\n"));
        assert!(ps_output_means_exited(true, b"z\n"));
        assert!(!ps_output_means_exited(true, b"S+\n"));
        assert!(!ps_output_means_exited(true, b" Ss+\n"));
        assert!(!ps_output_means_exited(true, b"R\n"));
    }

    #[tokio::test]
    async fn wait_for_process_exit_observes_running_zombie_and_reaped_child()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut live = Command::new("/bin/sh")
            .args(["-c", "sleep 5"])
            .kill_on_drop(true)
            .spawn()?;
        let live_pid = live.id().ok_or("missing live child pid")?;
        assert!(!wait_for_process_exit(live_pid, Duration::from_millis(60)).await?);
        live.kill().await?;
        let _status = live.wait().await?;
        assert!(wait_for_process_exit(live_pid, Duration::from_secs(1)).await?);

        let mut zombie = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .kill_on_drop(true)
            .spawn()?;
        let zombie_pid = zombie.id().ok_or("missing zombie child pid")?;
        let exited = wait_for_process_exit(zombie_pid, Duration::from_secs(2)).await?;
        let _status = zombie.wait().await?;
        assert!(exited);
        Ok(())
    }
}
