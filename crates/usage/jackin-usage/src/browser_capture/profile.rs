// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::fs::{DirBuilder, File};
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jackin_core::plain;
use rustix::fs::{Mode, OFlags, fcntl_getfl, fcntl_setfl};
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
const CLEAN_WAIT_TIMEOUT: Duration = Duration::from_millis(200);
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(150);
const ACTIVE_PORT_READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_STDERR_BYTES: usize = 4096;
const MAX_SURFACED_STDERR_BYTES: usize = 512;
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
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    BrowserCaptureError::PrivateProfile
                } else {
                    BrowserCaptureError::Protocol(error.to_string())
                }
            })?;
        crate::accounts::private::check_directory(&path).map_err(map_private_error)?;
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

const STDERR_WINDOW_SIZE: usize = 24;
const STDERR_HEADER_PREFIXES: [&[u8]; 5] = [
    b"authorization:",
    b"proxy-authorization:",
    b"cookie:",
    b"set-cookie:",
    b"x-api-key:",
];
const STDERR_URL_SCHEMES: [&[u8]; 4] = [b"https://", b"http://", b"wss://", b"ws://"];
const STDERR_TOKEN_PREFIXES: [&[u8]; 10] = [
    b"access_token=",
    b"id_token=",
    b"refresh_token=",
    b"api_key=",
    b"apikey=",
    b"token=",
    b"code=",
    b"secret=",
    b"password=",
    b"session=",
];

fn is_url_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(byte, b'"' | b'\'' | b')' | b']' | b'}' | b'>' | b'<' | b',')
}

