// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::state::LastOutcome;

use super::balances::{expiry_text, short_amount};
use super::model::{
    AccountQuota, Currency, Meter, Note, ProviderGroup, ResetStatus, Role, SHORT_ID, Unit,
    UsageView, UsedFraction,
};
use super::render::{self, Align, Cell, Ctx, Line, RowKind, Segment, Span, Tone};
use super::resets::reset_credits;
use super::text;

pub const SPEND_PRIORITY_MIN_WIDTH: u16 = 100;

const DAY: i64 = 86_400;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpendPriorityRow {
    pub rank: usize,
    pub parallel_count: usize,
    pub account_id: Uuid,
    pub kind: SpendKind,
    pub provider: String,
    pub account: String,
    pub spendable: String,
    pub deadline: String,
    pub deadline_at: Timestamp,
    pub run: String,
    pub recommendation: String,
    pub recommendation_tone: Tone,
    pub steps: Vec<SpendPriorityStep>,
}

struct Candidate {
    row: SpendPriorityRow,
    account_spans: Vec<Span>,
    remaining: Remaining,
    steps: Vec<Step>,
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
}

struct Balance<'a> {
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

fn spend_priority_candidates(view: &UsageView) -> Vec<Candidate> {
    let mut candidates: Vec<_> = spend_accounts(view)
        .filter_map(|(group, account)| account_candidate(view, group, account))
        .collect();
    candidates.sort_by(|left, right| {
        left.row
            .deadline_at
            .cmp(&right.row.deadline_at)
            .then_with(|| left.row.kind.cmp(&right.row.kind))
            .then_with(|| right.remaining.compare(&left.remaining))
            .then_with(|| left.row.provider.cmp(&right.row.provider))
            .then_with(|| left.row.account.cmp(&right.row.account))
            .then_with(|| left.row.spendable.cmp(&right.row.spendable))
            .then_with(|| left.row.account_id.cmp(&right.row.account_id))
    });
    assign_ranks(&mut candidates, view.now);
    candidates
}

