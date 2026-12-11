// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs::File;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::fs::{Mode, OFlags};
use tokio_util::sync::CancellationToken;

use super::BrowserCaptureError;

const ACTIVE_PORT_READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_ACTIVE_PORT_BYTES: u64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttachEndpoint {
    pub(crate) ws_url: String,
    pub(crate) browser_name: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct BrowserAttachDiscovery {
    devtools_active_ports: Vec<PathBuf>,
}

fn devtools_active_port_candidates() -> Vec<(&'static str, PathBuf)> {
    let mut entries = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if cfg!(target_os = "macos")
        && let Some(home) = home
    {
        let base = home.join("Library/Application Support");
        entries.extend([
            ("chrome", base.join("Google/Chrome/DevToolsActivePort")),
            (
                "chrome-beta",
                base.join("Google/Chrome Beta/DevToolsActivePort"),
            ),
            (
                "chrome-canary",
                base.join("Google/Chrome Canary/DevToolsActivePort"),
            ),
            (
                "chrome-dev",
                base.join("Google/Chrome Dev/DevToolsActivePort"),
            ),
            ("chromium", base.join("Chromium/DevToolsActivePort")),
            (
                "brave",
                base.join("BraveSoftware/Brave-Browser/DevToolsActivePort"),
            ),
            ("edge", base.join("Microsoft Edge/DevToolsActivePort")),
        ]);
    } else if cfg!(unix) {
        let config_dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".config")));
        if let Some(base) = config_dir {
            entries.extend([
                ("chrome", base.join("google-chrome/DevToolsActivePort")),
                (
                    "chrome-beta",
                    base.join("google-chrome-beta/DevToolsActivePort"),
                ),
                (
                    "chrome-canary",
                    base.join("google-chrome-canary/DevToolsActivePort"),
                ),
                (
                    "chrome-dev",
                    base.join("google-chrome-unstable/DevToolsActivePort"),
                ),
                ("chromium", base.join("chromium/DevToolsActivePort")),
                (
                    "brave",
                    base.join("BraveSoftware/Brave-Browser/DevToolsActivePort"),
                ),
                ("edge", base.join("microsoft-edge/DevToolsActivePort")),
            ]);
        }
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
    let port: u16 = port_str
        .parse()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| {
            BrowserCaptureError::Protocol("DevToolsActivePort has an invalid port".to_owned())
        })?;
    let Some(path) = lines.next() else {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort is missing the WebSocket path".to_owned(),
        ));
    };
    if !path.starts_with("/devtools/")
        || path.contains("..")
        || path
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '?' | '#' | '\\'))
    {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort has an invalid WebSocket path".to_owned(),
        ));
    }
    let ws_url = format!("ws://127.0.0.1:{port}{path}");
    super::cdp::CdpClient::validate_ws_url(&ws_url)?;
    Ok(ws_url)
}

fn active_port_metadata_is_safe(owner: u32, mode: u32, current_uid: u32) -> bool {
    owner == current_uid && mode & 0o022 == 0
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
    let metadata = file.metadata().map_err(|error| {
        BrowserCaptureError::Protocol(format!("failed to stat DevToolsActivePort: {error}"))
    })?;
    if !metadata.is_file()
        || !active_port_metadata_is_safe(
            metadata.uid(),
            metadata.mode(),
            rustix::process::geteuid().as_raw(),
        )
    {
        return Err(BrowserCaptureError::Protocol(
            "DevToolsActivePort must be a user-owned non-writable regular file".to_owned(),
        ));
    }
    let mut contents = String::new();
    file.take(MAX_ACTIVE_PORT_BYTES)
        .read_to_string(&mut contents)
        .map_err(|error| {
            BrowserCaptureError::Protocol(format!("failed to read DevToolsActivePort: {error}"))
        })?;
    parse_devtools_active_port(&contents).map(Some)
}

#[cfg(test)]
mod tests {
    use super::active_port_metadata_is_safe;

    #[test]
    fn active_port_metadata_requires_current_uid_and_no_group_or_world_write() {
        assert!(active_port_metadata_is_safe(501, 0o600, 501));
        assert!(!active_port_metadata_is_safe(500, 0o600, 501));
        assert!(!active_port_metadata_is_safe(501, 0o620, 501));
        assert!(!active_port_metadata_is_safe(501, 0o602, 501));
        assert!(!active_port_metadata_is_safe(501, 0o622, 501));
    }
}

async fn read_devtools_active_port_file(
    path: PathBuf,
    cancel: &CancellationToken,
) -> Result<Option<String>, BrowserCaptureError> {
    let task = tokio::task::spawn_blocking(move || read_devtools_active_port_sync(&path));
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(BrowserCaptureError::Cancelled),
        result = tokio::time::timeout(ACTIVE_PORT_READ_TIMEOUT, task) => match result {
            Ok(Ok(inner)) => inner,
            Ok(Err(_)) => Err(BrowserCaptureError::Protocol("failed to read DevToolsActivePort".to_owned())),
            Err(_) => Err(BrowserCaptureError::Timeout),
        }
    }
}

impl BrowserAttachDiscovery {
    #[must_use]
    pub fn with_devtools_active_port(mut self, path: PathBuf) -> Self {
        self.devtools_active_ports.push(path);
        self
    }

    pub(crate) async fn discover(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<AttachEndpoint>, BrowserCaptureError> {
        let candidates = if self.devtools_active_ports.is_empty() {
            devtools_active_port_candidates()
        } else {
            self.devtools_active_ports
                .iter()
                .cloned()
                .map(|path| ("chrome", path))
                .collect()
        };
        let mut endpoints = Vec::new();
        let mut last_error = None;
        for (browser_name, path) in candidates {
            match read_devtools_active_port_file(path, cancel).await {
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
            return Err(last_error.unwrap_or(BrowserCaptureError::BrowserNotConnected));
        }
        Ok(endpoints)
    }
}
