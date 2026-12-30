// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs::{self, DirBuilder, File};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use jackin_testkit::TestResult;
use jackin_usage::accounts::{
    AccountRegistry, DATABASE_PATH, FailureKind, UsageProvider, system_vault,
};
use jackin_usage::browser_bridge::{
    BridgeFailureCode, BridgeTarget, BridgeTargetResult, BridgeTargetStatus, BridgeToExtension,
    BridgeUdsRequest, BridgeUdsResponse, install_native_messaging_hosts, read_frame, write_frame,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use uuid::Uuid;

use super::support::Failure;
use super::usage_capture::ConnectedExtension;

const PROTOCOL_VERSION: u32 = 2;
const OBSERVED_SECOND: i64 = 1_767_225_600;

struct BridgeFixture {
    root: TempDir,
    config: PathBuf,
    runtime: Option<PathBuf>,
}

impl BridgeFixture {
    fn new() -> Result<Self, Failure> {
        let root = tempfile::tempdir_in("/tmp")?;
        let config = root.path().join("config");
        let runtime = root.path().join("runtime");
        DirBuilder::new().mode(0o700).create(&runtime)?;
        Ok(Self {
            root,
            config,
            runtime: Some(runtime),
        })
    }

    fn database(&self) -> PathBuf {
        self.config.join("jackin").join(DATABASE_PATH)
    }

    async fn connect(&self, database: &Path) -> Result<ConnectedExtension, Failure> {
        let mut extension =
            ConnectedExtension::spawn(database, self.root.path(), self.runtime.as_deref())?;
        extension.hello(PROTOCOL_VERSION).await?;
        let ack = extension.receive_value().await?;
        assert_eq!(ack["type"], "hello_ack");
        assert_eq!(ack["protocol_version"], PROTOCOL_VERSION);
        assert!(ack.get("targets").is_none());
        assert_eq!(
            ack,
            json!({"type": "hello_ack", "protocol_version": PROTOCOL_VERSION})
        );
        Ok(extension)
    }

    async fn refresh(&self, config: &Path) -> Result<(Output, Value), Failure> {
        let mut command = Command::new("/usr/bin/env");
        command
            .arg(env!("CARGO_BIN_EXE_jackin"))
            .args(["usage", "refresh", "--json"])
            .env_clear()
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", config)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if let Some(runtime) = &self.runtime {
            command.env("XDG_RUNTIME_DIR", runtime);
        }
        let output = command.output().await?;
        let report = serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "invalid refresh output ({error}): {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
        Ok((output, report))
    }
}

struct FallbackSocketDirectory(PathBuf);

impl Drop for FallbackSocketDirectory {
    fn drop(&mut self) {
        if let Ok(token) = fs::read_to_string(&self.0)
            && let Some(id) = token.strip_prefix("jbb-")
            && id.len() == 22
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            let _removed = fs::remove_dir_all(Path::new("/tmp").join(token));
        }
    }
}

fn registry(database: &Path) -> Result<AccountRegistry, Failure> {
    Ok(AccountRegistry::with_vault(database, system_vault())?)
}

fn add_accounts(database: &Path, accounts: &[(UsageProvider, &str)]) -> Result<Vec<Uuid>, Failure> {
    let mut db = registry(database)?;
    accounts
        .iter()
        .map(|&(provider, identity)| {
            Ok(db.add_browser_snapshot_account(provider, None, identity, identity)?)
        })
        .collect()
}

fn outcome(report: &Value, id: Uuid) -> Result<&Value, Failure> {
    let id = json!(id);
    let row = report["accounts"]
        .as_array()
        .ok_or("missing refresh accounts")?
        .iter()
        .find(|row| row["account"]["id"] == id)
        .ok_or_else(|| format!("missing refresh result for {id}"))?;
    Ok(&row["outcome"])
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn hold_lease(database: &Path, id: Uuid) -> Result<File, Failure> {
    let lock = File::create_new(database.with_file_name(format!("renew-{id}.lock")))?;
    lock.set_permissions(fs::Permissions::from_mode(0o600))?;
    lock.lock()?;
    Ok(lock)
}

async fn refresh_request(
    extension: &mut ConnectedExtension,
) -> Result<(String, Vec<BridgeTarget>), Failure> {
    match extension.receive().await? {
        BridgeToExtension::Refresh {
            request_id,
            targets,
        } => Ok((request_id, targets)),
        message => Err(format!("expected a refresh request, received {message:?}").into()),
    }
}

async fn refresh_done(
    extension: &mut ConnectedExtension,
    request_id: &str,
    results: &[BridgeTargetResult],
) -> TestResult {
    extension
        .send(&json!({
            "type": "refresh_done",
            "request_id": request_id,
            "results": results,
        }))
        .await
}

fn target_result(account_id: Uuid, status: BridgeTargetStatus) -> BridgeTargetResult {
    BridgeTargetResult {
        account_id,
        status,
        code: None,
        retry_after_seconds: None,
    }
}

fn failed_target(account_id: Uuid, code: BridgeFailureCode) -> BridgeTargetResult {
    BridgeTargetResult {
        account_id,
        status: BridgeTargetStatus::Error,
        code: Some(code),
        retry_after_seconds: None,
    }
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
        "observed_at_ms": at,
        "page": {"url": "https://platform.openai.com/settings/organization/billing/overview"},
        "responses": [
            {
                "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                "status": 200,
                "request_org_header": evidence_org,
                "request_method": "GET",
                "body": json!({"total_available": balance, "grants": [], "headers": {"cookie": "fixture-cookie"}}).to_string(),
            },
            {
                "url": "https://api.openai.com/v1/dashboard/data_sharing/status",
                "status": 200,
                "request_org_header": evidence_org,
                "request_method": "GET",
                "body": json!({"state": "eligible", "detail": "Bearer fixture-bearer observer@example.invalid", "unit": "observer@example.invalid", "value": 100}).to_string(),
            },
        ],
    })
}

