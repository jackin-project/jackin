// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::accounts::UsageProvider;
use crate::state::LastOutcome;

use super::balances::{expiry_text, short_amount};
use super::model::{
    AccountQuota, Currency, Fact, Meter, Note, ProviderGroup, ResetStatus, Role, SHORT_ID, Unit,
    UsageView, UsedFraction,
};
use super::render::{self, Align, Cell, Ctx, Line, RowKind, Segment, Span, Tone};
use super::resets::reset_credits;
use super::text;

pub const SPEND_PRIORITY_MIN_WIDTH: u16 = 100;

pub(super) const DAY: i64 = 86_400;
const WEEK_SECS: u32 = 7 * 86_400;
const SPEND_HORIZON: i64 = 14 * DAY;
const BALANCE_HORIZON: i64 = 30 * DAY;
const HOUR: i64 = 3_600;
const TWO_HOURS: i64 = 7_200;
const MAX_USED: f64 = 0.90;
const EPSILON: f64 = 1e-12;
const HEADERS: [&str; 7] = [
    "#",
    "Provider",
    "Account",
    "Spendable",
    "In",
    "Date",
    "Plan",
];
const ALIGNMENTS: [Align; 7] = [
    Align::Right,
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
pub enum UrgencyTier {
    UrgentNow,
    ActiveSoon,
    Low,
    OtherClient,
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
    pub urgency: UrgencyTier,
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
    pub pace_ratio: Option<f64>,
    pub steps: Vec<SpendPriorityStep>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Availability {
    ActionableNow,
    CoolingDown,
    WaitingForReset,
}

pub(super) struct Candidate {
    pub(super) row: SpendPriorityRow,
    account_spans: Vec<Span>,
    is_duplicate: bool,
    availability: Availability,
    unlocks_at: Option<Timestamp>,
    remaining: Remaining,
    pub(super) failed: bool,
    pub(super) steps: Vec<Step>,
}

#[derive(Clone)]
pub(super) enum StepPace {
    ActiveQuota {
        name: String,
        used: f64,
        window_secs: Option<u32>,
        resets_at: Timestamp,
        collision: Option<Timestamp>,
        unlocks_at: Option<Timestamp>,
    },
    CappedBranch1 {
        name: String,
        window_secs: Option<u32>,
        resets_at: Timestamp,
        reset_expires_at: Timestamp,
    },
    CappedBranch2 {
        name: String,
        window_secs: Option<u32>,
        burn_start: Timestamp,
        reset_expires_at: Timestamp,
        resets_at: Timestamp,
    },
    ExpiringBalance,
    ResetCredit,
    BufferReset {
        starts_at: Option<Timestamp>,
    },
}

pub(super) struct Step {
    pub(super) kind: SpendKind,
    remaining: Remaining,
    spendable_spans: Vec<Span>,
    pub(super) plain_label: String,
    pub(super) deadline_at: Timestamp,
    deadline_is_clock: bool,
    deadline_tone_override: Option<Tone>,
    plan: String,
    plan_tone: Tone,
    pub(super) reset_credits: Vec<(usize, u128)>,
    pub(super) pace: StepPace,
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
}

#[derive(Clone)]
struct ReadyReset<'a> {
    kind: &'a str,
    expires_at: Timestamp,
    credits: Vec<(usize, u128)>,
}

impl ReadyReset<'_> {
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
    fn left(&self) -> f64 {
        1.0 - self.used
    }

    fn elapsed(&self, remaining: i64) -> f64 {
        self.meter
            .window_secs
            .filter(|&secs| secs > 0)
            .map_or(0.0, |secs| {
                (1.0 - remaining as f64 / f64::from(secs)).max(0.0)
            })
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
        left.availability
            .cmp(&right.availability)
            .then_with(|| left.row.deadline_at.cmp(&right.row.deadline_at))
            .then_with(|| {
                if left.availability == Availability::CoolingDown {
                    left.unlocks_at.cmp(&right.unlocks_at)
                } else {
                    Ordering::Equal
                }
            })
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

fn account_candidate(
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
    let (resets, quotas) = if failed {
        (Vec::new(), Vec::new())
    } else {
        let resets = ready_resets(account, view.now);
        let quotas = quota_windows(account, view.now, &resets);
        (resets, quotas)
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
            let mut steps = pool_steps(
                view,
                account,
                &quotas[pool_idx],
                pool_resets,
                &resets,
                pool_balances,
                pool_unmatched,
            );
            finalize_steps(&mut steps, failed);
            if let Some(candidate) = build_candidate(
                view,
                group,
                account,
                SpendRoute::RunningClient,
                steps,
                failed,
            ) {
                candidates.push(candidate);
            }
        }
        if extras_target.is_none() && (!running_balances.is_empty() || !unmatched.is_empty()) {
            let mut steps = standalone_steps(
                view,
                &running_balances,
                &unmatched,
                SpendRoute::RunningClient,
            );
            finalize_steps(&mut steps, failed);
            if let Some(candidate) = build_candidate(
                view,
                group,
                account,
                SpendRoute::RunningClient,
                steps,
                failed,
            ) {
                candidates.push(candidate);
            }
        }
    } else {
        let mut running_steps = match quotas.first() {
            Some(quota) => quota_steps(view, account, quota, &running_balances, &resets),
            None => standalone_steps(view, &running_balances, &resets, SpendRoute::RunningClient),
        };
        finalize_steps(&mut running_steps, failed);
        if let Some(candidate) = build_candidate(
            view,
            group,
            account,
            SpendRoute::RunningClient,
            running_steps,
            failed,
        ) {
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
        let mut steps = standalone_steps(view, &route_balances, &[], route);
        finalize_steps(&mut steps, failed);
        if let Some(candidate) = build_candidate(view, group, account, route, steps, failed) {
            candidates.push(candidate);
        }
    }
    candidates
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
    matches!(kind, "reset" | "limit" | "full" | "fable")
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
            .find(|entry| entry.expires_at == rest.expires_at && entry.kind == rest.kind)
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

fn short_window_blocker(
    account: &AccountQuota,
    quota: &Quota<'_>,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
) -> Option<Timestamp> {
    if quota.used >= 1.0 - EPSILON {
        return None;
    }
    let blockers: Vec<_> = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|&other| {
            is_same_scope_exhausted_blocker(quota.meter, other, now)
                && other
                    .resets_at
                    .is_some_and(|b| b > now && b < quota.resets_at)
        })
        .collect();
    if blockers.is_empty() {
        return None;
    }
    let cleared = resets.iter().any(|reset| {
        blockers
            .iter()
            .all(|other| reset_matches_meter(reset.kind, other))
    });
    if cleared {
        return None;
    }
    blockers.iter().filter_map(|other| other.resets_at).max()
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
    steps: Vec<Step>,
    failed: bool,
) -> Option<Candidate> {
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
    let earliest = steps
        .iter()
        .min_by_key(|step| (step.deadline_at, step.kind))?;
    let has_non_buffer = steps
        .iter()
        .any(|step| !matches!(step.pace, StepPace::BufferReset { .. }));
    let mut best: Option<(UrgencyTier, Option<f64>, Option<f64>, f64)> = None;
    for step in steps
        .iter()
        .filter(|step| !has_non_buffer || !matches!(step.pace, StepPace::BufferReset { .. }))
    {
        let candidate = candidate_metrics(view, step, route);
        let replace = match best {
            None => true,
            Some(current) => match candidate.0.cmp(&current.0) {
                Ordering::Less => true,
                Ordering::Equal => {
                    (candidate.1.is_some() || current.1.is_none())
                        && candidate.3.total_cmp(&current.3) == Ordering::Greater
                }
                Ordering::Greater => false,
            },
        };
        if replace {
            best = Some(candidate);
        }
    }
    let (urgency, required_pct_per_hour, pace_ratio, _) = best?;
    let (availability, unlocks_at) = step_availability(view.now, first);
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
            urgency,
            kind: earliest.kind,
            provider: group.name.to_owned(),
            account: account_text,
            spendable: first.plain_label.clone(),
            deadline,
            deadline_at: at,
            run: String::new(),
            recommendation: first.plan.clone(),
            recommendation_tone: first.plan_tone,
            required_pct_per_hour,
            pace_ratio,
            steps: exported_steps,
        },
        account_spans,
        is_duplicate: account.is_duplicate(),
        availability,
        unlocks_at,
        remaining,
        failed,
        steps,
    })
}

