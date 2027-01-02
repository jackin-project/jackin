// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod antigravity;
pub(crate) use antigravity::EnrollmentTarget;
mod claims;
pub(crate) mod claude_budget;
pub use claude_budget::claude_inter_account_delay;
pub mod hubs;
mod preferences;
pub(crate) mod private;
pub use preferences::{MetricEdit, MetricState};
mod refresh;
mod settings;
pub use refresh::{FailureKind, RefreshFailure};
mod types;
mod vault;

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jackin_core::{CriticalWrite, SecretBytes};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
};
use serde_json::{Value, json};
use thiserror::Error;
use uuid::Uuid;

use crate::credits;
use crate::view::{Note, ViewFilter, build::balance, observed};

pub use crate::dashboard::DashboardSettings;
pub use crate::state::AcquisitionMode;
pub use types::{
    AccountPreferences, CandidateIdentity, ConnectedAccount, CredentialVersion, Email, EmailSource,
    KeyFingerprint, UsageProvider, format_account_display,
};
pub use vault::{CredentialVault, system_vault};

pub const DATABASE_PATH: &str = "usage/accounts.sqlite3";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS accounts (
    id TEXT PRIMARY KEY, provider TEXT NOT NULL, label TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL, identity TEXT, slot TEXT UNIQUE NOT NULL, position INTEGER NOT NULL,
    preferences TEXT NOT NULL DEFAULT '{}', fetched_at INTEGER, snapshot TEXT,
    email TEXT NULL, email_source TEXT NULL CHECK(email_source IN ('provider','user')),
    UNIQUE(provider, kind, identity)
);
CREATE TABLE IF NOT EXISTS antigravity_enrollments (
    ticket TEXT PRIMARY KEY, email TEXT UNIQUE NOT NULL, expires INTEGER NOT NULL,
    fetched_at INTEGER, snapshot TEXT
);
CREATE TRIGGER IF NOT EXISTS cancel_removed_antigravity_enrollment AFTER DELETE ON accounts
WHEN OLD.provider='antigravity' AND OLD.kind='statusline' BEGIN
    DELETE FROM antigravity_enrollments WHERE email=OLD.identity;
END;
CREATE TABLE IF NOT EXISTS refresh_failures (
    id TEXT PRIMARY KEY, slot TEXT NOT NULL, kind TEXT NOT NULL, failures INTEGER NOT NULL,
    retry_at INTEGER NOT NULL, message TEXT NOT NULL, failed_at INTEGER
);
CREATE TRIGGER IF NOT EXISTS clear_removed_failure AFTER DELETE ON accounts BEGIN
    DELETE FROM refresh_failures WHERE id = OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS clear_old_failure AFTER UPDATE OF slot, snapshot ON accounts BEGIN
    DELETE FROM refresh_failures WHERE id = OLD.id;
END;
CREATE TABLE IF NOT EXISTS claude_windows (
    scope TEXT PRIMARY KEY, generation INTEGER NOT NULL, strikes INTEGER NOT NULL, until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS claude_profile_scopes (
    account TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE, slot TEXT NOT NULL, scope TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS clear_claude_profile AFTER DELETE ON accounts BEGIN
    DELETE FROM claude_profile_scopes WHERE account=OLD.id;
END;
CREATE TABLE IF NOT EXISTS reset_claims (
    account TEXT NOT NULL, target TEXT NOT NULL, request TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(account,target)
);
CREATE TRIGGER IF NOT EXISTS clear_removed_claims AFTER DELETE ON accounts BEGIN
    DELETE FROM reset_claims WHERE account=OLD.id;
END;
CREATE TABLE IF NOT EXISTS reset_facts (
    account TEXT PRIMARY KEY, tracked_at INTEGER, claimed_at INTEGER
);
CREATE TRIGGER IF NOT EXISTS clear_reset_facts AFTER DELETE ON accounts BEGIN
    DELETE FROM reset_facts WHERE account=OLD.id;
END;
CREATE TABLE IF NOT EXISTS dashboard_settings (id INTEGER PRIMARY KEY CHECK(id=1), value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS usage_proxy(id INTEGER PRIMARY KEY CHECK(id=1),slot TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS hubs(id TEXT PRIMARY KEY,address TEXT UNIQUE NOT NULL,slot TEXT NOT NULL,refused INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS mirrors(id TEXT PRIMARY KEY,hub TEXT NOT NULL,login TEXT NOT NULL,auth_index TEXT NOT NULL,workspace TEXT, UNIQUE(hub,login));
CREATE TRIGGER IF NOT EXISTS clear_mirror AFTER DELETE ON accounts BEGIN DELETE FROM mirrors WHERE id=OLD.id; END;
CREATE TABLE IF NOT EXISTS admin_keys (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    slot TEXT UNIQUE NOT NULL
);
CREATE TRIGGER IF NOT EXISTS clear_removed_admin_key AFTER DELETE ON accounts BEGIN
    DELETE FROM admin_keys WHERE account_id = OLD.id;
END;
CREATE TABLE IF NOT EXISTS retired_slots (slot TEXT PRIMARY KEY);
";
const JOINED_COLUMNS: &str = "accounts.id, accounts.provider, accounts.label, accounts.position, accounts.preferences, accounts.kind, accounts.email, accounts.email_source";

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error("manage this login on its hub, or remove the local hub connection")]
    HubManaged,
    #[error("the hub refused its management key; replace the management key")]
    HubRefused,
    #[error("usage metadata could not be read or written")]
    Database(#[from] rusqlite::Error),
    #[error("usage metadata or lock is inaccessible")]
    Io(#[from] std::io::Error),
    #[error("usage metadata must be in a private user-owned directory")]
    Private,
    #[error("this Google account is already being connected")]
    EnrollmentPending,
    #[error(
        "the provider listed too many usage windows or saved resets, or a name or reading that is too long"
    )]
    Oversized,
    #[error("usage metadata is invalid")]
    Invalid,
    #[error("unknown usage provider")]
    Provider,
    #[error("this credential type is unavailable for this account")]
    CredentialKind,
    #[error("unlock the OS credential store and retry; on Linux start a Secret Service session")]
    Vault,
    #[error(
        "the credential store is busy or waiting for Keychain access; approve the Keychain prompt and retry"
    )]
    StoreBusy,
    #[error("usage account removed; unlock the credential store and retry cleanup")]
    RemovedPendingCleanup,
    #[error(
        "this sign-in or key is already connected. To add another account, switch accounts on the provider page or use a key for a different account"
    )]
    Duplicate,
    #[error(
        "this Google account is already connected through the Antigravity status line; replace that connection with direct sign-in instead of adding another"
    )]
    DuplicateStatusline,
    #[error(
        "this Google account is already connected with direct sign-in; remove the status-line connection or keep using the existing account"
    )]
    DuplicateDirect,
    #[error("the sign-in belongs to a different account; use Add Account")]
    DifferentIdentity,
    #[error("the usage account changed or was removed; reopen it and retry")]
    Changed,
    #[error("enter a valid email address")]
    InvalidEmail,
    #[error("this account uses a provider-verified email that cannot be changed manually")]
    ProviderEmailImmutable,
    #[error("the credential is missing; sign in again")]
    MissingCredential,
}

#[derive(Debug)]
pub struct AccountRegistry {
    db: Connection,
    directory: PathBuf,
    vault: Arc<dyn CredentialVault>,
    lock_wait: Duration,
}

