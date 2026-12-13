// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures::FutureExt;
use futures::stream::{FuturesUnordered, StreamExt};
use jackin_core::plain;
use rustix::fs::{self as unix_fs, AtFlags, FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::accounts::{
    AccountRegistry, ConnectedAccount, ConnectionError, FailureKind, UsageProvider,
};
use crate::browser_capture::{extract, is_valid_identity_segment};
use crate::onboarding::{LoginError, OwnedLogin};
use crate::{AcquisitionMode, SkipReason, snapshot};

pub const NATIVE_HOST_NAME: &str = "com.tailrocks.jackin";
pub const MAX_BRIDGE_FRAME_BYTES: usize = 4 * 1024 * 1024;

const PROTOCOL_VERSION: u32 = 2;
#[cfg(target_os = "macos")]
const SOCKET_ROOT: &str = "/private/tmp";
#[cfg(not(target_os = "macos"))]
const SOCKET_ROOT: &str = "/tmp";
const SOCKET_PREFIX: &str = "host-";
const MAX_SOCKET_PATH_BYTES: usize = 100;
const SOCKET_DIR_FILE: &str = "socket-dir";
const SOCKET_LEAF_PREFIX: &str = "jbb-";
const SOCKET_LEAF_ENTROPY_BYTES: usize = 16;
const MAX_SOCKET_DIR_BYTES: u64 = 64;
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(150);
const UDS_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const EXTENSION_TARGET_TIMEOUT: Duration = Duration::from_secs(16);
const EXTENSION_REFRESH_CONCURRENCY: usize = 4;
const EXTENSION_BATCH_TARGETS: usize = 128;
const UDS_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
const MIN_OBSERVED_AT_MS: i64 = 1_000_000_000_000;
const MAX_PASSIVE_CAPTURES: usize = MAX_CAPTURE_TASKS / 4;
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CLIENTS: usize = 32;
const MAX_CAPTURE_TASKS: usize = 32;
const MAX_QUEUED_CAPTURES: usize = 512;
const MAX_QUEUED_CAPTURE_BYTES: usize = 16 * MAX_BRIDGE_FRAME_BYTES;

type RefreshResults = BTreeMap<Uuid, Result<Option<SkipReason>, LoginError>>;

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeFromExtension {
    Hello {
        protocol_version: u32,
        extension_version: String,
        browser: String,
    },
    Capture {
        request_id: Option<String>,
        #[serde(flatten)]
        capture: CapturedPage,
    },
    RefreshDone {
        request_id: String,
        results: Vec<BridgeTargetResult>,
    },
    Pong {
        id: String,
    },
}

impl fmt::Debug for BridgeFromExtension {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Hello { .. } => "Hello",
            Self::Capture { .. } => "Capture",
            Self::RefreshDone { .. } => "RefreshDone",
            Self::Pong { .. } => "Pong",
        };
        formatter.debug_struct(name).finish_non_exhaustive()
    }
}

#[derive(Deserialize, Serialize)]
pub struct CapturedPage {
    pub provider: UsageProvider,
    pub identity: Option<String>,
    pub observed_at_ms: i64,
    pub page: extract::PageSnapshot,
    #[serde(default)]
    pub responses: Vec<extract::CapturedResponse>,
}