fn step_availability(now: Timestamp, step: &Step) -> (Availability, Option<Timestamp>) {
    match &step.pace {
        StepPace::ActiveQuota {
            unlocks_at: Some(unlocks),
            ..
        } => (Availability::CoolingDown, Some(*unlocks)),
        StepPace::CappedBranch1 { .. } => (Availability::WaitingForReset, None),
        StepPace::CappedBranch2 { burn_start, .. } if *burn_start > now => {
            (Availability::WaitingForReset, None)
        }
        StepPace::ActiveQuota { .. }
        | StepPace::CappedBranch2 { .. }
        | StepPace::ExpiringBalance
        | StepPace::ResetCredit
        | StepPace::BufferReset { .. } => (Availability::ActionableNow, None),
    }
}

pub(super) fn candidate_metrics(
    view: &UsageView,
    first: &Step,
    route: SpendRoute,
) -> (UrgencyTier, Option<f64>, Option<f64>, f64) {
    if route != SpendRoute::RunningClient {
        return (UrgencyTier::OtherClient, None, None, 0.0);
    }
    match &first.pace {
        StepPace::ActiveQuota {
            used,
            window_secs,
            resets_at,
            collision,
            unlocks_at,
            ..
        } => {
            let left = 1.0 - *used;
            let window = window_secs.filter(|&secs| secs > 0).unwrap_or(WEEK_SECS);
            let baseline = 100.0 / (f64::from(window) / 3600.0);
            let burn_start = unlocks_at.map_or(view.now, |ts| Timestamp(ts.0.max(view.now.0)));
            if let Some(reset_at) = *collision {
                let effective = (*resets_at).min(reset_at);
                let left_secs = effective.0.saturating_sub(burn_start.0);
                let cap_hours = left_secs.max(1) as f64 / 3600.0;
                let required = (left * 100.0) / cap_hours;
                let pace_ratio = required / baseline;
                let at_risk = ((left + 0.5) * 100.0) / cap_hours;
                let urgency = if seconds_left(view, effective) <= 72 * HOUR {
                    UrgencyTier::UrgentNow
                } else {
                    UrgencyTier::ActiveSoon
                };
                (urgency, Some(required), Some(pace_ratio), at_risk)
            } else {
                let time_left = resets_at.0.saturating_sub(burn_start.0);
                let hours = time_left.max(1) as f64 / 3600.0;
                let required = (left * 100.0) / hours;
                let pace_ratio = required / baseline;
                let total_left = seconds_left(view, *resets_at);
                let urgency = if (total_left <= 36 * HOUR && left >= 0.10 - EPSILON)
                    || (pace_ratio >= 1.35 && total_left <= 4 * DAY)
                    || required >= 1.2
                {
                    UrgencyTier::UrgentNow
                } else if *used > 0.80 || total_left > 7 * DAY {
                    UrgencyTier::Low
                } else {
                    UrgencyTier::ActiveSoon
                };
                (urgency, Some(required), Some(pace_ratio), required)
            }
        }
        StepPace::CappedBranch1 {
            window_secs,
            resets_at,
            reset_expires_at,
            ..
        } => {
            let window = window_secs.filter(|&secs| secs > 0).unwrap_or(WEEK_SECS);
            let baseline = 100.0 / (f64::from(window) / 3600.0);
            let burn_hours = reset_expires_at.0.saturating_sub(resets_at.0).max(1) as f64 / 3600.0;
            let required = 100.0 / burn_hours;
            let pace_ratio = required / baseline;
            let urgency = if seconds_left(view, *reset_expires_at) <= 7 * DAY {
                UrgencyTier::ActiveSoon
            } else {
                UrgencyTier::Low
            };
            (urgency, Some(required), Some(pace_ratio), required)
        }
        StepPace::CappedBranch2 {
            window_secs,
            burn_start,
            reset_expires_at,
            ..
        } => {
            let window = window_secs.filter(|&secs| secs > 0).unwrap_or(WEEK_SECS);
            let baseline = 100.0 / (f64::from(window) / 3600.0);
            let left_secs = seconds_left(view, *reset_expires_at);
            let burn_secs = reset_expires_at.0.saturating_sub(burn_start.0).max(1);
            let cap_hours = burn_secs as f64 / 3600.0;
            let required = 100.0 / cap_hours;
            let pace_ratio = required / baseline;
            let urgency = if left_secs <= 72 * HOUR {
                UrgencyTier::UrgentNow
            } else {
                UrgencyTier::ActiveSoon
            };
            (urgency, Some(required), Some(pace_ratio), required)
        }
        StepPace::ExpiringBalance => {
            let left_secs = seconds_left(view, first.deadline_at);
            let hours = left_secs.max(1) as f64 / 3600.0;
            let urgency = if left_secs <= DAY {
                UrgencyTier::UrgentNow
            } else if left_secs <= 7 * DAY {
                UrgencyTier::ActiveSoon
            } else {
                UrgencyTier::Low
            };
            (urgency, None, None, 100.0 / hours)
        }
        StepPace::ResetCredit | StepPace::BufferReset { .. } => {
            let left_secs = seconds_left(view, first.deadline_at);
            let hours = left_secs.max(1) as f64 / 3600.0;
            let urgency = if left_secs <= DAY {
                UrgencyTier::UrgentNow
            } else if left_secs <= 3 * DAY {
                UrgencyTier::ActiveSoon
            } else {
                UrgencyTier::Low
            };
            (urgency, None, None, 100.0 / hours)
        }
    }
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

fn spend_accounts(view: &UsageView) -> impl Iterator<Item = (&ProviderGroup, &AccountQuota)> {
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

fn ready_resets(account: &AccountQuota, now: Timestamp) -> Vec<ReadyReset<'_>> {
    let mut by_bucket: BTreeMap<(Timestamp, &str), BTreeMap<usize, u128>> = BTreeMap::new();
    for credit in reset_credits(account) {
        if credit.status == ResetStatus::Ready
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
            "fable" => overall_weekly || scoped,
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

fn uncapped_blockers<'a>(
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
                && other.resets_at.is_none_or(|block_at| at <= block_at)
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
                .resets_at
                .filter(|&block_at| block_at > now && block_at < earliest.expires_at)
        })
        .max()
}