const LOCK_WAIT: Duration = Duration::from_secs(30);
const LOCK_POLL: Duration = Duration::from_millis(25);

#[derive(Debug)]
pub struct KeptGrant<'a> {
    pub identity: &'a CandidateIdentity,
    pub email: Option<(&'a Email, EmailSource)>,
    pub secret: &'a SecretBytes,
    pub now: i64,
    pub kind: FailureKind,
    pub retry_after: Option<u64>,
    pub message: &'a str,
}

#[derive(Debug)]
pub enum InitialRead<'a> {
    Pending,
    Snapshot(i64, &'a Value),
    Failed {
        at: i64,
        kind: FailureKind,
        retry_after: Option<u64>,
        message: String,
    },
}

pub type StoredSnapshot = (ConnectedAccount, Option<i64>, Option<Value>);

#[derive(Debug, Default)]
pub struct SnapshotBundle {
    pub settings: DashboardSettings,
    pub identities: BTreeMap<Uuid, String>,
    pub entries: Vec<(StoredSnapshot, Option<RefreshFailure>)>,
}

impl SnapshotBundle {
    pub fn selected<'a>(
        &'a self,
        filter: &'a ViewFilter,
    ) -> impl Iterator<Item = (usize, &'a (StoredSnapshot, Option<RefreshFailure>))> + 'a {
        self.entries
            .iter()
            .filter(|((account, _, _), _)| filter.admits_organization(account))
            .enumerate()
            .filter(|(_, ((account, _, _), _))| filter.admits(account))
    }

    pub fn authorized<'a>(
        &'a self,
        filter: &'a ViewFilter,
    ) -> impl Iterator<Item = (usize, &'a (StoredSnapshot, Option<RefreshFailure>))> + 'a {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, ((account, _, _), _))| filter.admits_organization(account))
    }
}

impl AccountRegistry {
    pub fn proxy_configured(&self) -> Result<bool, ConnectionError> {
        Ok(self
            .db
            .query_row("SELECT EXISTS(SELECT 1 FROM usage_proxy)", [], |row| {
                row.get(0)
            })?)
    }

    pub fn open_read_only_with_vault(
        path: &Path,
        vault: Arc<dyn CredentialVault>,
    ) -> Result<Option<Self>, ConnectionError> {
        let existing =
            Self::open_existing(path, OpenFlags::SQLITE_OPEN_READ_ONLY, Arc::clone(&vault))?;
        let Some(existing) = existing else {
            return Ok(None);
        };
        let outdated = existing.needs_schema_migration()?;
        if !outdated {
            return Ok(Some(existing));
        }
        drop(existing);
        drop(Self::open_metadata(path, Arc::clone(&vault))?);
        Self::open_existing(path, OpenFlags::SQLITE_OPEN_READ_ONLY, vault)
    }

