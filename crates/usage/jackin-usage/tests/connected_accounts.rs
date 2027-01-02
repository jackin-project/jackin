// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::error::Error;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use jackin_core::{Secret, SecretBytes};
use jackin_usage::accounts::{
    AccountPreferences, AccountRegistry, CandidateIdentity, ConnectionError, CredentialVault,
    Email, EmailSource, FailureKind, UsageProvider,
};
use serde_json::json;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Default, Debug)]
struct Vault {
    values: Mutex<HashMap<Uuid, Vec<u8>>>,
    retired_delete_lock_path: Mutex<Option<PathBuf>>,
    retired_delete_lock_held: AtomicBool,
    lock_write: AtomicBool,
    lock_delete: AtomicBool,
    stall: Mutex<Option<Uuid>>,
    stalled_reads: AtomicUsize,
    stall_stores: AtomicBool,
    stores_entered: AtomicUsize,
    released: (Mutex<bool>, Condvar),
}

impl Vault {
    fn stall_reads_of(&self, slot: Uuid) {
        if let Ok(mut stall) = self.stall.lock() {
            *stall = Some(slot);
        }
    }

    fn release_stalled_reads(&self) {
        if let Ok(mut released) = self.released.0.lock() {
            *released = true;
            self.released.1.notify_all();
        }
    }

    fn wait_for_release(&self) {
        if let Ok(mut released) = self.released.0.lock() {
            while !*released {
                match self.released.1.wait(released) {
                    Ok(guard) => released = guard,
                    Err(_) => return,
                }
            }
        }
    }

    fn wait_if_stalled(&self, slot: Uuid) {
        if self.stall.lock().ok().and_then(|stall| *stall) != Some(slot) {
            return;
        }
        self.stalled_reads.fetch_add(1, Ordering::AcqRel);
        self.wait_for_release();
    }
}

impl CredentialVault for Vault {
    fn store(&self, slot: Uuid, value: &SecretBytes) -> std::result::Result<(), ConnectionError> {
        if self.stall_stores.load(Ordering::Acquire) {
            self.stores_entered.fetch_add(1, Ordering::AcqRel);
            self.wait_for_release();
        }
        if self.lock_write.load(Ordering::Acquire) {
            return Err(ConnectionError::Vault);
        }
        self.values
            .lock()
            .map_err(|_| ConnectionError::Vault)?
            .insert(slot, value.expose().to_vec());
        Ok(())
    }
    fn load(&self, slot: Uuid) -> std::result::Result<SecretBytes, ConnectionError> {
        self.wait_if_stalled(slot);
        self.values
            .lock()
            .map_err(|_| ConnectionError::Vault)?
            .get(&slot)
            .cloned()
            .map(SecretBytes::new)
            .ok_or(ConnectionError::MissingCredential)
    }
    fn delete(&self, slot: Uuid) -> std::result::Result<(), ConnectionError> {
        if let Some(path) = self
            .retired_delete_lock_path
            .lock()
            .map_err(|_| ConnectionError::Vault)?
            .as_ref()
        {
            let held = rustix::fs::open(
                path,
                rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map(std::fs::File::from)
            .is_ok_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
            self.retired_delete_lock_held.store(held, Ordering::Release);
        }
        if self.lock_delete.load(Ordering::Acquire) {
            return Err(ConnectionError::Vault);
        }
        self.values
            .lock()
            .map_err(|_| ConnectionError::Vault)?
            .remove(&slot);
        Ok(())
    }
}

fn bytes(s: &str) -> SecretBytes {
    SecretBytes::new(s.as_bytes().to_owned())
}
fn scoped(s: &str) -> CandidateIdentity {
    CandidateIdentity::OAuth(Some(s.to_owned()))
}
fn db(path: &Path, v: &Arc<Vault>) -> Result<AccountRegistry> {
    Ok(AccountRegistry::with_vault(path, Arc::<Vault>::clone(v))?)
}

#[test]
fn reconnect_preserves_unique_scoped_accounts_and_settings() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let a = scoped("user/org-a");
    let b = scoped("user/org-b");
    let secret = bytes("fixture");
    let id = registry.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "same",
        &a,
        &secret,
        (5, &json!({"left":0})),
    )?;
    let other = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "same",
        &b,
        &secret,
    )?;
    assert!(matches!(
        registry.add(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Claude,
            None,
            "other",
            &a,
            &secret
        ),
        Err(ConnectionError::Duplicate)
    ));
    registry.rename(id, "my account")?;
    let prefs = AccountPreferences {
        pinned: ["weekly".to_owned()].into(),
        ..AccountPreferences::default()
    };
    registry.set_preferences(id, &prefs)?;
    registry.reorder(&[other, id])?;
    let old = registry.version(id)?;
    assert!(matches!(
        registry.replace(
            &jackin_core::CriticalWrite::begin(),
            id,
            old,
            &b,
            None,
            &secret
        ),
        Err(ConnectionError::DifferentIdentity)
    ));
    vault.lock_write.store(true, Ordering::Release);
    assert!(matches!(
        registry.replace(
            &jackin_core::CriticalWrite::begin(),
            id,
            old,
            &a,
            None,
            &bytes("second")
        ),
        Err(ConnectionError::Vault)
    ));
    assert!(matches!(
        registry.add(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Claude,
            None,
            "third",
            &scoped("x"),
            &secret
        ),
        Err(ConnectionError::Vault)
    ));
    assert_eq!(registry.credential(id)?.1.expose(), secret.expose());
    assert_eq!(registry.snapshots()?[1].2, Some(json!({"left":0})));
    vault.lock_write.store(false, Ordering::Release);
    vault.values.lock().map_err(|_| "vault poisoned")?.clear();
    assert!(matches!(
        registry.credential(id),
        Err(ConnectionError::MissingCredential)
    ));
    registry.replace_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        id,
        registry.version(id)?,
        &a,
        None,
        &bytes("new"),
        (6, &json!({"left":10})),
    )?;
    let read =
        AccountRegistry::open_read_only_with_vault(&path, jackin_testkit::MemoryVault::shared())?
            .ok_or("missing database")?;
    let rows = read.snapshots()?;
    assert_eq!(rows.len(), 2);
    let (account, time, snapshot) = &rows[1];
    assert_eq!(
        (
            account.id,
            account.label.as_str(),
            account.position,
            &account.preferences
        ),
        (id, "my account", 1, &prefs)
    );
    assert_eq!(
        (*time, snapshot.as_ref()),
        (Some(6), Some(&json!({"left":10})))
    );
    assert_eq!(registry.credential(id)?.1.expose(), b"new");
    Ok(())
}