fn blocked_by_limit(
    account: &AccountQuota,
    candidate: &Meter,
    at: Timestamp,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
) -> bool {
    let candidate_capped = candidate.fraction().get() >= 1.0 - EPSILON;
    if !candidate_capped {
        let blockers = uncapped_blockers(account, candidate, at, now);
        if blockers.is_empty() {
            return false;
        }
        return !matching_resets(resets, candidate).any(|reset| {
            reset.expires_at <= at
                && blockers
                    .iter()
                    .all(|other| reset_matches_meter(reset.kind, other))
        });
    }
    let earliest_matching = matching_resets(resets, candidate).min_by_key(|reset| reset.expires_at);
    account.meters().chain(&account.hidden_meters).any(|other| {
        if !is_same_scope_exhausted_blocker(candidate, other, now) {
            return false;
        }
        match earliest_matching {
            Some(earliest) if at < earliest.expires_at => {
                other.resets_at.is_none_or(|block_at| at < block_at)
            }
            Some(earliest) => {
                !reset_matches_meter(earliest.kind, other)
                    && other
                        .resets_at
                        .is_none_or(|block_at| earliest.expires_at <= block_at)
            }
            None => other.resets_at.is_none_or(|block_at| at <= block_at),
        }
    })
}

fn quota_windows<'a>(
    account: &'a AccountQuota,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
) -> Vec<Quota<'a>> {
    account
        .meter_trees
        .iter()
        .filter_map(|tree| {
            tree.meters()
                .filter_map(|meter| {
                    let resets_at = meter.resets_at?;
                    let used = meter.fraction().get();
                    (is_long_window(meter)
                        && !meter.rolled_over
                        && in_spend_horizon(resets_at, now)
                        && (used <= MAX_USED + EPSILON
                            || matching_resets(resets, meter).next().is_some())
                        && !blocked_by_limit(account, meter, resets_at, now, resets))
                    .then_some(Quota {
                        meter,
                        resets_at,
                        used,
                    })
                })
                .min_by(|left, right| {
                    (left.resets_at, left.meter.role)
                        .cmp(&(right.resets_at, right.meter.role))
                        .then_with(|| right.left().total_cmp(&left.left()))
                        .then_with(|| left.meter.name.cmp(&right.meter.name))
                })
        })
        .collect()
}

