// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jackin_core::plain;
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{
    Pid, Signal, WaitId, WaitIdOptions, kill_process_group, test_kill_process_group, waitid,
};
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio::process::{Child, ChildStderr, Command};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use super::{BrowserCaptureError, CaptureMode};
use crate::accounts::ConnectionError;

const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_secs(3);
const TERM_EXIT_TIMEOUT: Duration = Duration::from_secs(1);
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_STDERR_BYTES: usize = 4096;
const MAX_ACTIVE_PORT_BYTES: u64 = 4096;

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

fn short_profile_root() -> PathBuf {
    if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

impl EphemeralProfileDir {
    pub(crate) fn create() -> Result<Self, BrowserCaptureError> {
        let simple = Uuid::new_v4().simple().to_string();
        let path = short_profile_root().join(format!("jb-{}", &simple[..12]));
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

fn push_stderr_chunk(sink: &Mutex<VecDeque<u8>>, bytes: &[u8]) {
    let mut guard = sink
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for &byte in bytes {
        if guard.len() >= MAX_STDERR_BYTES {
            let _dropped = guard.pop_front();
        }
        guard.push_back(byte);
    }
}

fn spawn_stderr_collector(
    stderr: Option<ChildStderr>,
) -> (Arc<Mutex<VecDeque<u8>>>, Option<JoinHandle<()>>) {
    let buffer = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_BYTES)));
    let Some(mut pipe) = stderr else {
        return (buffer, None);
    };
    let sink = Arc::clone(&buffer);
    let task = tokio::spawn(async move {
        let mut chunk = [0_u8; 1024];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => push_stderr_chunk(&sink, &chunk[..n]),
            }
        }
    });
    (buffer, Some(task))
}

#[derive(Debug)]
pub(crate) struct SystemBrowserProcess {
    child: Child,
    pgid: Option<Pid>,
    profile_dir: EphemeralProfileDir,
    stderr_buf: Arc<Mutex<VecDeque<u8>>>,
    stderr_task: Option<JoinHandle<()>>,
}

impl SystemBrowserProcess {
    fn new(
        child: Child,
        profile_dir: EphemeralProfileDir,
        stderr_buf: Arc<Mutex<VecDeque<u8>>>,
        stderr_task: Option<JoinHandle<()>>,
    ) -> Self {
        let pgid = child
            .id()
            .and_then(|raw| i32::try_from(raw).ok())
            .and_then(Pid::from_raw);
        Self {
            child,
            pgid,
            profile_dir,
            stderr_buf,
            stderr_task,
        }
    }

    pub(crate) async fn stderr_tail(&mut self) -> String {
        if let Some(task) = self.stderr_task.take()
            && tokio::time::timeout(STDERR_DRAIN_TIMEOUT, task)
                .await
                .is_err()
        {}
        let mut guard = self
            .stderr_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes = guard.make_contiguous();
        let text = String::from_utf8_lossy(bytes);
        plain(&text).trim().to_owned()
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
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttachEndpoint {
    pub(crate) ws_url: String,
    pub(crate) browser_name: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct SystemBrowserLauncher {
    path_only: Option<PathBuf>,
    devtools_active_port: Option<PathBuf>,
}

fn devtools_active_port_candidates(preferred: Option<&str>) -> Vec<(&'static str, PathBuf)> {
    let mut entries: Vec<(&'static str, PathBuf)> = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos") {
        if let Some(home) = home {
            let base = home.join("Library/Application Support");
            entries.extend([
                ("chrome", base.join("Google/Chrome/DevToolsActivePort")),
                (
                    "chrome-canary",
                    base.join("Google/Chrome Canary/DevToolsActivePort"),
                ),
                ("chromium", base.join("Chromium/DevToolsActivePort")),
                (
                    "brave",
                    base.join("BraveSoftware/Brave-Browser/DevToolsActivePort"),
                ),
                ("edge", base.join("Microsoft Edge/DevToolsActivePort")),
            ]);
        }
    } else if cfg!(unix) {
        let config_dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".config")));
        if let Some(base) = config_dir {
            entries.extend([
                ("chrome", base.join("google-chrome/DevToolsActivePort")),
                ("chrome", base.join("google-chrome-beta/DevToolsActivePort")),
                ("chromium", base.join("chromium/DevToolsActivePort")),
                (
                    "brave",
                    base.join("BraveSoftware/Brave-Browser/DevToolsActivePort"),
                ),
                ("edge", base.join("microsoft-edge/DevToolsActivePort")),
            ]);
        }
    }
    if let Some(pref) = preferred {
        entries.sort_by_key(|(name, _)| usize::from(*name != pref));
    }
    entries
}

