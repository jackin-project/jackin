// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::accounts::UsageProvider;
use crate::state::{FreshnessState, LastOutcome};

use super::balances::{expiry_text, short_amount};
use super::expected::{self, ExpectedMark};
use super::first::{Reserve, reserve};
use super::model::{
    AccountQuota, Currency, Fact, Meter, MeterTree, Note, ProviderGroup, ResetStatus, Role,
    SHORT_ID, Unit, UsageView, Used, UsedFraction,
};
use super::render::{self, Align, Cell, Ctx, Line, RowKind, Segment, Span, Tone};
use super::resets::reset_credits;
use super::text::{self, Part};
use super::timing::{self, Claims, Job, StartState, Timeline, Timing, Work};

const ORDER_NOTE: &str =
    "Ordered by latest safe start: deadline minus burn time, if a full weekly window takes 24h.";
const PARALLEL_NOTE: &str = "Rows with the same # can run in parallel; higher numbers come next.";
const EXPECTED_NOTE: &str = "An expected reset you recorded counts as the deadline.";

pub(super) const DAY: i64 = 86_400;
const SPEND_HORIZON: i64 = 14 * DAY;
const BALANCE_HORIZON: i64 = 30 * DAY;
const MAX_USED: f64 = 0.90;
const EPSILON: f64 = 1e-12;
const HEADERS: [&str; 8] = [
    "#",
    "Start",
    "Provider",
    "Account",
    "Spendable",
    "In",
    "Date",
    "Plan",
];
const PROVIDER: usize = 2;
const ACCOUNT: usize = 3;
const SPENDABLE: usize = 4;
const PLAN: usize = 7;
const PLAN_FLOOR: usize = 34;
const ALIGNMENTS: [Align; 8] = [
    Align::Right,
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Right,
    Align::Left,
    Align::Left,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendRoute {
    RunningClient,
    ApiKey,
    Browser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendKind {
    ExpiringBalance,
    ResetCredit,
    QuotaWindow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpendPriorityStep {
    pub kind: SpendKind,
    pub spendable: String,
    pub deadline: String,
    pub deadline_at: Timestamp,
    pub recommendation: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpendPriorityRow {
    pub rank: usize,
    pub parallel_count: usize,
    pub account_id: Uuid,
    pub route: SpendRoute,
    pub start: StartState,
    pub start_by: Timestamp,
    pub available_at: Timestamp,
    pub kind: SpendKind,
    pub provider: String,
    pub account: String,
    pub spendable: String,
    pub deadline: String,
    pub deadline_at: Timestamp,
    pub run: String,
    pub recommendation: String,
    pub recommendation_tone: Tone,
    pub required_pct_per_hour: Option<f64>,
    pub spare: bool,
    pub steps: Vec<SpendPriorityStep>,
    pub expected: Option<ExpectedMark>,
    pub assumed_cover: bool,
}

pub(super) struct Candidate {
    pub(super) row: SpendPriorityRow,
    account_spans: Vec<Span>,
    is_duplicate: bool,
    hold_only: bool,
    sort_key: Timestamp,
    remaining: Remaining,
    pub(super) steps: Vec<Step>,
    pub(super) allowance: Option<PlannedAllowance>,
}

pub(super) struct PlannedAllowance {
    pub(super) key: String,
    pub(super) reserve: Option<Reserve>,
    pub(super) claim_by: Option<Timestamp>,
    pub(super) target_used_percent: u8,
    pub(super) cover_basis: CoverBasis,
}

#[derive(Clone, Copy)]
struct Burn {
    windows: f64,
    due: Timestamp,
}

#[derive(Clone)]
pub(super) struct Pace {
    start: Timestamp,
    burns: Vec<Burn>,
}

impl Pace {
    fn new(start: Timestamp, first: f64, until: Timestamp, claims: &[Claim<'_>]) -> Self {
        let mut burns = Vec::new();
        let mut carried = first;
        for claim in claims
            .iter()
            .take_while(|claim| claim.reset.expires_at <= until)
        {
            burns.push(Burn {
                windows: carried + claim.reset.count().saturating_sub(1) as f64,
                due: claim.reset.expires_at,
            });
            carried = claim.last;
        }
        if burns.is_empty() {
            burns.push(Burn {
                windows: first,
                due: until,
            });
        }
        Self { start, burns }
    }

    fn required_rate(&self) -> Option<f64> {
        self.burns
            .iter()
            .map(|burn| {
                let windows: f64 = self
                    .burns
                    .iter()
                    .filter(|other| other.due <= burn.due)
                    .map(|other| other.windows)
                    .sum();
                let hours = burn.due.0.saturating_sub(self.start.0).max(1) as f64 / 3600.0;
                windows * 100.0 / hours
            })
            .max_by(f64::total_cmp)
    }
}

#[derive(Clone)]
pub(super) struct Unlock {
    at: Timestamp,
    name: String,
}

#[derive(Clone, Copy)]
pub(super) enum ResetAttention {
    CapOrScopeUnverified,
    AssumedPace,
}

pub(super) struct Step {
    pub(super) kind: SpendKind,
    remaining: Remaining,
    spendable_spans: Vec<Span>,
    pub(super) plain_label: String,
    pub(super) deadline_at: Timestamp,
    deadline_is_clock: bool,
    deadline_tone_override: Option<Tone>,
    pub(super) plan: String,
    pub(super) on_hold: bool,
    pub(super) clears_cover: bool,
    pub(super) cover_basis: CoverBasis,
    plan_tone: Tone,
    pub(super) reset_credits: Vec<(usize, u128)>,
    pub(super) reset_scope: Option<String>,
    pub(super) reset_attention: Option<ResetAttention>,
    pub(super) claim_at_cap: bool,
    pace: Option<Pace>,
    work: Option<Work>,
    pub(super) available_at: Option<Timestamp>,
    free: bool,
    refill: bool,
    after_refill: Option<Timestamp>,
    shadow: Option<Job>,
    pub(super) expected: Option<ExpectedMark>,
}

impl Step {
    pub(super) fn is_assumed_cover(&self) -> bool {
        self.cover_basis.is_estimate()
            && !self.clears_cover
            && !self.on_hold
            && matches!(self.kind, SpendKind::QuotaWindow | SpendKind::ResetCredit)
    }

    pub(super) fn needs_prior_steps(&self) -> bool {
        !self.free
    }

    pub(super) fn carries_work(&self) -> bool {
        self.work.is_some()
    }

    fn is_obligation(&self) -> bool {
        self.carries_work() || self.waits()
    }

    fn is_announced_obligation(&self) -> bool {
        self.kind == SpendKind::QuotaWindow
            && self.is_obligation()
            && self.expected.as_ref().is_some_and(|mark| {
                mark.provider_resets_at
                    .is_none_or(|at| self.deadline_at < at)
            })
    }

    fn waits(&self) -> bool {
        self.kind == SpendKind::QuotaWindow && !self.on_hold && self.work.is_none()
    }

    fn job(&self, now: Timestamp) -> Option<Job> {
        let release = self.available_at.unwrap_or(now).max(now);
        let (secs, due, chained) = match self.work {
            Some(work) => (work.secs, work.due, !self.free),
            None if self.waits() => (0, self.deadline_at, true),
            None => return None,
        };
        Some(Job {
            secs,
            release,
            due,
            chained,
            claims: (self.kind == SpendKind::ResetCredit).then(|| Claims {
                count: self.work.map_or(1, |work| work.claims),
                span: self.work.map_or(0, |work| work.span),
            }),
            refill: self.refill,
            gate: self.after_refill,
        })
    }

    pub(super) fn required_rate(&self) -> Option<f64> {
        self.required_rate_with_start().map(|(_, rate)| rate)
    }

    pub(super) fn required_rate_with_start(&self) -> Option<(Timestamp, f64)> {
        let pace = self.pace.as_ref()?;
        Some((pace.start, pace.required_rate()?))
    }

    pub(super) fn window(&self, now: Timestamp) -> (Timestamp, Timestamp) {
        (
            self.available_at.unwrap_or(now).max(now),
            self.work.map_or(self.deadline_at, |work| work.due),
        )
    }

    fn working(mut self, work: Work) -> Self {
        self.work = Some(work);
        self
    }

    fn on_hold(mut self) -> Self {
        self.hold();
        self
    }

    fn hold(&mut self) {
        self.on_hold = true;
        self.pace = None;
        self.work = None;
        self.shadow = None;
        self.reset_credits.clear();
    }

    fn free(mut self) -> Self {
        self.free = true;
        self
    }

    fn refilling(mut self) -> Self {
        self.free = true;
        self.refill = true;
        self
    }

    fn after_refill(mut self, at: Timestamp) -> Self {
        self.after_refill = Some(at);
        self
    }

    fn shadowing(mut self, job: Job) -> Self {
        self.shadow = Some(job);
        self
    }

    fn available_from(mut self, at: Timestamp) -> Self {
        self.available_at = Some(at);
        self
    }
}

struct Balance<'a> {
    key: &'a str,
    label: &'a str,
    amount: String,
    unit: Unit,
    raw_amount: f64,
    approx: Option<(f64, Currency)>,
    expires_at: Timestamp,
    remaining: Remaining,
}

struct Quota<'a> {
    meter: &'a Meter,
    resets_at: Timestamp,
    used: f64,
    left: f64,
    reserve: Option<Reserve>,
    claim_by: Option<Timestamp>,
    budget: Budget,
    unlock: Option<Unlock>,
    cover_basis: CoverBasis,
}

#[derive(Clone)]
struct Limit {
    starts_at: Option<Timestamp>,
    resets_at: Option<Timestamp>,
    room: f64,
}

#[derive(Clone, Default)]
struct Budget {
    limits: Vec<Limit>,
}

impl Budget {
    fn take(&mut self, at: Timestamp, want: f64) -> f64 {
        let mut active: Vec<&mut Limit> = self
            .limits
            .iter_mut()
            .filter(|limit| {
                limit.starts_at.is_none_or(|starts_at| starts_at <= at)
                    && limit.resets_at.is_none_or(|resets_at| resets_at > at)
            })
            .collect();
        let granted = active
            .iter()
            .map(|limit| limit.room)
            .fold(want, f64::min)
            .max(0.0);
        for limit in &mut active {
            limit.room -= granted;
        }
        granted
    }
}

struct Claim<'a> {
    reset: ReadyReset<'a>,
    work: Work,
    last: f64,
}

#[derive(Clone)]
struct ReadyReset<'a> {
    kind: &'a str,
    expires_at: Timestamp,
    credits: Vec<(usize, u128)>,
}

impl<'a> ReadyReset<'a> {
    fn bucket_key(&self) -> (Timestamp, &'a str) {
        (self.expires_at, self.kind)
    }

    fn count(&self) -> u128 {
        self.credits.iter().map(|(_, count)| *count).sum()
    }

    fn take(&mut self, mut amount: u128) -> Self {
        let mut taken = Vec::new();
        while amount > 0 && !self.credits.is_empty() {
            let (number, avail) = &mut self.credits[0];
            if *avail <= amount {
                amount -= *avail;
                taken.push(self.credits.remove(0));
            } else {
                *avail -= amount;
                taken.push((*number, amount));
                amount = 0;
            }
        }
        Self {
            kind: self.kind,
            expires_at: self.expires_at,
            credits: taken,
        }
    }

    fn merge_credits(&mut self, other: Self) {
        for (number, count) in other.credits {
            if let Some(entry) = self.credits.iter_mut().find(|(n, _)| *n == number) {
                entry.1 += count;
            } else {
                self.credits.push((number, count));
            }
        }
        self.credits.sort_by_key(|(number, _)| *number);
    }
}

impl Quota<'_> {
    fn full(&self) -> i64 {
        timing::full_burn_secs(self.meter.window_secs)
    }

    fn work(&self, due: Timestamp) -> Work {
        Work::fraction(self.left, self.full(), due)
    }

    fn need(&self) -> i64 {
        self.work(self.resets_at).secs
    }

    fn next_reset(&self) -> Timestamp {
        Timestamp(
            self.resets_at
                .0
                .saturating_add(timing::window_secs(self.meter.window_secs)),
        )
    }

    fn refill_job(&self) -> Job {
        let fresh = self.budget.clone().take(self.resets_at, 1.0);
        Job {
            secs: Work::fraction(fresh, self.full(), self.resets_at).secs,
            release: self.resets_at,
            due: self.next_reset(),
            chained: false,
            claims: None,
            refill: true,
            gate: None,
        }
    }

    fn budget_after_burn(&self) -> Budget {
        let mut budget = self.budget.clone();
        budget.take(self.resets_at, self.left);
        budget
    }

    fn claims<'r>(
        &self,
        budget: &mut Budget,
        mut resets: Vec<ReadyReset<'r>>,
    ) -> (Vec<Claim<'r>>, Vec<ReadyReset<'r>>) {
        resets.sort_by_key(|reset| reset.expires_at);
        let full = self.full();
        let mut claims = Vec::new();
        let mut spare = Vec::new();
        for mut reset in resets {
            let count = reset.count();
            let want = count as f64;
            let windows = budget.take(reset.expires_at, want);
            let (usable, last) = if windows >= want {
                (count, 1.0)
            } else {
                let usable = u128::try_from(windows.ceil() as i64).unwrap_or(0);
                (usable, windows - usable.saturating_sub(1) as f64)
            };
            if usable == 0 || windows <= EPSILON {
                spare.push(reset);
                continue;
            }
            let kept = reset.take(usable);
            if reset.count() > 0 {
                spare.push(reset);
            }
            claims.push(Claim {
                work: Work::fraction(windows, full, kept.expires_at)
                    .spanning(i64::try_from(usable).unwrap_or(i64::MAX), full),
                reset: kept,
                last,
            });
        }
        (claims, spare)
    }
}

#[derive(Clone, Copy)]
enum Remaining {
    Usd(f64),
    Native { unit: Unit, amount: f64 },
    Fraction(f64),
    Count(u128),
}

