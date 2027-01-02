// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod antigravity;
mod antigravity_direct;
pub use antigravity::receive_antigravity_statusline;
mod hub;
mod kimi_connection;
mod minimax_connection;
mod redemption;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jackin_core::{Clock, CriticalWrite, Provider, Secret, SecretBytes, Timestamp, plain};
use jackin_usage_provider_core::{Http, ProviderError};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::ProviderEndpoints;
use crate::accounts::{
    AccountRegistry, CandidateIdentity, ConnectedAccount, ConnectionError, CredentialVersion,
    Email, EmailSource, FailureKind, UsageProvider,
};
use crate::browser::{BrowserError, BrowserLogin, BrowserProvider};
use crate::browser_bridge::BridgeFailureCode;
use crate::connected::KeyConnection;
use crate::credits;
use crate::device_login::{ChatGptLogin, DeviceLogin, DeviceLoginError, DeviceProvider};
use crate::grants::{self, GrantError, SignedIn, Tokens};
use crate::state::{AcquisitionMode, SkipReason};

#[derive(Clone, Debug)]
pub struct OwnedLogin {
    path: PathBuf,
    endpoints: ProviderEndpoints,
    clock: Arc<dyn Clock>,
    vault: Arc<dyn crate::accounts::CredentialVault>,
    runner: Option<Arc<dyn jackin_core::ProcessRunner>>,
    store_wait: std::time::Duration,
    minimax_host: Option<PathBuf>,
}

#[derive(Debug, Error)]
pub enum LoginError {
    #[error("the provider asked jackin to wait until Unix time {0}")]
    Wait(i64),
    #[error("refresh timed out after 120 seconds")]
    Timeout,
    #[error(
        "the OS credential store did not answer in time; approve the Keychain access prompt or unlock the credential store, then retry"
    )]
    CredentialStoreTimeout,
    #[error(transparent)]
    Reset(#[from] crate::resets::ResetError),
    #[error("sign-in cancelled")]
    Cancelled,
    #[error(transparent)]
    Store(#[from] ConnectionError),
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error(transparent)]
    Browser(#[from] BrowserError),
    #[error(transparent)]
    Device(#[from] DeviceLoginError),
    #[error(transparent)]
    Grant(#[from] GrantError),
    #[error("could not open the default browser; use the displayed URL")]
    OpenBrowser,
    #[error("the stored credential cannot be decoded; sign in again")]
    Encoding,
    #[error(
        "this Antigravity account is updated by the Antigravity status-line hook, so refresh cannot read it from Google; sign in directly to refresh it"
    )]
    NotDirect,
    #[error("usage account operation was interrupted")]
    Worker,
    #[error("{}", plain(.0))]
    Capture(String),
    #[error("{code}")]
    Bridge {
        code: BridgeFailureCode,
        retry_after_seconds: Option<u64>,
    },
}

impl From<BridgeFailureCode> for LoginError {
    fn from(code: BridgeFailureCode) -> Self {
        Self::Bridge {
            code,
            retry_after_seconds: None,
        }
    }
}

impl LoginError {
    pub const fn skip_reason(&self) -> Option<SkipReason> {
        match self {
            Self::NotDirect => Some(SkipReason::PushFeedOnly),
            Self::Wait(retry_at) => Some(SkipReason::RateLimitHold {
                retry_at: *retry_at,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageAuth {
    Key,
    Device,
}

impl std::str::FromStr for UsageAuth {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "key" => Ok(Self::Key),
            "device" => Ok(Self::Device),
            _ => Err("choose key or device"),
        }
    }
}

pub enum LoginPrompt {
    Field {
        label: &'static str,
        optional: bool,
        masked: bool,
        reply: oneshot::Sender<Secret>,
    },
    Key {
        url: &'static str,
        reply: oneshot::Sender<Secret>,
    },
    Browser {
        url: Url,
        paste: oneshot::Sender<Secret>,
    },
    Device {
        url: Url,
        code: Secret,
    },
    AntigravityStatusLine {
        command: String,
    },
    BrowserUnavailable,
}

impl fmt::Debug for LoginPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Field { .. } => "Field",
            Self::Key { .. } => "Key",
            Self::Browser { .. } => "Browser",
            Self::Device { .. } => "Device",
            Self::AntigravityStatusLine { .. } => "AntigravityStatusLine",
            Self::BrowserUnavailable => "BrowserUnavailable",
        })
    }
}

pub async fn open_browser(url: &Url) -> Result<(), LoginError> {
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(LoginError::OpenBrowser);
    }
    let url = url.clone();
    tokio::task::spawn_blocking(move || {
        webbrowser::open(url.as_str()).map_err(|_| LoginError::OpenBrowser)
    })
    .await
    .map_err(|_| LoginError::Worker)?
}

pub(super) async fn field(
    prompts: &mpsc::Sender<LoginPrompt>,
    label: &'static str,
    optional: bool,
    masked: bool,
) -> Result<Secret, LoginError> {
    let (reply, input) = oneshot::channel();
    prompts
        .send(LoginPrompt::Field {
            label,
            optional,
            masked,
            reply,
        })
        .await
        .map_err(|_| LoginError::Cancelled)?;
    input.await.map_err(|_| LoginError::Cancelled)
}

pub(super) async fn text_field(
    prompts: &mpsc::Sender<LoginPrompt>,
    label: &'static str,
    optional: bool,
) -> Result<String, LoginError> {
    Ok(field(prompts, label, optional, false)
        .await?
        .expose()
        .trim()
        .to_owned())
}

async fn prompt_required_email(prompts: &mpsc::Sender<LoginPrompt>) -> Result<Email, LoginError> {
    let value = text_field(prompts, "Account email", false).await?;
    Email::parse(&value).ok_or_else(|| ConnectionError::InvalidEmail.into())
}

fn prepaid_capture_is_stale(
    existing: Option<&Value>,
    capture: &Value,
    primary: Option<Uuid>,
) -> bool {
    let Some(existing) = existing else {
        return false;
    };
    let Some(incoming) = capture["resources"].as_object() else {
        return false;
    };
    for (key, value) in incoming {
        if key != "prepaidCredits" && !key.starts_with("prepaidCredits/") {
            continue;
        }
        let Some(captured_at) = value["captured_at"].as_i64() else {
            continue;
        };
        let primary_text = primary.map(|org| org.to_string());
        let previous = credits::prepaid_previous(existing, key, primary_text.as_deref());
        if previous
            .and_then(|previous| previous["captured_at"].as_i64())
            .is_some_and(|stored| stored > captured_at)
        {
            return true;
        }
    }
    false
}

fn merged_capture(existing: Option<Value>, capture: &Value) -> Value {
    let mut merged = existing.unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    if !merged["resources"].is_object() {
        merged["resources"] = Value::Object(serde_json::Map::new());
    }
    if let (Some(target), Some(source)) = (
        merged["resources"].as_object_mut(),
        capture["resources"].as_object(),
    ) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    merged
}

fn merged_claude_capture(existing: Option<Value>, capture: &Value, primary: Option<Uuid>) -> Value {
    let mut capture = capture.clone();
    let grants_read = capture["grants_verified"] == true;
    if let Some(snapshot) = &existing {
        let primary_text = primary.map(|org| org.to_string());
        for (key, balance) in capture["resources"].as_object_mut().into_iter().flatten() {
            let previous = credits::prepaid_previous(snapshot, key, primary_text.as_deref());
            if let Some(previous) = previous
                && let Some(at) = balance["captured_at"].as_i64()
            {
                let previous_at = credits::prepaid_fetched_at(previous, snapshot);
                credits::join(previous, previous_at, balance, at, grants_read);
            }
        }
    }
    let mut merged = merged_capture(existing, &capture);
    if capture["resources"].get("prepaidCredits").is_some()
        && let Some(primary) = primary
    {
        if let Some(resources) = merged["resources"].as_object_mut() {
            resources.remove(&format!("prepaidCredits/{primary}"));
        }
        merged["prepaidPrimary"] = serde_json::json!(primary.to_string());
    }
    merged
}

struct CaptureWrite {
    id: Uuid,
    version: CredentialVersion,
    captured_at: i64,
    existing_fetched: Option<i64>,
    provider: UsageProvider,
    primary: Option<Uuid>,
}