fn gcp_capture(identity: &str, at: i64) -> Value {
    json!({
        "type": "capture",
        "provider": "google-cloud-billing",
        "identity": identity,
        "observed_at_ms": at,
        "page": {"url": format!("https://console.cloud.google.com/billing/{identity}/credits")},
        "responses": [{
            "url": format!("https://console.cloud.google.com/m/billing/{identity}/credits"),
            "status": 200,
            "request_method": "GET",
            "request_billing_account_id": identity,
            "body": json!({
                "billingAccountIds": [identity],
                "remainingAmount": {"currencyCode": "USD", "units": 123, "nanos": 500_000_000},
            }).to_string(),
        }],
    })
}

#[tokio::test]
async fn passive_capture_verifies_identity_and_keeps_only_snapshot_data() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(
        &database,
        &[
            (UsageProvider::OpenAiPlatform, "org-alpha"),
            (UsageProvider::OpenAiPlatform, "org-beta"),
            (UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901"),
        ],
    )?;
    let mut browser = fixture.connect(&database).await?;

    let observed = OBSERVED_SECOND * 1000;
    browser
        .send(&openai_capture(None, None, "org-alpha", observed, 10))
        .await?;
    browser
        .send(&openai_capture(
            None,
            Some("org-beta"),
            "org-alpha",
            observed + 1,
            99,
        ))
        .await?;
    let mut conflicting = openai_capture(None, Some("org-beta"), "org-beta", observed + 1, 99);
    conflicting["responses"][0]["body"] =
        json!(json!({"org_id": "org-alpha", "total_available": 99}).to_string());
    browser.send(&conflicting).await?;
    browser
        .send(&openai_capture(
            None,
            Some("org-beta"),
            "org-beta",
            OBSERVED_SECOND,
            99,
        ))
        .await?;
    browser
        .send(&openai_capture(None, None, "org-alpha", observed - 1, 50))
        .await?;
    browser
        .send(&gcp_capture("012345-ABCDEF-678901", observed))
        .await?;
    browser.finish().await?;

    let db = registry(&database)?;
    let snapshots = db.snapshots()?;
    assert_eq!(snapshots[0].0.id, ids[0]);
    assert_eq!(snapshots[0].1, Some(OBSERVED_SECOND));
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
        assert!(db.failure(id)?.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn capture_merges_unverified_expiry_at_the_captured_time() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(
        &database,
        &[(UsageProvider::GoogleCloudBilling, "012345-ABCDEF-678901")],
    )?;
    let deadline = OBSERVED_SECOND + 100_000;
    let db = registry(&database)?;
    let version = db.version(ids[0])?;
    db.put_snapshot(
        ids[0],
        version,
        OBSERVED_SECOND - 50,
        &json!({
            "identity": "012345-ABCDEF-678901",
            "captured_at": OBSERVED_SECOND - 50,
            "resources": {
                "cloudCredits": {
                    "kind": "balance",
                    "unit": "usd",
                    "exponent": 2,
                    "available": 1000.0,
                    "expires_at": deadline,
                    "captured_at": OBSERVED_SECOND - 50
                }
            }
        }),
    )?;
    drop(db);
    let mut browser = fixture.connect(&database).await?;
    browser
        .send(&gcp_capture("012345-ABCDEF-678901", OBSERVED_SECOND * 1000))
        .await?;
    browser.finish().await?;
    let db = registry(&database)?;
    let snapshots = db.snapshots()?;
    let saved = snapshots[0].2.as_ref().ok_or("missing snapshot")?;
    let wallet = &saved["resources"]["cloudCredits"];
    assert_eq!(wallet["expires_at"], deadline);
    assert_eq!(wallet["amount_at_risk_verified"], false);
    Ok(())
}

#[tokio::test]
async fn active_refresh_discovers_the_host_for_a_deep_database_path() -> TestResult {
    let mut fixture = BridgeFixture::new()?;
    fixture.config = fixture.root.path().join("nested".repeat(18));
    fixture.runtime = None;
    let database = fixture.database();
    assert!(database.as_os_str().as_bytes().len() > 120);
    let ids = add_accounts(&database, &[(UsageProvider::OpenAiPlatform, "org-alpha")])?;
    let id = database_id(&database, fixture.root.path())?;
    let token = database
        .with_file_name("browser-bridge")
        .join("hosts")
        .join(id)
        .join("socket-dir");
    let _cleanup = FallbackSocketDirectory(token);
    let alias = fixture.root.path().join("database-alias");
    symlink(&fixture.config, &alias)?;

    let (output, disconnected) = fixture.refresh(&alias).await?;
    assert_success(&output);
    assert_eq!(
        outcome(&disconnected, ids[0])?,
        &json!({"state": "skipped", "reason": "browser_not_connected"})
    );

    let mut browser = fixture.connect(&database).await?;
    let extension = async {
        let (id, _) = refresh_request(&mut browser).await?;
        browser
            .send(&openai_capture(
                Some(&id),
                Some("org-alpha"),
                "org-alpha",
                OBSERVED_SECOND * 1000,
                25,
            ))
            .await?;
        refresh_done(
            &mut browser,
            &id,
            &[target_result(ids[0], BridgeTargetStatus::Captured)],
        )
        .await
    };
    let ((output, report), ()) = tokio::try_join!(fixture.refresh(&alias), extension)?;
    assert_success(&output);
    assert_eq!(outcome(&report, ids[0])?, &json!({"state": "ok"}));
    let snapshots = registry(&database)?.snapshots()?;
    let saved = snapshots[0].2.as_ref().ok_or("missing snapshot")?;
    assert_eq!(saved["resources"]["platformCredits"]["available"], 2500.0);
    browser.finish().await
}

#[tokio::test]
async fn active_refresh_waits_for_storage_and_aggregates_multiple_bridges() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(
        &database,
        &[
            (UsageProvider::OpenAiPlatform, "org-alpha"),
            (UsageProvider::OpenAiPlatform, "org-beta"),
            (UsageProvider::OpenAiPlatform, "org-gamma"),
        ],
    )?;
    let (output, disconnected) = fixture.refresh(&fixture.config).await?;
    assert_success(&output);
    for &id in &ids {
        assert_eq!(
            outcome(&disconnected, id)?,
            &json!({"state": "skipped", "reason": "browser_not_connected"})
        );
    }

    let mut chrome = fixture.connect(&database).await?;
    let mut second_profile = fixture.connect(&database).await?;
    let extension = async {
        let (first_id, first_targets) = refresh_request(&mut chrome).await?;
        let (second_id, second_targets) = refresh_request(&mut second_profile).await?;
        assert_eq!(first_targets, second_targets);
        assert_ne!(Uuid::parse_str(&first_id)?, Uuid::parse_str(&second_id)?);
        refresh_done(
            &mut second_profile,
            &second_id,
            &[
                failed_target(ids[0], BridgeFailureCode::Network),
                target_result(ids[1], BridgeTargetStatus::NotSignedIn),
                target_result(ids[2], BridgeTargetStatus::NotSignedIn),
                target_result(Uuid::new_v4(), BridgeTargetStatus::Captured),
            ],
        )
        .await?;
        chrome
            .send(&openai_capture(
                Some(&first_id),
                Some("org-alpha"),
                "org-alpha",
                OBSERVED_SECOND * 1000,
                30,
            ))
            .await?;
        refresh_done(
            &mut chrome,
            &first_id,
            &[
                target_result(ids[0], BridgeTargetStatus::Captured),
                target_result(ids[1], BridgeTargetStatus::NotSignedIn),
                failed_target(ids[2], BridgeFailureCode::Parse),
            ],
        )
        .await
    };
    let ((output, report), ()) = tokio::try_join!(fixture.refresh(&fixture.config), extension)?;
    assert!(!output.status.success());
    assert_eq!(
        report["accounts"]
            .as_array()
            .ok_or("missing refresh accounts")?
            .len(),
        3
    );
    assert_eq!(outcome(&report, ids[0])?, &json!({"state": "ok"}));
    assert_eq!(
        outcome(&report, ids[1])?,
        &json!({"state": "skipped", "reason": "browser_sign_in_required"})
    );
    let failed = outcome(&report, ids[2])?;
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["message"], BridgeFailureCode::Parse.to_string());

    let db = registry(&database)?;
    let snapshots = db.snapshots()?;
    let saved = snapshots[0]
        .2
        .as_ref()
        .ok_or("snapshot not available after refresh")?;
    assert_eq!(saved["resources"]["platformCredits"]["available"], 3000.0);
    assert!(snapshots[1].2.is_none() && snapshots[2].2.is_none());
    for &id in &ids[..2] {
        assert!(db.failure(id)?.is_none());
    }
    let failure = db.failure(ids[2])?.ok_or("missing browser failure")?;
    assert_eq!(failure.kind, FailureKind::Parse);
    assert_eq!(failure.message, BridgeFailureCode::Parse.to_string());
    chrome.finish().await?;
    second_profile.finish().await
}