impl fmt::Debug for CapturedPage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CapturedPage")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeToExtension {
    HelloAck {
        protocol_version: u32,
    },
    Refresh {
        request_id: String,
        targets: Vec<BridgeTarget>,
    },
    Cancel {
        request_id: String,
    },
    Ping {
        id: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct BridgeTarget {
    pub account_id: Uuid,
    pub provider: UsageProvider,
    pub identity: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeTargetStatus {
    Captured,
    NotSignedIn,
    IdentityMismatch,
    Error,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct BridgeTargetResult {
    pub account_id: Uuid,
    pub status: BridgeTargetStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<BridgeFailureCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum BridgeFailureCode {
    #[error("the browser billing request failed to reach the provider")]
    Network,
    #[error("the browser billing request timed out")]
    Timeout,
    #[error("the billing provider could not complete the browser request")]
    Service,
    #[error("the billing provider rate-limited the browser request")]
    RateLimited,
    #[error("the browser billing response could not be parsed")]
    Parse,
    #[error("the browser did not capture the billing data")]
    CaptureUnavailable,
    #[error("the browser billing request queue is full")]
    QueueFull,
    #[error("the browser billing snapshot could not be saved")]
    Storage,
    #[error("the browser returned an observation older than the saved billing snapshot")]
    StaleObservation,
    #[error("the browser returned an invalid billing observation timestamp")]
    InvalidObservation,
    #[error("the browser returned an invalid refresh message")]
    Protocol,
    #[error("the browser bridge disconnected during refresh")]
    Disconnected,
}

impl BridgeFailureCode {
    pub const fn kind(self) -> FailureKind {
        match self {
            Self::Network | Self::Disconnected => FailureKind::Network,
            Self::Timeout => FailureKind::Timeout,
            Self::RateLimited => FailureKind::RateLimited,
            Self::Parse | Self::InvalidObservation | Self::Protocol => FailureKind::Parse,
            Self::CaptureUnavailable | Self::StaleObservation => FailureKind::Limitation,
            Self::Service | Self::QueueFull | Self::Storage => FailureKind::Service,
        }
    }
}

impl BridgeTargetResult {
    const fn status(account_id: Uuid, status: BridgeTargetStatus) -> Self {
        Self {
            account_id,
            status,
            code: None,
            retry_after_seconds: None,
        }
    }

    const fn failed(account_id: Uuid, code: BridgeFailureCode) -> Self {
        Self {
            account_id,
            status: BridgeTargetStatus::Error,
            code: Some(code),
            retry_after_seconds: None,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeUdsRequest {
    Refresh {
        database_id: String,
        request_id: String,
        targets: Vec<BridgeTarget>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeUdsResponse {
    RefreshDone {
        request_id: String,
        results: Vec<BridgeTargetResult>,
    },
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn bridge_error(error: io::Error) -> LoginError {
    LoginError::Capture(format!("browser bridge: {}", plain(error)))
}

fn check_frame_length(len: usize) -> io::Result<()> {
    if (1..=MAX_BRIDGE_FRAME_BYTES).contains(&len) {
        Ok(())
    } else {
        Err(invalid_data(
            "frame length is outside the 1 byte to 4 MiB range",
        ))
    }
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<String>> {
    let mut length = [0; 4];
    if reader.read(&mut length[..1]).await? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut length[1..]).await?;
    let len = u32::from_le_bytes(length) as usize;
    check_frame_length(len)?;
    let mut body = vec![0; len];
    reader.read_exact(&mut body).await?;
    String::from_utf8(body)
        .map(Some)
        .map_err(|_| invalid_data("frame is not UTF-8"))
}

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &str) -> io::Result<()> {
    check_frame_length(payload.len())?;
    let len = u32::try_from(payload.len()).map_err(|_| invalid_data("frame length exceeds u32"))?;
    writer.write_all(&len.to_le_bytes()).await?;
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await
}

async fn read_message<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<T>> {
    Ok(read_sized_message(reader)
        .await?
        .map(|(message, _)| message))
}

async fn read_sized_message<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<(T, usize)>> {
    read_frame(reader)
        .await?
        .map(|frame| {
            serde_json::from_str(&frame)
                .map(|message| (message, frame.len()))
                .map_err(|_| invalid_data("invalid message"))
        })
        .transpose()
}

async fn write_message<T: Serialize>(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &T,
) -> io::Result<()> {
    let body =
        serde_json::to_string(message).map_err(|_| invalid_data("could not encode message"))?;
    write_frame(writer, &body).await
}

fn usage_directory(database: &Path) -> io::Result<&Path> {
    database
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            (!database.as_os_str().is_empty() && database.is_relative()).then(|| Path::new("."))
        })
        .ok_or_else(|| invalid_data("usage database must have a parent directory"))
}

#[derive(Clone)]
struct BridgePaths {
    database: PathBuf,
    database_id: String,
    launcher_directory: PathBuf,
}

impl BridgePaths {
    fn new(database: &Path) -> io::Result<Self> {
        let absolute = std::path::absolute(database)?;
        let database = canonical_database(&absolute)?;
        let database_id = URL_SAFE_NO_PAD.encode(Sha256::digest(database.as_os_str().as_bytes()));
        let launcher_directory = usage_directory(&database)?
            .join("browser-bridge")
            .join("hosts")
            .join(&database_id);
        Ok(Self {
            database,
            database_id,
            launcher_directory,
        })
    }

    fn resolve_socket_directory(&self, create: bool) -> io::Result<Option<PathBuf>> {
        if let Some(dir) = runtime_socket_directory(
            std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
            &self.database_id,
        ) {
            return Ok(Some(dir));
        }
        let Some(leaf) = resolve_socket_leaf(&self.database, &self.launcher_directory, create)?
        else {
            return Ok(None);
        };
        let directory = Path::new(SOCKET_ROOT).join(leaf);
        ensure_socket_path_limit(&directory)?;
        Ok(Some(directory))
    }

    fn discover(&self) -> io::Result<Vec<PathBuf>> {
        let Some(socket_directory) = self.resolve_socket_directory(false)? else {
            return Ok(Vec::new());
        };
        let dir = match open_socket_directory(&self.database, &socket_directory, false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok(socket_entries(&dir)?
            .into_iter()
            .map(|(name, _)| socket_directory.join(name))
            .collect())
    }
}

fn ensure_socket_path_limit(directory: &Path) -> io::Result<()> {
    let worst = directory.join(format!("{SOCKET_PREFIX}{}.sock", u32::MAX));
    if worst.as_os_str().len() <= MAX_SOCKET_PATH_BYTES {
        Ok(())
    } else {
        Err(invalid_data(
            "browser-bridge socket path exceeds platform limit",
        ))
    }
}

fn runtime_socket_directory(runtime_dir: Option<&OsStr>, database_id: &str) -> Option<PathBuf> {
    let base = Path::new(runtime_dir.filter(|value| !value.is_empty())?);
    if !base.is_absolute() || verified_directory(base, false, true).is_err() {
        return None;
    }
    let short_id = &database_id[..database_id.len().min(22)];
    let candidate = base.join(format!("{SOCKET_LEAF_PREFIX}{short_id}"));
    ensure_socket_path_limit(&candidate)
        .ok()
        .map(|()| candidate)
}

fn parse_socket_leaf(bytes: &[u8]) -> io::Result<String> {
    let expected_len = SOCKET_LEAF_PREFIX.len() + 22;
    let text = std::str::from_utf8(bytes)
        .map(str::trim)
        .map_err(|_| invalid_data("browser-bridge socket identifier is not UTF-8"))?;
    let Some(encoded) = text.strip_prefix(SOCKET_LEAF_PREFIX) else {
        return Err(invalid_data("invalid browser-bridge socket identifier"));
    };
    if text.len() != expected_len
        || !encoded
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(invalid_data("invalid browser-bridge socket identifier"));
    }
    Ok(text.to_owned())
}

fn read_verified_socket_leaf(file: &File) -> io::Result<String> {
    let metadata = file.metadata()?;
    let user = rustix::process::geteuid().as_raw();
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != user
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "browser-bridge socket identifier must be a private regular file",
        ));
    }
    verify_acl(file)?;
    let mut bytes = Vec::new();
    file.take(MAX_SOCKET_DIR_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > usize::try_from(MAX_SOCKET_DIR_BYTES).unwrap_or(usize::MAX) {
        return Err(invalid_data(
            "browser-bridge socket identifier exceeds maximum length",
        ));
    }
    parse_socket_leaf(&bytes)
}

fn write_socket_leaf(launcher_dir: &File) -> io::Result<Option<String>> {
    let mut entropy = [0_u8; SOCKET_LEAF_ENTROPY_BYTES];
    getrandom::fill(&mut entropy)
        .map_err(|_| io::Error::other("could not generate browser-bridge socket identifier"))?;
    let leaf = format!("{SOCKET_LEAF_PREFIX}{}", URL_SAFE_NO_PAD.encode(entropy));
    let temporary = format!(".{SOCKET_DIR_FILE}-{}", Uuid::new_v4());
    let fd = unix_fs::openat(
        launcher_dir,
        temporary.as_str(),
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?;
    let mut file = File::from(fd);
    let published = (|| {
        file.write_all(leaf.as_bytes())?;
        file.sync_all()?;
        match unix_fs::renameat_with(
            launcher_dir,
            temporary.as_str(),
            launcher_dir,
            SOCKET_DIR_FILE,
            unix_fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => Ok(Some(leaf)),
            Err(Errno::EXIST) => Ok(None),
            Err(error) => Err(error.into()),
        }
    })();
    if !matches!(published, Ok(Some(_))) {
        unix_fs::unlinkat(launcher_dir, temporary.as_str(), AtFlags::empty()).unwrap_or_default();
    }
    published
}

fn resolve_socket_leaf(
    database: &Path,
    launcher_directory: &Path,
    create: bool,
) -> io::Result<Option<String>> {
    match verified_directory(usage_directory(database)?, create, false) {
        Ok(_) => {}
        Err(error) if !create && error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let dir = match verified_directory(launcher_directory, create, true) {
        Ok(dir) => dir,
        Err(error) if !create && error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    for _ in 0..2 {
        match unix_fs::openat(
            &dir,
            SOCKET_DIR_FILE,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => {
                let file = File::from(fd);
                return read_verified_socket_leaf(&file).map(Some);
            }
            Err(Errno::NOENT) if create => {
                if let Some(leaf) = write_socket_leaf(&dir)? {
                    return Ok(Some(leaf));
                }
            }
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::other(
        "could not resolve browser-bridge socket identifier",
    ))
}

fn open_socket_directory(database: &Path, directory: &Path, create: bool) -> io::Result<File> {
    verified_directory(usage_directory(database)?, create, false)?;
    verified_directory(directory, create, true)
}

fn canonical_database(path: &Path) -> io::Result<PathBuf> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() && metadata.nlink() == 1 => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(invalid_data(
                "usage database must be a regular file without symbolic or hard links",
            ));
        }
        Err(error) => return Err(error),
    }
    match path.canonicalize() {
        Ok(path) => return Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut missing = Vec::new();
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(mut prefix) => {
                prefix.extend(missing.into_iter().rev());
                return Ok(prefix);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(ancestor.file_name().ok_or(error)?);
            }
            Err(error) => return Err(error),
        }
    }
    Err(invalid_data("could not resolve usage database path"))
}

fn socket_entries(dir: &File) -> io::Result<Vec<(OsString, unix_fs::Stat)>> {
    let mut sockets = Vec::new();
    for entry in unix_fs::Dir::read_from(dir)? {
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if !name.as_bytes().starts_with(SOCKET_PREFIX.as_bytes())
            || Path::new(name)
                .extension()
                .is_none_or(|extension| extension != "sock")
        {
            continue;
        }
        match unix_fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(meta) if FileType::from_raw_mode(meta.st_mode) == FileType::Socket => {
                sockets.push((name.to_owned(), meta));
            }
            Ok(_) | Err(Errno::NOENT) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(sockets)
}

async fn connect_socket(path: &Path) -> io::Result<UnixStream> {
    let stream = tokio::time::timeout(DISCOVERY_TIMEOUT, UnixStream::connect(path)).await??;
    if stream.peer_cred()?.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "bridge socket has a different owner",
        ));
    }
    Ok(stream)
}

struct BoundSocket {
    directory: File,
    name: OsString,
    metadata: unix_fs::Stat,
    listener: UnixListener,
    lock: File,
}

fn open_socket_lock(paths: &BridgePaths) -> io::Result<(File, File, PathBuf)> {
    let directory = paths
        .resolve_socket_directory(true)?
        .ok_or_else(|| io::Error::other("missing browser-bridge socket directory"))?;
    let dir = open_socket_directory(&paths.database, &directory, true)?;
    let lock = File::from(unix_fs::openat(
        &dir,
        "host.lock",
        OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    let meta = lock.metadata()?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "browser-bridge lock must be a private regular file",
        ));
    }
    verify_acl(&lock)?;
    Ok((dir, lock, directory))
}

impl BoundSocket {
    async fn bind(paths: &BridgePaths, name: &str) -> io::Result<Self> {
        let paths_for_lock = paths.clone();
        let name = OsString::from(format!("{SOCKET_PREFIX}{name}"));
        let (dir, lock, socket_directory) =
            blocking_io(move || open_socket_lock(&paths_for_lock)).await?;
        loop {
            let attempt = || unix_fs::flock(&lock, FlockOperation::NonBlockingLockExclusive);
            match rustix::io::retry_on_intr(attempt) {
                Ok(()) => break,
                Err(Errno::WOULDBLOCK) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(error) => return Err(error.into()),
            }
        }
        let entry_dir = dir.try_clone()?;
        let stale_entries = blocking_io(move || socket_entries(&entry_dir)).await?;
        for (name, meta) in stale_entries {
            let path = socket_directory.join(&name);
            if let Some(Err(error)) = UnixStream::connect(path).now_or_never()
                && matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                )
            {
                remove_socket(&dir, &name, &meta);
            }
        }
        let path = socket_directory.join(&name);
        let listener = UnixListener::bind(path)?;
        let metadata = unix_fs::statat(&dir, &name, AtFlags::SYMLINK_NOFOLLOW)?;
        rustix::io::retry_on_intr(|| unix_fs::flock(&lock, FlockOperation::Unlock))?;
        Ok(Self {
            directory: dir,
            name,
            metadata,
            listener,
            lock,
        })
    }
}

impl Drop for BoundSocket {
    fn drop(&mut self) {
        if rustix::io::retry_on_intr(|| {
            unix_fs::flock(&self.lock, FlockOperation::NonBlockingLockExclusive)
        })
        .is_ok()
        {
            remove_socket(&self.directory, &self.name, &self.metadata);
        }
    }
}

fn remove_socket(dir: &File, name: &OsStr, metadata: &unix_fs::Stat) {
    if unix_fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|current| {
        FileType::from_raw_mode(current.st_mode) == FileType::Socket
            && current.st_dev == metadata.st_dev
            && current.st_ino == metadata.st_ino
    }) {
        let _removed = unix_fs::unlinkat(dir, name, AtFlags::empty());
    }
}