fn store_capture(
    db: &mut AccountRegistry,
    write: CaptureWrite,
    existing: Option<Value>,
    snapshot: &Value,
    slot: &Arc<std::sync::Mutex<Option<String>>>,
) -> Result<(), ConnectionError> {
    if write.provider != UsageProvider::Claude {
        let stored_observation = existing
            .as_ref()
            .and_then(|snapshot| snapshot["observed_at_ms"].as_i64());
        if stored_observation.is_some_and(|at| at >= write.captured_at.saturating_mul(1_000)) {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(BridgeFailureCode::StaleObservation.to_string());
            }
            return Err(ConnectionError::Invalid);
        }
        let merged = crate::snapshot::merge_browser_snapshot(
            existing.as_ref(),
            snapshot,
            write.captured_at,
            snapshot["grants_verified"] == true,
            false,
        );
        return db.put_snapshot(write.id, write.version, write.captured_at, &merged);
    }
    if prepaid_capture_is_stale(existing.as_ref(), snapshot, write.primary) {
        if let Ok(mut slot) = slot.lock() {
            *slot = Some("capture is older than the stored prepaid balance for this organization; re-run jackin usage capture".into());
        }
        return Err(ConnectionError::Invalid);
    }
    let merged = merged_claude_capture(existing, snapshot, write.primary);
    let at = write.existing_fetched.unwrap_or(write.captured_at);
    db.put_snapshot(write.id, write.version, at, &merged)
}

fn core_provider(provider: UsageProvider) -> Result<Provider, ProviderError> {
    use UsageProvider as U;
    Ok(match provider {
        U::Claude => Provider::Claude,
        U::ChatGpt => Provider::Codex,
        U::Grok => Provider::Grok,
        U::Muse => Provider::Muse,
        U::Kimi => Provider::Kimi,
        U::MiniMax => Provider::Minimax,
        U::Mimo => Provider::Mimo,
        U::Antigravity => Provider::Antigravity,
        U::Zai => Provider::Zai,
        U::OpenCode => Provider::Opencode,
        U::OpenRouter => Provider::Openrouter,
        U::Boundless => Provider::Boundless,
        U::AnthropicPlatform | U::OpenAiPlatform | U::GoogleCloudBilling => {
            return Err(ProviderError::Unsupported(
                "this account is updated from a browser snapshot, not a provider sign-in",
            ));
        }
    })
}

impl OwnedLogin {
    pub fn new(
        path: PathBuf,
        endpoints: ProviderEndpoints,
        clock: Arc<dyn Clock>,
        vault: Arc<dyn crate::accounts::CredentialVault>,
    ) -> Self {
        Self {
            path,
            endpoints,
            clock,
            vault,
            runner: None,
            store_wait: std::time::Duration::from_secs(30),
            minimax_host: None,
        }
    }

    #[must_use]
    pub fn with_runner(mut self, runner: Arc<dyn jackin_core::ProcessRunner>) -> Self {
        self.runner = Some(runner);
        self
    }

    #[must_use]
    pub fn with_minimax_host(mut self, root: PathBuf) -> Self {
        self.minimax_host = Some(root);
        self
    }

    #[must_use]
    pub fn with_minimax_host_from_home(self, home: &Path) -> Self {
        self.with_minimax_host(home.join(".minimax"))
    }

    #[must_use]
    pub fn with_store_wait(mut self, wait: std::time::Duration) -> Self {
        self.store_wait = wait;
        self
    }

    async fn account_http_budget(
        &self,
        account: &ConnectedAccount,
        http: Http,
    ) -> Result<Http, LoginError> {
        if account.provider != UsageProvider::Claude {
            return Ok(http);
        }
        let budget = crate::accounts::claude_budget::Budget::saved(
            self.with_registry(Ok).await?,
            Arc::clone(&self.clock),
            account.id,
        )?;
        Ok(http.with_claude_budget(Arc::new(budget)))
    }

    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub async fn sleep(&self, duration: std::time::Duration) {
        self.clock.sleep(duration).await;
    }

    pub fn claude_host_hold(&self) -> Result<Option<i64>, LoginError> {
        let Some(db) = self.open_read_only_registry()? else {
            return Ok(None);
        };
        Ok(db.claude_host_hold(self.clock.now().0)?)
    }

    pub fn utc_offset_secs(&self) -> i32 {
        self.clock.utc_offset_secs()
    }

    pub fn open_registry(&self) -> Result<AccountRegistry, ConnectionError> {
        AccountRegistry::with_vault(&self.path, Arc::clone(&self.vault))
            .map(|registry| registry.with_lock_wait(self.store_wait))
    }

    pub fn open_read_only_registry(&self) -> Result<Option<AccountRegistry>, ConnectionError> {
        AccountRegistry::open_read_only_with_vault(&self.path, Arc::clone(&self.vault))
    }

