// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fmt::Display;
use std::path::PathBuf;
use std::time::Duration;

fn passes_through(c: char) -> bool {
    matches!(c, '\'' | '"' | '\\') || c.escape_debug().eq(std::iter::once(c))
}

fn plain(value: impl Display) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        if passes_through(c) {
            out.push(c);
        } else {
            out.extend(c.escape_debug());
        }
    }
    out
}

fn paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| plain(path.display()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn seconds(duration: &Duration) -> String {
    format!("{:.3}s", duration.as_secs_f64())
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    #[error("jackin is not installed; searched {}", paths(.searched))]
    NotInstalled { searched: Vec<PathBuf> },
    #[error("the jackin binary override {} does not exist", plain(.path.display()))]
    OverrideMissing { path: PathBuf },
    #[error("{setting} must be an absolute path: {}", plain(.path.display()))]
    InvalidConfig {
        setting: &'static str,
        path: PathBuf,
    },
    #[error("{} is not executable: {}", plain(.path.display()), plain(.reason))]
    NotExecutable { path: PathBuf, reason: String },
    #[error("{} is not jackin: {}", plain(.path.display()), plain(.output))]
    NotJackin { path: PathBuf, output: String },
    #[error("jackin usage schema {found} is not supported; this client reads schema {expected}")]
    SchemaMismatch { found: u32, expected: u32 },
    #[error("invalid jackin usage document: {}", plain(.detail))]
    InvalidDocument { detail: String },
    #[error("jackin rejected the request: {}", plain(.stderr))]
    Rejected { stderr: String },
    #[error("jackin refused the request: {}", plain(.stderr))]
    Refused { stderr: String },
    #[error("jackin failed with exit code {code}: {}", plain(.stderr))]
    Failed { code: i32, stderr: String },
    #[error("jackin did not finish within {}", seconds(.after))]
    Timeout { after: Duration },
    #[error("the login shell did not finish within {}", seconds(.after))]
    LoginShellTimeout { after: Duration },
    #[error("the jackin request was cancelled")]
    Cancelled,
    #[error("jackin output exceeded {limit} bytes")]
    OutputTooLarge { limit: usize },
    #[error("a usage refresh is already running")]
    RefreshInFlight,
    #[error("invalid usage action: {}", plain(.detail))]
    InvalidAction { detail: String },
    #[error("internal client error: {}", plain(.detail))]
    Internal { detail: String },
}
