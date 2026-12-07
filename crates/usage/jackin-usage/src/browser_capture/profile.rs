// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid,
};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{BrowserCaptureError, CaptureMode};
use crate::accounts::ConnectionError;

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

    const fn program_path(self) -> &'static str {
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

    fn is_executable_file(path: &Path) -> bool {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
    }

    fn available_in_path_dirs(self, dirs: &[PathBuf]) -> bool {
        let name = self.program_path();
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
                    .filter(|c| Self::is_executable_file(Path::new(c.program_path()))),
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
    let scheme = match parsed.scheme() {
        "http" | "https" | "socks4" | "socks5" => parsed.scheme(),
        "socks5h" => "socks5",
        _ => return Err(BrowserCaptureError::UnsupportedProxy),
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BrowserCaptureError::UnsupportedProxy);
    }
    let Some(host) = parsed.host_str() else {
        return Err(BrowserCaptureError::Protocol(
            "usage proxy URL has no host".to_owned(),
        ));
    };
    Ok(match parsed.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

fn set_nonblocking(fd: &OwnedFd) -> Result<(), BrowserCaptureError> {
    let flags = fcntl_getfl(fd)
        .map_err(|error| BrowserCaptureError::Protocol(format!("fcntl_getfl failed: {error}")))?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK)
        .map_err(|error| BrowserCaptureError::Protocol(format!("fcntl_setfl failed: {error}")))
}

fn leader_exited_without_reap(pgid: Pid) -> Result<bool, rustix::io::Errno> {
    Ok(waitid(
        WaitId::Pid(pgid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    )?
    .is_some())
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

    pub(crate) async fn shutdown(&mut self) {
        if let Some(pgid) = self.pgid {
            let _term = kill_process_group(pgid, Signal::TERM);
            let deadline = tokio::time::Instant::now() + GRACEFUL_EXIT_TIMEOUT;
            while tokio::time::Instant::now() < deadline {
                if leader_exited_without_reap(pgid).unwrap_or(true) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let _kill = kill_process_group(pgid, Signal::KILL);
            self.pgid = None;
            let _reaped = self.child.wait().await;
            let cleanup_deadline = tokio::time::Instant::now() + TERM_EXIT_TIMEOUT;
            while tokio::time::Instant::now() < cleanup_deadline
                && test_kill_process_group(pgid).is_ok()
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        self.profile_dir.cleanup();
    }
}

impl Drop for SystemBrowserProcess {
    fn drop(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            let _kill = kill_process_group(pgid, Signal::KILL);
        }
        let _started = self.child.start_kill();
        let _reaped = self.child.try_wait();
        self.profile_dir.cleanup();
    }
}

#[derive(Debug)]
pub(crate) struct LaunchedBrowser {
    pub(crate) tx: Sender,
    pub(crate) rx: Receiver,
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
        if cancel.is_cancelled() {
            return Err(BrowserCaptureError::Cancelled);
        }
        let proxy = proxy_url.map(validate_proxy_url).transpose()?;
        let exe = BrowserExecutable::discover(self.path_only.as_deref(), preferred_browser)
            .ok_or(BrowserCaptureError::BrowserNotFound)?;
        let profile_dir = EphemeralProfileDir::create()?;

        let (cmd_read, cmd_write) = std::io::pipe().map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to create command pipe: {error}"))
        })?;
        let (evt_read, evt_write) = std::io::pipe().map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to create event pipe: {error}"))
        })?;

        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg("exec 3<&0 4>&1 </dev/null >/dev/null; exec \"$@\"")
            .arg("jackin-browser")
            .arg(exe.program_path())
            .arg(format!("--user-data-dir={}", profile_dir.path().display()))
            .arg("--remote-debugging-pipe")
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
        cmd.stdin(Stdio::from(cmd_read))
            .stdout(Stdio::from(evt_write))
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);

        let child = cmd.spawn().map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to start browser: {error}"))
        })?;
        drop(cmd);
        let mut process = SystemBrowserProcess::new(child, profile_dir);

        let tx_fd = OwnedFd::from(cmd_write);
        let rx_fd = OwnedFd::from(evt_read);
        if let Err(error) = set_nonblocking(&tx_fd).and_then(|()| set_nonblocking(&rx_fd)) {
            drop(tx_fd);
            drop(rx_fd);
            process.shutdown().await;
            return Err(error);
        }
        let tx = match Sender::from_owned_fd(tx_fd) {
            Ok(tx) => tx,
            Err(error) => {
                drop(rx_fd);
                process.shutdown().await;
                return Err(BrowserCaptureError::Protocol(format!(
                    "failed to open command pipe: {error}"
                )));
            }
        };
        let rx = match Receiver::from_owned_fd(rx_fd) {
            Ok(rx) => rx,
            Err(error) => {
                drop(tx);
                process.shutdown().await;
                return Err(BrowserCaptureError::Protocol(format!(
                    "failed to open event pipe: {error}"
                )));
            }
        };

        if cancel.is_cancelled() {
            drop(tx);
            drop(rx);
            process.shutdown().await;
            return Err(BrowserCaptureError::Cancelled);
        }
        if let Some(pgid) = process.pgid {
            match leader_exited_without_reap(pgid) {
                Ok(true) => {
                    drop(tx);
                    drop(rx);
                    process.shutdown().await;
                    return Err(BrowserCaptureError::Protocol(
                        "browser exited before DevTools became ready".to_owned(),
                    ));
                }
                Ok(false) => {}
                Err(error) => {
                    drop(tx);
                    drop(rx);
                    process.shutdown().await;
                    return Err(BrowserCaptureError::Protocol(format!(
                        "failed to monitor browser process: {error}"
                    )));
                }
            }
        }
        Ok(LaunchedBrowser {
            tx,
            rx,
            browser_name: exe.name(),
            process,
        })
    }
}