async fn blocking_io<T: Send + 'static>(
    operation: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(io::Error::other)?
}

const fn supports_browser_bridge(provider: UsageProvider) -> bool {
    matches!(
        provider,
        UsageProvider::OpenAiPlatform | UsageProvider::GoogleCloudBilling
    )
}

fn bridge_account(account: &ConnectedAccount) -> bool {
    account.acquisition == AcquisitionMode::BrowserCapture
        && supports_browser_bridge(account.provider)
}

fn targets(db: &AccountRegistry) -> Result<Vec<BridgeTarget>, ConnectionError> {
    let mut identities = db.identities()?;
    Ok(db
        .list()?
        .into_iter()
        .filter(bridge_account)
        .filter_map(|account| {
            let identity = identities.remove(&account.id)?;
            is_valid_identity_segment(&identity).then_some(BridgeTarget {
                account_id: account.id,
                provider: account.provider,
                identity,
            })
        })
        .collect())
}

impl CapturedPage {
    fn matches_target(&self, target: &BridgeTarget) -> bool {
        self.provider == target.provider
            && self
                .identity
                .as_ref()
                .is_none_or(|identity| identity == &target.identity)
    }

    fn extract(&self, identity: &str, now: i64) -> extract::ExtractOutcome {
        match self.provider {
            UsageProvider::OpenAiPlatform => {
                extract::extract_openai_platform(identity, &self.page, &self.responses, now)
            }
            UsageProvider::GoogleCloudBilling => {
                extract::extract_google_cloud_billing(identity, &self.page, &self.responses, now)
            }
            _ => extract::ExtractOutcome::Pending,
        }
    }
}

impl OwnedLogin {
    async fn ingest_bridge_capture(
        &self,
        capture: CapturedPage,
        requested: Option<&BTreeSet<Uuid>>,
        cancel: &CancellationToken,
    ) -> Result<Vec<BridgeTargetResult>, LoginError> {
        let now = self.now().0;
        let mut results = Vec::new();
        for target in self.with_registry(|db| targets(&db)).await? {
            if cancel.is_cancelled() {
                break;
            }
            if requested.is_some_and(|ids| !ids.contains(&target.account_id))
                || !capture.matches_target(&target)
            {
                continue;
            }
            let account_id = target.account_id;
            let status = self
                .ingest_bridge_target(&capture, target, now, cancel)
                .await;
            results.push(match status {
                Ok(status) => BridgeTargetResult::status(account_id, status),
                Err(code) => BridgeTargetResult::failed(account_id, code),
            });
        }
        Ok(results)
    }

    async fn ingest_bridge_target(
        &self,
        capture: &CapturedPage,
        target: BridgeTarget,
        now: i64,
        cancel: &CancellationToken,
    ) -> Result<BridgeTargetStatus, BridgeFailureCode> {
        let observed_at_ms = capture.observed_at_ms;
        let captured_at = observed_at_ms.div_euclid(1000);
        if observed_at_ms < MIN_OBSERVED_AT_MS
            || observed_at_ms
                > now
                    .saturating_add(snapshot::MAX_FUTURE_SKEW_SECS)
                    .saturating_mul(1000)
                    .saturating_add(999)
        {
            return Err(BridgeFailureCode::InvalidObservation);
        }
        let bytes = match capture.extract(&target.identity, now) {
            extract::ExtractOutcome::Ready(bytes) => bytes,
            extract::ExtractOutcome::AuthRequired(_) => return Ok(BridgeTargetStatus::NotSignedIn),
            extract::ExtractOutcome::IdentityMismatch { .. } => {
                return Ok(BridgeTargetStatus::IdentityMismatch);
            }
            extract::ExtractOutcome::ParseError(_) => return Err(BridgeFailureCode::Parse),
            extract::ExtractOutcome::RequestFailed { status } => {
                return Err(match status {
                    408 | 504 => BridgeFailureCode::Timeout,
                    429 => BridgeFailureCode::RateLimited,
                    _ => BridgeFailureCode::Service,
                });
            }
            extract::ExtractOutcome::Pending => return Err(BridgeFailureCode::CaptureUnavailable),
        };
        let mut payload: Value =
            serde_json::from_slice(&bytes).map_err(|_| BridgeFailureCode::Parse)?;
        payload["captured_at"] = json!(captured_at);
        let grants_verified = payload["grants_verified"].as_bool().unwrap_or(false);
        let offer_inconclusive = payload["offer_probe"].as_str() != Some("confirmed");
        let payload = serde_json::to_vec(&payload).map_err(|_| BridgeFailureCode::Parse)?;
        let id = target.account_id;
        let lease = tokio::time::timeout(CAPTURE_TIMEOUT, self.account_lease(id, cancel))
            .await
            .map_err(|_| BridgeFailureCode::Timeout)?
            .map_err(|_| BridgeFailureCode::Storage)?;
        let cancel = cancel.clone();
        self.with_registry(move |mut db| {
            let _lease = lease;
            let Some((account, fetched, existing)) = db
                .snapshots()?
                .into_iter()
                .find(|(account, _, _)| account.id == id)
            else {
                return Ok(Ok(BridgeTargetStatus::IdentityMismatch));
            };
            if !bridge_account(&account)
                || account.provider != target.provider
                || db.identities()?.get(&id) != Some(&target.identity)
            {
                return Ok(Ok(BridgeTargetStatus::IdentityMismatch));
            }
            if fetched.is_some_and(|at| captured_at < at)
                || existing
                    .as_ref()
                    .and_then(|value| value["observed_at_ms"].as_i64())
                    .is_some_and(|previous| observed_at_ms <= previous)
            {
                return Ok(Err(BridgeFailureCode::StaleObservation));
            }
            let Ok((at, incoming)) = snapshot::build_snapshot(
                target.provider,
                &target.identity,
                &payload,
                now,
                fetched,
                None,
            ) else {
                return Ok(Err(BridgeFailureCode::Parse));
            };
            let mut merged = snapshot::merge_browser_snapshot(
                existing.as_ref(),
                &incoming,
                now,
                grants_verified,
                offer_inconclusive,
            );
            merged["observed_at_ms"] = json!(observed_at_ms);
            redact_offer(&mut merged);
            let version = db.version(id)?;
            if db.put_browser_snapshot(id, version, at, &merged, &cancel)? {
                Ok(Ok(BridgeTargetStatus::Captured))
            } else {
                Ok(Err(BridgeFailureCode::CaptureUnavailable))
            }
        })
        .await
        .map_err(|_| BridgeFailureCode::Storage)?
    }
}

fn redact_offer(snapshot: &mut Value) {
    let Some(resources) = snapshot.get_mut("resources") else {
        return;
    };
    for key in ["dataSharing", "freeTrial"] {
        let Some(offer) = resources.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        offer.remove("detail");
        if !matches!(
            offer.get("unit").and_then(Value::as_str),
            Some("tokens" | "tokens/day")
        ) {
            offer.remove("unit");
        }
    }
}

struct PendingRefresh {
    accounts: BTreeSet<Uuid>,
    captures: BTreeMap<Uuid, BridgeTargetResult>,
    in_flight: usize,
    results: Option<Vec<BridgeTargetResult>>,
    cancel: CancellationToken,
    reply: oneshot::Sender<Vec<BridgeTargetResult>>,
}

impl PendingRefresh {
    fn protocol_error(&mut self) {
        if self.results.is_none() {
            self.results = Some(self.failures(BridgeFailureCode::Protocol));
        }
    }

    fn failures(&self, code: BridgeFailureCode) -> Vec<BridgeTargetResult> {
        self.accounts
            .iter()
            .map(|&id| BridgeTargetResult::failed(id, code))
            .collect()
    }

    fn complete_capture(&mut self, results: Result<Vec<BridgeTargetResult>, LoginError>) {
        self.in_flight -= 1;
        let results = results.unwrap_or_else(|_| self.failures(BridgeFailureCode::Storage));
        for result in results {
            let current = self.captures.entry(result.account_id).or_insert(result);
            if current.status != BridgeTargetStatus::Captured {
                *current = result;
            }
        }
    }

    fn results(&mut self) -> Vec<BridgeTargetResult> {
        let mut reported: BTreeMap<_, _> = self
            .results
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(|result| (result.account_id, result))
            .collect();
        self.accounts
            .iter()
            .map(|&id| {
                if let Some(result) = self.captures.remove(&id) {
                    return result;
                }
                match reported.remove(&id) {
                    Some(result) if result.status != BridgeTargetStatus::Captured => result,
                    _ => BridgeTargetResult::failed(id, BridgeFailureCode::CaptureUnavailable),
                }
            })
            .collect()
    }
}