#[test]
fn key_replacement_rejects_duplicates_and_retires_old_slots() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let a = CandidateIdentity::api_key(&Secret::new("fixture-a".into()));
    let b = CandidateIdentity::api_key(&Secret::new("fixture-b".into()));
    let c = CandidateIdentity::api_key(&Secret::new("fixture-c".into()));
    let id = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::OpenRouter,
        None,
        "A",
        &a,
        &bytes("first"),
    )?;
    registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::OpenRouter,
        None,
        "B",
        &b,
        &bytes("other"),
    )?;
    let generation = registry.version(id)?;
    assert!(matches!(
        registry.replace(
            &jackin_core::CriticalWrite::begin(),
            id,
            generation,
            &b,
            None,
            &bytes("second")
        ),
        Err(ConnectionError::Duplicate)
    ));
    assert!(matches!(
        registry.replace(
            &jackin_core::CriticalWrite::begin(),
            id,
            generation,
            &scoped("x"),
            None,
            &bytes("second")
        ),
        Err(ConnectionError::CredentialKind)
    ));
    vault.lock_delete.store(true, Ordering::Release);
    registry.replace(
        &jackin_core::CriticalWrite::begin(),
        id,
        generation,
        &c,
        None,
        &bytes("second"),
    )?;
    assert_eq!(registry.credential(id)?.1.expose(), b"second");
    drop(registry);
    vault.lock_delete.store(false, Ordering::Release);
    let mut again = db(&path, &vault)?;
    again.clean_retired()?;
    assert_eq!(vault.values.lock().map_err(|_| "vault poisoned")?.len(), 2);
    assert!(matches!(
        again.rotate(
            &jackin_core::CriticalWrite::begin(),
            id,
            generation,
            &bytes("late")
        ),
        Err(ConnectionError::Changed)
    ));
    let live = again.version(id)?;
    again.remove(id)?;
    assert!(matches!(
        again.put_snapshot(id, live, 10, &json!({})),
        Err(ConnectionError::Changed)
    ));
    assert!(matches!(
        again.rotate(
            &jackin_core::CriticalWrite::begin(),
            id,
            live,
            &bytes("late")
        ),
        Err(ConnectionError::Changed)
    ));
    assert_eq!(again.snapshots()?.len(), 1);
    assert_eq!(vault.values.lock().map_err(|_| "vault poisoned")?.len(), 1);
    Ok(())
}

#[test]
fn offline_reader_leaves_missing_state_absent_and_rejects_symlinks() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("usage");
    let path = dir.join("accounts.db");
    assert!(
        AccountRegistry::open_read_only_with_vault(&path, jackin_testkit::MemoryVault::shared())?
            .is_none()
    );
    assert!(!dir.exists());
    let registry = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
    assert!(registry.list()?.is_empty());
    assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
    assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
    let link = dir.join("other.db");
    symlink(&path, &link)?;
    AccountRegistry::open_read_only_with_vault(&link, jackin_testkit::MemoryVault::shared())
        .expect_err("read-only open must reject symlinks");
    AccountRegistry::with_vault(&link, jackin_testkit::MemoryVault::shared())
        .expect_err("read-write open must reject symlinks");
    Ok(())
}

#[test]
fn a_failed_add_leaves_no_row_and_no_orphaned_slot() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let slots = |path: &Path| -> Result<i64> {
        Ok(rusqlite::Connection::open(path)?.query_row(
            "SELECT COUNT(*) FROM retired_slots",
            [],
            |row| row.get(0),
        )?)
    };
    vault.lock_write.store(true, Ordering::Release);
    let failed = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "label",
        &scoped("member/org"),
        &bytes("first"),
    );
    assert!(matches!(failed, Err(ConnectionError::Vault)));
    assert!(registry.list()?.is_empty());
    assert!(
        vault
            .values
            .lock()
            .map_err(|_| "vault poisoned")?
            .is_empty()
    );
    assert_eq!(slots(&path)?, 0);
    vault.lock_write.store(false, Ordering::Release);
    registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "label",
        &scoped("member/org"),
        &bytes("first"),
    )?;
    let duplicate = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "again",
        &scoped("member/org"),
        &bytes("second"),
    );
    assert!(matches!(duplicate, Err(ConnectionError::Duplicate)));
    assert_eq!(registry.list()?.len(), 1);
    assert_eq!(vault.values.lock().map_err(|_| "vault poisoned")?.len(), 1);
    assert_eq!(slots(&path)?, 0);
    Ok(())
}

#[test]
fn removing_browser_snapshot_accounts_cleans_legacy_vault_slots() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let id = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "Platform",
        "org-legacy",
    )?;
    let slot: String = rusqlite::Connection::open(&path)?.query_row(
        "SELECT slot FROM accounts WHERE id=?1",
        [id.to_string()],
        |row| row.get(0),
    )?;
    let slot = Uuid::parse_str(&slot)?;
    vault
        .values
        .lock()
        .map_err(|_| "vault poisoned")?
        .insert(slot, b"legacy browser session".to_vec());

    registry.remove(id)?;

    assert!(
        !vault
            .values
            .lock()
            .map_err(|_| "vault poisoned")?
            .contains_key(&slot)
    );
    let missing_entry = registry.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "Platform",
        "org-missing-entry",
    )?;
    registry.remove(missing_entry)?;
    assert!(registry.list()?.is_empty());
    Ok(())
}

#[path = "dashboard/tests.rs"]
mod dashboard_tests;

#[path = "connected_accounts/reset_actions.rs"]
mod reset_actions;

