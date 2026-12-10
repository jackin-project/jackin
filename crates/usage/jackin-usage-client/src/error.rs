// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fmt::Display;
use std::path::PathBuf;
use std::time::Duration;

fn is_format_control(c: char) -> bool {
    matches!(
        c,
        '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

fn plain(value: impl Display) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        if c.is_control() || is_format_control(c) {
            out.extend(c.escape_debug());
        } else {
            out.push(c);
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
