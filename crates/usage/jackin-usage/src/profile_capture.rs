// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;
use std::fs::{DirBuilder, File, symlink_metadata};
use std::io::Write as _;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jackin_core::{
    ProcessError, ProcessOutput, ProcessRunner, ProcessSpec, ProcessStatus, ProcessStdin, Program,
    SecretBytes, plain,
};
use rustix::fs::{Mode, OFlags};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::accounts::{ConnectionError, FailureKind, UsageProvider, private};
use crate::browser_capture::extract::{
    self, AuthGate, CapturedResponse, ExtractOutcome, PageSnapshot, detect_auth_or_challenge,
};
use crate::onboarding::LoginError;

pub const MAX_CAPTURE_STDOUT_BYTES: usize = 4 * 1024 * 1024;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(30);
const PAGE_SETTLE_MS: &str = "2000";
const LOGIN_MARKER: &str = "jackin-login-verified";
const CONFIG_FILE: &str = "agent-browser.json";

pub(crate) enum CaptureAttempt {
    Ready(Vec<u8>),
    AuthRequired(String),
    Failed {
        kind: FailureKind,
        retry_after: Option<u64>,
        message: String,
    },
}

pub fn profile_dir(database: &Path, account_id: Uuid) -> Result<PathBuf, ConnectionError> {
    let usage_dir = database
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or(ConnectionError::Private)?;
    Ok(usage_dir
        .join("profiles")
        .join(account_id.hyphenated().to_string()))
}

pub fn profile_ready(database: &Path, account_id: Uuid) -> bool {
    profile_dir(database, account_id).is_ok_and(|path| {
        symlink_metadata(path.join(LOGIN_MARKER)).is_ok_and(|meta| meta.is_file())
    })
}

pub(crate) fn remove_profile_dir(
    usage_dir: &Path,
    account_id: Uuid,
) -> Result<(), ConnectionError> {
    let profiles_root = usage_dir.join("profiles");
    let account_dir = profiles_root.join(account_id.hyphenated().to_string());
    match symlink_metadata(&account_dir) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    private::check_directory(&profiles_root)?;
    private::check_directory(&account_dir)?;
    std::fs::remove_dir_all(account_dir)?;
    Ok(())
}

fn write_private_file(path: &Path, contents: &[u8]) -> Result<(), ConnectionError> {
    let flags =
        OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let fd =
        rustix::fs::open(path, flags, Mode::RUSR | Mode::WUSR).map_err(std::io::Error::from)?;
    File::from(fd).write_all(contents)?;
    Ok(())
}

pub fn ensure_private_profile_dir(
    database: &Path,
    account_id: Uuid,
) -> Result<PathBuf, ConnectionError> {
    let usage_dir = database
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or(ConnectionError::Private)?;
    if symlink_metadata(usage_dir).is_err() {
        private::directory(usage_dir)?;
    } else {
        private::check_directory(usage_dir)?;
    }
    let profiles_root = usage_dir.join("profiles");
    ensure_single_private_dir(&profiles_root)?;
    let account_dir = profiles_root.join(account_id.hyphenated().to_string());
    ensure_single_private_dir(&account_dir)?;
    Ok(account_dir)
}

fn ensure_single_private_dir(path: &Path) -> Result<(), ConnectionError> {
    match symlink_metadata(path) {
        Ok(_) => private::check_directory(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => private::check_directory(path),
                Err(create_err) if create_err.kind() == std::io::ErrorKind::AlreadyExists => {
                    private::check_directory(path)
                }
                Err(create_err) => Err(create_err.into()),
            }
        }
        Err(error) => Err(error.into()),
    }
}

pub fn login_url(provider: UsageProvider, identity: Option<&str>) -> Result<String, LoginError> {
    match provider {
        UsageProvider::AnthropicPlatform => {
            Ok("https://platform.claude.com/settings/billing".to_owned())
        }
        UsageProvider::OpenAiPlatform => {
            Ok("https://platform.openai.com/settings/organization/billing/overview".to_owned())
        }
        UsageProvider::GoogleCloudBilling => Ok(match identity.map(str::trim) {
            Some(id) if !id.is_empty() => {
                format!("https://console.cloud.google.com/billing/{id}")
            }
            _ => "https://console.cloud.google.com/billing".to_owned(),
        }),
        _ => Err(LoginError::Provider(
            jackin_usage_provider_core::ProviderError::Unsupported(
                "browser profile login is only supported for browser-capture accounts",
            ),
        )),
    }
}