impl Remaining {
    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Usd(left), Self::Usd(right)) => left.total_cmp(right),
            (Self::Usd(_), Self::Native { .. }) => Ordering::Greater,
            (Self::Native { .. }, Self::Usd(_)) => Ordering::Less,
            (
                Self::Native {
                    unit: left_unit,
                    amount: left,
                },
                Self::Native {
                    unit: right_unit,
                    amount: right,
                },
            ) => right_unit
                .cmp(left_unit)
                .then_with(|| left.total_cmp(right)),
            (Self::Fraction(left), Self::Fraction(right)) => left.total_cmp(right),
            (Self::Count(left), Self::Count(right)) => left.cmp(right),
            (Self::Usd(_) | Self::Native { .. } | Self::Fraction(_), Self::Count(_)) => {
                Ordering::Less
            }
            (Self::Count(_), Self::Usd(_) | Self::Native { .. } | Self::Fraction(_)) => {
                Ordering::Greater
            }
            (Self::Fraction(_), Self::Usd(_) | Self::Native { .. }) => Ordering::Less,
            (Self::Usd(_) | Self::Native { .. }, Self::Fraction(_)) => Ordering::Greater,
        }
    }
}

pub fn spend_priority_rows(view: &UsageView) -> Vec<SpendPriorityRow> {
    spend_priority_candidates(view)
        .into_iter()
        .map(|candidate| candidate.row)
        .collect()
}

pub(super) fn spend_priority_candidates(view: &UsageView) -> Vec<Candidate> {
    let mut candidates: Vec<_> = spend_accounts(view)
        .flat_map(|(group, account)| account_candidate(view, group, account))
        .collect();
    candidates.sort_by(|left, right| {
        left.hold_only
            .cmp(&right.hold_only)
            .then_with(|| left.sort_key.cmp(&right.sort_key))
            .then_with(|| left.row.deadline_at.cmp(&right.row.deadline_at))
            .then_with(|| right.remaining.compare(&left.remaining))
            .then_with(|| left.row.kind.cmp(&right.row.kind))
            .then_with(|| left.row.provider.cmp(&right.row.provider))
            .then_with(|| left.row.account.cmp(&right.row.account))
            .then_with(|| left.row.spendable.cmp(&right.row.spendable))
            .then_with(|| left.row.account_id.cmp(&right.row.account_id))
            .then_with(|| left.row.route.cmp(&right.row.route))
    });
    assign_ranks(&mut candidates);
    candidates
}

fn balance_route(
    provider: UsageProvider,
    account: &AccountQuota,
    key: &str,
    label: &str,
) -> SpendRoute {
    if provider == UsageProvider::GoogleCloudBilling {
        SpendRoute::Browser
    } else if matches!(
        provider,
        UsageProvider::OpenAiPlatform | UsageProvider::OpenRouter | UsageProvider::Claude
    ) || key == "prepaidCredits"
        || key.starts_with("prepaidCredits/")
        || label.to_ascii_lowercase().starts_with("prepaid")
        || (!super::accounts::is_subscription_extra_balance(key)
            && account.facts.contains(&Fact::ApiKeyAuth))
    {
        SpendRoute::ApiKey
    } else {
        SpendRoute::RunningClient
    }
}

pub(super) fn account_candidate(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
) -> Vec<Candidate> {
    let failed = matches!(account.outcome, LastOutcome::Failed { .. });
    let mut running_balances = Vec::new();
    let mut api_key_balances = Vec::new();
    let mut browser_balances = Vec::new();
    for balance in expiring_balances(account, view.now) {
        match balance_route(group.provider, account, balance.key, balance.label) {
            SpendRoute::RunningClient => running_balances.push(balance),
            SpendRoute::ApiKey => api_key_balances.push(balance),
            SpendRoute::Browser => browser_balances.push(balance),
        }
    }
    let (resets, mut held, quotas) = if failed {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        let (resets, held) = account_resets(view, group.provider, account);
        let quotas = quota_windows(group.provider, account, view.now, &resets);
        (resets, held, quotas)
    };
    let mut candidates = Vec::new();
    if quotas.len() > 1 {
        let (order, mut per_pool, unmatched) =
            claim_pool_resets(account, &quotas, &resets, view.now);
        let unmatched_refs: Vec<_> = unmatched.iter().collect();
        let extras_target = order
            .iter()
            .copied()
            .find(|&idx| quotas[idx].used < 1.0 - EPSILON)
            .or_else(|| order.iter().copied().find(|&idx| !per_pool[idx].is_empty()));
        for &pool_idx in &order {
            let pool_resets = std::mem::take(&mut per_pool[pool_idx]);
            let (pool_balances, pool_unmatched) = if Some(pool_idx) == extras_target {
                (running_balances.as_slice(), unmatched_refs.as_slice())
            } else {
                (&[][..], &[][..])
            };
            let (mut steps, allowance) = pool_steps(
                view,
                group.provider,
                account,
                &quotas[pool_idx],
                pool_resets,
                pool_balances,
                pool_unmatched,
            );
            if Some(pool_idx) == extras_target {
                steps.append(&mut held);
            }
            let scope = pool_meters(account, &quotas[pool_idx]);
            if let Some(mut candidate) = build_candidate(
                view,
                group,
                account,
                SpendRoute::RunningClient,
                steps,
                &scope,
            ) {
                candidate.allowance = Some(allowance);
                candidates.push(candidate);
            }
        }
        if extras_target.is_none() {
            let mut steps = standalone_steps(view, account, &running_balances, &unmatched);
            steps.append(&mut held);
            if let Some(candidate) =
                build_candidate(view, group, account, SpendRoute::RunningClient, steps, &[])
            {
                candidates.push(candidate);
            }
        }
    } else {
        let (mut running_steps, allowance) = match quotas.first() {
            Some(quota) => {
                let (steps, allowance) = quota_steps(
                    view,
                    group.provider,
                    account,
                    quota,
                    &running_balances,
                    &resets,
                );
                (steps, Some(allowance))
            }
            None => (
                standalone_steps(view, account, &running_balances, &resets),
                None,
            ),
        };
        running_steps.append(&mut held);
        let scope: Vec<&Meter> = match quotas.first() {
            Some(quota) if quota.meter.role != Role::Overall => pool_meters(account, quota),
            _ => account.meters().collect(),
        };
        if let Some(mut candidate) = build_candidate(
            view,
            group,
            account,
            SpendRoute::RunningClient,
            running_steps,
            &scope,
        ) {
            candidate.allowance = allowance;
            candidates.push(candidate);
        }
    }
    for (route, route_balances) in [
        (SpendRoute::ApiKey, api_key_balances),
        (SpendRoute::Browser, browser_balances),
    ] {
        if route_balances.is_empty() {
            continue;
        }
        let steps = standalone_steps(view, account, &route_balances, &[]);
        if let Some(candidate) = build_candidate(view, group, account, route, steps, &[]) {
            candidates.push(candidate);
        }
    }
    candidates
}

