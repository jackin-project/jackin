// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::cmp::Ordering;
use std::collections::HashSet;

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::state::LastOutcome;

use super::balances::balance_text;
use super::model::{
    AccountQuota, Currency, Meter, Note, ProviderGroup, Role, Unit, UsageView, UsedFraction,
};
use super::render::{self, Ctx, Line, Span, Tone};
use super::resets::{ready_reset_buckets, reset_kind_name};
use super::text::{self, Part};

pub const SPEND_PRIORITY_MIN_WIDTH: u16 = 100;

const DAY: i64 = 86_400;
const HOUR: i64 = 3_600;
const MAX_USED: f64 = 0.90;
const EPSILON: f64 = 1e-12;
const HEADERS: [&str; 7] = [
    "Priority",
    "Provider",
    "Account",
    "Spendable",
    "In",
    "Date",
    "Plan",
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
    pub deadline_in: String,
    pub deadline_date: String,
    pub deadline_at: Timestamp,
    pub run: String,
    pub recommendation: String,
}

struct Candidate {
    row: SpendPriorityRow,
    urgency_tier: u8,
    burn_pressure: f64,
}

impl Candidate {
    fn compare_wave(&self, other: &Self) -> Ordering {
        self.urgency_tier
            .cmp(&other.urgency_tier)
            .then_with(|| other.burn_pressure.total_cmp(&self.burn_pressure))
            .then_with(|| self.row.deadline_at.cmp(&other.row.deadline_at))
            .then_with(|| self.row.provider.cmp(&other.row.provider))
            .then_with(|| self.row.account.cmp(&other.row.account))
            .then_with(|| self.row.account_id.cmp(&other.row.account_id))
    }
}

struct Recommendation {
    kind: SpendKind,
    deadline_at: Timestamp,
    urgency_tier: u8,
    burn_weight: f64,
    spendable: String,
    action: String,
}

#[derive(Clone, Copy)]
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

struct ExpiringBalance<'a> {
    label: &'a str,
    amount: f64,
    unit: Unit,
    approx: Option<(f64, Currency)>,
    expires_at: Timestamp,
}

pub fn spend_priority_rows(view: &UsageView) -> Vec<SpendPriorityRow> {
    let mut candidates: Vec<_> = view
        .groups
        .iter()
        .flat_map(|group| {
            canonical_accounts(group)
                .filter_map(move |account| account_candidate(view, group, account))
        })
        .collect();
    candidates.sort_by(|left, right| {
        left.row
            .deadline_at
            .cmp(&right.row.deadline_at)
            .then_with(|| left.compare_wave(right))
    });
    assign_ranks(&mut candidates, view.now);
    candidates
        .into_iter()
        .map(|candidate| candidate.row)
        .collect()
}

fn account_candidate(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
) -> Option<Candidate> {
    let reset = ready_reset_buckets(account, view.now)
        .into_iter()
        .min_by_key(|&((kind, expires_at), _)| (expires_at, kind))
        .map(|((kind, expires_at), count)| ReadyReset {
            kind,
            expires_at,
            count,
        });
    let balance = next_balance(account, view.now);
    let plan = match (quota_window(account, view.now), reset, balance) {
        (Some(quota), reset, balance) => quota.recommendation(reset, balance, view),
        (None, Some(reset), _) => reset.recommendation(),
        (None, None, Some(balance)) => balance.recommendation(),
        (None, None, None) => return None,
    };

    let seconds_left = plan.deadline_at.0.saturating_sub(view.now.0);
    let days_left = (seconds_left as f64 / DAY as f64).max(0.25);
    let deadline_in = text::rel(seconds_left);
    let deadline_date = text::clock(plan.deadline_at, view.now, view.utc_offset_secs);
    Some(Candidate {
        row: SpendPriorityRow {
            rank: 0,
            parallel_count: 0,
            account_id: account.id,
            kind: plan.kind,
            provider: group.name.to_owned(),
            account: text::table_account_label(group, account),
            spendable: plan.spendable,
            deadline: format!("{deadline_in} · {deadline_date}"),
            deadline_in,
            deadline_date,
            deadline_at: plan.deadline_at,
            run: String::new(),
            recommendation: plan.action,
        },
        urgency_tier: plan.urgency_tier,
        burn_pressure: plan.burn_weight / days_left,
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

pub(super) fn canonical_accounts(group: &ProviderGroup) -> impl Iterator<Item = &AccountQuota> {
    let mut seen = HashSet::new();
    group
        .accounts
        .iter()
        .enumerate()
        .filter_map(move |(index, account)| {
            (!matches!(account.outcome, LastOutcome::Failed { .. })
                && seen.insert(account.id)
                && canonical_duplicate(group, account, index) == Some(account.id))
            .then_some(account)
        })
}

impl ReadyReset<'_> {
    fn noun(&self) -> &'static str {
        if self.count == 1 { "reset" } else { "resets" }
    }

    fn recommendation(&self) -> Recommendation {
        let kind = reset_kind_name(self.kind);
        let noun = self.noun();
        Recommendation {
            kind: SpendKind::ResetCredit,
            deadline_at: self.expires_at,
            urgency_tier: 2,
            burn_weight: self.count.min(4) as f64,
            spendable: format!("{} ready {kind} {noun}", self.count),
            action: format!("claim {kind} {noun} now"),
        }
    }
}

impl ExpiringBalance<'_> {
    fn usd_valued(&self) -> bool {
        self.unit == Unit::Money(Currency::USD) || matches!(self.approx, Some((_, Currency::USD)))
    }

    fn text(&self) -> String {
        balance_text(self.amount, self.unit, self.approx)
    }

    fn recommendation(&self) -> Recommendation {
        let balance = self.text();
        Recommendation {
            kind: SpendKind::ExpiringBalance,
            deadline_at: self.expires_at,
            urgency_tier: 2,
            burn_weight: 1.0,
            spendable: format!("{} · {balance}", self.label),
            action: format!("spend {balance} before expiry"),
        }
    }
}

