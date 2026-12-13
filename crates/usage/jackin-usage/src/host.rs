// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use futures::StreamExt;
use futures::stream;
use jackin_core::{Provider, Timestamp};
use jackin_usage_provider_core::Http;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::cache::{Cache, Entry, Good, Hold, fingerprint};
use crate::credential::{Material, Unresolved, resolve};
use crate::deps::UsageDeps;
use crate::dispatch::{Call, Failure, collect, unsupported_without_credentials};
use crate::model::{
    AccountUsage, Freshness, LimitWindow, SCHEMA, UnavailableReason, UsageError, UsageOutcome,
    UsageReport,
};
use crate::request::{Refresh, UsageAccount, UsageRequest};
use crate::window::windows;

const FAN_OUT: usize = 4;
const TTL_SECONDS: i64 = 120;
const CLAUDE_TTL_SECONDS: i64 = 300;

#[derive(Debug)]
pub struct HostUsage {
    deps: UsageDeps,
    http: Http,
}

enum Update {
    Keep,
    Set(Entry),
}

struct Settled {
    usage: AccountUsage,
    update: Update,
}

enum SettleState {
    Done(Settled),
    Fetch {
        material: Material,
        entry: Option<Entry>,
        print: String,
        established: bool,
    },
}

impl HostUsage {
    pub fn endpoints(&self) -> &crate::ProviderEndpoints {
        &self.deps.endpoints
    }

    pub fn new(deps: UsageDeps) -> HostUsage {
        let http = Http::new(deps.endpoints.timeout());
        HostUsage { deps, http }
    }