fn pool_meters<'a>(account: &'a AccountQuota, quota: &Quota<'_>) -> Vec<&'a Meter> {
    account
        .meter_trees
        .iter()
        .find(|tree| tree.meters().any(|meter| std::ptr::eq(meter, quota.meter)))
        .into_iter()
        .flat_map(MeterTree::meters)
        .filter(|meter| {
            meter.role == Role::Overall
                || scoped_group(&meter.key) == scoped_group(&quota.meter.key)
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum UnitKind {
    Branch2Wait,
    Branch2Claim,
    QuotaBlock,
    Reset,
}

struct StepUnit {
    sort_at: Timestamp,
    kind: UnitKind,
    order_pos: usize,
    steps: Vec<Step>,
}

fn is_wildcard_reset(kind: &str) -> bool {
    matches!(kind, "reset" | "limit" | "full")
}

fn allocate_reset_bucket<'b>(
    quotas: &[Quota<'_>],
    order: &[usize],
    blockers: &[Vec<&Meter>],
    bucket: &mut ReadyReset<'b>,
    per_pool: &mut [Vec<ReadyReset<'b>>],
) {
    for &pool_idx in order {
        if bucket.count() == 0 {
            break;
        }
        if quotas[pool_idx].used >= 1.0 - EPSILON
            && per_pool[pool_idx].is_empty()
            && reset_matches_meter(bucket.kind, quotas[pool_idx].meter)
        {
            per_pool[pool_idx].push(bucket.take(1));
        }
    }
    for &pool_idx in order {
        if bucket.count() == 0 {
            break;
        }
        let quota = &quotas[pool_idx];
        let pool_blockers = &blockers[pool_idx];
        if !pool_blockers.is_empty()
            && reset_matches_meter(bucket.kind, quota.meter)
            && bucket.expires_at <= quota.resets_at
            && pool_blockers
                .iter()
                .any(|other| reset_matches_meter(bucket.kind, other))
            && !pool_resets_clear_all(quota, pool_blockers, &per_pool[pool_idx])
        {
            per_pool[pool_idx].push(bucket.take(1));
        }
    }
    for &pool_idx in order {
        if bucket.count() == 0 {
            break;
        }
        if per_pool[pool_idx].is_empty() && reset_matches_meter(bucket.kind, quotas[pool_idx].meter)
        {
            per_pool[pool_idx].push(bucket.take(1));
        }
    }
    let extra = bucket.count();
    if extra > 0
        && let Some(first_match) = order
            .iter()
            .copied()
            .find(|&pool_idx| reset_matches_meter(bucket.kind, quotas[pool_idx].meter))
    {
        let rest = bucket.take(extra);
        if let Some(existing) = per_pool[first_match]
            .iter_mut()
            .find(|entry| entry.bucket_key() == rest.bucket_key())
        {
            existing.merge_credits(rest);
        } else {
            per_pool[first_match].push(rest);
        }
    }
}

fn pool_resets_clear_all(
    quota: &Quota<'_>,
    pool_blockers: &[&Meter],
    pool_resets: &[ReadyReset<'_>],
) -> bool {
    pool_resets.iter().any(|reset| {
        reset_matches_meter(reset.kind, quota.meter)
            && reset.expires_at <= quota.resets_at
            && pool_blockers
                .iter()
                .all(|other| reset_matches_meter(reset.kind, other))
    })
}

fn claim_pool_resets<'b>(
    account: &AccountQuota,
    quotas: &[Quota<'_>],
    resets: &[ReadyReset<'b>],
    now: Timestamp,
) -> (Vec<usize>, Vec<Vec<ReadyReset<'b>>>, Vec<ReadyReset<'b>>) {
    let blockers: Vec<_> = quotas
        .iter()
        .map(|quota| {
            if quota.used < 1.0 - EPSILON {
                uncapped_blockers(account, quota.meter, quota.resets_at, now)
            } else {
                Vec::new()
            }
        })
        .collect();
    let mut order: Vec<usize> = (0..quotas.len()).collect();
    order.sort_by(|&left, &right| {
        let left_q = &quotas[left];
        let right_q = &quotas[right];
        let left_priority = (left_q.used >= 1.0 - EPSILON, !blockers[left].is_empty());
        let right_priority = (right_q.used >= 1.0 - EPSILON, !blockers[right].is_empty());
        right_priority
            .cmp(&left_priority)
            .then_with(|| left_q.resets_at.cmp(&right_q.resets_at))
            .then_with(|| left_q.meter.role.cmp(&right_q.meter.role))
            .then_with(|| left_q.meter.name.cmp(&right_q.meter.name))
    });
    let (wildcard, specific): (Vec<usize>, Vec<usize>) =
        (0..resets.len()).partition(|&idx| is_wildcard_reset(resets[idx].kind));
    let mut pool_resets_buf = resets.to_vec();
    let mut per_pool = vec![Vec::new(); quotas.len()];
    for reset_idx in specific {
        allocate_reset_bucket(
            quotas,
            &order,
            &blockers,
            &mut pool_resets_buf[reset_idx],
            &mut per_pool,
        );
    }
    for reset_idx in wildcard {
        allocate_reset_bucket(
            quotas,
            &order,
            &blockers,
            &mut pool_resets_buf[reset_idx],
            &mut per_pool,
        );
    }
    for pool_resets in &mut per_pool {
        pool_resets.sort_by_key(|reset| (reset.expires_at, reset.kind));
    }
    let unmatched = pool_resets_buf
        .into_iter()
        .filter(|bucket| bucket.count() > 0)
        .collect();
    (order, per_pool, unmatched)
}

fn jobs_of(now: Timestamp, steps: &[Step]) -> (Vec<usize>, Vec<Job>) {
    let (mut indices, mut jobs): (Vec<usize>, Vec<Job>) = steps
        .iter()
        .enumerate()
        .filter_map(|(index, step)| step.job(now).map(|job| (index, job)))
        .unzip();
    if !jobs.iter().any(|job| job.refill) {
        for shadow in steps.iter().filter_map(|step| step.shadow) {
            indices.push(steps.len());
            jobs.push(shadow);
        }
    }
    (indices, jobs)
}

fn timeline_of(now: Timestamp, steps: &[Step]) -> Option<Timeline> {
    timing::timeline(now, &jobs_of(now, steps).1)
}

fn arrange(now: Timestamp, mut steps: Vec<Step>) -> (Vec<Step>, Option<Timeline>) {
    let (mut indices, jobs) = jobs_of(now, &steps);
    let mut timeline = timing::timeline(now, &jobs);
    if timeline.as_ref().is_some_and(|plan| !plan.feasible)
        && steps.iter().any(Step::is_announced_obligation)
        && steps
            .iter()
            .any(|step| step.is_obligation() && !step.is_announced_obligation())
    {
        for step in steps
            .iter_mut()
            .filter(|step| step.is_announced_obligation())
        {
            step.plan =
                "Hold the announced reset target to prioritize work with a certain deadline"
                    .to_owned();
            step.plan_tone = Tone::Warn;
            step.hold();
        }
        let (revised_indices, revised_jobs) = jobs_of(now, &steps);
        indices = revised_indices;
        timeline = timing::timeline(now, &revised_jobs);
    }
    let mut slots: Vec<Option<Step>> = steps.into_iter().map(Some).collect();
    let mut arranged = Vec::with_capacity(slots.len());
    if let Some(timeline) = &timeline {
        arranged.extend(
            timeline
                .order
                .iter()
                .filter_map(|&job| slots.get_mut(indices[job]).and_then(Option::take)),
        );
    }
    let mut rest: Vec<Step> = slots.into_iter().flatten().collect();
    rest.sort_by_key(|step| (step.deadline_at, step.kind));
    arranged.extend(rest);
    (arranged, timeline)
}

fn finalize_steps(steps: &mut [Step], failed: bool) {
    if failed {
        for step in steps.iter_mut() {
            step.plan = format!("{} (stale)", step.plan);
        }
    }
    if steps.len() > 1 {
        for (index, step) in steps.iter_mut().enumerate() {
            step.plan = format!("{}. {}", index + 1, step.plan);
        }
    }
}

fn build_candidate(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
    route: SpendRoute,
    mut steps: Vec<Step>,
    scope: &[&Meter],
) -> Option<Candidate> {
    if account.freshness.is_stale_with(&account.outcome) {
        for step in steps
            .iter_mut()
            .filter(|step| step.kind == SpendKind::ExpiringBalance)
        {
            step.plan = format!(
                "Verify the balance before {}",
                deadline_date(view, step.deadline_at)
            );
            step.plan_tone = Tone::Warn;
            step.hold();
        }
    }
    let shared_estimate =
        |step: &Step| step.cover_basis == CoverBasis::SharedEstimate && step.is_assumed_cover();
    let has_independent_work = steps
        .iter()
        .any(|step| step.carries_work() && !shared_estimate(step));
    let (steps, estimated): (Vec<_>, Vec<_>) = steps
        .into_iter()
        .partition(|step| !has_independent_work || !shared_estimate(step));
    let (mut steps, timeline) = arrange(view.now, steps);
    let available_at = steps
        .iter()
        .filter(|step| step.carries_work())
        .map(|step| step.available_at.unwrap_or(view.now).max(view.now))
        .min()
        .unwrap_or(view.now);
    let spare = !steps.iter().any(Step::is_obligation);
    let hold_only = steps.iter().all(|step| step.on_hold);
    let has_window = steps.iter().any(|step| step.kind == SpendKind::QuotaWindow);
    let start_by = match timeline {
        _ if steps
            .iter()
            .any(|step| step.kind == SpendKind::QuotaWindow && !step.on_hold)
            && may_land_now(view, scope) =>
        {
            view.now
        }
        Some(timeline) if !spare => timeline.start_by,
        _ => steps.iter().map(|step| step.deadline_at).min()?,
    };
    let expected = steps
        .iter()
        .find_map(|step| step.expected.clone())
        .or_else(|| {
            let projected = scope
                .iter()
                .copied()
                .filter(|meter| meter.active_expected().is_some())
                .min_by_key(|meter| meter.deadline())?;
            mark_of(projected).filter(|_| has_window)
        });
    let timing = Timing {
        available_at,
        start_by,
    };
    let actionable = steps.len();
    let (estimated, _) = arrange(view.now, estimated);
    steps.extend(estimated);
    finalize_steps(
        &mut steps,
        matches!(account.outcome, LastOutcome::Failed { .. }),
    );
    let step_deadline = |step: &Step| {
        if step.deadline_is_clock {
            let distance = text::rel(step.deadline_at.0.saturating_sub(view.now.0));
            let clock = text::clock(step.deadline_at, view.now, view.utc_offset_secs);
            format!("in {distance} · {clock}")
        } else {
            expiry_text(Some(step.deadline_at), view)
        }
    };
    let exported_steps: Vec<_> = steps
        .iter()
        .map(|step| SpendPriorityStep {
            kind: step.kind,
            spendable: step.plain_label.clone(),
            deadline: step_deadline(step),
            deadline_at: step.deadline_at,
            recommendation: step.plan.clone(),
        })
        .collect();
    let first = steps.first()?;
    let earliest = steps[..actionable]
        .iter()
        .filter(|step| spare || step.is_obligation())
        .min_by_key(|step| (step.deadline_at, step.kind))?;
    let required_pct_per_hour = (route == SpendRoute::RunningClient)
        .then(|| {
            steps[..actionable]
                .iter()
                .filter(|step| step.kind == SpendKind::QuotaWindow && !shared_estimate(step))
                .find_map(Step::required_rate)
        })
        .flatten();
    let remaining = match earliest.remaining {
        Remaining::Count(_) => Remaining::Count(
            steps
                .iter()
                .filter_map(|step| match step.remaining {
                    Remaining::Count(count) => Some(count),
                    _ => None,
                })
                .sum(),
        ),
        amount => amount,
    };
    let at = earliest.deadline_at;
    let deadline = step_deadline(earliest);
    let account_spans = text::account_identity_spans(group, account);
    let account_text = account_spans
        .iter()
        .map(|span| span.text.as_str())
        .collect();
    Some(Candidate {
        row: SpendPriorityRow {
            rank: 0,
            parallel_count: 0,
            account_id: account.id,
            route,
            start: if hold_only {
                StartState::By
            } else {
                timing.state(view.now)
            },
            start_by: timing.start_by,
            available_at: timing.available_at,
            kind: earliest.kind,
            provider: group.name.to_owned(),
            account: account_text,
            spendable: first.plain_label.clone(),
            deadline,
            deadline_at: at,
            run: if hold_only {
                "hold".to_owned()
            } else {
                String::new()
            },
            recommendation: first.plan.clone(),
            recommendation_tone: first.plan_tone,
            required_pct_per_hour,
            spare,
            steps: exported_steps,
            expected,
            assumed_cover: shared_estimate(first),
        },
        account_spans,
        is_duplicate: account.is_duplicate(),
        hold_only,
        sort_key: timing.key(view.now),
        remaining,
        steps,
        allowance: None,
    })
}

fn in_spend_horizon(at: Timestamp, now: Timestamp) -> bool {
    at > now && at.0.saturating_sub(now.0) <= SPEND_HORIZON
}

fn in_balance_horizon(at: Timestamp, now: Timestamp) -> bool {
    at > now && at.0.saturating_sub(now.0) <= BALANCE_HORIZON
}

fn expiring_balances(account: &AccountQuota, now: Timestamp) -> Vec<Balance<'_>> {
    let mut balances: Vec<_> = account
        .notes
        .iter()
        .filter_map(|note| match note {
            Note::Balance {
                key,
                label,
                amount,
                unit,
                approx,
                expires_at: Some(at),
            } if key != "payAsYouGo"
                && amount.is_finite()
                && *amount > 0.0
                && in_balance_horizon(*at, now) =>
            {
                Some(Balance {
                    key,
                    label: label.strip_suffix(" balance").unwrap_or(label),
                    amount: short_amount(*amount, *unit),
                    unit: *unit,
                    raw_amount: *amount,
                    approx: *approx,
                    expires_at: *at,
                    remaining: balance_remaining(*amount, *unit, *approx),
                })
            }
            _ => None,
        })
        .collect();
    balances.sort_by(|left, right| {
        left.expires_at
            .cmp(&right.expires_at)
            .then_with(|| right.remaining.compare(&left.remaining))
            .then_with(|| left.label.cmp(right.label))
            .then_with(|| left.amount.cmp(&right.amount))
            .then_with(|| left.key.cmp(right.key))
    });
    balances
}

pub(super) fn spend_accounts(
    view: &UsageView,
) -> impl Iterator<Item = (&ProviderGroup, &AccountQuota)> {
    let mut seen = HashSet::new();
    view.groups
        .iter()
        .flat_map(|group| {
            group
                .accounts
                .iter()
                .enumerate()
                .map(move |(index, account)| (group, index, account))
        })
        .filter_map(move |(group, index, account)| {
            let eligible = !matches!(account.outcome, LastOutcome::Failed { .. })
                || !expiring_balances(account, view.now).is_empty();
            (eligible
                && canonical_duplicate(group, account, index) == Some(account.id)
                && seen.insert((group.provider.as_str(), account.id)))
            .then_some((group, account))
        })
}

fn canonical_duplicate(
    group: &ProviderGroup,
    account: &AccountQuota,
    index: usize,
) -> Option<Uuid> {
    if !account.is_duplicate() {
        return Some(account.id);
    }
    group
        .accounts
        .iter()
        .enumerate()
        .filter(|(_, other)| {
            !matches!(other.outcome, LastOutcome::Failed { .. })
                && (other.id == account.id || account.duplicates.contains(&other.id))
        })
        .max_by(|(left_index, left), (right_index, right)| {
            left.is_healthy_live()
                .cmp(&right.is_healthy_live())
                .then_with(|| {
                    left.fetched_at()
                        .map(|ts| ts.0)
                        .cmp(&right.fetched_at().map(|ts| ts.0))
                })
                .then_with(|| right_index.cmp(left_index))
        })
        .map(|(_, best)| best.id)
        .or_else(|| group.accounts.get(index).map(|member| member.id))
}

fn balance_remaining(amount: f64, unit: Unit, approx: Option<(f64, Currency)>) -> Remaining {
    if let Some((usd, Currency::USD)) = approx
        && usd.is_finite()
        && usd > 0.0
    {
        return Remaining::Usd(usd);
    }
    if unit == Unit::Money(Currency::USD) {
        return Remaining::Usd(amount);
    }
    Remaining::Native { unit, amount }
}

fn reset_groups(
    account: &AccountQuota,
    now: Timestamp,
    status: ResetStatus,
) -> Vec<ReadyReset<'_>> {
    let mut by_bucket: BTreeMap<(Timestamp, &str), BTreeMap<usize, u128>> = BTreeMap::new();
    for credit in reset_credits(account) {
        if credit.status == status
            && credit.remaining > 0
            && in_spend_horizon(credit.expires_at, now)
        {
            by_bucket
                .entry((credit.expires_at, credit.kind.as_str()))
                .or_default()
                .entry(credit.number())
                .and_modify(|count| *count += u128::from(credit.remaining))
                .or_insert(u128::from(credit.remaining));
        }
    }
    by_bucket
        .into_iter()
        .map(|((expires_at, kind), numbers)| ReadyReset {
            kind,
            expires_at,
            credits: numbers.into_iter().collect(),
        })
        .collect()
}

pub(super) fn ready_reset_expiry(
    account: &AccountQuota,
    meter: &Meter,
    now: Timestamp,
) -> Option<Timestamp> {
    reset_credits(account)
        .filter(|credit| {
            credit.status == ResetStatus::Ready
                && credit.remaining > 0
                && in_spend_horizon(credit.expires_at, now)
                && reset_matches_meter(&credit.kind, meter)
        })
        .map(|credit| credit.expires_at)
        .min()
}

fn claim_deadline(
    account: &AccountQuota,
    meter: &Meter,
    now: Timestamp,
    ready: &[ReadyReset<'_>],
) -> Option<Timestamp> {
    if !is_long_window(meter) || meter.rolled_over || !meter.live(now) {
        return None;
    }
    let provider_end = meter.resets_at?;
    let expected = meter.expected.as_ref().or_else(|| {
        account
            .expected
            .as_ref()
            .filter(|expected| expected::covers(meter, expected.at))
    });
    let held_after = expected
        .filter(|expected| expected.status == expected::HintStatus::Active)
        .map(|expected| expected.time.end());
    matching_resets(ready, meter)
        .find(|reset| {
            let at = reset.expires_at;
            at <= provider_end
                && held_after
                    .is_none_or(|after| !holds_bucket(ready, meter, after, reset.bucket_key()))
                && assumed_cap_start(meter, at) >= now
                && cap_within_cover(account, meter, at, now, Coverage::Known)
        })
        .map(|reset| reset.expires_at)
}

fn assumed_cap_start(meter: &Meter, due: Timestamp) -> Timestamp {
    let need = Work::fraction(
        1.0 - meter.fraction().get(),
        timing::full_burn_secs(meter.window_secs),
        due,
    )
    .secs;
    Timestamp(due.0.saturating_sub(need))
}

fn matching_resets<'a, 'b>(
    resets: &'a [ReadyReset<'b>],
    meter: &'a Meter,
) -> impl Iterator<Item = &'a ReadyReset<'b>> {
    resets
        .iter()
        .filter(move |reset| reset_matches_meter(reset.kind, meter))
}

fn is_session_key(key: &str) -> bool {
    matches!(
        key,
        "session"
            | "general/interval"
            | "3p-5h"
            | "gemini-5h"
            | "claude-5h"
            | "claude-session"
            | "spark"
    ) || key.ends_with("/interval")
        || key.ends_with("-session")
}

pub(super) fn is_long_window(meter: &Meter) -> bool {
    meter.role != Role::Addon
        && meter.window_secs.is_none_or(|secs| i64::from(secs) > DAY)
        && meter.key != "freeRequests"
        && !is_session_key(&meter.key)
}

pub(super) fn reset_matches_meter(kind: &str, meter: &Meter) -> bool {
    let overall_weekly = meter.role == Role::Overall
        && (meter.key.eq_ignore_ascii_case("weekly") || meter.key.ends_with("/weekly"));
    let scoped = scoped_group(&meter.key).eq_ignore_ascii_case(kind);
    meter.role != Role::Addon
        && match kind {
            "reset" | "limit" | "full" => true,
            "weekly" => overall_weekly,
            "session" => is_session_key(&meter.key),
            _ => scoped,
        }
}

fn scoped_group(key: &str) -> &str {
    match key {
        "spark" | "sparkWeekly" => "spark",
        "3p-5h" | "3p-weekly" => "3p",
        "gemini-5h" | "gemini-weekly" => "gemini",
        _ => key
            .strip_suffix("/interval")
            .or_else(|| key.strip_suffix("/weekly"))
            .unwrap_or(key),
    }
}

fn is_same_scope_exhausted_blocker(candidate: &Meter, other: &Meter, now: Timestamp) -> bool {
    let same_scope = other.role == Role::Overall
        || (other.role == Role::Scoped
            && candidate.role == Role::Scoped
            && scoped_group(&other.key) == scoped_group(&candidate.key));
    !std::ptr::eq(other, candidate)
        && other.key != candidate.key
        && same_scope
        && !other.rolled_over
        && other.live(now)
        && other.fraction().get() >= 1.0 - EPSILON
}

pub(super) fn uncapped_blockers<'a>(
    account: &'a AccountQuota,
    candidate: &'a Meter,
    at: Timestamp,
    now: Timestamp,
) -> Vec<&'a Meter> {
    account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|&other| {
            is_same_scope_exhausted_blocker(candidate, other, now)
                && other.deadline().is_none_or(|block_at| at <= block_at)
        })
        .collect()
}

fn blocker_clearing_reset<'b>(
    account: &AccountQuota,
    quota: &Quota<'_>,
    now: Timestamp,
    pool_resets: &[ReadyReset<'b>],
) -> Option<(usize, ReadyReset<'b>)> {
    let blockers = uncapped_blockers(account, quota.meter, quota.resets_at, now);
    if blockers.is_empty() {
        return None;
    }
    pool_resets
        .iter()
        .enumerate()
        .filter(|(_, reset)| {
            reset_matches_meter(reset.kind, quota.meter)
                && reset.expires_at <= quota.resets_at
                && blockers
                    .iter()
                    .all(|other| reset_matches_meter(reset.kind, other))
        })
        .min_by_key(|(_, reset)| reset.expires_at)
        .map(|(idx, reset)| (idx, reset.clone()))
}

fn max_blocker_reset_before(
    account: &AccountQuota,
    candidate: &Meter,
    earliest: &ReadyReset<'_>,
    now: Timestamp,
) -> Option<Timestamp> {
    account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|&other| {
            is_same_scope_exhausted_blocker(candidate, other, now)
                && !reset_matches_meter(earliest.kind, other)
        })
        .filter_map(|other| {
            other
                .deadline()
                .filter(|&block_at| block_at > now && block_at < earliest.expires_at)
        })
        .max()
}