#[tokio::test]
async fn hub_reconciliation_preserves_local_preferences_and_filters_upstream_logins() -> Result<()>
{
    use jackin_core::Provider;
    use jackin_testkit::{FakeClock, Method, Route, UsageServer};
    use jackin_usage::onboarding::OwnedLogin;
    use tokio_util::sync::CancellationToken;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let direct = registry.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "same",
        &scoped("direct"),
        &bytes("fixture"),
    )?;
    let server = UsageServer::start().await?;
    let service = OwnedLogin::new(
        path.clone(),
        server.endpoints(),
        Arc::new(FakeClock::new()),
        Arc::<Vault>::clone(&vault),
    );
    let listing = "/v0/management/auth-files";
    let valid = Route::json(
        200,
        r#"{"files":[{"id":"local","provider":"claude","auth_index":"1","email":"same"},{"id":"hidden","provider":"antigravity","auth_index":"2"},{"id":"disabled","provider":"codex","auth_index":"3","disabled":true},{"id":"no-key","provider":"xai"}]}"#,
    )
    .requires_header("authorization", "Bearer fixture");
    server.serve(Provider::Claude, Method::Get, listing, valid);
    let cancel = CancellationToken::new();
    let id = service
        .connect_hub(
            &format!("{}/management.html", server.provider_base(Provider::Claude)),
            &Secret::new("fixture".into()),
            None,
            &cancel,
        )
        .await?;
    let rows = registry.list()?;
    assert_eq!(rows.len(), 2);
    let mirror = rows
        .iter()
        .find(|r| r.id != direct)
        .ok_or("missing mirror")?
        .id;
    registry.rename(mirror, "my hub account")?;
    assert!(matches!(
        registry.remove(mirror),
        Err(ConnectionError::HubManaged)
    ));
    server.replace(
        Provider::Claude,
        Method::Get,
        listing,
        Route::json(
            200,
            r#"{"files":[{"id":"local","provider":"claude","email":"changed"}]}"#,
        ),
    );
    service.sync_hub(id, &cancel).await?;
    assert_eq!(registry.hub_link(mirror)?.ok_or("lost mirror")?.index, "1");
    server.replace(
        Provider::Claude,
        Method::Get,
        listing,
        Route::json(403, "{}"),
    );
    service
        .sync_hub(id, &cancel)
        .await
        .expect_err("sync must fail when the hub refuses the request");
    assert!(matches!(
        registry.hub_key(id),
        Err(ConnectionError::HubRefused)
    ));
    assert_eq!(registry.list()?.len(), 2);
    let old = registry.hub_version(id)?;
    let address = server.provider_base(Provider::Claude);
    service
        .connect_hub(
            &address,
            &Secret::new("replacement".into()),
            Some(id),
            &cancel,
        )
        .await
        .expect_err("a refused replacement hub must not replace the existing link");
    assert_eq!(registry.hub_version(id)?, old);
    server.replace(
        Provider::Claude,
        Method::Get,
        listing,
        Route::json(
            200,
            r#"{"files":[{"id":"local","provider":"claude","auth_index":"new"}]}"#,
        )
        .requires_header("authorization", "Bearer replacement"),
    );
    service
        .connect_hub(
            &address,
            &Secret::new("replacement".into()),
            Some(id),
            &cancel,
        )
        .await?;
    assert_ne!(registry.hub_version(id)?, old);
    assert_eq!(
        registry.hub_link(mirror)?.ok_or("lost mirror")?.index,
        "new"
    );
    assert_eq!(
        registry
            .list()?
            .iter()
            .find(|r| r.id == mirror)
            .ok_or("missing")?
            .label,
        "my hub account"
    );
    server.replace(
        Provider::Claude,
        Method::Get,
        listing,
        Route::json(200, r#"{"files":[]}"#),
    );
    service.sync_hub(id, &cancel).await?;
    registry.remove_hub(id)?;
    assert_eq!(
        registry.list()?.iter().map(|r| r.id).collect::<Vec<_>>(),
        [direct]
    );
    Ok(())
}

#[test]
fn retry_after_holds_manual_refresh_and_stale_failures_cannot_restore_a_connection() -> Result<()> {
    use jackin_usage::accounts::FailureKind;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let identity = scoped("subject/org");
    let id = registry.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "fixture",
        &identity,
        &bytes("first"),
        (50, &serde_json::json!({"available":0})),
    )?;
    let v = registry.version(id)?;
    registry.record_failure(
        id,
        v,
        60,
        FailureKind::RateLimited,
        Some(180),
        "rate limited",
    )?;
    let reopened = db(&path, &vault)?;
    let status = reopened.failure(id)?.ok_or("missing hold")?;
    assert!(status.holds(239, true));
    assert!(!status.holds(240, true));
    assert_eq!(reopened.snapshots()?[0].1, Some(50));
    registry.put_snapshot(id, v, 242, &serde_json::json!({"available":3}))?;
    assert!(registry.failure(id)?.is_none());
    registry.replace(
        &jackin_core::CriticalWrite::begin(),
        id,
        v,
        &identity,
        None,
        &bytes("replacement"),
    )?;
    assert!(
        registry
            .record_failure(id, v, 250, FailureKind::Authentication, None, "old")
            .is_err()
    );
    registry.remove(id)?;
    assert!(
        registry
            .put_snapshot(id, v, 251, &serde_json::json!({}))
            .is_err()
    );
    assert!(registry.snapshots()?.is_empty());
    Ok(())
}

#[test]
fn a_pre_change_failure_table_is_reset_at_registry_initialization() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let id = registry.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "fixture",
        &scoped("subject/org"),
        &bytes("first"),
        (50, &serde_json::json!({"available":0})),
    )?;
    let version = registry.version(id)?;
    registry.record_failure(id, version, 60, FailureKind::Network, None, "offline")?;
    let slot: String = rusqlite::Connection::open(&path)?.query_row(
        "SELECT slot FROM accounts WHERE id=?1",
        rusqlite::params![id.to_string()],
        |row| row.get(0),
    )?;
    drop(registry);
    let legacy_dir = temp.path().join("legacy");
    std::fs::create_dir(&legacy_dir)?;
    std::fs::set_permissions(&legacy_dir, std::fs::Permissions::from_mode(0o700))?;
    let legacy_path = legacy_dir.join("accounts.db");
    let raw = rusqlite::Connection::open(&legacy_path)?;
    raw.execute_batch(
        "CREATE TABLE accounts (
            id TEXT PRIMARY KEY, provider TEXT NOT NULL, label TEXT NOT NULL,
            kind TEXT NOT NULL, identity TEXT, slot TEXT UNIQUE NOT NULL, position INTEGER NOT NULL,
            preferences TEXT NOT NULL DEFAULT '{}', fetched_at INTEGER, snapshot TEXT
        );
        CREATE TABLE refresh_failures (
            id TEXT PRIMARY KEY, slot TEXT NOT NULL, kind TEXT NOT NULL, failures INTEGER NOT NULL,
            retry_at INTEGER NOT NULL, message TEXT NOT NULL
        );",
    )?;
    raw.execute(
        "INSERT INTO accounts (id,provider,label,kind,slot,position) VALUES (?1,'claude','fixture','oauth',?2,0)",
        rusqlite::params![id.to_string(), slot],
    )?;
    raw.execute(
        "INSERT INTO refresh_failures (id,slot,kind,failures,retry_at,message) VALUES (?1,?2,'\"network\"',1,360,'offline')",
        rusqlite::params![id.to_string(), slot],
    )?;
    drop(raw);
    std::fs::set_permissions(&legacy_path, std::fs::Permissions::from_mode(0o600))?;
    let read_only = AccountRegistry::open_read_only_with_vault(
        &legacy_path,
        jackin_testkit::MemoryVault::shared(),
    )?
    .ok_or("missing registry")?;
    assert!(read_only.failure(id)?.is_none());
    Ok(())
}