type Pending = Arc<Mutex<BTreeMap<String, PendingRefresh>>>;

fn finish_refresh(entries: &mut BTreeMap<String, PendingRefresh>, id: &str) {
    if entries
        .get(id)
        .is_some_and(|entry| entry.in_flight == 0 && entry.results.is_some())
        && let Some(mut entry) = entries.remove(id)
    {
        let results = entry.results();
        drop(entry.reply.send(results));
    }
}

pub async fn run_browser_bridge_host(
    owned: OwnedLogin,
    cancel: CancellationToken,
) -> Result<(), LoginError> {
    run_host(
        &owned,
        tokio::io::stdin(),
        tokio::io::stdout(),
        &format!("{}.sock", std::process::id()),
        &cancel,
    )
    .await
}

async fn run_host(
    owned: &OwnedLogin,
    mut input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    socket_name: &str,
    cancel: &CancellationToken,
) -> Result<(), LoginError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Ok(()),
        result = serve_host(owned, &mut input, &mut output, socket_name, cancel) => result,
    }
}

async fn serve_host(
    owned: &OwnedLogin,
    input: &mut (impl AsyncRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    socket_name: &str,
    cancel: &CancellationToken,
) -> Result<(), LoginError> {
    match read_message(input).await.map_err(bridge_error)? {
        Some(BridgeFromExtension::Hello {
            protocol_version: PROTOCOL_VERSION,
            ..
        }) => {}
        Some(BridgeFromExtension::Hello { .. }) => {
            return Err(bridge_error(invalid_data(
                "unsupported native messaging protocol version",
            )));
        }
        Some(_) => {
            return Err(bridge_error(invalid_data(
                "expected a native messaging hello",
            )));
        }
        None => return Ok(()),
    }
    let database = owned.database().to_path_buf();
    let paths = blocking_io(move || BridgePaths::new(&database))
        .await
        .map_err(bridge_error)?;
    let owned = owned.with_database(paths.database.clone());
    let socket = BoundSocket::bind(&paths, socket_name)
        .await
        .map_err(bridge_error)?;
    write_message(
        output,
        &BridgeToExtension::HelloAck {
            protocol_version: PROTOCOL_VERSION,
        },
    )
    .await
    .map_err(bridge_error)?;

    let pending = Pending::default();
    let shutdown = cancel.child_token();
    let _shutdown_guard = shutdown.clone().drop_guard();
    let (send, receive) = mpsc::channel(MAX_CLIENTS);
    tokio::select! {
        result = read_extension(&owned, input, &pending, &shutdown) => result,
        result = accept_clients(&owned, &paths.database_id, &socket.listener, &send, &pending, &shutdown) => result.map_err(bridge_error),
        result = write_extension(output, receive) => result.map_err(bridge_error),
    }
}

async fn read_extension(
    owned: &OwnedLogin,
    input: &mut (impl AsyncRead + Unpin),
    pending: &Pending,
    cancel: &CancellationToken,
) -> Result<(), LoginError> {
    let mut captures = JoinSet::new();
    let slots = Arc::new(Semaphore::new(MAX_CAPTURE_TASKS));
    let bytes = Arc::new(Semaphore::new(MAX_QUEUED_CAPTURE_BYTES));
    let passive = Arc::new(Semaphore::new(MAX_PASSIVE_CAPTURES));
    while let Some(frame) = read_frame(input).await.map_err(bridge_error)? {
        let frame_bytes = frame.len();
        let Ok(message) = serde_json::from_str(&frame) else {
            reject_bad_message(pending, &frame).await;
            continue;
        };
        while captures.try_join_next().is_some() {}
        match message {
            BridgeFromExtension::Capture {
                request_id,
                capture,
            } => {
                let passive_slot = if request_id.is_none() {
                    let (Ok(passive_slot), Ok(capture_slot)) = (
                        Arc::clone(&passive).try_acquire_owned(),
                        Arc::clone(&slots).try_acquire_owned(),
                    ) else {
                        continue;
                    };
                    Some((passive_slot, capture_slot))
                } else {
                    None
                };
                if captures.len() >= MAX_QUEUED_CAPTURES {
                    continue;
                }
                let Ok(reserved) = Arc::clone(&bytes)
                    .try_acquire_many_owned(u32::try_from(frame_bytes).unwrap_or(u32::MAX))
                else {
                    continue;
                };
                let (requested, cancel) = if let Some(id) = &request_id {
                    let mut entries = pending.lock().await;
                    let Some(entry) = entries.get_mut(id).filter(|e| e.results.is_none()) else {
                        continue;
                    };
                    entry.in_flight += 1;
                    (Some(entry.accounts.clone()), entry.cancel.clone())
                } else {
                    (None, cancel.clone())
                };
                let owned = owned.clone();
                let pending = Arc::clone(pending);
                let slots = Arc::clone(&slots);
                captures.spawn(async move {
                    let manual_slot = if passive_slot.is_none() {
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => None,
                            slot = slots.acquire_owned() => slot.ok(),
                        }
                    } else {
                        None
                    };
                    let results = if manual_slot.is_some() || passive_slot.is_some() {
                        owned
                            .ingest_bridge_capture(capture, requested.as_ref(), &cancel)
                            .await
                    } else {
                        Ok(Vec::new())
                    };
                    drop((reserved, passive_slot, manual_slot));
                    let Some(id) = request_id else { return };
                    let mut entries = pending.lock().await;
                    let Some(entry) = entries.get_mut(&id) else {
                        return;
                    };
                    entry.complete_capture(results);
                    finish_refresh(&mut entries, &id);
                });
            }
            BridgeFromExtension::RefreshDone {
                request_id,
                results,
            } => {
                let mut entries = pending.lock().await;
                if let Some(entry) = entries.get_mut(&request_id) {
                    entry.results.get_or_insert(results);
                    finish_refresh(&mut entries, &request_id);
                }
            }
            BridgeFromExtension::Hello { .. } | BridgeFromExtension::Pong { .. } => {}
        }
    }
    while captures.join_next().await.is_some() {}
    Ok(())
}

async fn reject_bad_message(pending: &Pending, frame: &str) {
    let mut entries = pending.lock().await;
    let ids = match serde_json::from_str::<Value>(frame) {
        Ok(message) => message["request_id"]
            .as_str()
            .map(str::to_owned)
            .into_iter()
            .collect(),
        Err(_) => entries.keys().cloned().collect::<Vec<_>>(),
    };
    for id in ids {
        if let Some(entry) = entries.get_mut(&id) {
            entry.protocol_error();
            finish_refresh(&mut entries, &id);
        }
    }
}

async fn write_extension(
    output: &mut (impl AsyncWrite + Unpin),
    mut receive: mpsc::Receiver<BridgeToExtension>,
) -> io::Result<()> {
    while let Some(message) = receive.recv().await {
        write_message(output, &message).await?;
    }
    Ok(())
}

async fn accept_clients(
    owned: &OwnedLogin,
    database_id: &str,
    listener: &UnixListener,
    outbound: &mpsc::Sender<BridgeToExtension>,
    pending: &Pending,
    shutdown: &CancellationToken,
) -> io::Result<()> {
    let extension_batch = Mutex::new(());
    let mut clients = FuturesUnordered::new();
    loop {
        tokio::select! {
            stream = listener.accept(), if clients.len() < MAX_CLIENTS => {
                let (stream, _) = stream?;
                if stream.peer_cred().is_ok_and(|peer| peer.uid() == rustix::process::geteuid().as_raw()) {
                    clients.push(serve_client(owned, database_id, stream, outbound, pending, &extension_batch, shutdown));
                }
            }
            result = clients.next(), if !clients.is_empty() => {
                drop(result);
            }
        }
    }
}

async fn serve_client(
    owned: &OwnedLogin,
    database_id: &str,
    mut stream: UnixStream,
    outbound: &mpsc::Sender<BridgeToExtension>,
    pending: &Pending,
    extension_batch: &Mutex<()>,
    shutdown: &CancellationToken,
) -> io::Result<()> {
    let Some(BridgeUdsRequest::Refresh {
        database_id: requested_database,
        request_id,
        targets,
    }) = tokio::time::timeout(UDS_REQUEST_TIMEOUT, read_message(&mut stream)).await??
    else {
        return Ok(());
    };
    if requested_database != database_id {
        return Err(invalid_data("browser bridge database identity mismatch"));
    }
    let deadline = tokio::time::Instant::now() + refresh_timeout(targets.len());
    let cancel = shutdown.child_token();
    let _cancel_guard = cancel.clone().drop_guard();
    let refresh = serve_refresh(
        owned,
        targets,
        outbound,
        pending,
        extension_batch,
        deadline,
        &cancel,
    );
    tokio::pin!(refresh);
    let mut probe = [0];
    let results = tokio::select! {
        biased;
        _ = stream.read(&mut probe) => {
            cancel.cancel();
            refresh.await;
            return Ok(());
        }
        results = &mut refresh => results,
    };
    let response = BridgeUdsResponse::RefreshDone {
        request_id,
        results,
    };
    tokio::time::timeout(UDS_REPLY_TIMEOUT, write_message(&mut stream, &response)).await?
}