fn is_token_delimiter(byte: u8, stop_ampersand: bool) -> bool {
    let stop_amp = stop_ampersand && byte == b'&';
    byte.is_ascii_whitespace()
        || stop_amp
        || matches!(byte, b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LineMode {
    #[default]
    Normal,
    Suppressed,
    RedactRestOfLine,
    Url,
    UrlSecret,
    TokenSecret {
        stop_ampersand: bool,
    },
}

#[derive(Debug, Default)]
struct StderrCollector {
    lines: VecDeque<String>,
    total_line_bytes: usize,
    current_line: VecDeque<u8>,
    mode: LineMode,
    window: [u8; STDERR_WINDOW_SIZE],
    window_len: usize,
}

impl StderrCollector {
    fn push_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.push_byte(byte);
        }
    }

    fn push_byte(&mut self, byte: u8) {
        if byte == b'\n' || byte == b'\r' {
            self.flush_current_line();
            return;
        }
        if self.mode == LineMode::Suppressed {
            return;
        }
        self.record_window_byte(byte);
        if self.window_ends_exact(b"CONSOLE(") {
            self.mode = LineMode::Suppressed;
            self.current_line.clear();
            return;
        }
        match self.mode {
            LineMode::Suppressed | LineMode::RedactRestOfLine => return,
            LineMode::Url => {
                if is_url_delimiter(byte) {
                    self.mode = LineMode::Normal;
                } else if byte == b'?' || byte == b'#' {
                    self.mode = LineMode::UrlSecret;
                    return;
                } else {
                    self.push_bounded_byte(byte);
                    return;
                }
            }
            LineMode::UrlSecret => {
                if !is_url_delimiter(byte) {
                    return;
                }
                self.mode = LineMode::Normal;
            }
            LineMode::TokenSecret { stop_ampersand } => {
                if !is_token_delimiter(byte, stop_ampersand) {
                    return;
                }
                self.mode = LineMode::Normal;
            }
            LineMode::Normal => {}
        }
        self.push_bounded_byte(byte);
        self.check_redaction_triggers();
    }

    fn record_window_byte(&mut self, byte: u8) {
        self.window.rotate_left(1);
        self.window[STDERR_WINDOW_SIZE - 1] = byte;
        if self.window_len < STDERR_WINDOW_SIZE {
            self.window_len += 1;
        }
    }

    fn window_ends_exact(&self, suffix: &[u8]) -> bool {
        self.window_len >= suffix.len()
            && &self.window[STDERR_WINDOW_SIZE - suffix.len()..] == suffix
    }

    fn window_ends_ignore_ascii_case(&self, suffix: &[u8]) -> bool {
        self.window_len >= suffix.len()
            && self.window[STDERR_WINDOW_SIZE - suffix.len()..].eq_ignore_ascii_case(suffix)
    }

    fn push_bounded_byte(&mut self, byte: u8) {
        if self.current_line.len() >= MAX_STDERR_BYTES {
            let _dropped = self.current_line.pop_front();
        }
        self.current_line.push_back(byte);
    }

    fn push_bounded_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.push_bounded_byte(byte);
        }
    }

    fn check_redaction_triggers(&mut self) {
        if STDERR_HEADER_PREFIXES
            .iter()
            .any(|p| self.window_ends_ignore_ascii_case(p))
        {
            self.push_bounded_bytes(b" <redacted>");
            self.mode = LineMode::RedactRestOfLine;
            self.window_len = 0;
        } else if STDERR_URL_SCHEMES
            .iter()
            .any(|s| self.window_ends_ignore_ascii_case(s))
        {
            self.mode = LineMode::Url;
        } else if self.window_ends_ignore_ascii_case(b"bearer ") {
            self.push_bounded_bytes(b"<redacted>");
            self.mode = LineMode::TokenSecret {
                stop_ampersand: false,
            };
            self.window_len = 0;
        } else if STDERR_TOKEN_PREFIXES
            .iter()
            .any(|k| self.window_ends_ignore_ascii_case(k))
        {
            self.push_bounded_bytes(b"<redacted>");
            self.mode = LineMode::TokenSecret {
                stop_ampersand: true,
            };
            self.window_len = 0;
        }
    }

    fn flush_current_line(&mut self) {
        let suppressed = self.mode == LineMode::Suppressed;
        self.mode = LineMode::Normal;
        self.window = [0; STDERR_WINDOW_SIZE];
        self.window_len = 0;
        if suppressed || self.current_line.is_empty() {
            self.current_line.clear();
            return;
        }
        let raw = {
            let slice = self.current_line.make_contiguous();
            String::from_utf8_lossy(slice).into_owned()
        };
        self.current_line.clear();
        if let Some(sanitized) = sanitize_stderr_line(&raw) {
            self.push_sanitized_line(sanitized);
        }
    }

    fn push_sanitized_line(&mut self, sanitized: String) {
        let capped = cap_tail_bytes(&sanitized, MAX_STDERR_BYTES);
        self.total_line_bytes += capped.len();
        self.lines.push_back(capped);
        while self.total_line_bytes > MAX_STDERR_BYTES {
            let Some(evicted) = self.lines.pop_front() else {
                self.total_line_bytes = 0;
                break;
            };
            self.total_line_bytes = self.total_line_bytes.saturating_sub(evicted.len());
        }
    }

    fn finish_tail(&mut self) -> String {
        self.flush_current_line();
        let mut joined = String::new();
        for line in &self.lines {
            if !joined.is_empty() {
                joined.push('\n');
            }
            joined.push_str(line);
        }
        cap_tail_bytes(joined.trim(), MAX_SURFACED_STDERR_BYTES)
    }
}

fn spawn_stderr_collector(
    stderr: Option<ChildStderr>,
) -> (Arc<Mutex<StderrCollector>>, Option<JoinHandle<()>>) {
    let collector = Arc::new(Mutex::new(StderrCollector::default()));
    let Some(mut pipe) = stderr else {
        return (collector, None);
    };
    let sink = Arc::clone(&collector);
    let task = tokio::spawn(async move {
        let mut chunk = [0_u8; 1024];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => sink
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push_bytes(&chunk[..n]),
            }
        }
    });
    (collector, Some(task))
}