#[tokio::test]
async fn active_refresh_rejects_a_capture_older_than_the_stored_snapshot() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(&database, &[(UsageProvider::OpenAiPlatform, "org-alpha")])?;
    let seeded_at = OBSERVED_SECOND * 1000 + 500;
    let mut seed = fixture.connect(&database).await?;
    seed.send(&openai_capture(None, None, "org-alpha", seeded_at, 20))
        .await?;
    seed.finish().await?;

    let mut browser = fixture.connect(&database).await?;
    for (at, credits) in [(seeded_at - 1, 50), (seeded_at + 1, 30)] {
        let extension = async {
            let (id, _) = refresh_request(&mut browser).await?;
            browser
                .send(&openai_capture(
                    Some(&id),
                    Some("org-alpha"),
                    "org-alpha",
                    at,
                    credits,
                ))
                .await?;
            refresh_done(
                &mut browser,
                &id,
                &[target_result(ids[0], BridgeTargetStatus::Captured)],
            )
            .await
        };
        let ((output, report), ()) = tokio::try_join!(fixture.refresh(&fixture.config), extension)?;
        let snapshots = registry(&database)?.snapshots()?;
        let stored = snapshots[0].2.as_ref().ok_or("missing snapshot")?;
        assert_eq!(snapshots[0].1, Some(OBSERVED_SECOND));
        if at < seeded_at {
            assert!(!output.status.success());
            let failed = outcome(&report, ids[0])?;
            assert_eq!(failed["state"], "failed");
            assert_eq!(
                failed["message"],
                BridgeFailureCode::StaleObservation.to_string()
            );
            assert_eq!(stored["observed_at_ms"], seeded_at);
            assert_eq!(stored["resources"]["platformCredits"]["available"], 2000.0);
        } else {
            assert_success(&output);
            assert_eq!(outcome(&report, ids[0])?, &json!({"state": "ok"}));
            assert_eq!(stored["observed_at_ms"], at);
            assert_eq!(stored["resources"]["platformCredits"]["available"], 3000.0);
        }
    }
    browser.finish().await
}