async fn serve_refresh(
    owned: &OwnedLogin,
    requested: Vec<BridgeTarget>,
    outbound: &mpsc::Sender<BridgeToExtension>,
    pending: &Pending,
    extension_batch: &Mutex<()>,
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> Vec<BridgeTargetResult> {
    let requested: BTreeMap<_, _> = requested
        .into_iter()
        .map(|target| (target.account_id, target))
        .collect();
    if requested.is_empty() {
        return Vec::new();
    }
    let registry = tokio::select! {
        biased;
        () = cancel.cancelled() => return Vec::new(),
        result = tokio::time::timeout_at(deadline, owned.with_registry(|db| targets(&db))) => result,
    };
    let targets: Vec<_> = match registry {
        Ok(Ok(targets)) => targets
            .into_iter()
            .filter(|target| requested.get(&target.account_id) == Some(target))
            .collect(),
        Ok(Err(_)) => {
            return requested
                .keys()
                .map(|&id| BridgeTargetResult::failed(id, BridgeFailureCode::Storage))
                .collect();
        }
        Err(_) => {
            return requested
                .keys()
                .map(|&id| BridgeTargetResult::failed(id, BridgeFailureCode::Timeout))
                .collect();
        }
    };
    let mut results = Vec::with_capacity(targets.len());
    let mut batches = targets.chunks(EXTENSION_BATCH_TARGETS);
    while let Some(batch) = batches.next() {
        let _slot = tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            () = tokio::time::sleep_until(deadline) => {
                results.extend(batch.iter().chain(batches.flatten()).map(|target| {
                    BridgeTargetResult::failed(target.account_id, BridgeFailureCode::Timeout)
                }));
                break;
            }
            slot = extension_batch.lock() => slot,
        };
        let batch_timeout = refresh_timeout(batch.len()).saturating_sub(DISCOVERY_TIMEOUT);
        let batch_deadline = deadline.min(tokio::time::Instant::now() + batch_timeout);
        results.extend(
            refresh_extension_batch(
                batch.to_vec(),
                outbound,
                pending,
                batch_deadline,
                cancel.child_token(),
            )
            .await,
        );
    }
    results
}

async fn refresh_extension_batch(
    targets: Vec<BridgeTarget>,
    outbound: &mpsc::Sender<BridgeToExtension>,
    pending: &Pending,
    deadline: tokio::time::Instant,
    cancel: CancellationToken,
) -> Vec<BridgeTargetResult> {
    let extension_id = Uuid::new_v4().to_string();
    let accounts: BTreeSet<_> = targets.iter().map(|target| target.account_id).collect();
    let (reply, receive) = oneshot::channel();
    pending.lock().await.insert(
        extension_id.clone(),
        PendingRefresh {
            accounts: accounts.clone(),
            captures: BTreeMap::new(),
            in_flight: 0,
            results: None,
            cancel: cancel.clone(),
            reply,
        },
    );
    let mut sent = false;
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(BridgeFailureCode::Disconnected),
        result = tokio::time::timeout_at(deadline, async {
            outbound.send(BridgeToExtension::Refresh { request_id: extension_id.clone(), targets })
                .await.map_err(|_| BridgeFailureCode::Disconnected)?;
            sent = true;
            receive.await.map_err(|_| BridgeFailureCode::Disconnected)
        }) => result.unwrap_or(Err(BridgeFailureCode::Timeout)),
    };
    match result {
        Ok(results) => results,
        Err(code) => {
            cancel.cancel();
            let captured = pending
                .lock()
                .await
                .remove(&extension_id)
                .map_or_default(|entry| entry.captures);
            if sent {
                let _sent = tokio::time::timeout(
                    DISCOVERY_TIMEOUT,
                    outbound.send(BridgeToExtension::Cancel {
                        request_id: extension_id,
                    }),
                )
                .await;
            }
            accounts
                .into_iter()
                .map(|id| {
                    captured
                        .get(&id)
                        .copied()
                        .unwrap_or_else(|| BridgeTargetResult::failed(id, code))
                })
                .collect()
        }
    }
}

fn bridge_outcomes(
    accounts: &[&ConnectedAccount],
    mut result: impl FnMut() -> Result<Option<SkipReason>, LoginError>,
) -> RefreshResults {
    accounts
        .iter()
        .map(|account| (account.id, result()))
        .collect()
}

impl OwnedLogin {
    pub async fn refresh_via_bridge(
        &self,
        accounts: &[ConnectedAccount],
        cancel: &CancellationToken,
    ) -> RefreshResults {
        let accounts: Vec<_> = accounts
            .iter()
            .filter(|account| account.acquisition == AcquisitionMode::BrowserCapture)
            .collect();
        let mut outcomes = bridge_outcomes(&accounts, || Ok(Some(SkipReason::BrowserNotConnected)));
        if !accounts.iter().any(|account| bridge_account(account)) {
            return outcomes;
        }
        let database = self.database().to_path_buf();
        let discovery = blocking_io(move || {
            let paths = BridgePaths::new(&database)?;
            Ok((paths.discover()?, paths))
        });
        let (sockets, paths) = match discovery.await {
            Ok(discovered) => discovered,
            Err(error) => {
                return bridge_outcomes(&accounts, || Err(LoginError::Capture(plain(&error))));
            }
        };
        let probes = sockets
            .into_iter()
            .map(|path| async move { connect_socket(&path).await })
            .collect::<FuturesUnordered<_>>();
        let streams: Vec<_> = tokio::select! {
            biased;
            () = cancel.cancelled() => return bridge_outcomes(&accounts, || Err(LoginError::Cancelled)),
            streams = probes.filter_map(|result| async move { result.ok() }).collect() => streams,
        };
        if streams.is_empty() {
            return outcomes;
        }
        let owned = self.with_database(paths.database);
        let mut targets = match owned.with_registry(|db| targets(&db)).await {
            Ok(targets) => targets,
            Err(error) => {
                return bridge_outcomes(&accounts, || Err(LoginError::Capture(plain(&error))));
            }
        };
        targets.retain(|target| outcomes.contains_key(&target.account_id));
        if targets.is_empty() {
            return outcomes;
        }
        let requested: BTreeSet<_> = targets.iter().map(|target| target.account_id).collect();
        let mut requests = JoinSet::new();
        for stream in streams {
            requests.spawn(request_refresh(
                stream,
                paths.database_id.clone(),
                targets.clone(),
            ));
        }
        let mut transport_failure = None;
        while let Some(response) = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            response = requests.join_next() => response,
        } {
            let results = match response {
                Ok(Ok(results)) => results,
                Ok(Err(error)) => {
                    transport_failure = Some(match error.kind() {
                        io::ErrorKind::TimedOut => BridgeFailureCode::Timeout,
                        io::ErrorKind::InvalidData => BridgeFailureCode::Protocol,
                        _ => BridgeFailureCode::Disconnected,
                    });
                    continue;
                }
                Err(_) => {
                    transport_failure = Some(BridgeFailureCode::Disconnected);
                    continue;
                }
            };
            for result in results {
                if !requested.contains(&result.account_id) {
                    continue;
                }
                let Some(current) = outcomes.get_mut(&result.account_id) else {
                    continue;
                };
                match result.status {
                    BridgeTargetStatus::Captured => *current = Ok(None),
                    BridgeTargetStatus::NotSignedIn | BridgeTargetStatus::IdentityMismatch
                        if matches!(current, Ok(Some(SkipReason::BrowserNotConnected))) =>
                    {
                        *current = Ok(Some(SkipReason::BrowserSignInRequired));
                    }
                    BridgeTargetStatus::Error if !matches!(current, Ok(None)) => {
                        let code = result.code.unwrap_or(BridgeFailureCode::CaptureUnavailable);
                        let retry_after_seconds = (code == BridgeFailureCode::RateLimited)
                            .then_some(result.retry_after_seconds)
                            .flatten();
                        *current = Err(LoginError::Bridge {
                            code,
                            retry_after_seconds,
                        });
                    }
                    _ => {}
                }
            }
        }
        for id in requested {
            let Some(current) = outcomes.get_mut(&id) else {
                continue;
            };
            if cancel.is_cancelled() && !matches!(current, Ok(None)) {
                *current = Err(LoginError::Cancelled);
            } else if matches!(current, Ok(Some(SkipReason::BrowserNotConnected))) {
                *current = Err(transport_failure
                    .unwrap_or(BridgeFailureCode::Protocol)
                    .into());
            }
        }
        outcomes
    }
}

