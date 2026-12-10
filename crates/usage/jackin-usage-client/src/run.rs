// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsString;
use std::future::pending;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, kill_process_group, test_kill_process_group};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

use crate::locate::{ClientConfig, Install, require_absolute, xdg_env};
use crate::{
    AccountDetails, AccountId, ClientError, ProviderId, Snapshot, decode_details, decode_snapshot,
};

pub(crate) const STDOUT_CAP: usize = 16 * 1024 * 1024;
pub(crate) const STDERR_CAP: usize = 64 * 1024;
pub(crate) const GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
const DRAIN_IDLE: Duration = Duration::from_millis(100);
const CHUNK: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    Group,
    Leader,
}

#[derive(Clone, Debug)]
pub(crate) struct Spec {
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(&'static str, OsString)>,
    pub(crate) timeout: Duration,
    pub(crate) grace: Duration,
    pub(crate) stdout_cap: usize,
    pub(crate) reach: Reach,
}

impl Spec {
    pub(crate) fn new(program: PathBuf, args: Vec<String>, timeout: Duration) -> Self {
        Self {
            program,
            args,
            env: Vec::new(),
            timeout,
            grace: GRACE,
            stdout_cap: STDOUT_CAP,
            reach: Reach::Group,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Output {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

#[derive(Debug)]
enum Fault {
    Overflow,
    Io(io::Error),
}

#[derive(Debug)]
enum Stop {
    Finished(Result<Output, Fault>),
    Cancelled,
    TimedOut,
}

#[derive(Debug)]
struct Group {
    pgid: Pid,
    reach: Reach,
}

impl Group {
    fn signal(&self, signal: Signal) -> bool {
        match self.reach {
            Reach::Group => kill_process_group(self.pgid, signal),
            Reach::Leader => kill_process(self.pgid, signal),
        }
        .is_ok()
    }

    fn lingering(&self) -> bool {
        match self.reach {
            Reach::Group => !matches!(test_kill_process_group(self.pgid), Err(Errno::SRCH)),
            Reach::Leader => false,
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.lingering() {
            self.signal(Signal::KILL);
        }
    }
}

fn spawn_error(spec: &Spec, error: &io::Error) -> ClientError {
    match error.kind() {
        io::ErrorKind::NotFound => ClientError::NotInstalled {
            searched: vec![spec.program.clone()],
        },
        io::ErrorKind::PermissionDenied => ClientError::NotExecutable {
            path: spec.program.clone(),
            reason: error.to_string(),
        },
        _ => ClientError::Internal {
            detail: format!("spawning {}: {error}", spec.program.display()),
        },
    }
}

fn internal(detail: &str, error: &io::Error) -> ClientError {
    ClientError::Internal {
        detail: format!("{detail}: {error}"),
    }
}

async fn collect(
    child: &mut Child,
    stdout_cap: usize,
    drain: Option<Duration>,
) -> Result<Output, Fault> {
    let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(Fault::Io(io::Error::other("child pipes are missing")));
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut out_chunk = [0_u8; CHUNK];
    let mut err_chunk = [0_u8; CHUNK];
    let (mut out_open, mut err_open) = (true, true);
    let mut status = None;
    loop {
        if let Some(status) = status
            && !out_open
            && !err_open
        {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        let idle = drain.filter(|_| status.is_some());
        tokio::select! {
            read = out.read(&mut out_chunk), if out_open => {
                let read = read.map_err(Fault::Io)?;
                if read == 0 {
                    out_open = false;
                } else {
                    stdout.extend_from_slice(&out_chunk[..read]);
                    if stdout.len() > stdout_cap {
                        return Err(Fault::Overflow);
                    }
                }
            }
            read = err.read(&mut err_chunk), if err_open => {
                let read = read.map_err(Fault::Io)?;
                if read == 0 {
                    err_open = false;
                } else {
                    let room = STDERR_CAP.saturating_sub(stderr.len()).min(read);
                    stderr.extend_from_slice(&err_chunk[..room]);
                }
            }
            waited = child.wait(), if status.is_none() => {
                status = Some(waited.map_err(Fault::Io)?);
            }
            () = async {
                match idle {
                    Some(idle) => sleep(idle).await,
                    None => pending().await,
                }
            } => {
                if let Some(status) = status {
                    return Ok(Output { status, stdout, stderr });
                }
            }
        }
    }
}

async fn terminate(child: &mut Child, group: &Group, grace: Duration) {
    let mut reaped = !matches!(child.try_wait(), Ok(None));
    if reaped && !group.lingering() {
        return;
    }
    group.signal(Signal::INT);
    let deadline = Instant::now() + grace;
    loop {
        reaped = reaped || !matches!(child.try_wait(), Ok(None));
        if reaped && !group.lingering() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        sleep(POLL).await;
    }
    group.signal(Signal::KILL);
    if !reaped {
        drop(child.wait().await);
    }
}

pub(crate) async fn run(spec: &Spec, cancel: &CancellationToken) -> Result<Output, ClientError> {
    if cancel.is_cancelled() {
        return Err(ClientError::Cancelled);
    }
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    let mut child = command.spawn().map_err(|error| spawn_error(spec, &error))?;
    let pgid = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
        .ok_or_else(|| ClientError::Internal {
            detail: "the child has no process id".to_owned(),
        })?;
    let group = Group {
        pgid,
        reach: spec.reach,
    };
    let drain = (spec.reach == Reach::Leader).then_some(DRAIN_IDLE);
    let stop = {
        let finished = collect(&mut child, spec.stdout_cap, drain);
        tokio::select! {
            result = finished => Stop::Finished(result),
            () = cancel.cancelled() => Stop::Cancelled,
            () = sleep(spec.timeout) => Stop::TimedOut,
        }
    };
    match stop {
        Stop::Finished(Ok(output)) => Ok(output),
        Stop::Finished(Err(fault)) => {
            terminate(&mut child, &group, spec.grace).await;
            Err(match fault {
                Fault::Overflow => ClientError::OutputTooLarge {
                    limit: spec.stdout_cap,
                },
                Fault::Io(error) => internal("reading jackin output", &error),
            })
        }
        Stop::Cancelled => {
            terminate(&mut child, &group, spec.grace).await;
            Err(ClientError::Cancelled)
        }
        Stop::TimedOut => {
            terminate(&mut child, &group, spec.grace).await;
            Err(ClientError::Timeout {
                after: spec.timeout,
            })
        }
    }
}

pub(crate) const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const DETAILS_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const REFRESH_TIMEOUT: Duration = Duration::from_secs(180);
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const STDERR_KEPT: usize = 4 * 1024;
const ERROR_PREFIX: &str = "error: ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefreshScope {
    All,
    Provider(ProviderId),
    Account(AccountId),
}

pub(crate) fn sanitise(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(STDERR_KEPT)]);
    let spaced: String = text
        .chars()
        .map(|c| if matches!(c, '\n' | '\t') { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    let trimmed = spaced.trim();
    trimmed
        .strip_prefix(ERROR_PREFIX)
        .unwrap_or(trimmed)
        .trim()
        .to_owned()
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

pub(crate) fn classify<T>(
    status: ExitStatus,
    stdout: &[u8],
    stderr: &[u8],
    decode: impl FnOnce(&[u8]) -> Result<T, ClientError>,
) -> Result<T, ClientError> {
    let code = exit_code(status);
    match (decode(stdout), code) {
        (Ok(value), 0 | 1 | 4) => Ok(value),
        (Err(error @ ClientError::SchemaMismatch { .. }), _) | (Err(error), 0) => Err(error),
        (_, 2) => Err(ClientError::Rejected {
            stderr: sanitise(stderr),
        }),
        (_, 3) => Err(ClientError::Refused {
            stderr: sanitise(stderr),
        }),
        (_, 130) => Err(ClientError::Cancelled),
        (_, code) => Err(ClientError::Failed {
            code,
            stderr: sanitise(stderr),
        }),
    }
}

pub(crate) fn spec(
    install: &Install,
    config: &ClientConfig,
    args: Vec<String>,
    timeout: Duration,
) -> Spec {
    let mut spec = Spec::new(install.path.clone(), args, timeout);
    spec.env = xdg_env(install, config)
        .into_iter()
        .map(|(key, value)| (key, value.into_os_string()))
        .collect();
    spec
}

async fn invoke<T>(
    install: &Install,
    config: &ClientConfig,
    args: Vec<String>,
    timeout: Duration,
    cancel: &CancellationToken,
    decode: impl FnOnce(&[u8]) -> Result<T, ClientError>,
) -> Result<T, ClientError> {
    config.validate()?;
    require_absolute("the jackin install path", &install.path)?;
    let output = run(&spec(install, config, args, timeout), cancel).await?;
    classify(output.status, &output.stdout, &output.stderr, decode)
}

fn words(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

pub async fn read_overview(
    install: &Install,
    config: &ClientConfig,
    cancel: &CancellationToken,
) -> Result<Snapshot, ClientError> {
    invoke(
        install,
        config,
        words(&["usage", "--json"]),
        SNAPSHOT_TIMEOUT,
        cancel,
        decode_snapshot,
    )
    .await
}

pub async fn refresh(
    install: &Install,
    config: &ClientConfig,
    scope: &RefreshScope,
    cancel: &CancellationToken,
) -> Result<Snapshot, ClientError> {
    let mut args = words(&["usage", "refresh", "--json"]);
    match scope {
        RefreshScope::All => {}
        RefreshScope::Provider(provider) => {
            args.extend(["--provider".to_owned(), provider.as_str().to_owned()]);
        }
        RefreshScope::Account(account) => {
            args.extend(["--account".to_owned(), account.as_uuid().to_string()]);
        }
    }
    invoke(
        install,
        config,
        args,
        REFRESH_TIMEOUT,
        cancel,
        decode_snapshot,
    )
    .await
}

pub async fn read_details(
    install: &Install,
    config: &ClientConfig,
    account: Option<AccountId>,
    cancel: &CancellationToken,
) -> Result<Vec<AccountDetails>, ClientError> {
    let mut args = words(&["usage", "details", "--json"]);
    if let Some(account) = account {
        args.extend(["--account".to_owned(), account.as_uuid().to_string()]);
    }
    invoke(
        install,
        config,
        args,
        DETAILS_TIMEOUT,
        cancel,
        decode_details,
    )
    .await
}

#[cfg(test)]
mod exit_codes;
#[cfg(test)]
mod tests;