#[tokio::test]
async fn hub_transport_limits_upstream_requests_to_the_mirrored_provider() -> Result<()> {
    use jackin_core::Provider;
    use jackin_testkit::{Method, Route, UsageServer};
    use jackin_usage_provider_core::{Auth, Http, HubAddress, HubProvider};
    for address in ["http://example.org", "http://100.128.0.1", "file:///etc"] {
        HubAddress::parse(address).expect_err("unsafe hub addresses must be rejected");
    }
    assert_eq!(
        HubAddress::parse("example.org/a/management.html?x=1")?.as_str(),
        "https://example.org/a"
    );
    let server = UsageServer::start().await?;
    let http = Http::new(std::time::Duration::from_secs(3)).routed_via_hub(
        HubAddress::parse(&server.provider_base(Provider::Claude))?,
        "only-hub".into(),
        "index".into(),
        HubProvider::Claude,
    );
    server.serve(
        Provider::Claude,
        Method::Post,
        "/v0/management/api-call",
        Route::json(
            200,
            r#"{"status_code":429,"header":{"Retry-After":["17"]},"body":"{}"}"#,
        )
        .requires_header("authorization", "Bearer only-hub")
        .matching_json(|v| {
            v["url"] == "https://api.anthropic.com/api/oauth/usage"
                && v["method"] == "GET"
                && v["header"]["Authorization"] == "Bearer $TOKEN$"
                && v["auth_index"] == "index"
        }),
    );
    let reply = http
        .get_reply(
            "https://api.anthropic.com/api/oauth/usage",
            Auth::Bearer("unused"),
            &[],
        )
        .await?;
    assert_eq!(reply.status, 429);
    assert_eq!(reply.retry_after_seconds, Some(17));
    for url in [
        "https://api.anthropic.com.example.org/api/oauth/usage",
        "https://chatgpt.com/backend-api/wham/usage",
        "http://api.anthropic.com/api/oauth/usage",
    ] {
        http.get_reply(url, Auth::Bearer("unused"), &[])
            .await
            .expect_err("hub transport must reject requests outside its provider");
    }
    assert!(server.mismatches().is_empty());
    Ok(())
}

#[path = "connected_accounts/antigravity.rs"]
mod antigravity;
#[path = "connected_accounts/antigravity_direct.rs"]
mod antigravity_direct;
#[path = "connected_accounts/leases.rs"]
mod leases;
#[path = "connected_accounts/stalled_store.rs"]
mod stalled_store;
#[path = "connected_accounts/zai_quota.rs"]
mod zai_quota;

#[path = "connected_accounts/claude_budget.rs"]
mod claude_budget_tests;

#[path = "connected_accounts/regional_device.rs"]
mod regional_device;

#[path = "connected_accounts/provider_emails.rs"]
mod provider_emails;

#[test]
fn openrouter_account_details_explain_key_scope_in_the_console_and_cli() -> Result<()> {
    use jackin_testkit::FakeClock;
    use jackin_usage::{export, onboarding::OwnedLogin, presentation};

    for (key_type, console, expected) in [
        (
            Some("standard"),
            vec!["standard key; workspace balance needs a management key"],
            vec![
                "Key type · standard",
                "Workspace balance and activity history require a management key.",
            ],
        ),
        (
            Some("management"),
            vec!["management key"],
            vec!["Key type · management"],
        ),
        (None, vec![], vec![]),
    ] {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("usage/accounts.db");
        let vault = Arc::new(Vault::default());
        let mut registry = db(&path, &vault)?;
        let login = OwnedLogin::new(
            path,
            jackin_testkit::closed_endpoints(),
            Arc::new(FakeClock::new()),
            vault,
        );
        let mut snapshot = json!({"resources":{}});
        if let Some(kind) = key_type {
            snapshot["key_type"] = json!(kind);
        }
        registry.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::OpenRouter,
            None,
            "Work",
            &CandidateIdentity::api_key(&Secret::new("fixture".into())),
            &bytes("fixture"),
            (login.now().0, &snapshot),
        )?;
        let entry = presentation::entries(&login)?
            .pop()
            .ok_or("missing console account")?;
        let snapshot = registry.snapshots()?.pop().ok_or("missing snapshot")?;
        let cli = serde_json::to_value(export::details_account(
            snapshot,
            0,
            &registry.dashboard_settings()?,
            None,
            login.now(),
        ))?;
        let cli_lines: Vec<String> = serde_json::from_value(cli["details"].clone())?;
        for (lines, expected) in [(&entry.details, &console), (&cli_lines, &expected)] {
            let scope: Vec<&str> = lines
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|line| line.starts_with("Key type") || line.contains("management key"))
                .collect();
            assert_eq!(&scope, expected, "{key_type:?}: {lines:?}");
        }
    }
    Ok(())
}