    pub async fn with_registry<T: Send + 'static>(
        &self,
        operation: impl FnOnce(AccountRegistry) -> Result<T, ConnectionError> + Send + 'static,
    ) -> Result<T, LoginError> {
        let service = self.clone();
        tokio::task::spawn_blocking(move || operation(service.open_registry()?))
            .await
            .map_err(|_| LoginError::Worker)?
            .map_err(Into::into)
    }

    async fn read_credential(
        &self,
        id: Uuid,
    ) -> Result<(CredentialVersion, SecretBytes), LoginError> {
        let service = self.clone();
        self.run_credential_read(move || service.open_registry()?.credential(id))
            .await
    }

    async fn run_credential_read<T: Send + 'static>(
        &self,
        operation: impl FnOnce() -> Result<T, ConnectionError> + Send + 'static,
    ) -> Result<T, LoginError> {
        tokio::time::timeout(self.store_wait, tokio::task::spawn_blocking(operation))
            .await
            .map_err(|_| LoginError::CredentialStoreTimeout)?
            .map_err(|_| LoginError::Worker)?
            .map_err(Into::into)
    }

    async fn rotate(
        &self,
        id: Uuid,
        expected: CredentialVersion,
        material: SecretBytes,
        lease: &std::fs::File,
    ) -> Result<CredentialVersion, LoginError> {
        let guard = lease.try_clone().map_err(ConnectionError::from)?;
        let write = CriticalWrite::begin();
        self.with_registry(move |mut db| {
            let _lease = guard;
            db.rotate(&write, id, expected, &material)
        })
        .await
    }

    pub(crate) async fn account_lease(
        &self,
        id: Uuid,
        cancel: &CancellationToken,
    ) -> Result<std::fs::File, LoginError> {
        let file = self.with_registry(move |db| db.renewal_file(id)).await?;
        loop {
            if cancel.is_cancelled() {
                return Err(LoginError::Cancelled);
            }
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(ConnectionError::from(error).into());
                }
                Err(std::fs::TryLockError::WouldBlock) => tokio::select! {
                    () = cancel.cancelled() => return Err(LoginError::Cancelled),
                    () = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                },
            }
        }
    }

    pub fn database(&self) -> &Path {
        &self.path
    }

    pub(crate) fn with_database(&self, path: PathBuf) -> Self {
        Self {
            path,
            ..self.clone()
        }
    }

    async fn base_http(&self) -> Result<Http, LoginError> {
        let http = Http::new(self.endpoints.timeout());
        let Some(proxy) = self.with_registry(|db| db.proxy()).await? else {
            return Ok(http);
        };
        Ok(http
            .with_proxy(std::str::from_utf8(proxy.expose()).map_err(|_| LoginError::Encoding)?)?)
    }

    async fn http(&self, provider: UsageProvider) -> Result<Http, LoginError> {
        let http = self.base_http().await?;
        Ok(match self.endpoints.base(core_provider(provider)?) {
            Some(base) => http.with_base(base)?,
            None => http,
        })
    }

    pub async fn configure_proxy(&self, proxy: Option<&Secret>) -> Result<(), LoginError> {
        if let Some(url) = proxy {
            Http::new(self.endpoints.timeout()).with_proxy(url.expose())?;
        }
        let encoded = proxy.map(|p| SecretBytes::new(p.expose().as_bytes().to_vec()));
        let write = CriticalWrite::begin();
        self.with_registry(move |mut db| db.set_proxy(&write, encoded.as_ref()))
            .await
    }

    pub async fn connect(
        &self,
        provider: UsageProvider,
        region: Option<&str>,
        replace: Option<Uuid>,
        prompts: mpsc::Sender<LoginPrompt>,
        cancel: &CancellationToken,
    ) -> Result<Uuid, LoginError> {
        self.connect_with_auth(provider, None, region, replace, prompts, cancel)
            .await
    }

    pub async fn connect_with_auth(
        &self,
        provider: UsageProvider,
        auth: Option<UsageAuth>,
        region: Option<&str>,
        replace: Option<Uuid>,
        prompts: mpsc::Sender<LoginPrompt>,
        cancel: &CancellationToken,
    ) -> Result<Uuid, LoginError> {
        if auth.is_some() && !matches!(provider, UsageProvider::Kimi | UsageProvider::MiniMax) {
            return Err(ProviderError::Unsupported(
                "auth method selection applies to Kimi or MiniMax",
            )
            .into());
        }
        let lease = match replace {
            Some(id) => Some(self.account_lease(id, cancel).await?),
            None => None,
        };
        let mut db = self.with_registry(Ok).await?;
        let existing = replace
            .map(|id| db.version(id).map(|v| (id, v)))
            .transpose()?;
        if let Some(id) = replace
            && db.hub_link(id)?.is_some()
        {
            return Err(ConnectionError::HubManaged.into());
        }
        let user_email = if replace.is_none() && !provider.is_provider_email_sourced() {
            Some(tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(LoginError::Cancelled),
                email = prompt_required_email(&prompts) => email?,
            })
        } else {
            None
        };
        if provider.default_acquisition() == AcquisitionMode::BrowserCapture {
            if replace.is_some() {
                return Err(ProviderError::Unsupported(
                    "browser-snapshot accounts are updated with a new capture, not reconnect",
                )
                .into());
            }
            let identity_label = match provider {
                UsageProvider::AnthropicPlatform => "Anthropic organization ID",
                UsageProvider::OpenAiPlatform => "OpenAI organization ID",
                _ => "Google billing account ID",
            };
            let identity = text_field(&prompts, identity_label, false).await?;
            let label = text_field(&prompts, "Account nickname", true).await?;
            return self
                .with_registry(move |mut db| {
                    db.add_browser_snapshot_account(
                        provider,
                        user_email.as_ref().map(|email| (email, EmailSource::User)),
                        &label,
                        &identity,
                    )
                })
                .await;
        }
        let mut candidate = tokio::select! {
            biased;
            ()=cancel.cancelled()=>return Err(LoginError::Cancelled),
            validated=self.candidate(provider,auth,region,replace,prompts,cancel)=>validated?,
        };
        if candidate.email.is_none()
            && let Some(email) = user_email
        {
            candidate.email = Some((email, EmailSource::User));
        }
        let fetched = self.clock.now().0;
        let write = CriticalWrite::begin();
        tokio::task::spawn_blocking(move || {
            let _lease = lease;
            persist_candidate(&write, &mut db, provider, candidate, existing, fetched)
        })
        .await
        .map_err(|_| LoginError::Worker)?
    }

    async fn previous_material(
        &self,
        replace: Option<Uuid>,
    ) -> Result<Option<(CredentialVersion, SecretBytes)>, LoginError> {
        let Some(id) = replace else { return Ok(None) };
        match self.read_credential(id).await {
            Ok(value) => Ok(Some(value)),
            Err(LoginError::Store(
                ConnectionError::MissingCredential | ConnectionError::CredentialKind,
            )) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn key_candidate(
        &self,
        provider: UsageProvider,
        region: Option<&str>,
        prompts: mpsc::Sender<LoginPrompt>,
    ) -> Result<Candidate, LoginError> {
        let method = KeyConnection::for_provider(core_provider(provider)?, region)?;
        let (reply, read) = oneshot::channel();
        prompts
            .send(LoginPrompt::Key {
                url: method.key_page(),
                reply,
            })
            .await
            .map_err(|_| LoginError::Cancelled)?;
        let key = read.await.map_err(|_| LoginError::Cancelled)?;
        let key = Secret::new(key.expose().trim().to_owned());
        let http = self.http(provider).await?;
        let mut snapshot = method
            .read_using_http(http.clone(), &key, self.clock.now(), None, false)
            .await?;
        if provider == UsageProvider::MiniMax
            && let Some(root) = &self.minimax_host
        {
            crate::connected::minimax::attach_host_resets(
                &http,
                root,
                self.clock.now(),
                None,
                true,
                &mut snapshot,
            )
            .await;
        }
        Ok(Candidate {
            email: None,
            label: String::new(),
            identity: CandidateIdentity::api_key(&key),
            material: method.encode(&key)?,
            snapshot: Ok(snapshot),
        })
    }

    async fn candidate(
        &self,
        provider: UsageProvider,
        auth: Option<UsageAuth>,
        region: Option<&str>,
        replace: Option<Uuid>,
        prompts: mpsc::Sender<LoginPrompt>,
        cancel: &CancellationToken,
    ) -> Result<Candidate, LoginError> {
        use UsageProvider as U;
        let saved = if let Some(id) =
            replace.filter(|_| matches!(provider, U::Kimi | U::MiniMax | U::Mimo | U::Boundless))
        {
            self.with_registry(|db| db.snapshots())
                .await?
                .into_iter()
                .find(|(a, _, _)| a.id == id)
                .and_then(|(_, _, v)| v)
        } else {
            None
        };
        let region = region.or_else(|| saved.as_ref()?.get("region")?.as_str());
        let region = if region.is_none() && provider == U::Mimo && replace.is_some() {
            self.previous_material(replace)
                .await?
                .and_then(|(_, bytes)| KeyConnection::decode(Provider::Mimo, &bytes).ok())
                .and_then(|(method, _)| method.region())
        } else {
            region
        };
        let auth = auth.or_else(|| saved.as_ref()?.get("authMethod")?.as_str()?.parse().ok());
        if provider == U::MiniMax && auth == Some(UsageAuth::Device) {
            let old = self
                .previous_material(replace)
                .await?
                .as_ref()
                .and_then(|(_, bytes)| minimax_connection::Credential::decode(bytes));
            return minimax_connection::connect(
                &self.http(provider).await?,
                self.clock.now(),
                region,
                old,
                prompts,
                cancel,
            )
            .await;
        }
        if provider == U::Kimi && auth == Some(UsageAuth::Device) {
            let old = self
                .previous_material(replace)
                .await?
                .as_ref()
                .and_then(|(_, bytes)| kimi_connection::Credential::decode(bytes));
            return kimi_connection::connect(
                &self.http(provider).await?,
                self.clock.as_ref(),
                region,
                old,
                prompts,
                cancel,
            )
            .await;
        }
        if matches!(
            provider,
            U::Zai | U::OpenRouter | U::Mimo | U::MiniMax | U::Kimi | U::Boundless
        ) {
            return self.key_candidate(provider, region, prompts).await;
        }
        let http = self.http(provider).await?;
        if provider == U::Antigravity {
            return antigravity_direct::connect(&http, self.clock.now(), prompts, cancel).await;
        }
        let login = match provider {
            U::Claude => ChatGptLogin::Browser(BrowserLogin::start(BrowserProvider::Claude).await?),
            U::ChatGpt => ChatGptLogin::start(&http, cancel).await?,
            U::Grok | U::Muse | U::OpenCode => ChatGptLogin::Device(
                DeviceLogin::start(device_provider(provider)?, &http, cancel).await?,
            ),
            _ => {
                return Err(
                    ProviderError::Unsupported("this usage provider has no sign-in flow").into(),
                );
            }
        };
        let signed = match login {
            ChatGptLogin::Browser(browser) => {
                let url = browser.authorization_url().clone();
                let (paste, input) = oneshot::channel();
                prompts
                    .send(LoginPrompt::Browser {
                        url: url.clone(),
                        paste,
                    })
                    .await
                    .map_err(|_| LoginError::Cancelled)?;
                if open_browser(&url).await.is_err() {
                    prompts
                        .send(LoginPrompt::BrowserUnavailable)
                        .await
                        .map_err(|_| LoginError::Cancelled)?;
                }
                let grant = browser.wait(input, cancel).await?;
                grants::exchange(
                    &http,
                    if provider == U::Claude {
                        BrowserProvider::Claude
                    } else {
                        BrowserProvider::ChatGpt
                    },
                    grant,
                    self.clock.now(),
                )
                .await?
            }
            ChatGptLogin::Device(device) => {
                prompts
                    .send(LoginPrompt::Device {
                        url: device.verification_url().clone(),
                        code: Secret::new(device.user_code().expose().to_owned()),
                    })
                    .await
                    .map_err(|_| LoginError::Cancelled)?;
                device.finish(&http, self.clock.as_ref(), cancel).await?
            }
        };
        self.subscription_candidate(provider, http, signed).await
    }

    async fn subscription_candidate(
        &self,
        provider: UsageProvider,
        http: Http,
        signed: SignedIn,
    ) -> Result<Candidate, LoginError> {
        let SignedIn {
            email,
            label,
            identity,
            organization,
            tokens,
        } = signed;
        let http = if provider == UsageProvider::Claude
            && let Some(scope) = identity.as_deref()
        {
            http.with_claude_budget(Arc::new(crate::accounts::claude_budget::Budget::candidate(
                self.with_registry(Ok).await?,
                Arc::clone(&self.clock),
                scope,
            )))
        } else {
            http
        };
        let mut snapshot = crate::quota::read(
            provider,
            &http,
            &tokens.access,
            organization.as_deref(),
            self.clock.now(),
            None,
        )
        .await;
        let mut snapshot_email = None;
        if let Ok(Some(obj)) = snapshot.as_mut().map(Value::as_object_mut) {
            snapshot_email = obj
                .remove("accountEmail")
                .and_then(|value| value.as_str().and_then(Email::parse));
        }
        let email = email
            .or(snapshot_email)
            .map(|value| (value, EmailSource::Provider));
        let snapshot = snapshot.map_err(LoginError::from);
        Ok(Candidate {
            email,
            label,
            identity: CandidateIdentity::OAuth(identity),
            material: pack(&tokens, organization.as_deref())?,
            snapshot,
        })
    }

    pub async fn login_browser_account(
        &self,
        id: Uuid,
        signed_in: impl Future<Output = bool> + Send,
        cancel: &CancellationToken,
    ) -> Result<(), LoginError> {
        let (account, identity) = self
            .with_registry(move |db| {
                let account = db
                    .list()?
                    .into_iter()
                    .find(|account| account.id == id)
                    .ok_or(ConnectionError::Changed)?;
                let identity = db.identities()?.remove(&id);
                Ok((account, identity))
            })
            .await?;
        if account.acquisition != AcquisitionMode::BrowserCapture {
            return Err(ProviderError::Unsupported(
                "browser login is only supported for browser-capture accounts",
            )
            .into());
        }
        let runner = self.runner.as_deref().ok_or_else(|| {
            LoginError::Capture("browser profile runner is not configured".to_owned())
        })?;
        crate::profile_capture::run_login(
            runner,
            self.database(),
            id,
            account.provider,
            identity.as_deref(),
            signed_in,
            cancel,
        )
        .await
    }

    async fn capture_via_profile_account(
        &self,
        account: &ConnectedAccount,
        cancel: &CancellationToken,
    ) -> Result<Option<SkipReason>, LoginError> {
        let id = account.id;
        let runner = self.runner.as_deref().ok_or_else(|| {
            LoginError::Capture("browser profile runner is not configured".to_owned())
        })?;
        let (expected_identity, revision, admin_ready) = self
            .with_registry(move |db| {
                let identity = db
                    .identities()?
                    .remove(&id)
                    .ok_or(ConnectionError::Invalid)?;
                let revision = db.browser_refresh_revision(id)?;
                let admin_ready = admin_ready_ids(&db, &[id])?.contains(&id);
                Ok((identity, revision, admin_ready))
            })
            .await?;
        let now = self.clock.now().0;
        let attempt = crate::profile_capture::capture(
            runner,
            self.database(),
            id,
            account.provider,
            &expected_identity,
            now,
            cancel,
        )
        .await?;
        match attempt {
            crate::profile_capture::CaptureAttempt::Ready(bytes) => {
                self.import_browser_snapshot(id, &bytes).await?;
                Ok(None)
            }
            crate::profile_capture::CaptureAttempt::AuthRequired(message) => {
                if let Some(revision) = revision
                    && !admin_ready
                {
                    let recorded = message.clone();
                    let _res = self
                        .with_registry(move |mut db| {
                            db.record_browser_failure(
                                id,
                                &revision,
                                now,
                                FailureKind::Authentication,
                                None,
                                &recorded,
                            )
                        })
                        .await;
                }
                Err(LoginError::Capture(message))
            }
            crate::profile_capture::CaptureAttempt::Failed {
                kind,
                retry_after,
                message,
            } => {
                if let Some(revision) = revision
                    && !admin_ready
                {
                    let recorded = message.clone();
                    let _res = self
                        .with_registry(move |mut db| {
                            db.record_browser_failure(
                                id,
                                &revision,
                                now,
                                kind,
                                retry_after,
                                &recorded,
                            )
                        })
                        .await;
                }
                Err(LoginError::Capture(message))
            }
        }
    }

    async fn admin_http(&self, provider: UsageProvider) -> Result<Http, LoginError> {
        let http = self.base_http().await?;
        Ok(match self.endpoints.billing_base(provider) {
            Some(base) => http.with_base(base)?,
            None => http,
        })
    }

    async fn refresh_admin_api_account(
        &self,
        account: &ConnectedAccount,
        trigger: RefreshTrigger,
        cancel: &CancellationToken,
    ) -> Result<Option<SkipReason>, LoginError> {
        if cancel.is_cancelled() {
            return Err(LoginError::Cancelled);
        }
        let id = account.id;
        let now = self.clock.now().0;
        let manual = trigger != RefreshTrigger::Scheduled;
        let (key_bytes, version, snapshot, failure) = self
            .with_registry(move |db| {
                let key = db.admin_key(id)?;
                let version = db.version(id)?;
                let snapshot = db
                    .snapshots()?
                    .into_iter()
                    .find(|(row, _, _)| row.id == id)
                    .and_then(|(_, _, value)| value);
                let failure = db.failure(id)?;
                Ok((key, version, snapshot, failure))
            })
            .await?;
        let Some(key_bytes) = key_bytes else {
            return Ok(Some(SkipReason::BrowserOnDemandOnly));
        };
        if let Some(failure) = failure
            && failure.holds(now, manual)
        {
            return if manual {
                Err(LoginError::Wait(failure.retry_at))
            } else {
                Ok(Some(SkipReason::RateLimitHold {
                    retry_at: failure.retry_at,
                }))
            };
        }
        let Some(snapshot) = snapshot else {
            return if manual {
                Err(LoginError::Capture(format!(
                    "capture a browser baseline first; run jackin usage capture {id}"
                )))
            } else {
                Ok(Some(SkipReason::BrowserOnDemandOnly))
            };
        };
        let resource = &snapshot["resources"]["platformCredits"];
        let Some(baseline_at) = resource["captured_at"]
            .as_i64()
            .or_else(|| snapshot["captured_at"].as_i64())
        else {
            return if manual {
                Err(LoginError::Capture(format!(
                    "capture a browser baseline first; run jackin usage capture {id}"
                )))
            } else {
                Ok(Some(SkipReason::BrowserOnDemandOnly))
            };
        };
        if resource["baseline_available_minor"].as_f64().is_none() {
            return if manual {
                Err(LoginError::Capture(format!(
                    "capture a browser baseline first; run jackin usage capture {id}"
                )))
            } else {
                Ok(Some(SkipReason::BrowserOnDemandOnly))
            };
        }
        let currency = resource["currency"]
            .as_str()
            .unwrap_or("USD")
            .to_ascii_uppercase();
        let key_str = std::str::from_utf8(key_bytes.expose())
            .map_err(|_| LoginError::Encoding)?
            .to_owned();
        let key = Secret::new(key_str);
        let http = self.admin_http(account.provider).await?;
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(LoginError::Cancelled),
            res = crate::admin_api::fetch_daily_spend(
                account.provider,
                &http,
                &key,
                &currency,
                baseline_at,
                now,
            ) => res,
        };
        match result {
            Ok(days) => {
                let expected = snapshot.clone();
                let snapshot = if snapshot["resources"]["platformCredits"]["baseline_spend_minor"]
                    .as_f64()
                    .is_none()
                {
                    crate::admin_api::record_baseline_spend(&snapshot, &days, baseline_at)
                        .ok_or_else(|| {
                            LoginError::Capture(
                                "could not record Admin API spend at browser baseline".to_owned(),
                            )
                        })?
                } else {
                    snapshot
                };
                let updated = crate::admin_api::apply_spend_delta(&snapshot, &days, now)
                    .ok_or_else(|| {
                        LoginError::Capture(
                            "could not apply Admin API spend delta to browser baseline".to_owned(),
                        )
                    })?;
                self.with_registry(move |db| {
                    db.put_snapshot_if_unchanged(id, version, &expected, now, &updated)
                })
                .await?;
                Ok(None)
            }
            Err(provider_err) => {
                let err = LoginError::Provider(provider_err);
                if let Some((kind, retry_after)) = err.failure_class() {
                    let message = err.to_string();
                    let _recorded = self
                        .with_registry(move |mut db| {
                            db.record_refresh_failure(id, version, now, kind, retry_after, &message)
                        })
                        .await;
                }
                Err(err)
            }
        }
    }

    pub async fn capture_browser_account(
        &self,
        id: Uuid,
        progress: Option<mpsc::Sender<String>>,
        cancel: &CancellationToken,
    ) -> Result<RefreshPath, LoginError> {
        let account = self
            .with_registry(move |db| {
                db.list()?
                    .into_iter()
                    .find(|account| account.id == id)
                    .ok_or(ConnectionError::Changed)
            })
            .await?;
        if account.provider == UsageProvider::AnthropicPlatform
            || crate::profile_capture::profile_ready(self.database(), id)
        {
            if let Some(progress) = progress {
                let _sent = progress
                    .send("Capturing billing page with isolated browser profile".to_owned())
                    .await;
            }
            let _skipped = self.capture_via_profile_account(&account, cancel).await?;
            let has_admin_key = self
                .with_registry(move |db| Ok(db.admin_key_account_ids()?.contains(&id)))
                .await?;
            return Ok(if has_admin_key {
                RefreshPath::AdminApi
            } else {
                RefreshPath::Profile
            });
        }
        if let Some(progress) = progress {
            let _sent = progress
                .send("Checking connected browser extension".to_owned())
                .await;
        }
        let mut outcomes = self
            .refresh_browser_accounts_with(
                std::slice::from_ref(&account),
                RefreshTrigger::Manual,
                cancel,
                true,
            )
            .await;
        if cancel.is_cancelled() {
            return Err(LoginError::Cancelled);
        }
        match outcomes.remove(&id).ok_or(ConnectionError::Changed)?? {
            None => Ok(RefreshPath::Extension),
            Some(SkipReason::BrowserNotConnected) => Err(LoginError::Capture(
                "browser extension bridge is not connected; run jackin usage browser-bridge install --extension-id <id> and open a Chromium browser with the extension installed".to_owned(),
            )),
            Some(SkipReason::BrowserSignInRequired) => Err(LoginError::Capture(
                "sign in to the provider in your browser with the jackin extension installed and retry".to_owned(),
            )),
            Some(_) => Err(LoginError::Capture(
                "browser extension did not capture a snapshot".to_owned(),
            )),
        }
    }

    fn browser_refresh_eligibility(
        &self,
        ids: &[Uuid],
        now: i64,
        manual: bool,
    ) -> Result<(BTreeMap<Uuid, i64>, BTreeSet<Uuid>), ConnectionError> {
        let Some(db) = self.open_read_only_registry()? else {
            return Ok((BTreeMap::new(), BTreeSet::new()));
        };
        let ready_admin = admin_ready_ids(&db, ids)?;
        let mut held = BTreeMap::new();
        for &id in ids {
            if let Some(failure) = db.failure(id)?
                && failure.holds(now, manual)
            {
                held.insert(id, failure.retry_at);
            }
        }
        Ok((held, ready_admin))
    }

    pub async fn refresh_browser_accounts(
        &self,
        accounts: &[ConnectedAccount],
        trigger: RefreshTrigger,
        cancel: &CancellationToken,
    ) -> BTreeMap<Uuid, Result<Option<SkipReason>, LoginError>> {
        self.refresh_browser_accounts_with(accounts, trigger, cancel, false)
            .await
    }

    async fn refresh_browser_accounts_with(
        &self,
        accounts: &[ConnectedAccount],
        trigger: RefreshTrigger,
        cancel: &CancellationToken,
        force_browser: bool,
    ) -> BTreeMap<Uuid, Result<Option<SkipReason>, LoginError>> {
        let browser_accounts: Vec<_> = accounts
            .iter()
            .filter(|account| account.acquisition == AcquisitionMode::BrowserCapture)
            .cloned()
            .collect();
        if browser_accounts.is_empty() {
            return BTreeMap::new();
        }
        let manual = trigger != RefreshTrigger::Scheduled;
        let now = self.clock.now().0;
        let check_ids: Vec<_> = browser_accounts.iter().map(|account| account.id).collect();
        let service = self.clone();
        let (held, admin_ready) = tokio::task::spawn_blocking(move || {
            service.browser_refresh_eligibility(&check_ids, now, manual)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
        let mut outcomes = BTreeMap::new();
        let mut admin_accounts = Vec::new();
        let mut profile_accounts = Vec::new();
        let mut dispatch_accounts = Vec::new();
        for account in browser_accounts {
            if let Some(&retry_at) = held.get(&account.id) {
                outcomes.insert(
                    account.id,
                    if manual {
                        Err(LoginError::Wait(retry_at))
                    } else {
                        Ok(Some(SkipReason::RateLimitHold { retry_at }))
                    },
                );
            } else {
                match browser_path(self.database(), &account, &admin_ready, force_browser) {
                    RefreshPath::AdminApi => admin_accounts.push(account),
                    _ if !manual => {
                        outcomes.insert(account.id, Ok(Some(SkipReason::BrowserOnDemandOnly)));
                    }
                    RefreshPath::Profile => profile_accounts.push(account),
                    RefreshPath::Extension => dispatch_accounts.push(account),
                }
            }
        }
        for account in admin_accounts {
            let mut outcome = self
                .refresh_admin_api_account(&account, trigger, cancel)
                .await;
            let refused = matches!(
                &outcome,
                Err(error) if matches!(
                    error.failure_class(),
                    Some((FailureKind::Authentication, _))
                )
            );
            if manual
                && refused
                && (account.provider == UsageProvider::AnthropicPlatform
                    || crate::profile_capture::profile_ready(self.database(), account.id))
            {
                outcome = self.capture_via_profile_account(&account, cancel).await;
            }
            outcomes.insert(account.id, outcome);
        }
        for account in profile_accounts {
            let outcome = self.capture_via_profile_account(&account, cancel).await;
            outcomes.insert(account.id, outcome);
        }
        if dispatch_accounts.is_empty() {
            return outcomes;
        }
        let dispatch_ids: Vec<_> = dispatch_accounts.iter().map(|account| account.id).collect();
        let Ok(path) = tokio::fs::canonicalize(self.database()).await else {
            for id in dispatch_ids {
                outcomes.insert(id, Err(BridgeFailureCode::Storage.into()));
            }
            return outcomes;
        };
        let owned = self.with_database(path);
        let revisions = owned
            .with_registry(move |db| {
                dispatch_ids
                    .into_iter()
                    .map(|id| Ok((id, db.browser_refresh_revision(id)?)))
                    .collect::<Result<Vec<_>, _>>()
            })
            .await;
        let bridge_outcomes = owned.refresh_via_bridge(&dispatch_accounts, cancel).await;
        outcomes.extend(bridge_outcomes);
        for account in &dispatch_accounts {
            if matches!(outcomes.get(&account.id), Some(Ok(None))) {
                self.record_capture_spend(account.id).await;
            }
        }
        let Ok(revisions) = revisions else {
            return outcomes;
        };
        let mut failures = Vec::new();
        let mut cleared_timeouts = Vec::new();
        for (id, revision) in revisions {
            let Some(revision) = revision else {
                continue;
            };
            if force_browser && admin_ready.contains(&id) {
                continue;
            }
            match outcomes.get(&id) {
                Some(Err(error)) => {
                    if let Some((kind, retry_after)) = error.failure_class() {
                        failures.push((id, revision, kind, retry_after, error.to_string()));
                    }
                }
                Some(Ok(Some(SkipReason::BrowserSignInRequired))) => {
                    cleared_timeouts.push((id, revision));
                }
                _ => {}
            }
        }
        if (failures.is_empty() && cleared_timeouts.is_empty()) || cancel.is_cancelled() {
            return outcomes;
        }
        let now = self.clock.now().0;
        let cancel = cancel.clone();
        let _recorded = owned
            .with_registry(move |mut db| {
                for (id, revision, kind, retry_after, message) in failures {
                    if cancel.is_cancelled() {
                        break;
                    }
                    db.record_browser_failure(id, &revision, now, kind, retry_after, &message)?;
                }
                for (id, revision) in cleared_timeouts {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let _cleared = db.clear_browser_timeout_failure(id, &revision)?;
                }
                Ok(())
            })
            .await;
        outcomes
    }

    pub async fn import_browser_snapshot(
        &self,
        id: Uuid,
        payload: &[u8],
    ) -> Result<(), LoginError> {
        let payload = payload.to_vec();
        let now = self.clock.now().0;
        let cancel = CancellationToken::new();
        let _lease = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            self.account_lease(id, &cancel),
        )
        .await
        .map_err(|_| LoginError::Timeout)??;
        let captured: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
        let slot = Arc::clone(&captured);
        let result = self
            .with_registry(move |mut db| {
                let account = db
                    .list()?
                    .into_iter()
                    .find(|row| row.id == id)
                    .ok_or(ConnectionError::Changed)?;
                if !matches!(
                    account.provider,
                    UsageProvider::AnthropicPlatform
                        | UsageProvider::OpenAiPlatform
                        | UsageProvider::GoogleCloudBilling
                        | UsageProvider::Claude
                ) {
                    return Err(ConnectionError::CredentialKind);
                }
                let expected = db.identities()?.get(&id).cloned().unwrap_or_default();
                let version = db.version(id)?;
                let (existing_fetched, existing) = db
                    .snapshots()?
                    .into_iter()
                    .find(|(row, _, _)| row.id == id)
                    .map_or((None, None), |(_, fetched, value)| (fetched, value));
                let last_fetched_at = (account.provider != UsageProvider::Claude)
                    .then(|| {
                        if matches!(
                            account.provider,
                            UsageProvider::AnthropicPlatform | UsageProvider::OpenAiPlatform
                        ) {
                            existing
                                .as_ref()
                                .and_then(|value| value["captured_at"].as_i64())
                                .or(existing_fetched)
                        } else {
                            existing_fetched
                        }
                    })
                    .flatten();
                let identity_org = expected
                    .split('/')
                    .nth(1)
                    .and_then(|value| Uuid::parse_str(value).ok());
                let stored_primary = existing.as_ref().and_then(|value| {
                    value["prepaidPrimary"]
                        .as_str()
                        .and_then(|value| Uuid::parse_str(value).ok())
                });
                let primary = identity_org.or(stored_primary);
                match crate::snapshot::build_snapshot(
                    account.provider,
                    &expected,
                    &payload,
                    now,
                    last_fetched_at,
                    primary,
                ) {
                    Ok((captured_at, snapshot)) => store_capture(
                        &mut db,
                        CaptureWrite {
                            id,
                            version,
                            captured_at,
                            existing_fetched,
                            provider: account.provider,
                            primary,
                        },
                        existing,
                        &snapshot,
                        &slot,
                    ),
                    Err(error) => {
                        let message = error.message.clone();
                        let kind = error.kind;
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(message.clone());
                        }
                        if account.provider != UsageProvider::Claude
                            && !admin_ready_ids(&db, &[id])?.contains(&id)
                        {
                            let _recorded =
                                db.record_failure(id, version, now, kind, None, &message);
                        }
                        Err(ConnectionError::Invalid)
                    }
                }
            })
            .await;
        match result {
            Ok(()) => {
                self.record_capture_spend(id).await;
                Ok(())
            }
            Err(LoginError::Store(ConnectionError::Invalid)) => Err(LoginError::Capture(
                captured
                    .lock()
                    .ok()
                    .and_then(|slot| slot.clone())
                    .unwrap_or_else(|| "capture import failed".into()),
            )),
            Err(other) => Err(other),
        }
    }

    async fn record_capture_spend(&self, id: Uuid) {
        let loaded = self
            .with_registry(move |db| {
                let account = db
                    .list()?
                    .into_iter()
                    .find(|row| row.id == id)
                    .ok_or(ConnectionError::Changed)?;
                let key = db.admin_key(id)?;
                let version = db.version(id)?;
                let stored = db.snapshots()?.into_iter().find(|(row, _, _)| row.id == id);
                let fetched_at = stored.as_ref().and_then(|(_, fetched, _)| *fetched);
                let snapshot = stored.and_then(|(_, _, value)| value);
                Ok((account.provider, key, version, fetched_at, snapshot))
            })
            .await;
        let Ok((provider, Some(key_bytes), version, Some(fetched_at), Some(snapshot))) = loaded
        else {
            return;
        };
        if !matches!(
            provider,
            UsageProvider::AnthropicPlatform | UsageProvider::OpenAiPlatform
        ) {
            return;
        }
        let resource = &snapshot["resources"]["platformCredits"];
        if resource["baseline_spend_minor"].as_f64().is_some() {
            return;
        }
        let Some(captured_at) = resource["captured_at"]
            .as_i64()
            .or_else(|| snapshot["captured_at"].as_i64())
        else {
            return;
        };
        let Ok(key_str) = std::str::from_utf8(key_bytes.expose()) else {
            return;
        };
        let key = Secret::new(key_str.to_owned());
        let Ok(http) = self.admin_http(provider).await else {
            return;
        };
        let currency = resource["currency"]
            .as_str()
            .unwrap_or("USD")
            .to_ascii_uppercase();
        let now = self.clock.now().0;
        let Ok(days) =
            crate::admin_api::fetch_daily_spend(provider, &http, &key, &currency, captured_at, now)
                .await
        else {
            return;
        };
        let Some(updated) = crate::admin_api::record_baseline_spend(&snapshot, &days, captured_at)
        else {
            return;
        };
        let expected = snapshot;
        let _written = self
            .with_registry(move |db| {
                db.put_snapshot_if_unchanged(id, version, &expected, fetched_at, &updated)
            })
            .await;
    }

    pub async fn refresh(
        &self,
        account: &ConnectedAccount,
        cancel: &CancellationToken,
    ) -> Result<(), LoginError> {
        self.refresh_if_due(account, true, cancel).await
    }

    pub async fn refresh_if_due(
        &self,
        account: &ConnectedAccount,
        manual: bool,
        cancel: &CancellationToken,
    ) -> Result<(), LoginError> {
        self.refresh_outcome(account, manual, cancel)
            .await
            .map(|_| ())
    }

    pub async fn refresh_outcome(
        &self,
        account: &ConnectedAccount,
        manual: bool,
        cancel: &CancellationToken,
    ) -> Result<Option<SkipReason>, LoginError> {
        self.refresh_for(
            account,
            if manual {
                RefreshTrigger::Manual
            } else {
                RefreshTrigger::Scheduled
            },
            cancel,
        )
        .await
    }

    async fn refresh_for(
        &self,
        account: &ConnectedAccount,
        trigger: RefreshTrigger,
        cancel: &CancellationToken,
    ) -> Result<Option<SkipReason>, LoginError> {
        if account.acquisition == AcquisitionMode::BrowserCapture {
            return self
                .refresh_browser_accounts(std::slice::from_ref(account), trigger, cancel)
                .await
                .remove(&account.id)
                .unwrap_or(Ok(Some(SkipReason::BrowserOnDemandOnly)));
        }
        if let Some(reason) = account.acquisition.skip_reason() {
            return match reason {
                SkipReason::PushFeedOnly => Err(LoginError::NotDirect),
                _ => Ok(Some(reason)),
            };
        }
        let manual = trigger != RefreshTrigger::Scheduled;
        let id = account.id;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        let lease = tokio::time::timeout_at(deadline, self.account_lease(id, cancel))
            .await
            .map_err(|_| LoginError::Timeout)??;
        let mut db = self.with_registry(Ok).await?;
        let now = self.clock.now().0;
        if let Some(failure) = db.failure(id)?
            && failure.holds(now, manual)
        {
            return if manual {
                Err(LoginError::Wait(failure.retry_at))
            } else {
                Ok(Some(SkipReason::RateLimitHold {
                    retry_at: failure.retry_at,
                }))
            };
        }
        if account.provider == UsageProvider::Claude
            && db.hub_link(id)?.is_none()
            && let Some(retry_at) = db.claude_host_hold(now)?
        {
            return if manual {
                Err(LoginError::Wait(retry_at))
            } else {
                Ok(Some(SkipReason::RateLimitHold { retry_at }))
            };
        }
        let fetched_at = db
            .snapshots()?
            .into_iter()
            .find(|(row, _, _)| row.id == id)
            .and_then(|(_, at, _)| at);
        match trigger {
            RefreshTrigger::Scheduled => {
                if fetched_at.is_some_and(|t| now < t.saturating_add(300)) {
                    return Ok(Some(SkipReason::WithinPollCooldown));
                }
            }
            RefreshTrigger::Manual => {
                if fetched_at.is_some_and(|t| now < t.saturating_add(30)) {
                    return Ok(None);
                }
            }
            RefreshTrigger::Redemption => {}
        }
        let mut version = db.version(id)?;
        let attempt = tokio::time::timeout_at(deadline, async {
            let mut delays = [2, 4, 8, 16, 32].into_iter();
            loop {
                let result = self
                    .fetch_into(&mut db, account, &mut version, trigger, &lease)
                    .await;
                if matches!(
                    result,
                    Err(LoginError::Provider(ProviderError::Network(
                        "no network path is available"
                    )))
                ) && let Some(seconds) = delays.next()
                {
                    self.clock
                        .sleep(std::time::Duration::from_secs(seconds))
                        .await;
                } else {
                    return result;
                }
            }
        });
        let result = tokio::select! {
            biased;
            ()=cancel.cancelled()=>return Err(LoginError::Cancelled),
            result=attempt=>result.unwrap_or(Err(LoginError::Timeout)),
        };
        if let Err(error) = &result
            && let Some((kind, delay)) = error.failure_class()
        {
            db.record_refresh_failure(
                id,
                version,
                self.clock.now().0,
                kind,
                delay,
                &error.to_string(),
            )?;
        }
        result.map(|()| None)
    }

    async fn fetch_into(
        &self,
        db: &mut AccountRegistry,
        account: &ConnectedAccount,
        version: &mut CredentialVersion,
        trigger: RefreshTrigger,
        lease: &std::fs::File,
    ) -> Result<(), LoginError> {
        let manual = trigger != RefreshTrigger::Scheduled;
        let id = account.id;
        if let Some(link) = db.hub_link(id)? {
            let mut payload = self.mirror_usage(db, account, link, trigger).await?;
            persist_discovered_identity(db, id, account.provider, &mut payload, None, None, None)?;
            return Ok(db.put_snapshot(id, *version, self.clock.now().0, &payload)?);
        }
        let (read_version, bytes) = self.read_credential(id).await?;
        if read_version != *version {
            return Err(ConnectionError::Changed.into());
        }
        use UsageProvider as U;
        let mut discovered_email: Option<Email> = None;
        let mut discovered_identity: Option<String> = None;
        let mut discovered_nickname: Option<String> = None;
        let mut payload = if account.provider == U::Antigravity {
            let http = self.http(account.provider).await?;
            let mut credential = antigravity_direct::Credential::decode(&bytes)?;
            let previous = trigger.previous(db, id)?;
            let now = self.clock.now();
            if let Some(material) = credential.renew_if_due(&http, now).await? {
                *version = self.rotate(id, *version, material, lease).await?;
            }
            let read_result = match credential.read(&http, previous.as_ref(), now).await {
                Ok(snapshot) => snapshot,
                Err(antigravity_direct::ReadError::Failed(error)) => return Err(error),
                Err(antigravity_direct::ReadError::Refused) => {
                    let material = credential.force_renew(&http, now).await?;
                    *version = self.rotate(id, *version, material, lease).await?;
                    match credential.read(&http, previous.as_ref(), now).await {
                        Ok(snapshot) => snapshot,
                        Err(antigravity_direct::ReadError::Refused) => {
                            return Err(ProviderError::Unauthorized.into());
                        }
                        Err(antigravity_direct::ReadError::Failed(error)) => return Err(error),
                    }
                }
            };
            if account.email.is_none() {
                discovered_email = db
                    .identities()?
                    .get(&id)
                    .and_then(|value| Email::parse(value));
                if discovered_email.is_none() {
                    discovered_email =
                        antigravity_direct::identify_email(&http, credential.access_token()).await;
                }
            }
            read_result
        } else if account.provider == U::MiniMax
            && let Some(mut credential) = minimax_connection::Credential::decode(&bytes)
        {
            let http = self.http(account.provider).await?;
            if let Some(rotated) = credential.renew(&http, self.clock.now()).await? {
                *version = self.rotate(id, *version, rotated, lease).await?;
            }
            let previous = trigger.previous(db, id)?;
            credential
                .snapshot(&http, self.clock.now(), previous.as_ref(), manual)
                .await?
        } else if account.provider == U::Kimi
            && let Some(mut credential) = kimi_connection::Credential::decode(&bytes)
        {
            let http = self.http(account.provider).await?;
            let now = self.clock.now();
            let previous = trigger.previous(db, id)?;
            let mut renewed = false;
            let mut prefetched_profile = None;
            if let Some((rotated, profile)) = credential.renew(&http, now).await? {
                *version = self.rotate(id, *version, rotated, lease).await?;
                renewed = true;
                prefetched_profile = profile;
            }
            let force_profile = renewed || account.label == account.provider.display_name();
            let (snap, nickname) = credential
                .snapshot_with_nickname(
                    &http,
                    now,
                    previous.as_ref(),
                    force_profile,
                    prefetched_profile,
                )
                .await?;
            discovered_nickname = nickname;
            snap
        } else if matches!(
            account.provider,
            U::Zai | U::OpenRouter | U::Mimo | U::MiniMax | U::Kimi | U::Boundless
        ) {
            let (method, key) = KeyConnection::decode(core_provider(account.provider)?, &bytes)?;
            let http = self.http(account.provider).await?;
            let previous = trigger.previous(db, id)?;
            let mut payload = method
                .read_using_http(
                    http.clone(),
                    &key,
                    self.clock.now(),
                    previous.as_ref(),
                    manual,
                )
                .await?;
            if account.provider == U::MiniMax
                && let Some(root) = &self.minimax_host
            {
                crate::connected::minimax::attach_host_resets(
                    &http,
                    root,
                    self.clock.now(),
                    previous.as_ref(),
                    manual,
                    &mut payload,
                )
                .await;
            }
            payload
        } else {
            let (payload, oauth_email, oauth_identity) = self
                .refresh_oauth_payload(db, account, version, &bytes, trigger, lease)
                .await?;
            discovered_email = oauth_email;
            discovered_identity = oauth_identity;
            payload
        };
        persist_discovered_identity(
            db,
            id,
            account.provider,
            &mut payload,
            discovered_email,
            discovered_identity,
            discovered_nickname,
        )?;
        db.put_snapshot(id, *version, self.clock.now().0, &payload)?;
        Ok(())
    }

    async fn refresh_oauth_payload(
        &self,
        db: &mut AccountRegistry,
        account: &ConnectedAccount,
        version: &mut CredentialVersion,
        bytes: &SecretBytes,
        trigger: RefreshTrigger,
        lease: &std::fs::File,
    ) -> Result<(Value, Option<Email>, Option<String>), LoginError> {
        use UsageProvider as U;
        let id = account.id;
        let manual = trigger != RefreshTrigger::Scheduled;
        let mut discovered_email: Option<Email> = None;
        let mut discovered_identity: Option<String> = None;
        let http = self
            .account_http_budget(account, self.http(account.provider).await?)
            .await?;
        let (mut tokens, org) = unpack(bytes)?;
        let now = self.clock.now();
        let mut renewed = false;
        if tokens.refresh.is_some()
            && tokens
                .expires_at
                .is_some_and(|at| at.0 <= now.0.saturating_add(300))
        {
            match renew_tokens(&http, account.provider, &tokens, now).await {
                Ok(new) => {
                    discovered_email = new.email.clone();
                    *version = self
                        .rotate(id, *version, pack(&new, org.as_deref())?, lease)
                        .await?;
                    tokens = new;
                    renewed = true;
                }
                Err(LoginError::Grant(GrantError::Provider(ref e)))
                    if !matches!(e, ProviderError::RateLimited { .. })
                        && tokens.expires_at.is_some_and(|at| at.0 > now.0) => {}
                Err(error) => return Err(error),
            }
        }
        let mut prev = trigger.previous(db, id)?;
        if account.email.is_none()
            && matches!(account.provider, U::Claude | U::OpenCode)
            && let Some(obj) = prev.as_mut().and_then(Value::as_object_mut)
        {
            obj.remove("planReadAt");
        }
        let result = crate::quota::read_with_policy(
            account.provider,
            &http,
            &tokens.access,
            org.as_deref(),
            now,
            prev.as_ref(),
            manual,
        )
        .await;
        if account.provider == U::Grok {
            (discovered_email, discovered_identity) = grok_claims_identity(&tokens.access);
        } else if account.provider == U::ChatGpt
            && discovered_email.is_none()
            && account.email.is_none()
        {
            discovered_email = db
                .identities()?
                .get(&id)
                .and_then(|value| value.split_once('/'))
                .and_then(|(_, right)| Email::parse(right));
        }
        let payload = if matches!(result, Err(ProviderError::Unauthorized))
            && !renewed
            && tokens.refresh.is_some()
            && matches!(
                account.provider,
                U::Claude | U::ChatGpt | U::Grok | U::OpenCode
            ) {
            let fresh = renew_tokens(&http, account.provider, &tokens, now).await?;
            if let Some(email) = fresh.email.as_ref() {
                discovered_email = Some(email.clone());
            }
            *version = self
                .rotate(id, *version, pack(&fresh, org.as_deref())?, lease)
                .await?;
            if account.provider == U::Grok {
                (discovered_email, discovered_identity) = grok_claims_identity(&fresh.access);
            }
            crate::quota::read_with_policy(
                account.provider,
                &http,
                &fresh.access,
                org.as_deref(),
                now,
                prev.as_ref(),
                manual,
            )
            .await?
        } else {
            result?
        };
        Ok((payload, discovered_email, discovered_identity))
    }
}

