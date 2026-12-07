// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{BrowserCaptureError, CaptureMode};
use crate::accounts::ConnectionError;

const DEVTOOLS_POLL: Duration = Duration::from_millis(50);
const DEVTOOLS_TIMEOUT: Duration = Duration::from_secs(15);
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
const TERM_EXIT_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserExecutable {
    MacOsChrome,
    MacOsChromeCanary,
    MacOsChromium,
    MacOsBrave,
    MacOsEdge,
    HomebrewArmChromium,
    HomebrewIntelChromium,
    PathGoogleChrome,
    PathGoogleChromeStable,
    PathChromium,
    PathChromiumBrowser,
    PathBraveBrowser,
    PathMicrosoftEdge,
}

impl BrowserExecutable {
    const ABSOLUTE_CANDIDATES: &[Self] = &[
        Self::MacOsChrome,
        Self::MacOsChromeCanary,
        Self::MacOsChromium,
        Self::MacOsBrave,
        Self::MacOsEdge,
        Self::HomebrewArmChromium,
        Self::HomebrewIntelChromium,
    ];

    const PATH_CANDIDATES: &[Self] = &[
        Self::PathGoogleChrome,
        Self::PathGoogleChromeStable,
        Self::PathChromium,
        Self::PathChromiumBrowser,
        Self::PathBraveBrowser,
        Self::PathMicrosoftEdge,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::MacOsChrome | Self::PathGoogleChrome | Self::PathGoogleChromeStable => "chrome",
            Self::MacOsChromeCanary => "chrome-canary",
            Self::MacOsChromium
            | Self::HomebrewArmChromium
            | Self::HomebrewIntelChromium
            | Self::PathChromium
            | Self::PathChromiumBrowser => "chromium",
            Self::MacOsBrave | Self::PathBraveBrowser => "brave",
            Self::MacOsEdge | Self::PathMicrosoftEdge => "edge",
        }
    }

    const fn binary_path(self) -> &'static str {
        match self {
            Self::MacOsChrome => "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            Self::MacOsChromeCanary => {
                "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary"
            }
            Self::MacOsChromium => "/Applications/Chromium.app/Contents/MacOS/Chromium",
            Self::MacOsBrave => "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            Self::MacOsEdge => "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            Self::HomebrewArmChromium => "/opt/homebrew/bin/chromium",
            Self::HomebrewIntelChromium => "/usr/local/bin/chromium",
            Self::PathGoogleChrome => "google-chrome",
            Self::PathGoogleChromeStable => "google-chrome-stable",
            Self::PathChromium => "chromium",
            Self::PathChromiumBrowser => "chromium-browser",
            Self::PathBraveBrowser => "brave-browser",
            Self::PathMicrosoftEdge => "microsoft-edge",
        }
    }

    fn command(self) -> Command {
        match self {
            Self::MacOsChrome => {
                Command::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
            }
            Self::MacOsChromeCanary => Command::new(
                "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
            ),
            Self::MacOsChromium => {
                Command::new("/Applications/Chromium.app/Contents/MacOS/Chromium")
            }
            Self::MacOsBrave => {
                Command::new("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser")
            }
            Self::MacOsEdge => {
                Command::new("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge")
            }
            Self::HomebrewArmChromium => Command::new("/opt/homebrew/bin/chromium"),
            Self::HomebrewIntelChromium => Command::new("/usr/local/bin/chromium"),
            Self::PathGoogleChrome => Command::new("google-chrome"),
            Self::PathGoogleChromeStable => Command::new("google-chrome-stable"),
            Self::PathChromium => Command::new("chromium"),
            Self::PathChromiumBrowser => Command::new("chromium-browser"),
            Self::PathBraveBrowser => Command::new("brave-browser"),
            Self::PathMicrosoftEdge => Command::new("microsoft-edge"),
        }
    }

    fn is_executable_file(path: &Path) -> bool {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
    }

    fn available_in_path_dirs(self, dirs: &[PathBuf]) -> bool {
        let name = self.binary_path();
        dirs.iter()
            .any(|dir| Self::is_executable_file(&dir.join(name)))
    }

    fn collect_candidates(path_only: Option<&Path>) -> Vec<Self> {
        let mut found = Vec::new();
        if let Some(dir) = path_only {
            let dirs = [dir.to_path_buf()];
            found.extend(
                Self::PATH_CANDIDATES
                    .iter()
                    .copied()
                    .filter(|c| c.available_in_path_dirs(&dirs)),
            );
            return found;
        }
        if cfg!(target_os = "macos") {
            found.extend(
                Self::ABSOLUTE_CANDIDATES
                    .iter()
                    .copied()
                    .filter(|c| Self::is_executable_file(Path::new(c.binary_path()))),
            );
        }
        let dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|raw| std::env::split_paths(&raw).collect())
            .unwrap_or_default();
        found.extend(
            Self::PATH_CANDIDATES
                .iter()
                .copied()
                .filter(|c| c.available_in_path_dirs(&dirs)),
        );
        found
    }

    pub fn discover(path_only: Option<&Path>, preferred: Option<&str>) -> Option<Self> {
        let found = Self::collect_candidates(path_only);
        if let Some(pref) = preferred
            && let Some(&matched) = found.iter().find(|exe| exe.name() == pref)
        {
            return Some(matched);
        }
        found.into_iter().next()
    }
}