fn standalone_steps(
    view: &UsageView,
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
    route: SpendRoute,
) -> Vec<Step> {
    let single = balances.len() + resets.len() == 1;
    let mut steps: Vec<_> = balances
        .iter()
        .map(|balance| {
            let plan = if single {
                balance_recommendation(view, balance, route)
            } else {
                dated_balance_plan(view, balance)
            };
            balance_step(view, balance, plan)
        })
        .chain(resets.iter().map(|reset| {
            let plan = if single {
                reset_recommendation(seconds_left(view, reset.expires_at))
            } else {
                staged_reset_plan(view, reset)
            };
            reset_step(reset, plan, Tone::Plain, None, StepPace::ResetCredit)
        }))
        .collect();
    steps.sort_by_key(|step| (step.deadline_at, step.kind));
    steps
}

fn early_quota_steps(
    view: &UsageView,
    balances: &[Balance<'_>],
    early_unmatched: Vec<&ReadyReset<'_>>,
) -> Vec<Step> {
    let first_early_reset = early_unmatched.iter().map(|reset| reset.expires_at).min();
    let mut steps: Vec<_> = balances
        .iter()
        .enumerate()
        .map(|(index, balance)| {
            let plan = if index == 0 && first_early_reset.is_none_or(|at| balance.expires_at <= at)
            {
                "Spend booster first".to_owned()
            } else {
                dated_balance_plan(view, balance)
            };
            balance_step(view, balance, plan)
        })
        .chain(early_unmatched.into_iter().map(|reset| {
            reset_step(
                reset,
                staged_reset_plan(view, reset),
                Tone::Plain,
                None,
                StepPace::ResetCredit,
            )
        }))
        .collect();
    steps.sort_by_key(|step| (step.deadline_at, step.kind));
    steps
}

fn buffer_reset_step(
    view: &UsageView,
    reset: &ReadyReset<'_>,
    starts_at: Option<Timestamp>,
) -> Step {
    let tone = if seconds_left(view, reset.expires_at) <= 3 * DAY {
        Tone::Warn
    } else {
        Tone::Dim
    };
    reset_step(
        reset,
        ("Reset buffer; claim at cap".to_owned(), tone),
        tone,
        None,
        StepPace::BufferReset { starts_at },
    )
}

fn capped_redeem_reset_step(view: &UsageView, reset: &ReadyReset<'_>, pace: StepPace) -> Step {
    let remaining = seconds_left(view, reset.expires_at);
    let plan = format!(
        "Redeem at cap before {}, then burn",
        deadline_date(view, reset.expires_at)
    );
    reset_step(
        reset,
        (plan, text::deadline_tone(remaining)),
        Tone::Plain,
        None,
        pace,
    )
}

fn active_colliding_units(
    view: &UsageView,
    quota: &Quota<'_>,
    name: &str,
    collisions: &[ReadyReset<'_>],
    buffers: &[ReadyReset<'_>],
    order_pos: usize,
) -> (StepUnit, Vec<StepUnit>) {
    let scope = name.to_ascii_lowercase();
    let cutoff = collisions[0].expires_at;
    let effective = cutoff.min(quota.resets_at);
    let plan = (
        format!("Burn {scope} before {}", deadline_date(view, effective)),
        urgent(seconds_left(view, effective)),
    );
    let pace = StepPace::ActiveQuota {
        name: scope.clone(),
        used: quota.used,
        window_secs: quota.meter.window_secs,
        resets_at: quota.resets_at,
        collision: Some(cutoff),
        unlocks_at: None,
    };
    let mut primary_steps = vec![quota_step(view, quota, name, plan, pace.clone())];
    let (first_collisions, later_collisions) =
        collisions.split_at(collisions.partition_point(|reset| reset.expires_at == cutoff));
    primary_steps.extend(
        first_collisions
            .iter()
            .map(|reset| colliding_reset_step(view, reset, pace.clone())),
    );
    let mut extras: Vec<_> = later_collisions
        .iter()
        .map(|reset| StepUnit {
            sort_at: reset.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![colliding_reset_step(view, reset, pace.clone())],
        })
        .chain(buffers.iter().map(|reset| StepUnit {
            sort_at: reset.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![buffer_reset_step(view, reset, None)],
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
    let clear_reset = &pool_resets[clear_idx];
    let remaining = seconds_left(view, quota.resets_at);
    let pace = StepPace::ActiveQuota {
        name: scope.clone(),
        used: quota.used,
        window_secs: quota.meter.window_secs,
        resets_at: quota.resets_at,
        collision: Some(clear_reset.expires_at),
        unlocks_at: None,
    };
    let claim = vec![StepUnit {
        sort_at: clear_reset.expires_at,
        kind: UnitKind::Branch2Claim,
        order_pos,
        steps: vec![colliding_reset_step(view, clear_reset, pace.clone())],
    }];
    let burn_tone = quota_recommendation(quota, remaining).1;
    let burn = StepUnit {
        sort_at: quota.resets_at,
        kind: UnitKind::QuotaBlock,
        order_pos,
        steps: vec![quota_step(
            view,
            quota,
            name,
            (format!("Burn {scope} next"), burn_tone),
            pace.clone(),
        )],
    };
    let mut extras: Vec<_> = pool_resets
        .iter()
        .enumerate()
        .filter(|&(idx, _)| idx != clear_idx)
        .map(|(_, reset)| {
            let step = if reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY) {
                colliding_reset_step(view, reset, pace.clone())
            } else {
                buffer_reset_step(view, reset, None)
            };
            StepUnit {
                sort_at: reset.expires_at.max(clear_reset.expires_at),
                kind: UnitKind::Reset,
                order_pos,
                steps: vec![step],
            }
        })
        .collect();
    extras.sort_by_key(|unit| (unit.sort_at, unit.kind, unit.order_pos));
    (claim, burn, extras)
}

fn capped_pool_units(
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
    let remaining = seconds_left(view, quota.resets_at);
    let mut extras = Vec::new();
    let (leading, burn, pace) = if quota.resets_at < earliest.expires_at {
        let pace = StepPace::CappedBranch1 {
            name: scope,
            window_secs: quota.meter.window_secs,
            resets_at: quota.resets_at,
            reset_expires_at: earliest.expires_at,
        };
        extras.push(StepUnit {
            sort_at: earliest.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![capped_redeem_reset_step(view, earliest, pace.clone())],
        });
        (
            Vec::new(),
            StepUnit {
                sort_at: quota.resets_at,
                kind: UnitKind::QuotaBlock,
                order_pos,
                steps: vec![quota_step(
                    view,
                    quota,
                    name,
                    (
                        "Wait for reset, then burn".to_owned(),
                        warn_near_expiry(remaining),
                    ),
                    pace.clone(),
                )],
            },
            pace,
        )
    } else {
        let wait_until = max_blocker_reset_before(account, quota.meter, earliest, view.now);
        let burn_start = wait_until.map_or(view.now, |ts| Timestamp(ts.0.max(view.now.0)));
        let pace = StepPace::CappedBranch2 {
            name: scope.clone(),
            window_secs: quota.meter.window_secs,
            burn_start,
            reset_expires_at: earliest.expires_at,
            resets_at: quota.resets_at,
        };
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
                            "Wait for reset, then claim & burn".to_owned(),
                            warn_near_expiry(seconds_left(view, block_at)),
                        ),
                        pace.clone(),
                    )
                }],
            });
        }
        leading.push(StepUnit {
            sort_at: earliest.expires_at,
            kind: UnitKind::Branch2Claim,
            order_pos,
            steps: vec![colliding_reset_step(view, earliest, pace.clone())],
        });
        (
            leading,
            StepUnit {
                sort_at: quota.resets_at,
                kind: UnitKind::QuotaBlock,
                order_pos,
                steps: vec![quota_step(
                    view,
                    quota,
                    name,
                    (format!("Burn {scope} next"), text::deadline_tone(remaining)),
                    pace.clone(),
                )],
            },
            pace,
        )
    };
    let buffer_starts_at = match &pace {
        StepPace::CappedBranch1 { resets_at, .. } => Some(*resets_at),
        StepPace::CappedBranch2 { burn_start, .. } => Some(*burn_start),
        _ => None,
    };
    for (idx, reset) in pool_resets.iter().enumerate() {
        if idx == earliest_idx {
            continue;
        }
        let step = if reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY) {
            colliding_reset_step(view, reset, pace.clone())
        } else {
            buffer_reset_step(view, reset, buffer_starts_at)
        };
        extras.push(StepUnit {
            sort_at: reset.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![step],
        });
    }
    extras.sort_by_key(|unit| (unit.sort_at, unit.kind, unit.order_pos));
    (leading, burn, extras)
}