fn strip_url_queries_and_fragments(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < line.len() {
        let rest_lower = &lower[i..];
        let matched = ["https://", "http://", "wss://", "ws://"]
            .into_iter()
            .find(|scheme| rest_lower.starts_with(scheme));
        if matched.is_some() {
            let mut end = i;
            let mut cut_at: Option<usize> = None;
            for (rel, ch) in line[i..].char_indices() {
                if ch.is_whitespace()
                    || matches!(ch, '"' | '\'' | ')' | ']' | '}' | '>' | '<' | ',')
                {
                    break;
                }
                if (ch == '?' || ch == '#') && cut_at.is_none() {
                    cut_at = Some(i + rel);
                }
                end = i + rel + ch.len_utf8();
            }
            let keep_until = cut_at.unwrap_or(end);
            out.push_str(&line[i..keep_until]);
            i = end;
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_delimited_values(working: &mut String, prefix: &str, stop_ampersand: bool) {
    let mut search_from = 0usize;
    while search_from < working.len() {
        let lower = working.to_ascii_lowercase();
        let Some(rel) = lower[search_from..].find(prefix) else {
            break;
        };
        let val_start = search_from + rel + prefix.len();
        let mut val_end = val_start;
        for (off, ch) in working[val_start..].char_indices() {
            let stop_on_amp = stop_ampersand && ch == '&';
            if ch.is_whitespace()
                || stop_on_amp
                || matches!(ch, '"' | '\'' | ',' | ';' | ')' | ']' | '}')
            {
                break;
            }
            val_end = val_start + off + ch.len_utf8();
        }
        working.replace_range(val_start..val_end, "<redacted>");
        search_from = val_start + "<redacted>".len();
    }
}

fn scrub_sensitive_tokens(line: &str) -> String {
    let mut working = line.to_owned();
    for header in [
        "authorization:",
        "proxy-authorization:",
        "cookie:",
        "set-cookie:",
        "x-api-key:",
    ] {
        let lower = working.to_ascii_lowercase();
        if let Some(pos) = lower.find(header) {
            let prefix_end = pos + header.len();
            working = format!("{} <redacted>", working[..prefix_end].trim_end());
        }
    }
    redact_delimited_values(&mut working, "bearer ", false);
    for key in [
        "access_token=",
        "id_token=",
        "refresh_token=",
        "api_key=",
        "apikey=",
        "token=",
        "code=",
        "secret=",
        "password=",
        "session=",
    ] {
        redact_delimited_values(&mut working, key, true);
    }
    working
}

fn cap_tail_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) && start < text.len() {
        start += 1;
    }
    text[start..].to_owned()
}

fn sanitize_stderr_line(raw_line: &str) -> Option<String> {
    let trimmed = plain(raw_line.trim());
    if trimmed.is_empty() || trimmed.contains("CONSOLE(") {
        return None;
    }
    let no_query = strip_url_queries_and_fragments(&trimmed);
    let scrubbed = scrub_sensitive_tokens(&no_query);
    (!scrubbed.is_empty()).then_some(scrubbed)
}

#[derive(Debug)]
pub(crate) struct SystemBrowserProcess {
    child: Child,
    pgid: Option<Pid>,
    profile_dir: EphemeralProfileDir,
    stderr_buf: Arc<Mutex<StderrCollector>>,
    stderr_task: Option<JoinHandle<()>>,
    exit_status: Option<ExitStatus>,
}

impl SystemBrowserProcess {
    fn new(
        child: Child,
        profile_dir: EphemeralProfileDir,
        stderr_buf: Arc<Mutex<StderrCollector>>,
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
            exit_status: None,
        }
    }

    pub(crate) fn exited_cleanly(&self) -> bool {
        self.exit_status.is_some_and(|status| status.success())
    }

    pub(crate) async fn stderr_tail(&mut self) -> String {
        if let Some(task) = self.stderr_task.take() {
            let abort = task.abort_handle();
            if tokio::time::timeout(STDERR_DRAIN_TIMEOUT, task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
        self.stderr_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finish_tail()
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(pgid) = self.pgid {
            self.wait_for_child_exit(pgid, CLEAN_WAIT_TIMEOUT, Duration::from_millis(10), true)
                .await;
            let _term = kill_process_group(pgid, Signal::TERM);
            if self.exit_status.is_none() {
                self.wait_for_child_exit(
                    pgid,
                    GRACEFUL_EXIT_TIMEOUT,
                    Duration::from_millis(25),
                    false,
                )
                .await;
            }
            let _kill = kill_process_group(pgid, Signal::KILL);
            self.pgid = None;
            if self.exit_status.is_none() {
                self.exit_status = self.child.wait().await.ok();
            }
            let cleanup_deadline = tokio::time::Instant::now() + TERM_EXIT_TIMEOUT;
            while tokio::time::Instant::now() < cleanup_deadline
                && test_kill_process_group(pgid).is_ok()
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
        self.profile_dir.cleanup();
    }

    async fn wait_for_child_exit(
        &mut self,
        pgid: Pid,
        timeout: Duration,
        interval: Duration,
        reap_when_orphan: bool,
    ) {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.exit_status = Some(status);
                break;
            }
            if leader_exited_without_reap(pgid).unwrap_or(!reap_when_orphan) {
                if reap_when_orphan {
                    self.exit_status = self.child.wait().await.ok();
                }
                break;
            }
            tokio::time::sleep(interval).await;
        }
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
    devtools_active_ports: Vec<PathBuf>,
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
    if !ws_path.starts_with("/devtools/")
        || ws_path.contains("..")
        || ws_path
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '?' | '#' | '\\'))
    {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort has an invalid WebSocket path".to_owned(),
        ));
    }
    let ws_url = format!("ws://127.0.0.1:{port}{ws_path}");
    super::cdp::CdpClient::validate_ws_url(&ws_url)?;
    Ok(ws_url)
}

