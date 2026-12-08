// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::state::LastOutcome;

use super::balances::{balance_text, expiry_text};
use super::model::{
    AccountQuota, Currency, Meter, Note, ProviderGroup, ResetStatus, Role, Unit, UsageView,
    UsedFraction,
};
use super::render::{self, Ctx, Line, Span, Tone};
use super::text::{self, Part};

pub const SPEND_PRIORITY_MIN_WIDTH: u16 = 100;

const DAY: i64 = 86_400;
const TWO_HOURS: i64 = 7_200;
const MAX_USED: f64 = 0.90;
const EPSILON: f64 = 1e-12;
const HEADERS: [&str; 6] = [
    "Priority",
    "Provider",
    "Account",
    "Spendable",
    "Deadline",
    "Run",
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
}

struct Candidate {
    row: SpendPriorityRow,
    remaining: Remaining,
}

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
    let mut candidates = Vec::new();
    for group in &view.groups {
        let mut seen = HashSet::new();
        for (index, account) in group.accounts.iter().enumerate() {
            if matches!(account.outcome, LastOutcome::Failed { .. }) || !seen.insert(account.id) {
                continue;
            }
            if let Some(canonical) = canonical_duplicate(group, account, index)
                && canonical != account.id
            {
                continue;
            }
            account_candidates(view, group, account, &mut candidates);
        }
    }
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

fn account_candidates(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
    candidates: &mut Vec<Candidate>,
) {
    let label = text::table_account_label(group, account);
    let mut add = |kind, spendable, deadline_at: Timestamp, remaining| {
        let deadline = if kind == SpendKind::QuotaWindow {
            let distance = text::rel(deadline_at.0.saturating_sub(view.now.0));
            let clock = text::clock(deadline_at, view.now, view.utc_offset_secs);
            format!("in {distance} · {clock}")
        } else {
            expiry_text(Some(deadline_at), view)
        };
        candidates.push(Candidate {
            row: SpendPriorityRow {
                rank: 0,
                parallel_count: 0,
                account_id: account.id,
                kind,
                provider: group.name.to_owned(),
                account: label.clone(),
                spendable,
                deadline,
                deadline_at,
                run: String::new(),
            },
            remaining,
        });
    };

    for note in &account.notes {
        if let Note::Balance {
            label,
            amount,
            unit,
            approx,
            expires_at: Some(at),
            ..
        } = note
            && amount.is_finite()
            && *amount > 0.0
            && *at > view.now
        {
            add(
                SpendKind::ExpiringBalance,
                format!("{label} · {}", balance_text(*amount, *unit, *approx)),
                *at,
                balance_remaining(*amount, *unit, *approx),
            );
        }
    }
    for ((kind, deadline), remaining) in ready_resets(account, view.now) {
        let kind = if kind == "reset" { "limit" } else { kind };
        let noun = if remaining == 1 { "reset" } else { "resets" };
        add(
            SpendKind::ResetCredit,
            format!("{remaining} ready {kind} {noun}"),
            deadline,
            Remaining::Count(remaining),
        );
    }
    if let Some((meter, at, remaining)) = quota_window(account, view.now) {
        let percent = text::percent(UsedFraction::new(remaining));
        add(
            SpendKind::QuotaWindow,
            format!("{} · {percent} left", meter.name),
            at,
            Remaining::Fraction(remaining),
        );
    }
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

fn ready_resets(account: &AccountQuota, now: Timestamp) -> BTreeMap<(&str, Timestamp), u128> {
    let credits = account
        .notes
        .iter()
        .filter_map(|note| match note {
            Note::Resets(credits) => Some(credits),
            _ => None,
        })
        .flatten();
    let mut by_bucket = BTreeMap::new();
    for credit in credits {
        if credit.status == ResetStatus::Ready && credit.remaining > 0 && credit.expires_at > now {
            *by_bucket
                .entry((credit.kind.as_str(), credit.expires_at))
                .or_insert(0) += u128::from(credit.remaining);
        }
    }
    by_bucket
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
    if candidate.role == Role::Addon {
        return false;
    }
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

fn quota_window(account: &AccountQuota, now: Timestamp) -> Option<(&Meter, Timestamp, f64)> {
    account
        .meters()
        .filter_map(|meter| {
            let at = meter.resets_at?;
            let used = meter.fraction().get();
            (!meter.rolled_over
                && at > now
                && used <= MAX_USED + EPSILON
                && !blocked_by_limit(account, meter, at, now))
            .then_some((meter, at, (1.0 - used).max(0.0)))
        })
        .min_by(
            |(left, left_at, left_remaining), (right, right_at, right_remaining)| {
                (left_at, left.role)
                    .cmp(&(right_at, right.role))
                    .then_with(|| right_remaining.total_cmp(left_remaining))
                    .then_with(|| left.name.cmp(&right.name))
            },
        )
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
        let accounts: HashSet<_> = group.iter().map(|row| row.account_id).collect();
        let parallel_count = accounts.len();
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
        lines.extend(table_lines(&rows, ctx.columns()));
    } else {
        let rank_width = rows.last().map_or(1, |row| row.rank.to_string().len());
        for row in rows {
            let prefix = vec![Span::strong(format!("  {:>rank_width$}  ", row.rank))];
            let parts = [
                Part::new(row.run, Tone::Plain),
                Part::new(format!("{} · {}", row.provider, row.account), Tone::Plain),
                Part::new(row.spendable, Tone::Plain),
                Part::new(row.deadline, Tone::Plain),
            ];
            lines.extend(text::wrap(prefix, rank_width + 4, &parts, ctx.columns()));
        }
    }
    lines
}

fn table_lines(rows: &[SpendPriorityRow], columns: usize) -> Vec<Line> {
    let ranks: Vec<_> = rows.iter().map(|row| row.rank.to_string()).collect();
    let cells: Vec<_> = rows
        .iter()
        .zip(&ranks)
        .map(|(row, rank)| {
            [
                (rank.as_str(), Tone::Strong),
                (row.provider.as_str(), Tone::Plain),
                (row.account.as_str(), Tone::Plain),
                (row.spendable.as_str(), Tone::Plain),
                (row.deadline.as_str(), Tone::Plain),
                (row.run.as_str(), Tone::Plain),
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
                .max_by_key(|&(index, width)| {
                    let preference = match index {
                        1 | 2 => 2,
                        3 => 1,
                        _ => 0,
                    };
                    (preference, *width - minimums[index])
                })
            else {
                break;
            };
            widths[index] -= 1;
        }
    })
}