    pub async fn report(
        &self,
        request: &UsageRequest,
        cancel: &CancellationToken,
    ) -> Result<UsageReport, UsageError> {
        let now = self.deps.clock.now();
        let mut cache = Cache::load(&self.deps).await?;
        let mut claude = Vec::new();
        let mut non_claude = Vec::new();
        for (index, account) in request.accounts.iter().enumerate() {
            let entry = cache.entry(account);
            if account.provider == Provider::Claude {
                claude.push((index, account, entry));
            } else {
                non_claude.push((index, account, entry));
            }
        }
        let non_claude_pending: Vec<_> = non_claude
            .into_iter()
            .map(|(index, account, entry)| async move {
                let settled = self
                    .settle(account, entry, request.refresh, now.0, cancel)
                    .await;
                (index, settled)
            })
            .collect();
        let non_claude_work = stream::iter(non_claude_pending)
            .buffered(FAN_OUT)
            .collect::<Vec<_>>();
        let claude_work = self.settle_claude_batch(claude, request.refresh, now.0, cancel);
        let (non_claude_settled, claude_settled) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(UsageError::Cancelled),
            both = async { tokio::join!(non_claude_work, claude_work) } => both,
        };
        let mut ordered: Vec<Option<Settled>> = (0..request.accounts.len()).map(|_| None).collect();
        for (index, done) in non_claude_settled.into_iter().chain(claude_settled) {
            if let Some(slot) = ordered.get_mut(index) {
                *slot = Some(done);
            }
        }
        let mut accounts = Vec::with_capacity(request.accounts.len());
        for (account, done) in request
            .accounts
            .iter()
            .zip(ordered.into_iter().flatten())
        {
            match done.update {
                Update::Keep => {}
                Update::Set(entry) => cache.put(account, entry),
            }
            accounts.push(done.usage);
        }
        cache.save(&self.deps, cancel).await?;
        Ok(UsageReport {
            schema: SCHEMA,
            generated_at: now,
            accounts,
        })
    }

    async fn settle_claude_batch(
        &self,
        claude: Vec<(usize, &UsageAccount, Option<Entry>)>,
        refresh: Refresh,
        now: i64,
        cancel: &CancellationToken,
    ) -> Vec<(usize, Settled)> {
        let mut out = Vec::with_capacity(claude.len());
        let mut live_fetches = 0usize;
        let mut rate_limited_until: Option<i64> = None;
        for (index, account, entry) in claude {
            let (material, entry, print, established) =
                match self.prepare_settle(account, entry, refresh, now, cancel).await {
                    SettleState::Done(done) => {
                        out.push((index, done));
                        continue;
                    }
                    SettleState::Fetch {
                        material,
                        entry,
                        print,
                        established,
                    } => (material, entry, print, established),
                };
            if let Some(until) = rate_limited_until {
                let done = failed(
                    account,
                    Failure {
                        reason: UnavailableReason::RateLimited {
                            retry_at: Some(Timestamp(until)),
                        },
                        transient: true,
                    },
                    entry,
                    print,
                    now,
                    established,
                );
                out.push((index, done));
                continue;
            }
            if live_fetches > 0 {
                self.deps
                    .clock
                    .sleep(claude_inter_account_delay(now, live_fetches))
                    .await;
            }
            live_fetches = live_fetches.saturating_add(1);
            let (done, limited_until) = self
                .complete_fetch(account, &material, entry, print, now, established)
                .await;
            if let Some(until) = limited_until {
                rate_limited_until = Some(until);
            }
            out.push((index, done));
        }
        out
    }

    async fn settle(
        &self,
        account: &UsageAccount,
        entry: Option<Entry>,
        refresh: Refresh,
        now: i64,
        cancel: &CancellationToken,
    ) -> Settled {
        match self
            .prepare_settle(account, entry, refresh, now, cancel)
            .await
        {
            SettleState::Done(done) => done,
            SettleState::Fetch {
                material,
                entry,
                print,
                established,
            } => {
                self.complete_fetch(account, &material, entry, print, now, established)
                    .await
                    .0
            }
        }
    }

    async fn prepare_settle(
        &self,
        account: &UsageAccount,
        entry: Option<Entry>,
        refresh: Refresh,
        now: i64,
        cancel: &CancellationToken,
    ) -> SettleState {
        if let Some(reason) = unsupported_without_credentials(account) {
            return SettleState::Done(settled(
                account,
                Freshness::Fresh,
                UsageOutcome::Unavailable(reason),
                Update::Set(Entry::cleared(fingerprint(account, None, None), now)),
            ));
        }
        let material = match resolve(&self.deps, account, cancel).await {
            Ok(material) => material,
            Err(unresolved) => {
                let reason = match unresolved {
                    Unresolved::Missing => UnavailableReason::NoCredentials,
                    Unresolved::Unreadable(message) => {
                        UnavailableReason::Provider(message.to_owned())
                    }
                };
                return SettleState::Done(failed(
                    account,
                    Failure {
                        reason,
                        transient: false,
                    },
                    entry,
                    fingerprint(account, None, None),
                    now,
                    false,
                ));
            }
        };
        let print = fingerprint(
            account,
            material.identity.as_deref(),
            material.revision.as_deref(),
        );
        let entry = entry.filter(|entry| entry.fingerprint == print);
        let established = material.established();
        if established
            && refresh == Refresh::Cached
            && let Some(held) = entry.as_ref().and_then(|entry| held(entry, now))
        {
            return SettleState::Done(settled(account, held.0, held.1, Update::Keep));
        }
        if established
            && let (Refresh::Cached, Some(good)) =
                (refresh, entry.as_ref().and_then(|e| e.good.as_ref()))
            && now < good.fetched_at.saturating_add(ttl(account.provider))
        {
            return SettleState::Done(settled(
                account,
                Freshness::Fresh,
                UsageOutcome::Windows(good.windows.clone()),
                Update::Keep,
            ));
        }
        SettleState::Fetch {
            material,
            entry,
            print,
            established,
        }
    }

    async fn complete_fetch(
        &self,
        account: &UsageAccount,
        material: &Material,
        entry: Option<Entry>,
        print: String,
        now: i64,
        established: bool,
    ) -> (Settled, Option<i64>) {
        match self.fetch(account, material, now).await {
            Ok(found) => {
                let next = Entry {
                    fingerprint: print,
                    good: Some(Good {
                        fetched_at: now,
                        windows: found.clone(),
                    }),
                    hold: Hold {
                        observed_at: now,
                        until: None,
                    },
                    cleared_at: None,
                };
                (
                    settled(
                        account,
                        Freshness::Fresh,
                        UsageOutcome::Windows(found),
                        Update::Set(next),
                    ),
                    None,
                )
            }
            Err(failure) => {
                let limited_until = match &failure.reason {
                    UnavailableReason::RateLimited { retry_at } if failure.transient => Some(
                        retry_at.map_or_else(|| now.saturating_add(ttl(account.provider)), |at| at.0),
                    ),
                    _ => None,
                };
                (
                    failed(account, failure, entry, print, now, established),
                    limited_until,
                )
            }
        }
    }

    async fn fetch(
        &self,
        account: &UsageAccount,
        material: &Material,
        now: i64,
    ) -> Result<Vec<LimitWindow>, Failure> {
        let http = match self.deps.endpoints.base(account.provider) {
            Some(base) => &self
                .http
                .with_base(base)
                .map_err(|error| UnavailableReason::Network(error.to_string()))?,
            None => &self.http,
        };
        let call = Call {
            account,
            http,
            now,
            material,
        };
        Ok(windows(collect(&call).await?)?)
    }
}