async fn request_refresh(
    socket: &Path,
    database_id: &str,
    account_id: Uuid,
) -> Result<UnixStream, Failure> {
    let request = BridgeUdsRequest::Refresh {
        database_id: database_id.to_owned(),
        request_id: Uuid::new_v4().to_string(),
        targets: vec![BridgeTarget {
            account_id,
            provider: UsageProvider::OpenAiPlatform,
            identity: "org-alpha".to_owned(),
        }],
    };
    let mut stream = UnixStream::connect(socket).await?;
    write_frame(&mut stream, &serde_json::to_string(&request)?).await?;
    Ok(stream)
}

async fn refresh_result(stream: &mut UnixStream) -> Result<Vec<BridgeTargetResult>, Failure> {
    let frame = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
        .await??
        .ok_or("missing refresh response")?;
    let BridgeUdsResponse::RefreshDone { results, .. } = serde_json::from_str(&frame)?;
    Ok(results)
}

#[tokio::test]
async fn sibling_databases_use_distinct_sockets_and_reject_cross_database_requests() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let first = fixture.database();
    let second = first.with_file_name("other.sqlite3");
    let first_ids = add_accounts(&first, &[(UsageProvider::OpenAiPlatform, "org-alpha")])?;
    let second_ids = add_accounts(&second, &[(UsageProvider::OpenAiPlatform, "org-alpha")])?;
    let first_id = database_id(&first, fixture.root.path())?;
    let second_id = database_id(&second, fixture.root.path())?;
    let mut first_browser = fixture.connect(&first).await?;
    let second_browser = fixture.connect(&second).await?;
    let runtime = fixture
        .runtime
        .as_deref()
        .ok_or("missing private runtime directory")?;
    let first_dir = runtime_socket_directory(runtime, &first_id)?;
    let second_dir = runtime_socket_directory(runtime, &second_id)?;
    assert_ne!(first_dir, second_dir);
    let first_socket = pid_socket(&first_dir, &first_browser)?;
    let second_socket = pid_socket(&second_dir, &second_browser)?;
    assert_ne!(first_socket, second_socket);
    UnixStream::connect(second_socket).await?;

    let mut wrong = request_refresh(&first_socket, &second_id, first_ids[0]).await?;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), read_frame(&mut wrong)).await??,
        None
    );
    let mut correct = request_refresh(&first_socket, &first_id, first_ids[0]).await?;
    let (request_id, _) = refresh_request(&mut first_browser).await?;
    first_browser
        .send(&openai_capture(
            Some(&request_id),
            Some("org-alpha"),
            "org-alpha",
            OBSERVED_SECOND * 1000,
            25,
        ))
        .await?;
    let captured = [target_result(first_ids[0], BridgeTargetStatus::Captured)];
    refresh_done(&mut first_browser, &request_id, &captured).await?;
    assert_eq!(refresh_result(&mut correct).await?, captured);
    let first_snapshot = registry(&first)?.snapshots()?;
    assert_eq!(
        first_snapshot[0]
            .2
            .as_ref()
            .ok_or("missing first snapshot")?["resources"]["platformCredits"]["available"],
        2500.0
    );
    let second_snapshot = registry(&second)?.snapshots()?;
    assert_eq!(second_snapshot[0].0.id, second_ids[0]);
    assert!(second_snapshot[0].2.is_none());
    first_browser.finish().await?;
    second_browser.finish().await
}