fn read_devtools_active_port_sync(path: &Path) -> Result<Option<String>, BrowserCaptureError> {
    let fd = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(errno) if errno == rustix::io::Errno::NOENT => return Ok(None),
        Err(errno) if errno == rustix::io::Errno::LOOP => {
            return Err(BrowserCaptureError::Protocol(
                "DevToolsActivePort must not be a symlink".to_owned(),
            ));
        }
        Err(errno) => {
            return Err(BrowserCaptureError::Protocol(format!(
                "failed to open DevToolsActivePort: {errno}"
            )));
        }
    };
    let file = File::from(fd);
    let meta = file.metadata().map_err(|error| {
        BrowserCaptureError::Protocol(format!("failed to stat DevToolsActivePort: {error}"))
    })?;
    if !meta.is_file()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o022 != 0
    {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort must be a user-owned non-writable regular file".to_owned(),
        ));
    }
    let mut buf = String::new();
    file.take(MAX_ACTIVE_PORT_BYTES)
        .read_to_string(&mut buf)
        .map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to read DevToolsActivePort: {error}"))
        })?;
    parse_devtools_active_port(&buf).map(Some)
}

async fn read_devtools_active_port_file(
    path: PathBuf,
    cancel: &CancellationToken,
) -> Result<Option<String>, BrowserCaptureError> {
    let fut = tokio::task::spawn_blocking(move || read_devtools_active_port_sync(&path));
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(BrowserCaptureError::Cancelled),
        res = tokio::time::timeout(ACTIVE_PORT_READ_TIMEOUT, fut) => {
            match res {
                Ok(Ok(inner)) => inner,
                Ok(Err(_)) => Err(BrowserCaptureError::Protocol(
                    "failed to read DevToolsActivePort".to_owned(),
                )),
                Err(_) => Err(BrowserCaptureError::Timeout),
            }
        }
    }
}

