// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::ClientError;
use crate::run::{PROBE_TIMEOUT, Spec, run, sanitise};

const BINARY: &str = "jackin";
const SHELL_TIMEOUT: Duration = Duration::from_secs(3);
const JACKIN_PREFIX: &str = "jackin_path=";
const SHELL_SCRIPT: &str = "echo \"jackin_path=$(command -v jackin)\"; echo \"xdg_config=$XDG_CONFIG_HOME\"; echo \"xdg_cache=$XDG_CACHE_HOME\"";
const SYSTEM_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
const NOT_JACKIN_OUTPUT: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientConfig {
    pub binary_override: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_cache_home: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallSource {
    Override,
    Path,
    KnownDir,
    LoginShell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub path: PathBuf,
    pub version: String,
    pub commit: Option<String>,
    pub source: InstallSource,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    pub known_dirs: Vec<PathBuf>,
    pub path_dirs: Vec<PathBuf>,
    pub login_shell: Option<PathBuf>,
}

impl Environment {
    #[must_use]
    pub fn from_process() -> Self {
        let mut known_dirs = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            known_dirs.push(home.join(".local/bin"));
            known_dirs.push(home.join(".cargo/bin"));
        }
        known_dirs.extend(SYSTEM_DIRS.iter().map(PathBuf::from));
        let path_dirs =
            std::env::var_os("PATH").map_or_default(|path| std::env::split_paths(&path).collect());
        Self {
            known_dirs,
            path_dirs,
            login_shell: std::env::var_os("SHELL").map(PathBuf::from),
        }
    }
}

#[derive(Debug, Default)]
struct ShellProbe {
    jackin: Option<PathBuf>,
    xdg_config_home: Option<PathBuf>,
    xdg_cache_home: Option<PathBuf>,
}

static LOGIN_SHELL: OnceCell<ShellProbe> = OnceCell::const_new();

pub(crate) fn login_shell_xdg() -> (Option<PathBuf>, Option<PathBuf>) {
    LOGIN_SHELL.get().map_or((None, None), |probe| {
        (probe.xdg_config_home.clone(), probe.xdg_cache_home.clone())
    })
}

fn absolute(text: &str) -> Option<PathBuf> {
    let path = PathBuf::from(text.trim());
    path.is_absolute().then_some(path)
}

fn parse_probe(stdout: &str) -> ShellProbe {
    let mut probe = ShellProbe::default();
    for line in stdout.lines() {
        if let Some(value) = line.strip_prefix("xdg_config=") {
            probe.xdg_config_home = absolute(value);
        } else if let Some(value) = line.strip_prefix("xdg_cache=") {
            probe.xdg_cache_home = absolute(value);
        } else if let Some(value) = line.strip_prefix(JACKIN_PREFIX) {
            probe.jackin = probe.jackin.take().or_else(|| absolute(value));
        }
    }
    probe
}

async fn probe_login_shell(
    shell: &Path,
    cancel: &CancellationToken,
) -> Result<ShellProbe, ClientError> {
    let args = vec!["-lc".to_owned(), SHELL_SCRIPT.to_owned()];
    match run(&Spec::new(shell.to_path_buf(), args, SHELL_TIMEOUT), cancel).await {
        Ok(output) => Ok(parse_probe(&String::from_utf8_lossy(&output.stdout))),
        Err(ClientError::Cancelled) => Err(ClientError::Cancelled),
        Err(_) => Ok(ShellProbe::default()),
    }
}

fn parse_version(stdout: &str) -> Option<(String, Option<String>)> {
    let rest = stdout
        .strip_suffix('\n')
        .unwrap_or(stdout)
        .strip_prefix("jackin ")?;
    let (version, commit) = match rest.split_once(' ') {
        None => (rest, None),
        Some((version, tail)) => {
            let hash = tail.strip_prefix('(')?.strip_suffix(')')?;
            let valid = (7..=8).contains(&hash.len())
                && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            if !valid {
                return None;
            }
            (version, Some(hash))
        }
    };
    let clean = !version.is_empty() && !version.contains(char::is_whitespace);
    clean.then(|| (version.to_owned(), commit.map(str::to_owned)))
}