#[test]
fn usage_inspectors_keep_account_quota_and_leave_history_in_details() -> Result<()> {
    use jackin_testkit::FakeClock;
    use jackin_usage::dashboard::{Dashboard, DashboardMemory};
    use jackin_usage::{onboarding::OwnedLogin, presentation};

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let login = OwnedLogin::new(
        path,
        jackin_testkit::closed_endpoints(),
        Arc::new(FakeClock::new()),
        vault,
    );
    let now = login.now().0;
    for (label, remaining, reset) in [("Work", 12, 3600), ("Personal", 100, 7200)] {
        registry.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Claude,
            None,
            label,
            &CandidateIdentity::OAuth(Some(label.to_owned())),
            &bytes(label),
            (now, &json!({
                "resources": {
                    "session": {"kind":"quota", "remaining_percent":remaining, "resetsAt":now + reset},
                    "webSearches": {"kind":"quota", "unit":"searches", "used":0, "limit":50},
                    "credits": {"kind":"balance", "unit":"credits"},
                },
                "history": {"ranges": {"today": {"totals": {"tokens": 100, "inputTokens": 50}}}},
            })),
        )?;
    }

    let entries = presentation::entries(&login)?;
    for (label, expected_session) in [
        ("Work", "Session 88% used · resets in 1h 0m"),
        ("Personal", "Session 0% used · resets in 2h 0m"),
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry.label == format!("Claude · no email · {label}"))
            .ok_or(label)?;
        assert!(
            entry
                .summary
                .iter()
                .any(|line| line.starts_with(expected_session)),
            "{:?}",
            entry.summary
        );
        assert!(entry.summary.iter().all(|line| !line.contains("tokens")));
        for line in [
            "Web searches",
            "0 of 50 searches used",
            "per-day counts: jackin usage details --json",
        ] {
            assert!(
                entry.details.iter().any(|found| found.contains(line)),
                "{line}: {:?}",
                entry.details
            );
        }
    }

    let data = Dashboard::load(&registry, &mut DashboardMemory::default(), now)?;
    let metric = |key| data.all.iter().find(|row| row.metric == key).ok_or(key);
    assert!(presentation::metric_inspector(metric("session")?).is_empty());
    assert_eq!(
        presentation::metric_inspector(metric("webSearches")?),
        ["Limit · 50 searches"]
    );
    assert!(presentation::metric_inspector(metric("today")?).is_empty());
    assert!(
        presentation::metric_details(metric("today")?, false)
            .iter()
            .any(|line| line == "50 input tokens")
    );

    Ok(())
}

#[test]
fn usage_overview_compacts_large_known_quantities_and_details_keep_exact_values() -> Result<()> {
    use jackin_testkit::FakeClock;
    use jackin_usage::dashboard::{Dashboard, DashboardMemory};
    use jackin_usage::{export, onboarding::OwnedLogin, presentation};

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut registry = db(&path, &vault)?;
    let login = OwnedLogin::new(
        path,
        jackin_testkit::closed_endpoints(),
        Arc::new(FakeClock::new()),
        vault,
    );
    let now = login.now();
    registry.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Mimo,
        None,
        "Work",
        &CandidateIdentity::api_key(&Secret::new("fixture".into())),
        &bytes("fixture"),
        (now.0, &json!({"resources": {
            "tokenPlan": {"kind":"quota", "unit":"credits", "used":1, "limit":50_474_251_079_i64, "available":50_474_251_078_i64},
            "booster": {"kind":"balance", "unit":"cny", "exponent":6, "available":125},
            "monthlyChargeUsed": {"kind":"amount", "unit":"usd", "amount":999_994_000},
            "monthlyChargeLimit": {"kind":"amount", "unit":"usd", "amount":999_996_000},
            "webSearches": {"kind":"amount", "unit":"provider units", "amount":999_996_000},
            "session": {"kind":"window", "remaining_percent":99.5},
            "weekly": {"kind":"window", "remaining_percent":0.5},
        }})),
    )?;
    let board = Dashboard::load(&registry, &mut DashboardMemory::default(), now.0)?;
    for (id, compact, exact) in [
        ("tokenPlan", "1 credits used", "1 credits used"),
        ("booster", "0.000125 cny", "0.000125 cny"),
        ("monthlyChargeUsed", "999.99M usd", "999994000 usd"),
        ("monthlyChargeLimit", "1B usd", "999996000 usd"),
        (
            "webSearches",
            "999996000 provider units",
            "999996000 provider units",
        ),
        ("session", "<1% used", "<1% used"),
        ("weekly", ">99% used", ">99% used"),
    ] {
        let row = board.all.iter().find(|row| row.metric == id).ok_or(id)?;
        assert_eq!(presentation::metric_value(row, false), compact);
        assert_eq!(presentation::exact_metric_value(row, false), exact);
    }
    let mut orders = AccountPreferences::default();
    orders.metric_order.push("tokenPlan".into());
    let snapshot = registry.snapshots()?.pop().ok_or("missing snapshot")?;
    registry.set_preferences(snapshot.0.id, &orders)?;
    let entry = presentation::entries(&login)?
        .pop()
        .ok_or("missing account")?;
    assert!(
        entry
            .summary
            .iter()
            .any(|line| line.starts_with("Token Plan <1% used"))
    );
    let cli = serde_json::to_value(export::details_account(
        snapshot,
        0,
        &registry.dashboard_settings()?,
        None,
        now,
    ))?;
    let cli_lines: Vec<String> = serde_json::from_value(cli["details"].clone())?;
    assert!(
        cli_lines
            .iter()
            .any(|line| line == "Token Plan · 1 credits")
    );
    assert!(
        cli_lines
            .iter()
            .any(|line| line == "Remaining · 50474251078 credits")
    );
    Ok(())
}