pub(crate) fn map_process_error(error: ProcessError) -> LoginError {
    match error {
        ProcessError::Cancelled { .. } => LoginError::Cancelled,
        ProcessError::Timeout { .. } => LoginError::Timeout,
        ProcessError::Spawn { message, .. } => {
            LoginError::Capture(format!("could not run agent-browser: {}", plain(message)))
        }
        other => LoginError::Capture(other.to_string()),
    }
}

struct Session<'a> {
    runner: &'a dyn ProcessRunner,
    account_id: Uuid,
    profile: String,
    config: String,
    headed: bool,
}

impl<'a> Session<'a> {
    fn new(
        runner: &'a dyn ProcessRunner,
        database: &Path,
        account_id: Uuid,
        headed: bool,
    ) -> Result<Self, ConnectionError> {
        let dir = ensure_private_profile_dir(database, account_id)?;
        let config = dir
            .parent()
            .ok_or(ConnectionError::Private)?
            .join(CONFIG_FILE);
        write_private_file(&config, b"{}")?;
        Ok(Self {
            runner,
            account_id,
            profile: dir.to_str().ok_or(ConnectionError::Private)?.to_owned(),
            config: config.to_str().ok_or(ConnectionError::Private)?.to_owned(),
            headed,
        })
    }

    async fn run(
        &self,
        command: &[&str],
        stdin: ProcessStdin,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ProcessOutput, ProcessError> {
        let mut args = vec![
            "--config".to_owned(),
            self.config.clone(),
            "--no-auto-connect".to_owned(),
            "--session".to_owned(),
            format!("jackin-usage-{}", self.account_id),
            "--profile".to_owned(),
            self.profile.clone(),
        ];
        if self.headed {
            args.push("--headed".to_owned());
        }
        args.extend(command.iter().map(|arg| (*arg).to_owned()));
        let spec = ProcessSpec {
            program: Program::AgentBrowser,
            args,
            cwd: None,
            env: Vec::new(),
            env_remove_prefixes: vec!["AGENT_BROWSER_".to_owned()],
            stdin,
            timeout,
        };
        self.runner.run(&spec, None, cancel).await
    }

    async fn batch(
        &self,
        commands: &[Value],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ProcessOutput, LoginError> {
        let stdin = serde_json::to_vec(commands)
            .map_err(|_| LoginError::Capture("could not encode browser batch".to_owned()))?;
        self.run(
            &["batch", "--json", "--omit-command"],
            ProcessStdin::Bytes(SecretBytes::new(stdin)),
            timeout,
            cancel,
        )
        .await
        .map_err(map_process_error)
    }

    async fn close(&self) {
        let _closed = self
            .run(
                &["close"],
                ProcessStdin::Null,
                CLOSE_TIMEOUT,
                &CancellationToken::new(),
            )
            .await;
    }
}

pub(crate) async fn run_login(
    runner: &dyn ProcessRunner,
    database: &Path,
    account_id: Uuid,
    provider: UsageProvider,
    identity: Option<&str>,
    signed_in: impl Future<Output = bool> + Send,
    cancel: &CancellationToken,
) -> Result<(), LoginError> {
    let url = login_url(provider, identity)?;
    let session = Session::new(runner, database, account_id, true)?;
    let result = async {
        let output = session
            .run(&["open", &url], ProcessStdin::Null, LOGIN_TIMEOUT, cancel)
            .await
            .map_err(map_process_error)?;
        if output.status != ProcessStatus::Exited(0) {
            return Err(LoginError::Capture(format!(
                "agent-browser login failed ({}); retry jackin usage login {account_id}",
                output.status
            )));
        }
        let confirmed = tokio::select! {
            biased;
            () = cancel.cancelled() => false,
            confirmed = signed_in => confirmed,
        };
        if !confirmed {
            return Err(LoginError::Cancelled);
        }
        verify_login(&session, &url, account_id, cancel).await
    }
    .await;
    session.close().await;
    result?;
    let marker = profile_dir(database, account_id)?.join(LOGIN_MARKER);
    write_private_file(&marker, b"")?;
    Ok(())
}

async fn verify_login(
    session: &Session<'_>,
    url: &str,
    account_id: Uuid,
    cancel: &CancellationToken,
) -> Result<(), LoginError> {
    let output = session
        .batch(
            &[
                json!(["open", url]),
                json!(["wait", PAGE_SETTLE_MS]),
                json!(["get", "url"]),
                json!(["get", "text", "body"]),
            ],
            CAPTURE_TIMEOUT,
            cancel,
        )
        .await?;
    let rows = batch_rows(&output.stdout).map_err(LoginError::Capture)?;
    let page = page_snapshot(&rows).map_err(LoginError::Capture)?;
    let host = |url: &str| {
        Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
    };
    if detect_auth_or_challenge(&page) != AuthGate::Clear || host(&page.url) != host(url) {
        return Err(LoginError::Capture(format!(
            "sign-in was not completed; retry jackin usage login {account_id}"
        )));
    }
    Ok(())
}

fn batch_rows(stdout: &[u8]) -> Result<Vec<Value>, String> {
    if stdout.len() > MAX_CAPTURE_STDOUT_BYTES {
        return Err("browser capture output exceeded 4 MiB".to_owned());
    }
    let rows: Vec<Value> = serde_json::from_slice(stdout)
        .map_err(|_| "browser capture returned malformed JSON".to_owned())?;
    let profile_ignored = rows.iter().any(|row| {
        row["result"]["lifecycle"]["settings"]["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|change| change["option"] == "profile" && change["effect"] == "ignored")
    });
    if profile_ignored {
        return Err("agent-browser ignored the isolated profile".to_owned());
    }
    Ok(rows)
}

fn row_result(rows: &[Value], index: usize) -> Result<&Value, String> {
    let entry = rows
        .iter()
        .find(|item| item.get("index").and_then(Value::as_u64) == Some(index as u64))
        .or_else(|| rows.get(index))
        .ok_or_else(|| format!("browser capture output is missing step {index}"))?;
    if entry.get("success").and_then(Value::as_bool) != Some(true) {
        let err = entry
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("command failed");
        return Err(format!(
            "browser capture step {index} failed: {}",
            plain(err)
        ));
    }
    entry
        .get("result")
        .ok_or_else(|| format!("browser capture step {index} has no result"))
}

fn page_snapshot(rows: &[Value]) -> Result<PageSnapshot, String> {
    row_result(rows, 0)?;
    row_result(rows, 1)?;
    let url = row_result(rows, 2)?
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "browser capture did not return a page URL".to_owned())?
        .to_owned();
    let text = row_result(rows, 3)?
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(PageSnapshot { url, text })
}

fn endpoint_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

fn billing_request_ids(rows: &[Value], provider: UsageProvider) -> Result<Vec<String>, String> {
    let requests = row_result(rows, 4)?
        .get("requests")
        .and_then(Value::as_array)
        .ok_or_else(|| "browser capture did not return network requests".to_owned())?;
    Ok(requests
        .iter()
        .filter(|item| {
            let url = item["url"].as_str().and_then(endpoint_url);
            url.zip(item["method"].as_str())
                .is_some_and(|(url, method)| extract::is_billing_endpoint(provider, &url, method))
        })
        .filter_map(|item| item["requestId"].as_str().map(str::to_owned))
        .collect())
}

fn organization_evidence(rows: &[Value]) -> Vec<CapturedResponse> {
    row_result(rows, 4)
        .ok()
        .and_then(|result| result["requests"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let url = item["url"].as_str().and_then(endpoint_url)?;
            let method = item["method"].as_str()?;
            if !extract::is_organization_request(&url)
                || extract::is_billing_endpoint(UsageProvider::AnthropicPlatform, &url, method)
            {
                return None;
            }
            Some(CapturedResponse {
                status: u16::try_from(item["status"].as_u64()?).ok()?,
                request_method: method.to_ascii_uppercase(),
                request_org_header: None,
                request_billing_account_id: None,
                body: String::new(),
                url,
            })
        })
        .collect()
}

fn parse_header_value(detail: &Value, name: &str) -> Option<String> {
    detail["headers"]
        .as_object()?
        .iter()
        .find_map(|(key, value)| {
            key.eq_ignore_ascii_case(name)
                .then(|| value.as_str().map(str::to_owned))
                .flatten()
        })
}

fn billing_account_id(candidate: &str) -> Option<String> {
    let id = candidate
        .strip_prefix("billingAccounts/")
        .unwrap_or(candidate);
    let id = id.split_once(':').map_or(id, |(id, _)| id);
    let groups: Vec<_> = id.split('-').collect();
    (groups.len() == 3
        && groups
            .iter()
            .all(|group| group.len() == 6 && group.bytes().all(|b| b.is_ascii_alphanumeric())))
    .then(|| id.to_ascii_uppercase())
}

fn collect_billing_ids(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields {
                if matches!(
                    key.as_str(),
                    "billingAccount"
                        | "billingAccountId"
                        | "billingAccountName"
                        | "billing_account"
                        | "billing_account_id"
                        | "billing_account_name"
                        | "name"
                        | "accountId"
                        | "account_id"
                ) && let Some(id) = field.as_str().and_then(billing_account_id)
                {
                    found.insert(id);
                }
                collect_billing_ids(field, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_billing_ids(item, found);
            }
        }
        _ => {}
    }
}

fn request_billing_account_id(url: &str, detail: &Value, expected: &str) -> Option<String> {
    let mut found = BTreeSet::new();
    if let Ok(url) = Url::parse(url) {
        let mut previous = "";
        for segment in url.path().split('/') {
            if matches!(previous, "billing" | "billingAccounts")
                && let Some(id) = billing_account_id(segment)
            {
                found.insert(id);
            }
            previous = segment;
        }
    }
    if let Some(body) = detail["postData"]
        .as_str()
        .and_then(|body| serde_json::from_str::<Value>(body).ok())
    {
        collect_billing_ids(&body, &mut found);
    }
    found
        .iter()
        .find(|id| *id != expected)
        .or_else(|| found.first())
        .cloned()
}

fn captured_response(detail: &Value, expected_identity: &str) -> Option<CapturedResponse> {
    let url = endpoint_url(detail["url"].as_str()?)?;
    let status = u16::try_from(detail["status"].as_u64()?).ok()?;
    let body = match detail["responseBody"].as_str() {
        Some(body) => body
            .trim_start()
            .strip_prefix(")]}'")
            .unwrap_or(body)
            .trim_start()
            .to_owned(),
        None if (200..300).contains(&status) => return None,
        None => String::new(),
    };
    Some(CapturedResponse {
        request_billing_account_id: request_billing_account_id(&url, detail, expected_identity),
        request_org_header: parse_header_value(detail, "openai-organization"),
        request_method: detail["method"].as_str()?.to_ascii_uppercase(),
        url,
        status,
        body,
    })
}

async fn collect_page(
    session: &Session<'_>,
    url: &str,
    provider: UsageProvider,
    expected_identity: &str,
    cancel: &CancellationToken,
) -> Result<Result<(PageSnapshot, Vec<CapturedResponse>), (FailureKind, String)>, LoginError> {
    let output = session
        .batch(
            &[
                json!(["open", url]),
                json!(["wait", PAGE_SETTLE_MS]),
                json!(["get", "url"]),
                json!(["get", "text", "body"]),
                json!(["network", "requests", "--type", "xhr,fetch"]),
            ],
            CAPTURE_TIMEOUT,
            cancel,
        )
        .await?;
    let failed = |status| {
        (
            FailureKind::Service,
            format!(
                "agent-browser capture failed ({status}); run jackin usage login {}",
                session.account_id
            ),
        )
    };
    if output.status != ProcessStatus::Exited(0) {
        return Ok(Err(failed(output.status)));
    }
    let listed = batch_rows(&output.stdout).and_then(|rows| {
        let evidence = if provider == UsageProvider::AnthropicPlatform {
            organization_evidence(&rows)
        } else {
            Vec::new()
        };
        Ok((
            page_snapshot(&rows)?,
            billing_request_ids(&rows, provider)?,
            evidence,
        ))
    });
    let (page, ids, mut responses) = match listed {
        Ok(listed) => listed,
        Err(message) => return Ok(Err((FailureKind::Parse, message))),
    };
    if ids.is_empty() {
        return Ok(Ok((page, responses)));
    }
    let commands: Vec<Value> = ids
        .iter()
        .map(|id| json!(["network", "request", id]))
        .collect();
    let output = session.batch(&commands, CAPTURE_TIMEOUT, cancel).await?;
    Ok(match batch_rows(&output.stdout) {
        Ok(rows) => {
            responses.extend(
                (0..ids.len())
                    .filter_map(|index| row_result(&rows, index).ok())
                    .filter_map(|detail| captured_response(detail, expected_identity)),
            );
            Ok((page, responses))
        }
        Err(_) if output.status != ProcessStatus::Exited(0) => Err(failed(output.status)),
        Err(message) => Err((FailureKind::Parse, message)),
    })
}

pub(crate) async fn capture(
    runner: &dyn ProcessRunner,
    database: &Path,
    account_id: Uuid,
    provider: UsageProvider,
    expected_identity: &str,
    now: i64,
    cancel: &CancellationToken,
) -> Result<CaptureAttempt, LoginError> {
    let url = login_url(provider, Some(expected_identity))?;
    let session = Session::new(runner, database, account_id, false)?;
    let collected = collect_page(&session, &url, provider, expected_identity, cancel).await;
    session.close().await;
    let (page, responses) = match collected? {
        Ok(collected) => collected,
        Err((kind, message)) => {
            return Ok(CaptureAttempt::Failed {
                kind,
                retry_after: None,
                message,
            });
        }
    };
    let outcome = match provider {
        UsageProvider::AnthropicPlatform => {
            extract::extract_anthropic_platform(expected_identity, &page, &responses, now)
        }
        UsageProvider::OpenAiPlatform => {
            extract::extract_openai_platform(expected_identity, &page, &responses, now)
        }
        UsageProvider::GoogleCloudBilling => {
            extract::extract_google_cloud_billing(expected_identity, &page, &responses, now)
        }
        _ => ExtractOutcome::Pending,
    };
    Ok(match outcome {
        ExtractOutcome::Ready(bytes) => CaptureAttempt::Ready(bytes),
        ExtractOutcome::AuthRequired(message) => {
            CaptureAttempt::AuthRequired(format!("{message}; run jackin usage login {account_id}"))
        }
        ExtractOutcome::IdentityMismatch { observed } => CaptureAttempt::Failed {
            kind: FailureKind::Authentication,
            retry_after: None,
            message: format!(
                "browser session is signed into organization {observed}, expected {expected_identity}; run jackin usage login {account_id}"
            ),
        },
        ExtractOutcome::RequestFailed { status: 429 } => CaptureAttempt::Failed {
            kind: FailureKind::RateLimited,
            retry_after: None,
            message: "billing provider rate-limited browser capture (HTTP 429)".to_owned(),
        },
        ExtractOutcome::RequestFailed {
            status: status @ (401 | 403),
        } => CaptureAttempt::Failed {
            kind: FailureKind::Authentication,
            retry_after: None,
            message: format!(
                "billing request refused (HTTP {status}); run jackin usage login {account_id}"
            ),
        },
        ExtractOutcome::RequestFailed { status } => CaptureAttempt::Failed {
            kind: FailureKind::Service,
            retry_after: None,
            message: format!("billing request failed (HTTP {status})"),
        },
        ExtractOutcome::ParseError(message) => CaptureAttempt::Failed {
            kind: FailureKind::Parse,
            retry_after: None,
            message,
        },
        ExtractOutcome::Pending => CaptureAttempt::Failed {
            kind: FailureKind::Limitation,
            retry_after: None,
            message: format!(
                "billing page did not expose balance data; run jackin usage login {account_id}"
            ),
        },
    })
}