fn grok_claims_identity(access: &Secret) -> (Option<Email>, Option<String>) {
    let Some(claims) = grants::claims(access.expose()) else {
        return (None, None);
    };
    let email = grants::field(&claims, "/email");
    let sub = grants::field(&claims, "/sub");
    (email.as_deref().and_then(Email::parse), sub.or(email))
}

fn persist_discovered_identity(
    db: &mut AccountRegistry,
    id: Uuid,
    provider: UsageProvider,
    payload: &mut Value,
    mut discovered_email: Option<Email>,
    mut discovered_identity: Option<String>,
    mut discovered_nickname: Option<String>,
) -> Result<(), ConnectionError> {
    if let Some(obj) = payload.as_object_mut() {
        if let Some(raw_email) = obj
            .remove("accountEmail")
            .and_then(|v| v.as_str().map(str::to_owned))
        {
            let trimmed = raw_email.trim();
            if !trimmed.is_empty() {
                if provider == UsageProvider::Muse {
                    discovered_identity = Some(format!("muse:{trimmed}"));
                }
                if let Some(parsed) = Email::parse(trimmed) {
                    discovered_email = Some(parsed);
                }
            }
        }
        if let Some(label) = obj
            .remove("label")
            .and_then(|v| v.as_str().map(str::to_owned))
        {
            discovered_nickname.get_or_insert(label);
        }
    }
    if provider.is_provider_email_sourced()
        && let Some(email) = discovered_email.as_ref()
    {
        db.record_provider_email(id, email)?;
    }
    if let Some(nickname) = discovered_nickname.as_deref() {
        db.record_discovered_nickname(id, nickname)?;
    }
    if let Some(identity) = discovered_identity.as_deref() {
        db.update_missing_oauth_identity(id, identity)?;
    }
    Ok(())
}