    pub(crate) fn needs_schema_migration(&self) -> Result<bool, ConnectionError> {
        Ok(self.db.query_row(
            "SELECT (EXISTS(SELECT 1 FROM pragma_table_info('refresh_failures'))
                AND NOT EXISTS(SELECT 1 FROM pragma_table_info('refresh_failures') WHERE name='failed_at'))
             OR (EXISTS(SELECT 1 FROM pragma_table_info('accounts'))
                AND (NOT EXISTS(SELECT 1 FROM pragma_table_info('accounts') WHERE name='email')
                     OR NOT EXISTS(SELECT 1 FROM pragma_table_info('accounts') WHERE name='email_source')))
             OR NOT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='admin_keys')",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn can_store_readings(&self) -> Result<bool, ConnectionError> {
        let has_reset_facts: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('reset_facts'))",
            [],
            |row| row.get(0),
        )?;
        Ok(has_reset_facts && !self.needs_schema_migration()?)
    }

    pub(crate) fn open_existing(
        path: &Path,
        mode: OpenFlags,
        vault: Arc<dyn CredentialVault>,
    ) -> Result<Option<Self>, ConnectionError> {
        match std::fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let directory = path.parent().ok_or(ConnectionError::Private)?.to_owned();
        private::check_directory(&directory)?;
        private::check_metadata(&std::fs::symlink_metadata(path)?)?;
        let directory = directory.canonicalize()?;
        let db = Connection::open_with_flags(
            directory.join(path.file_name().ok_or(ConnectionError::Private)?),
            mode | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(10))?;
        if mode.contains(OpenFlags::SQLITE_OPEN_READ_WRITE) {
            db.pragma_update(None, "journal_mode", "WAL")?;
        }
        Ok(Some(Self {
            db,
            directory,
            vault,
            lock_wait: LOCK_WAIT,
        }))
    }

    pub fn with_vault(
        path: &Path,
        vault: Arc<dyn CredentialVault>,
    ) -> Result<Self, ConnectionError> {
        let registry = Self::open_metadata(path, vault)?;
        let _cleanup = registry.clean_idle_slots();
        Ok(registry)
    }

    fn open_metadata(
        path: &Path,
        vault: Arc<dyn CredentialVault>,
    ) -> Result<Self, ConnectionError> {
        let directory = path.parent().ok_or(ConnectionError::Private)?.to_owned();
        private::directory(&directory)?;
        let _private_file = private::file(path)?;
        let directory = directory.canonicalize()?;
        let mut db = Connection::open_with_flags(
            directory.join(path.file_name().ok_or(ConnectionError::Private)?),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.execute_batch(SCHEMA)?;
        let has_failed_at: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('refresh_failures') WHERE name='failed_at')",
            [],
            |row| row.get(0),
        )?;
        if !has_failed_at {
            db.execute("DROP TABLE IF EXISTS refresh_failures", [])?;
            db.execute(
                "CREATE TABLE IF NOT EXISTS refresh_failures (
                    id TEXT PRIMARY KEY, slot TEXT NOT NULL, kind TEXT NOT NULL, failures INTEGER NOT NULL,
                    retry_at INTEGER NOT NULL, message TEXT NOT NULL, failed_at INTEGER
                )",
                [],
            )?;
        }
        migrate_account_emails(&mut db)?;
        let registry = Self {
            db,
            directory,
            vault,
            lock_wait: LOCK_WAIT,
        };
        Ok(registry)
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    pub fn list(&self) -> Result<Vec<ConnectedAccount>, ConnectionError> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {JOINED_COLUMNS} FROM accounts ORDER BY accounts.position, accounts.id"
        ))?;
        Ok(stmt.query_map([], account)?.collect::<Result<_, _>>()?)
    }

    pub fn identities(&self) -> Result<BTreeMap<Uuid, String>, ConnectionError> {
        let mut stmt = self.db.prepare(
            "SELECT id,CASE WHEN provider='antigravity' THEN lower(identity) ELSE identity END
             FROM accounts WHERE identity IS NOT NULL",
        )?;
        Ok(stmt
            .query_map([], |row| Ok((uuid(row, 0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    pub fn version(&self, id: Uuid) -> Result<CredentialVersion, ConnectionError> {
        self.db
            .query_row(
                "SELECT slot FROM accounts WHERE id=?1",
                [id.to_string()],
                |r| uuid(r, 0),
            )
            .optional()?
            .map(CredentialVersion)
            .ok_or(ConnectionError::Changed)
    }

    pub fn uses_api_key(&self, id: Uuid) -> Result<bool, ConnectionError> {
        self.db
            .query_row(
                "SELECT kind='key' FROM accounts WHERE id=?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(ConnectionError::Changed)
    }

    pub fn credential(
        &self,
        id: Uuid,
    ) -> Result<(CredentialVersion, SecretBytes), ConnectionError> {
        loop {
            let (slot, statusline) = self
                .db
                .query_row(
                    "SELECT slot,kind='statusline' FROM accounts WHERE id=?1",
                    [id.to_string()],
                    |row| Ok((uuid(row, 0)?, row.get::<_, bool>(1)?)),
                )
                .optional()?
                .ok_or(ConnectionError::Changed)?;
            if statusline {
                return Err(ConnectionError::CredentialKind);
            }
            match self.vault.load(slot) {
                Err(ConnectionError::MissingCredential) if self.version(id)?.0 != slot => {}
                loaded => return Ok((CredentialVersion(slot), loaded?)),
            }
        }
    }

    fn mutation_lock(&self, wait: Option<Duration>) -> Result<File, ConnectionError> {
        lock_file(&self.directory.join("credentials.lock"), wait)
    }

    pub(crate) fn renewal_file(&self, id: Uuid) -> Result<File, ConnectionError> {
        self.version(id)?;
        private::file(&self.directory.join(format!("renew-{id}.lock")))
    }

    pub fn hub_account_ids(&self) -> Result<std::collections::BTreeSet<Uuid>, ConnectionError> {
        let mut stmt = self.db.prepare("SELECT id FROM mirrors")?;
        let mut rows = stmt.query([])?;
        let mut ids = std::collections::BTreeSet::new();
        while let Some(row) = rows.next()? {
            ids.insert(uuid(row, 0)?);
        }
        Ok(ids)
    }

    pub fn claim_hub_sync(&self, now: i64) -> Result<bool, ConnectionError> {
        let mut file = private::file(&self.directory.join("hub-sync.stamp"))?;
        file.lock()?;
        let mut text = String::new();
        std::io::Read::read_to_string(&mut file, &mut text)?;
        let due = match text.trim().parse::<i64>() {
            Ok(last) => now >= last.saturating_add(3600),
            Err(_) => true,
        };
        if due {
            file.set_len(0)?;
            std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0))?;
            std::io::Write::write_all(&mut file, now.to_string().as_bytes())?;
            file.sync_all()?;
        }
        Ok(due)
    }

    pub fn mark_hub_synced(&self, now: i64) -> Result<(), ConnectionError> {
        let mut file = private::file(&self.directory.join("hub-sync.stamp"))?;
        file.lock()?;
        file.set_len(0)?;
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0))?;
        std::io::Write::write_all(&mut file, now.to_string().as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    pub fn add(
        &mut self,
        write: &CriticalWrite,
        provider: UsageProvider,
        email: Option<(&Email, EmailSource)>,
        label: &str,
        identity: &CandidateIdentity,
        secret: &SecretBytes,
    ) -> Result<Uuid, ConnectionError> {
        self.add_candidate(
            write,
            provider,
            email,
            label,
            identity,
            secret,
            InitialRead::Pending,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "explicit account registration metadata fields"
    )]
    pub fn add_with_snapshot(
        &mut self,
        write: &CriticalWrite,
        provider: UsageProvider,
        email: Option<(&Email, EmailSource)>,
        label: &str,
        identity: &CandidateIdentity,
        secret: &SecretBytes,
        reading: (i64, &Value),
    ) -> Result<Uuid, ConnectionError> {
        self.add_candidate(
            write,
            provider,
            email,
            label,
            identity,
            secret,
            InitialRead::Snapshot(reading.0, reading.1),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "explicit account registration metadata fields"
    )]
    pub fn add_candidate(
        &mut self,
        write: &CriticalWrite,
        provider: UsageProvider,
        email: Option<(&Email, EmailSource)>,
        label: &str,
        identity: &CandidateIdentity,
        secret: &SecretBytes,
        initial: InitialRead<'_>,
    ) -> Result<Uuid, ConnectionError> {
        let label = sanitize_label(provider, label, email.map(|(value, _)| value));
        let (kind, identity) = identity.parts(provider)?;
        let identity = identity.as_deref();
        let email_value = email.map(|(value, _)| value.as_str());
        let email_source = email.map(|(_, source)| source.as_str());
        let id = Uuid::new_v4();
        self.install(write, secret, |tx, slot| {
            reject_duplicate(tx, provider, kind, identity, id)?;
            reject_cross_kind(tx, provider, kind, identity, id)?;
            tx.execute(
                "INSERT INTO accounts(id, provider, email, email_source, label, kind, identity, slot, position)
                SELECT ?1,?2,?3,?4,?5,?6,?7,?8,COALESCE(MAX(position),-1)+1 FROM accounts",
                params![
                    id.to_string(),
                    provider.as_str(),
                    email_value,
                    email_source,
                    label,
                    kind,
                    identity,
                    slot.to_string()
                ],
            )?;
            match initial {
                InitialRead::Pending => {}
                InitialRead::Snapshot(at, payload) => {
                    write_snapshot(tx, id, CredentialVersion(slot), at, payload)?;
                }
                InitialRead::Failed {
                    at,
                    kind,
                    retry_after,
                    message,
                } => refresh::write_failure(
                    tx,
                    id,
                    CredentialVersion(slot),
                    at,
                    kind,
                    retry_after,
                    false,
                    &message,
                )?,
            }
            Ok(())
        })?;
        Ok(id)
    }

    pub fn add_browser_snapshot_account(
        &mut self,
        provider: UsageProvider,
        email: Option<(&Email, EmailSource)>,
        label: &str,
        identity: &str,
    ) -> Result<Uuid, ConnectionError> {
        let label = sanitize_label(provider, label, email.map(|(value, _)| value));
        let candidate = CandidateIdentity::BrowserSnapshot(identity.to_owned());
        let (kind, identity) = candidate.parts(provider)?;
        let identity = identity
            .ok_or(ConnectionError::CredentialKind)?
            .into_owned();
        let email_value = email.map(|(value, _)| value.as_str());
        let email_source = email.map(|(_, source)| source.as_str());
        let id = Uuid::new_v4();
        let slot = Uuid::new_v4();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        reject_duplicate(&tx, provider, kind, Some(&identity), id)?;
        tx.execute(
            "INSERT INTO accounts(id, provider, email, email_source, label, kind, identity, slot, position)
            SELECT ?1,?2,?3,?4,?5,?6,?7,?8,COALESCE(MAX(position),-1)+1 FROM accounts",
            params![
                id.to_string(),
                provider.as_str(),
                email_value,
                email_source,
                label,
                kind,
                identity,
                slot.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn replace(
        &mut self,
        write: &CriticalWrite,
        id: Uuid,
        expected: CredentialVersion,
        identity: &CandidateIdentity,
        email: Option<(&Email, EmailSource)>,
        secret: &SecretBytes,
    ) -> Result<(), ConnectionError> {
        self.replace_candidate(write, id, expected, identity, email, secret, None)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "explicit account registration metadata fields"
    )]
    pub fn replace_with_snapshot(
        &mut self,
        write: &CriticalWrite,
        id: Uuid,
        expected: CredentialVersion,
        identity: &CandidateIdentity,
        email: Option<(&Email, EmailSource)>,
        secret: &SecretBytes,
        reading: (i64, &Value),
    ) -> Result<(), ConnectionError> {
        self.replace_candidate(write, id, expected, identity, email, secret, Some(reading))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "explicit account registration metadata fields"
    )]
    pub fn replace_candidate(
        &mut self,
        write: &CriticalWrite,
        id: Uuid,
        expected: CredentialVersion,
        identity: &CandidateIdentity,
        email: Option<(&Email, EmailSource)>,
        secret: &SecretBytes,
        snapshot: Option<(i64, &Value)>,
    ) -> Result<(), ConnectionError> {
        self.install(write, secret, |tx, slot| {
            let (provider, old_kind, known): (String, String, Option<String>) = tx
                .query_row(
                    "SELECT provider,kind,identity FROM accounts WHERE id=?1 AND slot=?2",
                    params![id.to_string(), expected.0.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .ok_or(ConnectionError::Changed)?;
            let provider = provider.parse()?;
            let (kind, candidate) = identity.parts(provider)?;
            let candidate = candidate.as_deref();
            let same_account = known
                .as_deref()
                .zip(candidate)
                .is_some_and(|(known, candidate)| known.eq_ignore_ascii_case(candidate));
            let snapshot = match snapshot {
                Some((at, payload)) if same_account => {
                    Some((at, with_history(tx, id, provider, at, payload)?))
                }
                Some((at, payload)) => Some((at, payload.clone())),
                None => None,
            };
            if converts_statusline(provider, &old_kind, kind) {
                convert_statusline(tx, id, expected, slot, known.as_deref(), candidate)?;
                tx.execute(
                    "UPDATE accounts SET fetched_at=NULL, snapshot=NULL WHERE id=?1",
                    [id.to_string()],
                )?;
                if let Some((email, source)) = email {
                    apply_candidate_email(tx, id, provider, email, source)?;
                }
                if let Some((at, payload)) = &snapshot {
                    write_snapshot(tx, id, CredentialVersion(slot), *at, payload)?;
                }
                return Ok(());
            }
            if kind != old_kind {
                return Err(ConnectionError::CredentialKind);
            }
            if kind == "oauth" && known.is_some() && candidate != known.as_deref() {
                return Err(ConnectionError::DifferentIdentity);
            }
            reject_duplicate(tx, provider, kind, candidate, id)?;
            tx.execute(
                "UPDATE accounts SET identity=?1, fetched_at=NULL, snapshot=NULL WHERE id=?2",
                params![candidate, id.to_string()],
            )?;
            if let Some((email, source)) = email {
                apply_candidate_email(tx, id, provider, email, source)?;
            }
            replace_slot(tx, id, expected, slot)?;
            if let Some((at, payload)) = &snapshot {
                write_snapshot(tx, id, CredentialVersion(slot), *at, payload)?;
            }
            Ok(())
        })
        .map(|_| ())
    }

    pub fn replace_grant_keeping_reading(
        &mut self,
        write: &CriticalWrite,
        id: Uuid,
        expected: CredentialVersion,
        grant: KeptGrant<'_>,
    ) -> Result<(), ConnectionError> {
        self.install(write, grant.secret, |tx, slot| {
            let (provider, old_kind, known): (String, String, Option<String>) = tx
                .query_row(
                    "SELECT provider,kind,identity FROM accounts WHERE id=?1 AND slot=?2",
                    params![id.to_string(), expected.0.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?
                .ok_or(ConnectionError::Changed)?;
            let provider = provider.parse()?;
            let (kind_name, candidate) = grant.identity.parts(provider)?;
            let candidate = candidate.as_deref();
            if converts_statusline(provider, &old_kind, kind_name) {
                convert_statusline(tx, id, expected, slot, known.as_deref(), candidate)?;
            } else {
                if kind_name != old_kind {
                    return Err(ConnectionError::CredentialKind);
                }
                if kind_name == "oauth" && known.is_some() && candidate != known.as_deref() {
                    return Err(ConnectionError::DifferentIdentity);
                }
                reject_duplicate(tx, provider, kind_name, candidate, id)?;
                tx.execute(
                    "UPDATE accounts SET identity=?1 WHERE id=?2",
                    params![candidate, id.to_string()],
                )?;
                replace_slot(tx, id, expected, slot)?;
            }
            if let Some((email, source)) = grant.email {
                apply_candidate_email(tx, id, provider, email, source)?;
            }
            refresh::write_failure(
                tx,
                id,
                CredentialVersion(slot),
                grant.now,
                grant.kind,
                grant.retry_after,
                false,
                grant.message,
            )?;
            Ok(())
        })
        .map(|_| ())
    }

    pub fn rotate(
        &mut self,
        write: &CriticalWrite,
        id: Uuid,
        expected: CredentialVersion,
        secret: &SecretBytes,
    ) -> Result<CredentialVersion, ConnectionError> {
        self.install_within(None, write, secret, |tx, slot| {
            replace_slot(tx, id, expected, slot)
        })
    }

    fn install(
        &mut self,
        write: &CriticalWrite,
        secret: &SecretBytes,
        change: impl FnOnce(&Connection, Uuid) -> Result<(), ConnectionError>,
    ) -> Result<CredentialVersion, ConnectionError> {
        self.install_within(Some(self.lock_wait), write, secret, change)
    }

    fn install_within(
        &mut self,
        wait: Option<Duration>,
        _write: &CriticalWrite,
        secret: &SecretBytes,
        change: impl FnOnce(&Connection, Uuid) -> Result<(), ConnectionError>,
    ) -> Result<CredentialVersion, ConnectionError> {
        let _lock = self.mutation_lock(wait)?;
        let slot = Uuid::new_v4();
        self.db
            .execute("INSERT INTO retired_slots VALUES (?1)", [slot.to_string()])?;
        let result = (|| {
            self.vault.store(slot, secret)?;
            let tx = self
                .db
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            change(&tx, slot)?;
            tx.execute(
                "DELETE FROM retired_slots WHERE slot=?1",
                [slot.to_string()],
            )?;
            tx.commit()?;
            Ok(CredentialVersion(slot))
        })();
        let _cleanup = self.drain_retired();
        result
    }

    pub fn rename(&self, id: Uuid, label: &str) -> Result<(), ConnectionError> {
        let row: Option<(String, Option<String>)> = self
            .db
            .query_row(
                "SELECT provider, email FROM accounts WHERE id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (provider_str, email_raw) = row.ok_or(ConnectionError::Changed)?;
        let provider: UsageProvider = provider_str.parse()?;
        let email = email_raw.as_deref().and_then(Email::parse);
        let next_label = sanitize_label(provider, label, email.as_ref());
        changed(self.db.execute(
            "UPDATE accounts SET label=?1 WHERE id=?2",
            params![next_label, id.to_string()],
        )?)
    }

    pub fn set_user_email(&mut self, id: Uuid, email: &Email) -> Result<(), ConnectionError> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, Option<String>, String)> = tx
            .query_row(
                "SELECT provider, email_source, label FROM accounts WHERE id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (provider_str, source, label) = row.ok_or(ConnectionError::Changed)?;
        let provider: UsageProvider = provider_str.parse()?;
        if source.as_deref() == Some(EmailSource::Provider.as_str()) {
            return Err(ConnectionError::ProviderEmailImmutable);
        }
        let next_label = sanitize_label(provider, &label, Some(email));
        changed(tx.execute(
            "UPDATE accounts SET email=?1, email_source=?2, label=?3 WHERE id=?4",
            params![
                email.as_str(),
                EmailSource::User.as_str(),
                next_label,
                id.to_string()
            ],
        )?)?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_provider_email(
        &mut self,
        id: Uuid,
        email: &Email,
    ) -> Result<(), ConnectionError> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT provider, label FROM accounts WHERE id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (provider_str, label) = row.ok_or(ConnectionError::Changed)?;
        let provider = provider_str.parse()?;
        apply_candidate_email(&tx, id, provider, email, EmailSource::Provider)?;
        let next_label = sanitize_label(provider, &label, Some(email));
        if next_label != label {
            tx.execute(
                "UPDATE accounts SET label=?1 WHERE id=?2",
                params![next_label, id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_discovered_nickname(
        &mut self,
        id: Uuid,
        nickname: &str,
    ) -> Result<(), ConnectionError> {
        let trimmed = nickname.trim();
        if trimmed.is_empty() || Email::parse(trimmed).is_some() {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT provider, label FROM accounts WHERE id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (provider_str, label) = row.ok_or(ConnectionError::Changed)?;
        let provider: UsageProvider = provider_str.parse()?;
        if provider.is_generic_placeholder_label(trimmed) {
            return Ok(());
        }
        if label.trim().is_empty() || provider.is_generic_placeholder_label(&label) {
            tx.execute(
                "UPDATE accounts SET label=?1 WHERE id=?2",
                params![trimmed, id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_missing_oauth_identity(
        &self,
        id: Uuid,
        identity: &str,
    ) -> Result<(), ConnectionError> {
        let trimmed = identity.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let current: Option<(String, String, Option<String>)> = self
            .db
            .query_row(
                "SELECT provider, kind, identity FROM accounts WHERE id=?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((provider_str, kind, None)) = current else {
            return Ok(());
        };
        if kind != "oauth" {
            return Ok(());
        }
        let Ok(provider) = provider_str.parse::<UsageProvider>() else {
            return Ok(());
        };
        if reject_duplicate(&self.db, provider, &kind, Some(trimmed), id).is_ok() {
            self.db.execute(
                "UPDATE accounts SET identity=?1 WHERE id=?2 AND identity IS NULL",
                params![trimmed, id.to_string()],
            )?;
        }
        Ok(())
    }

    pub fn set_preferences(
        &self,
        id: Uuid,
        prefs: &AccountPreferences,
    ) -> Result<(), ConnectionError> {
        let mut normalized = prefs.clone();
        normalized
            .pinned
            .retain(|id| !normalized.hidden.contains(id));
        let mut seen = std::collections::BTreeSet::new();
        normalized.metric_order.retain(|id| seen.insert(id.clone()));
        let json = serde_json::to_string(&normalized).map_err(|_| ConnectionError::Invalid)?;
        changed(self.db.execute(
            "UPDATE accounts SET preferences=?1 WHERE id=?2",
            params![json, id.to_string()],
        )?)
    }

    pub fn reorder(&mut self, ids: &[Uuid]) -> Result<(), ConnectionError> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = tx.query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))?;
        let count = usize::try_from(count).map_err(|_| ConnectionError::Invalid)?;
        if ids.len() != count
            || ids.iter().collect::<std::collections::BTreeSet<_>>().len() != count
        {
            return Err(ConnectionError::Changed);
        }
        for (i, id) in (0_i64..).zip(ids) {
            changed(tx.execute(
                "UPDATE accounts SET position=?1 WHERE id=?2",
                params![i, id.to_string()],
            )?)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_admin_key(
        &mut self,
        write: &CriticalWrite,
        id: Uuid,
        key: &jackin_core::Secret,
    ) -> Result<(), ConnectionError> {
        let provider: UsageProvider = self
            .db
            .query_row(
                "SELECT provider FROM accounts WHERE id=?1",
                [id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or(ConnectionError::Changed)?
            .parse()?;
        let validated = crate::admin_api::validate_admin_key(provider, key)?;
        let secret = SecretBytes::new(validated.expose().as_bytes().to_vec());
        self.install(write, &secret, |tx, slot| {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1 AND kind='browser-snapshot')",
                [id.to_string()],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(ConnectionError::CredentialKind);
            }
            tx.execute(
                "INSERT INTO retired_slots SELECT slot FROM admin_keys WHERE account_id=?1",
                [id.to_string()],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO admin_keys(account_id, slot) VALUES (?1, ?2)",
                params![id.to_string(), slot.to_string()],
            )?;
            let kind = serde_json::to_string(&FailureKind::Authentication)
                .map_err(|_| ConnectionError::Changed)?;
            tx.execute(
                "DELETE FROM refresh_failures WHERE id=?1 AND kind=?2",
                params![id.to_string(), kind],
            )?;
            Ok(())
        })
        .map(|_| ())
    }

    pub fn admin_key(&self, id: Uuid) -> Result<Option<SecretBytes>, ConnectionError> {
        let slot: Option<Uuid> = self
            .db
            .query_row(
                "SELECT slot FROM admin_keys WHERE account_id=?1",
                [id.to_string()],
                |row| uuid(row, 0),
            )
            .optional()?;
        let Some(slot) = slot else {
            return Ok(None);
        };
        match self.vault.load(slot) {
            Ok(secret) => Ok(Some(secret)),
            Err(ConnectionError::MissingCredential) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn has_admin_key(&self, id: Uuid) -> Result<bool, ConnectionError> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM admin_keys WHERE account_id=?1)",
            [id.to_string()],
            |row| row.get(0),
        )?)
    }

    pub fn admin_key_account_ids(
        &self,
    ) -> Result<std::collections::BTreeSet<Uuid>, ConnectionError> {
        let mut stmt = self.db.prepare("SELECT account_id FROM admin_keys")?;
        let rows = stmt
            .query_map([], |row| uuid(row, 0))?
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        Ok(rows)
    }

    pub fn clear_admin_key(&mut self, id: Uuid) -> Result<(), ConnectionError> {
        let _lock = self.mutation_lock(Some(self.lock_wait))?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let retired = tx.execute(
            "INSERT INTO retired_slots SELECT slot FROM admin_keys WHERE account_id=?1",
            [id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM admin_keys WHERE account_id=?1",
            [id.to_string()],
        )?;
        tx.commit()?;
        if retired == 0 {
            return Ok(());
        }
        self.drain_retired()
            .map_err(|_| ConnectionError::RemovedPendingCleanup)
    }

    pub fn remove(&mut self, id: Uuid) -> Result<(), ConnectionError> {
        let _lock = self.mutation_lock(Some(self.lock_wait))?;
        if self.hub_link(id)?.is_some() {
            return Err(ConnectionError::HubManaged);
        }
        let exists = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1)",
            [id.to_string()],
            |row| row.get::<_, bool>(0),
        )?;
        if exists {
            crate::profile_capture::remove_profile_dir(&self.directory, id)?;
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = id.to_string();
        let retire_admin = tx.execute(
            "INSERT INTO retired_slots SELECT slot FROM admin_keys WHERE account_id=?1",
            [&id],
        )?;
        let retire = tx.execute(
            "INSERT INTO retired_slots SELECT slot FROM accounts WHERE id=?1 AND kind != 'statusline'",
            [&id],
        )?;
        changed(tx.execute("DELETE FROM accounts WHERE id=?1", [&id])?)?;
        tx.commit()?;
        if retire == 0 && retire_admin == 0 {
            return Ok(());
        }
        self.drain_retired()
            .map_err(|_| ConnectionError::RemovedPendingCleanup)
    }

    fn clean_idle_slots(&self) -> Result<(), ConnectionError> {
        if !self
            .db
            .query_row("SELECT EXISTS(SELECT 1 FROM retired_slots)", [], |row| {
                row.get::<_, bool>(0)
            })?
        {
            return Ok(());
        }
        let lock = private::file(&self.directory.join("credentials.lock"))?;
        match lock.try_lock() {
            Ok(()) => self.drain_retired(),
            Err(std::fs::TryLockError::WouldBlock) => Ok(()),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    pub fn clean_retired(&mut self) -> Result<(), ConnectionError> {
        let _lock = self.mutation_lock(Some(self.lock_wait))?;
        self.drain_retired()
    }

    fn drain_retired(&self) -> Result<(), ConnectionError> {
        let mut stmt = self.db.prepare("SELECT slot FROM retired_slots")?;
        let slots = stmt
            .query_map([], |r| uuid(r, 0))?
            .collect::<Result<Vec<_>, _>>()?;
        for slot in slots {
            self.vault.delete(slot)?;
            self.db.execute(
                "DELETE FROM retired_slots WHERE slot=?1",
                [slot.to_string()],
            )?;
        }
        Ok(())
    }

    pub fn put_snapshot(
        &self,
        id: Uuid,
        expected: CredentialVersion,
        fetched_at: i64,
        payload: &Value,
    ) -> Result<(), ConnectionError> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        write_snapshot(&tx, id, expected, fetched_at, payload)?;
        tx.commit()?;
        Ok(())
    }

    pub fn put_snapshot_if_unchanged(
        &self,
        id: Uuid,
        expected: CredentialVersion,
        expected_snapshot: &Value,
        fetched_at: i64,
        payload: &Value,
    ) -> Result<(), ConnectionError> {
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let current: Option<Option<String>> = tx
            .query_row(
                "SELECT snapshot FROM accounts WHERE id=?1 AND slot=?2",
                params![id.to_string(), expected.0.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let current = current
            .flatten()
            .map(|raw| serde_json::from_str::<Value>(&raw).map_err(|error| bad(0, error)))
            .transpose()?;
        if current.as_ref() != Some(expected_snapshot) {
            return Err(ConnectionError::Changed);
        }
        write_snapshot(&tx, id, expected, fetched_at, payload)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn put_browser_snapshot(
        &mut self,
        id: Uuid,
        version: CredentialVersion,
        fetched_at: i64,
        payload: &Value,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<bool, ConnectionError> {
        if cancel.is_cancelled() {
            return Ok(false);
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if cancel.is_cancelled() {
            return Ok(false);
        }
        write_snapshot(&tx, id, version, fetched_at, payload)?;
        if cancel.is_cancelled() {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn snapshots(&self) -> Result<Vec<StoredSnapshot>, ConnectionError> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {JOINED_COLUMNS}, accounts.fetched_at, accounts.snapshot FROM accounts ORDER BY accounts.position, accounts.id"
        ))?;
        Ok(stmt
            .query_map([], |r| {
                let raw: Option<String> = r.get(9)?;
                let snapshot = raw
                    .map(|s| serde_json::from_str(&s).map_err(|e| bad(9, e)))
                    .transpose()?;
                Ok((account(r)?, r.get(8)?, snapshot))
            })?
            .collect::<Result<_, _>>()?)
    }

    pub fn snapshot_bundle(&self) -> Result<SnapshotBundle, ConnectionError> {
        let tx = self.db.unchecked_transaction()?;
        let settings = self.dashboard_settings()?;
        let identities = self.identities()?;
        let snapshots = self.snapshots()?;
        let mut entries = Vec::with_capacity(snapshots.len());
        for snapshot in snapshots {
            let failure = self.failure(snapshot.0.id)?;
            entries.push((snapshot, failure));
        }
        tx.finish()?;
        Ok(SnapshotBundle {
            settings,
            identities,
            entries,
        })
    }
}

fn lock_file(path: &Path, wait: Option<Duration>) -> Result<File, ConnectionError> {
    let f = private::file(path)?;
    let Some(wait) = wait else {
        f.lock()?;
        return Ok(f);
    };
    let deadline = std::time::Instant::now() + wait;
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(ConnectionError::StoreBusy);
                }
                std::thread::park_timeout(LOCK_POLL);
            }
        }
    }
}

struct StoredReading {
    fetched_at: i64,
    snapshot: Value,
    is_tracked: bool,
}

fn stored_reading(db: &Connection, id: Uuid) -> Result<Option<StoredReading>, ConnectionError> {
    let stored = db
        .query_row(
            "SELECT fetched_at,snapshot,
                EXISTS(SELECT 1 FROM reset_facts WHERE account=own.id AND tracked_at=own.fetched_at),
                (SELECT MAX(claimed_at) FROM reset_facts JOIN accounts AS login ON login.id=account
                 WHERE login.id=own.id
                    OR (login.provider=own.provider AND lower(login.email)=lower(own.email)))
             FROM accounts AS own
             WHERE id=?1 AND fetched_at IS NOT NULL AND snapshot IS NOT NULL",
            [id.to_string()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((fetched_at, snapshot, is_tracked, claimed_at)) = stored else {
        return Ok(None);
    };
    let mut snapshot: Value = serde_json::from_str(&snapshot).unwrap_or(Value::Null);
    if let Some(claimed_at) = claimed_at {
        observed::note_claim(&mut snapshot, claimed_at);
    }
    if !is_tracked {
        observed::doubt(&mut snapshot);
    }
    Ok(Some(StoredReading {
        fetched_at,
        snapshot,
        is_tracked,
    }))
}

fn ensure_bounded(
    provider: UsageProvider,
    snapshot: &Value,
    at: i64,
) -> Result<(), ConnectionError> {
    if observed::is_oversized(provider, snapshot, at) {
        return Err(ConnectionError::Oversized);
    }
    Ok(())
}

const CREDIT_HISTORY: &str = "expiredCreditHistory";
const MAX_EXPIRED_CREDITS: usize = 256;

pub(crate) fn credit_history(snapshot: &Value) -> impl Iterator<Item = (&str, &Value)> {
    snapshot[CREDIT_HISTORY]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["key"].as_str()?, row.get("resource")?)))
}

#[derive(Clone, Copy)]
struct WalletObservation {
    at: i64,
    empty: bool,
}

fn note_observation(
    observed: &mut BTreeMap<(Option<String>, String), WalletObservation>,
    snapshot: &Value,
    key: &str,
    resource: &Value,
    fallback: i64,
) {
    let Some(Note::Balance { amount, .. }) = balance(key, resource) else {
        return;
    };
    let (wallet, kind) = credits::wallet_identity(snapshot, key);
    let id = (wallet.map(str::to_owned), kind.to_owned());
    let at = credits::observed_at(resource)
        .or_else(|| {
            credits::is_prepaid_key(key)
                .then(|| credits::prepaid_fetched_at(resource, snapshot))
                .flatten()
        })
        .unwrap_or(fallback);
    let next = WalletObservation {
        at,
        empty: !amount.is_finite() || amount <= 0.0,
    };
    match observed.get_mut(&id) {
        Some(current) if current.at < next.at => *current = next,
        Some(current) if current.at == next.at && next.empty => current.empty = true,
        Some(_) => {}
        None => {
            observed.insert(id, next);
        }
    }
}

fn loss_entry(
    key: &str,
    resource: &Value,
    last_observed_at: i64,
) -> Option<(Option<String>, String, i64, Value)> {
    let Some(Note::Balance {
        amount,
        amount_at_risk_verified: true,
        expires_at: Some(deadline),
        ..
    }) = balance(key, resource)
    else {
        return None;
    };
    if !amount.is_finite() || amount <= 0.0 || key.len() > credits::MAX_LABEL_BYTES {
        return None;
    }
    let (wallet, kind) = credits::identity(key, resource);
    let mut entry = json!({"last_observed_at": resource["last_observed_at"].as_i64().unwrap_or(last_observed_at)});
    credits::copy_loss_fields(
        resource,
        &mut entry,
        &[
            "kind",
            "available",
            "amount",
            "remaining",
            "unit",
            "currency",
            "exponent",
            "expires_at",
            "expiresAt",
            "fetched_at",
            "captured_at",
            "usd",
            "credit_wallet",
        ],
    );
    Some((
        wallet.map(str::to_owned),
        kind.to_owned(),
        deadline.0,
        json!({"key": key, "resource": entry}),
    ))
}

fn insert_history(
    history: &mut BTreeMap<(i64, Option<String>, String), Value>,
    observed: &BTreeMap<(Option<String>, String), WalletObservation>,
    at: i64,
    key: &str,
    resource: &Value,
    last_observed_at: i64,
) {
    let Some((wallet, kind, deadline, entry)) = loss_entry(key, resource, last_observed_at) else {
        return;
    };
    let state = observed.get(&(wallet.clone(), kind.clone()));
    if state.is_some_and(|state| state.empty && state.at < deadline) {
        return;
    }
    let limit = state.map_or(at, |state| state.at);
    if deadline > limit {
        return;
    }
    history.insert((deadline, wallet, kind), entry);
}

fn carry_credit_history(provider: UsageProvider, prior: &StoredReading, at: i64, next: &mut Value) {
    let mut observed = BTreeMap::new();
    for (key, resource) in prior.snapshot["resources"]
        .as_object()
        .into_iter()
        .flatten()
    {
        note_observation(
            &mut observed,
            &prior.snapshot,
            key,
            resource,
            prior.fetched_at,
        );
    }
    for (key, resource) in next["resources"].as_object().into_iter().flatten() {
        note_observation(&mut observed, next, key, resource, at);
    }
    let mut history = BTreeMap::new();
    for (key, resource) in credit_history(&prior.snapshot) {
        insert_history(&mut history, &observed, at, key, resource, prior.fetched_at);
    }
    for (key, resource) in prior.snapshot["resources"]
        .as_object()
        .into_iter()
        .flatten()
    {
        if !resource.is_object() {
            continue;
        }
        let (wallet, kind) = credits::wallet_identity(&prior.snapshot, key);
        let id = (wallet.map(str::to_owned), kind.to_owned());
        let Some(state) = observed.get(&id) else {
            continue;
        };
        let projected = credits::wallet_at(&prior.snapshot, provider, key, state.at)
            .unwrap_or_else(|| resource.clone());
        for loss in credits::losses(&projected) {
            insert_history(
                &mut history,
                &observed,
                at,
                key,
                loss.as_ref(),
                prior.fetched_at,
            );
        }
    }
    if let Some(fields) = next.as_object_mut() {
        fields.remove(CREDIT_HISTORY);
    }
    if !history.is_empty() {
        next[CREDIT_HISTORY] = Value::Array(
            history
                .into_values()
                .rev()
                .take(MAX_EXPIRED_CREDITS)
                .collect(),
        );
        while ensure_bounded(provider, next, at).is_err() {
            let Some(entries) = next[CREDIT_HISTORY].as_array_mut() else {
                break;
            };
            if entries.len() <= 1 {
                if let Some(fields) = next.as_object_mut() {
                    fields.remove(CREDIT_HISTORY);
                }
                break;
            }
            entries.truncate(entries.len() / 2);
        }
    }
}

fn with_observed_resets(
    db: &Connection,
    id: Uuid,
    at: i64,
    payload: &Value,
) -> Result<Value, ConnectionError> {
    let provider = db
        .query_row(
            "SELECT provider FROM accounts WHERE id=?1",
            [id.to_string()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(ConnectionError::Changed)?
        .parse()?;
    ensure_bounded(provider, payload, at)?;
    let mut payload = payload.clone();
    let stored = stored_reading(db, id)?;
    if let Some(prior) = &stored {
        observed::carry(
            provider,
            prior.fetched_at,
            &prior.snapshot,
            at,
            &mut payload,
        );
        ensure_bounded(provider, &payload, at)?;
        carry_credit_history(provider, prior, at, &mut payload);
    }
    let is_same_old_reading =
        stored.is_some_and(|prior| !prior.is_tracked && prior.fetched_at == at);
    if !is_same_old_reading {
        track_reading(db, id, at)?;
    }
    Ok(payload)
}

fn with_history(
    db: &Connection,
    id: Uuid,
    provider: UsageProvider,
    at: i64,
    payload: &Value,
) -> Result<Value, ConnectionError> {
    ensure_bounded(provider, payload, at)?;
    let mut payload = payload.clone();
    if let Some(prior) = stored_reading(db, id)? {
        let mut merged = payload.clone();
        observed::keep_history(provider, &prior.snapshot, at, &mut merged);
        if ensure_bounded(provider, &merged, at).is_ok() {
            payload = merged;
        } else {
            observed::doubt(&mut payload);
        }
        carry_credit_history(provider, &prior, at, &mut payload);
    }
    track_reading(db, id, at)?;
    Ok(payload)
}

fn track_reading(db: &Connection, id: Uuid, at: i64) -> Result<(), ConnectionError> {
    db.execute(
        "INSERT INTO reset_facts(account,tracked_at) VALUES (?1,?2)
         ON CONFLICT(account) DO UPDATE SET tracked_at=excluded.tracked_at",
        params![id.to_string(), at],
    )?;
    Ok(())
}

fn write_snapshot(
    db: &Connection,
    id: Uuid,
    expected: CredentialVersion,
    at: i64,
    payload: &Value,
) -> Result<(), ConnectionError> {
    let payload = with_observed_resets(db, id, at, payload)?;
    let count=db.execute("UPDATE accounts SET fetched_at=?1,snapshot=?2 WHERE id=?3 AND slot=?4 AND (fetched_at IS NULL OR fetched_at<=?1)",params![at,payload.to_string(),id.to_string(),expected.0.to_string()])?;
    changed(count)
}

fn replace_slot(
    tx: &Connection,
    id: Uuid,
    expected: CredentialVersion,
    slot: Uuid,
) -> Result<(), ConnectionError> {
    changed(tx.execute(
        "UPDATE accounts SET slot=?1 WHERE id=?2 AND slot=?3 AND kind!='statusline'",
        params![slot.to_string(), id.to_string(), expected.0.to_string()],
    )?)?;
    tx.execute(
        "INSERT INTO retired_slots VALUES (?1)",
        [expected.0.to_string()],
    )?;
    Ok(())
}

fn converts_statusline(provider: UsageProvider, old_kind: &str, kind: &str) -> bool {
    provider == UsageProvider::Antigravity && old_kind == "statusline" && kind == "oauth"
}

fn convert_statusline(
    tx: &Connection,
    id: Uuid,
    expected: CredentialVersion,
    slot: Uuid,
    known: Option<&str>,
    candidate: Option<&str>,
) -> Result<(), ConnectionError> {
    if let Some(known) = known
        && !candidate.is_some_and(|candidate| candidate.eq_ignore_ascii_case(known))
    {
        return Err(ConnectionError::DifferentIdentity);
    }
    reject_duplicate(tx, UsageProvider::Antigravity, "oauth", candidate, id)?;
    reject_cross_kind(tx, UsageProvider::Antigravity, "oauth", candidate, id)?;
    if let Some(known) = known {
        tx.execute(
            "DELETE FROM antigravity_enrollments WHERE email=?1",
            [known],
        )?;
    }
    changed(tx.execute(
        "UPDATE accounts SET kind='oauth', identity=?1, slot=?2
         WHERE id=?3 AND slot=?4 AND kind='statusline'",
        params![
            candidate,
            slot.to_string(),
            id.to_string(),
            expected.0.to_string()
        ],
    )?)
}

fn reject_duplicate(
    db: &Connection,
    provider: UsageProvider,
    kind: &str,
    identity: Option<&str>,
    except: Uuid,
) -> Result<(), ConnectionError> {
    let found:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM accounts WHERE provider=?1 AND kind=?2 AND identity=?3 AND id<>?4)",params![provider.as_str(),kind,identity,except.to_string()],|r|r.get(0))?;
    if found {
        return Err(ConnectionError::Duplicate);
    }
    Ok(())
}

fn reject_cross_kind(
    db: &Connection,
    provider: UsageProvider,
    kind: &str,
    identity: Option<&str>,
    except: Uuid,
) -> Result<(), ConnectionError> {
    if provider != UsageProvider::Antigravity {
        return Ok(());
    }
    let Some(identity) = identity else {
        return Ok(());
    };
    let other: Option<String> = db
        .query_row(
            "SELECT kind FROM accounts
             WHERE provider='antigravity' AND kind<>?1 AND lower(identity)=lower(?2) AND id<>?3
             ORDER BY position LIMIT 1",
            params![kind, identity, except.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    match other.as_deref() {
        None => Ok(()),
        Some("statusline") => Err(ConnectionError::DuplicateStatusline),
        Some(_) => Err(ConnectionError::DuplicateDirect),
    }
}

fn sanitize_label<'a>(provider: UsageProvider, label: &'a str, email: Option<&Email>) -> &'a str {
    let trimmed = label.trim();
    if trimmed.eq_ignore_ascii_case("no email")
        || provider.is_generic_placeholder_label(trimmed)
        || email.is_some_and(|email| trimmed.eq_ignore_ascii_case(email.as_str()))
    {
        ""
    } else {
        trimmed
    }
}

fn apply_candidate_email(
    tx: &Connection,
    id: Uuid,
    provider: UsageProvider,
    email: &Email,
    source: EmailSource,
) -> Result<(), ConnectionError> {
    let current: Option<(Option<String>, String)> = tx
        .query_row(
            "SELECT email_source, label FROM accounts WHERE id=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((existing_source, label)) = current else {
        return Err(ConnectionError::Changed);
    };
    if source == EmailSource::User
        && existing_source.as_deref() == Some(EmailSource::Provider.as_str())
    {
        return Ok(());
    }
    let next_label = sanitize_label(provider, &label, Some(email));
    changed(tx.execute(
        "UPDATE accounts SET email=?1, email_source=?2, label=?3 WHERE id=?4",
        params![email.as_str(), source.as_str(), next_label, id.to_string()],
    )?)
}

fn backfilled_provider_email(
    provider: UsageProvider,
    identity: Option<&str>,
    label: &str,
) -> Option<Email> {
    let from_identity = match provider {
        UsageProvider::Antigravity => identity.and_then(Email::parse),
        UsageProvider::ChatGpt => identity
            .and_then(|value| value.split_once('/'))
            .and_then(|(_, right)| Email::parse(right)),
        UsageProvider::Muse => identity
            .and_then(|value| value.strip_prefix("muse:"))
            .and_then(Email::parse),
        UsageProvider::Grok => identity.and_then(Email::parse),
        _ => None,
    };
    from_identity.or_else(|| Email::parse(label))
}

fn migrate_account_emails(db: &mut Connection) -> Result<(), ConnectionError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_email: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('accounts') WHERE name='email')",
        [],
        |row| row.get(0),
    )?;
    let has_source: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('accounts') WHERE name='email_source')",
        [],
        |row| row.get(0),
    )?;
    let mut migrated = false;
    if !has_email {
        tx.execute("ALTER TABLE accounts ADD COLUMN email TEXT NULL", [])?;
        migrated = true;
    }
    if !has_source {
        tx.execute(
            "ALTER TABLE accounts ADD COLUMN email_source TEXT NULL CHECK(email_source IN ('provider','user'))",
            [],
        )?;
        migrated = true;
    }
    if migrated {
        let mut stmt =
            tx.prepare("SELECT id, provider, label, identity FROM accounts WHERE email IS NULL")?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for (id, provider_str, label, identity) in rows {
            let Ok(provider) = provider_str.parse::<UsageProvider>() else {
                continue;
            };
            let backfilled = if provider.is_provider_email_sourced() {
                backfilled_provider_email(provider, identity.as_deref(), &label)
            } else {
                None
            };
            let next_label = sanitize_label(provider, &label, backfilled.as_ref());
            if let Some(email) = backfilled {
                tx.execute(
                    "UPDATE accounts SET email=?1, email_source=?2, label=?3 WHERE id=?4",
                    params![
                        email.as_str(),
                        EmailSource::Provider.as_str(),
                        next_label,
                        id
                    ],
                )?;
            } else if next_label != label {
                tx.execute(
                    "UPDATE accounts SET label=?1 WHERE id=?2",
                    params![next_label, id],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

fn changed(n: usize) -> Result<(), ConnectionError> {
    if n == 0 {
        return Err(ConnectionError::Changed);
    }
    Ok(())
}

fn bad(column: usize, e: impl std::error::Error + Send + Sync + 'static) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e))
}

fn uuid(row: &Row<'_>, column: usize) -> rusqlite::Result<Uuid> {
    Uuid::parse_str(&row.get::<_, String>(column)?).map_err(|e| bad(column, e))
}

fn account(row: &Row<'_>) -> rusqlite::Result<ConnectedAccount> {
    let email_raw: Option<String> = row.get(6)?;
    let source_raw: Option<String> = row.get(7)?;
    let email = email_raw
        .as_deref()
        .map(|s| Email::parse(s).ok_or(ConnectionError::Invalid))
        .transpose()
        .map_err(|e| bad(6, e))?;
    let email_source = source_raw
        .as_deref()
        .map(str::parse::<EmailSource>)
        .transpose()
        .map_err(|e| bad(7, e))?;
    Ok(ConnectedAccount {
        id: uuid(row, 0)?,
        provider: row.get::<_, String>(1)?.parse().map_err(|e| bad(1, e))?,
        email,
        email_source,
        label: row.get(2)?,
        position: row.get(3)?,
        preferences: serde_json::from_str(&row.get::<_, String>(4)?).map_err(|e| bad(4, e))?,
        acquisition: AcquisitionMode::from_account_kind(&row.get::<_, String>(5)?)
            .map_err(|e| bad(5, e))?,
    })
}
