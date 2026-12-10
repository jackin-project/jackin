// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    #[error("jackin is not installed; searched {searched:?}")]
    NotInstalled { searched: Vec<PathBuf> },
    #[error("{path:?} is not executable: {reason}")]
    NotExecutable { path: PathBuf, reason: String },
    #[error("{path:?} is not jackin: {output}")]
    NotJackin { path: PathBuf, output: String },
    #[error("jackin usage schema {found} is not supported; this client reads schema {expected}")]
    SchemaMismatch { found: u32, expected: u32 },
    #[error("invalid jackin usage document: {detail}")]
    InvalidDocument { detail: String },
    #[error("jackin rejected the request: {stderr}")]
    Rejected { stderr: String },
    #[error("jackin refused the request: {stderr}")]
    Refused { stderr: String },
    #[error("jackin failed with exit code {code}: {stderr}")]
    Failed { code: i32, stderr: String },
    #[error("jackin did not finish within {after:?}")]
    Timeout { after: Duration },
    #[error("the jackin request was cancelled")]
    Cancelled,
    #[error("jackin output exceeded {limit} bytes")]
    OutputTooLarge { limit: usize },
    #[error("a usage refresh is already running")]
    RefreshInFlight,
    #[error("invalid usage action: {detail}")]
    InvalidAction { detail: String },
    #[error("internal client error: {detail}")]
    Internal { detail: String },
}
