// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::stream::{FuturesUnordered, StreamExt};
use jackin_core::plain;
use rustix::fs::{self as unix_fs, AtFlags, FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::accounts::{AccountRegistry, ConnectedAccount, ConnectionError, UsageProvider};
use crate::browser_capture::{extract, is_valid_identity_segment};
use crate::onboarding::{LoginError, OwnedLogin};
use crate::{AcquisitionMode, SkipReason, snapshot};

pub const NATIVE_HOST_NAME: &str = "com.tailrocks.jackin";
pub const MAX_BRIDGE_FRAME_BYTES: usize = 4 * 1024 * 1024;

const PROTOCOL_VERSION: u32 = 1;
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(150);
const CLIENT_TIMEOUT: Duration = Duration::from_secs(13);
const HOST_TIMEOUT: Duration = Duration::from_secs(11);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CLIENTS: usize = 32;
const MAX_REFRESH_TARGETS: usize = 256;
const MAX_CAPTURE_TASKS: usize = 32;
const MAX_QUEUED_CAPTURES: usize = 2 * MAX_REFRESH_TARGETS;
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
    pub captured_at: Option<i64>,
    pub page: extract::PageSnapshot,
    #[serde(default)]
    pub responses: Vec<extract::CapturedResponse>,
    #[serde(default)]
    pub observed_orgs: Vec<String>,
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
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeUdsRequest {
    Refresh {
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

fn bridge_directory(database: &Path) -> io::Result<PathBuf> {
    Ok(usage_directory(database)?.join("browser-bridge"))
}

fn socket_entries(directory: &Path) -> io::Result<Vec<(PathBuf, fs::Metadata)>> {
    let entries = match verified_directory(&std::path::absolute(directory)?, false, true) {
        Ok(_) => fs::read_dir(directory)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut sockets = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "sock") {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() => sockets.push((path, meta)),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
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
    path: PathBuf,
    metadata: fs::Metadata,
    listener: UnixListener,
    lock: File,
}

impl BoundSocket {
    async fn bind(directory: &Path, name: &str) -> io::Result<Self> {
        let dir = verified_directory(&std::path::absolute(directory)?, true, true)?;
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
        loop {
            let attempt = || unix_fs::flock(&lock, FlockOperation::NonBlockingLockExclusive);
            match rustix::io::retry_on_intr(attempt) {
                Ok(()) => break,
                Err(Errno::WOULDBLOCK) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(error) => return Err(error.into()),
            }
        }
        for (path, meta) in socket_entries(directory)? {
            if let Some(Err(error)) = UnixStream::connect(&path).now_or_never()
                && matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                )
            {
                remove_socket(&path, &meta);
            }
        }
        let path = directory.join(name);
        let listener = UnixListener::bind(&path)?;
        let metadata = fs::symlink_metadata(&path)?;
        rustix::io::retry_on_intr(|| unix_fs::flock(&lock, FlockOperation::Unlock))?;
        Ok(Self {
            path,
            metadata,
            listener,
            lock,
        })
    }
}

impl Drop for BoundSocket {
    fn drop(&mut self) {
        if rustix::io::retry_on_intr(|| unix_fs::flock(&self.lock, FlockOperation::LockExclusive))
            .is_ok()
        {
            remove_socket(&self.path, &self.metadata);
        }
    }
}

fn remove_socket(path: &Path, metadata: &fs::Metadata) {
    if fs::symlink_metadata(path).is_ok_and(|current| {
        current.file_type().is_socket()
            && current.dev() == metadata.dev()
            && current.ino() == metadata.ino()
    }) {
        drop(fs::remove_file(path));
    }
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
                .as_deref()
                .is_none_or(|identity| match self.provider {
                    UsageProvider::GoogleCloudBilling => identity
                        .strip_prefix("billingAccounts/")
                        .unwrap_or(identity)
                        .eq_ignore_ascii_case(&target.identity),
                    _ => identity == target.identity,
                })
    }

    fn extract(&self, identity: &str, now: i64) -> extract::ExtractOutcome {
        match self.provider {
            UsageProvider::OpenAiPlatform => {
                let evidence =
                    extract::parse_openai_api_org_evidence(&self.responses, &self.observed_orgs);
                if evidence.active_orgs.as_slice() != [identity] {
                    return extract::ExtractOutcome::Pending;
                }
                extract::extract_openai_platform(
                    identity,
                    &self.page,
                    &self.responses,
                    &self.observed_orgs,
                    now,
                )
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
        mut capture: CapturedPage,
        requested: Option<&BTreeSet<Uuid>>,
        cancel: &CancellationToken,
    ) -> Result<BTreeSet<Uuid>, LoginError> {
        let now = self.now().0;
        let captured_at = capture.captured_at.unwrap_or(now);
        if !supports_browser_bridge(capture.provider)
            || captured_at <= 0
            || captured_at > now.saturating_add(snapshot::MAX_FUTURE_SKEW_SECS)
        {
            return Ok(BTreeSet::new());
        }
        capture.page.title.clear();
        capture.page.text.clear();
        let mut saved = BTreeSet::new();
        for target in self.with_registry(|db| targets(&db)).await? {
            if cancel.is_cancelled() {
                break;
            }
            let id = target.account_id;
            if requested.is_some_and(|ids| !ids.contains(&id)) || !capture.matches_target(&target) {
                continue;
            }
            let extract::ExtractOutcome::Ready(bytes) = capture.extract(&target.identity, now)
            else {
                continue;
            };
            let Ok(mut payload) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            payload["captured_at"] = json!(captured_at);
            let grants_verified = payload["grants_verified"].as_bool().unwrap_or(false);
            let offer_inconclusive = payload["offer_probe"].as_str() != Some("confirmed");
            let payload = serde_json::to_vec(&payload).map_err(|_| LoginError::Encoding)?;
            let Ok(Ok(lease)) =
                tokio::time::timeout(CAPTURE_TIMEOUT, self.account_lease(id, cancel)).await
            else {
                continue;
            };
            let write_cancel = cancel.clone();
            let persisted = self
                .with_registry(move |db| {
                    let _lease = lease;
                    let Some((account, fetched, existing)) = db
                        .snapshots()?
                        .into_iter()
                        .find(|(account, _, _)| account.id == id)
                    else {
                        return Ok(false);
                    };
                    if !bridge_account(&account)
                        || account.provider != target.provider
                        || db.identities()?.get(&id) != Some(&target.identity)
                    {
                        return Ok(false);
                    }
                    if fetched.is_some_and(|at| captured_at < at) {
                        return Ok(false);
                    }
                    let Ok((at, incoming)) = snapshot::build_snapshot(
                        target.provider,
                        &target.identity,
                        &payload,
                        now,
                        fetched,
                        None,
                    ) else {
                        return Ok(false);
                    };
                    let mut merged = snapshot::merge_browser_snapshot(
                        existing.as_ref(),
                        &incoming,
                        now,
                        grants_verified,
                        offer_inconclusive,
                    );
                    redact_offer(&mut merged);
                    let version = db.version(id)?;
                    if write_cancel.is_cancelled() {
                        return Ok(false);
                    }
                    db.put_snapshot(id, version, at, &merged)?;
                    Ok(true)
                })
                .await?;
            if persisted {
                saved.insert(id);
            }
        }
        Ok(saved)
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
        if offer.get("unit").and_then(Value::as_str) != Some("tokens") {
            offer.remove("unit");
        }
    }
}

struct PendingRefresh {
    accounts: BTreeSet<Uuid>,
    saved: BTreeSet<Uuid>,
    in_flight: usize,
    results: Option<Vec<BridgeTargetResult>>,
    cancel: CancellationToken,
    reply: oneshot::Sender<Vec<BridgeTargetResult>>,
}

impl PendingRefresh {
    fn results(&mut self) -> Vec<BridgeTargetResult> {
        let mut reported: BTreeMap<_, _> = self
            .results
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(|result| (result.account_id, result.status))
            .collect();
        self.accounts
            .iter()
            .map(|&account_id| {
                let status = if self.saved.contains(&account_id) {
                    BridgeTargetStatus::Captured
                } else {
                    match reported.remove(&account_id) {
                        Some(BridgeTargetStatus::NotSignedIn) => BridgeTargetStatus::NotSignedIn,
                        Some(BridgeTargetStatus::IdentityMismatch) => {
                            BridgeTargetStatus::IdentityMismatch
                        }
                        _ => BridgeTargetStatus::Error,
                    }
                };
                BridgeTargetResult { account_id, status }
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
    let directory = bridge_directory(owned.database()).map_err(bridge_error)?;
    let socket = BoundSocket::bind(&directory, socket_name)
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
    let (send, receive) = mpsc::channel(MAX_CLIENTS);
    tokio::select! {
        result = read_extension(owned, input, &pending, cancel) => result,
        result = accept_clients(owned, &socket.listener, &send, &pending) => result.map_err(bridge_error),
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
    while let Some((message, frame_bytes)) =
        read_sized_message(input).await.map_err(bridge_error)?
    {
        while captures.try_join_next().is_some() {}
        match message {
            BridgeFromExtension::Capture {
                request_id,
                capture,
            } => {
                let limit = if request_id.is_some() {
                    MAX_QUEUED_CAPTURES
                } else {
                    MAX_CAPTURE_TASKS / 4
                };
                if captures.len() >= limit {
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
                    let slot = tokio::select! {
                        biased;
                        () = cancel.cancelled() => None,
                        slot = slots.acquire() => slot.ok(),
                    };
                    let saved = if let Some(_slot) = slot {
                        owned
                            .ingest_bridge_capture(capture, requested.as_ref(), &cancel)
                            .await
                            .unwrap_or_default()
                    } else {
                        BTreeSet::new()
                    };
                    drop(reserved);
                    let Some(id) = request_id else { return };
                    let mut entries = pending.lock().await;
                    let Some(entry) = entries.get_mut(&id) else {
                        return;
                    };
                    entry.in_flight -= 1;
                    entry.saved.extend(saved);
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
    listener: &UnixListener,
    outbound: &mpsc::Sender<BridgeToExtension>,
    pending: &Pending,
) -> io::Result<()> {
    let mut clients = FuturesUnordered::new();
    loop {
        tokio::select! {
            stream = listener.accept(), if clients.len() < MAX_CLIENTS => {
                let (stream, _) = stream?;
                if stream.peer_cred().is_ok_and(|peer| peer.uid() == rustix::process::geteuid().as_raw()) {
                    clients.push(serve_client(owned, stream, outbound, pending));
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
    mut stream: UnixStream,
    outbound: &mpsc::Sender<BridgeToExtension>,
    pending: &Pending,
) -> io::Result<()> {
    let deadline = tokio::time::Instant::now() + HOST_TIMEOUT;
    let transport_deadline = deadline + Duration::from_secs(1);
    let Some(BridgeUdsRequest::Refresh {
        request_id,
        targets: requested,
    }) = tokio::time::timeout_at(deadline, read_message(&mut stream)).await??
    else {
        return Ok(());
    };
    let requested: BTreeMap<_, _> = requested
        .into_iter()
        .map(|target| (target.account_id, target))
        .collect();
    let targets: Vec<_> = tokio::time::timeout_at(deadline, owned.with_registry(|db| targets(&db)))
        .await?
        .map_err(|_| io::Error::other("could not read browser bridge accounts"))?
        .into_iter()
        .filter(|target| requested.get(&target.account_id) == Some(target))
        .collect();
    let mut batches = FuturesUnordered::new();
    for batch in targets.chunks(MAX_REFRESH_TARGETS) {
        batches.push(refresh_extension_batch(
            batch.to_vec(),
            outbound,
            pending,
            deadline,
            transport_deadline,
        ));
    }
    let mut results = Vec::new();
    let mut failure = None;
    while let Some(batch) = batches.next().await {
        match batch {
            Ok(batch) => results.extend(batch),
            Err(error) => failure = Some(error),
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    let response = BridgeUdsResponse::RefreshDone {
        request_id,
        results,
    };
    tokio::time::timeout_at(transport_deadline, write_message(&mut stream, &response)).await?
}

async fn refresh_extension_batch(
    targets: Vec<BridgeTarget>,
    outbound: &mpsc::Sender<BridgeToExtension>,
    pending: &Pending,
    deadline: tokio::time::Instant,
    transport_deadline: tokio::time::Instant,
) -> io::Result<Vec<BridgeTargetResult>> {
    let extension_id = Uuid::new_v4().to_string();
    let (reply, mut receive) = oneshot::channel();
    pending.lock().await.insert(
        extension_id.clone(),
        PendingRefresh {
            accounts: targets.iter().map(|target| target.account_id).collect(),
            saved: BTreeSet::new(),
            in_flight: 0,
            results: None,
            cancel: CancellationToken::new(),
            reply,
        },
    );
    let results = tokio::time::timeout_at(deadline, async {
        outbound
            .send(BridgeToExtension::Refresh {
                request_id: extension_id.clone(),
                targets,
            })
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::BrokenPipe, "browser extension disconnected")
            })?;
        (&mut receive).await.map_err(io::Error::other)
    })
    .await;
    if let Ok(results) = results {
        if results.is_err() {
            pending.lock().await.remove(&extension_id);
        }
        return results;
    }
    {
        let mut entries = pending.lock().await;
        if let Some(entry) = entries.get_mut(&extension_id) {
            entry.cancel.cancel();
            entry.results.get_or_insert_with(Vec::new);
            finish_refresh(&mut entries, &extension_id);
        }
    }
    let settled = tokio::time::timeout_at(transport_deadline, receive).await;
    pending.lock().await.remove(&extension_id);
    settled?.map_err(io::Error::other)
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
        let sockets = match bridge_directory(self.database()).and_then(|dir| socket_entries(&dir)) {
            Ok(sockets) => sockets,
            Err(error) => {
                return bridge_outcomes(&accounts, || Err(LoginError::Capture(plain(&error))));
            }
        };
        let probes = sockets
            .into_iter()
            .map(|(path, _)| async move { connect_socket(&path).await })
            .collect::<FuturesUnordered<_>>();
        let streams: Vec<_> = tokio::select! {
            biased;
            () = cancel.cancelled() => return bridge_outcomes(&accounts, || Err(LoginError::Cancelled)),
            streams = probes.filter_map(|result| async move { result.ok() }).collect() => streams,
        };
        if streams.is_empty() {
            return outcomes;
        }
        let mut targets = match self.with_registry(|db| targets(&db)).await {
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
            requests.spawn(request_refresh(stream, targets.clone()));
        }
        while let Some(response) = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            response = requests.join_next() => response,
        } {
            let Ok(Ok(results)) = response else { continue };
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
                        *current = Err(LoginError::Capture(
                            "browser extension could not refresh the billing snapshot".to_owned(),
                        ));
                    }
                    _ => {}
                }
            }
        }
        for id in requested {
            if let Some(current @ Ok(Some(SkipReason::BrowserNotConnected))) = outcomes.get_mut(&id)
            {
                *current = if cancel.is_cancelled() {
                    Err(LoginError::Cancelled)
                } else {
                    Err(LoginError::Capture(
                        "browser extension did not return a refresh result".to_owned(),
                    ))
                };
            }
        }
        outcomes
    }
}

async fn request_refresh(
    mut stream: UnixStream,
    targets: Vec<BridgeTarget>,
) -> io::Result<Vec<BridgeTargetResult>> {
    let request_id = Uuid::new_v4().to_string();
    tokio::time::timeout(CLIENT_TIMEOUT, async {
        let request = BridgeUdsRequest::Refresh {
            request_id: request_id.clone(),
            targets,
        };
        write_message(&mut stream, &request).await?;
        match read_message(&mut stream).await? {
            Some(BridgeUdsResponse::RefreshDone {
                request_id: response_id,
                results,
            }) if response_id == request_id => Ok(results),
            _ => Ok(Vec::new()),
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
    if (owner != 0 && owner != user)
        || (mode & 0o022 != 0 && !(owner == 0 && mode & 0o1777 == 0o1777))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "native messaging directory has unsafe ownership or permissions",
        ));
    }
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

fn verify_executable(executable: &Path) -> io::Result<()> {
    let parent = verified_directory(usage_directory(executable)?, false, false)?;
    let name = executable
        .file_name()
        .ok_or_else(|| invalid_data("native messaging executable must have a file name"))?;
    let metadata = unix_fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(metadata.st_mode) != FileType::RegularFile
        || metadata.st_uid != rustix::process::geteuid().as_raw()
        || metadata.st_mode & 0o022 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "native messaging executable must be a regular file owned by the current user without group or other write access",
        ));
    }
    Ok(())
}

fn write_install_file(directory: &File, name: &OsStr, mode: u32, bytes: &[u8]) -> io::Result<()> {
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

pub fn install_native_messaging_hosts(
    database: &Path,
    executable: &Path,
    home: &Path,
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
    let executable = std::path::absolute(executable)?;
    verify_executable(&executable)?;
    let usage = usage_directory(&database)?;
    let wrapper_name = OsStr::new("browser-bridge-host");
    let wrapper = usage.join(wrapper_name);
    let script = format!(
        "#!/bin/sh\nexec {} usage browser-bridge --database {} \"$@\"\n",
        shell_quote(&executable)?,
        shell_quote(&database)?,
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
    let chromium_base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.join(".config")
    };
    let name = format!("{NATIVE_HOST_NAME}.json");
    let usage = verified_directory(usage, true, true)?;
    let directories = CHROMIUM_DIRECTORIES
        .iter()
        .map(|directory| {
            let path = chromium_base.join(directory).join("NativeMessagingHosts");
            let dir = verified_directory(&path, true, false)?;
            Ok((path, dir))
        })
        .collect::<io::Result<Vec<_>>>()?;
    write_install_file(&usage, wrapper_name, 0o755, script.as_bytes())?;
    let mut installed = Vec::new();
    for (path, dir) in directories {
        write_install_file(&dir, OsStr::new(&name), 0o600, &chromium)?;
        installed.push(path.join(&name));
    }
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs::DirBuilder;
    use std::os::unix::fs::{DirBuilderExt, symlink};
    use std::sync::Arc;

    use jackin_testkit::FakeClock;
    use tokio::io::DuplexStream;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::ProviderEndpoints;
    use crate::accounts::system_vault;
    use crate::onboarding::RefreshTrigger;

    type TestResult<T = ()> = Result<T, Box<dyn Error>>;
    type HostTask = JoinHandle<Result<(), LoginError>>;

    fn service(path: &Path) -> OwnedLogin {
        OwnedLogin::new(
            path.join("usage/accounts.db"),
            ProviderEndpoints::real(),
            Arc::new(FakeClock::new()),
            system_vault(),
        )
    }

    fn start_host(
        owned: &OwnedLogin,
        name: &str,
        cancel: CancellationToken,
    ) -> (DuplexStream, HostTask) {
        let (native, browser) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(native);
        let owned = owned.clone();
        let name = name.to_owned();
        let task =
            tokio::spawn(async move { run_host(&owned, reader, writer, &name, &cancel).await });
        (browser, task)
    }

    async fn receive(browser: &mut DuplexStream) -> TestResult<Value> {
        let timeout = Duration::from_secs(5);
        Ok(tokio::time::timeout(timeout, read_message(browser))
            .await??
            .ok_or("unexpected native messaging EOF")?)
    }

    async fn hello(browser: &mut DuplexStream, version: u32) -> TestResult {
        write_message(
            browser,
            &json!({
                "type": "hello",
                "protocol_version": version,
                "extension_version": "0.1.0",
                "browser": "chromium",
            }),
        )
        .await?;
        Ok(())
    }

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
    async fn host_owns_private_socket_and_removes_only_stale_sockets() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let directory = root.path().join("usage/browser-bridge");
        let (mut browser, task) = start_host(&owned, "first.sock", CancellationToken::new());
        hello(&mut browser, 1).await?;
        assert_eq!(receive(&mut browser).await?["type"], "hello_ack");
        assert_eq!(fs::metadata(&directory)?.mode() & 0o777, 0o700);

        let stale = directory.join("stale.sock");
        drop(UnixListener::bind(&stale)?);
        fs::write(directory.join("ordinary.sock"), b"ordinary")?;
        symlink("first.sock", directory.join("link.sock"))?;
        let cancel = CancellationToken::new();
        let (mut second, second_task) = start_host(&owned, "second.sock", cancel.clone());
        hello(&mut second, 1).await?;
        assert_eq!(receive(&mut second).await?["type"], "hello_ack");
        assert!(!stale.exists());
        assert!(directory.join("first.sock").exists());
        assert_eq!(fs::read(directory.join("ordinary.sock"))?, b"ordinary");
        assert!(fs::symlink_metadata(directory.join("link.sock"))?.is_symlink());
        cancel.cancel();
        second_task.await??;
        assert!(!directory.join("second.sock").exists());

        browser.shutdown().await?;
        task.await??;
        assert!(!directory.join("first.sock").exists());
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_hosts_wait_for_the_socket_directory_lock() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let directory = root.path().join("usage/browser-bridge");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)?;
        let lock = File::create_new(directory.join("host.lock"))?;
        lock.set_permissions(fs::Permissions::from_mode(0o600))?;
        unix_fs::flock(&lock, FlockOperation::LockExclusive)?;
        let first_cancel = CancellationToken::new();
        let second_cancel = CancellationToken::new();
        let (mut first, first_task) = start_host(&owned, "first.sock", first_cancel.clone());
        let (mut second, second_task) = start_host(&owned, "second.sock", second_cancel.clone());
        hello(&mut first, 1).await?;
        hello(&mut second, 1).await?;
        let any_ack = async {
            tokio::select! {
                response = receive(&mut first) => response,
                response = receive(&mut second) => response,
            }
        };
        if tokio::time::timeout(Duration::from_millis(250), any_ack)
            .await
            .is_ok()
        {
            return Err("host acknowledged before the socket directory lock was released".into());
        }
        assert!(!directory.join("first.sock").exists());
        assert!(!directory.join("second.sock").exists());
        unix_fs::flock(&lock, FlockOperation::Unlock)?;
        assert_eq!(receive(&mut first).await?["type"], "hello_ack");
        assert_eq!(receive(&mut second).await?["type"], "hello_ack");
        UnixStream::connect(directory.join("first.sock")).await?;
        UnixStream::connect(directory.join("second.sock")).await?;
        first_cancel.cancel();
        first_task.await??;
        assert!(!directory.join("first.sock").exists());
        UnixStream::connect(directory.join("second.sock")).await?;
        second_cancel.cancel();
        second_task.await??;
        assert!(!directory.join("second.sock").exists());
        Ok(())
    }

    #[tokio::test]
    async fn host_rejects_unsafe_directories_and_incompatible_protocol() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let directory = root.path().join("usage/browser-bridge");
        let (mut browser, task) = start_host(&owned, "bridge.sock", CancellationToken::new());
        hello(&mut browser, 2).await?;
        assert!(
            matches!(task.await?, Err(error) if error.to_string().contains("protocol version"))
        );
        assert!(!directory.exists());

        let usage_parent = directory.parent().ok_or("missing usage parent")?;
        DirBuilder::new().mode(0o700).create(usage_parent)?;
        fs::set_permissions(usage_parent, fs::Permissions::from_mode(0o700))?;
        fs::create_dir(&directory)?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))?;
        let (mut browser, task) = start_host(&owned, "bridge.sock", CancellationToken::new());
        hello(&mut browser, 1).await?;
        assert!(
            matches!(task.await?, Err(error) if error.to_string().contains("no group or other access"))
        );
        assert!(!directory.join("bridge.sock").exists());

        fs::remove_dir(&directory)?;
        let linked = root.path().join("linked");
        DirBuilder::new().mode(0o700).create(&linked)?;
        symlink(&linked, &directory)?;
        let (mut browser, task) = start_host(&owned, "bridge.sock", CancellationToken::new());
        hello(&mut browser, 1).await?;
        assert!(
            matches!(task.await?, Err(error) if error.to_string().contains("no group or other access"))
        );
        assert!(!linked.join("bridge.sock").exists());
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
        let parent = database.parent().ok_or("missing test database parent")?;
        let wrapper = parent.join("browser-bridge-host");
        let id_a = "a".repeat(32);
        let id_b = "p".repeat(32);
        for invalid in [
            vec![],
            vec!["*".to_owned()],
            vec!["A".repeat(32)],
            vec!["a".repeat(31)],
        ] {
            assert!(matches!(
                install_native_messaging_hosts(&database, &executable, &home, &invalid),
                Err(error) if error.kind() == io::ErrorKind::InvalidInput
            ));
        }
        assert!(!wrapper.exists());
        assert!(!home.exists());

        let manifests = install_native_messaging_hosts(
            &database,
            &executable,
            &home,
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

        assert_eq!(fs::metadata(&wrapper)?.mode() & 0o777, 0o755);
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
                database.to_str().ok_or("invalid test database path")?,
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
                std::slice::from_ref(&id)
            ),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied
        ));
        assert!(!unsafe_home.exists());
        let linked_home = root.path().join("linked-home");
        symlink(&unsafe_parent, &linked_home)?;
        assert!(matches!(
            install_native_messaging_hosts(&database, &executable, &linked_home, &[id]),
            Err(error) if matches!(error.raw_os_error(), Some(code)
                if code == Errno::NOTDIR.raw_os_error() || code == Errno::LOOP.raw_os_error())
        ));
        assert_eq!(fs::read_dir(&unsafe_parent)?.count(), 0);
        Ok(())
    }

    async fn add_accounts(
        owned: &OwnedLogin,
        accounts: &'static [(UsageProvider, &str)],
    ) -> TestResult<Vec<Uuid>> {
        Ok(owned
            .with_registry(move |mut db| {
                accounts
                    .iter()
                    .map(|(provider, identity)| {
                        db.add_browser_snapshot_account(*provider, identity, identity)
                    })
                    .collect()
            })
            .await?)
    }

    fn openai_capture(
        request_id: Option<&str>,
        identity: Option<&str>,
        evidence_org: &str,
        at: i64,
        balance: u32,
    ) -> Value {
        json!({
            "type": "capture",
            "request_id": request_id,
            "provider": "openai-platform",
            "identity": identity,
            "captured_at": at,
            "page": {
                "url": "https://platform.openai.com/settings/organization/billing/overview",
                "title": "Billing",
                "text": "Billing account observer@example.invalid",
            },
            "responses": [
                {
                    "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                    "status": 200,
                    "request_org_header": evidence_org,
                    "body": json!({"total_available": balance, "grants": [], "headers": {"cookie": "fixture-cookie"}}).to_string(),
                },
                {
                    "url": "https://api.openai.com/v1/dashboard/data_sharing/status",
                    "status": 200,
                    "request_org_header": evidence_org,
                    "body": json!({"state": "eligible", "detail": "Bearer fixture-bearer observer@example.invalid", "unit": "observer@example.invalid", "value": 100}).to_string(),
                },
            ],
            "observed_orgs": [evidence_org],
        })
    }

    fn gcp_capture(identity: Option<&str>, at: i64) -> Value {
        json!({
            "type": "capture",
            "provider": "google-cloud-billing",
            "identity": identity,
            "captured_at": at,
            "page": {
                "url": "https://console.cloud.google.com/billing/012345-abcdef-678901/credits",
                "title": "Billing",
                "text": "Credits",
            },
            "responses": [{
                "url": "https://console.cloud.google.com/m/billing/012345-abcdef-678901/credits",
                "status": 200,
                "body": json!({"currencyCode": "USD", "units": "123", "nanos": 500_000_000}).to_string(),
            }],
        })
    }

    #[tokio::test]
    async fn passive_capture_verifies_identity_and_keeps_only_snapshot_data() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let ids = add_accounts(
            &owned,
            &[
                (UsageProvider::OpenAiPlatform, "org-alpha"),
                (UsageProvider::OpenAiPlatform, "org-beta"),
                (UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901"),
            ],
        )
        .await?;
        let now = owned.now().0;
        let (mut browser, task) = start_host(&owned, "bridge.sock", CancellationToken::new());
        hello(&mut browser, 1).await?;
        let ack = receive(&mut browser).await?;
        assert_eq!(ack["type"], "hello_ack");
        assert_eq!(ack["protocol_version"], 1);
        assert!(ack.get("targets").is_none());

        let passive = openai_capture(None, None, "org-alpha", now, 10);
        write_message(&mut browser, &passive).await?;
        let mismatched = openai_capture(None, Some("org-beta"), "org-alpha", now + 1, 99);
        write_message(&mut browser, &mismatched).await?;
        let mut mixed_org = openai_capture(None, None, "org-beta", now + 1, 99);
        let mut other_org = mixed_org["responses"][0].clone();
        other_org["request_org_header"] = json!("org-alpha");
        mixed_org["responses"]
            .as_array_mut()
            .ok_or("missing responses")?
            .push(other_org);
        write_message(&mut browser, &mixed_org).await?;
        let mut dom_only = openai_capture(None, None, "org-beta", now + 1, 99);
        dom_only["responses"] = json!([]);
        dom_only["page"]["text"] = json!("Credit balance\n$99.00\norg-beta");
        write_message(&mut browser, &dom_only).await?;
        let stale = openai_capture(None, None, "org-alpha", now - 1, 50);
        write_message(&mut browser, &stale).await?;
        write_message(
            &mut browser,
            &gcp_capture(Some("billingAccounts/012345-abcdef-678901"), now),
        )
        .await?;
        browser.shutdown().await?;
        task.await??;

        let snapshots = owned.with_registry(|db| db.snapshots()).await?;
        assert_eq!(snapshots[0].0.id, ids[0]);
        assert_eq!(snapshots[0].1, Some(now));
        let first = snapshots[0].2.as_ref().ok_or("missing OpenAI snapshot")?;
        assert_eq!(first["resources"]["platformCredits"]["available"], 1000.0);
        let offer = &first["resources"]["dataSharing"];
        assert_eq!(offer["state"], "eligible");
        assert_eq!(offer["value"], 100.0);
        let stored = first.to_string();
        for sensitive in [
            "observer@example.invalid",
            "fixture-cookie",
            "fixture-bearer",
        ] {
            assert!(!stored.contains(sensitive));
        }
        assert_eq!(snapshots[1].0.id, ids[1]);
        assert!(snapshots[1].1.is_none() && snapshots[1].2.is_none());
        assert_eq!(snapshots[2].0.id, ids[2]);
        let cloud = snapshots[2]
            .2
            .as_ref()
            .ok_or("missing Google Cloud snapshot")?;
        assert_eq!(cloud["identity"], "012345-ABCDEF-678901");
        assert_eq!(cloud["resources"]["cloudCredits"]["available"], 12350.0);
        assert!(cloud["resources"].get("dataSharing").is_none());
        for id in ids {
            assert!(
                owned
                    .with_registry(move |db| db.failure(id))
                    .await?
                    .is_none()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn active_refresh_waits_for_storage_and_aggregates_multiple_bridges() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let ids = add_accounts(
            &owned,
            &[
                (UsageProvider::OpenAiPlatform, "org-alpha"),
                (UsageProvider::OpenAiPlatform, "org-beta"),
                (UsageProvider::OpenAiPlatform, "org-gamma"),
            ],
        )
        .await?;
        let accounts = owned.with_registry(|db| db.list()).await?;
        let cancel = CancellationToken::new();
        let disconnected = owned.refresh_via_bridge(&accounts, &cancel).await;
        for id in &ids {
            assert!(matches!(
                disconnected.get(id),
                Some(Ok(Some(SkipReason::BrowserNotConnected)))
            ));
        }

        let (mut chrome, chrome_task) = start_host(&owned, "chrome.sock", cancel.clone());
        hello(&mut chrome, 1).await?;
        assert_eq!(receive(&mut chrome).await?["type"], "hello_ack");
        let (mut second_profile, second_task) = start_host(&owned, "second.sock", cancel.clone());
        hello(&mut second_profile, 1).await?;
        assert_eq!(receive(&mut second_profile).await?["type"], "hello_ack");

        let refresh = owned.refresh_browser_accounts(&accounts, RefreshTrigger::Manual, &cancel);
        let extension = async {
            let first = receive(&mut chrome).await?;
            let second = receive(&mut second_profile).await?;
            assert_eq!(first["type"], "refresh");
            assert_eq!(second["type"], "refresh");
            assert_eq!(first["targets"], second["targets"]);
            let first_id = first["request_id"]
                .as_str()
                .ok_or("missing Chrome request ID")?;
            let second_id = second["request_id"]
                .as_str()
                .ok_or("missing second profile request ID")?;
            assert_ne!(Uuid::parse_str(first_id)?, Uuid::parse_str(second_id)?);

            write_message(
                &mut second_profile,
                &json!({
                    "type": "refresh_done",
                    "request_id": second_id,
                    "results": [
                        {"account_id": ids[0], "status": "error"},
                        {"account_id": ids[1], "status": "not_signed_in"},
                        {"account_id": ids[2], "status": "not_signed_in"},
                        {"account_id": Uuid::new_v4(), "status": "captured"},
                    ],
                }),
            )
            .await?;
            let at = owned.now().0;
            write_message(
                &mut chrome,
                &openai_capture(Some(first_id), Some("org-alpha"), "org-alpha", at, 30),
            )
            .await?;
            write_message(
                &mut chrome,
                &json!({
                    "type": "refresh_done",
                    "request_id": first_id,
                    "results": [
                        {"account_id": ids[0], "status": "captured"},
                        {"account_id": ids[1], "status": "not_signed_in"},
                        {"account_id": ids[2], "status": "error"},
                    ],
                }),
            )
            .await?;
            Ok::<_, Box<dyn Error>>(())
        };
        let (outcomes, extension_result) = tokio::join!(refresh, extension);
        extension_result?;
        assert_eq!(outcomes.len(), 3);
        assert!(matches!(outcomes.get(&ids[0]), Some(Ok(None))));
        assert!(matches!(
            outcomes.get(&ids[1]),
            Some(Ok(Some(SkipReason::BrowserSignInRequired)))
        ));
        assert!(matches!(
            outcomes.get(&ids[2]),
            Some(Err(LoginError::Capture(_)))
        ));
        let snapshots = owned.with_registry(|db| db.snapshots()).await?;
        let saved = snapshots[0]
            .2
            .as_ref()
            .ok_or("snapshot not available after refresh")?;
        assert_eq!(saved["resources"]["platformCredits"]["available"], 3000.0);
        assert!(snapshots[1].2.is_none() && snapshots[2].2.is_none());
        cancel.cancel();
        chrome_task.await??;
        second_task.await??;
        Ok(())
    }

    #[tokio::test]
    async fn active_refresh_rejects_a_capture_older_than_the_stored_snapshot() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let ids = add_accounts(&owned, &[(UsageProvider::OpenAiPlatform, "org-alpha")]).await?;
        let accounts = owned.with_registry(|db| db.list()).await?;
        let now = owned.now().0;
        let (mut browser, task) = start_host(&owned, "seed.sock", CancellationToken::new());
        hello(&mut browser, 1).await?;
        assert_eq!(receive(&mut browser).await?["type"], "hello_ack");
        write_message(
            &mut browser,
            &openai_capture(None, None, "org-alpha", now, 20),
        )
        .await?;
        browser.shutdown().await?;
        task.await??;

        let cancel = CancellationToken::new();
        let (mut browser, task) = start_host(&owned, "bridge.sock", cancel.clone());
        hello(&mut browser, 1).await?;
        assert_eq!(receive(&mut browser).await?["type"], "hello_ack");
        for (at, credits) in [(now - 1, 50), (now + 1, 30)] {
            let refresh = owned.refresh_via_bridge(&accounts, &cancel);
            let extension = async {
                let request = receive(&mut browser).await?;
                let id = request["request_id"].as_str().ok_or("missing refresh ID")?;
                write_message(
                    &mut browser,
                    &openai_capture(Some(id), Some("org-alpha"), "org-alpha", at, credits),
                )
                .await?;
                write_message(
                    &mut browser,
                    &json!({
                        "type": "refresh_done",
                        "request_id": id,
                        "results": [{"account_id": ids[0], "status": "captured"}],
                    }),
                )
                .await?;
                Ok::<_, Box<dyn Error>>(())
            };
            let (outcomes, extension) = tokio::join!(refresh, extension);
            extension?;
            let snapshots = owned.with_registry(|db| db.snapshots()).await?;
            let stored = snapshots[0].2.as_ref().ok_or("missing snapshot")?;
            if at < now {
                assert!(matches!(
                    outcomes.get(&ids[0]),
                    Some(Err(LoginError::Capture(_)))
                ));
                assert_eq!(snapshots[0].1, Some(now));
                assert_eq!(stored["resources"]["platformCredits"]["available"], 2000.0);
            } else {
                assert!(matches!(outcomes.get(&ids[0]), Some(Ok(None))));
                assert_eq!(snapshots[0].1, Some(at));
                assert_eq!(stored["resources"]["platformCredits"]["available"], 3000.0);
            }
        }
        cancel.cancel();
        task.await??;
        Ok(())
    }

    fn signed_out_targets(targets: &[Value]) -> Vec<Value> {
        targets
            .iter()
            .map(|target| json!({"account_id": target["account_id"], "status": "not_signed_in"}))
            .collect()
    }

    #[tokio::test]
    async fn active_refresh_batches_more_than_256_targets_after_a_version_only_hello() -> TestResult
    {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let ids = owned
            .with_registry(|mut db| {
                (0..257)
                    .map(|index| {
                        let identity = format!("org-account{index}");
                        db.add_browser_snapshot_account(
                            UsageProvider::OpenAiPlatform,
                            &identity,
                            &identity,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;
        let accounts = owned.with_registry(|db| db.list()).await?;
        let cancel = CancellationToken::new();
        let (mut browser, task) = start_host(&owned, "bridge.sock", cancel.clone());
        hello(&mut browser, 1).await?;
        assert_eq!(
            receive(&mut browser).await?,
            json!({"type": "hello_ack", "protocol_version": 1})
        );

        let refresh = owned.refresh_via_bridge(&accounts, &cancel);
        let extension = async {
            let first = receive(&mut browser).await?;
            let second = receive(&mut browser).await?;
            assert_ne!(first["request_id"], second["request_id"]);
            let mut sizes = Vec::new();
            for request in [first, second] {
                let targets = request["targets"]
                    .as_array()
                    .ok_or("missing refresh targets")?;
                sizes.push(targets.len());
                let results = signed_out_targets(targets);
                write_message(
                    &mut browser,
                    &json!({
                        "type": "refresh_done",
                        "request_id": request["request_id"],
                        "results": results,
                    }),
                )
                .await?;
            }
            sizes.sort_unstable();
            assert_eq!(sizes, [1, 256]);
            Ok::<_, Box<dyn Error>>(())
        };
        let (outcomes, extension) = tokio::join!(refresh, extension);
        extension?;
        assert_eq!(outcomes.len(), ids.len());
        for id in ids {
            assert!(matches!(
                outcomes.get(&id),
                Some(Ok(Some(SkipReason::BrowserSignInRequired)))
            ));
        }
        cancel.cancel();
        task.await??;
        Ok(())
    }

    #[tokio::test]
    async fn active_capture_saves_unlocked_accounts_while_waiting_for_a_held_lease() -> TestResult {
        let root = tempfile::tempdir_in("/tmp")?;
        let owned = service(root.path());
        let ids = add_accounts(
            &owned,
            &[
                (UsageProvider::OpenAiPlatform, "org-alpha"),
                (UsageProvider::OpenAiPlatform, "org-beta"),
            ],
        )
        .await?;
        let accounts = owned.with_registry(|db| db.list()).await?;
        let cancel = CancellationToken::new();
        let lease = owned.account_lease(ids[0], &cancel).await?;
        let (mut browser, task) = start_host(&owned, "bridge.sock", cancel.clone());
        hello(&mut browser, 1).await?;
        assert_eq!(receive(&mut browser).await?["type"], "hello_ack");

        let refresh = owned.refresh_via_bridge(&accounts, &cancel);
        tokio::pin!(refresh);
        let request = tokio::select! {
            response = receive(&mut browser) => response?,
            _ = &mut refresh => return Err("refresh finished before sending a request".into()),
        };
        let id = request["request_id"].as_str().ok_or("missing refresh ID")?;
        for identity in ["org-alpha", "org-beta"] {
            let capture = openai_capture(Some(id), Some(identity), identity, owned.now().0, 20);
            write_message(&mut browser, &capture).await?;
        }
        write_message(
            &mut browser,
            &json!({
                "type": "refresh_done",
                "request_id": id,
                "results": [
                    {"account_id": ids[0], "status": "captured"},
                    {"account_id": ids[1], "status": "captured"},
                ],
            }),
        )
        .await?;
        let beta_saved = async {
            let mut snapshots = owned.with_registry(|db| db.snapshots()).await?;
            while snapshots[1].2.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
                snapshots = owned.with_registry(|db| db.snapshots()).await?;
            }
            assert!(snapshots[0].2.is_none());
            Ok::<_, LoginError>(())
        };
        tokio::select! {
            saved = tokio::time::timeout(Duration::from_secs(1), beta_saved) => saved??,
            _ = &mut refresh => return Err("refresh finished before its last capture could persist".into()),
        }
        drop(lease);
        let outcomes = refresh.await;
        for id in ids {
            assert!(matches!(outcomes.get(&id), Some(Ok(None))));
        }
        let snapshots = owned.with_registry(|db| db.snapshots()).await?;
        assert!(snapshots.iter().all(|(_, _, snapshot)| snapshot.is_some()));
        cancel.cancel();
        task.await??;
        Ok(())
    }
}
