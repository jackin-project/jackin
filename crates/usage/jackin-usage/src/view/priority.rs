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

const DAY: i64 = 86_400;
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

struct Candidate {
    row: SpendPriorityRow,
    account_spans: Vec<Span>,
    remaining: Remaining,
    at_risk_pct_per_hour: f64,
    steps: Vec<Step>,
}

#[derive(Clone, Copy)]
enum StepPace {
    ActiveQuota {
        used: f64,
        window_secs: Option<u32>,
        resets_at: Timestamp,
        collision: Option<Timestamp>,
    },
    CappedBranch1 {
        window_secs: Option<u32>,
        resets_at: Timestamp,
        reset_expires_at: Timestamp,
    },
    CappedBranch2 {
        window_secs: Option<u32>,
        reset_expires_at: Timestamp,
    },
    ExpiringBalance,
    ResetCredit,
}

struct Step {
    kind: SpendKind,
    remaining: Remaining,
    spendable_spans: Vec<Span>,
    plain_label: String,
    deadline_at: Timestamp,
    deadline_is_clock: bool,
    deadline_tone_override: Option<Tone>,
    plan: String,
    plan_tone: Tone,
    pace: StepPace,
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

struct ReadyReset<'a> {
    kind: &'a str,
    expires_at: Timestamp,
    count: u128,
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

fn low_kind_rank(kind: SpendKind) -> u8 {
    match kind {
        SpendKind::QuotaWindow => 0,
        SpendKind::ExpiringBalance => 1,
        SpendKind::ResetCredit => 2,
    }
}

fn spend_priority_candidates(view: &UsageView) -> Vec<Candidate> {
    let mut candidates: Vec<_> = spend_accounts(view)
        .flat_map(|(group, account)| account_candidate(view, group, account))
        .collect();
    candidates.sort_by(|left, right| {
        left.row
            .urgency
            .cmp(&right.row.urgency)
            .then_with(|| match left.row.urgency {
                UrgencyTier::UrgentNow | UrgencyTier::ActiveSoon => right
                    .at_risk_pct_per_hour
                    .total_cmp(&left.at_risk_pct_per_hour)
                    .then_with(|| left.row.deadline_at.cmp(&right.row.deadline_at))
                    .then_with(|| left.row.kind.cmp(&right.row.kind))
                    .then_with(|| right.remaining.compare(&left.remaining)),
                UrgencyTier::Low => left
                    .row
                    .deadline_at
                    .cmp(&right.row.deadline_at)
                    .then_with(|| low_kind_rank(left.row.kind).cmp(&low_kind_rank(right.row.kind)))
                    .then_with(|| right.remaining.compare(&left.remaining)),
                UrgencyTier::OtherClient => left
                    .row
                    .deadline_at
                    .cmp(&right.row.deadline_at)
                    .then_with(|| right.remaining.compare(&left.remaining)),
            })
            .then_with(|| left.row.provider.cmp(&right.row.provider))
            .then_with(|| left.row.account.cmp(&right.row.account))
            .then_with(|| left.row.spendable.cmp(&right.row.spendable))
            .then_with(|| left.row.account_id.cmp(&right.row.account_id))
            .then_with(|| left.row.route.cmp(&right.row.route))
    });
    assign_ranks(&mut candidates, view.now);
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
    let mut running_steps = if quotas.len() > 1 {
        multi_pool_steps(view, account, &quotas, &running_balances, &resets)
    } else {
        match quotas.first() {
            Some(quota) => quota_steps(view, account, quota, &running_balances, &resets),
            None => standalone_steps(view, &running_balances, &resets, SpendRoute::RunningClient),
        }
    };
    let only_quota_pools = quotas.len() > 1 && running_balances.is_empty() && resets.is_empty();
    finalize_steps(&mut running_steps, failed, only_quota_pools);
    if let Some(candidate) = build_candidate(
        view,
        group,
        account,
        SpendRoute::RunningClient,
        running_steps,
    ) {
        candidates.push(candidate);
    }
    for (route, route_balances) in [
        (SpendRoute::ApiKey, api_key_balances),
        (SpendRoute::Browser, browser_balances),
    ] {
        if route_balances.is_empty() {
            continue;
        }
        let mut steps = standalone_steps(view, &route_balances, &[], route);
        finalize_steps(&mut steps, failed, false);
        if let Some(candidate) = build_candidate(view, group, account, route, steps) {
            candidates.push(candidate);
        }
    }
    candidates
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum UnitKind {
    Branch2Claim,
    QuotaBlock,
    Balance,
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

fn claim_pool_resets<'a, 'b>(
    quotas: &'a [Quota<'b>],
    resets: &'a [ReadyReset<'b>],
) -> (
    Vec<usize>,
    Vec<Vec<&'a ReadyReset<'b>>>,
    Vec<&'a ReadyReset<'b>>,
) {
    let mut order: Vec<usize> = (0..quotas.len()).collect();
    order.sort_by(|&left, &right| {
        let left_q = &quotas[left];
        let right_q = &quotas[right];
        let left_capped = left_q.used >= 1.0 - EPSILON;
        let right_capped = right_q.used >= 1.0 - EPSILON;
        right_capped
            .cmp(&left_capped)
            .then_with(|| left_q.resets_at.cmp(&right_q.resets_at))
            .then_with(|| left_q.meter.role.cmp(&right_q.meter.role))
            .then_with(|| left_q.meter.name.cmp(&right_q.meter.name))
    });
    let (wildcard, specific): (Vec<usize>, Vec<usize>) =
        (0..resets.len()).partition(|&idx| is_wildcard_reset(resets[idx].kind));
    let mut claimed = vec![false; resets.len()];
    let mut per_pool = vec![Vec::new(); quotas.len()];
    for reset_idx in specific {
        let reset = &resets[reset_idx];
        if let Some(&pool_idx) = order
            .iter()
            .find(|&&idx| reset_matches_meter(reset.kind, quotas[idx].meter))
        {
            claimed[reset_idx] = true;
            per_pool[pool_idx].push(reset);
        }
    }
    for reset_idx in wildcard {
        let reset = &resets[reset_idx];
        let target = order
            .iter()
            .copied()
            .find(|&idx| {
                per_pool[idx].is_empty() && reset_matches_meter(reset.kind, quotas[idx].meter)
            })
            .or_else(|| {
                order
                    .iter()
                    .copied()
                    .find(|&idx| reset_matches_meter(reset.kind, quotas[idx].meter))
            });
        if let Some(pool_idx) = target {
            claimed[reset_idx] = true;
            per_pool[pool_idx].push(reset);
        }
    }
    for pool_resets in &mut per_pool {
        pool_resets.sort_by_key(|reset| reset.expires_at);
    }
    let unmatched = resets
        .iter()
        .enumerate()
        .filter_map(|(idx, reset)| (!claimed[idx]).then_some(reset))
        .collect();
    (order, per_pool, unmatched)
}

fn multi_pool_steps(
    view: &UsageView,
    account: &AccountQuota,
    quotas: &[Quota<'_>],
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
) -> Vec<Step> {
    let (order, mut per_pool, unmatched) = claim_pool_resets(quotas, resets);
    let mut units = Vec::new();
    for (order_pos, &pool_idx) in order.iter().enumerate() {
        let quota = &quotas[pool_idx];
        let pool_resets = std::mem::take(&mut per_pool[pool_idx]);
        let name = quota_name(account, quota.meter);
        let remaining = seconds_left(view, quota.resets_at);
        if quota.used >= 1.0 - EPSILON {
            if let Some(earliest) = pool_resets
                .iter()
                .copied()
                .min_by_key(|reset| reset.expires_at)
            {
                let (claim, burn, extras) =
                    capped_pool_units(view, quota, name, &pool_resets, earliest, order_pos);
                if let Some(claim_unit) = claim {
                    units.push(claim_unit);
                }
                units.push(burn);
                units.extend(extras);
            }
            continue;
        }
        let (collisions, buffers): (Vec<_>, Vec<_>) = pool_resets
            .into_iter()
            .partition(|reset| reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY));
        if collisions.is_empty() {
            let plan = if buffers.is_empty() {
                quota_recommendation(quota, remaining)
            } else {
                let scope = name.to_ascii_lowercase();
                (
                    format!("Burn {scope} first"),
                    reset_buffer_quota_tone(quota, remaining),
                )
            };
            units.push(StepUnit {
                sort_at: quota.resets_at,
                kind: UnitKind::QuotaBlock,
                order_pos,
                steps: vec![quota_step(
                    view,
                    quota,
                    name,
                    plan,
                    StepPace::ActiveQuota {
                        used: quota.used,
                        window_secs: quota.meter.window_secs,
                        resets_at: quota.resets_at,
                        collision: None,
                    },
                )],
            });
            for reset in buffers {
                units.push(StepUnit {
                    sort_at: reset.expires_at,
                    kind: UnitKind::Reset,
                    order_pos,
                    steps: vec![buffer_reset_step(view, reset)],
                });
            }
        } else {
            let (primary, extras) =
                active_colliding_units(view, quota, name, &collisions, &buffers, order_pos);
            units.push(primary);
            units.extend(extras);
        }
    }
    let tail_pos = order.len();
    for (idx, balance) in balances.iter().enumerate() {
        units.push(StepUnit {
            sort_at: balance.expires_at,
            kind: UnitKind::Balance,
            order_pos: tail_pos + idx,
            steps: vec![balance_step(
                view,
                balance,
                dated_balance_plan(view, balance),
            )],
        });
    }
    for (idx, reset) in unmatched.into_iter().enumerate() {
        units.push(StepUnit {
            sort_at: reset.expires_at,
            kind: UnitKind::Reset,
            order_pos: tail_pos + balances.len() + idx,
            steps: vec![reset_step(
                reset,
                staged_reset_plan(view, reset),
                Tone::Plain,
                None,
                StepPace::ResetCredit,
            )],
        });
    }
    units.sort_by_key(|unit| (unit.sort_at, unit.kind, unit.order_pos));
    units.into_iter().flat_map(|unit| unit.steps).collect()
}

fn finalize_steps(steps: &mut [Step], failed: bool, only_quota_pools: bool) {
    if failed {
        for step in steps.iter_mut() {
            step.plan = format!("{} (stale)", step.plan);
        }
    }
    if steps.len() > 1 && !only_quota_pools {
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
    let (urgency, required_pct_per_hour, pace_ratio, at_risk_pct_per_hour) =
        candidate_metrics(view, first, route);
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
        remaining,
        at_risk_pct_per_hour,
        steps,
    })
}

