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
    AccountQuota, Currency, Meter, Note, ProviderGroup, ResetStatus, Role, Unit, UsageView,
    UsedFraction,
};
use super::render::{self, Align, Ctx, Line, Span, Tone};
use super::resets::reset_credits;
use super::text;

pub const SPEND_PRIORITY_MIN_WIDTH: u16 = 100;

const DAY: i64 = 86_400;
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
}

struct Candidate {
    row: SpendPriorityRow,
    remaining: Remaining,
}

struct Balance<'a> {
    label: &'a str,
    amount: String,
    expires_at: Timestamp,
    remaining: Remaining,
}

struct Quota<'a> {
    meter: &'a Meter,
    resets_at: Timestamp,
    used: f64,
}

impl Quota<'_> {
    fn left(&self) -> f64 {
        1.0 - self.used
    }

    fn left_percent(&self) -> String {
        text::percent(UsedFraction::new(self.left()))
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

type ResetBuckets<'a> = BTreeMap<(&'a str, Timestamp), u128>;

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
    let mut candidates: Vec<_> = canonical_accounts(view)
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
    let mut rows: Vec<_> = candidates
        .into_iter()
        .map(|candidate| candidate.row)
        .collect();
    assign_ranks(&mut rows, view.now);
    rows
}

fn account_candidate(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
) -> Option<Candidate> {
    let resets = ready_resets(account, view.now);
    let total_resets = resets.values().sum();
    let quota = quota_window(account, view.now, &resets);
    let balances = expiring_balances(account, view.now);
    let balance = balances.first();
    let reset = resets.keys().map(|(_, expires)| *expires).min();
    let (deadline_at, kind, remaining) = [
        balance.map(|balance| {
            (
                balance.expires_at,
                SpendKind::ExpiringBalance,
                balance.remaining,
            )
        }),
        reset.map(|at| (at, SpendKind::ResetCredit, Remaining::Count(total_resets))),
        quota.as_ref().map(|quota| {
            (
                quota.resets_at,
                SpendKind::QuotaWindow,
                Remaining::Fraction(quota.left()),
            )
        }),
    ]
    .into_iter()
    .flatten()
    .min_by_key(|(at, kind, _)| (*at, *kind))?;
    let deadline = if kind == SpendKind::QuotaWindow {
        let distance = text::rel(deadline_at.0.saturating_sub(view.now.0));
        let clock = text::clock(deadline_at, view.now, view.utc_offset_secs);
        format!("in {distance} · {clock}")
    } else {
        expiry_text(Some(deadline_at), view)
    };
    let (recommendation, recommendation_tone) = recommendation(
        view,
        group.provider,
        quota.as_ref(),
        balance,
        &resets,
        deadline_at,
    );
    Some(Candidate {
        row: SpendPriorityRow {
            rank: 0,
            parallel_count: 0,
            account_id: account.id,
            kind,
            provider: group.name.to_owned(),
            account: text::table_account_label(group, account),
            spendable: spendable(account, quota.as_ref(), &balances, &resets, total_resets),
            deadline,
            deadline_at,
            run: String::new(),
            recommendation,
            recommendation_tone,
        },
        remaining,
    })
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
            } if key != "payAsYouGo" && amount.is_finite() && *amount > 0.0 && *at > now => {
                Some(Balance {
                    label: label.strip_suffix(" balance").unwrap_or(label),
                    amount: short_amount(*amount, *unit),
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

fn spendable(
    account: &AccountQuota,
    quota: Option<&Quota<'_>>,
    balances: &[Balance<'_>],
    resets: &ResetBuckets<'_>,
    total_resets: u128,
) -> String {
    let reset_kind = resets
        .first_key_value()
        .map(|((kind, _), _)| *kind)
        .filter(|first| resets.keys().all(|(kind, _)| kind == first));
    let mut pools = Vec::new();
    if let Some(quota) = quota {
        let name = if quota.meter.name == "General weekly"
            && !account
                .meters()
                .chain(&account.hidden_meters)
                .any(|meter| meter.name == "Weekly")
        {
            "Weekly"
        } else {
            quota.meter.name.as_str()
        };
        pools.push(format!("{name} {} left", quota.left_percent()));
    }
    if total_resets > 0 && quota.is_some() {
        pools.push(reset_count(total_resets));
    }
    pools.extend(balances.iter().map(|balance| {
        if quota.is_some() || balance.label.is_empty() {
            balance.amount.clone()
        } else {
            format!("{} · {}", balance.amount, balance.label)
        }
    }));
    if total_resets > 0 && quota.is_none() {
        let summary = match (balances.is_empty(), reset_kind) {
            (true, Some(kind)) => {
                let kind = if kind == "reset" { "limit" } else { kind };
                format!("{total_resets} ready {kind} {}", reset_noun(total_resets))
            }
            (true, None) => format!("{total_resets} ready {}", reset_noun(total_resets)),
            (false, _) => reset_count(total_resets),
        };
        pools.push(summary);
    }
    pools.join(" + ")
}

fn reset_count(count: u128) -> String {
    format!("{count} {}", reset_noun(count))
}

fn reset_noun(count: u128) -> &'static str {
    if count == 1 { "reset" } else { "resets" }
}

pub(super) fn canonical_accounts(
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
            (!matches!(account.outcome, LastOutcome::Failed { .. })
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

fn ready_resets(account: &AccountQuota, now: Timestamp) -> ResetBuckets<'_> {
    let mut by_bucket = BTreeMap::new();
    for credit in reset_credits(account) {
        if credit.status == ResetStatus::Ready && credit.remaining > 0 && credit.expires_at > now {
            *by_bucket
                .entry((credit.kind.as_str(), credit.expires_at))
                .or_insert(0) += u128::from(credit.remaining);
        }
    }
    by_bucket
}

fn matching_resets<'a>(
    resets: &'a ResetBuckets<'_>,
    meter: &'a Meter,
) -> impl Iterator<Item = (Timestamp, u128)> + 'a {
    resets.iter().filter_map(move |(&(kind, at), &remaining)| {
        reset_matches_meter(kind, meter).then_some((at, remaining))
    })
}

fn is_session_key(key: &str) -> bool {
    matches!(
        key,
        "session" | "general/interval" | "3p-5h" | "gemini-5h" | "spark"
    ) || key.ends_with("/interval")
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

fn quota_window<'a>(
    account: &'a AccountQuota,
    now: Timestamp,
    resets: &ResetBuckets<'_>,
) -> Option<Quota<'a>> {
    account
        .meters()
        .filter_map(|meter| {
            let resets_at = meter.resets_at?;
            let used = meter.fraction().get();
            (is_long_window(meter)
                && !meter.rolled_over
                && resets_at > now
                && used < 1.0 - EPSILON
                && (used <= MAX_USED + EPSILON || matching_resets(resets, meter).next().is_some())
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
}

fn recommendation(
    view: &UsageView,
    provider: UsageProvider,
    quota: Option<&Quota<'_>>,
    balance: Option<&Balance<'_>>,
    resets: &ResetBuckets<'_>,
    deadline_at: Timestamp,
) -> (String, Tone) {
    let remaining = |at: Timestamp| at.0.saturating_sub(view.now.0);
    let Some(quota) = quota else {
        return match balance {
            Some(balance) if balance.expires_at == deadline_at => {
                balance_recommendation(view, provider, balance)
            }
            _ => reset_recommendation(remaining(deadline_at)),
        };
    };
    let quota_remaining = remaining(quota.resets_at);
    let collision_boundary = quota.resets_at.0.saturating_add(DAY);
    let soonest_reset = resets.keys().map(|(_, at)| *at).min();
    let reset = matching_resets(resets, quota.meter).map(|(at, _)| at).min();
    if let Some(balance) = balance.filter(|balance| {
        balance.expires_at < quota.resets_at
            && soonest_reset.is_none_or(|at| balance.expires_at <= at)
    }) {
        let balance_remaining = remaining(balance.expires_at);
        let tone = if balance_remaining <= DAY {
            Tone::Crit
        } else if balance_remaining <= 14 * DAY {
            Tone::Warn
        } else {
            Tone::Plain
        };
        return (format!("Use {} first, weekly next", balance.amount), tone);
    }
    let matching_collision =
        quota.used < 0.95 && reset.is_some_and(|at| at.0 <= collision_boundary);
    if let Some(at) = soonest_reset
        && balance.is_none_or(|balance| at < balance.expires_at)
        && at <= quota.resets_at
        && (!matching_collision || reset.is_none_or(|matching| at < matching))
    {
        return reset_recommendation(remaining(at));
    }
    if matching_collision {
        let percent = quota.left_percent();
        let text = match balance {
            Some(balance) => format!("Burn {percent} + reset, then {}", balance.amount),
            None => format!("Burn {percent} + claim reset"),
        };
        return (text, urgent(remaining(deadline_at)));
    }
    if let Some(balance) =
        balance.filter(|balance| balance.expires_at.0 <= quota.resets_at.0.saturating_add(14 * DAY))
    {
        let balance_remaining = remaining(balance.expires_at);
        if quota.resets_at <= balance.expires_at {
            let tone = if quota_remaining <= 3 * DAY || balance_remaining <= 14 * DAY {
                Tone::Warn
            } else {
                Tone::Plain
            };
            return (
                format!("Burn {}, then {}", quota.left_percent(), balance.amount),
                tone,
            );
        }
        let tone = if balance_remaining <= DAY {
            Tone::Crit
        } else if balance_remaining <= 14 * DAY {
            Tone::Warn
        } else {
            Tone::Plain
        };
        return (format!("Use {} first, weekly next", balance.amount), tone);
    }
    if let Some(reset) = reset {
        if reset.0 <= collision_boundary {
            return reset_recommendation(remaining(reset));
        }
        let count = matching_resets(resets, quota.meter)
            .map(|(_, count)| count)
            .sum();
        return reset_buffer_recommendation(quota, quota_remaining, count);
    }
    quota_recommendation(quota, quota_remaining)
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

fn reset_buffer_recommendation(quota: &Quota<'_>, remaining: i64, count: u128) -> (String, Tone) {
    if quota.used < 0.03 && quota.elapsed(remaining) >= 0.15 {
        (
            "Untouched; burn weekly first".to_owned(),
            warn_near_expiry(remaining),
        )
    } else if remaining <= 36 * HOUR && quota.used <= 0.70 {
        ("Use or lose; reset buffer".to_owned(), urgent(remaining))
    } else {
        (format!("Burn weekly; {count} reset buffer"), Tone::Plain)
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

fn balance_recommendation(
    view: &UsageView,
    provider: UsageProvider,
    balance: &Balance<'_>,
) -> (String, Tone) {
    let remaining = balance.expires_at.0.saturating_sub(view.now.0);
    if remaining <= DAY {
        ("Use or lose; drain today".to_owned(), Tone::Crit)
    } else if remaining <= 3 * DAY {
        ("Expiring soon; route API".to_owned(), Tone::Warn)
    } else if remaining <= 14 * DAY {
        let date = text::deadline_date(balance.expires_at, view.now, view.utc_offset_secs);
        (format!("Spend before {date}; route API"), Tone::Warn)
    } else {
        let tag = match provider {
            UsageProvider::OpenAiPlatform => "OpenAI",
            UsageProvider::GoogleCloudBilling => "GCP",
            _ => provider.metric_group(),
        };
        (format!("Long runway; route {tag} spend"), Tone::Dim)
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

fn assign_ranks(mut rows: &mut [SpendPriorityRow], now: Timestamp) {
    let mut rank = 1;
    while let Some(leader) = rows.first() {
        let leader = leader.deadline_at.0;
        let proximity = if leader.saturating_sub(now.0) >= DAY {
            DAY
        } else {
            TWO_HOURS
        };
        let end = rows.partition_point(|row| row.deadline_at.0 <= leader.saturating_add(proximity));
        let (group, rest) = rows.split_at_mut(end);
        let parallel_count = group.len();
        let run = if parallel_count > 1 {
            format!("parallel ({parallel_count})")
        } else if rank == 1 {
            "now".to_owned()
        } else {
            "next".to_owned()
        };
        for row in group {
            row.rank = rank;
            row.parallel_count = parallel_count;
            row.run.clone_from(&run);
        }
        rows = rest;
        rank += 1;
    }
}

pub fn spend_priority_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let rows = spend_priority_rows(view);
    if rows.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Spend first ({})",
        rows.len()
    ))])];
    if ctx.width >= SPEND_PRIORITY_MIN_WIDTH {
        lines.extend(table_lines(view, &rows, ctx.columns()));
    } else {
        let rank_width = rows.last().map_or(1, |row| row.rank.to_string().len());
        for row in &rows {
            lines.extend(narrow_lines(view, row, rank_width, ctx.columns()));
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
    fn new(view: &UsageView, at: Timestamp) -> Self {
        let seconds = at.0.saturating_sub(view.now.0);
        Self {
            relative: text::rel(seconds),
            date: text::deadline_date(at, view.now, view.utc_offset_secs),
            relative_tone: text::deadline_tone(seconds),
            date_tone: text::deadline_date_tone(seconds),
        }
    }
}

fn narrow_lines(
    view: &UsageView,
    row: &SpendPriorityRow,
    rank_width: usize,
    columns: usize,
) -> Vec<Line> {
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
        .zip(widths)
        .map(|(cell, width)| text::truncate(cell, width))
        .collect::<Vec<_>>()
        .join(" · ");
    let deadline = Deadline::new(view, row.deadline_at);
    let indent = " ".repeat(indent_width);
    let timing = vec![
        Span::plain(indent.clone()),
        Span::new(format!("in {}", deadline.relative), deadline.relative_tone),
        Span::dim(format!(" ({})", deadline.date)),
    ];
    let timing_width: usize = timing.iter().map(Span::width).sum();
    let plan = Span::new(row.recommendation.as_str(), row.recommendation_tone);
    let fit = |spans: Vec<Span>| -> Line {
        let mut room = columns;
        Line::of(
            spans
                .into_iter()
                .map(|mut span| {
                    if span.width() > room {
                        span.text = text::truncate(&span.text, room);
                    }
                    room = room.saturating_sub(span.width());
                    span
                })
                .collect(),
        )
    };
    if timing_width + text::width(" · ") + plan.width() <= columns {
        let mut combined = timing;
        combined.push(Span::plain(" · "));
        combined.push(plan);
        return vec![Line::of(vec![rank, Span::plain(identity)]), fit(combined)];
    }
    let mut lines = vec![Line::of(vec![rank, Span::plain(identity)]), fit(timing)];
    let wrapped = text::wrap(
        vec![Span::plain(indent)],
        indent_width,
        &[text::Part::new(
            row.recommendation.as_str(),
            row.recommendation_tone,
        )],
        columns,
    );
    lines.extend(wrapped);
    lines
}

fn table_lines(view: &UsageView, rows: &[SpendPriorityRow], columns: usize) -> Vec<Line> {
    let formatted: Vec<_> = rows
        .iter()
        .map(|row| (row.rank.to_string(), Deadline::new(view, row.deadline_at)))
        .collect();
    let cells: Vec<_> = rows
        .iter()
        .zip(&formatted)
        .map(|(row, (rank, deadline))| {
            [
                (rank.as_str(), Tone::Strong),
                (row.provider.as_str(), Tone::Plain),
                (row.account.as_str(), Tone::Plain),
                (row.spendable.as_str(), Tone::Plain),
                (deadline.relative.as_str(), deadline.relative_tone),
                (deadline.date.as_str(), deadline.date_tone),
                (row.recommendation.as_str(), row.recommendation_tone),
            ]
        })
        .collect();
    render::table_aligned(HEADERS, ALIGNMENTS, &cells, |widths| {
        let locked = usize::MAX;
        for minimums in [
            [locked, 10, 10, locked, locked, locked, locked],
            [locked, locked, locked, locked, locked, locked, 18],
            [locked, locked, locked, 16, locked, locked, locked],
            HEADERS.map(text::width),
        ] {
            render::shrink_columns(widths, columns, minimums);
        }
    })
}