fn paired_pool_steps(
    view: &UsageView,
    balances: &[Balance<'_>],
    unmatched_resets: &[&ReadyReset<'_>],
    (leading, burn, extras): (Vec<StepUnit>, StepUnit, Vec<StepUnit>),
) -> Vec<Step> {
    let early_cutoff = leading
        .first()
        .map_or(burn.sort_at, |unit| unit.sort_at.min(burn.sort_at));
    let balance_split = balances.partition_point(|balance| balance.expires_at < early_cutoff);
    let (early_unmatched, late_unmatched): (Vec<_>, Vec<_>) = unmatched_resets
        .iter()
        .copied()
        .partition(|reset| reset.expires_at < early_cutoff);
    let mut steps = early_quota_steps(view, &balances[..balance_split], early_unmatched);
    steps.extend(leading.into_iter().flat_map(|unit| unit.steps));
    steps.extend(burn.steps);
    let mut following: Vec<_> = extras
        .into_iter()
        .flat_map(|unit| unit.steps)
        .chain(
            balances[balance_split..]
                .iter()
                .map(|balance| balance_step(view, balance, dated_balance_plan(view, balance))),
        )
        .chain(late_unmatched.into_iter().map(|reset| {
            reset_step(
                reset,
                staged_reset_plan(view, reset),
                Tone::Plain,
                None,
                StepPace::ResetCredit,
            )
        }))
        .collect();
    following.sort_by_key(|step| (step.deadline_at, step.kind));
    steps.extend(following);
    steps
}

fn quota_steps(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
) -> Vec<Step> {
    let pool_resets: Vec<_> = matching_resets(resets, quota.meter).cloned().collect();
    let unmatched_resets: Vec<_> = resets
        .iter()
        .filter(|reset| !reset_matches_meter(reset.kind, quota.meter))
        .collect();
    pool_steps(
        view,
        account,
        quota,
        pool_resets,
        resets,
        balances,
        &unmatched_resets,
    )
}

fn pool_steps(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    pool_resets: Vec<ReadyReset<'_>>,
    all_resets: &[ReadyReset<'_>],
    balances: &[Balance<'_>],
    unmatched_resets: &[&ReadyReset<'_>],
) -> Vec<Step> {
    let name = quota_name(account, quota.meter);
    if quota.used >= 1.0 - EPSILON {
        if let Some((earliest_idx, _)) = pool_resets
            .iter()
            .enumerate()
            .min_by_key(|(_, reset)| reset.expires_at)
        {
            let units =
                capped_pool_units(view, account, quota, name, &pool_resets, earliest_idx, 0);
            return paired_pool_steps(view, balances, unmatched_resets, units);
        }
        let owned_resets: Vec<_> = unmatched_resets.iter().copied().cloned().collect();
        return standalone_steps(view, balances, &owned_resets, SpendRoute::RunningClient);
    }
    if let Some((clear_idx, _)) = blocker_clearing_reset(account, quota, view.now, &pool_resets) {
        let units = blocker_cleared_units(view, quota, name, &pool_resets, clear_idx, 0);
        return paired_pool_steps(view, balances, unmatched_resets, units);
    }
    let scope = name.to_ascii_lowercase();
    let unlocks_at = short_window_blocker(account, quota, view.now, all_resets);
    let (pre_unlock_resets, post_unlock_resets): (Vec<_>, Vec<_>) = pool_resets
        .into_iter()
        .partition(|reset| unlocks_at.is_some_and(|unlocks| reset.expires_at <= unlocks));
    let (collisions, buffers): (Vec<_>, Vec<_>) = post_unlock_resets
        .into_iter()
        .partition(|reset| reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY));
    let (mut early_unmatched, late_unmatched): (Vec<_>, Vec<_>) =
        unmatched_resets.iter().copied().partition(|reset| {
            reset.expires_at < quota.resets_at
                && collisions
                    .first()
                    .is_none_or(|first| reset.expires_at < first.expires_at)
        });
    early_unmatched.extend(pre_unlock_resets.iter());
    early_unmatched.sort_by_key(|reset| reset.expires_at);
    let cutoff = collisions.first().map(|reset| reset.expires_at);
    let balance_split = balances.partition_point(|balance| {
        balance.expires_at < quota.resets_at && cutoff.is_none_or(|at| balance.expires_at <= at)
    });
    let mut steps = early_quota_steps(view, &balances[..balance_split], early_unmatched);
    let mut following: Vec<_> = balances[balance_split..]
        .iter()
        .map(|balance| balance_step(view, balance, dated_balance_plan(view, balance)))
        .chain(late_unmatched.into_iter().map(|reset| {
            reset_step(
                reset,
                staged_reset_plan(view, reset),
                Tone::Plain,
                None,
                StepPace::ResetCredit,
            )
        }))
        .collect();
    if let Some(unlocks) = unlocks_at {
        let rel = text::rel(unlocks.0.saturating_sub(view.now.0));
        let clock = text::clock(unlocks, view.now, view.utc_offset_secs);
        let tone = if quota.resets_at.0.saturating_sub(unlocks.0) <= DAY {
            Tone::Warn
        } else {
            Tone::Dim
        };
        let pace = StepPace::ActiveQuota {
            name: scope.clone(),
            used: quota.used,
            window_secs: quota.meter.window_secs,
            resets_at: quota.resets_at,
            collision: collisions.first().map(|reset| reset.expires_at),
            unlocks_at: Some(unlocks),
        };
        steps.push(quota_step(
            view,
            quota,
            name,
            (
                format!("Session capped; unlocks in {rel} ({clock}), then burn {scope}"),
                tone,
            ),
            pace.clone(),
        ));
        following.extend(
            collisions
                .iter()
                .map(|reset| colliding_reset_step(view, reset, pace.clone())),
        );
        following.extend(
            buffers
                .iter()
                .map(|reset| buffer_reset_step(view, reset, Some(unlocks))),
        );
    } else if collisions.is_empty() {
        let remaining = seconds_left(view, quota.resets_at);
        let recommendation = quota_recommendation(quota, remaining);
        let plan = if !steps.is_empty() {
            (format!("Burn {scope} next"), recommendation.1)
        } else if !balances.is_empty() || !buffers.is_empty() || !following.is_empty() {
            let tone =
                if !balances.is_empty() && (remaining <= DAY || recommendation.1 == Tone::Warn) {
                    urgent(remaining)
                } else if buffers.is_empty() {
                    Tone::Plain
                } else {
                    reset_buffer_quota_tone(quota, remaining)
                };
            (format!("Burn {scope} first"), tone)
        } else {
            recommendation
        };
        steps.push(quota_step(
            view,
            quota,
            name,
            plan,
            StepPace::ActiveQuota {
                name: scope,
                used: quota.used,
                window_secs: quota.meter.window_secs,
                resets_at: quota.resets_at,
                collision: None,
                unlocks_at: None,
            },
        ));
        following.extend(
            buffers
                .iter()
                .map(|reset| buffer_reset_step(view, reset, None)),
        );
    } else {
        let (primary, extras) = active_colliding_units(view, quota, name, &collisions, &buffers, 0);
        steps.extend(primary.steps);
        following.extend(extras.into_iter().flat_map(|unit| unit.steps));
    }
    following.sort_by_key(|step| (step.deadline_at, step.kind));
    steps.extend(following);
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
    pace: StepPace,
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
        remaining: Remaining::Fraction(quota.left()),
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
        plan_tone,
        reset_credits: Vec::new(),
        pace,
    }
}

fn balance_step(view: &UsageView, balance: &Balance<'_>, plan: String) -> Step {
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
        plan,
        plan_tone: tone,
        reset_credits: Vec::new(),
        pace: StepPace::ExpiringBalance,
    }
}

fn reset_step(
    reset: &ReadyReset<'_>,
    (plan, plan_tone): (String, Tone),
    spendable_tone: Tone,
    deadline_tone_override: Option<Tone>,
    pace: StepPace,
) -> Step {
    let count = reset.count();
    let kind = if reset.kind == "reset" {
        "limit"
    } else {
        reset.kind
    };
    let noun = if count == 1 { "reset" } else { "resets" };
    let plain_label = format!("{count} ready {kind} {noun}");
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
        plan_tone,
        reset_credits,
        pace,
    }
}

fn colliding_reset_step(view: &UsageView, reset: &ReadyReset<'_>, pace: StepPace) -> Step {
    let tone = urgent(seconds_left(view, reset.expires_at));
    Step {
        deadline_is_clock: true,
        ..reset_step(
            reset,
            ("Claim & burn before expiry".to_owned(), tone),
            tone,
            Some(tone),
            pace,
        )
    }
}

fn dated_balance_plan(view: &UsageView, balance: &Balance<'_>) -> String {
    format!(
        "Spend {} before {}",
        balance.amount,
        deadline_date(view, balance.expires_at)
    )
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

fn staged_reset_plan(view: &UsageView, reset: &ReadyReset<'_>) -> (String, Tone) {
    let remaining = seconds_left(view, reset.expires_at);
    let plan = if remaining <= DAY {
        "Claim & burn before expiry"
    } else {
        "Redeem before expiry"
    };
    (plan.to_owned(), text::deadline_tone(remaining))
}

fn urgent(remaining: i64) -> Tone {
    if remaining <= DAY {
        Tone::Crit
    } else {
        Tone::Warn
    }
}

fn warn_near_expiry(remaining: i64) -> Tone {
    if remaining <= 3 * DAY {
        Tone::Warn
    } else {
        Tone::Plain
    }
}

fn reset_buffer_quota_tone(quota: &Quota<'_>, remaining: i64) -> Tone {
    if remaining <= 36 * HOUR && quota.used <= 0.70 {
        urgent(remaining)
    } else if quota.used < 0.03 && quota.elapsed(remaining) >= 0.15 {
        warn_near_expiry(remaining)
    } else {
        Tone::Plain
    }
}

fn quota_recommendation(quota: &Quota<'_>, remaining: i64) -> (String, Tone) {
    let elapsed = quota.elapsed(remaining);
    let (text, tone) = if (remaining <= DAY && quota.left() >= 0.10 - EPSILON)
        || (remaining <= 36 * HOUR
            && quota.used <= 0.85 + EPSILON
            && quota.left() >= 0.10 - EPSILON)
    {
        ("Use or lose; prioritize now", urgent(remaining))
    } else if quota.used < 0.03 && (elapsed >= 0.15 || remaining <= 5 * DAY) {
        ("Untouched; route work here", warn_near_expiry(remaining))
    } else if elapsed >= 0.35 && quota.used <= elapsed - 0.25 {
        ("Behind pace; shift work here", warn_near_expiry(remaining))
    } else if quota.used > 0.80 {
        ("Low slack; save for bursts", Tone::Dim)
    } else {
        ("On pace; keep steady", text::deadline_date_tone(remaining))
    };
    (text.to_owned(), tone)
}

fn balance_recommendation(view: &UsageView, balance: &Balance<'_>, route: SpendRoute) -> String {
    let remaining = seconds_left(view, balance.expires_at);
    if remaining <= DAY {
        "Use or lose; drain today".to_owned()
    } else if remaining <= 3 * DAY {
        match route {
            SpendRoute::RunningClient => "Expiring soon; burn now".to_owned(),
            SpendRoute::ApiKey => "Expiring soon; route API".to_owned(),
            SpendRoute::Browser => "Expiring soon; route browser".to_owned(),
        }
    } else {
        let date = deadline_date(view, balance.expires_at);
        match route {
            SpendRoute::RunningClient => format!("Spend before {date}"),
            SpendRoute::ApiKey => format!("Spend before {date}; route API"),
            SpendRoute::Browser => format!("Spend before {date}; route browser"),
        }
    }
}

fn reset_recommendation(remaining: i64) -> (String, Tone) {
    let (text, tone) = if remaining <= DAY {
        ("Claim reset today or lose it", Tone::Crit)
    } else if remaining <= 3 * DAY {
        ("Redeem before expiry", Tone::Warn)
    } else {
        (
            "Reset buffer; claim at cap",
            text::deadline_date_tone(remaining),
        )
    };
    (text.to_owned(), tone)
}

fn assign_ranks(mut candidates: &mut [Candidate]) {
    let mut rank = 1;
    let proximity = TWO_HOURS.unsigned_abs();
    while let Some(leader) = candidates.first() {
        let leader_availability = leader.availability;
        let leader_deadline = leader.row.deadline_at.0;
        let end = candidates
            .iter()
            .take_while(|candidate| {
                candidate.availability == leader_availability
                    && candidate.row.deadline_at.0.abs_diff(leader_deadline) <= proximity
            })
            .count();
        let (group, rest) = candidates.split_at_mut(end);
        let parallel_count = group.len();
        let run = if parallel_count > 1 {
            format!("parallel ({parallel_count})")
        } else if rank == 1 {
            "now".to_owned()
        } else {
            "next".to_owned()
        };
        for candidate in group {
            candidate.row.rank = rank;
            candidate.row.parallel_count = parallel_count;
            candidate.row.run.clone_from(&run);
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
    if ctx.width >= SPEND_PRIORITY_MIN_WIDTH {
        table_lines(view, candidates, ctx.columns())
    } else {
        let mut lines = Vec::new();
        for candidate in candidates {
            lines.extend(narrow_lines(view, candidate, rank_width, ctx.columns()));
        }
        lines
    }
}

pub fn spend_priority_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let candidates = spend_priority_candidates(view);
    let Some(last) = candidates.last() else {
        return Vec::new();
    };
    let rank_width = last.row.rank.to_string().len();
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Spend first ({})",
        candidates.len()
    ))])];
    lines.extend(section_lines(view, &candidates, rank_width, *ctx));
    lines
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

