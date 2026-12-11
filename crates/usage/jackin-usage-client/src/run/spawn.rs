// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rustix::process::geteuid;
use tokio::process::{Child, Command};

use crate::{ClientError, CredentialVariable};

const GROUP_WRITE: u32 = 0o020;
const OTHERS_WRITE: u32 = 0o002;
const STICKY: u32 = 0o1000;
const EXECUTE: u32 = 0o111;
const ROOT: u32 = 0;
const WHEEL: u32 = 0;
const ADMIN: u32 = 80;
const SYMLINK_LIMIT: usize = 40;
pub const ALLOWED_VARIABLES: [&str; 35] = [
    "HOME",
    "PATH",
    "TMPDIR",
    "LANG",
    "USER",
    "LOGNAME",
    "SHELL",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "PI_CODING_AGENT_DIR",
    "OMP_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "ZAI_API_KEY",
    "KIMI_API_KEY",
    "MINIMAX_CODE_API_KEY",
    "XIAOMI_TOKEN_PLAN_SGP_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "GROK_SESSION_TOKEN",
    "META_API_KEY",
    "GOOGLE_API_KEY",
    "MIMO_API_KEY",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Binary(PathBuf);

#[derive(Debug)]
pub(crate) enum Unusable {
    Absent,
    Inaccessible(ClientError),
    Refused(ClientError),
}

impl Unusable {
    pub(crate) fn into_error(self, path: &Path) -> ClientError {
        match self {
            Self::Absent => ClientError::NotInstalled {
                searched: vec![path.to_path_buf()],
            },
            Self::Inaccessible(error) | Self::Refused(error) => error,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) kind: Kind,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) mode: u32,
}

pub(crate) const fn trusted_group(gid: u32) -> bool {
    cfg!(target_os = "macos") && matches!(gid, ADMIN | WHEEL)
}

pub(crate) fn distrust(entry: Entry, euid: u32) -> Option<&'static str> {
    if entry.uid != euid && entry.uid != ROOT {
        return Some("is owned by another account");
    }
    let sticky = entry.mode & STICKY != 0;
    match entry.kind {
        Kind::Symlink => None,
        Kind::Other => Some("is not a regular file or directory"),
        Kind::File if entry.mode & EXECUTE == 0 => Some("is not executable"),
        Kind::File if entry.mode & (GROUP_WRITE | OTHERS_WRITE) != 0 => {
            Some("is writable by group or others")
        }
        Kind::Directory if entry.mode & OTHERS_WRITE != 0 && !sticky => {
            Some("is writable by anyone")
        }
        Kind::Directory
            if entry.mode & GROUP_WRITE != 0 && !sticky && !trusted_group(entry.gid) =>
        {
            Some("is writable by a group other than admin or wheel")
        }
        Kind::File | Kind::Directory => None,
    }
}

fn refused(path: &Path, reason: &str) -> Unusable {
    Unusable::Refused(ClientError::NotExecutable {
        path: path.to_path_buf(),
        reason: reason.to_owned(),
    })
}

fn stat(of: &Path, binary: &Path) -> Result<Entry, Unusable> {
    let metadata = std::fs::symlink_metadata(of).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => Unusable::Absent,
        io::ErrorKind::PermissionDenied => Unusable::Inaccessible(ClientError::NotExecutable {
            path: binary.to_path_buf(),
            reason: format!("{}: {error}", of.display()),
        }),
        _ => refused(binary, &format!("{}: {error}", of.display())),
    })?;
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        Kind::Symlink
    } else if file_type.is_dir() {
        Kind::Directory
    } else if file_type.is_file() {
        Kind::File
    } else {
        Kind::Other
    };
    Ok(Entry {
        kind,
        uid: metadata.uid(),
        gid: metadata.gid(),
        mode: metadata.mode(),
    })
}

#[cfg(target_os = "macos")]
fn open_for_acl(of: &Path, entry: Entry) -> io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, open};
    const O_EXEC: u32 = 0x4000_0000;
    let access = if entry.kind == Kind::Directory {
        OFlags::from_bits_retain(O_EXEC) | OFlags::DIRECTORY
    } else {
        OFlags::from_bits_retain(O_EXEC)
    };
    let flags = access | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(open(of, flags, Mode::empty())?)
}

#[cfg(target_os = "macos")]
fn acl_vouch(of: &Path, entry: Entry, euid: u32, binary: &Path) -> Result<(), Unusable> {
    if entry.kind == Kind::Symlink {
        return Ok(());
    }
    let file = open_for_acl(of, entry).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => Unusable::Absent,
        io::ErrorKind::PermissionDenied => Unusable::Inaccessible(ClientError::NotExecutable {
            path: binary.to_path_buf(),
            reason: format!("{}: {error}", of.display()),
        }),
        _ => refused(binary, &format!("{}: {error}", of.display())),
    })?;
    jackin_darwin_acl::verify_trusted_write_access_for_groups(&file, euid, &[ADMIN, WHEEL]).map_err(
        |error| {
            refused(
                binary,
                &format!(
                    "{} grants write access through an ACL: {error}",
                    of.display()
                ),
            )
        },
    )
}