fn next_balance(account: &AccountQuota, now: Timestamp) -> Option<ExpiringBalance<'_>> {
    account
        .notes
        .iter()
        .filter_map(|note| {
            let Note::Balance {
                label,
                amount,
                unit,
                approx,
                expires_at: Some(at),
                ..
            } = note
            else {
                return None;
            };
            (amount.is_finite() && *amount > 0.0 && *at > now).then_some(ExpiringBalance {
                label,
                amount: *amount,
                unit: *unit,
                approx: *approx,
                expires_at: *at,
            })
        })
        .min_by_key(|balance| (balance.expires_at, !balance.usd_valued()))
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

fn is_long_window(meter: &Meter) -> bool {
    meter.role != Role::Addon
        && meter
            .window_secs
            .is_none_or(|seconds| i64::from(seconds) > DAY)
        && !matches!(
            meter.key.as_str(),
            "session" | "freeRequests" | "3p-5h" | "gemini-5h" | "spark"
        )
        && !meter.key.ends_with("/interval")
}

fn quota_window(account: &AccountQuota, now: Timestamp) -> Option<Quota<'_>> {
    account
        .meters()
        .filter(|meter| is_long_window(meter))
        .filter_map(|meter| {
            let resets_at = meter.resets_at?;
            let used = meter.fraction().get();
            (!meter.rolled_over
                && resets_at > now
                && used <= MAX_USED + EPSILON
                && !blocked_by_limit(account, meter, resets_at, now))
            .then_some(Quota {
                meter,
                resets_at,
                used,
            })
        })
        .min_by(|left, right| {
            (left.meter.role, left.resets_at)
                .cmp(&(right.meter.role, right.resets_at))
                .then_with(|| right.remaining().total_cmp(&left.remaining()))
                .then_with(|| left.meter.name.cmp(&right.meter.name))
        })
}

impl Quota<'_> {
    fn remaining(self) -> f64 {
        (1.0 - self.used).max(0.0)
    }

    fn recommendation(
        self,
        reset: Option<ReadyReset<'_>>,
        balance: Option<ExpiringBalance<'_>>,
        view: &UsageView,
    ) -> Recommendation {
        let remaining = self.remaining();
        let percent = text::percent(UsedFraction::new(remaining));
        if let Some(reset) = reset
            && reset.expires_at.0 <= self.resets_at.0.saturating_add(4 * DAY)
        {
            return self.with_reset(&reset, &percent, view);
        }
        if let Some(balance) = balance
            && balance.expires_at.0 <= self.resets_at.0.saturating_add(7 * DAY)
        {
            return self.with_balance(&balance, &percent, view);
        }
        let reason = self.pace_reason(view.now);
        Recommendation {
            kind: SpendKind::QuotaWindow,
            deadline_at: self.resets_at,
            urgency_tier: 2,
            burn_weight: remaining,
            spendable: format!("{} · {percent} left", self.meter.name),
            action: format!("burn {percent} {reason}"),
        }
    }

    fn with_reset(self, reset: &ReadyReset<'_>, percent: &str, view: &UsageView) -> Recommendation {
        let remaining = self.remaining();
        let name = &self.meter.name;
        let count = reset.count;
        let noun = reset.noun();
        let (verb, separator) = if remaining <= 0.25 {
            ("finish", "->")
        } else {
            ("burn", "+")
        };
        if reset.expires_at <= self.resets_at {
            Recommendation {
                kind: SpendKind::QuotaWindow,
                deadline_at: reset.expires_at,
                urgency_tier: 0,
                burn_weight: remaining + 1.0,
                spendable: format!("{name} {percent} + {count} {noun}"),
                action: format!("{verb} {percent} {separator} claim reset"),
            }
        } else {
            let date = text::date(reset.expires_at, view.now, view.utc_offset_secs);
            Recommendation {
                kind: SpendKind::QuotaWindow,
                deadline_at: self.resets_at,
                urgency_tier: 1,
                burn_weight: remaining + 0.5,
                spendable: format!("{name} {percent} · +{count} {noun}"),
                action: format!("{verb} {percent}, then {date} reset"),
            }
        }
    }

    fn with_balance(
        self,
        balance: &ExpiringBalance<'_>,
        percent: &str,
        view: &UsageView,
    ) -> Recommendation {
        let amount = balance.text();
        let name = &self.meter.name;
        if balance.expires_at <= self.resets_at {
            Recommendation {
                kind: SpendKind::ExpiringBalance,
                deadline_at: balance.expires_at,
                urgency_tier: 1,
                burn_weight: self.remaining() + 0.75,
                spendable: format!("{} · {amount}", balance.label),
                action: format!("spend {amount} + {name} {percent}"),
            }
        } else {
            let date = text::date(balance.expires_at, view.now, view.utc_offset_secs);
            Recommendation {
                kind: SpendKind::QuotaWindow,
                deadline_at: self.resets_at,
                urgency_tier: 1,
                burn_weight: self.remaining() + 0.35,
                spendable: format!("{name} {percent} + {amount}"),
                action: format!("burn {percent}, then {amount} ({date})"),
            }
        }
    }

    fn pace_reason(self, now: Timestamp) -> &'static str {
        let Some(window) = self.meter.window_secs.filter(|&window| window > 0) else {
            return "before reset";
        };
        let time_left = self.resets_at.0.saturating_sub(now.0);
        let window = f64::from(window);
        let elapsed_share = ((window - time_left as f64) / window).clamp(0.0, 1.0);
        if self.used <= 0.05 {
            "(untouched)"
        } else if self.remaining() > 0.50 && time_left <= 2 * DAY {
            "(use or lose)"
        } else if elapsed_share >= 0.01 && elapsed_share - self.used >= 0.20 {
            "(behind pace)"
        } else {
            "before reset"
        }
    }
}