fn tree_connector(index: usize, count: usize) -> Span {
    Span::dim(if index + 1 == count {
        "└─ "
    } else {
        "├─ "
    })
}

fn narrow_lines(
    view: &UsageView,
    candidate: &Candidate,
    rank_width: usize,
    columns: usize,
) -> Vec<Line> {
    let row = &candidate.row;
    let first = &candidate.steps[0];
    let rank = Span::strong(format!("  {:>rank_width$}  ", row.rank));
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
    let mut timing = vec![
        Span::plain(indent.clone()),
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
            &[text::Part::new(plan.text, plan.tone)],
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
                    tree_connector(index, candidate.steps.len()),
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
                            tree_connector(index, candidate.steps.len()),
                        ],
                        indent_width + 3,
                        &[
                            text::Part::new(&step.plain_label, Tone::Plain),
                            text::Part::new(
                                format!("in {} · {}", deadline.relative, deadline.date),
                                deadline.relative_tone,
                            ),
                            text::Part::new(&step.plan, step.plan_tone),
                        ],
                        columns,
                    )
                }
            }),
    );
    lines
}

fn priority_table_rows(
    view: &UsageView,
    candidates: &[Candidate],
    account_width: Option<usize>,
) -> (Vec<RowKind>, usize) {
    let mut rows = Vec::new();
    let mut previous_rank = None;
    let mut spendable_min = 26;
    for candidate in candidates {
        let row = &candidate.row;
        if previous_rank.is_some_and(|rank| rank != row.rank) {
            rows.push(RowKind::Divider);
        }
        previous_rank = Some(row.rank);
        for (index, step) in candidate.steps.iter().enumerate() {
            let identity = if index == 0 {
                let account_spans = match account_width {
                    Some(width) => render::truncate_account_spans(
                        candidate.account_spans.clone(),
                        candidate.is_duplicate,
                        width,
                    ),
                    None => candidate.account_spans.clone(),
                };
                [
                    Cell::styled(row.rank.to_string(), Tone::Strong),
                    Cell::plain(&row.provider),
                    Cell::from_spans(account_spans),
                ]
            } else {
                [Cell::plain(""), Cell::plain(""), Cell::plain("")]
            };
            let mut spendable = step.spendable_spans.clone();
            if index > 0 {
                spendable.insert(0, tree_connector(index, candidate.steps.len()));
            }
            let mut spendable = Cell::from_spans(spendable);
            if step.kind == SpendKind::QuotaWindow {
                spendable = spendable.shrink_at(usize::from(index > 0));
                if index > 0 {
                    spendable_min = 29;
                }
            }
            let [rank, provider, account] = identity;
            let deadline = Deadline::new(view, step);
            let plan_text = if index == 0 {
                format!("{}{}", route_plan_prefix(row.route), step.plan)
            } else {
                step.plan.clone()
            };
            let cells = [
                rank,
                provider,
                account,
                spendable,
                Cell::styled(deadline.relative, deadline.relative_tone),
                Cell::styled(deadline.date, deadline.date_tone),
                Cell::styled(plan_text, step.plan_tone),
            ];
            rows.push(RowKind::Data(
                cells
                    .into_iter()
                    .zip(ALIGNMENTS)
                    .map(|(cell, align)| Segment {
                        span: 1,
                        align,
                        cell,
                    })
                    .collect(),
            ));
        }
    }
    (rows, spendable_min)
}