#[cfg(not(target_os = "macos"))]
fn acl_vouch(_of: &Path, _entry: Entry, _euid: u32, _binary: &Path) -> Result<(), Unusable> {
    Ok(())
}

fn vouch(of: &Path, entry: Entry, euid: u32, binary: &Path) -> Result<(), Unusable> {
    match distrust(entry, euid) {
        Some(reason) => Err(refused(binary, &format!("{} {reason}", of.display()))),
        None => acl_vouch(of, entry, euid, binary),
    }
}

fn push_components(stack: &mut Vec<OsString>, path: &Path) {
    let names = path.components().filter_map(|component| match component {
        std::path::Component::Normal(name) => Some(name.to_os_string()),
        std::path::Component::ParentDir => Some(OsString::from("..")),
        _ => None,
    });
    let mut names: Vec<OsString> = names.collect();
    names.reverse();
    stack.extend(names);
}

fn vet(binary: &Path, euid: u32) -> Result<(), Unusable> {
    let mut current = PathBuf::from("/");
    vouch(&current, stat(&current, binary)?, euid, binary)?;
    let mut stack = Vec::new();
    push_components(&mut stack, binary);
    let mut hops = 0_usize;
    while let Some(name) = stack.pop() {
        if name == OsStr::new("..") {
            current.pop();
            continue;
        }
        let next = current.join(&name);
        let entry = stat(&next, binary)?;
        match entry.kind {
            Kind::Symlink => {
                hops += 1;
                if hops > SYMLINK_LIMIT {
                    return Err(refused(binary, "too many levels of symbolic links"));
                }
                vouch(&next, entry, euid, binary)?;
                let target = std::fs::read_link(&next)
                    .map_err(|error| refused(binary, &format!("{}: {error}", next.display())))?;
                if target.is_absolute() {
                    current = PathBuf::from("/");
                }
                push_components(&mut stack, &target);
            }
            Kind::Directory if !stack.is_empty() => {
                vouch(&next, entry, euid, binary)?;
                current = next;
            }
            Kind::File if stack.is_empty() => return vouch(&next, entry, euid, binary),
            Kind::File | Kind::Directory | Kind::Other => {
                return Err(refused(binary, "is not a regular file"));
            }
        }
    }
    Err(refused(binary, "is not a regular file"))
}

impl Binary {
    pub(crate) fn check(path: &Path) -> Result<Self, Unusable> {
        if !path.is_absolute() {
            return Err(refused(path, "not an absolute path"));
        }
        vet(path, geteuid().as_raw())?;
        Ok(Self(path.to_path_buf()))
    }

    pub(crate) fn recheck(&self) -> Result<Self, ClientError> {
        Self::check(&self.0).map_err(|unusable| unusable.into_error(&self.0))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    #[cfg(test)]
    pub(crate) fn unchecked(path: PathBuf) -> Self {
        Self(path)
    }
}

fn kept(key: &OsStr, forward: &[CredentialVariable]) -> bool {
    key.to_str().is_some_and(|key| {
        ALLOWED_VARIABLES.contains(&key)
            || key.starts_with("LC_")
            || forward.iter().any(|variable| variable.as_str() == key)
    })
}

fn spawn_error(program: &Binary, error: &io::Error) -> ClientError {
    match error.kind() {
        io::ErrorKind::NotFound => ClientError::NotInstalled {
            searched: vec![program.path().to_path_buf()],
        },
        io::ErrorKind::PermissionDenied => ClientError::NotExecutable {
            path: program.path().to_path_buf(),
            reason: error.to_string(),
        },
        _ => ClientError::Internal {
            detail: format!("spawning {}: {error}", program.path().display()),
        },
    }
}

pub(crate) fn spawn(
    binary: &Binary,
    args: &[String],
    env: &[(&'static str, OsString)],
    forward: &[CredentialVariable],
) -> Result<Child, ClientError> {
    spawn_inheriting(binary, args, env, forward, std::env::vars_os())
}

fn spawn_inheriting(
    binary: &Binary,
    args: &[String],
    env: &[(&'static str, OsString)],
    forward: &[CredentialVariable],
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<Child, ClientError> {
    let binary = binary.recheck()?;
    let mut command = Command::new(binary.path());
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    for (key, value) in inherited.into_iter().filter(|(key, _)| kept(key, forward)) {
        command.env(key, value);
    }
    command.env("NO_COLOR", "1");
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .spawn()
        .map_err(|error| spawn_error(&binary, &error))
}

#[cfg(test)]
mod tests;