#[tokio::test]
async fn closing_the_client_cancels_in_flight_capture_and_prevents_late_persistence() -> TestResult
{
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(&database, &[(UsageProvider::OpenAiPlatform, "org-alpha")])?;
    let lease = hold_lease(&database, ids[0])?;
    let database_id = database_id(&database, fixture.root.path())?;
    let mut browser = fixture.connect(&database).await?;
    let runtime = fixture
        .runtime
        .as_deref()
        .ok_or("missing private runtime directory")?;
    let directory = runtime_socket_directory(runtime, &database_id)?;
    let socket = pid_socket(&directory, &browser)?;
    let client = request_refresh(&socket, &database_id, ids[0]).await?;
    let (id, _) = refresh_request(&mut browser).await?;
    let capture = openai_capture(
        Some(&id),
        Some("org-alpha"),
        "org-alpha",
        OBSERVED_SECOND * 1000,
        75,
    );
    browser.send(&capture).await?;
    drop(client);
    assert_eq!(
        browser.receive_value().await?,
        json!({"type": "cancel", "request_id": id})
    );
    browser.send(&capture).await?;
    drop(lease);
    let mut next_client = request_refresh(&socket, &database_id, ids[0]).await?;
    let (id, _) = refresh_request(&mut browser).await?;
    let signed_out = [target_result(ids[0], BridgeTargetStatus::NotSignedIn)];
    refresh_done(&mut browser, &id, &signed_out).await?;
    assert_eq!(refresh_result(&mut next_client).await?, signed_out);
    browser.finish().await?;
    assert!(registry(&database)?.snapshots()?[0].2.is_none());
    Ok(())
}

#[tokio::test]
async fn active_refresh_of_a_large_fleet_fits_the_browser_queue_and_deadline() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let mut db = registry(&database)?;
    let ids = (0..272)
        .map(|index| {
            let identity = format!("org-account{index}");
            db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                None,
                &identity,
                &identity,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    drop(db);
    let mut browser = fixture.connect(&database).await?;

    let extension = async {
        let (request_id, targets) =
            tokio::time::timeout(Duration::from_secs(5), refresh_request(&mut browser)).await??;
        let mut waiting = targets.len();
        assert!(
            waiting <= 260,
            "browser queue overflow with {waiting} targets"
        );
        let mut queued = vec![(request_id, targets)];
        let mut replied = 0;
        while replied < ids.len() {
            let processing = Duration::from_secs(5);
            tokio::select! {
                biased;
                message = browser.receive_next() => {
                    let BridgeToExtension::Refresh { request_id, targets } = message? else {
                        return Err("browser expected a refresh request".into());
                    };
                    waiting += targets.len();
                    assert!(waiting <= 260, "browser queue overflow with {waiting} targets");
                    queued.push((request_id, targets));
                }
                () = tokio::time::sleep(processing), if waiting > 0 => {
                    for (request_id, targets) in queued.drain(..) {
                        let results = targets.iter().map(|target| {
                            target_result(target.account_id, BridgeTargetStatus::NotSignedIn)
                        }).collect::<Vec<_>>();
                        refresh_done(&mut browser, &request_id, &results).await?;
                    }
                    replied += waiting;
                    waiting = 0;
                }
            }
        }
        Ok(())
    };

    let ((output, report), ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::try_join!(fixture.refresh(&fixture.config), extension)
    })
    .await??;
    assert_success(&output);
    assert_eq!(
        report["accounts"]
            .as_array()
            .ok_or("missing refresh accounts")?
            .len(),
        ids.len()
    );
    for id in ids {
        assert_eq!(
            outcome(&report, id)?,
            &json!({"state": "skipped", "reason": "browser_sign_in_required"}),
            "{id}"
        );
    }
    browser.finish().await
}