fn claude_inter_account_delay(now: i64, step: usize) -> Duration {
    let mut hasher = Sha256::new();
    hasher.update(now.to_le_bytes());
    hasher.update((step as u64).to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let hash = u64::from_le_bytes(bytes);
    Duration::from_millis(1500 + (hash % 1501))
}

fn ttl(provider: Provider) -> i64 {
    match provider {
        Provider::Claude => CLAUDE_TTL_SECONDS,
        _ => TTL_SECONDS,
    }
}

fn held(entry: &Entry, now: i64) -> Option<(Freshness, UsageOutcome)> {
    let retry_at = entry.hold.until.filter(|at| *at > now)?;
    Some(match &entry.good {
        Some(good) => (
            Freshness::Stale {
                since: Timestamp(good.fetched_at),
            },
            UsageOutcome::Windows(good.windows.clone()),
        ),
        None => (
            Freshness::Fresh,
            UsageOutcome::Unavailable(UnavailableReason::RateLimited {
                retry_at: Some(Timestamp(retry_at)),
            }),
        ),
    })
}

fn settled(
    account: &UsageAccount,
    freshness: Freshness,
    outcome: UsageOutcome,
    update: Update,
) -> Settled {
    Settled {
        usage: AccountUsage {
            account: account.name.clone(),
            provider: account.provider,
            freshness,
            outcome,
        },
        update,
    }
}

fn failed(
    account: &UsageAccount,
    failure: Failure,
    entry: Option<Entry>,
    print: String,
    now: i64,
    established: bool,
) -> Settled {
    let Failure { reason, transient } = failure;
    if !transient {
        return settled(
            account,
            Freshness::Fresh,
            UsageOutcome::Unavailable(reason),
            Update::Set(Entry::cleared(print, now)),
        );
    }
    let hold = match &reason {
        UnavailableReason::RateLimited { retry_at } => Hold {
            observed_at: now,
            until: Some(
                retry_at.map_or_else(|| now.saturating_add(ttl(account.provider)), |at| at.0),
            ),
        },
        _ => entry.as_ref().map_or(
            Hold {
                observed_at: now,
                until: None,
            },
            |entry| Hold {
                until: entry.hold.until.filter(|at| *at > now),
                ..entry.hold
            },
        ),
    };
    let next = Entry {
        hold,
        ..entry.unwrap_or(Entry {
            fingerprint: print,
            good: None,
            hold,
            cleared_at: None,
        })
    };
    if established && let Some(good) = next.good.clone() {
        return settled(
            account,
            Freshness::Stale {
                since: Timestamp(good.fetched_at),
            },
            UsageOutcome::Windows(good.windows),
            Update::Set(next),
        );
    }
    let update = if next.hold.until.is_some() {
        Update::Set(next)
    } else {
        Update::Keep
    };
    settled(
        account,
        Freshness::Fresh,
        UsageOutcome::Unavailable(reason),
        update,
    )
}