enum Attempt {
    Missing,
    Found(Install),
    Failed(ClientError),
}

fn check_file(path: &Path) -> Result<(), Option<ClientError>> {
    let not_executable = |reason: &str| {
        Some(ClientError::NotExecutable {
            path: path.to_path_buf(),
            reason: reason.to_owned(),
        })
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(None),
        Err(error) => return Err(not_executable(&error.to_string())),
    };
    let mode = metadata.permissions().mode();
    if !metadata.is_file() {
        Err(not_executable("not a regular file"))
    } else if mode & 0o111 == 0 {
        Err(not_executable("not executable"))
    } else if mode & 0o022 != 0 {
        Err(not_executable("writable by group or others"))
    } else {
        Ok(())
    }
}

async fn attempt(path: &Path, source: InstallSource, cancel: &CancellationToken) -> Attempt {
    match check_file(path) {
        Err(None) => return Attempt::Missing,
        Err(Some(error)) => return Attempt::Failed(error),
        Ok(()) => {}
    }
    let spec = Spec::new(
        path.to_path_buf(),
        vec!["--version".to_owned()],
        PROBE_TIMEOUT,
    );
    let output = match run(&spec, cancel).await {
        Ok(output) => output,
        Err(error) => return Attempt::Failed(error),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    match parse_version(&stdout).filter(|_| output.status.success()) {
        Some((version, commit)) => Attempt::Found(Install {
            path: path.to_path_buf(),
            version,
            commit,
            source,
        }),
        None => Attempt::Failed(ClientError::NotJackin {
            path: path.to_path_buf(),
            output: sanitise(&output.stdout[..output.stdout.len().min(NOT_JACKIN_OUTPUT)]),
        }),
    }
}

struct Search<'a> {
    cancel: &'a CancellationToken,
    searched: Vec<PathBuf>,
    failure: Option<ClientError>,
}

impl Search<'_> {
    async fn try_path(
        &mut self,
        path: PathBuf,
        source: InstallSource,
    ) -> Result<Option<Install>, ClientError> {
        if self.searched.contains(&path) {
            return Ok(None);
        }
        let found = attempt(&path, source, self.cancel).await;
        self.searched.push(path);
        match found {
            Attempt::Found(install) => Ok(Some(install)),
            Attempt::Missing => Ok(None),
            Attempt::Failed(ClientError::Cancelled) => Err(ClientError::Cancelled),
            Attempt::Failed(error) => {
                self.failure.get_or_insert(error);
                Ok(None)
            }
        }
    }

    fn finish(self) -> ClientError {
        self.failure.unwrap_or(ClientError::NotInstalled {
            searched: self.searched,
        })
    }
}

pub async fn locate(
    config: &ClientConfig,
    cancel: &CancellationToken,
) -> Result<Install, ClientError> {
    locate_in(&Environment::from_process(), config, cancel).await
}

pub async fn locate_in(
    environment: &Environment,
    config: &ClientConfig,
    cancel: &CancellationToken,
) -> Result<Install, ClientError> {
    if let Some(path) = &config.binary_override {
        return match attempt(path, InstallSource::Override, cancel).await {
            Attempt::Found(install) => Ok(install),
            Attempt::Failed(error) => Err(error),
            Attempt::Missing => Err(ClientError::NotInstalled {
                searched: vec![path.clone()],
            }),
        };
    }
    let mut search = Search {
        cancel,
        searched: Vec::new(),
        failure: None,
    };
    let sources = [
        (&environment.known_dirs, InstallSource::KnownDir),
        (&environment.path_dirs, InstallSource::Path),
    ];
    for (dirs, source) in sources {
        for dir in dirs.iter().filter(|dir| dir.is_absolute()) {
            if let Some(install) = search.try_path(dir.join(BINARY), source).await? {
                return Ok(install);
            }
        }
    }
    if let Some(shell) = &environment.login_shell {
        let probe = LOGIN_SHELL
            .get_or_try_init(|| probe_login_shell(shell, cancel))
            .await?;
        if let Some(path) = probe.jackin.clone()
            && let Some(install) = search.try_path(path, InstallSource::LoginShell).await?
        {
            return Ok(install);
        }
    }
    Err(search.finish())
}