#[tokio::test]
async fn active_capture_saves_unlocked_accounts_while_waiting_for_a_held_lease() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(
        &database,
        &[
            (UsageProvider::OpenAiPlatform, "org-alpha"),
            (UsageProvider::OpenAiPlatform, "org-beta"),
        ],
    )?;
    let lease = hold_lease(&database, ids[0])?;
    let mut browser = fixture.connect(&database).await?;

    let refresh = fixture.refresh(&fixture.config);
    tokio::pin!(refresh);
    let (id, _) = tokio::select! {
        response = refresh_request(&mut browser) => response?,
        _ = &mut refresh => return Err("refresh finished before sending a request".into()),
    };
    for identity in ["org-alpha", "org-beta"] {
        browser
            .send(&openai_capture(
                Some(&id),
                Some(identity),
                identity,
                OBSERVED_SECOND * 1000,
                20,
            ))
            .await?;
    }
    refresh_done(
        &mut browser,
        &id,
        &[
            target_result(ids[0], BridgeTargetStatus::Captured),
            target_result(ids[1], BridgeTargetStatus::Captured),
        ],
    )
    .await?;
    let beta_saved = async {
        loop {
            let snapshots = registry(&database)?.snapshots()?;
            if snapshots[1].2.is_some() {
                assert!(snapshots[0].2.is_none());
                return Ok::<_, Failure>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        saved = tokio::time::timeout(Duration::from_secs(1), beta_saved) => saved??,
        _ = &mut refresh => return Err("refresh finished before its last capture could persist".into()),
    }
    drop(lease);
    let (output, report) = refresh.await?;
    assert_success(&output);
    for id in ids {
        assert_eq!(outcome(&report, id)?, &json!({"state": "ok"}));
    }
    let snapshots = registry(&database)?.snapshots()?;
    assert!(snapshots.iter().all(|(_, _, snapshot)| snapshot.is_some()));
    browser.finish().await
}

fn database_id(database: &Path, home: &Path) -> Result<String, Failure> {
    let manifests = install_native_messaging_hosts(
        database,
        Path::new("/bin/sh"),
        home,
        None,
        &["a".repeat(32)],
    )?;
    let manifest: Value = serde_json::from_slice(&fs::read(
        manifests.first().ok_or("missing native host manifest")?,
    )?)?;
    let launcher = Path::new(
        manifest["path"]
            .as_str()
            .ok_or("missing native host path")?,
    );
    let id = launcher
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .ok_or("missing browser bridge database ID")?;
    Ok(id.to_owned())
}

fn runtime_socket_directory(runtime: &Path, database_id: &str) -> Result<PathBuf, Failure> {
    let short_id = database_id
        .get(..22)
        .ok_or("short browser bridge database ID")?;
    Ok(runtime.join(format!("jbb-{short_id}")))
}

fn pid_socket(directory: &Path, extension: &ConnectedExtension) -> Result<PathBuf, Failure> {
    Ok(directory.join(format!("host-{}.sock", extension.pid()?)))
}

async fn assert_empty_refresh(socket: &Path, database_id: &str) -> TestResult {
    let mut client = UnixStream::connect(socket).await?;
    let request_id = Uuid::new_v4().to_string();
    let request = BridgeUdsRequest::Refresh {
        database_id: database_id.to_owned(),
        request_id: request_id.clone(),
        targets: Vec::new(),
    };
    write_frame(&mut client, &serde_json::to_string(&request)?).await?;
    let frame = tokio::time::timeout(Duration::from_secs(1), read_frame(&mut client))
        .await??
        .ok_or("missing browser bridge response")?;
    let BridgeUdsResponse::RefreshDone {
        request_id: received,
        results,
    } = serde_json::from_str(&frame)?;
    assert_eq!(received, request_id);
    assert!(results.is_empty());
    Ok(())
}

#[tokio::test]
async fn host_owns_private_socket_and_removes_only_stale_sockets() -> TestResult {
    let root = tempfile::tempdir_in("/tmp")?;
    let runtime = root.path().join("runtime");
    DirBuilder::new().mode(0o700).create(&runtime)?;
    let database = root.path().join("usage/accounts.db");
    let home = root.path().join("home");
    let id = database_id(&database, &home)?;
    let directory = runtime_socket_directory(&runtime, &id)?;

    let mut first = ConnectedExtension::spawn(&database, &home, Some(&runtime))?;
    first.hello(PROTOCOL_VERSION).await?;
    assert_eq!(first.receive_value().await?["type"], "hello_ack");
    let first_socket = pid_socket(&directory, &first)?;
    let metadata = fs::metadata(&directory)?;
    let uid = rustix::process::geteuid().as_raw();
    assert_eq!(metadata.mode() & 0o777, 0o700);
    assert_eq!(metadata.uid(), uid);
    let metadata = fs::symlink_metadata(&first_socket)?;
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.uid(), uid);

    let stale = directory.join(format!("host-{}.sock", u32::MAX));
    drop(UnixListener::bind(&stale)?);
    let unrelated = directory.join("unrelated.sock");
    drop(UnixListener::bind(&unrelated)?);
    let ordinary = directory.join("host-ordinary.sock");
    fs::write(&ordinary, b"ordinary")?;
    let link = directory.join("host-link.sock");
    symlink(&first_socket, &link)?;

    let mut second = ConnectedExtension::spawn(&database, &home, Some(&runtime))?;
    second.hello(PROTOCOL_VERSION).await?;
    assert_eq!(second.receive_value().await?["type"], "hello_ack");
    let second_socket = pid_socket(&directory, &second)?;
    assert!(!stale.exists());
    assert!(unrelated.exists());
    assert!(first_socket.exists());
    assert!(
        fs::symlink_metadata(&second_socket)?
            .file_type()
            .is_socket()
    );
    assert_eq!(fs::read(ordinary)?, b"ordinary");
    assert!(fs::symlink_metadata(&link)?.is_symlink());
    assert_eq!(fs::read_link(link)?, first_socket);

    second.terminate().await?;
    assert!(!second_socket.exists());
    assert_empty_refresh(&first_socket, &id).await?;
    first.finish().await?;
    assert!(!first_socket.exists());
    Ok(())
}