#[test]
fn registry_enables_wal_and_read_only_never_blocks_or_mutates_journal_mode() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let missing_path = temp.path().join("missing/accounts.sqlite3");
    assert!(
        AccountRegistry::open_read_only_with_vault(
            &missing_path,
            jackin_testkit::MemoryVault::shared(),
        )?
        .is_none()
    );
    assert!(!missing_path.exists());

    let path = temp.path().join("usage/accounts.sqlite3");
    let mut rw = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
    let id = rw.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "Platform",
        "org-wal",
    )?;

    let writer = rusqlite::Connection::open(&path)?;
    let mode: String = writer.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    writer.execute_batch("BEGIN IMMEDIATE; UPDATE accounts SET label='Pending';")?;

    let ro =
        AccountRegistry::open_read_only_with_vault(&path, jackin_testkit::MemoryVault::shared())?
            .ok_or("missing registry")?;
    let snapshots = ro.snapshots()?;
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].0.id, id);
    assert_eq!(snapshots[0].0.label, "Platform");

    writer.execute_batch("COMMIT;")?;
    drop(ro);
    drop(writer);
    drop(rw);

    let delete_path = temp.path().join("delete_mode/accounts.sqlite3");
    let delete_dir = delete_path.parent().ok_or("parent")?;
    std::fs::create_dir_all(delete_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(delete_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let raw = rusqlite::Connection::open(&delete_path)?;
    raw.execute_batch(
        "PRAGMA journal_mode=DELETE;
         CREATE TABLE accounts (id TEXT PRIMARY KEY, provider TEXT NOT NULL, label TEXT NOT NULL, email TEXT NULL, email_source TEXT NULL, position INTEGER NOT NULL, preferences TEXT NOT NULL, kind TEXT NOT NULL, fetched_at INTEGER, snapshot TEXT);
         CREATE TABLE admin_keys (account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE, slot TEXT UNIQUE NOT NULL);",
    )?;
    drop(raw);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&delete_path, std::fs::Permissions::from_mode(0o600))?;
    }
    let ro_delete = AccountRegistry::open_read_only_with_vault(
        &delete_path,
        jackin_testkit::MemoryVault::shared(),
    )?
    .ok_or("missing delete db")?;
    assert!(ro_delete.snapshots()?.is_empty());
    drop(ro_delete);
    let check = rusqlite::Connection::open(&delete_path)?;
    let mode_after: String = check.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    assert_eq!(mode_after.to_ascii_lowercase(), "delete");
    Ok(())
}

#[test]
fn email_precedence_and_nickname_sanitization() -> Result<()> {
    for invalid in [
        "",
        "not-an-email",
        "a\u{200b}b@example.com",
        "a\u{200d}b@example.com",
        "a\u{202e}b@example.com",
        "a\u{2028}b@example.com",
        "a\u{00a0}b@example.com",
        "a\u{3164}b@example.com",
    ] {
        assert!(
            matches!(invalid.parse::<Email>(), Err(ConnectionError::InvalidEmail)),
            "{invalid:?}"
        );
    }
    assert!(Email::parse("  User@Example.COM ").is_some());

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut reg = db(&path, &vault)?;
    let w = jackin_core::CriticalWrite::begin();

    let kimi_id = reg.add(
        &w,
        UsageProvider::Kimi,
        None,
        "Work@Example.com",
        &CandidateIdentity::OAuth(Some("kimi-user-1".to_owned())),
        &bytes("{}"),
    )?;
    let user_email: Email = "work@example.com".parse()?;
    reg.set_user_email(kimi_id, &user_email)?;
    let kimi_row = reg
        .list()?
        .into_iter()
        .find(|row| row.id == kimi_id)
        .ok_or("missing kimi row")?;
    assert_eq!(kimi_row.email.as_ref(), Some(&user_email));
    assert_eq!(kimi_row.email_source, Some(EmailSource::User));
    assert_eq!(kimi_row.label, "");

    let provider_email: Email = "provider@example.com".parse()?;
    reg.record_provider_email(kimi_id, &provider_email)?;
    let kimi_row = reg
        .list()?
        .into_iter()
        .find(|row| row.id == kimi_id)
        .ok_or("missing kimi row")?;
    assert_eq!(kimi_row.email.as_ref(), Some(&provider_email));
    assert_eq!(kimi_row.email_source, Some(EmailSource::Provider));

    let attempted: Email = "manual@example.com".parse()?;
    assert!(matches!(
        reg.set_user_email(kimi_id, &attempted),
        Err(ConnectionError::ProviderEmailImmutable)
    ));
    let kimi_after = reg
        .list()?
        .into_iter()
        .find(|row| row.id == kimi_id)
        .ok_or("missing kimi row")?;
    assert_eq!(kimi_after.email.as_ref(), Some(&provider_email));
    assert_eq!(kimi_after.email_source, Some(EmailSource::Provider));

    let muse_id = reg.add(
        &w,
        UsageProvider::Muse,
        None,
        "My Custom Muse",
        &CandidateIdentity::OAuth(None),
        &bytes("{}"),
    )?;
    let muse_email: Email = "muse@example.com".parse()?;
    reg.record_provider_email(muse_id, &muse_email)?;
    let muse_row = reg
        .list()?
        .into_iter()
        .find(|row| row.id == muse_id)
        .ok_or("missing muse row")?;
    assert_eq!(muse_row.email.as_ref(), Some(&muse_email));
    assert_eq!(muse_row.email_source, Some(EmailSource::Provider));
    assert_eq!(muse_row.label, "My Custom Muse");

    let zai_id = reg.add(
        &w,
        UsageProvider::Zai,
        None,
        "zai@example.com",
        &CandidateIdentity::api_key(&Secret::new("zai-secret-key".into())),
        &bytes("{}"),
    )?;
    let zai_email: Email = "ZAI@example.com".parse()?;
    reg.record_provider_email(zai_id, &zai_email)?;
    let zai_row = reg
        .list()?
        .into_iter()
        .find(|row| row.id == zai_id)
        .ok_or("missing zai row")?;
    assert_eq!(zai_row.email.as_ref(), Some(&zai_email));
    assert_eq!(zai_row.email_source, Some(EmailSource::Provider));
    assert_eq!(zai_row.label, "");
    Ok(())
}