fn candidate_metrics(
    view: &UsageView,
    first: &Step,
    route: SpendRoute,
) -> (UrgencyTier, Option<f64>, Option<f64>, f64) {
    if route != SpendRoute::RunningClient {
        return (UrgencyTier::OtherClient, None, None, 0.0);
    }
    match first.pace {
        StepPace::ActiveQuota {
            used,
            window_secs,
            resets_at,
            collision,
        } => {
            let left = 1.0 - used;
            let window = window_secs.filter(|&secs| secs > 0).unwrap_or(WEEK_SECS);
            let baseline = 100.0 / (f64::from(window) / 3600.0);
            if let Some(reset_at) = collision {
                let effective = resets_at.min(reset_at);
                let left_secs = seconds_left(view, effective);
                let cap_hours = left_secs.max(1) as f64 / 3600.0;
                let required = (left * 100.0) / cap_hours;
                let pace_ratio = required / baseline;
                let at_risk = ((left + 0.5) * 100.0) / cap_hours;
                let urgency = if left_secs <= 72 * HOUR {
                    UrgencyTier::UrgentNow
                } else {
                    UrgencyTier::ActiveSoon
                };
                (urgency, Some(required), Some(pace_ratio), at_risk)
            } else {
                let time_left = seconds_left(view, resets_at);
                let hours = time_left.max(1) as f64 / 3600.0;
                let required = (left * 100.0) / hours;
                let pace_ratio = required / baseline;
                let urgency = if (time_left <= 36 * HOUR && left >= 0.10 - EPSILON)
                    || (pace_ratio >= 1.35 && time_left <= 4 * DAY)
                    || required >= 1.2
                {
                    UrgencyTier::UrgentNow
                } else if used > 0.80 || time_left > 7 * DAY {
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
        } => {
            let window = window_secs.filter(|&secs| secs > 0).unwrap_or(WEEK_SECS);
            let baseline = 100.0 / (f64::from(window) / 3600.0);
            let burn_hours = reset_expires_at.0.saturating_sub(resets_at.0).max(1) as f64 / 3600.0;
            let required = 100.0 / burn_hours;
            let pace_ratio = required / baseline;
            let urgency = if seconds_left(view, reset_expires_at) <= 7 * DAY {
                UrgencyTier::ActiveSoon
            } else {
                UrgencyTier::Low
            };
            (urgency, Some(required), Some(pace_ratio), required)
        }
        StepPace::CappedBranch2 {
            window_secs,
            reset_expires_at,
        } => {
            let window = window_secs.filter(|&secs| secs > 0).unwrap_or(WEEK_SECS);
            let baseline = 100.0 / (f64::from(window) / 3600.0);
            let left_secs = seconds_left(view, reset_expires_at);
            let cap_hours = left_secs.max(1) as f64 / 3600.0;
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
        StepPace::ResetCredit => {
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
    let mut by_bucket = BTreeMap::new();
    for credit in reset_credits(account) {
        if credit.status == ResetStatus::Ready
            && credit.remaining > 0
            && in_spend_horizon(credit.expires_at, now)
        {
            *by_bucket
                .entry((credit.expires_at, credit.kind.as_str()))
                .or_insert(0) += u128::from(credit.remaining);
        }
    }
    by_bucket
        .into_iter()
        .map(|((expires_at, kind), count)| ReadyReset {
            kind,
            expires_at,
            count,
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

fn blocked_by_limit(
    account: &AccountQuota,
    candidate: &Meter,
    at: Timestamp,
    now: Timestamp,
    resets: &[ReadyReset<'_>],
) -> bool {
    let candidate_capped = candidate.fraction().get() >= 1.0 - EPSILON;
    let earliest_matching = matching_resets(resets, candidate).min_by_key(|reset| reset.expires_at);
    account.meters().chain(&account.hidden_meters).any(|other| {
        let same_scope = other.role == Role::Overall
            || (other.role == Role::Scoped
                && candidate.role == Role::Scoped
                && scoped_group(&other.key) == scoped_group(&candidate.key));
        if std::ptr::eq(other, candidate)
            || other.key == candidate.key
            || !same_scope
            || other.rolled_over
            || !other.live(now)
            || other.fraction().get() < 1.0 - EPSILON
        {
            return false;
        }
        match (candidate_capped, earliest_matching) {
            (true, Some(earliest)) if at < earliest.expires_at => {
                other.resets_at.is_none_or(|block_at| at < block_at)
            }
            (true, Some(earliest)) => {
                !reset_matches_meter(earliest.kind, other)
                    && other.resets_at.is_none_or(|block_at| at <= block_at)
            }
            _ => {
                let reset_clears_other = matching_resets(resets, candidate)
                    .any(|reset| reset.expires_at <= at && reset_matches_meter(reset.kind, other));
                !reset_clears_other && other.resets_at.is_none_or(|block_at| at <= block_at)
            }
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

fn buffer_reset_step(view: &UsageView, reset: &ReadyReset<'_>) -> Step {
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
        StepPace::ResetCredit,
    )
}

fn capped_redeem_reset_step(view: &UsageView, reset: &ReadyReset<'_>) -> Step {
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
        StepPace::ResetCredit,
    )
}

fn active_colliding_units(
    view: &UsageView,
    quota: &Quota<'_>,
    name: &str,
    collisions: &[&ReadyReset<'_>],
    buffers: &[&ReadyReset<'_>],
    order_pos: usize,
) -> (StepUnit, Vec<StepUnit>) {
    let scope = name.to_ascii_lowercase();
    let cutoff = collisions[0].expires_at;
    let effective = cutoff.min(quota.resets_at);
    let plan = (
        format!("Burn {scope} before {}", deadline_date(view, effective)),
        urgent(seconds_left(view, effective)),
    );
    let mut primary_steps = vec![quota_step(
        view,
        quota,
        name,
        plan,
        StepPace::ActiveQuota {
            used: quota.used,
            window_secs: quota.meter.window_secs,
            resets_at: quota.resets_at,
            collision: Some(cutoff),
        },
    )];
    let (first_collisions, later_collisions) =
        collisions.split_at(collisions.partition_point(|reset| reset.expires_at == cutoff));
    primary_steps.extend(
        first_collisions
            .iter()
            .map(|reset| colliding_reset_step(view, reset, StepPace::ResetCredit)),
    );
    let mut extras: Vec<_> = later_collisions
        .iter()
        .map(|reset| StepUnit {
            sort_at: reset.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![colliding_reset_step(view, reset, StepPace::ResetCredit)],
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

fn capped_pool_units(
    view: &UsageView,
    quota: &Quota<'_>,
    name: &str,
    pool_resets: &[&ReadyReset<'_>],
    earliest: &ReadyReset<'_>,
    order_pos: usize,
) -> (Option<StepUnit>, StepUnit, Vec<StepUnit>) {
    let scope = name.to_ascii_lowercase();
    let remaining = seconds_left(view, quota.resets_at);
    let mut extras = Vec::new();
    let (claim, burn) = if quota.resets_at < earliest.expires_at {
        extras.push(StepUnit {
            sort_at: earliest.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![capped_redeem_reset_step(view, earliest)],
        });
        (
            None,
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
                    StepPace::CappedBranch1 {
                        window_secs: quota.meter.window_secs,
                        resets_at: quota.resets_at,
                        reset_expires_at: earliest.expires_at,
                    },
                )],
            },
        )
    } else {
        let pace = StepPace::CappedBranch2 {
            window_secs: quota.meter.window_secs,
            reset_expires_at: earliest.expires_at,
        };
        (
            Some(StepUnit {
                sort_at: earliest.expires_at,
                kind: UnitKind::Branch2Claim,
                order_pos,
                steps: vec![colliding_reset_step(view, earliest, pace)],
            }),
            StepUnit {
                sort_at: quota.resets_at,
                kind: UnitKind::QuotaBlock,
                order_pos,
                steps: vec![quota_step(
                    view,
                    quota,
                    name,
                    (format!("Burn {scope} next"), text::deadline_tone(remaining)),
                    pace,
                )],
            },
        )
    };
    for &reset in pool_resets {
        if std::ptr::eq(reset, earliest) {
            continue;
        }
        let step = if reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY) {
            colliding_reset_step(view, reset, StepPace::ResetCredit)
        } else {
            buffer_reset_step(view, reset)
        };
        extras.push(StepUnit {
            sort_at: reset.expires_at,
            kind: UnitKind::Reset,
            order_pos,
            steps: vec![step],
        });
    }
    extras.sort_by_key(|unit| (unit.sort_at, unit.kind, unit.order_pos));
    (claim, burn, extras)
}

fn quota_steps(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
) -> Vec<Step> {
    if quota.used >= 1.0 - EPSILON
        && let Some(earliest) =
            matching_resets(resets, quota.meter).min_by_key(|reset| reset.expires_at)
    {
        return capped_quota_steps(view, account, quota, balances, resets, earliest);
    }
    let name = quota_name(account, quota.meter);
    let scope = name.to_ascii_lowercase();
    let (collisions, buffers): (Vec<_>, Vec<_>) = matching_resets(resets, quota.meter)
        .partition(|reset| reset.expires_at.0 <= quota.resets_at.0.saturating_add(DAY));
    let (early_unmatched, late_unmatched): (Vec<_>, Vec<_>) = resets
        .iter()
        .filter(|reset| !reset_matches_meter(reset.kind, quota.meter))
        .partition(|reset| {
            reset.expires_at < quota.resets_at
                && collisions
                    .first()
                    .is_none_or(|first| reset.expires_at < first.expires_at)
        });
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
    if collisions.is_empty() {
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
                used: quota.used,
                window_secs: quota.meter.window_secs,
                resets_at: quota.resets_at,
                collision: None,
            },
        ));
        following.extend(
            buffers
                .into_iter()
                .map(|reset| buffer_reset_step(view, reset)),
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

fn capped_quota_steps(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
    earliest: &ReadyReset<'_>,
) -> Vec<Step> {
    let name = quota_name(account, quota.meter);
    let early_cutoff = quota.resets_at.min(earliest.expires_at);
    let balance_split = balances.partition_point(|balance| balance.expires_at < early_cutoff);
    let (early_unmatched, late_unmatched): (Vec<_>, Vec<_>) = resets
        .iter()
        .filter(|reset| !reset_matches_meter(reset.kind, quota.meter))
        .partition(|reset| reset.expires_at < early_cutoff);
    let mut steps = early_quota_steps(view, &balances[..balance_split], early_unmatched);
    let pool_resets: Vec<_> = matching_resets(resets, quota.meter).collect();
    let (claim, burn, extras) = capped_pool_units(view, quota, name, &pool_resets, earliest, 0);
    if let Some(claim_unit) = claim {
        steps.extend(claim_unit.steps);
    }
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
    let kind = if reset.kind == "reset" {
        "limit"
    } else {
        reset.kind
    };
    let noun = if reset.count == 1 { "reset" } else { "resets" };
    let plain_label = format!("{} ready {kind} {noun}", reset.count);
    Step {
        kind: SpendKind::ResetCredit,
        remaining: Remaining::Count(reset.count),
        spendable_spans: vec![Span::new(&plain_label, spendable_tone)],
        plain_label,
        deadline_at: reset.expires_at,
        deadline_is_clock: false,
        deadline_tone_override,
        plan,
        plan_tone,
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

fn seconds_left(view: &UsageView, at: Timestamp) -> i64 {
    at.0.saturating_sub(view.now.0)
}

fn deadline_date(view: &UsageView, at: Timestamp) -> String {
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

fn assign_ranks(mut candidates: &mut [Candidate], now: Timestamp) {
    let mut rank = 1;
    let mut first_running = true;
    let mut first_other = true;
    while let Some(leader) = candidates.first() {
        let leader_urgency = leader.row.urgency;
        let leader_deadline = leader.row.deadline_at.0;
        let is_other = leader.row.route != SpendRoute::RunningClient;
        let proximity = if leader_deadline.saturating_sub(now.0) >= DAY {
            DAY
        } else {
            TWO_HOURS
        }
        .unsigned_abs();
        let end = candidates
            .iter()
            .take_while(|candidate| {
                candidate.row.urgency == leader_urgency
                    && candidate.row.deadline_at.0.abs_diff(leader_deadline) <= proximity
            })
            .count();
        let (group, rest) = candidates.split_at_mut(end);
        let first_in_section = if is_other {
            std::mem::take(&mut first_other)
        } else {
            std::mem::take(&mut first_running)
        };
        let parallel_count = group.len();
        let run = if parallel_count > 1 {
            format!("parallel ({parallel_count})")
        } else if first_in_section {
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
    let (running, other): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|candidate| candidate.row.route == SpendRoute::RunningClient);
    let mut lines = Vec::new();
    if !running.is_empty() {
        lines.push(Line::of(vec![Span::strong(format!(
            "Spend first ({})",
            running.len()
        ))]));
        lines.extend(section_lines(view, &running, rank_width, *ctx));
    }
    if !other.is_empty() {
        if !running.is_empty() {
            lines.push(Line::blank());
        }
        lines.push(Line::of(vec![Span::strong(format!(
            "Other clients ({})",
            other.len()
        ))]));
        lines.extend(section_lines(view, &other, rank_width, *ctx));
    }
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
    let identity = cells
        .into_iter()
        .enumerate()
        .zip(widths)
        .map(|((index, cell), width)| {
            if index == 1
                && let Some((base, suffix)) = cell.rsplit_once(" #")
                && suffix.len() == 8
                && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            {
                let tag = format!(" #{suffix}");
                let tag_w = text::width(&tag);
                if width > tag_w {
                    return format!("{}{tag}", text::truncate(base, width - tag_w));
                }
            }
            text::truncate(cell, width)
        })
        .collect::<Vec<_>>()
        .join(" · ");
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
    let mut lines = vec![Line::of(render::truncate_spans(
        vec![rank, Span::plain(identity)],
        columns,
    ))];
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

fn table_lines(view: &UsageView, candidates: &[Candidate], columns: usize) -> Vec<Line> {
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
                let mut account_cell = Cell::from_spans(candidate.account_spans.clone());
                if candidate.account_spans.len() == 2 {
                    account_cell = account_cell.shrink_at(0);
                }
                [
                    Cell::styled(row.rank.to_string(), Tone::Strong),
                    Cell::plain(&row.provider),
                    account_cell,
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
    let account_floor = if candidates
        .iter()
        .any(|candidate| candidate.account_spans.len() > 1)
    {
        SHORT_ID + 3
    } else {
        HEADERS.map(text::width)[2]
    };
    render::table_rich(HEADERS, ALIGNMENTS, &rows, |widths| {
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
            render::shrink_columns(widths, columns, minimums);
        }
    })
}