#[tokio::test]
async fn concurrent_hosts_wait_for_the_socket_directory_lock() -> TestResult {
    let root = tempfile::tempdir_in("/tmp")?;
    let runtime = root.path().join("runtime");
    DirBuilder::new().mode(0o700).create(&runtime)?;
    let database = root.path().join("usage/accounts.db");
    let home = root.path().join("home");
    let id = database_id(&database, &home)?;
    let directory = runtime_socket_directory(&runtime, &id)?;
    DirBuilder::new().mode(0o700).create(&directory)?;
    let lock = File::create_new(directory.join("host.lock"))?;
    lock.set_permissions(fs::Permissions::from_mode(0o600))?;
    lock.lock()?;

    let mut first = ConnectedExtension::spawn(&database, &home, Some(&runtime))?;
    let mut second = ConnectedExtension::spawn(&database, &home, Some(&runtime))?;
    let first_socket = pid_socket(&directory, &first)?;
    let second_socket = pid_socket(&directory, &second)?;
    first.hello(PROTOCOL_VERSION).await?;
    second.hello(PROTOCOL_VERSION).await?;
    let any_response = async {
        tokio::select! {
            response = first.receive_value() => response,
            response = second.receive_value() => response,
        }
    };
    assert!(
        tokio::time::timeout(Duration::from_millis(250), any_response)
            .await
            .is_err(),
        "native host responded while the directory lock was held"
    );
    assert!(!first_socket.exists());
    assert!(!second_socket.exists());

    lock.unlock()?;
    assert_eq!(first.receive_value().await?["type"], "hello_ack");
    assert_eq!(second.receive_value().await?["type"], "hello_ack");
    assert_empty_refresh(&first_socket, &id).await?;
    assert_empty_refresh(&second_socket, &id).await?;
    first.terminate().await?;
    assert!(!first_socket.exists());
    assert_empty_refresh(&second_socket, &id).await?;
    second.terminate().await?;
    assert!(!second_socket.exists());
    Ok(())
}

#[tokio::test]
async fn host_rejects_unsafe_directories_and_incompatible_protocol() -> TestResult {
    let root = tempfile::tempdir_in("/tmp")?;
    let runtime = root.path().join("runtime");
    DirBuilder::new().mode(0o700).create(&runtime)?;
    let usage = root.path().join("usage");
    let database = usage.join("accounts.db");
    let home = root.path().join("home");

    let mut invalid = ConnectedExtension::spawn(&database, &home, Some(&runtime))?;
    invalid.hello(PROTOCOL_VERSION + 1).await?;
    invalid.expect_rejection("protocol version").await?;
    assert!(fs::read_dir(&runtime)?.next().is_none());
    assert!(!usage.exists());

    let id = database_id(&database, &home)?;
    let directory = runtime_socket_directory(&runtime, &id)?;
    fs::create_dir(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))?;
    let mut shared = ConnectedExtension::spawn(&database, &home, Some(&runtime))?;
    let shared_socket = pid_socket(&directory, &shared)?;
    shared.hello(PROTOCOL_VERSION).await?;
    shared.expect_rejection("no group or other access").await?;
    assert!(!shared_socket.exists());
    assert!(fs::read_dir(&directory)?.next().is_none());
    assert_eq!(fs::metadata(&directory)?.mode() & 0o777, 0o755);
    assert!(!database.exists());

    fs::remove_dir(&directory)?;
    let linked = root.path().join("linked");
    DirBuilder::new().mode(0o700).create(&linked)?;
    symlink(&linked, &directory)?;
    let mut symbolic = ConnectedExtension::spawn(&database, &home, Some(&runtime))?;
    symbolic.hello(PROTOCOL_VERSION).await?;
    symbolic
        .expect_rejection("no group or other access")
        .await?;
    assert!(fs::read_dir(&linked)?.next().is_none());
    assert_eq!(fs::read_link(directory)?, linked);
    assert!(!database.exists());
    Ok(())
}