#[test]
fn rename_and_email_validation_sanitize_placeholders_and_invisible_characters() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut reg = db(&path, &vault)?;
    let w = jackin_core::CriticalWrite::begin();

    let kimi_placeholder_id = reg.add(
        &w,
        UsageProvider::Kimi,
        None,
        "CustomBeforeReset",
        &CandidateIdentity::OAuth(Some("kimi-user-placeholder".to_owned())),
        &bytes("{}"),
    )?;
    reg.rename(kimi_placeholder_id, "Kimi Code")?;
    assert_eq!(
        reg.list()?
            .into_iter()
            .find(|row| row.id == kimi_placeholder_id)
            .ok_or("missing renamed kimi row")?
            .label,
        ""
    );
    reg.rename(kimi_placeholder_id, "no email")?;
    assert_eq!(
        reg.list()?
            .into_iter()
            .find(|row| row.id == kimi_placeholder_id)
            .ok_or("missing no-email kimi row")?
            .label,
        ""
    );
    let raw = rusqlite::Connection::open(&path)?;
    raw.execute(
        "UPDATE accounts SET label='Kimi Code' WHERE id=?1",
        [kimi_placeholder_id.to_string()],
    )?;
    drop(raw);
    let placeholder_email: Email = "kimi-placeholder@example.com".parse()?;
    reg.set_user_email(kimi_placeholder_id, &placeholder_email)?;
    let placeholder_row = reg
        .list()?
        .into_iter()
        .find(|row| row.id == kimi_placeholder_id)
        .ok_or("missing kimi placeholder row")?;
    assert_eq!(placeholder_row.email.as_ref(), Some(&placeholder_email));
    assert_eq!(placeholder_row.label, "");

    let kimi_custom_id = reg.add(
        &w,
        UsageProvider::Kimi,
        None,
        "My Custom Kimi",
        &CandidateIdentity::OAuth(Some("kimi-user-custom".to_owned())),
        &bytes("{}"),
    )?;
    let custom_email: Email = "kimi-custom@example.com".parse()?;
    reg.set_user_email(kimi_custom_id, &custom_email)?;
    let custom_row = reg
        .list()?
        .into_iter()
        .find(|row| row.id == kimi_custom_id)
        .ok_or("missing kimi custom row")?;
    assert_eq!(custom_row.email.as_ref(), Some(&custom_email));
    assert_eq!(custom_row.label, "My Custom Kimi");
    reg.rename(kimi_custom_id, "KIMI-CUSTOM@EXAMPLE.COM")?;
    assert_eq!(
        reg.list()?
            .into_iter()
            .find(|row| row.id == kimi_custom_id)
            .ok_or("missing cleared custom kimi row")?
            .label,
        ""
    );
    Ok(())
}

fn seed_legacy_email_registry(path: &Path) -> Result<HashMap<&'static str, Uuid>> {
    use rusqlite::{Connection, params};

    let usage_dir = path.parent().ok_or("missing parent")?;
    std::fs::create_dir_all(usage_dir)?;
    std::fs::set_permissions(usage_dir, std::fs::Permissions::from_mode(0o700))?;
    let mut ids = HashMap::new();
    let conn = Connection::open(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    conn.execute_batch(
        "CREATE TABLE accounts (
            id TEXT PRIMARY KEY, provider TEXT NOT NULL, label TEXT NOT NULL DEFAULT '',
            kind TEXT NOT NULL, identity TEXT, slot TEXT UNIQUE NOT NULL, position INTEGER NOT NULL,
            preferences TEXT NOT NULL DEFAULT '{}', fetched_at INTEGER, snapshot TEXT,
            UNIQUE(provider, kind, identity)
        );
        CREATE TABLE antigravity_enrollments (
            ticket TEXT PRIMARY KEY, email TEXT UNIQUE NOT NULL, expires INTEGER NOT NULL,
            fetched_at INTEGER, snapshot TEXT
        );
        CREATE TABLE refresh_failures (
            id TEXT PRIMARY KEY, slot TEXT NOT NULL, kind TEXT NOT NULL, failures INTEGER NOT NULL,
            retry_at INTEGER NOT NULL, message TEXT NOT NULL, failed_at INTEGER
        );
        CREATE TABLE claude_windows (
            scope TEXT PRIMARY KEY, generation INTEGER NOT NULL, strikes INTEGER NOT NULL, until INTEGER NOT NULL
        );
        CREATE TABLE claude_profile_scopes (
            account TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE, slot TEXT NOT NULL, scope TEXT NOT NULL
        );
        CREATE TABLE reset_claims (
            account TEXT NOT NULL, target TEXT NOT NULL, request TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(account,target)
        );
        CREATE TABLE dashboard_settings (id INTEGER PRIMARY KEY CHECK(id=1), value TEXT NOT NULL);
        CREATE TABLE usage_proxy(id INTEGER PRIMARY KEY CHECK(id=1),slot TEXT NOT NULL);
        CREATE TABLE hubs(id TEXT PRIMARY KEY,address TEXT UNIQUE NOT NULL,slot TEXT NOT NULL,refused INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE mirrors(id TEXT PRIMARY KEY,hub TEXT NOT NULL,login TEXT NOT NULL,auth_index TEXT NOT NULL,workspace TEXT, UNIQUE(hub,login));
        CREATE TABLE retired_slots (slot TEXT PRIMARY KEY);",
    )?;
    let rows: [(&str, &str, &str, &str, Option<&str>); 13] = [
        (
            "claude_email",
            "claude",
            "Claude.One@example.com",
            "oauth",
            Some("org-1"),
        ),
        (
            "codex_email",
            "codex",
            "Codex.One@example.com",
            "oauth",
            Some("acct-1"),
        ),
        ("grok_email", "grok", "Grok.One@example.com", "oauth", None),
        (
            "muse_email",
            "muse",
            "Muse.One@example.com",
            "oauth",
            Some("other"),
        ),
        (
            "opencode_email",
            "opencode",
            "OpenCode.One@example.com",
            "oauth",
            None,
        ),
        (
            "ag_oauth_email",
            "antigravity",
            "AG.OAuth@example.com",
            "oauth",
            None,
        ),
        (
            "codex_nick",
            "codex",
            "Work",
            "oauth",
            Some("acct/Codex.Id@example.com"),
        ),
        (
            "muse_ident",
            "muse",
            "Muse Code Account",
            "oauth",
            Some("muse:Muse.Id@example.com"),
        ),
        (
            "muse_placeholder",
            "muse",
            "Default",
            "oauth",
            Some("muse:opaque"),
        ),
        (
            "ag_statusline",
            "antigravity",
            "ag.sl@example.com",
            "statusline",
            Some("ag.sl@example.com"),
        ),
        ("zai_placeholder", "zai", "default", "key", Some("zai-hash")),
        ("or_nick", "openrouter", "Prod", "key", Some("or-hash")),
        (
            "claude_team",
            "claude",
            "Team Account",
            "oauth",
            Some("bad email@x"),
        ),
    ];
    for (pos, (key, provider, label, kind, identity)) in rows.into_iter().enumerate() {
        let id = Uuid::new_v4();
        let slot = Uuid::new_v4();
        conn.execute(
            "INSERT INTO accounts(id, provider, label, kind, identity, slot, position, preferences)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '{}')",
            params![
                id.to_string(),
                provider,
                label,
                kind,
                identity,
                slot.to_string(),
                i64::try_from(pos)?,
            ],
        )?;
        ids.insert(key, id);
    }
    Ok(ids)
}

