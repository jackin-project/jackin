// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::OsString;
use std::future::pending;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::time::Duration;

use rustix::fd::AsFd;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;

use crate::locate::{ClientConfig, Install, LoginEnv, xdg_env};
use crate::{
    AccountDetails, AccountId, ClientError, CredentialVariable, ProviderId, Snapshot,
    decode_details, decode_snapshot,
};

mod spawn;

pub use spawn::ALLOWED_VARIABLES;
pub(crate) use spawn::{Binary, Unusable};

pub(crate) const STDOUT_CAP: usize = 16 * 1024 * 1024;
pub(crate) const STDERR_CAP: usize = 64 * 1024;
pub(crate) const GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);
pub(crate) const DRAIN: Duration = Duration::from_millis(250);
const CHUNK: usize = 8 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Survivors {
    Sweep,
    SpareIf(fn(&Output) -> bool),
}

#[derive(Clone, Debug)]
pub(crate) struct Spec {
    pub(crate) program: Binary,
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(&'static str, OsString)>,
    pub(crate) forward: Vec<CredentialVariable>,
    pub(crate) timeout: Duration,
    pub(crate) grace: Duration,
    pub(crate) stdout_cap: usize,
    pub(crate) survivors: Survivors,
}

impl Spec {
    pub(crate) fn new(program: Binary, args: Vec<String>, timeout: Duration) -> Self {
        Self {
            program,
            args,
            env: Vec::new(),
            forward: Vec::new(),
            timeout,
            grace: GRACE,
            stdout_cap: STDOUT_CAP,
            survivors: Survivors::Sweep,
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
    Timeout,
    Io(io::Error),
}

#[derive(Debug)]
enum Stop {
    Finished(Result<Output, Fault>),
    Cancelled,
}

#[derive(Debug)]
struct Group {
    pgid: Pid,
    spared: bool,
}

impl Group {
    fn signal(&self, signal: Signal) -> bool {
        kill_process_group(self.pgid, signal).is_ok()
    }

    fn lingering(&self) -> bool {
        !self.spared && !matches!(test_kill_process_group(self.pgid), Err(Errno::SRCH))
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.lingering() {
            self.signal(Signal::KILL);
        }
    }
}

fn internal(detail: &str, error: &io::Error) -> ClientError {
    ClientError::Internal {
        detail: format!("{detail}: {error}"),
    }
}

fn drain(pipe: &impl AsFd, into: &mut Vec<u8>, cap: usize) -> Result<(), Fault> {
    let mut chunk = [0_u8; CHUNK];
    while into.len() <= cap {
        match rustix::io::read(pipe, &mut chunk) {
            Ok(0) | Err(Errno::AGAIN) => return Ok(()),
            Ok(read) => into.extend_from_slice(&chunk[..read]),
            Err(Errno::INTR) => {}
            Err(error) => return Err(Fault::Io(io::Error::from(error))),
        }
    }
    Ok(())
}

async fn collect(child: &mut Child, stdout_cap: usize, timeout: Duration) -> Result<Output, Fault> {
    let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(Fault::Io(io::Error::other("child pipes are missing")));
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut out_chunk = [0_u8; CHUNK];
    let mut err_chunk = [0_u8; CHUNK];
    let (mut out_open, mut err_open) = (true, true);
    let mut exited: Option<(ExitStatus, Instant)> = None;
    let deadline = Instant::now() + timeout;
    loop {
        if let Some((status, _)) = exited
            && !out_open
            && !err_open
        {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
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
            () = sleep_until(deadline), if exited.is_none() => return Err(Fault::Timeout),
            waited = child.wait(), if exited.is_none() => {
                exited = Some((waited.map_err(Fault::Io)?, Instant::now() + DRAIN));
            }
            () = async {
                match exited {
                    Some((_, deadline)) => sleep_until(deadline).await,
                    None => pending().await,
                }
            } => {
                if let Some((status, _)) = exited {
                    if out_open {
                        drain(&out, &mut stdout, stdout_cap)?;
                    }
                    if err_open {
                        drain(&err, &mut stderr, STDERR_CAP)?;
                    }
                    if stdout.len() > stdout_cap {
                        return Err(Fault::Overflow);
                    }
                    stderr.truncate(STDERR_CAP);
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
    let mut child = spawn::spawn(&spec.program, &spec.args, &spec.env, &spec.forward)?;
    let pgid = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
        .ok_or_else(|| ClientError::Internal {
            detail: "the child has no process id".to_owned(),
        })?;
    let mut group = Group {
        pgid,
        spared: false,
    };
    let stop = {
        let finished = collect(&mut child, spec.stdout_cap, spec.timeout);
        tokio::select! {
            result = finished => Stop::Finished(result),
            () = cancel.cancelled() => Stop::Cancelled,
        }
    };
    match stop {
        Stop::Finished(Ok(output)) => {
            group.spared = match spec.survivors {
                Survivors::Sweep => false,
                Survivors::SpareIf(spare) => spare(&output),
            };
            Ok(output)
        }
        Stop::Finished(Err(fault)) => {
            terminate(&mut child, &group, spec.grace).await;
            Err(match fault {
                Fault::Timeout => ClientError::Timeout {
                    after: spec.timeout,
                },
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
    let mut spec = Spec::new(install.binary().clone(), args, timeout);
    spec.env = overlay(install.login(), config);
    spec.forward.clone_from(&config.credential_variables);
    spec
}

pub(crate) fn overlay(login: &LoginEnv, config: &ClientConfig) -> Vec<(&'static str, OsString)> {
    xdg_env(login, config)
        .into_iter()
        .map(|(key, value)| (key, value.into_os_string()))
        .collect()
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
    refresh_with_mode(install, config, scope, false, cancel).await
}

pub async fn refresh_scheduled(
    install: &Install,
    config: &ClientConfig,
    scope: &RefreshScope,
    cancel: &CancellationToken,
) -> Result<Snapshot, ClientError> {
    refresh_with_mode(install, config, scope, true, cancel).await
}

async fn refresh_with_mode(
    install: &Install,
    config: &ClientConfig,
    scope: &RefreshScope,
    scheduled: bool,
    cancel: &CancellationToken,
) -> Result<Snapshot, ClientError> {
    let mut args = if scheduled {
        words(&["usage", "refresh", "--scheduled", "--json"])
    } else {
        words(&["usage", "refresh", "--json"])
    };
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

#[cfg(test)]
mod scheduled_tests {
    use std::os::unix::fs::PermissionsExt;

    use tokio_util::sync::CancellationToken;

    use super::{RefreshScope, refresh, refresh_scheduled};
    use crate::locate::{ClientConfig, Install, LoginEnv};
    use crate::{AccountId, ProviderId};

    #[tokio::test]
    async fn refresh_scheduled_passes_scheduled_flag_and_scope_args() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args_log = dir.path().join("args.log");
        let bin = dir.path().join("jackin");
        let fixture = include_str!("../tests/fixtures/usage.json");
        let body = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'jackin 0.1.0'; exit 0; fi\nprintf '%s\\n' \"$@\" > '{}'\ncat <<'JSON'\n{}\nJSON\n",
            args_log.display(),
            fixture
        );
        std::fs::write(&bin, body).expect("write");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let config = ClientConfig {
            binary_override: Some(bin.clone()),
            xdg_config_home: Some(dir.path().join("config")),
            xdg_cache_home: Some(dir.path().join("cache")),
            ..ClientConfig::default()
        };
        let install = Install::fixture(
            bin.to_str().expect("utf8"),
            LoginEnv::Probed {
                xdg_config: config.xdg_config_home.clone(),
                xdg_cache: config.xdg_cache_home.clone(),
            },
        );
        let cancel = CancellationToken::new();

        refresh_scheduled(&install, &config, &RefreshScope::All, &cancel)
            .await
            .expect("scheduled all");
        assert_eq!(
            std::fs::read_to_string(&args_log).expect("read args"),
            "usage\nrefresh\n--scheduled\n--json\n"
        );

        let provider = ProviderId::parse("claude").expect("provider");
        refresh_scheduled(
            &install,
            &config,
            &RefreshScope::Provider(provider),
            &cancel,
        )
        .await
        .expect("scheduled provider");
        assert_eq!(
            std::fs::read_to_string(&args_log).expect("read args"),
            "usage\nrefresh\n--scheduled\n--json\n--provider\nclaude\n"
        );

        let id = AccountId::new(uuid::Uuid::nil());
        refresh_scheduled(&install, &config, &RefreshScope::Account(id), &cancel)
            .await
            .expect("scheduled account");
        assert_eq!(
            std::fs::read_to_string(&args_log).expect("read args"),
            format!(
                "usage\nrefresh\n--scheduled\n--json\n--account\n{}\n",
                uuid::Uuid::nil()
            )
        );

        refresh(&install, &config, &RefreshScope::All, &cancel)
            .await
            .expect("manual all");
        assert_eq!(
            std::fs::read_to_string(&args_log).expect("read args"),
            "usage\nrefresh\n--json\n"
        );
    }
}