async fn collect_attach_endpoints(
    candidates: Vec<(&'static str, PathBuf)>,
    cancel: &CancellationToken,
) -> Result<Vec<AttachEndpoint>, BrowserCaptureError> {
    let mut endpoints = Vec::new();
    let mut last_error = None;
    for (browser_name, candidate) in candidates {
        match read_devtools_active_port_file(candidate, cancel).await {
            Ok(Some(ws_url)) => endpoints.push(AttachEndpoint {
                ws_url,
                browser_name,
            }),
            Ok(None) => {}
            Err(BrowserCaptureError::Cancelled) => return Err(BrowserCaptureError::Cancelled),
            Err(error) => last_error = Some(error),
        }
    }
    if endpoints.is_empty() {
        return Err(last_error.unwrap_or_else(|| {
            BrowserCaptureError::Protocol(
                "no running Chrome remote debugging session found; open chrome://inspect/#remote-debugging in Chrome and retry".to_owned(),
            )
        }));
    }
    Ok(endpoints)
}

impl SystemBrowserLauncher {
    #[must_use]
    pub fn with_path_only(dir: PathBuf) -> Self {
        Self {
            path_only: Some(dir),
            devtools_active_ports: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_devtools_active_port(mut self, path: PathBuf) -> Self {
        self.devtools_active_ports.push(path);
        self
    }

    pub(crate) async fn discover_attach_candidates(
        &self,
        preferred_browser: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Vec<AttachEndpoint>, BrowserCaptureError> {
        if !self.devtools_active_ports.is_empty() {
            let candidates = self
                .devtools_active_ports
                .iter()
                .cloned()
                .map(|path| ("chrome", path))
                .collect();
            return collect_attach_endpoints(candidates, cancel).await;
        }
        if let Some(dir) = &self.path_only {
            let candidate = dir.join("DevToolsActivePort");
            return collect_attach_endpoints(vec![("chrome", candidate)], cancel).await;
        }
        let candidates = devtools_active_port_candidates(preferred_browser);
        collect_attach_endpoints(candidates, cancel).await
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

#[cfg(test)]
mod tests {
    use super::StderrCollector;

    #[test]
    fn oversized_console_lines_are_dropped_with_and_without_trailing_newline() {
        let mut with_nl = StderrCollector::default();
        let prefix = b"[1:2:INFO:CONSOL";
        let mid = b"E(1)] ";
        with_nl.push_bytes(prefix);
        with_nl.push_bytes(mid);
        with_nl.push_bytes(&vec![b'x'; 5200]);
        with_nl.push_bytes(b" leaked_console_secret\ncrash_tail\n");
        let tail = with_nl.finish_tail();
        assert_eq!(tail, "crash_tail");
        assert!(!tail.contains("leaked_console_secret"));

        let mut without_nl = StderrCollector::default();
        without_nl.push_bytes(b"[1:2:INFO:CONSOLE(42)] ");
        without_nl.push_bytes(&vec![b'y'; 5200]);
        without_nl.push_bytes(b" unterminated_console_secret");
        let empty = without_nl.finish_tail();
        assert!(empty.is_empty(), "{empty:?}");

        let mut oversized_non_console = StderrCollector::default();
        oversized_non_console.push_bytes(&vec![b'0'; 4500]);
        oversized_non_console.push_bytes(b"FATAL_TAIL\x1b[31m_REASON\x1b[0m\n");
        let fatal = oversized_non_console.finish_tail();
        assert!(fatal.contains("FATAL_TAIL"), "{fatal:?}");

        let mut oversized_cookie = StderrCollector::default();
        oversized_cookie.push_bytes(b"Cookie: a=1; ");
        oversized_cookie.push_bytes(&vec![b'p'; 5000]);
        oversized_cookie.push_bytes(b"; SID=google-secret\n");
        let cookie_tail = oversized_cookie.finish_tail();
        assert_eq!(cookie_tail, "Cookie: <redacted>");
        assert!(!cookie_tail.contains("google-secret"), "{cookie_tail:?}");

        let mut oversized_oauth_url = StderrCollector::default();
        oversized_oauth_url.push_bytes(b"GET https://auth.example/cb?pad=");
        oversized_oauth_url.push_bytes(&vec![b'0'; 5000]);
        oversized_oauth_url.push_bytes(b"&state=oauth-secret");
        let url_tail = oversized_oauth_url.finish_tail();
        assert_eq!(url_tail, "GET https://auth.example/cb");
        assert!(!url_tail.contains("oauth-secret"), "{url_tail:?}");

        let mut oversized_bearer = StderrCollector::default();
        oversized_bearer.push_bytes(b"Auth error: Bearer ");
        oversized_bearer.push_bytes(&vec![b'z'; 5000]);
        oversized_bearer.push_bytes(b"tail_bearer_secret\n");
        let bearer_tail = oversized_bearer.finish_tail();
        assert_eq!(bearer_tail, "Auth error: Bearer <redacted>");
        assert!(
            !bearer_tail.contains("tail_bearer_secret"),
            "{bearer_tail:?}"
        );
    }
}