fn parse_devtools_active_port(raw: &str) -> Result<String, BrowserCaptureError> {
    let mut lines = raw.lines().map(str::trim).filter(|line| !line.is_empty());
    let Some(port_str) = lines.next() else {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort file is empty".to_owned(),
        ));
    };
    let port: u16 = port_str.parse().ok().filter(|&p| p > 0).ok_or_else(|| {
        BrowserCaptureError::Protocol("DevToolsActivePort has an invalid port".to_owned())
    })?;
    let Some(ws_path) = lines.next() else {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort is missing the WebSocket path".to_owned(),
        ));
    };
    if !ws_path.starts_with('/')
        || ws_path
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort has an invalid WebSocket path".to_owned(),
        ));
    }
    Ok(format!("ws://127.0.0.1:{port}{ws_path}"))
}

async fn read_devtools_active_port_file(path: &Path) -> Result<String, BrowserCaptureError> {
    let file = tokio::fs::File::open(path).await.map_err(|error| {
        BrowserCaptureError::Protocol(format!("failed to read DevToolsActivePort: {error}"))
    })?;
    let mut buf = String::new();
    file.take(MAX_ACTIVE_PORT_BYTES)
        .read_to_string(&mut buf)
        .await
        .map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to read DevToolsActivePort: {error}"))
        })?;
    parse_devtools_active_port(&buf)
}

impl SystemBrowserLauncher {
    #[must_use]
    pub fn with_path_only(dir: PathBuf) -> Self {
        Self {
            path_only: Some(dir),
            devtools_active_port: None,
        }
    }

    #[must_use]
    pub fn with_devtools_active_port(mut self, path: PathBuf) -> Self {
        self.devtools_active_port = Some(path);
        self
    }

    pub(crate) async fn discover_attach_endpoint(
        &self,
        preferred_browser: Option<&str>,
    ) -> Result<AttachEndpoint, BrowserCaptureError> {
        if let Some(explicit) = &self.devtools_active_port {
            let ws_url = read_devtools_active_port_file(explicit).await?;
            return Ok(AttachEndpoint {
                ws_url,
                browser_name: "chrome",
            });
        }
        if let Some(dir) = &self.path_only {
            let candidate = dir.join("DevToolsActivePort");
            if tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
                let ws_url = read_devtools_active_port_file(&candidate).await?;
                return Ok(AttachEndpoint {
                    ws_url,
                    browser_name: "chrome",
                });
            }
            return Err(BrowserCaptureError::Protocol(
                "no running Chrome remote debugging session found; enable chrome://inspect/#remote-debugging in Chrome".to_owned(),
            ));
        }
        let mut last_error = None;
        for (browser_name, candidate) in devtools_active_port_candidates(preferred_browser) {
            if !tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
                continue;
            }
            match read_devtools_active_port_file(&candidate).await {
                Ok(ws_url) => {
                    return Ok(AttachEndpoint {
                        ws_url,
                        browser_name,
                    });
                }
                Err(error) => {
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or_else(|| {
            BrowserCaptureError::Protocol(
                "no running Chrome remote debugging session found; open chrome://inspect/#remote-debugging in Chrome and retry".to_owned(),
            )
        }))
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
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to start browser: {error}"))
        })?;
        drop(cmd);
        let (stderr_buf, stderr_task) = spawn_stderr_collector(child.stderr.take());
        let mut process = SystemBrowserProcess::new(child, profile_dir, stderr_buf, stderr_task);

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
                    let diag = process.stderr_tail().await;
                    let message = if diag.is_empty() {
                        "browser exited before DevTools became ready".to_owned()
                    } else {
                        format!("browser exited before DevTools became ready: {diag}")
                    };
                    return Err(BrowserCaptureError::Protocol(message));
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