fn capped_blocked_by_limit(
    account: &AccountQuota,
    candidate: &Meter,
    at: Timestamp,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
) -> bool {
    let earliest_matching = matching_resets(resets, candidate).min_by_key(|reset| reset.expires_at);
    account.meters().chain(&account.hidden_meters).any(|other| {
        if !is_same_scope_exhausted_blocker(candidate, other, now) {
            return false;
        }
        match earliest_matching {
            Some(earliest) if at < earliest.expires_at => {
                other.deadline().is_none_or(|block_at| at < block_at)
            }
            Some(earliest) => {
                !reset_matches_meter(earliest.kind, other)
                    && other
                        .deadline()
                        .is_none_or(|block_at| earliest.expires_at <= block_at)
            }
            None => other.deadline().is_none_or(|block_at| at <= block_at),
        }
    })
}

struct Cover {
    left: f64,
    ceiling: Option<f64>,
    hard_blocked: bool,
    unlock: Option<Unlock>,
}

fn covering_meters<'a>(
    account: &'a AccountQuota,
    pool: &'a Meter,
    now: Timestamp,
) -> impl Iterator<Item = &'a Meter> {
    account
        .meters()
        .chain(&account.hidden_meters)
        .filter(move |&other| {
            let covers = other.role == Role::Overall
                || (other.role == Role::Scoped
                    && pool.role == Role::Scoped
                    && scoped_group(&other.key) == scoped_group(&pool.key));
            !std::ptr::eq(other, pool)
                && other.key != pool.key
                && covers
                && !other.rolled_over
                && other.live(now)
        })
}

#[derive(Clone, Copy)]
enum Coverage {
    Known,
    Estimated,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CoverBasis {
    Known,
    CooldownEstimate,
    SharedEstimate,
}

impl CoverBasis {
    pub(super) fn is_estimate(self) -> bool {
        self != Self::Known
    }
}

fn fraction_only(pool: &Meter, other: &Meter) -> bool {
    matches!(
        (&pool.used, &other.used),
        (Used::Fraction(_), Used::Fraction(_))
    )
}

fn cover_basis(account: &AccountQuota, meter: &Meter, now: Timestamp) -> CoverBasis {
    covering_meters(account, meter, now)
        .filter(|other| fraction_only(meter, other))
        .filter_map(|other| {
            let long = is_long_window(other);
            let shared = long && meter.role == Role::Scoped && other.role == Role::Overall;
            let exhausted = other.fraction().get() >= 1.0 - EPSILON;
            (shared || exhausted).then_some(if exhausted {
                CoverBasis::CooldownEstimate
            } else {
                CoverBasis::SharedEstimate
            })
        })
        .max()
        .unwrap_or(CoverBasis::Known)
}

impl Coverage {
    fn fraction_from(self, pool: &Meter, other: &Meter, fraction: f64) -> Option<f64> {
        pool.fraction_from(other, fraction).or_else(|| match self {
            Self::Estimated if fraction_only(pool, other) => Some(fraction),
            _ => None,
        })
    }
}

fn cap_within_cover(
    account: &AccountQuota,
    meter: &Meter,
    at: Timestamp,
    now: Timestamp,
    coverage: Coverage,
) -> bool {
    let remaining = 1.0 - meter.fraction().get();
    if remaining <= EPSILON {
        return true;
    }
    let full = timing::full_burn_secs(meter.window_secs);
    covering_meters(account, meter, now)
        .filter(|other| {
            other.fraction().get() >= 1.0 - EPSILON
                || (other.role == Role::Overall && is_long_window(other))
                || meter.fraction_from(other, 1.0).is_some()
        })
        .all(|other| {
            let rollover = other.resets_at;
            let (Some(room), Some(refill)) = (
                coverage.fraction_from(meter, other, 1.0 - other.fraction().get()),
                coverage.fraction_from(meter, other, 1.0),
            ) else {
                return false;
            };
            let current_until = rollover.map_or(at, |reset_at| reset_at.min(at));
            let before = current_until.0.saturating_sub(now.0).max(0) as f64 / full as f64;
            let after = timing::refill(at, rollover, full);
            room.min(before) + refill.min(after) >= remaining - EPSILON
        })
}

fn limiting_meters<'a>(
    account: &'a AccountQuota,
    pool: &'a Meter,
    now: Timestamp,
    resets: &'a [ReadyReset<'_>],
) -> impl Iterator<Item = &'a Meter> {
    covering_meters(account, pool, now).filter(move |other| {
        let exhausted = other.fraction().get() >= 1.0 - EPSILON;
        let long_cap =
            pool.role == Role::Scoped && other.role == Role::Overall && is_long_window(other);
        let known_room = pool.fraction_from(other, 1.0).is_some();
        (exhausted || long_cap || known_room)
            && !resets.iter().any(|reset| {
                reset_matches_meter(reset.kind, other) && reset_matches_meter(reset.kind, pool)
            })
    })
}

fn capped_budget(
    account: &AccountQuota,
    pool: &Meter,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
    reserve: Option<Reserve>,
) -> Budget {
    Budget {
        limits: limiting_meters(account, pool, now, resets)
            .flat_map(|other| {
                let room =
                    Coverage::Estimated.fraction_from(pool, other, 1.0 - other.fraction().get());
                let resets_at = room.and(other.resets_at);
                let before = Limit {
                    starts_at: None,
                    resets_at,
                    room: room.unwrap_or(0.0),
                };
                let after = resets_at.and_then(|at| {
                    pool.fraction_from(other, 1.0).map(|room| Limit {
                        starts_at: Some(at),
                        resets_at: None,
                        room,
                    })
                });
                std::iter::once(before).chain(after)
            })
            .chain(shared_limit(reserve))
            .collect(),
    }
}

fn shared_limit(reserve: Option<Reserve>) -> Option<Limit> {
    reserve.and_then(Reserve::shared_room).map(|room| Limit {
        starts_at: None,
        resets_at: None,
        room,
    })
}

fn cover(
    account: &AccountQuota,
    pool: &Meter,
    resets_at: Timestamp,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
    reserve: Option<Reserve>,
) -> Cover {
    let full = timing::full_burn_secs(pool.window_secs);
    let mut cover = Cover {
        left: 1.0 - pool.fraction().get(),
        ceiling: None,
        hard_blocked: false,
        unlock: None,
    };
    for other in limiting_meters(account, pool, now, resets) {
        let exhausted = other.fraction().get() >= 1.0 - EPSILON;
        let (Some(room), Some(refill_limit)) = (
            Coverage::Estimated.fraction_from(pool, other, 1.0 - other.fraction().get()),
            Coverage::Estimated.fraction_from(pool, other, 1.0),
        ) else {
            cover.left = 0.0;
            cover.ceiling = Some(0.0);
            cover.hard_blocked = true;
            continue;
        };
        let refill = if reserve.and_then(Reserve::target).is_some()
            && !is_long_window(other)
            && other.resets_at.is_some_and(|at| now < at && at < resets_at)
        {
            refill_limit
        } else {
            let timed_refill = timing::refill(resets_at, other.resets_at, full);
            if fraction_only(pool, other) {
                timed_refill
            } else {
                timed_refill.min(refill_limit)
            }
        };
        let headroom = room + refill;
        cover.left = cover.left.min(headroom);
        cover.ceiling = Some(
            cover
                .ceiling
                .map_or(headroom, |ceiling| ceiling.min(headroom)),
        );
        if exhausted {
            cover.hard_blocked |= refill == 0.0;
            if let Some(at) = other.resets_at.filter(|&at| at > now && at < resets_at)
                && cover.unlock.as_ref().is_none_or(|unlock| unlock.at < at)
            {
                cover.unlock = Some(Unlock {
                    at,
                    name: other.name.clone(),
                });
            }
        }
    }
    cover
}

fn quota_windows<'a>(
    provider: UsageProvider,
    account: &'a AccountQuota,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
) -> Vec<Quota<'a>> {
    account
        .meter_trees
        .iter()
        .filter_map(|tree| {
            tree.meters()
                .filter_map(|meter| quota_window(provider, account, meter, now, resets))
                .min_by(|left, right| {
                    let priority = |quota: &Quota<'_>| {
                        (
                            quota
                                .reserve
                                .is_some_and(|reserve| reserve.target().is_none()),
                            quota.claim_by.unwrap_or(quota.resets_at),
                            quota.meter.role,
                        )
                    };
                    priority(left)
                        .cmp(&priority(right))
                        .then_with(|| right.left.total_cmp(&left.left))
                        .then_with(|| left.meter.name.cmp(&right.meter.name))
                })
        })
        .collect()
}

fn quota_window<'a>(
    provider: UsageProvider,
    account: &'a AccountQuota,
    meter: &'a Meter,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
) -> Option<Quota<'a>> {
    let deadline = |window: &Meter| claim_deadline(account, window, now, resets);
    let reserve = reserve(provider, account, meter, now, |window| {
        deadline(window).is_some()
    });
    let claim_by = reserve
        .is_none_or(Reserve::allows_cap)
        .then(|| deadline(meter))
        .flatten();
    let resets_at = if claim_by.is_some() {
        meter.resets_at
    } else {
        meter.deadline()
    }?;
    let used = meter.fraction().get();
    if !(is_long_window(meter) && !meter.rolled_over && in_spend_horizon(resets_at, now)) {
        return None;
    }
    let has_reset = matching_resets(resets, meter).next().is_some();
    let cover_basis = cover_basis(account, meter, now);
    if used >= 1.0 - EPSILON {
        return (reserve.is_some()
            || (has_reset && !capped_blocked_by_limit(account, meter, resets_at, now, resets)))
        .then(|| Quota {
            meter,
            resets_at,
            used,
            left: 0.0,
            reserve,
            claim_by,
            budget: capped_budget(account, meter, now, resets, reserve),
            unlock: None,
            cover_basis,
        });
    }
    let cover = cover(account, meter, resets_at, now, resets, reserve);
    let usable = 1.0 - cover.left <= MAX_USED + EPSILON || (has_reset && !cover.hard_blocked);
    let left = if let Some(reserve) = reserve {
        reserve.target().map_or(0.0, |target| {
            cover.left.min(f64::from(target) / 100.0 - used).max(0.0)
        })
    } else {
        cover.left
    };
    let include = match reserve {
        None => usable,
        Some(reserve) if reserve.target().is_some() => !cover.hard_blocked && left > EPSILON,
        Some(_) => true,
    };
    include.then_some(Quota {
        meter,
        resets_at,
        used,
        left,
        reserve,
        claim_by,
        budget: Budget {
            limits: cover
                .ceiling
                .map(|room| Limit {
                    starts_at: None,
                    resets_at: None,
                    room,
                })
                .into_iter()
                .chain(shared_limit(reserve))
                .collect(),
        },
        unlock: cover.unlock,
        cover_basis,
    })
}

fn plan_tone(view: &UsageView, due: Timestamp) -> Tone {
    text::deadline_tone(seconds_left(view, due))
}

pub(super) fn clock_at(view: &UsageView, at: Timestamp) -> String {
    text::clock(at, view.now, view.utc_offset_secs)
}

fn standalone_steps(
    view: &UsageView,
    account: &AccountQuota,
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
) -> Vec<Step> {
    balances
        .iter()
        .map(|balance| balance_step(view, balance))
        .chain(
            resets
                .iter()
                .map(|reset| unmatched_reset_step(view, account, reset)),
        )
        .collect()
}

enum ResetUse {
    Work {
        full: i64,
    },
    Spare,
    AwaitingCap,
    Blocked {
        name: String,
        at: Option<Timestamp>,
        full: Option<i64>,
    },
}

