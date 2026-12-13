// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::{AccountRegistry, ConnectionError, CredentialVersion};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jackin_core::Clock;
use jackin_usage_provider_core::{ClaudeRequestBudget, ProviderError};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

pub(crate) const HOST_SCOPE: &str = "host/claude";

const STORE: ProviderError =
    ProviderError::Decode("could not read or update the Claude request budget");

pub fn claude_inter_account_delay(now: i64, step: usize) -> Duration {
    let mut hasher = Sha256::new();
    hasher.update(now.to_le_bytes());
    hasher.update(u64::try_from(step).unwrap_or(u64::MAX).to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let hash = u64::from_le_bytes(bytes);
    Duration::from_millis(1500 + (hash % 1501))
}

fn jitter_basis_points(scope: &str, now: i64, strikes: u32, generation: i64) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(scope.as_bytes());
    hasher.update([0xff]);
    hasher.update(now.to_le_bytes());
    hasher.update(strikes.to_le_bytes());
    hasher.update(generation.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let hash = u64::from_le_bytes(bytes);
    8500 + (hash % 3001)
}

fn read_window(db: &Connection, scope: &str) -> Result<(i64, i64), ProviderError> {
    db.query_row(
        "SELECT generation,until FROM claude_windows WHERE scope=?1",
        [scope],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(|_| STORE)
    .map(Option::unwrap_or_default)
}

fn arm_scope(
    tx: &Connection,
    scope: &str,
    now: i64,
    retry_after_seconds: Option<u64>,
) -> Result<i64, ProviderError> {
    let (old_until, strikes, generation): (i64, u32, i64) = tx
        .query_row(
            "SELECT until,strikes,generation FROM claude_windows WHERE scope=?1",
            [scope],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|_| STORE)?
        .unwrap_or_default();
    let bp = jitter_basis_points(scope, now, strikes, generation);
    let base = (300_u64 << strikes.min(4)).min(3600);
    let jittered = ((u128::from(base) * u128::from(bp)) / 10_000) as u64;
    let delay = jittered.max(retry_after_seconds.unwrap_or(0)).min(3600);
    let until = old_until.max(now.saturating_add(i64::try_from(delay).unwrap_or(3600)));
    tx.execute(
        "INSERT INTO claude_windows VALUES (?1,1,1,?2) ON CONFLICT(scope) DO UPDATE SET generation=generation+1,strikes=min(strikes+1,16),until=excluded.until",
        params![scope, until],
    )
    .map_err(|_| STORE)?;
    Ok(until)
}

fn reset_scope(tx: &Connection, scope: &str, generation: i64) -> Result<(), ProviderError> {
    tx.execute(
        "UPDATE claude_windows SET until=0,strikes=0,generation=generation+1 WHERE scope=?1 AND generation=?2 AND strikes>0",
        params![scope, generation],
    )
    .map_err(|_| STORE)?;
    Ok(())
}

impl AccountRegistry {
    pub fn claude_host_hold(&self, now: i64) -> Result<Option<i64>, ConnectionError> {
        let until: Option<i64> = self
            .db
            .query_row(
                "SELECT until FROM claude_windows WHERE scope=?1",
                [HOST_SCOPE],
                |row| row.get(0),
            )
            .optional()?;
        Ok(until.filter(|&at| at > now))
    }
}

pub(crate) struct Budget {
    db: Mutex<AccountRegistry>,
    clock: Arc<dyn Clock>,
    scope: String,
    mirror: Option<(Uuid, CredentialVersion)>,
}

fn identity_key(identity: &str) -> String {
    format!(
        "identity/{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(identity.as_bytes()))
    )
}

impl Budget {
    pub(crate) fn candidate(db: AccountRegistry, clock: Arc<dyn Clock>, identity: &str) -> Self {
        Self {
            db: Mutex::new(db),
            clock,
            scope: identity_key(identity),
            mirror: None,
        }
    }

    pub(crate) fn saved(
        db: AccountRegistry,
        clock: Arc<dyn Clock>,
        id: Uuid,
    ) -> Result<Self, ConnectionError> {
        let (kind, identity): (String, Option<String>) = db.db.query_row(
            "SELECT kind,identity FROM accounts WHERE id=?1 AND provider='claude'",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let slot = db.version(id)?;
        let scope = identity
            .as_deref()
            .map_or_else(|| format!("card/{id}/{}", slot.0), identity_key);
        Ok(Self {
            db: Mutex::new(db),
            clock,
            scope,
            mirror: (kind == "hub").then_some((id, slot)),
        })
    }

    fn scope(&self, db: &AccountRegistry) -> Result<String, ProviderError> {
        if let Some((id, slot)) = self.mirror {
            let learned = db
                .db
                .query_row(
                    "SELECT scope FROM claude_profile_scopes WHERE account=?1 AND slot=?2",
                    params![id.to_string(), slot.0.to_string()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| STORE)?;
            if let Some(scope) = learned {
                return Ok(scope);
            }
        }
        Ok(self.scope.clone())
    }
}

impl ClaudeRequestBudget for Budget {
    fn before(&self) -> Result<(String, i64), ProviderError> {
        let db = self.db.lock().map_err(|_| STORE)?;
        let scope = self.scope(&db)?;
        let is_hub = self.mirror.is_some();
        let (host_gen, host_until) = if is_hub {
            (0, 0)
        } else {
            read_window(&db.db, HOST_SCOPE)?
        };
        let (acct_gen, acct_until) = if scope == HOST_SCOPE {
            (host_gen, host_until)
        } else {
            read_window(&db.db, &scope)?
        };
        let now = self.clock.now().0;
        let until = host_until.max(acct_until);
        if until > now {
            return Err(ProviderError::RateLimited {
                retry_after_seconds: Some(until.abs_diff(now)),
            });
        }
        let prefix = if is_hub { "hub" } else { "local" };
        Ok((format!("{prefix}:{host_gen}:{scope}"), acct_gen))
    }

    fn after(
        &self,
        (ticket, acct_gen): (String, i64),
        profile: bool,
        response: &Result<Value, ProviderError>,
    ) -> Result<(), ProviderError> {
        if !matches!(response, Ok(_) | Err(ProviderError::RateLimited { .. })) {
            return Ok(());
        }
        let (prefix, rest) = ticket.split_once(':').ok_or(STORE)?;
        let (host_gen, scope) = rest.split_once(':').ok_or(STORE)?;
        let host_gen: i64 = host_gen.parse().map_err(|_| STORE)?;
        let is_hub = prefix == "hub";
        let mut db = self.db.lock().map_err(|_| STORE)?;
        let tx = db
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORE)?;
        if let Err(ProviderError::RateLimited {
            retry_after_seconds,
        }) = response
        {
            let now = self.clock.now().0;
            let host_until = if is_hub {
                0
            } else {
                arm_scope(&tx, HOST_SCOPE, now, *retry_after_seconds)?
            };
            let acct_until = if scope == HOST_SCOPE {
                host_until
            } else {
                arm_scope(&tx, scope, now, *retry_after_seconds)?
            };
            tx.commit().map_err(|_| STORE)?;
            return Err(ProviderError::RateLimited {
                retry_after_seconds: Some(host_until.max(acct_until).abs_diff(now)),
            });
        }
        if !is_hub {
            reset_scope(&tx, HOST_SCOPE, host_gen)?;
        }
        if scope != HOST_SCOPE {
            reset_scope(&tx, scope, acct_gen)?;
        }
        if let (true, Some((id, slot)), Ok(body)) = (profile, self.mirror, response)
            && let Some((identity, _)) = crate::grants::claude_identity(body)
        {
            tx.execute(
                "INSERT INTO claude_profile_scopes(account,slot,scope) SELECT id,slot,?3 FROM accounts WHERE id=?1 AND slot=?2 ON CONFLICT(account) DO UPDATE SET slot=excluded.slot,scope=excluded.scope",
                params![id.to_string(), slot.0.to_string(), identity_key(&identity)],
            )
            .map_err(|_| STORE)?;
        }
        tx.commit().map_err(|_| STORE)
    }
}
