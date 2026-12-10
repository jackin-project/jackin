// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::{Path, PathBuf};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::run::{Binary, PROBE_TIMEOUT, Spec, Unusable, overlay, read_overview, run, sanitise};
use crate::{ClientError, SUPPORTED_SCHEMA};

mod login;

use login::Probe;

const BINARY: &str = "jackin";
const SYSTEM_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
const NOT_JACKIN_OUTPUT: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientConfig {
    pub binary_override: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_cache_home: Option<PathBuf>,
}

pub(crate) fn require_absolute(setting: &'static str, path: &Path) -> Result<(), ClientError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(ClientError::InvalidConfig {
            setting,
            path: path.to_path_buf(),
        })
    }
}

impl ClientConfig {
    pub(crate) fn validate(&self) -> Result<(), ClientError> {
        for (setting, path) in [
            ("the binary override", &self.binary_override),
            ("the XDG config home", &self.xdg_config_home),
            ("the XDG cache home", &self.xdg_cache_home),
        ] {
            if let Some(path) = path {
                require_absolute(setting, path)?;
            }
        }
        Ok(())
    }

    fn needs_login_xdg(&self) -> bool {
        self.xdg_config_home.is_none() || self.xdg_cache_home.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallSource {
    Override,
    Path,
    KnownDir,
    LoginShell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeFailure {
    Timeout,
    NonZeroExit,
    NoMarker,
    SpawnFailed,
    UnsupportedShell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginEnv {
    Probed {
        xdg_config: Option<PathBuf>,
        xdg_cache: Option<PathBuf>,
    },
    Unavailable {
        reason: ProbeFailure,
    },
}

impl LoginEnv {
    const NOTHING: Self = Self::Probed {
        xdg_config: None,
        xdg_cache: None,
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    binary: Binary,
    version: String,
    commit: Option<String>,
    source: InstallSource,
    login: LoginEnv,
}

impl Install {
    #[must_use]
    pub fn path(&self) -> &Path {
        self.binary.path()
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    #[must_use]
    pub fn commit(&self) -> Option<&str> {
        self.commit.as_deref()
    }

    #[must_use]
    pub fn source(&self) -> InstallSource {
        self.source
    }

    #[must_use]
    pub fn login(&self) -> &LoginEnv {
        &self.login
    }

    pub(crate) fn binary(&self) -> &Binary {
        &self.binary
    }

    #[cfg(test)]
    pub(crate) fn fixture(path: &str, login: LoginEnv) -> Self {
        Self {
            binary: Binary::unchecked(PathBuf::from(path)),
            version: "1.0.0".to_owned(),
            commit: None,
            source: InstallSource::KnownDir,
            login,
        }
    }
}

pub(crate) fn xdg_env(login: &LoginEnv, config: &ClientConfig) -> Vec<(&'static str, PathBuf)> {
    let (login_config, login_cache) = match login {
        LoginEnv::Probed {
            xdg_config,
            xdg_cache,
        } => (xdg_config.as_ref(), xdg_cache.as_ref()),
        LoginEnv::Unavailable { .. } => (None, None),
    };
    [
        (
            "XDG_CONFIG_HOME",
            config.xdg_config_home.as_ref().or(login_config),
        ),
        (
            "XDG_CACHE_HOME",
            config.xdg_cache_home.as_ref().or(login_cache),
        ),
    ]
    .into_iter()
    .filter_map(|(key, value)| value.map(|value| (key, value.clone())))
    .collect()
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

struct Candidate {
    binary: Binary,
    version: String,
    commit: Option<String>,
    source: InstallSource,
}

impl Candidate {
    fn install(self, login: LoginEnv) -> Install {
        Install {
            binary: self.binary,
            version: self.version,
            commit: self.commit,
            source: self.source,
            login,
        }
    }
}

enum Attempt {
    Missing,
    Inaccessible(ClientError),
    Found(Candidate),
    Failed(ClientError),
}

async fn attempt(
    path: &Path,
    source: InstallSource,
    config: &ClientConfig,
    cancel: &CancellationToken,
) -> Attempt {
    let binary = match Binary::check(path) {
        Ok(binary) => binary,
        Err(Unusable::Absent) => return Attempt::Missing,
        Err(Unusable::Inaccessible(error)) => return Attempt::Inaccessible(error),
        Err(Unusable::Refused(error)) => return Attempt::Failed(error),
    };
    let mut spec = Spec::new(binary.clone(), vec!["--version".to_owned()], PROBE_TIMEOUT);
    spec.env = overlay(&LoginEnv::NOTHING, config);
    let output = match run(&spec, cancel).await {
        Ok(output) => output,
        Err(error) => return Attempt::Failed(error),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    match parse_version(&stdout).filter(|_| output.status.success()) {
        Some((version, commit)) => Attempt::Found(Candidate {
            binary,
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
    config: &'a ClientConfig,
    cancel: &'a CancellationToken,
    searched: Vec<PathBuf>,
    failure: Option<ClientError>,
}

impl Search<'_> {
    async fn try_path(
        &mut self,
        path: PathBuf,
        source: InstallSource,
    ) -> Result<Option<Candidate>, ClientError> {
        if self.searched.contains(&path) {
            return Ok(None);
        }
        let found = attempt(&path, source, self.config, self.cancel).await;
        self.searched.push(path);
        match found {
            Attempt::Found(candidate) => Ok(Some(candidate)),
            Attempt::Missing | Attempt::Inaccessible(_) => Ok(None),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub install: Install,
    pub schema: u32,
}

pub async fn check(
    config: &ClientConfig,
    cancel: &CancellationToken,
) -> Result<Check, ClientError> {
    let install = locate(config, cancel).await?;
    read_overview(&install, config, cancel).await?;
    Ok(Check {
        install,
        schema: SUPPORTED_SCHEMA,
    })
}

async fn enrich(
    candidate: Candidate,
    environment: &Environment,
    config: &ClientConfig,
    cancel: &CancellationToken,
    now: Instant,
) -> Result<Install, ClientError> {
    let login = if config.needs_login_xdg() {
        login::probe(environment, cancel, now).await?.login
    } else {
        LoginEnv::NOTHING
    };
    Ok(candidate.install(login))
}

pub async fn locate_in(
    environment: &Environment,
    config: &ClientConfig,
    cancel: &CancellationToken,
) -> Result<Install, ClientError> {
    locate_in_at(environment, config, cancel, Instant::now()).await
}

/// `locate_in` with the clock injected, so a test can age the remembered login probe failures.
#[doc(hidden)]
pub async fn locate_in_at(
    environment: &Environment,
    config: &ClientConfig,
    cancel: &CancellationToken,
    now: Instant,
) -> Result<Install, ClientError> {
    config.validate()?;
    if let Some(path) = &config.binary_override {
        return match attempt(path, InstallSource::Override, config, cancel).await {
            Attempt::Found(candidate) => enrich(candidate, environment, config, cancel, now).await,
            Attempt::Failed(error) | Attempt::Inaccessible(error) => Err(error),
            Attempt::Missing => Err(ClientError::OverrideMissing { path: path.clone() }),
        };
    }
    let mut search = Search {
        config,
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
            if let Some(candidate) = search.try_path(dir.join(BINARY), source).await? {
                return enrich(candidate, environment, config, cancel, now).await;
            }
        }
    }
    let Probe { login, jackin } = login::probe(environment, cancel, now).await?;
    if let Some(path) = jackin
        && let Some(candidate) = search.try_path(path, InstallSource::LoginShell).await?
    {
        return Ok(candidate.install(login));
    }
    Err(search.finish())
}

#[cfg(test)]
mod tests;
