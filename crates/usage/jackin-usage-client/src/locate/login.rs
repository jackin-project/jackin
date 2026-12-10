// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{BINARY, Environment, LoginEnv, ProbeFailure};
use crate::ClientError;
use crate::run::{Binary, Output, Spec, Survivors, run};

const TIMEOUT: Duration = Duration::from_secs(3);
const FAILURE_MEMORY: Duration = Duration::from_secs(60);
const UNSUPPORTED_SHELLS: [&str; 2] = ["csh", "tcsh"];
const JACKIN_PREFIX: &str = "jackin_path=";
const MARKER: &str = "jackin_probe=end";
const SCRIPT: &str = "echo \"jackin_path=$(command -v jackin)\"; echo \"xdg_config=$XDG_CONFIG_HOME\"; echo \"xdg_cache=$XDG_CACHE_HOME\"; echo jackin_probe=end";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Probe {
    pub(super) login: LoginEnv,
    pub(super) jackin: Option<PathBuf>,
}

impl Probe {
    pub(super) fn unavailable(reason: ProbeFailure) -> Self {
        Self {
            login: LoginEnv::Unavailable { reason },
            jackin: None,
        }
    }
}

#[derive(Debug, Default)]
enum Slot {
    #[default]
    Empty,
    Probed(Probe),
    Failed(Instant, ProbeFailure),
}

fn remembered(slot: &Slot, now: Instant) -> Option<Probe> {
    match slot {
        Slot::Empty => None,
        Slot::Probed(probe) => Some(probe.clone()),
        Slot::Failed(at, reason) => (now.saturating_duration_since(*at) < FAILURE_MEMORY)
            .then(|| Probe::unavailable(*reason)),
    }
}

type SharedSlot = Arc<AsyncMutex<Slot>>;

static SLOTS: Mutex<BTreeMap<PathBuf, SharedSlot>> = Mutex::new(BTreeMap::new());

fn slot_for(shell: &Path) -> SharedSlot {
    let mut slots = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(slots.entry(shell.to_path_buf()).or_default())
}

fn absolute(text: &str) -> Option<PathBuf> {
    let path = PathBuf::from(text.trim());
    path.is_absolute().then_some(path)
}

fn parse(stdout: &str) -> Option<Probe> {
    let mut jackin = None;
    let mut xdg_config = None;
    let mut xdg_cache = None;
    let mut complete = false;
    for line in stdout.lines() {
        if line == MARKER {
            complete = true;
        } else if let Some(value) = line.strip_prefix("xdg_config=") {
            xdg_config = absolute(value);
        } else if let Some(value) = line.strip_prefix("xdg_cache=") {
            xdg_cache = absolute(value);
        } else if let Some(value) = line.strip_prefix(JACKIN_PREFIX) {
            jackin = jackin.or_else(|| {
                absolute(value).filter(|path| path.file_name().is_some_and(|name| name == BINARY))
            });
        }
    }
    complete.then_some(Probe {
        login: LoginEnv::Probed {
            xdg_config,
            xdg_cache,
        },
        jackin,
    })
}

fn classify(output: &Output) -> Probe {
    if output.status.success() {
        parse(&String::from_utf8_lossy(&output.stdout))
            .unwrap_or_else(|| Probe::unavailable(ProbeFailure::NoMarker))
    } else {
        Probe::unavailable(ProbeFailure::NonZeroExit)
    }
}

fn probed(output: &Output) -> bool {
    matches!(classify(output).login, LoginEnv::Probed { .. })
}

fn unsupported(shell: &Path) -> bool {
    shell
        .file_name()
        .is_some_and(|name| UNSUPPORTED_SHELLS.iter().any(|csh| name == *csh))
}

async fn probe_shell(shell: &Path, cancel: &CancellationToken) -> Result<Probe, ClientError> {
    if unsupported(shell) {
        return Ok(Probe::unavailable(ProbeFailure::UnsupportedShell));
    }
    let Ok(binary) = Binary::check(shell) else {
        return Ok(Probe::unavailable(ProbeFailure::SpawnFailed));
    };
    let mut spec = Spec::new(binary, vec!["-lc".to_owned(), SCRIPT.to_owned()], TIMEOUT);
    spec.survivors = Survivors::SpareIf(probed);
    match run(&spec, cancel).await {
        Ok(output) => Ok(classify(&output)),
        Err(ClientError::Cancelled) => Err(ClientError::Cancelled),
        Err(ClientError::Timeout { .. }) => Ok(Probe::unavailable(ProbeFailure::Timeout)),
        Err(ClientError::NotInstalled { .. } | ClientError::NotExecutable { .. }) => {
            Ok(Probe::unavailable(ProbeFailure::SpawnFailed))
        }
        Err(_) => Ok(Probe::unavailable(ProbeFailure::NoMarker)),
    }
}

pub(super) async fn probe(
    environment: &Environment,
    cancel: &CancellationToken,
    now: Instant,
) -> Result<Probe, ClientError> {
    let Some(shell) = &environment.login_shell else {
        return Ok(Probe::unavailable(ProbeFailure::SpawnFailed));
    };
    let mut slot = tokio::select! {
        slot = slot_for(shell).lock_owned() => slot,
        () = cancel.cancelled() => return Err(ClientError::Cancelled),
    };
    if let Some(known) = remembered(&slot, now) {
        return Ok(known);
    }
    let probe = probe_shell(shell, cancel).await?;
    *slot = match &probe.login {
        LoginEnv::Probed { .. } => Slot::Probed(probe.clone()),
        LoginEnv::Unavailable {
            reason: reason @ (ProbeFailure::Timeout | ProbeFailure::UnsupportedShell),
        } => Slot::Failed(now, *reason),
        LoginEnv::Unavailable { .. } => Slot::Empty,
    };
    Ok(probe)
}

#[cfg(test)]
mod tests;