fn assign_ranks(mut candidates: &mut [Candidate], now: Timestamp) {
    let mut rank = 1;
    while let Some(leader) = candidates.first() {
        let deadline = leader.row.deadline_at.0;
        let time_left = deadline.saturating_sub(now.0);
        let horizon = if time_left < DAY {
            6 * HOUR
        } else if time_left < 7 * DAY {
            DAY
        } else {
            3 * DAY
        };
        let wave_at = deadline.saturating_add(horizon);
        let end = candidates.partition_point(|candidate| candidate.row.deadline_at.0 <= wave_at);
        let (group, rest) = candidates.split_at_mut(end);
        group.sort_by(Candidate::compare_wave);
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
    let rows = spend_priority_rows(view);
    if rows.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Spend first ({})",
        rows.len()
    ))])];
    if ctx.width >= SPEND_PRIORITY_MIN_WIDTH {
        lines.extend(table_lines(&rows, ctx.columns()));
    } else {
        let rank_width = rows.last().map_or(1, |row| row.rank.to_string().len());
        for row in rows {
            let prefix = vec![Span::strong(format!("  {:>rank_width$}  ", row.rank))];
            let parts = [
                Part::new(
                    format!("{} · {} · {}", row.run, row.provider, row.account),
                    Tone::Plain,
                ),
                Part::new(row.spendable, Tone::Plain),
                Part::new(row.deadline, Tone::Plain),
                Part::new(row.recommendation, Tone::Plain),
            ];
            lines.extend(text::wrap(prefix, rank_width + 4, &parts, ctx.columns()));
        }
    }
    lines
}

fn table_lines(rows: &[SpendPriorityRow], columns: usize) -> Vec<Line> {
    let display: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.rank.to_string(),
                format!("{} · {}", row.run, row.recommendation),
            )
        })
        .collect();
    let cells: Vec<_> = rows
        .iter()
        .zip(&display)
        .map(|(row, (rank, plan))| {
            [
                (rank.as_str(), Tone::Strong),
                (row.provider.as_str(), Tone::Plain),
                (row.account.as_str(), Tone::Plain),
                (row.spendable.as_str(), Tone::Plain),
                (row.deadline_in.as_str(), Tone::Plain),
                (row.deadline_date.as_str(), Tone::Plain),
                (plan.as_str(), Tone::Plain),
            ]
        })
        .collect();
    render::table(HEADERS, &cells, |widths| {
        let minimums = HEADERS.map(text::width);
        while render::table_width(widths) > columns {
            let Some((index, _)) = widths
                .iter()
                .enumerate()
                .filter(|&(index, width)| *width > minimums[index])
                .max_by_key(|&(index, width)| match index {
                    1 | 2 => (3, *width - minimums[index]),
                    3 if *width > 12 => (2, *width - 12),
                    6 if *width > 42 => (2, *width - 42),
                    3 | 6 => (1, *width - minimums[index]),
                    _ => (0, *width - minimums[index]),
                })
            else {
                break;
            };
            widths[index] -= 1;
        }
    })
}