#[derive(Debug)]
pub(crate) struct EphemeralProfileDir {
    path: PathBuf,
}

impl EphemeralProfileDir {
    pub(crate) fn create() -> Result<Self, BrowserCaptureError> {
        let path =
            std::env::temp_dir().join(format!("jackin-browser-{}", Uuid::new_v4().hyphenated()));
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Err(BrowserCaptureError::PrivateProfile),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(BrowserCaptureError::Protocol(error.to_string())),
        }
        crate::accounts::private::directory(&path).map_err(map_private_error)?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn cleanup(&self) {
        let _removed = std::fs::remove_dir_all(&self.path);
    }
}

impl Drop for EphemeralProfileDir {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn map_private_error(error: ConnectionError) -> BrowserCaptureError {
    match error {
        ConnectionError::Private => BrowserCaptureError::PrivateProfile,
        other => BrowserCaptureError::Protocol(other.to_string()),
    }
}

pub fn validate_proxy_url(proxy: &str) -> Result<String, BrowserCaptureError> {
    let parsed = Url::parse(proxy)
        .map_err(|_| BrowserCaptureError::Protocol("usage proxy URL is invalid".to_owned()))?;
    if !matches!(
        parsed.scheme(),
        "http" | "https" | "socks4" | "socks5" | "socks5h"
    ) {
        return Err(BrowserCaptureError::UnsupportedProxy);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BrowserCaptureError::UnsupportedProxy);
    }
    let Some(host) = parsed.host_str() else {
        return Err(BrowserCaptureError::Protocol(
            "usage proxy URL has no host".to_owned(),
        ));
    };
    Ok(match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    })
}

fn parse_devtools_active_port(contents: &str) -> Option<Url> {
    let mut lines = contents.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    if port == 0 {
        return None;
    }
    let path = lines.next()?.trim();
    if !path.starts_with("/devtools/")
        || path
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '?' || ch == '#')
    {
        return None;
    }
    Url::parse(&format!("ws://127.0.0.1:{port}{path}")).ok()
}

#[derive(Debug)]
pub(crate) struct SystemBrowserProcess {
    child: Child,
    pgid: Option<Pid>,
    profile_dir: EphemeralProfileDir,
}

impl SystemBrowserProcess {
    fn new(child: Child, profile_dir: EphemeralProfileDir) -> Self {
        let pgid = child
            .id()
            .and_then(|raw| i32::try_from(raw).ok())
            .and_then(Pid::from_raw);
        Self {
            child,
            pgid,
            profile_dir,
        }
    }

    fn signal_group(&self, signal: Signal) {
        if let Some(pgid) = self.pgid {
            let _sent = kill_process_group(pgid, signal);
        }
    }