fn refresh_timeout(target_count: usize) -> Duration {
    let waves =
        u32::try_from(target_count.div_ceil(EXTENSION_REFRESH_CONCURRENCY)).unwrap_or(u32::MAX);
    let batches = u32::try_from(target_count.div_ceil(EXTENSION_BATCH_TARGETS)).unwrap_or(u32::MAX);
    EXTENSION_TARGET_TIMEOUT * waves
        + (EXTENSION_TARGET_TIMEOUT + CAPTURE_TIMEOUT + DISCOVERY_TIMEOUT) * batches
}

async fn request_refresh(
    mut stream: UnixStream,
    database_id: String,
    targets: Vec<BridgeTarget>,
) -> io::Result<Vec<BridgeTargetResult>> {
    let request_id = Uuid::new_v4().to_string();
    let timeout = UDS_REQUEST_TIMEOUT + refresh_timeout(targets.len()) + UDS_REPLY_TIMEOUT;
    tokio::time::timeout(timeout, async {
        let request = BridgeUdsRequest::Refresh {
            database_id,
            request_id: request_id.clone(),
            targets,
        };
        write_message(&mut stream, &request).await?;
        match read_message(&mut stream).await? {
            Some(BridgeUdsResponse::RefreshDone {
                request_id: response_id,
                results,
            }) if response_id == request_id => Ok(results),
            Some(_) => Err(invalid_data("mismatched browser bridge response")),
            None => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "browser bridge disconnected",
            )),
        }
    })
    .await?
}

fn shell_quote(path: &Path) -> io::Result<String> {
    let value = path
        .to_str()
        .ok_or_else(|| invalid_data("native messaging paths must be valid UTF-8"))?;
    Ok(format!("'{}'", value.replace('\'', "'\"'\"'")))
}

fn private_directory_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "directory must be owned by the current user with no group or other access",
    )
}

fn verify_directory_metadata(dir: &File, private: bool) -> io::Result<()> {
    let metadata = dir.metadata()?;
    let owner = metadata.uid();
    let user = rustix::process::geteuid().as_raw();
    let mode = metadata.mode();
    if private && (owner != user || mode & 0o077 != 0) {
        return Err(private_directory_error());
    }
    if (owner != 0 && owner != user) || (mode & 0o022 != 0 && !(owner == 0 && mode & 0o1000 != 0)) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "native messaging directory has unsafe ownership or permissions",
        ));
    }
    verify_acl(dir)
}

#[cfg(target_os = "macos")]
fn verify_acl(file: &File) -> io::Result<()> {
    jackin_darwin_acl::verify_trusted_write_access(file, rustix::process::geteuid().as_raw())
}

#[cfg(not(target_os = "macos"))]
const fn verify_acl(_file: &File) -> io::Result<()> {
    Ok(())
}

fn verified_directory(path: &Path, create: bool, private: bool) -> io::Result<File> {
    #[cfg(target_os = "macos")]
    let path = ["tmp", "var"]
        .into_iter()
        .find_map(|name| {
            let alias = Path::new("/").join(name);
            let suffix = path.strip_prefix(&alias).ok()?;
            let system_path = Path::new("private").join(name);
            (fs::read_link(alias).ok()? == system_path)
                .then(|| Path::new("/").join(system_path).join(suffix))
        })
        .unwrap_or_else(|| path.to_path_buf());
    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) {
        return Err(invalid_data("native messaging directory must be absolute"));
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut dir = File::from(unix_fs::open("/", flags, Mode::empty())?);
    verify_directory_metadata(&dir, private && components.peek().is_none())?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(invalid_data("invalid native messaging directory component"));
        };
        let private_leaf = private && components.peek().is_none();
        let fd = match unix_fs::openat(&dir, name, flags, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                match unix_fs::mkdirat(&dir, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
                unix_fs::openat(&dir, name, flags, Mode::empty())?
            }
            Err(Errno::NOTDIR | Errno::LOOP) if private_leaf => {
                return Err(private_directory_error());
            }
            result => result?,
        };
        dir = File::from(fd);
        verify_directory_metadata(&dir, private_leaf)?;
    }
    Ok(dir)
}

fn verify_executable(executable: &Path) -> io::Result<fs::Metadata> {
    let parent = verified_directory(usage_directory(executable)?, false, false)?;
    let name = executable
        .file_name()
        .ok_or_else(|| invalid_data("native messaging executable must have a file name"))?;
    let file = open_install_file(&parent, name)?;
    let metadata = file.metadata()?;
    let owner = metadata.uid();
    if !metadata.is_file()
        || (owner != 0 && owner != rustix::process::geteuid().as_raw())
        || metadata.mode() & 0o022 != 0
        || metadata.mode() & 0o111 == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "native messaging executable must be a regular executable owned by root or the current user without group or other write access",
        ));
    }
    verify_acl(&file)?;
    Ok(metadata)
}

fn open_install_file(directory: &File, name: &OsStr) -> io::Result<File> {
    Ok(File::from(unix_fs::openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?))
}

#[cfg(target_os = "macos")]
const LAUNCHER_ATTRIBUTE: &str = "com.tailrocks.jackin.browser-bridge";
#[cfg(not(target_os = "macos"))]
const LAUNCHER_ATTRIBUTE: &str = "user.jackin.browser-bridge";

fn install_alias_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "native messaging paths alias the usage database or jackin executable",
    )
}

fn reject_install_alias(
    path: &Path,
    database: &Path,
    executable: &Path,
    database_metadata: Option<&fs::Metadata>,
    executable_metadata: &fs::Metadata,
) -> io::Result<()> {
    if path == database || path == executable {
        return Err(install_alias_error());
    }
    match path.metadata() {
        Ok(metadata)
            if same_file(&metadata, executable_metadata)
                || database_metadata.is_some_and(|db| same_file(&metadata, db)) =>
        {
            Err(install_alias_error())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn same_file(first: &fs::Metadata, second: &fs::Metadata) -> bool {
    first.dev() == second.dev() && first.ino() == second.ino()
}

fn launcher_marker(database_id: &str, script: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(database_id.as_bytes());
    digest.update([0]);
    digest.update(script);
    URL_SAFE_NO_PAD.encode(digest.finalize())
}

fn existing_launcher(
    directory: &File,
    name: &OsStr,
    database_id: &str,
) -> io::Result<Option<File>> {
    let file = match open_install_file(directory, name) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    let unmanaged = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "existing launcher is not managed by Jackin",
        )
    };
    let mut marker = [0; 43];
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
        || !unix_fs::fgetxattr(&file, LAUNCHER_ATTRIBUTE, &mut marker)
            .is_ok_and(|len| len == marker.len())
    {
        return Err(unmanaged());
    }
    verify_acl(&file)?;
    const MAX_LAUNCHER_BYTES: u64 = 64 * 1024;
    let mut script = Vec::new();
    (&file)
        .take(MAX_LAUNCHER_BYTES + 1)
        .read_to_end(&mut script)?;
    if script.len() > usize::try_from(MAX_LAUNCHER_BYTES).unwrap_or(usize::MAX)
        || marker.as_slice() != launcher_marker(database_id, &script).as_bytes()
    {
        return Err(unmanaged());
    }
    Ok(Some(file))
}

fn write_install_file(
    directory: &File,
    name: &OsStr,
    mode: u32,
    bytes: &[u8],
    launcher: Option<(&str, Option<&File>)>,
) -> io::Result<()> {
    let temporary = format!(".{NATIVE_HOST_NAME}-{}", Uuid::new_v4());
    let fd = unix_fs::openat(
        directory,
        temporary.as_str(),
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::RUSR | Mode::WUSR,
    )?;
    let mut file = File::from(fd);
    let result = (|| {
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        verify_acl(&file)?;
        if let Some((database_id, prior)) = launcher {
            let marker = launcher_marker(database_id, bytes);
            unix_fs::fsetxattr(
                &file,
                LAUNCHER_ATTRIBUTE,
                marker.as_bytes(),
                unix_fs::XattrFlags::CREATE,
            )?;
            if let Some(prior) = prior {
                let current = open_install_file(directory, name)?.metadata()?;
                if !same_file(&current, &prior.metadata()?) {
                    return Err(io::Error::other(
                        "native messaging launcher changed during installation",
                    ));
                }
            } else {
                return unix_fs::renameat_with(
                    directory,
                    temporary.as_str(),
                    directory,
                    name,
                    unix_fs::RenameFlags::NOREPLACE,
                )
                .map_err(io::Error::from);
            }
        }
        unix_fs::renameat(directory, temporary.as_str(), directory, name).map_err(io::Error::from)
    })();
    if result.is_err() {
        unix_fs::unlinkat(directory, temporary.as_str(), AtFlags::empty()).unwrap_or_default();
    }
    result
}

#[cfg(target_os = "macos")]
const CHROMIUM_DIRECTORIES: &[&str] = &[
    "Google/Chrome",
    "Google/Chrome Beta",
    "Google/Chrome Canary",
    "Google/Chrome Dev",
    "Chromium",
    "BraveSoftware/Brave-Browser",
    "Microsoft Edge",
    "Arc/User Data",
];

#[cfg(not(target_os = "macos"))]
const CHROMIUM_DIRECTORIES: &[&str] = &[
    "google-chrome",
    "google-chrome-beta",
    "google-chrome-canary",
    "google-chrome-unstable",
    "chromium",
    "BraveSoftware/Brave-Browser",
    "microsoft-edge",
    "Arc/User Data",
];

fn chromium_config_directory(home: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        xdg_config_home
            .filter(|path| path.is_absolute())
            .map_or_else(|| home.join(".config"), Path::to_path_buf)
    }
}