fn table_lines(view: &UsageView, candidates: &[Candidate], columns: usize) -> Vec<Line> {
    let (mut rows, spendable_min) = priority_table_rows(view, candidates, None);
    let account_floor = if candidates.iter().any(|candidate| candidate.is_duplicate) {
        SHORT_ID + 3
    } else {
        HEADERS.map(text::width)[2]
    };
    let mut widths = render::column_widths(HEADERS, &rows);
    let initial_account_width = widths[2];
    let locked = usize::MAX;
    let headers = HEADERS.map(text::width);
    let acct_min = headers[2].max(account_floor);
    for minimums in [
        [
            locked,
            locked,
            16.max(account_floor),
            locked,
            locked,
            locked,
            locked,
        ],
        [
            locked,
            13,
            12.max(account_floor),
            locked,
            locked,
            locked,
            locked,
        ],
        [locked, locked, locked, locked, locked, locked, 22],
        [
            locked,
            locked,
            locked,
            spendable_min,
            locked,
            locked,
            locked,
        ],
        [
            locked,
            headers[1],
            acct_min,
            spendable_min,
            locked,
            locked,
            headers[6],
        ],
        [
            headers[0],
            headers[1],
            acct_min,
            spendable_min,
            headers[4],
            headers[5],
            headers[6],
        ],
        [
            headers[0],
            headers[1],
            headers[2],
            spendable_min,
            headers[4],
            headers[5],
            headers[6],
        ],
        headers,
    ] {
        render::shrink_columns(&mut widths, columns, minimums);
    }
    if widths[2] < initial_account_width {
        (rows, _) = priority_table_rows(view, candidates, Some(widths[2]));
    }
    render::table_rich(HEADERS, ALIGNMENTS, &rows, |target| {
        *target = widths;
    })
}