    pub(crate) async fn shutdown(&mut self) {
        if self.child.try_wait().ok().flatten().is_none()
            && tokio::time::timeout(GRACEFUL_EXIT_TIMEOUT, self.child.wait())
                .await
                .is_err()
        {
            self.signal_group(Signal::TERM);
            if tokio::time::timeout(TERM_EXIT_TIMEOUT, self.child.wait())
                .await
                .is_err()
            {
                self.signal_group(Signal::KILL);
                let _killed = self.child.kill().await;
                let _reaped = self.child.wait().await;
            }
        }
        self.pgid = None;
        self.profile_dir.cleanup();
    }
}

impl Drop for SystemBrowserProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            self.signal_group(Signal::TERM);
            self.signal_group(Signal::KILL);
        }
        self.profile_dir.cleanup();
    }
}

#[derive(Debug)]
pub(crate) struct LaunchedBrowser {
    pub(crate) ws_url: Url,
    pub(crate) browser_name: &'static str,
    pub(crate) process: SystemBrowserProcess,
}

#[derive(Clone, Debug, Default)]
pub struct SystemBrowserLauncher {
    path_only: Option<PathBuf>,
}

impl SystemBrowserLauncher {
    #[must_use]
    pub fn with_path_only(dir: PathBuf) -> Self {
        Self {
            path_only: Some(dir),
        }
    }

    pub(crate) async fn launch(
        &self,
        mode: CaptureMode,
        preferred_browser: Option<&str>,
        proxy_url: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<LaunchedBrowser, BrowserCaptureError> {
        let proxy = proxy_url.map(validate_proxy_url).transpose()?;
        let exe = BrowserExecutable::discover(self.path_only.as_deref(), preferred_browser)
            .ok_or(BrowserCaptureError::BrowserNotFound)?;
        let profile_dir = EphemeralProfileDir::create()?;
        let port_file = profile_dir.path().join("DevToolsActivePort");

        let mut cmd = exe.command();
        cmd.arg(format!("--user-data-dir={}", profile_dir.path().display()))
            .arg("--remote-debugging-port=0")
            .arg("--password-store=basic");
        if cfg!(target_os = "macos") {
            cmd.arg("--use-mock-keychain");
        }
        cmd.args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-sync",
            "--disable-default-apps",
            "--disable-background-networking",
            "--disable-extensions",
        ]);
        if mode == CaptureMode::Headless {
            cmd.arg("--headless=new");
        }
        if let Some(proxy) = proxy {
            cmd.arg(format!("--proxy-server={proxy}"));
        }
        if let Some(dir) = &self.path_only
            && let Ok(joined) =
                std::env::join_paths([dir.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
        {
            cmd.env("PATH", joined);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);

        let child = cmd.spawn().map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to start browser: {error}"))
        })?;
        let mut process = SystemBrowserProcess::new(child, profile_dir);

        let deadline = tokio::time::Instant::now() + DEVTOOLS_TIMEOUT;
        loop {
            if cancel.is_cancelled() {
                process.shutdown().await;
                return Err(BrowserCaptureError::Cancelled);
            }
            if let Ok(contents) = tokio::fs::read_to_string(&port_file).await
                && let Some(ws_url) = parse_devtools_active_port(&contents)
            {
                return Ok(LaunchedBrowser {
                    ws_url,
                    browser_name: exe.name(),
                    process,
                });
            }
            match process.child.try_wait() {
                Ok(Some(status)) => {
                    process.shutdown().await;
                    return Err(BrowserCaptureError::Protocol(format!(
                        "browser exited before DevTools became ready ({status})"
                    )));
                }
                Ok(None) => {}
                Err(error) => {
                    process.shutdown().await;
                    return Err(BrowserCaptureError::Protocol(format!(
                        "failed to monitor browser process: {error}"
                    )));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                process.shutdown().await;
                return Err(BrowserCaptureError::Timeout);
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    process.shutdown().await;
                    return Err(BrowserCaptureError::Cancelled);
                }
                () = tokio::time::sleep(DEVTOOLS_POLL) => {}
            }
        }
    }
}