pub fn install_native_messaging_hosts(
    database: &Path,
    executable: &Path,
    home: &Path,
    xdg_config_home: Option<&Path>,
    extension_ids: &[String],
) -> io::Result<Vec<PathBuf>> {
    if extension_ids.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "load the unpacked extension in chrome://extensions and pass --extension-id <id>",
        ));
    }
    if !extension_ids
        .iter()
        .all(|id| id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "each --extension-id must contain exactly 32 lowercase letters from a through p",
        ));
    }

    let database = std::path::absolute(database)?;
    let usage = usage_directory(&database)?;
    verified_directory(usage, true, true)?;
    let paths = BridgePaths::new(&database)?;
    let database_metadata = match paths.database.metadata() {
        Ok(metadata) if metadata.is_file() && metadata.nlink() == 1 => Some(metadata),
        Ok(_) => {
            return Err(invalid_data(
                "usage database must be a regular file without hard links",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let executable = executable.canonicalize()?;
    let executable_metadata = verify_executable(&executable)?;
    if executable == paths.database
        || database_metadata
            .as_ref()
            .is_some_and(|db| same_file(db, &executable_metadata))
    {
        return Err(install_alias_error());
    }
    let wrapper_name = OsStr::new("host");
    let wrapper = paths.launcher_directory.join(wrapper_name);
    reject_install_alias(
        &wrapper,
        &paths.database,
        &executable,
        database_metadata.as_ref(),
        &executable_metadata,
    )?;
    let launcher_dir = verified_directory(&paths.launcher_directory, true, true)?;
    let prior = existing_launcher(&launcher_dir, wrapper_name, &paths.database_id)?;
    let script = format!(
        "#!/bin/sh\nexec {} usage browser-bridge --database {} \"$@\"\n",
        shell_quote(&executable)?,
        shell_quote(&paths.database)?,
    );
    let mut chromium = json!({
        "name": NATIVE_HOST_NAME,
        "description": "Jackin usage browser bridge",
        "path": wrapper.to_str().ok_or_else(|| invalid_data("native messaging paths must be valid UTF-8"))?,
        "type": "stdio",
    });
    chromium["allowed_origins"] = json!(
        extension_ids
            .iter()
            .map(|id| format!("chrome-extension://{id}/"))
            .collect::<BTreeSet<_>>()
    );
    let chromium = serde_json::to_vec_pretty(&chromium)?;

    let home = std::path::absolute(home)?;
    let chromium_base = chromium_config_directory(&home, xdg_config_home);
    let name = format!("{NATIVE_HOST_NAME}.json");
    let directories = CHROMIUM_DIRECTORIES
        .iter()
        .map(|directory| {
            let path = chromium_base.join(directory).join("NativeMessagingHosts");
            let dir = verified_directory(&path, true, false)?;
            reject_install_alias(
                &path.join(&name),
                &paths.database,
                &executable,
                database_metadata.as_ref(),
                &executable_metadata,
            )?;
            Ok((path, dir))
        })
        .collect::<io::Result<Vec<_>>>()?;
    write_install_file(
        &launcher_dir,
        wrapper_name,
        0o700,
        script.as_bytes(),
        Some((&paths.database_id, prior.as_ref())),
    )?;
    let mut installed = Vec::new();
    for (path, dir) in directories {
        write_install_file(&dir, OsStr::new(&name), 0o600, &chromium, None)?;
        installed.push(path.join(&name));
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;
    use std::fs::DirBuilder;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    type TestResult<T = ()> = Result<T, Box<dyn Error>>;

    #[tokio::test]
    async fn framing_preserves_utf8_and_uses_little_endian_lengths() -> TestResult {
        let mut framed = Vec::new();
        write_frame(&mut framed, "øx").await?;
        assert_eq!(framed, [3, 0, 0, 0, 195, 184, b'x']);
        write_frame(&mut framed, "second").await?;
        let mut reader = framed.as_slice();
        assert_eq!(read_frame(&mut reader).await?.as_deref(), Some("øx"));
        assert_eq!(read_frame(&mut reader).await?.as_deref(), Some("second"));
        assert_eq!(read_frame(&mut reader).await?, None);

        let mut maximal = Vec::new();
        let payload = "x".repeat(MAX_BRIDGE_FRAME_BYTES);
        write_frame(&mut maximal, &payload).await?;
        assert_eq!(read_frame(&mut maximal.as_slice()).await?, Some(payload));
        Ok(())
    }

    #[tokio::test]
    async fn framing_rejects_invalid_lengths_truncation_and_non_utf8() -> TestResult {
        let oversized = u32::try_from(MAX_BRIDGE_FRAME_BYTES + 1)?.to_le_bytes();
        for (mut input, kind) in [
            ([0, 0, 0, 0].as_slice(), io::ErrorKind::InvalidData),
            (oversized.as_slice(), io::ErrorKind::InvalidData),
            ([1, 0].as_slice(), io::ErrorKind::UnexpectedEof),
            ([2, 0, 0, 0, b'x'].as_slice(), io::ErrorKind::UnexpectedEof),
            ([1, 0, 0, 0, 0xff].as_slice(), io::ErrorKind::InvalidData),
        ] {
            assert!(matches!(read_frame(&mut input).await, Err(error) if error.kind() == kind));
        }
        let mut output = Vec::new();
        let big = "x".repeat(MAX_BRIDGE_FRAME_BYTES + 1);
        for invalid in ["", big.as_str()] {
            assert!(
                matches!(write_frame(&mut output, invalid).await, Err(error) if error.kind() == io::ErrorKind::InvalidData)
            );
        }
        assert!(output.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn installer_writes_manifests_and_quotes_host_arguments() -> TestResult {
        let root = tempfile::tempdir()?;
        let home = root.path().join("browser home");
        let database = root
            .path()
            .join("usage files' here")
            .join("accounts.sqlite");
        let executable = root.path().join("my jackin's executable");
        fs::write(&executable, b"#!/bin/sh\nprintf '%s\\n' \"$@\"\n")?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
        let paths = BridgePaths::new(&database)?;
        let wrapper = paths.launcher_directory.join("host");
        let id_a = "a".repeat(32);
        let id_b = "p".repeat(32);
        for invalid in [
            vec![],
            vec!["*".to_owned()],
            vec!["A".repeat(32)],
            vec!["a".repeat(31)],
        ] {
            assert!(matches!(
                install_native_messaging_hosts(&database, &executable, &home, None, &invalid),
                Err(error) if error.kind() == io::ErrorKind::InvalidInput
            ));
        }
        assert!(!wrapper.exists());
        assert!(!home.exists());

        let manifests = install_native_messaging_hosts(
            &database,
            &executable,
            &home,
            None,
            &[id_b.clone(), id_a.clone(), id_b.clone()],
        )?;
        let chrome = if cfg!(target_os = "macos") {
            "Library/Application Support/Google/Chrome/NativeMessagingHosts"
        } else {
            ".config/google-chrome/NativeMessagingHosts"
        };
        let name = format!("{NATIVE_HOST_NAME}.json");
        let chrome_path = home.join(chrome).join(&name);
        assert_eq!(manifests.len(), CHROMIUM_DIRECTORIES.len());
        assert!(manifests.contains(&chrome_path));
        for path in manifests {
            assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
            let manifest: Value = serde_json::from_slice(&fs::read(path)?)?;
            assert_eq!(manifest["name"], NATIVE_HOST_NAME);
            assert_eq!(manifest["type"], "stdio");
            assert_eq!(
                manifest["path"],
                wrapper.to_str().ok_or("invalid wrapper path")?
            );
            assert_eq!(
                manifest["allowed_origins"],
                json!([
                    format!("chrome-extension://{id_a}/"),
                    format!("chrome-extension://{id_b}/")
                ])
            );
            assert!(manifest.get("allowed_extensions").is_none());
        }

        assert_eq!(fs::metadata(&wrapper)?.mode() & 0o777, 0o700);
        let output = tokio::process::Command::new("/bin/sh")
            .arg(&wrapper)
            .args(["origin with spaces", "--browser-arg"])
            .output()
            .await?;
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)?
                .lines()
                .collect::<Vec<_>>(),
            [
                "usage",
                "browser-bridge",
                "--database",
                paths
                    .database
                    .to_str()
                    .ok_or("invalid test database path")?,
                "origin with spaces",
                "--browser-arg"
            ]
        );
        Ok(())
    }

    #[test]
    fn installer_rejects_writable_files_and_unsafe_ancestors() -> TestResult {
        let root = tempfile::tempdir()?;
        let unsafe_parent = root.path().join("unsafe");
        let database = root.path().join("usage/accounts.db");
        let executable = root.path().join("jackin");
        let home = root.path().join("home");
        let id = "a".repeat(32);
        fs::write(&executable, b"fixture")?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o775))?;
        assert!(matches!(
            install_native_messaging_hosts(
                &database,
                &executable,
                &home,
                None,
                std::slice::from_ref(&id)
            ),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied
        ));
        assert!(!database.with_file_name("browser-bridge-host").exists());
        assert!(!home.exists());

        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
        fs::create_dir(&unsafe_parent)?;
        fs::set_permissions(&unsafe_parent, fs::Permissions::from_mode(0o777))?;
        let unsafe_database = unsafe_parent.join("usage/accounts.db");
        assert!(matches!(
            install_native_messaging_hosts(
                &unsafe_database,
                &executable,
                &home,
                None,
                std::slice::from_ref(&id)
            ),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied
        ));
        assert!(
            !unsafe_database
                .with_file_name("browser-bridge-host")
                .exists()
        );
        assert!(!home.exists());

        let unsafe_home = unsafe_parent.join("browser-home");
        assert!(matches!(
            install_native_messaging_hosts(
                &database,
                &executable,
                &unsafe_home,
                None,
                std::slice::from_ref(&id)
            ),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied
        ));
        assert!(!unsafe_home.exists());
        let linked_home = root.path().join("linked-home");
        symlink(&unsafe_parent, &linked_home)?;
        assert!(matches!(
            install_native_messaging_hosts(&database, &executable, &linked_home, None, &[id]),
            Err(error) if matches!(error.raw_os_error(), Some(code)
                if code == Errno::NOTDIR.raw_os_error() || code == Errno::LOOP.raw_os_error())
        ));
        assert_eq!(fs::read_dir(&unsafe_parent)?.count(), 0);
        Ok(())
    }

    #[test]
    fn installer_replaces_only_jackin_managed_launchers_and_checks_aliases() -> TestResult {
        let root = tempfile::tempdir()?;
        let database = root.path().join("usage/accounts.db");
        let home = root.path().join("home");
        let executable = Path::new("/bin/sh");
        let ids = ["a".repeat(32)];
        assert_eq!(fs::metadata(executable)?.uid(), 0);
        let launcher = BridgePaths::new(&database)?.launcher_directory.join("host");
        let manifests = install_native_messaging_hosts(&database, executable, &home, None, &ids)?;
        let installed = fs::read(&launcher)?;
        assert_eq!(
            fs::metadata(launcher.parent().ok_or("missing launcher directory")?)?.mode() & 0o777,
            0o700
        );
        assert_eq!(
            manifests,
            install_native_messaging_hosts(&database, executable, &home, None, &ids)?
        );
        assert_eq!(fs::read(&launcher)?, installed);

        fs::write(&launcher, b"locally edited script")?;
        assert!(
            matches!(install_native_messaging_hosts(&database, executable, &home, None, &ids), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
        );
        assert_eq!(fs::read(&launcher)?, b"locally edited script");
        fs::remove_file(&launcher)?;

        fs::write(&database, b"database contents")?;
        symlink(&database, &launcher)?;
        assert!(
            matches!(install_native_messaging_hosts(&database, executable, &home, None, &ids), Err(error) if error.kind() == io::ErrorKind::InvalidInput)
        );
        assert_eq!(fs::read(&database)?, b"database contents");
        assert!(fs::symlink_metadata(&launcher)?.is_symlink());
        fs::remove_file(&launcher)?;

        let local_executable = root.path().join("jackin");
        fs::write(&local_executable, b"executable contents")?;
        fs::set_permissions(&local_executable, fs::Permissions::from_mode(0o700))?;
        fs::hard_link(&local_executable, &launcher)?;
        assert!(
            matches!(install_native_messaging_hosts(&database, &local_executable, &home, None, &ids), Err(error) if error.kind() == io::ErrorKind::InvalidInput)
        );
        assert_eq!(fs::read(&local_executable)?, b"executable contents");
        assert_eq!(fs::read(&launcher)?, b"executable contents");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn installer_resolves_absolute_xdg_config_home() -> TestResult {
        let root = tempfile::tempdir()?;
        let database = root.path().join("usage/accounts.db");
        let home = root.path().join("home");
        let config = root.path().join("custom-config");
        let ids = ["a".repeat(32)];
        let executable = Path::new("/bin/sh");
        let custom =
            install_native_messaging_hosts(&database, executable, &home, Some(&config), &ids)?;
        assert!(
            custom
                .iter()
                .all(|manifest| manifest.is_file() && manifest.starts_with(&config))
        );
        assert!(!home.exists());
        let default = install_native_messaging_hosts(
            &database,
            executable,
            &home,
            Some(Path::new("relative")),
            &ids,
        )?;
        assert!(
            default
                .iter()
                .all(|manifest| manifest.is_file() && manifest.starts_with(home.join(".config")))
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installer_rejects_untrusted_darwin_acls_on_open_files() -> TestResult {
        let root = tempfile::tempdir()?;
        let usage = root.path().join("usage");
        DirBuilder::new().mode(0o700).create(&usage)?;
        let database = usage.join("accounts.db");
        let executable = root.path().join("jackin");
        fs::write(&executable, b"fixture")?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
        let home = root.path().join("home");
        let ids = ["a".repeat(32)];
        let chmod = |flags: &[&str], path: &Path| -> TestResult {
            assert!(
                std::process::Command::new("/bin/chmod")
                    .args(flags)
                    .arg(path)
                    .status()?
                    .success()
            );
            Ok(())
        };
        chmod(&["+a", "everyone allow write,writeattr"], &executable)?;
        assert!(
            matches!(install_native_messaging_hosts(&database, &executable, &home, None, &ids), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
        );
        assert!(!home.exists());
        assert_eq!(fs::read(&executable)?, b"fixture");
        chmod(&["-N"], &executable)?;

        chmod(&["+a", "everyone allow add_file,delete_child"], &usage)?;
        assert!(
            matches!(install_native_messaging_hosts(&database, &executable, &home, None, &ids), Err(error) if error.kind() == io::ErrorKind::PermissionDenied)
        );
        assert!(!usage.join("browser-bridge").exists());
        chmod(&["-N"], &usage)?;
        assert!(
            !install_native_messaging_hosts(&database, &executable, &home, None, &ids)?.is_empty()
        );
        Ok(())
    }

    #[test]
    fn socket_directory_uses_runtime_dir_or_unpredictable_leaf() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let runtime = root.path().join("runtime");
        DirBuilder::new().mode(0o700).create(&runtime)?;
        let db_id = "abcdefghijklmnopqrstuvwxyz012345";
        let resolved = runtime_socket_directory(Some(runtime.as_os_str()), db_id)
            .ok_or("expected private runtime directory to be accepted")?;
        assert!(resolved.starts_with(&runtime));
        ensure_socket_path_limit(&resolved)?;

        let unsafe_runtime = root.path().join("shared-runtime");
        DirBuilder::new().mode(0o755).create(&unsafe_runtime)?;
        assert!(runtime_socket_directory(Some(unsafe_runtime.as_os_str()), db_id).is_none());

        let first_db = root.path().join("usage-a/accounts.db");
        let second_db = root.path().join("usage-b/accounts.db");
        let first_paths = BridgePaths::new(&first_db)?;
        let second_paths = BridgePaths::new(&second_db)?;
        assert!(
            resolve_socket_leaf(
                &first_paths.database,
                &first_paths.launcher_directory,
                false
            )?
            .is_none()
        );
        let first_leaf =
            resolve_socket_leaf(&first_paths.database, &first_paths.launcher_directory, true)?
                .ok_or("expected random leaf on create")?;
        let second_leaf = resolve_socket_leaf(
            &second_paths.database,
            &second_paths.launcher_directory,
            true,
        )?
        .ok_or("expected random leaf for second db")?;
        assert_ne!(first_leaf, second_leaf);
        assert_eq!(
            resolve_socket_leaf(
                &first_paths.database,
                &first_paths.launcher_directory,
                false
            )?
            .as_deref(),
            Some(first_leaf.as_str())
        );

        let token_file = first_paths.launcher_directory.join(SOCKET_DIR_FILE);
        fs::set_permissions(&token_file, fs::Permissions::from_mode(0o644))?;
        assert!(matches!(
            resolve_socket_leaf(
                &first_paths.database,
                &first_paths.launcher_directory,
                false
            ),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied
        ));
        fs::set_permissions(&token_file, fs::Permissions::from_mode(0o600))?;
        fs::write(&token_file, b"../escape")?;
        assert!(matches!(
            resolve_socket_leaf(
                &first_paths.database,
                &first_paths.launcher_directory,
                false
            ),
            Err(error) if error.kind() == io::ErrorKind::InvalidData
        ));
        Ok(())
    }
}