fn account_candidate(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
) -> Option<Candidate> {
    let failed = matches!(account.outcome, LastOutcome::Failed { .. });
    let balances = expiring_balances(account, view.now);
    let (resets, quotas) = if failed {
        (Vec::new(), Vec::new())
    } else {
        let resets = ready_resets(account, view.now);
        let quotas = quota_windows(account, view.now, &resets);
        (resets, quotas)
    };
    let mut steps = if quotas.len() > 1 {
        let mut pool_steps: Vec<Step> = quotas
            .iter()
            .map(|quota| {
                let name = quota_name(account, quota.meter);
                let remaining = seconds_left(view, quota.resets_at);
                let rec = quota_recommendation(quota, remaining);
                quota_step(view, quota, name, rec)
            })
            .collect();
        for balance in &balances {
            pool_steps.push(balance_step(
                view,
                balance,
                dated_balance_plan(view, balance),
            ));
        }
        for reset in &resets {
            pool_steps.push(reset_step(
                reset,
                staged_reset_plan(view, reset),
                Tone::Plain,
                None,
            ));
        }
        pool_steps.sort_by_key(|step| (step.deadline_at, step.kind));
        pool_steps
    } else {
        match quotas.first() {
            Some(quota) => quota_steps(view, account, quota, &balances, &resets),
            None => standalone_steps(view, &balances, &resets),
        }
    };
    if failed {
        for step in &mut steps {
            step.plan = format!("{} (stale)", step.plan);
        }
    }
    let only_quota_pools = quotas.len() > 1 && balances.is_empty() && resets.is_empty();
    if steps.len() > 1 && !only_quota_pools {
        for (index, step) in steps.iter_mut().enumerate() {
            step.plan = format!("{}. {}", index + 1, step.plan);
        }
    }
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
            kind: earliest.kind,
            provider: group.name.to_owned(),
            account: account_text,
            spendable: first.plain_label.clone(),
            deadline,
            deadline_at: at,
            run: String::new(),
            recommendation: first.plan.clone(),
            recommendation_tone: first.plan_tone,
            steps: exported_steps,
        },
        account_spans,
        remaining,
        steps,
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
) -> bool {
    account.meters().chain(&account.hidden_meters).any(|other| {
        let same_scope = other.role == Role::Overall
            || (other.role == Role::Scoped
                && candidate.role == Role::Scoped
                && scoped_group(&other.key) == scoped_group(&candidate.key));
        same_scope
            && !other.rolled_over
            && other.live(now)
            && other.fraction().get() >= 1.0 - EPSILON
            && other.resets_at.is_none_or(|block_at| at <= block_at)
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
                        && used < 1.0 - EPSILON
                        && (used <= MAX_USED + EPSILON
                            || matching_resets(resets, meter).next().is_some())
                        && !blocked_by_limit(account, meter, resets_at, now))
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
) -> Vec<Step> {
    let single = balances.len() + resets.len() == 1;
    let mut steps: Vec<_> = balances
        .iter()
        .map(|balance| {
            let plan = if single {
                balance_recommendation(view, balance)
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
            reset_step(reset, plan, Tone::Plain, None)
        }))
        .collect();
    steps.sort_by_key(|step| (step.deadline_at, step.kind));
    steps
}

fn quota_steps(
    view: &UsageView,
    account: &AccountQuota,
    quota: &Quota<'_>,
    balances: &[Balance<'_>],
    resets: &[ReadyReset<'_>],
) -> Vec<Step> {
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
    let first_early_reset = early_unmatched.iter().map(|reset| reset.expires_at).min();
    let mut steps: Vec<_> = balances[..balance_split]
        .iter()
        .enumerate()
        .map(|(index, balance)| {
            let plan = if index == 0 && first_early_reset.is_none_or(|at| balance.expires_at <= at)
            {
                "Spend prepaid first".to_owned()
            } else {
                dated_balance_plan(view, balance)
            };
            balance_step(view, balance, plan)
        })
        .chain(
            early_unmatched
                .into_iter()
                .map(|reset| reset_step(reset, staged_reset_plan(view, reset), Tone::Plain, None)),
        )
        .collect();
    steps.sort_by_key(|step| (step.deadline_at, step.kind));
    let remaining = seconds_left(view, quota.resets_at);
    let recommendation = quota_recommendation(quota, remaining);
    let plan = if let Some(at) = cutoff {
        let effective = at.min(quota.resets_at);
        (
            format!("Burn {scope} before {}", deadline_date(view, effective)),
            urgent(seconds_left(view, effective)),
        )
    } else if !steps.is_empty() {
        (format!("Burn {scope} next"), recommendation.1)
    } else if !balances.is_empty() || !buffers.is_empty() || !late_unmatched.is_empty() {
        let tone = if !balances.is_empty() && (remaining <= DAY || recommendation.1 == Tone::Warn) {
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
    steps.push(quota_step(view, quota, name, plan));
    let (first_collisions, later_collisions) =
        collisions.split_at(collisions.partition_point(|reset| Some(reset.expires_at) == cutoff));
    steps.extend(
        first_collisions
            .iter()
            .map(|reset| colliding_reset_step(view, reset)),
    );
    let mut following: Vec<_> = balances[balance_split..]
        .iter()
        .map(|balance| balance_step(view, balance, dated_balance_plan(view, balance)))
        .chain(
            later_collisions
                .iter()
                .map(|reset| colliding_reset_step(view, reset)),
        )
        .chain(
            late_unmatched
                .into_iter()
                .map(|reset| reset_step(reset, staged_reset_plan(view, reset), Tone::Plain, None)),
        )
        .chain(buffers.into_iter().map(|reset| {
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
    }
}

fn reset_step(
    reset: &ReadyReset<'_>,
    (plan, plan_tone): (String, Tone),
    spendable_tone: Tone,
    deadline_tone_override: Option<Tone>,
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
    }
}

fn colliding_reset_step(view: &UsageView, reset: &ReadyReset<'_>) -> Step {
    let tone = urgent(seconds_left(view, reset.expires_at));
    Step {
        deadline_is_clock: true,
        ..reset_step(
            reset,
            ("Claim & burn before expiry".to_owned(), tone),
            tone,
            Some(tone),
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
    let (text, tone) = if (remaining <= DAY && quota.used <= 0.75)
        || (remaining <= 36 * HOUR && quota.used <= 0.50)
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

fn balance_recommendation(view: &UsageView, balance: &Balance<'_>) -> String {
    let remaining = seconds_left(view, balance.expires_at);
    if remaining <= DAY {
        "Use or lose; drain today".to_owned()
    } else if remaining <= 3 * DAY {
        "Expiring soon; route API".to_owned()
    } else {
        let date = deadline_date(view, balance.expires_at);
        format!("Spend before {date}; route API")
    }
}

fn reset_recommendation(remaining: i64) -> (String, Tone) {
    let (text, tone) = if remaining <= DAY {
        ("Claim reset today or lose it", Tone::Crit)
    } else if remaining <= 3 * DAY {
        ("Redeem before expiry", Tone::Warn)
    } else {
        (
            "Redeem when quota hits cap",
            text::deadline_date_tone(remaining),
        )
    };
    (text.to_owned(), tone)
}

fn assign_ranks(mut candidates: &mut [Candidate], now: Timestamp) {
    let mut rank = 1;
    while let Some(leader) = candidates.first() {
        let leader = leader.row.deadline_at.0;
        let proximity = if leader.saturating_sub(now.0) >= DAY {
            DAY
        } else {
            TWO_HOURS
        };
        let end = candidates.partition_point(|candidate| {
            candidate.row.deadline_at.0 <= leader.saturating_add(proximity)
        });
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

pub fn spend_priority_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let candidates = spend_priority_candidates(view);
    let Some(last) = candidates.last() else {
        return Vec::new();
    };
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Spend first ({})",
        candidates.len()
    ))])];
    if ctx.width >= SPEND_PRIORITY_MIN_WIDTH {
        lines.extend(table_lines(view, &candidates, ctx.columns()));
    } else {
        let rank_width = last.row.rank.to_string().len();
        for candidate in &candidates {
            lines.extend(narrow_lines(view, candidate, rank_width, ctx.columns()));
        }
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
    let plan = Span::new(row.recommendation.as_str(), row.recommendation_tone);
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
            let cells = [
                rank,
                provider,
                account,
                spendable,
                Cell::styled(deadline.relative, deadline.relative_tone),
                Cell::styled(deadline.date, deadline.date_tone),
                Cell::styled(&step.plan, step.plan_tone),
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