async fn verify_hub_email_reconcile(
    path: &Path,
    rw: &mut AccountRegistry,
    vault: &Arc<Vault>,
    legacy_ids: &HashMap<&'static str, Uuid>,
) -> Result<()> {
    use jackin_core::Provider;
    use jackin_testkit::{FakeClock, Method, Route, UsageServer};
    use jackin_usage::onboarding::OwnedLogin;
    use tokio_util::sync::CancellationToken;

    let server = UsageServer::start().await?;
    server.serve(
        Provider::Claude,
        Method::Get,
        "/v0/management/auth-files",
        Route::json(
            200,
            r#"{"files":[
                {"id":"hub-work","provider":"codex","auth_index":"1","email":"WorkHub@example.com","account":"Work"},
                {"id":"hub-dup","provider":"claude","auth_index":"2","email":"DupHub@example.com","account":"duphub@example.com"},
                {"id":"hub-bad","provider":"xai","auth_index":"3","email":"bad email@x","account":"Custom Grok"}
            ]}"#,
        )
        .requires_header("authorization", "Bearer hub-secret"),
    );
    let service = OwnedLogin::new(
        path.to_path_buf(),
        server.endpoints(),
        Arc::new(FakeClock::new()),
        Arc::<Vault>::clone(vault),
    );
    let hub_id = service
        .connect_hub(
            &format!("{}/management.html", server.provider_base(Provider::Claude)),
            &Secret::new("hub-secret".into()),
            None,
            &CancellationToken::new(),
        )
        .await?;
    let hub_version = rw.hub_version(hub_id)?;
    let updated_listing: jackin_usage::accounts::hubs::Listing = serde_json::from_value(json!({
        "files": [
            {"id":"hub-work","provider":"codex","auth_index":"1","email":"WorkHub2@example.com","account":"Ignored"},
            {"id":"hub-dup","provider":"claude","auth_index":"2","email":"DupHub@example.com","account":"duphub@example.com"},
            {"id":"hub-bad","provider":"xai","auth_index":"3","email":"bad email@x","account":"Custom Grok"}
        ]
    }))?;
    rw.sync_hub(hub_id, hub_version, &updated_listing)?;
    let mirrors = rw.list()?;
    let work = mirrors
        .iter()
        .find(|r| r.label == "Work" && !legacy_ids.values().any(|&id| id == r.id))
        .ok_or("missing Work mirror")?;
    assert_eq!(
        work.email.as_ref().map(Email::as_str),
        Some("workhub2@example.com")
    );
    assert_eq!(work.email_source, Some(EmailSource::Provider));
    let bad = mirrors
        .iter()
        .find(|r| r.provider == UsageProvider::Grok && !legacy_ids.values().any(|&id| id == r.id))
        .ok_or("missing Grok mirror")?;
    assert_eq!(bad.email, None);
    assert_eq!(bad.label, "bad email@x");
    let dup = mirrors
        .iter()
        .find(|r| r.email.as_ref().map(Email::as_str) == Some("duphub@example.com"))
        .ok_or("missing DupHub mirror")?;
    assert_eq!(dup.label, "");
    assert_eq!(dup.email_source, Some(EmailSource::Provider));
    Ok(())
}

#[tokio::test]
async fn legacy_registry_migrates_backfills_and_auto_upgrades_read_only() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let vault = Arc::new(Vault::default());
    let ids = seed_legacy_email_registry(&path)?;

    let ro = AccountRegistry::open_read_only_with_vault(&path, Arc::<Vault>::clone(&vault))?
        .ok_or("missing migrated registry")?;
    let list = ro.list()?;
    let row = |key: &'static str| list.iter().find(|r| r.id == ids[key]).ok_or(key);
    for (key, expected_email) in [
        ("claude_email", "claude.one@example.com"),
        ("codex_email", "codex.one@example.com"),
        ("grok_email", "grok.one@example.com"),
        ("muse_email", "muse.one@example.com"),
        ("opencode_email", "opencode.one@example.com"),
        ("ag_oauth_email", "ag.oauth@example.com"),
        ("muse_ident", "muse.id@example.com"),
        ("ag_statusline", "ag.sl@example.com"),
    ] {
        let r = row(key)?;
        assert_eq!(
            r.email.as_ref().map(Email::as_str),
            Some(expected_email),
            "{key}"
        );
        assert_eq!(r.email_source, Some(EmailSource::Provider), "{key}");
        assert_eq!(r.label, "", "{key}");
    }
    let codex_nick = row("codex_nick")?;
    assert_eq!(
        codex_nick.email.as_ref().map(Email::as_str),
        Some("codex.id@example.com")
    );
    assert_eq!(codex_nick.email_source, Some(EmailSource::Provider));
    assert_eq!(codex_nick.label, "Work");
    assert_eq!(row("muse_placeholder")?.email, None);
    assert_eq!(row("muse_placeholder")?.label, "");
    assert_eq!(row("zai_placeholder")?.email, None);
    assert_eq!(row("zai_placeholder")?.label, "");
    assert_eq!(row("or_nick")?.email, None);
    assert_eq!(row("or_nick")?.label, "Prod");
    let claude_team = row("claude_team")?;
    assert_eq!(claude_team.email, None);
    assert_eq!(claude_team.email_source, None);
    assert_eq!(claude_team.label, "Team Account");
    drop(ro);

    let mut rw = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let provider_email: Email = "override@example.com".parse()?;
    assert!(matches!(
        rw.set_user_email(ids["claude_email"], &provider_email),
        Err(ConnectionError::ProviderEmailImmutable)
    ));
    let team_email: Email = "team.manual@example.com".parse()?;
    rw.set_user_email(ids["claude_team"], &team_email)?;
    let updated_team = rw
        .list()?
        .into_iter()
        .find(|r| r.id == ids["claude_team"])
        .ok_or("missing team")?;
    assert_eq!(updated_team.email.as_ref(), Some(&team_email));
    assert_eq!(updated_team.email_source, Some(EmailSource::User));
    assert_eq!(updated_team.label, "Team Account");

    verify_hub_email_reconcile(&path, &mut rw, &vault, &ids).await
}