#[tokio::test]
async fn active_refresh_reports_every_selected_account_when_bridge_omits_targets() -> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(
        &database,
        &[
            (UsageProvider::OpenAiPlatform, "org-alpha"),
            (UsageProvider::OpenAiPlatform, "org-beta"),
        ],
    )?;
    let mut chrome = fixture.connect(&database).await?;
    let extension = async {
        let (request_id, targets) = refresh_request(&mut chrome).await?;
        assert_eq!(targets.len(), 2);
        chrome
            .send(&openai_capture(
                Some(&request_id),
                Some("org-alpha"),
                "org-alpha",
                OBSERVED_SECOND * 1000,
                30,
            ))
            .await?;
        refresh_done(
            &mut chrome,
            &request_id,
            &[target_result(ids[0], BridgeTargetStatus::Captured)],
        )
        .await
    };
    let ((output, report), ()) = tokio::try_join!(fixture.refresh(&fixture.config), extension)?;
    assert!(!output.status.success());
    let reported = report["accounts"]
        .as_array()
        .ok_or("missing refresh accounts")?;
    assert_eq!(reported.len(), 2);
    assert_eq!(outcome(&report, ids[0])?, &json!({"state": "ok"}));
    assert_eq!(outcome(&report, ids[1])?["state"], "failed");
    chrome.finish().await
}

impl BridgeFixture {
    async fn refresh_args(
        &self,
        config: &Path,
        extra: &[&str],
    ) -> Result<(Output, Value), Failure> {
        let mut command = Command::new("/usr/bin/env");
        command
            .arg(env!("CARGO_BIN_EXE_jackin"))
            .args(["usage", "refresh"])
            .args(extra)
            .arg("--json")
            .env_clear()
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", config)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if let Some(runtime) = &self.runtime {
            command.env("XDG_RUNTIME_DIR", runtime);
        }
        let output = command.output().await?;
        let report = serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "invalid refresh output ({error}): {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
        Ok((output, report))
    }
}

#[tokio::test]
async fn browser_capture_honors_retry_after_holds_and_clears_stale_timeout_on_sign_in_required()
-> TestResult {
    let fixture = BridgeFixture::new()?;
    let database = fixture.database();
    let ids = add_accounts(
        &database,
        &[
            (UsageProvider::OpenAiPlatform, "org-alpha"),
            (UsageProvider::OpenAiPlatform, "org-beta"),
        ],
    )?;
    let mut chrome = fixture.connect(&database).await?;

    let extension = async {
        let (request_id, _) = refresh_request(&mut chrome).await?;
        refresh_done(
            &mut chrome,
            &request_id,
            &[
                BridgeTargetResult {
                    account_id: ids[0],
                    status: BridgeTargetStatus::Error,
                    code: Some(BridgeFailureCode::RateLimited),
                    retry_after_seconds: Some(180),
                },
                failed_target(ids[1], BridgeFailureCode::Timeout),
            ],
        )
        .await
    };
    let ((output, _report), ()) = tokio::try_join!(fixture.refresh(&fixture.config), extension)?;
    assert!(!output.status.success());

    let db = registry(&database)?;
    let first_rate_limit = db.failure(ids[0])?.ok_or("missing rate limit failure")?;
    assert_eq!(first_rate_limit.kind, FailureKind::RateLimited);
    assert_eq!(first_rate_limit.failures, 1);
    let first_failed_at = first_rate_limit.failed_at.ok_or("missing failed_at")?;
    assert_eq!(first_rate_limit.retry_at, first_failed_at + 180);
    let first_timeout = db.failure(ids[1])?.ok_or("missing timeout failure")?;
    assert_eq!(first_timeout.kind, FailureKind::Timeout);
    drop(db);

    let (sched_output, sched_report) = fixture
        .refresh_args(&fixture.config, &["--scheduled"])
        .await?;
    assert_success(&sched_output);
    assert_eq!(
        outcome(&sched_report, ids[0])?,
        &json!({"state": "skipped", "reason": "rate_limit_hold", "retry_at": first_rate_limit.retry_at})
    );
    assert_eq!(
        outcome(&sched_report, ids[1])?,
        &json!({"state": "skipped", "reason": "rate_limit_hold", "retry_at": first_timeout.retry_at})
    );

    let second_extension = async {
        let (request_id, targets) = refresh_request(&mut chrome).await?;
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].account_id, ids[1]);
        refresh_done(
            &mut chrome,
            &request_id,
            &[target_result(ids[1], BridgeTargetStatus::NotSignedIn)],
        )
        .await
    };
    let ((manual_output, manual_report), ()) =
        tokio::try_join!(fixture.refresh(&fixture.config), second_extension)?;
    assert_success(&manual_output);
    assert_eq!(
        outcome(&manual_report, ids[0])?,
        &json!({"state": "skipped", "reason": "rate_limit_hold", "retry_at": first_rate_limit.retry_at})
    );
    assert_eq!(
        outcome(&manual_report, ids[1])?,
        &json!({"state": "skipped", "reason": "browser_sign_in_required"})
    );

    let db = registry(&database)?;
    assert_eq!(
        db.failure(ids[0])?
            .ok_or("rate limit hold should remain")?
            .failures,
        1
    );
    assert!(db.failure(ids[1])?.is_none());
    drop(db);

    let (ondemand_output, ondemand_report) = fixture
        .refresh_args(&fixture.config, &["--scheduled"])
        .await?;
    assert_success(&ondemand_output);
    assert_eq!(
        outcome(&ondemand_report, ids[1])?,
        &json!({"state": "skipped", "reason": "browser_on_demand_only"})
    );

    chrome.finish().await
}