fn reset_use(account: &AccountQuota, reset: &ReadyReset<'_>, now: Timestamp) -> ResetUse {
    let targets: Vec<&Meter> = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|meter| {
            !meter.rolled_over && meter.live(now) && reset_matches_meter(reset.kind, meter)
        })
        .collect();
    if targets.is_empty() {
        return if matches!(reset.kind, "session" | "fable") {
            ResetUse::Spare
        } else {
            ResetUse::AwaitingCap
        };
    }
    let long: Vec<&Meter> = targets
        .into_iter()
        .filter(|meter| is_long_window(meter))
        .collect();
    if long.is_empty() {
        return ResetUse::Spare;
    }
    let blockers = |target: &Meter| -> Vec<&Meter> {
        account
            .meters()
            .chain(&account.hidden_meters)
            .filter(|&other| {
                is_long_window(other)
                    && is_same_scope_exhausted_blocker(target, other, now)
                    && !reset_matches_meter(reset.kind, other)
            })
            .collect()
    };
    let free: Vec<&Meter> = long
        .iter()
        .copied()
        .filter(|target| blockers(target).is_empty())
        .collect();
    let at_cap = |target: &Meter| target.fraction().get() >= 1.0 - EPSILON;
    if !free.is_empty() {
        return free
            .iter()
            .filter(|target| at_cap(target))
            .map(|target| timing::full_burn_secs(target.window_secs))
            .max()
            .map_or(ResetUse::AwaitingCap, |full| ResetUse::Work { full });
    }
    long.iter()
        .filter_map(|target| {
            let blockers = blockers(target);
            let last = blockers.iter().max_by_key(|other| other.deadline())?;
            let at = if blockers.iter().all(|other| other.deadline().is_some()) {
                last.deadline()
            } else {
                None
            };
            let full = at
                .filter(|&at| at_cap(target) && target.live(at))
                .map(|_| timing::full_burn_secs(target.window_secs));
            Some((at, last.name.clone(), full))
        })
        .min_by_key(|(at, _, full)| (full.is_none(), at.unwrap_or(Timestamp(i64::MAX))))
        .map_or(ResetUse::Spare, |(at, name, full)| ResetUse::Blocked {
            name,
            at,
            full,
        })
}

fn mark_of(meter: &Meter) -> Option<ExpectedMark> {
    meter.active_expected().map(|expected| ExpectedMark {
        hint: expected.hint.clone(),
        kind: expected.kind,
        time: expected.time,
        provider_resets_at: meter.resets_at,
    })
}

fn may_land_now(view: &UsageView, scope: &[&Meter]) -> bool {
    scope.iter().any(|meter| {
        meter
            .active_expected()
            .and_then(|expected| expected.uncertain_start)
            .is_some_and(|start| {
                seconds_left(view, start) <= timing::full_burn_secs(meter.window_secs)
            })
    })
}

fn held_mark(
    account: &AccountQuota,
    ready: &[ReadyReset<'_>],
    reset: &ReadyReset<'_>,
) -> Option<ExpectedMark> {
    let expected = account.expected.as_ref()?;
    account
        .meters()
        .chain(&account.hidden_meters)
        .find(|meter| {
            expected::covers(meter, expected.at)
                && reset_matches_meter(reset.kind, meter)
                && holds_bucket(ready, meter, expected.time.end(), reset.bucket_key())
        })
        .map(|meter| ExpectedMark {
            hint: expected.hint.clone(),
            kind: expected.kind,
            time: expected.time,
            provider_resets_at: meter.resets_at,
        })
}

fn holds_bucket(
    ready: &[ReadyReset<'_>],
    meter: &Meter,
    reset_at: Timestamp,
    bucket: (Timestamp, &str),
) -> bool {
    let burn = timing::full_burn_secs(meter.window_secs);
    let mut free_at = reset_at.0;
    for reset in matching_resets(ready, meter) {
        let count = i64::try_from(reset.count()).unwrap_or(i64::MAX);
        let done_at = free_at.saturating_add(burn.saturating_mul(count));
        let fits = done_at <= reset.expires_at.0;
        if reset.bucket_key() == bucket {
            return fits;
        }
        if fits {
            free_at = done_at;
        }
    }
    false
}

fn held_reset_step(view: &UsageView, reset: &ReadyReset<'_>, mark: ExpectedMark) -> Step {
    let plan = format!(
        "Keep until after the expected reset; claim at cap, before {}",
        deadline_date(view, reset.expires_at)
    );
    let from = mark.time.end();
    Step {
        expected: Some(mark),
        ..reset_step(reset, (plan, Tone::Dim), Tone::Dim, None)
            .available_from(from)
            .on_hold()
    }
}

fn reserved_reset_step(view: &UsageView, reset: &ReadyReset<'_>, verify: bool) -> Step {
    let deadline = deadline_date(view, reset.expires_at);
    let plan = if verify {
        format!("Wait for a fresh reading before claiming; expires {deadline}")
    } else {
        format!("Wait for a confirmed refill before reaching the cap to claim; expires {deadline}")
    };
    reset_step(reset, (plan, Tone::Warn), Tone::Warn, None).on_hold()
}

enum FirstCapBlock<'a> {
    CappedUntilExpiry(&'a str),
    AssumedPace,
    Cover,
}

fn first_cap_block<'a>(
    account: &'a AccountQuota,
    meter: &'a Meter,
    reset: &ReadyReset<'_>,
    now: Timestamp,
    ready: &[ReadyReset<'_>],
) -> Option<FirstCapBlock<'a>> {
    let at = reset.expires_at;
    let before_rollover = meter.resets_at.is_none_or(|end| at <= end);
    let exhausted = || {
        covering_meters(account, meter, now).filter(|other| other.fraction().get() >= 1.0 - EPSILON)
    };
    let available_at = exhausted()
        .filter(|other| !reset_matches_meter(reset.kind, other))
        .try_fold(now, |available, other| {
            let end = other
                .resets_at
                .filter(|&end| end < at)
                .ok_or(other.name.as_str())?;
            Ok(available.max(end))
        });
    let below_cap = meter.fraction().get() < 1.0 - EPSILON;
    let block = if let Err(name) = available_at
        && below_cap
    {
        FirstCapBlock::CappedUntilExpiry(name)
    } else if before_rollover
        && below_cap
        && available_at.is_ok_and(|from| assumed_cap_start(meter, at) < from)
    {
        FirstCapBlock::AssumedPace
    } else if !cover_basis(account, meter, now).is_estimate()
        && !cap_within_cover(account, meter, at, now, Coverage::Known)
    {
        FirstCapBlock::Cover
    } else {
        return None;
    };
    let can_clear = ready.iter().any(|clearing| {
        reset_matches_meter(clearing.kind, meter)
            && exhausted().any(|cover| reset_matches_meter(clearing.kind, cover))
    });
    (!can_clear).then_some(block)
}

fn account_resets<'a>(
    view: &UsageView,
    provider: UsageProvider,
    account: &'a AccountQuota,
) -> (Vec<ReadyReset<'a>>, Vec<Step>) {
    let resets = reset_groups(account, view.now, ResetStatus::Ready);
    let mut held: Vec<_> = reset_groups(account, view.now, ResetStatus::Unverified)
        .iter()
        .map(|reset| {
            let deadline = deadline_date(view, reset.expires_at);
            let plan = format!("Verify reset eligibility (expires {deadline})");
            let mut step =
                reset_step_with_status(reset, (plan, Tone::Warn), Tone::Warn, None, "unverified")
                    .on_hold();
            step.reset_attention = Some(ResetAttention::CapOrScopeUnverified);
            step
        })
        .collect();
    if !matches!(account.freshness, FreshnessState::Fresh { .. }) {
        held.extend(
            resets
                .iter()
                .map(|reset| reserved_reset_step(view, reset, true)),
        );
        return (Vec::new(), held);
    }
    let reserved: Vec<_> = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|meter| !meter.rolled_over && meter.live(view.now))
        .filter_map(|meter| {
            reserve(provider, account, meter, view.now, |window| {
                claim_deadline(account, window, view.now, &resets).is_some()
            })
            .filter(|state| !state.allows_cap())
            .map(|state| (meter, state))
        })
        .collect();
    let mut ready = Vec::new();
    for reset in &resets {
        let mut target_blocks = account
            .meters()
            .chain(&account.hidden_meters)
            .filter(|meter| {
                is_long_window(meter)
                    && !meter.rolled_over
                    && meter.live(view.now)
                    && reset_matches_meter(reset.kind, meter)
            })
            .map(|meter| first_cap_block(account, meter, reset, view.now, &resets));
        if let Some(Some(block)) = target_blocks.next()
            && target_blocks.all(|block| block.is_some())
        {
            let deadline = deadline_date(view, reset.expires_at);
            let plan = match block {
                FirstCapBlock::CappedUntilExpiry(name) => {
                    format!("Spare reset; {name} stays capped until after it expires, {deadline}")
                }
                FirstCapBlock::AssumedPace => format!("Cap misses {deadline} at assumed pace"),
                FirstCapBlock::Cover => {
                    format!("Wait for enough shared allowance to reach the cap; expires {deadline}")
                }
            };
            let tone = urgent(seconds_left(view, reset.expires_at));
            let mut step = reset_step(reset, (plan, tone), tone, Some(tone)).on_hold();
            if matches!(block, FirstCapBlock::AssumedPace) {
                step.reset_attention = Some(ResetAttention::AssumedPace);
            }
            held.push(step);
            continue;
        }
        let mut matching = reserved
            .iter()
            .filter(|(meter, _)| reset_matches_meter(reset.kind, meter))
            .map(|(_, state)| *state)
            .peekable();
        let step = if matching.peek().is_none() {
            held_mark(account, &resets, reset).map(|mark| held_reset_step(view, reset, mark))
        } else {
            let verify = matching.any(|state| state == Reserve::HoldFreshReading);
            Some(if verify {
                reserved_reset_step(view, reset, true)
            } else if let Some(mark) = held_mark(account, &resets, reset) {
                held_reset_step(view, reset, mark)
            } else {
                reserved_reset_step(view, reset, false)
            })
        };
        if let Some(step) = step {
            held.push(step);
        } else {
            ready.push(reset.clone());
        }
    }
    (ready, held)
}

fn unmatched_reset_step(view: &UsageView, account: &AccountQuota, reset: &ReadyReset<'_>) -> Step {
    let mut step = match reset_use(account, reset, view.now) {
        ResetUse::Spare => buffer_reset_step(view, reset),
        ResetUse::AwaitingCap => awaiting_cap_step(view, reset, None),
        ResetUse::Blocked { name, at, full } => {
            if let Some(at) = at.filter(|&at| at < reset.expires_at) {
                let Some(full) = full else {
                    return awaiting_cap_step(view, reset, Some((&name, at)));
                };
                let plan = format!(
                    "Claim after {name} resets {}, by {}",
                    clock_at(view, at),
                    clock_at(view, reset.expires_at)
                );
                reset_step(reset, (plan, Tone::Dim), Tone::Dim, None)
                    .working(Work::windows(reset.count(), full, reset.expires_at))
                    .available_from(at)
                    .free()
            } else {
                let plan = format!(
                    "Spare reset; {name} stays capped until after it expires, {}",
                    deadline_date(view, reset.expires_at)
                );
                Step {
                    on_hold: true,
                    ..reset_step(reset, (plan, Tone::Dim), Tone::Dim, None)
                }
            }
        }
        ResetUse::Work { full } => {
            let work = Work::windows(reset.count(), full, reset.expires_at);
            let plan = format!(
                "Claim by {}, then burn (~{})",
                clock_at(view, reset.expires_at),
                timing::span_text(work.secs)
            );
            reset_step(
                reset,
                (plan, plan_tone(view, reset.expires_at)),
                Tone::Plain,
                None,
            )
            .working(work)
            .free()
        }
    };
    step.cover_basis = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|meter| {
            is_long_window(meter)
                && !meter.rolled_over
                && meter.live(view.now)
                && reset_matches_meter(reset.kind, meter)
        })
        .map(|meter| cover_basis(account, meter, view.now))
        .max()
        .unwrap_or(CoverBasis::Known);
    step
}

fn awaiting_cap_step(
    view: &UsageView,
    reset: &ReadyReset<'_>,
    blocker: Option<(&str, Timestamp)>,
) -> Step {
    let deadline = clock_at(view, reset.expires_at);
    let plan = if let Some((name, at)) = blocker {
        format!(
            "Wait for {name} to reset {}, then verify the cap before {deadline}",
            clock_at(view, at)
        )
    } else {
        format!("Check cap before claiming by {deadline}")
    };
    let tone = plan_tone(view, reset.expires_at);
    let mut step = reset_step(reset, (plan, tone), tone, None).on_hold();
    step.reset_attention = Some(ResetAttention::CapOrScopeUnverified);
    step
}

fn buffer_reset_step(view: &UsageView, reset: &ReadyReset<'_>) -> Step {
    let tone = if seconds_left(view, reset.expires_at) <= 3 * DAY {
        Tone::Warn
    } else {
        Tone::Dim
    };
    let plan = format!(
        "Spare reset; claim only at cap, before {}",
        deadline_date(view, reset.expires_at)
    );
    Step {
        on_hold: true,
        ..reset_step(reset, (plan, tone), tone, None)
    }
}

fn claim_step(view: &UsageView, reset: &ReadyReset<'_>, plan: String, work: Work) -> Step {
    let tone = urgent(seconds_left(view, reset.expires_at));
    Step {
        deadline_is_clock: true,
        ..reset_step(reset, (plan, tone), tone, Some(tone))
    }
    .working(work)
}

fn claim_again_step(view: &UsageView, claim: &Claim<'_>, available_at: Option<Timestamp>) -> Step {
    let plan = format!(
        "Claim by {}, then burn again (~{})",
        clock_at(view, claim.reset.expires_at),
        timing::span_text(claim.work.secs)
    );
    let step = claim_step(view, &claim.reset, plan, claim.work);
    match available_at {
        Some(at) => step.available_from(at),
        None => step,
    }
}