fn admin_ready_ids(db: &AccountRegistry, ids: &[Uuid]) -> Result<BTreeSet<Uuid>, ConnectionError> {
    let admin_ids = db.admin_key_account_ids()?;
    Ok(db
        .snapshots()?
        .iter()
        .filter_map(|(row, _, value)| {
            let snapshot = value.as_ref()?;
            let has_baseline = snapshot["resources"]["platformCredits"]["baseline_available_minor"]
                .as_f64()
                .is_some();
            (ids.contains(&row.id) && admin_ids.contains(&row.id) && has_baseline).then_some(row.id)
        })
        .collect())
}

fn browser_path(
    database: &Path,
    account: &ConnectedAccount,
    admin_ready: &BTreeSet<Uuid>,
    force_browser: bool,
) -> RefreshPath {
    if !force_browser && admin_ready.contains(&account.id) {
        RefreshPath::AdminApi
    } else if account.provider == UsageProvider::AnthropicPlatform
        || crate::profile_capture::profile_ready(database, account.id)
    {
        RefreshPath::Profile
    } else {
        RefreshPath::Extension
    }
}

pub fn browser_refresh_paths(
    db: &AccountRegistry,
    database: &Path,
    accounts: &[ConnectedAccount],
) -> Result<BTreeMap<Uuid, RefreshPath>, ConnectionError> {
    let browser: Vec<&ConnectedAccount> = accounts
        .iter()
        .filter(|account| account.acquisition == AcquisitionMode::BrowserCapture)
        .collect();
    let ids: Vec<Uuid> = browser.iter().map(|account| account.id).collect();
    let admin_ready = admin_ready_ids(db, &ids)?;
    Ok(browser
        .into_iter()
        .map(|account| {
            (
                account.id,
                browser_path(database, account, &admin_ready, false),
            )
        })
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefreshPath {
    AdminApi,
    Profile,
    Extension,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshTrigger {
    Scheduled,
    Manual,
    Redemption,
}

impl RefreshTrigger {
    fn previous(self, db: &AccountRegistry, id: Uuid) -> Result<Option<Value>, ConnectionError> {
        let mut snapshot = db
            .snapshots()?
            .into_iter()
            .find(|(row, _, _)| row.id == id)
            .and_then(|(_, _, v)| v);
        if self == Self::Redemption
            && let Some(obj) = snapshot.as_mut().and_then(Value::as_object_mut)
        {
            for field in ["resetsReadAt", "secondaryReadAt"] {
                obj.remove(field);
            }
        }
        Ok(snapshot)
    }
}

fn persist_candidate(
    write: &CriticalWrite,
    db: &mut AccountRegistry,
    provider: UsageProvider,
    candidate: Candidate,
    existing: Option<(Uuid, CredentialVersion)>,
    fetched: i64,
) -> Result<Uuid, LoginError> {
    use crate::accounts::{InitialRead, KeptGrant};
    let read = candidate.snapshot;
    let candidate_email = candidate
        .email
        .as_ref()
        .map(|(email, source)| (email, *source));
    if let Some((id, version)) = existing {
        return match read {
            Ok(payload) => {
                db.replace_candidate(
                    write,
                    id,
                    version,
                    &candidate.identity,
                    candidate_email,
                    &candidate.material,
                    Some((fetched, &payload)),
                )?;
                Ok(id)
            }
            Err(error) if provider == UsageProvider::Antigravity => {
                let (kind, retry_after) = error
                    .failure_class()
                    .unwrap_or((FailureKind::Service, None));
                let message = error.to_string();
                db.replace_grant_keeping_reading(
                    write,
                    id,
                    version,
                    KeptGrant {
                        identity: &candidate.identity,
                        email: candidate_email,
                        secret: &candidate.material,
                        now: fetched,
                        kind,
                        retry_after,
                        message: &message,
                    },
                )?;
                Err(error)
            }
            Err(error) => Err(error),
        };
    }
    let initial = match &read {
        Ok(payload) => InitialRead::Snapshot(fetched, payload),
        Err(error) => {
            let (kind, retry_after) = error
                .failure_class()
                .unwrap_or((FailureKind::Service, None));
            InitialRead::Failed {
                at: fetched,
                kind,
                retry_after,
                message: error.to_string(),
            }
        }
    };
    let id = db.add_candidate(
        write,
        provider,
        candidate_email,
        &candidate.label,
        &candidate.identity,
        &candidate.material,
        initial,
    )?;
    if provider == UsageProvider::Antigravity {
        read.map(|_| id)
    } else {
        Ok(id)
    }
}

struct Candidate {
    email: Option<(Email, EmailSource)>,
    label: String,
    identity: CandidateIdentity,
    material: SecretBytes,
    snapshot: Result<Value, LoginError>,
}

fn device_provider(provider: UsageProvider) -> Result<DeviceProvider, LoginError> {
    Ok(match provider {
        UsageProvider::Grok => DeviceProvider::Grok,
        UsageProvider::Muse => DeviceProvider::Muse,
        UsageProvider::OpenCode => DeviceProvider::OpenCode,
        _ => {
            return Err(
                ProviderError::Unsupported("no device authorization for this provider").into(),
            );
        }
    })
}

fn pack(tokens: &Tokens, org: Option<&str>) -> Result<SecretBytes, LoginError> {
    serde_json::to_vec(&(
        tokens.access.expose(),
        tokens.refresh.as_ref().map(Secret::expose),
        tokens.expires_at.map(|t| t.0),
        org,
    ))
    .map(SecretBytes::new)
    .map_err(|_| LoginError::Encoding)
}

fn unpack(bytes: &SecretBytes) -> Result<(Tokens, Option<String>), LoginError> {
    let (access, refresh, expiry, org): (String, Option<String>, Option<i64>, Option<String>) =
        serde_json::from_slice(bytes.expose()).map_err(|_| LoginError::Encoding)?;
    Ok((
        Tokens {
            access: Secret::new(access),
            refresh: refresh.map(Secret::new),
            expires_at: expiry.map(Timestamp),
            email: None,
        },
        org,
    ))
}

impl LoginError {
    fn failure_class(&self) -> Option<(FailureKind, Option<u64>)> {
        let kind = match self {
            Self::Provider(error) | Self::Grant(GrantError::Provider(error)) => match error {
                ProviderError::Unauthorized | ProviderError::Forbidden => {
                    FailureKind::Authentication
                }
                ProviderError::Unsupported(_) => FailureKind::Limitation,
                ProviderError::Denied { reason, .. } if reason == "SERVICE_DISABLED" => {
                    FailureKind::Limitation
                }
                ProviderError::Network(_) => FailureKind::Network,
                ProviderError::RateLimited {
                    retry_after_seconds,
                } => return Some((FailureKind::RateLimited, *retry_after_seconds)),
                _ => FailureKind::Service,
            },
            Self::Store(ConnectionError::MissingCredential)
            | Self::Grant(GrantError::SignInAgain) => FailureKind::Authentication,
            Self::Store(ConnectionError::Oversized) => FailureKind::Service,
            Self::Capture(_) => FailureKind::Parse,
            Self::Bridge {
                code: BridgeFailureCode::RateLimited,
                retry_after_seconds,
            } => return Some((FailureKind::RateLimited, *retry_after_seconds)),
            Self::Bridge {
                code: BridgeFailureCode::StaleObservation,
                ..
            } => return None,
            Self::Bridge { code, .. } => code.kind(),
            Self::Timeout
            | Self::CredentialStoreTimeout
            | Self::Store(ConnectionError::StoreBusy) => FailureKind::Timeout,
            _ => return None,
        };
        Some((kind, None))
    }
}

async fn renew_tokens(
    http: &Http,
    provider: UsageProvider,
    tokens: &Tokens,
    now: Timestamp,
) -> Result<Tokens, LoginError> {
    let refresh = tokens.refresh.as_ref().ok_or(GrantError::SignInAgain)?;
    Ok(match provider {
        UsageProvider::Claude => grants::renew(http, BrowserProvider::Claude, refresh, now).await?,
        UsageProvider::ChatGpt => {
            grants::renew(http, BrowserProvider::ChatGpt, refresh, now).await?
        }
        _ => {
            crate::device_login::renew_device(http, device_provider(provider)?, refresh, now)
                .await?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_credential_store_is_recorded_as_a_timeout_naming_the_keychain() {
        let error = LoginError::from(ConnectionError::StoreBusy);
        assert_eq!(error.failure_class(), Some((FailureKind::Timeout, None)));
        assert!(error.to_string().contains("Keychain"));
    }
}
