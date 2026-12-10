// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::{Child, Command};

use crate::ClientError;

const WRITABLE_BY_GROUP_OR_OTHERS: u32 = 0o022;
const WRITABLE_BY_ANYONE: u32 = 0o002;
const STICKY: u32 = 0o1000;
const KEPT_VARIABLES: [&str; 8] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "TMPDIR", "TERM",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inherit {
    Everything,
    Allowlist,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Binary(PathBuf);

#[derive(Debug)]
pub(crate) enum Unusable {
    Absent,
    Refused(ClientError),
}

fn refused(path: &Path, reason: &str) -> Unusable {
    Unusable::Refused(ClientError::NotExecutable {
        path: path.to_path_buf(),
        reason: reason.to_owned(),
    })
}

fn mode_of(path: &Path) -> io::Result<(bool, u32)> {
    let metadata = std::fs::metadata(path)?;
    Ok((metadata.is_file(), metadata.permissions().mode()))
}

impl Binary {
    pub(crate) fn check(path: &Path) -> Result<Self, Unusable> {
        if !path.is_absolute() {
            return Err(refused(path, "not an absolute path"));
        }
        let (is_file, mode) = match mode_of(path) {
            Ok(found) => found,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Unusable::Absent),
            Err(error) => return Err(refused(path, &error.to_string())),
        };
        if !is_file {
            return Err(refused(path, "not a regular file"));
        }
        if mode & 0o111 == 0 {
            return Err(refused(path, "not executable"));
        }
        if mode & WRITABLE_BY_GROUP_OR_OTHERS != 0 {
            return Err(refused(path, "writable by group or others"));
        }
        let resolved =
            std::fs::canonicalize(path).map_err(|error| refused(path, &error.to_string()))?;
        for file in [path, resolved.as_path()] {
            let directory = file
                .parent()
                .ok_or_else(|| refused(path, "has no directory"))?;
            let (_, mode) =
                mode_of(directory).map_err(|error| refused(path, &error.to_string()))?;
            if mode & WRITABLE_BY_ANYONE != 0 && mode & STICKY == 0 {
                return Err(refused(path, "its directory is writable by anyone"));
            }
        }
        Ok(Self(path.to_path_buf()))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    #[cfg(test)]
    pub(crate) fn unchecked(path: PathBuf) -> Self {
        Self(path)
    }
}

fn kept(key: &OsStr) -> bool {
    key.to_str()
        .is_some_and(|key| KEPT_VARIABLES.contains(&key) || key.starts_with("LC_"))
}

pub(crate) fn spawn(
    binary: &Binary,
    args: &[String],
    inherit: Inherit,
    env: &[(&'static str, OsString)],
) -> io::Result<Child> {
    let mut command = Command::new(binary.path());
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    if inherit == Inherit::Allowlist {
        command.env_clear();
        for (key, value) in std::env::vars_os().filter(|(key, _)| kept(key)) {
            command.env(key, value);
        }
    }
    command.env("NO_COLOR", "1");
    for (key, value) in env {
        command.env(key, value);
    }
    command.spawn()
}
