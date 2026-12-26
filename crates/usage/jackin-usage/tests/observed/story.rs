// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;

use jackin_core::{CriticalWrite, Secret, SecretBytes, Timestamp};
use jackin_testkit::MemoryVault;
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, CredentialVersion, UsageProvider,
};
use jackin_usage::view::{Ctx, UsageView, ViewFilter, build, observed_lines, render};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(crate) const OFFSET: i32 = 25_200;
pub(crate) const HOUR: i64 = 3_600;
pub(crate) const DAY: i64 = 24 * HOUR;
pub(crate) const WEEK: i64 = 7 * DAY;
pub(crate) const FULL: i64 = 1_798_152_060;
pub(crate) const EMPTY: i64 = 1_798_154_400;
pub(crate) const END: i64 = 1_798_402_200;

pub(crate) fn window(used: f64, resets_at: i64) -> Value {
    json!({"kind": "consumption", "unit": "percent", "limit": 100.0, "used": used,
        "resets_at": resets_at, "window_seconds": WEEK})
}

#[derive(Clone)]
pub(crate) struct Reading(pub(crate) Value);

impl Reading {
    pub(crate) fn weekly(used: f64, resets_at: i64) -> Reading {
        Reading(json!({"plan": "Pro", "resources": {"weekly": window(used, resets_at)}}))
    }

    pub(crate) fn plan(mut self, plan: Value) -> Reading {
        self.0["plan"] = plan;
        self
    }

    pub(crate) fn with(mut self, key: &str, resource: Value) -> Reading {
        self.0["resources"][key] = resource;
        self
    }

    pub(crate) fn saved(mut self, expiries: &[i64]) -> Reading {
        self.0["resets"] = expiries
            .iter()
            .map(|at| json!({"kind": "weekly", "remaining": 1, "expiresAt": at}))
            .collect();
        self.0["resources"]["rateLimitResets"] =
            json!({"kind": "balance", "unit": "resets", "available": expiries.len()});
        self
    }

    pub(crate) fn plan_read(mut self) -> Reading {
        self.0["confirmed"]["plan"] = json!(true);
        self
    }

    pub(crate) fn saved_read(mut self) -> Reading {
        self.0["confirmed"]["saved_resets"] = json!(true);
        self
    }

    pub(crate) fn all_read(self) -> Reading {
        self.plan_read().saved_read()
    }
}

pub(crate) struct Story {
    dir: tempfile::TempDir,
    pub(crate) db: AccountRegistry,
    pub(crate) id: Uuid,
}

pub(crate) fn secret() -> SecretBytes {
    SecretBytes::new(vec![1])
}

fn identity(provider: UsageProvider) -> CandidateIdentity {
    match provider {
        UsageProvider::Zai | UsageProvider::Mimo => {
            CandidateIdentity::api_key(&Secret::new("tp-fixture".into()))
        }
        _ => CandidateIdentity::OAuth(Some("subject-one".into())),
    }
}

impl Story {
    pub(crate) fn begin(provider: UsageProvider, at: i64, reading: &Reading) -> Result<Story> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("usage/accounts.sqlite3");
        let mut db = AccountRegistry::with_vault(&path, MemoryVault::shared())?;
        let id = db.add_with_snapshot(
            &CriticalWrite::begin(),
            provider,
            None,
            "one@example.com",
            &identity(provider),
            &secret(),
            (at, &reading.0),
        )?;
        Ok(Story { dir, db, id })
    }

    pub(crate) fn path(&self) -> std::path::PathBuf {
        self.dir.path().join("usage/accounts.sqlite3")
    }

    pub(crate) fn version(&self) -> Result<CredentialVersion> {
        Ok(self.db.version(self.id)?)
    }

    pub(crate) fn then(&self, at: i64, reading: &Reading) -> Result<()> {
        Ok(self
            .db
            .put_snapshot(self.id, self.version()?, at, &reading.0)?)
    }

    pub(crate) fn view(&self, filter: &ViewFilter, now: i64) -> Result<UsageView> {
        Ok(build(&self.db, filter, Timestamp(now), OFFSET)?)
    }

    pub(crate) fn text(&self, now: i64) -> Result<String> {
        let view = self.view(&ViewFilter::default(), now)?;
        Ok(render::plain(&observed_lines(
            &view,
            Ctx::new(200).columns(),
        )))
    }

    pub(crate) fn exported(&self, now: i64) -> Result<Value> {
        for (account, fetched_at, snapshot) in self.db.snapshots()? {
            if account.id == self.id {
                return Ok(jackin_usage::export::snapshot_account(
                    &account,
                    fetched_at,
                    snapshot.as_ref(),
                    now,
                )["observed_resets"]
                    .clone());
            }
        }
        Err("no such account".into())
    }

    pub(crate) fn cause(&self, now: i64) -> Result<Option<String>> {
        let exported = self.exported(now)?;
        let shown = self.text(now)?;
        let cause = exported[0]["cause"].as_str().map(str::to_owned);
        let phrase = match cause.as_deref() {
            Some("provider") => "reset by the provider between",
            Some("unknown") => "used fell, cause not known",
            _ => "",
        };
        if cause.is_none() != shown.is_empty() || !shown.contains(phrase) {
            return Err(format!("text and JSON disagree: {shown:?} {exported}").into());
        }
        Ok(cause)
    }
}

pub(crate) const PROVIDER: Option<&str> = Some("provider");
pub(crate) const UNKNOWN: Option<&str> = Some("unknown");
