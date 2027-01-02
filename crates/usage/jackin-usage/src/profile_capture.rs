// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs::{DirBuilder, symlink_metadata};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jackin_core::{
    ProcessError, ProcessRunner, ProcessSpec, ProcessStatus, ProcessStdin, Program, SecretBytes,
    plain,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::accounts::{ConnectionError, FailureKind, UsageProvider, private};
use crate::browser_capture::extract::{self, CapturedResponse, ExtractOutcome, PageSnapshot};
use crate::onboarding::LoginError;

pub const MAX_CAPTURE_STDOUT_BYTES: usize = 4 * 1024 * 1024;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(60);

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

pub fn profile_exists(database: &Path, account_id: Uuid) -> bool {
    profile_dir(database, account_id).is_ok_and(|path| symlink_metadata(path).is_ok())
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

pub(crate) async fn run_login(
    runner: &dyn ProcessRunner,
    database: &Path,
    account_id: Uuid,
    provider: UsageProvider,
    identity: Option<&str>,
    cancel: &CancellationToken,
) -> Result<(), LoginError> {
    let dir = ensure_private_profile_dir(database, account_id)?;
    let dir_str = dir.to_str().ok_or(ConnectionError::Private)?.to_owned();
    let url = login_url(provider, identity)?;
    let spec = ProcessSpec {
        program: Program::AgentBrowser,
        args: vec![
            "--session".to_owned(),
            format!("login-{account_id}"),
            "--profile".to_owned(),
            dir_str,
            "--headed".to_owned(),
            "open".to_owned(),
            url,
        ],
        cwd: None,
        env: Vec::new(),
        env_remove_prefixes: Vec::new(),
        stdin: ProcessStdin::Null,
        timeout: LOGIN_TIMEOUT,
    };
    let output = runner
        .run(&spec, None, cancel)
        .await
        .map_err(map_process_error)?;
    match output.status {
        ProcessStatus::Exited(0) => Ok(()),
        status => Err(LoginError::Capture(format!(
            "agent-browser login failed ({status}); retry jackin usage login {account_id}"
        ))),
    }
}

fn parse_header_value(entry: &Value, names: &[&str]) -> Option<String> {
    let headers = entry
        .get("requestHeaders")
        .or_else(|| entry.get("request_headers"))
        .or_else(|| entry.get("headers"))
        .and_then(Value::as_object)?;
    headers.iter().find_map(|(key, val)| {
        names
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
            .then(|| val.as_str().map(str::to_owned))
            .flatten()
    })
}

fn parse_captured_responses(requests: &Value) -> Vec<CapturedResponse> {
    let Some(items) = requests.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let url = item.get("url")?.as_str()?.to_owned();
            let status_u64 = item
                .get("status")
                .or_else(|| item.get("responseStatus"))
                .and_then(Value::as_u64)?;
            let status = u16::try_from(status_u64).ok()?;
            let body = item
                .get("body")
                .or_else(|| item.get("responseBody"))
                .and_then(|value| match value {
                    Value::String(text) => Some(text.clone()),
                    other if other.is_object() || other.is_array() => {
                        serde_json::to_string(other).ok()
                    }
                    _ => None,
                })?;
            let request_method = item
                .get("request_method")
                .or_else(|| item.get("method"))
                .and_then(Value::as_str)
                .unwrap_or("GET")
                .to_ascii_uppercase();
            let request_org_header = item
                .get("request_org_header")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| parse_header_value(item, &["openai-organization"]));
            let request_billing_account_id = item
                .get("request_billing_account_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(CapturedResponse {
                url,
                status,
                request_method,
                request_org_header,
                request_billing_account_id,
                body,
            })
        })
        .collect()
}

fn parse_batch_output(stdout: &[u8]) -> Result<(PageSnapshot, Vec<CapturedResponse>), String> {
    if stdout.len() > MAX_CAPTURE_STDOUT_BYTES {
        return Err("browser capture output exceeded 4 MiB".to_owned());
    }
    let rows: Vec<Value> = serde_json::from_slice(stdout)
        .map_err(|_| "browser capture returned malformed JSON".to_owned())?;
    let row_result = |index: usize| -> Result<&Value, String> {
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
    };
    let _open = row_result(0)?;
    let _wait = row_result(1)?;
    let url = row_result(2)?
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "browser capture did not return a page URL".to_owned())?
        .to_owned();
    let text = row_result(3)?
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let requests = row_result(4)?
        .get("requests")
        .ok_or_else(|| "browser capture did not return network requests".to_owned())?;
    let responses = parse_captured_responses(requests);
    Ok((PageSnapshot { url, text }, responses))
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
    let dir = ensure_private_profile_dir(database, account_id)?;
    let dir_str = dir.to_str().ok_or(ConnectionError::Private)?.to_owned();
    let url = login_url(provider, Some(expected_identity))?;
    let batch = json!([
        ["open", url],
        ["wait", "2000"],
        ["get", "url"],
        ["get", "text", "body"],
        ["network", "requests", "--type", "xhr,fetch"],
        ["close"]
    ]);
    let stdin = serde_json::to_vec(&batch)
        .map_err(|_| LoginError::Capture("could not encode browser capture batch".to_owned()))?;
    let spec = ProcessSpec {
        program: Program::AgentBrowser,
        args: vec![
            "--session".to_owned(),
            format!("capture-{account_id}"),
            "--profile".to_owned(),
            dir_str,
            "batch".to_owned(),
            "--json".to_owned(),
            "--omit-command".to_owned(),
        ],
        cwd: None,
        env: Vec::new(),
        env_remove_prefixes: Vec::new(),
        stdin: ProcessStdin::Bytes(SecretBytes::new(stdin)),
        timeout: CAPTURE_TIMEOUT,
    };
    let output = runner
        .run(&spec, None, cancel)
        .await
        .map_err(map_process_error)?;
    if output.status != ProcessStatus::Exited(0) {
        return Ok(CaptureAttempt::Failed {
            kind: FailureKind::Service,
            retry_after: None,
            message: format!(
                "agent-browser capture failed ({}); run jackin usage login {account_id}",
                output.status
            ),
        });
    }
    let (page, responses) = match parse_batch_output(&output.stdout) {
        Ok(parsed) => parsed,
        Err(message) => {
            return Ok(CaptureAttempt::Failed {
                kind: FailureKind::Parse,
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