fn quota_pace(
    view: &UsageView,
    quota: &Quota<'_>,
    claims: &[Claim<'_>],
    unlocks_at: Option<Timestamp>,
) -> Pace {
    let start = unlocks_at.map_or(view.now, |at| at.max(view.now));
    Pace::new(start, quota.left, quota.resets_at, claims)
}

fn burn_plan(view: &UsageView, quota: &Quota<'_>, scope: &str) -> (String, Tone) {
    let need = quota.need();
    if let Some(target) = quota.reserve.and_then(Reserve::target) {
        let start = quota.unlock.as_ref().map_or(view.now, |unlock| unlock.at);
        let left = quota.resets_at.0.saturating_sub(start.0);
        let (warning, tone) = if need > left {
            (
                format!(", {} available", timing::span_text(left)),
                Tone::Warn,
            )
        } else {
            (String::new(), plan_tone(view, quota.resets_at))
        };
        return (
            format!(
                "Use {scope} up to {target}%; needs ~{} at assumed pace{warning}",
                timing::span_text(need),
            ),
            tone,
        );
    }
    let left = seconds_left(view, quota.resets_at);
    let burn = format!("Burn {scope}");
    if need > left {
        (
            format!(
                "{burn} now at full pace; needs ~{}, {} left",
                timing::span_text(need),
                timing::span_text(left)
            ),
            Tone::Crit,
        )
    } else {
        (
            format!("{burn}; needs ~{}", timing::span_text(need)),
            plan_tone(view, quota.resets_at),
        )
    }
}

fn active_colliding_units(
    view: &UsageView,
    quota: &Quota<'_>,
    name: &str,
    collisions: &[Claim<'_>],
    buffers: &[ReadyReset<'_>],
    order_pos: usize,
) -> (StepUnit, Vec<StepUnit>) {
    let scope = name.to_ascii_lowercase();
    let cutoff = collisions[0].reset.expires_at;
    let effective = cutoff.min(quota.resets_at);
    let room = seconds_left(view, effective);
    let plan = if quota.need() <= room {
        (
            format!(
                "Burn {scope} to the cap (~{})",
                timing::span_text(quota.need())
            ),
            plan_tone(view, effective),
        )
    } else if cutoff <= quota.resets_at {
        (
            format!(
                "Burn {scope} until the claim; only ~{} of ~{} fits",
                timing::span_text(room),
                timing::span_text(quota.need())
            ),
            plan_tone(view, effective),
        )
    } else {
        burn_plan(view, quota, &scope)
    };
    let pace = quota_pace(view, quota, collisions, None);
    let burn = quota_step(view, quota, name, plan, pace).working(quota.work(effective));
    let mut primary_steps = vec![if quota.reserve.is_none() {
        burn.shadowing(quota.refill_job())
    } else {
        burn
    }];
    let (first_collisions, later_collisions) =
        collisions.split_at(collisions.partition_point(|claim| claim.reset.expires_at == cutoff));
    primary_steps.extend(
        first_collisions
            .iter()
            .map(|claim| claim_again_step(view, claim, None).after_refill(quota.resets_at)),
    );
    let mut extras: Vec<_> = later_collisions
        .iter()
        .map(|claim| StepUnit {
            sort_at: claim.reset.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![claim_again_step(view, claim, None).after_refill(quota.resets_at)],
        })
        .chain(buffers.iter().map(|reset| StepUnit {
            sort_at: reset.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![buffer_reset_step(view, reset)],
        }))
        .collect();
    extras.sort_by_key(|unit| (unit.sort_at, unit.kind, unit.order_pos));
    (
        StepUnit {
            sort_at: effective,
            kind: UnitKind::QuotaBlock,
            order_pos,
            steps: primary_steps,
        },
        extras,
    )
}

fn blocker_cleared_units(
    view: &UsageView,
    quota: &Quota<'_>,
    name: &str,
    pool_resets: &[ReadyReset<'_>],
    clear_idx: usize,
    order_pos: usize,
) -> (Vec<StepUnit>, StepUnit, Vec<StepUnit>) {
    let scope = name.to_ascii_lowercase();
    let mut remainder = pool_resets[clear_idx].clone();
    let cleared = remainder.take(1);
    let clear_reset = &cleared;
    let (near, far): (Vec<_>, Vec<_>) = pool_resets
        .iter()
        .enumerate()
        .filter(|&(idx, _)| idx != clear_idx)
        .map(|(_, reset)| reset.clone())
        .chain((remainder.count() > 0).then_some(remainder))
        .partition(|reset| reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY));
    let (claims, spare) = quota.claims(&mut quota.budget_after_burn(), near);
    let pace = quota_pace(view, quota, &claims, None);
    let claim = vec![StepUnit {
        sort_at: clear_reset.expires_at,
        kind: UnitKind::Branch2Claim,
        order_pos,
        steps: vec![Step {
            clears_cover: true,
            ..claim_step(
                view,
                clear_reset,
                format!(
                    "Claim by {} to lift the cap",
                    clock_at(view, clear_reset.expires_at)
                ),
                Work::claim(clear_reset.expires_at),
            )
        }],
    }];
    let burn = StepUnit {
        sort_at: quota.resets_at,
        kind: UnitKind::QuotaBlock,
        order_pos,
        steps: vec![
            quota_step(
                view,
                quota,
                name,
                (
                    format!("Then burn {scope} (~{})", timing::span_text(quota.need())),
                    plan_tone(view, quota.resets_at),
                ),
                pace,
            )
            .working(quota.work(quota.resets_at))
            .shadowing(quota.refill_job()),
        ],
    };
    let mut extras: Vec<_> = claims
        .iter()
        .map(|claim| {
            (
                claim.reset.expires_at,
                claim_again_step(view, claim, None).after_refill(quota.resets_at),
            )
        })
        .chain(
            spare
                .iter()
                .chain(&far)
                .map(|reset| (reset.expires_at, buffer_reset_step(view, reset))),
        )
        .map(|(expires_at, step)| StepUnit {
            sort_at: expires_at.max(clear_reset.expires_at),
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![step],
        })
        .collect();
    extras.sort_by_key(|unit| (unit.sort_at, unit.kind, unit.order_pos));
    (claim, burn, extras)
}

fn capped_pool_steps(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    name: &str,
    pool_resets: &[ReadyReset<'_>],
    balances: &[Balance<'_>],
    unmatched_resets: &[&ReadyReset<'_>],
) -> Vec<Step> {
    let Some((earliest_idx, earliest)) = pool_resets
        .iter()
        .enumerate()
        .min_by_key(|(_, reset)| reset.expires_at)
    else {
        return standalone_steps(view, account, balances, &[]);
    };
    let claim_now = || {
        let units = capped_claim_units(view, account, quota, name, pool_resets, earliest_idx, 0);
        paired_pool_steps(view, account, balances, unmatched_resets, units)
    };
    if quota.resets_at >= earliest.expires_at {
        return claim_now();
    }
    let waiting = paired_pool_steps(
        view,
        account,
        balances,
        unmatched_resets,
        capped_rollover_units(view, quota, name, pool_resets, 0),
    );
    if timeline_of(view.now, &waiting).is_some_and(|timeline| timeline.feasible) {
        waiting
    } else {
        claim_now()
    }
}

fn capped_rollover_units(
    view: &UsageView,
    quota: &Quota<'_>,
    name: &str,
    pool_resets: &[ReadyReset<'_>],
    order_pos: usize,
) -> (Vec<StepUnit>, StepUnit, Vec<StepUnit>) {
    let scope = name.to_ascii_lowercase();
    let full = quota.full();
    let mut budget = quota.budget.clone();
    let fresh_windows = budget.take(quota.resets_at, 1.0);
    let fresh_work = Work::fraction(fresh_windows, full, quota.resets_at);
    let fresh = timing::span_text(fresh_work.secs);
    let horizon = quota.next_reset();
    let (near, far): (Vec<_>, Vec<_>) = pool_resets
        .iter()
        .cloned()
        .partition(|reset| reset.expires_at <= horizon);
    let (claims, spare) = quota.claims(&mut budget, near);
    let base_due = claims
        .first()
        .map_or(horizon, |claim| claim.reset.expires_at);
    let pace = Pace::new(quota.resets_at, fresh_windows, horizon, &claims);
    let mut extras: Vec<_> = claims
        .iter()
        .map(|claim| {
            let plan = format!(
                "Claim at cap before {}, then burn again (~{})",
                deadline_date(view, claim.reset.expires_at),
                timing::span_text(claim.work.secs)
            );
            (
                claim.reset.expires_at,
                claim_step(view, &claim.reset, plan, claim.work).available_from(quota.resets_at),
            )
        })
        .chain(
            spare
                .iter()
                .chain(&far)
                .map(|reset| (reset.expires_at, buffer_reset_step(view, reset))),
        )
        .map(|(expires_at, step)| StepUnit {
            sort_at: expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![step],
        })
        .collect();
    extras.sort_by_key(|unit| (unit.sort_at, unit.kind, unit.order_pos));
    (
        Vec::new(),
        StepUnit {
            sort_at: quota.resets_at,
            kind: UnitKind::QuotaBlock,
            order_pos,
            steps: vec![
                quota_step(
                    view,
                    quota,
                    name,
                    (
                        format!("Wait for reset, then burn {scope} (~{fresh})"),
                        plan_tone(view, base_due),
                    ),
                    pace,
                )
                .working(Work::fraction(fresh_windows, full, base_due))
                .available_from(quota.resets_at),
            ],
        },
        extras,
    )
}

fn capped_claim_units(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    name: &str,
    pool_resets: &[ReadyReset<'_>],
    earliest_idx: usize,
    order_pos: usize,
) -> (Vec<StepUnit>, StepUnit, Vec<StepUnit>) {
    let scope = name.to_ascii_lowercase();
    let earliest = &pool_resets[earliest_idx];
    let full = quota.full();
    let wait_until = max_blocker_reset_before(account, quota.meter, earliest, view.now);
    let burn_start = wait_until.map_or(view.now, |ts| Timestamp(ts.0.max(view.now.0)));
    let (near, far): (Vec<_>, Vec<_>) =
        pool_resets.iter().enumerate().partition(|&(idx, reset)| {
            idx == earliest_idx || reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY)
        });
    let near: Vec<_> = near.into_iter().map(|(_, reset)| reset.clone()).collect();
    let far: Vec<_> = far.into_iter().map(|(_, reset)| reset.clone()).collect();
    let mut budget = quota.budget.clone();
    let (claims, spare) = quota.claims(&mut budget, near);
    let after_rollover = budget.take(quota.resets_at, 1.0);
    let pace = Pace::new(
        burn_start,
        claims.first().map_or(0.0, |claim| claim.last),
        quota.resets_at,
        &claims,
    );
    let mut leading = Vec::new();
    if let Some(block_at) = wait_until {
        leading.push(StepUnit {
            sort_at: block_at,
            kind: UnitKind::Branch2Wait,
            order_pos,
            steps: vec![Step {
                deadline_at: block_at,
                ..quota_step(
                    view,
                    quota,
                    name,
                    (
                        format!(
                            "Wait until {}, then claim and burn",
                            clock_at(view, block_at)
                        ),
                        plan_tone(view, block_at),
                    ),
                    pace.clone(),
                )
            }],
        });
    }
    let claim_at = if burn_start > view.now {
        format!(" at {}", clock_at(view, burn_start))
    } else {
        String::new()
    };
    if let Some(first) = claims.first() {
        let claim_plan = format!(
            "Claim{claim_at}, then burn {scope} (~{})",
            timing::span_text(first.work.secs)
        );
        leading.push(StepUnit {
            sort_at: first.reset.expires_at,
            kind: UnitKind::Branch2Claim,
            order_pos,
            steps: vec![Step {
                clears_cover: wait_until.is_none(),
                ..claim_step(view, &first.reset, claim_plan, first.work)
                    .available_from(burn_start)
                    .after_refill(quota.resets_at)
            }],
        });
    }
    let extras = claims
        .iter()
        .skip(1)
        .map(|claim| {
            (
                claim.reset.expires_at,
                claim_again_step(view, claim, Some(burn_start)).after_refill(quota.resets_at),
            )
        })
        .chain(
            spare
                .iter()
                .chain(&far)
                .map(|reset| (reset.expires_at, buffer_reset_step(view, reset))),
        )
        .map(|(expires_at, step)| StepUnit {
            sort_at: expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![step],
        })
        .collect();
    (
        leading,
        StepUnit {
            sort_at: quota.resets_at,
            kind: UnitKind::QuotaBlock,
            order_pos,
            steps: if after_rollover > EPSILON {
                vec![
                    quota_step(
                        view,
                        quota,
                        name,
                        (
                            format!("Burn {scope} again after rollover"),
                            plan_tone(view, quota.resets_at),
                        ),
                        pace,
                    )
                    .working(Work::fraction(after_rollover, full, quota.next_reset()))
                    .available_from(quota.resets_at)
                    .refilling(),
                ]
            } else {
                Vec::new()
            },
        },
        extras,
    )
}

fn paired_pool_steps(
    view: &UsageView,
    account: &AccountQuota,
    balances: &[Balance<'_>],
    unmatched_resets: &[&ReadyReset<'_>],
    (leading, burn, extras): (Vec<StepUnit>, StepUnit, Vec<StepUnit>),
) -> Vec<Step> {
    leading
        .into_iter()
        .chain(std::iter::once(burn))
        .chain(extras)
        .flat_map(|unit| unit.steps)
        .chain(balances.iter().map(|balance| balance_step(view, balance)))
        .chain(
            unmatched_resets
                .iter()
                .map(|reset| unmatched_reset_step(view, account, reset)),
        )
        .collect()
}

fn quota_steps(
    view: &UsageView,
    provider: UsageProvider,
    account: &AccountQuota,
    quota: &Quota<'_>,
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
) -> (Vec<Step>, PlannedAllowance) {
    let pool_resets: Vec<_> = matching_resets(resets, quota.meter).cloned().collect();
    let unmatched_resets: Vec<_> = resets
        .iter()
        .filter(|reset| !reset_matches_meter(reset.kind, quota.meter))
        .collect();
    pool_steps(
        view,
        provider,
        account,
        quota,
        pool_resets,
        balances,
        &unmatched_resets,
    )
}

fn pool_steps(
    view: &UsageView,
    provider: UsageProvider,
    account: &AccountQuota,
    quota: &Quota<'_>,
    pool_resets: Vec<ReadyReset<'_>>,
    balances: &[Balance<'_>],
    unmatched_resets: &[&ReadyReset<'_>],
) -> (Vec<Step>, PlannedAllowance) {
    let name = quota_name(account, quota.meter);
    let scope = name.to_ascii_lowercase();
    let hold = quota
        .reserve
        .and_then(|reserve| reserve.hold_message(&scope));
    let mut steps: Vec<_> = if let Some(message) = hold {
        let budget = quota_pace(view, quota, &[], None);
        std::iter::once(quota_step(view, quota, name, (message, Tone::Warn), budget).on_hold())
            .chain(balances.iter().map(|balance| balance_step(view, balance)))
            .chain(
                unmatched_resets
                    .iter()
                    .map(|reset| unmatched_reset_step(view, account, reset)),
            )
            .collect()
    } else {
        claimable_pool_steps(
            view,
            account,
            quota,
            &pool_resets,
            balances,
            unmatched_resets,
        )
    };
    let allocated = |step: &Step| {
        step.kind == SpendKind::ResetCredit
            && pool_resets.iter().any(|reset| {
                reset.expires_at == step.deadline_at
                    && step.reset_scope.as_deref() == Some(reset.kind)
                    && step.reset_credits.iter().any(|&(number, _)| {
                        reset
                            .credits
                            .iter()
                            .any(|&(allocated, _)| number == allocated)
                    })
            })
    };
    for step in steps.iter_mut().filter(|step| allocated(step)) {
        step.cover_basis = quota.cover_basis;
    }
    let claim_index = quota.claim_by.and_then(|at| {
        steps
            .iter()
            .position(|step| allocated(step) && step.carries_work() && step.deadline_at == at)
    });
    if quota.claim_by.is_some() && claim_index.is_none() {
        let (mut steps, allowance) =
            if let Some(safe) = quota_window(provider, account, quota.meter, view.now, &[]) {
                pool_steps(
                    view,
                    provider,
                    account,
                    &safe,
                    Vec::new(),
                    balances,
                    unmatched_resets,
                )
            } else {
                let resets: Vec<_> = unmatched_resets
                    .iter()
                    .map(|reset| (*reset).clone())
                    .collect();
                (
                    standalone_steps(view, account, balances, &resets),
                    PlannedAllowance {
                        key: quota.meter.key.clone(),
                        reserve: None,
                        claim_by: None,
                        target_used_percent: 0,
                        cover_basis: CoverBasis::Known,
                    },
                )
            };
        steps.extend(
            pool_resets
                .iter()
                .map(|reset| reserved_reset_step(view, reset, false)),
        );
        return (steps, allowance);
    }
    let claim_by = claim_index.and_then(|index| {
        let step = &mut steps[index];
        if step.is_assumed_cover() {
            return None;
        }
        step.claim_at_cap = !step.clears_cover || quota.used >= 1.0 - EPSILON;
        Some(step.deadline_at)
    });
    let allowance = PlannedAllowance {
        key: quota.meter.key.clone(),
        reserve: quota.reserve,
        claim_by,
        target_used_percent: (0..=100)
            .rev()
            .find(|&target| f64::from(target) / 100.0 <= quota.used + quota.left + EPSILON)
            .unwrap_or(0),
        cover_basis: quota.cover_basis,
    };
    (steps, allowance)
}

fn claimable_pool_steps(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    pool_resets: &[ReadyReset<'_>],
    balances: &[Balance<'_>],
    unmatched_resets: &[&ReadyReset<'_>],
) -> Vec<Step> {
    let name = quota_name(account, quota.meter);
    if quota.used >= 1.0 - EPSILON {
        if pool_resets.is_empty() {
            let owned_resets: Vec<_> = unmatched_resets.iter().copied().cloned().collect();
            return standalone_steps(view, account, balances, &owned_resets);
        }
        return capped_pool_steps(
            view,
            account,
            quota,
            name,
            pool_resets,
            balances,
            unmatched_resets,
        );
    }
    if let Some((clear_idx, _)) = blocker_clearing_reset(account, quota, view.now, pool_resets) {
        let units = blocker_cleared_units(view, quota, name, pool_resets, clear_idx, 0);
        return paired_pool_steps(view, account, balances, unmatched_resets, units);
    }
    let scope = name.to_ascii_lowercase();
    let unlocks_at = quota.unlock.as_ref().map(|unlock| unlock.at);
    let (pre_unlock_resets, post_unlock_resets): (Vec<_>, Vec<_>) = pool_resets
        .iter()
        .cloned()
        .partition(|reset| unlocks_at.is_some_and(|unlocks| reset.expires_at <= unlocks));
    let (near, mut buffers): (Vec<_>, Vec<_>) = post_unlock_resets
        .into_iter()
        .partition(|reset| reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY));
    let (collisions, spare) = quota.claims(&mut quota.budget_after_burn(), near);
    buffers.extend(spare);
    let mut steps: Vec<Step> = balances
        .iter()
        .map(|balance| balance_step(view, balance))
        .chain(
            unmatched_resets
                .iter()
                .copied()
                .chain(pre_unlock_resets.iter())
                .map(|reset| unmatched_reset_step(view, account, reset)),
        )
        .collect();
    if let Some(unlock) = &quota.unlock {
        let due = collisions.first().map_or(quota.resets_at, |claim| {
            claim.reset.expires_at.min(quota.resets_at)
        });
        let tone = if quota.resets_at.0.saturating_sub(unlock.at.0) <= DAY {
            Tone::Warn
        } else {
            Tone::Dim
        };
        let pace = quota_pace(view, quota, &collisions, Some(unlock.at));
        let (burn, _) = burn_plan(view, quota, &scope);
        let step = quota_step(
            view,
            quota,
            name,
            (
                if quota.reserve.is_some() {
                    format!(
                        "{} capped until {}; {burn}",
                        unlock.name,
                        clock_at(view, unlock.at)
                    )
                } else {
                    format!(
                        "{} capped until {}; then burn {scope} (~{})",
                        unlock.name,
                        clock_at(view, unlock.at),
                        timing::span_text(quota.need())
                    )
                },
                tone,
            ),
            pace,
        )
        .working(quota.work(due))
        .available_from(unlock.at);
        steps.push(if quota.reserve.is_none() {
            step.shadowing(quota.refill_job())
        } else {
            step
        });
        steps.extend(collisions.iter().map(|claim| {
            claim_again_step(view, claim, Some(unlock.at)).after_refill(quota.resets_at)
        }));
        steps.extend(buffers.iter().map(|reset| buffer_reset_step(view, reset)));
    } else if collisions.is_empty() {
        steps.push(
            quota_step(
                view,
                quota,
                name,
                burn_plan(view, quota, &scope),
                quota_pace(view, quota, &[], None),
            )
            .working(quota.work(quota.resets_at)),
        );
        steps.extend(buffers.iter().map(|reset| buffer_reset_step(view, reset)));
    } else {
        let (primary, extras) = active_colliding_units(view, quota, name, &collisions, &buffers, 0);
        steps.extend(primary.steps);
        steps.extend(extras.into_iter().flat_map(|unit| unit.steps));
    }
    steps
}

fn quota_name<'a>(account: &AccountQuota, meter: &'a Meter) -> &'a str {
    if meter.name == "General weekly"
        && !account
            .meters()
            .chain(&account.hidden_meters)
            .any(|meter| meter.name == "Weekly")
    {
        "Weekly"
    } else {
        &meter.name
    }
}

fn quota_step(
    view: &UsageView,
    quota: &Quota<'_>,
    name: &str,
    (plan, plan_tone): (String, Tone),
    pace: Pace,
) -> Step {
    let fraction = UsedFraction::new(quota.used);
    let (filled, free) = text::bar(fraction);
    let percent = text::percent(fraction);
    let bar_tone = text::tone_for(quota.meter.fraction(), view.warn_at, view.critical_at);
    let pct_tone = if bar_tone == Tone::Ok {
        Tone::Plain
    } else {
        bar_tone
    };
    Step {
        kind: SpendKind::QuotaWindow,
        remaining: Remaining::Fraction(quota.left),
        spendable_spans: vec![
            Span::plain(format!("{name}  ")),
            Span::new(filled, bar_tone),
            Span::dim(free),
            Span::plain(" "),
            Span::new(format!("{percent:>4}"), pct_tone),
            Span::plain(" used"),
        ],
        plain_label: format!("{name} {percent} used"),
        deadline_at: quota.resets_at,
        deadline_is_clock: true,
        deadline_tone_override: None,
        plan,
        on_hold: false,
        clears_cover: false,
        cover_basis: quota.cover_basis,
        plan_tone,
        reset_credits: Vec::new(),
        reset_scope: None,
        reset_attention: None,
        claim_at_cap: false,
        pace: Some(pace),
        work: None,
        available_at: None,
        free: false,
        refill: false,
        after_refill: None,
        shadow: None,
        expected: mark_of(quota.meter),
    }
}

fn balance_step(view: &UsageView, balance: &Balance<'_>) -> Step {
    let tone = urgent(seconds_left(view, balance.expires_at));
    let mut spendable_spans = match balance.unit {
        Unit::Credits => vec![
            Span::new(text::number(balance.raw_amount), Tone::Strong),
            Span::dim(" credits"),
        ],
        _ => vec![Span::strong(&balance.amount)],
    };
    let mut plain_label = balance.amount.clone();
    if let Some((usd, Currency::USD)) = balance.approx {
        let approx_str = format!(" ≈ {}", text::money(usd, Currency::USD));
        spendable_spans.push(Span::dim(&approx_str));
        plain_label.push_str(&approx_str);
    }
    if !(balance.label.is_empty() || balance.unit == Unit::Credits && balance.label == "Credits") {
        let suffix = format!(" · {}", balance.label);
        spendable_spans.push(Span::dim(&suffix));
        plain_label.push_str(&suffix);
    }
    Step {
        kind: SpendKind::ExpiringBalance,
        remaining: balance.remaining,
        spendable_spans,
        plain_label,
        deadline_at: balance.expires_at,
        deadline_is_clock: false,
        deadline_tone_override: Some(tone),
        plan: format!("Spend before {}", deadline_date(view, balance.expires_at)),
        on_hold: false,
        clears_cover: false,
        cover_basis: CoverBasis::Known,
        plan_tone: tone,
        reset_credits: Vec::new(),
        reset_scope: None,
        reset_attention: None,
        claim_at_cap: false,
        pace: None,
        work: Some(Work {
            secs: DAY,
            due: balance.expires_at,
            span: 0,
            claims: 1,
        }),
        available_at: None,
        free: true,
        refill: false,
        after_refill: None,
        shadow: None,
        expected: None,
    }
}

fn reset_step(
    reset: &ReadyReset<'_>,
    plan: (String, Tone),
    spendable_tone: Tone,
    deadline_tone_override: Option<Tone>,
) -> Step {
    reset_step_with_status(reset, plan, spendable_tone, deadline_tone_override, "ready")
}

fn reset_step_with_status(
    reset: &ReadyReset<'_>,
    (plan, plan_tone): (String, Tone),
    spendable_tone: Tone,
    deadline_tone_override: Option<Tone>,
    status: &str,
) -> Step {
    let count = reset.count();
    let kind = if reset.kind == "reset" {
        "limit"
    } else {
        reset.kind
    };
    let noun = if count == 1 { "reset" } else { "resets" };
    let plain_label = format!("{count} {status} {kind} {noun}");
    let reset_credits = reset.credits.clone();
    Step {
        kind: SpendKind::ResetCredit,
        remaining: Remaining::Count(count),
        spendable_spans: vec![Span::new(&plain_label, spendable_tone)],
        plain_label,
        deadline_at: reset.expires_at,
        deadline_is_clock: false,
        deadline_tone_override,
        plan,
        on_hold: false,
        clears_cover: false,
        cover_basis: CoverBasis::Known,
        plan_tone,
        reset_credits,
        reset_scope: Some(reset.kind.to_owned()),
        reset_attention: None,
        claim_at_cap: false,
        pace: None,
        work: None,
        available_at: None,
        free: false,
        refill: false,
        after_refill: None,
        shadow: None,
        expected: None,
    }
}

pub(crate) fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

pub(super) fn seconds_left(view: &UsageView, at: Timestamp) -> i64 {
    at.0.saturating_sub(view.now.0)
}

pub(super) fn deadline_date(view: &UsageView, at: Timestamp) -> String {
    text::deadline_date(at, view.now, view.utc_offset_secs)
}

fn urgent(remaining: i64) -> Tone {
    if remaining <= DAY {
        Tone::Crit
    } else {
        Tone::Warn
    }
}

fn assign_ranks(candidates: &mut [Candidate]) {
    let mut runnable: Vec<_> = candidates
        .iter_mut()
        .filter(|candidate| !candidate.hold_only && !candidate.row.assumed_cover)
        .collect();
    let mut candidates = runnable.as_mut_slice();
    let mut rank = 1;
    while let Some(leader) = candidates.first() {
        let leader_key = leader.sort_key;
        let end = candidates
            .iter()
            .take_while(|candidate| timing::same_group(leader_key, candidate.sort_key))
            .count();
        let (group, rest) = candidates.split_at_mut(end);
        let parallel_count = group.len();
        for candidate in group {
            let run = if parallel_count > 1 {
                format!("parallel ({parallel_count})")
            } else if candidate.row.start == StartState::Now {
                "now".to_owned()
            } else {
                "next".to_owned()
            };
            candidate.row.rank = rank;
            candidate.row.parallel_count = parallel_count;
            candidate.row.run = run;
        }
        candidates = rest;
        rank += 1;
    }
}

fn route_plan_prefix(route: SpendRoute) -> &'static str {
    match route {
        SpendRoute::RunningClient => "",
        SpendRoute::ApiKey => "[API key] ",
        SpendRoute::Browser => "[Browser] ",
    }
}

fn section_lines(
    view: &UsageView,
    candidates: &[Candidate],
    rank_width: usize,
    ctx: Ctx,
) -> Vec<Line> {
    table_lines(view, candidates, ctx.columns()).unwrap_or_else(|| {
        let mut lines = Vec::new();
        for candidate in candidates {
            lines.extend(narrow_lines(view, candidate, rank_width, ctx.columns()));
        }
        lines
    })
}

pub fn spend_priority_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let candidates = spend_priority_candidates(view);
    if candidates.is_empty() {
        return expected::expected_lines(view, ctx.columns());
    }
    let rank_width = candidates
        .iter()
        .map(|candidate| candidate.row.rank.to_string().len())
        .max()
        .unwrap_or(1);
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Spend first ({})",
        candidates.len()
    ))])];
    let order_note = if candidates
        .iter()
        .any(|candidate| candidate.row.expected.is_some())
    {
        format!("{ORDER_NOTE} {EXPECTED_NOTE}")
    } else {
        ORDER_NOTE.to_owned()
    };
    lines.extend(text::wrap(
        Vec::new(),
        0,
        &[Part::new(order_note, Tone::Dim)],
        ctx.columns(),
    ));
    lines.extend(text::wrap(
        Vec::new(),
        0,
        &[Part::new(PARALLEL_NOTE, Tone::Dim)],
        ctx.columns(),
    ));
    lines.extend(section_lines(view, &candidates, rank_width, *ctx));
    let expected = expected::expected_lines(view, ctx.columns());
    if !expected.is_empty() {
        lines.push(Line::blank());
        lines.extend(expected);
    }
    lines
}

fn branches(candidate: &Candidate) -> usize {
    candidate.steps.len() + usize::from(candidate.row.expected.is_some())
}

struct Deadline {
    relative: String,
    date: String,
    relative_tone: Tone,
    date_tone: Tone,
}

impl Deadline {
    fn new(view: &UsageView, step: &Step) -> Self {
        let seconds = seconds_left(view, step.deadline_at);
        Self {
            relative: text::rel(seconds),
            date: deadline_date(view, step.deadline_at),
            relative_tone: step
                .deadline_tone_override
                .unwrap_or_else(|| text::deadline_tone(seconds)),
            date_tone: step
                .deadline_tone_override
                .unwrap_or_else(|| text::deadline_date_tone(seconds)),
        }
    }
}

pub(super) fn start_text(
    view: &UsageView,
    start: StartState,
    start_by: Timestamp,
    available_at: Timestamp,
) -> (String, Tone) {
    match start {
        StartState::Now => ("now".to_owned(), Tone::Strong),
        StartState::By => (format!("by {}", clock_at(view, start_by)), Tone::Plain),
        StartState::From => (format!("from {}", clock_at(view, available_at)), Tone::Dim),
    }
}

fn tree_connector(index: usize, count: usize) -> Span {
    Span::dim(if index + 1 == count {
        "└─ "
    } else {
        "├─ "
    })
}

fn candidate_start(view: &UsageView, candidate: &Candidate) -> (String, Tone) {
    let row = &candidate.row;
    if candidate.hold_only {
        ("hold".to_owned(), Tone::Warn)
    } else if row.assumed_cover {
        ("estimate".to_owned(), Tone::Warn)
    } else {
        start_text(view, row.start, row.start_by, row.available_at)
    }
}

fn candidate_rank(candidate: &Candidate) -> String {
    if candidate.hold_only || candidate.row.assumed_cover {
        "—".to_owned()
    } else {
        candidate.row.rank.to_string()
    }
}

fn narrow_lines(
    view: &UsageView,
    candidate: &Candidate,
    rank_width: usize,
    columns: usize,
) -> Vec<Line> {
    let row = &candidate.row;
    let first = &candidate.steps[0];
    let rank = Span::strong(format!("  {:>rank_width$}  ", candidate_rank(candidate)));
    let indent_width = rank.width();
    let cells = [
        row.provider.as_str(),
        row.account.as_str(),
        row.spendable.as_str(),
    ];
    let mut widths = cells.map(text::width);
    let mut excess = (rank.width() + widths.iter().sum::<usize>() + text::width(" ·  · "))
        .saturating_sub(columns);
    for (index, minimum) in [(1, 5), (0, 5), (2, 1), (1, 1), (0, 1)] {
        let removed = excess.min(widths[index].saturating_sub(minimum));
        widths[index] -= removed;
        excess -= removed;
    }
    let mut header = vec![
        rank,
        Span::plain(text::truncate(cells[0], widths[0])),
        Span::plain(" · "),
    ];
    header.extend(
        render::truncate_account_spans(
            candidate.account_spans.clone(),
            candidate.is_duplicate,
            widths[1],
        )
        .into_iter()
        .map(|span| Span::plain(span.text)),
    );
    header.push(Span::plain(" · "));
    header.push(Span::plain(text::truncate(cells[2], widths[2])));
    let deadline = Deadline::new(view, first);
    let indent = " ".repeat(indent_width);
    let (start, start_tone) = candidate_start(view, candidate);
    let mut timing = vec![
        Span::plain(indent.clone()),
        Span::new(start, start_tone),
        Span::dim(" · "),
        Span::new(format!("in {}", deadline.relative), deadline.relative_tone),
        Span::dim(" · "),
        Span::new(
            deadline.date.clone(),
            first.deadline_tone_override.unwrap_or(Tone::Dim),
        ),
    ];
    let timing_width: usize = timing.iter().map(Span::width).sum();
    let plan = Span::new(
        format!("{}{}", route_plan_prefix(row.route), row.recommendation),
        row.recommendation_tone,
    );
    let mut lines = vec![Line::of(render::truncate_spans(header, columns))];
    if timing_width + text::width(" · ") + plan.width() <= columns {
        timing.push(Span::plain(" · "));
        timing.push(plan);
        lines.push(Line::of(timing));
    } else {
        lines.push(Line::of(render::truncate_spans(timing, columns)));
        lines.extend(text::wrap(
            vec![Span::plain(indent.clone())],
            indent_width,
            &[Part::new(plan.text, plan.tone)],
            columns,
        ));
    }
    lines.extend(
        candidate
            .steps
            .iter()
            .enumerate()
            .skip(1)
            .flat_map(|(index, step)| {
                let deadline = Deadline::new(view, step);
                let single = vec![
                    Span::plain(&indent),
                    tree_connector(index, branches(candidate)),
                    Span::plain(&step.plain_label),
                    Span::plain(" · "),
                    Span::new(format!("in {}", deadline.relative), deadline.relative_tone),
                    Span::dim(" · "),
                    Span::new(
                        deadline.date.clone(),
                        step.deadline_tone_override.unwrap_or(Tone::Dim),
                    ),
                    Span::plain(" · "),
                    Span::new(&step.plan, step.plan_tone),
                ];
                if single.iter().map(Span::width).sum::<usize>() <= columns {
                    vec![Line::of(single)]
                } else {
                    text::wrap(
                        vec![
                            Span::plain(&indent),
                            tree_connector(index, branches(candidate)),
                        ],
                        indent_width + 3,
                        &[
                            Part::new(&step.plain_label, Tone::Plain),
                            Part::new(
                                format!("in {} · {}", deadline.relative, deadline.date),
                                deadline.relative_tone,
                            ),
                            Part::new(&step.plan, step.plan_tone),
                        ],
                        columns,
                    )
                }
            }),
    );
    if let Some(mark) = &row.expected {
        let count = branches(candidate);
        lines.extend(text::wrap(
            vec![Span::plain(&indent), tree_connector(count - 1, count)],
            indent_width + 3,
            &[Part::new(expected::mark_text(view, mark), Tone::Warn)],
            columns,
        ));
    }
    lines
}

fn identity_cells(
    view: &UsageView,
    candidate: &Candidate,
    account_width: Option<usize>,
) -> [Cell; 4] {
    let row = &candidate.row;
    let account_spans = match account_width {
        Some(width) => render::truncate_account_spans(
            candidate.account_spans.clone(),
            candidate.is_duplicate,
            width,
        ),
        None => candidate.account_spans.clone(),
    };
    let (start, start_tone) = candidate_start(view, candidate);
    [
        Cell::styled(candidate_rank(candidate), Tone::Strong),
        Cell::styled(start, start_tone),
        Cell::plain(&row.provider),
        Cell::from_spans(account_spans),
    ]
}

fn spendable_cell(step: &Step, index: usize, count: usize) -> Cell {
    let mut spendable = step.spendable_spans.clone();
    if index > 0 {
        spendable.insert(0, tree_connector(index, count));
    }
    let cell = Cell::from_spans(spendable);
    if step.kind == SpendKind::QuotaWindow {
        cell.shrink_at(usize::from(index > 0))
    } else {
        cell
    }
}

fn plan_cells(step: &Step, plan_text: String, plan_width: usize) -> Vec<Cell> {
    if text::width(&plan_text) <= plan_width {
        return vec![Cell::styled(plan_text, step.plan_tone)];
    }
    text::wrap(
        Vec::new(),
        0,
        &[Part::new(&plan_text, step.plan_tone)],
        plan_width,
    )
    .into_iter()
    .map(|line| Cell::from_spans(line.0))
    .collect()
}

fn step_rows(
    view: &UsageView,
    candidate: &Candidate,
    index: usize,
    account_width: Option<usize>,
    plan_width: usize,
) -> Vec<RowKind> {
    let step = &candidate.steps[index];
    let [rank, start, provider, account] = if index == 0 {
        identity_cells(view, candidate, account_width)
    } else {
        std::array::from_fn(|_| Cell::plain(""))
    };
    let deadline = Deadline::new(view, step);
    let plan_text = if index == 0 {
        format!("{}{}", route_plan_prefix(candidate.row.route), step.plan)
    } else {
        step.plan.clone()
    };
    let mut plan_lines = plan_cells(step, plan_text, plan_width).into_iter();
    let first_plan = plan_lines.next().unwrap_or_else(|| Cell::plain(""));
    let mut rows = vec![data_row([
        rank,
        start,
        provider,
        account,
        spendable_cell(step, index, branches(candidate)),
        Cell::styled(deadline.relative, deadline.relative_tone),
        Cell::styled(deadline.date, deadline.date_tone),
        first_plan,
    ])];
    rows.extend(plan_lines.map(|continuation| {
        let mut cells = std::array::from_fn(|_| Cell::plain(""));
        cells[PLAN] = continuation;
        data_row(cells)
    }));
    rows
}

fn mark_rows(
    view: &UsageView,
    candidate: &Candidate,
    mark: &ExpectedMark,
    plan_width: usize,
) -> Vec<RowKind> {
    let count = branches(candidate);
    let detail = format!("your hint · {}", expected::provider_text(view, mark));
    let lines = if text::width(&detail) <= plan_width {
        vec![Cell::styled(detail, Tone::Dim)]
    } else {
        text::wrap(Vec::new(), 0, &[Part::new(&detail, Tone::Dim)], plan_width)
            .into_iter()
            .map(|line| Cell::from_spans(line.0))
            .collect()
    };
    lines
        .into_iter()
        .enumerate()
        .map(|(line, plan)| {
            let mut cells: [Cell; 8] = std::array::from_fn(|_| Cell::plain(""));
            if line == 0 {
                cells[SPENDABLE] = Cell::from_spans(vec![
                    tree_connector(count - 1, count),
                    Span::new(format!("expected reset {}", mark.hint), Tone::Warn),
                ]);
            }
            cells[PLAN] = plan;
            data_row(cells)
        })
        .collect()
}

fn priority_table_rows(
    view: &UsageView,
    candidates: &[Candidate],
    account_width: Option<usize>,
    plan_width: usize,
) -> (Vec<RowKind>, usize) {
    let mut rows = Vec::new();
    let mut spendable_min = 26;
    for (position, candidate) in candidates.iter().enumerate() {
        if position > 0 && candidates[position - 1].row.rank != candidate.row.rank {
            rows.push(RowKind::Divider);
        }
        if candidate
            .steps
            .iter()
            .skip(1)
            .any(|step| step.kind == SpendKind::QuotaWindow)
        {
            spendable_min = 29;
        }
        for index in 0..candidate.steps.len() {
            rows.extend(step_rows(view, candidate, index, account_width, plan_width));
        }
        if let Some(mark) = &candidate.row.expected {
            rows.extend(mark_rows(view, candidate, mark, plan_width));
        }
    }
    (rows, spendable_min)
}

fn data_row(cells: [Cell; 8]) -> RowKind {
    RowKind::Data(
        cells
            .into_iter()
            .zip(ALIGNMENTS)
            .map(|(cell, align)| Segment {
                span: 1,
                align,
                cell,
            })
            .collect(),
    )
}

fn table_lines(view: &UsageView, candidates: &[Candidate], columns: usize) -> Option<Vec<Line>> {
    let (rows, spendable_min) = priority_table_rows(view, candidates, None, usize::MAX);
    let account_floor = if candidates.iter().any(|candidate| candidate.is_duplicate) {
        SHORT_ID + 3
    } else {
        HEADERS.map(text::width)[ACCOUNT]
    };
    let mut widths = render::column_widths(HEADERS, &rows);
    let locked = usize::MAX;
    let mut floors = [locked; 8];
    floors[ACCOUNT] = 16.max(account_floor);
    let mut tighter = floors;
    tighter[PROVIDER] = 13;
    tighter[ACCOUNT] = 12.max(account_floor);
    let mut squeezed = tighter;
    squeezed[SPENDABLE] = spendable_min;
    let mut wrapped = squeezed;
    wrapped[PLAN] = PLAN_FLOOR;
    for minimums in [floors, tighter, squeezed, wrapped] {
        render::shrink_columns(&mut widths, columns, minimums);
    }
    if render::table_width(&widths) > columns {
        return None;
    }
    let (rows, _) = priority_table_rows(view, candidates, Some(widths[ACCOUNT]), widths[PLAN]);
    Some(render::table_rich(HEADERS, ALIGNMENTS, &rows, |target| {
        *target = widths;
    }))
}
