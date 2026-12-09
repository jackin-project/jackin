// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::Timestamp;

use super::model::{AccountQuota, Meter, Note, ResetCredit, ResetStatus, UsageView, UsedFraction};
use super::priority::{canonical_accounts, is_long_window, reset_matches_meter};
use super::render::{self, Align, Ctx, Line, Span, Tone};
use super::text;

pub const RESETS_MIN_WIDTH: u16 = 120;

const DAY: i64 = 86_400;
const HEADERS: [&str; 7] = [
    "Provider", "Account", "Reset", "Status", "In", "Date", "Note",
];
const ALIGNS: [Align; 7] = [
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Right,
    Align::Left,
    Align::Left,
];

struct ResetRow<'a> {
    provider: &'static str,
    label: String,
    account: &'a AccountQuota,
    kind: &'a str,
    queued: bool,
    expires_at: Timestamp,
    remaining: u128,
}

pub fn resets_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    if ctx.width < RESETS_MIN_WIDTH {
        return Vec::new();
    }
    let mut rows = Vec::new();
    for (group, account) in canonical_accounts(view) {
        let label = text::table_account_label(group, account);
        for ((kind, queued, expires_at), remaining) in reset_buckets(account, view.now) {
            rows.push(ResetRow {
                provider: group.name,
                label: label.clone(),
                account,
                kind,
                queued,
                expires_at,
                remaining,
            });
        }
    }
    if rows.is_empty() {
        return Vec::new();
    }
    rows.sort_by(|left, right| {
        (
            left.expires_at,
            left.queued,
            left.provider,
            &left.label,
            left.kind,
        )
            .cmp(&(
                right.expires_at,
                right.queued,
                right.provider,
                &right.label,
                right.kind,
            ))
    });
    let cells: Vec<_> = rows.iter().map(|row| row.cells(view)).collect();
    let cells: Vec<_> = cells
        .iter()
        .map(|row| row.each_ref().map(|(value, tone)| (value.as_str(), *tone)))
        .collect();
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Limit resets ({})",
        rows.len()
    ))])];
    lines.extend(render::table_aligned(HEADERS, ALIGNS, &cells, |widths| {
        let columns = ctx.columns();
        let locked = usize::MAX;
        render::shrink_columns(
            widths,
            columns,
            [10, 10, locked, locked, locked, locked, locked],
        );
        render::shrink_columns(
            widths,
            columns,
            [locked, locked, locked, locked, locked, locked, 16],
        );
        render::shrink_columns(widths, columns, HEADERS.map(text::width));
    }));
    lines
}

pub(super) fn reset_credits(account: &AccountQuota) -> impl Iterator<Item = &ResetCredit> {
    account
        .notes
        .iter()
        .filter_map(|note| match note {
            Note::Resets(credits) => Some(credits),
            _ => None,
        })
        .flatten()
}

pub(super) fn reset_buckets(
    account: &AccountQuota,
    now: Timestamp,
) -> Vec<((&str, bool, Timestamp), u128)> {
    let mut buckets = BTreeMap::new();
    for credit in reset_credits(account) {
        if credit.remaining == 0 || credit.expires_at <= now {
            continue;
        }
        let queued = match credit.status {
            ResetStatus::Ready => false,
            ResetStatus::Queued => true,
            ResetStatus::Unavailable => continue,
        };
        *buckets
            .entry((credit.kind.as_str(), queued, credit.expires_at))
            .or_default() += u128::from(credit.remaining);
    }
    let mut sorted: Vec<_> = buckets.into_iter().collect();
    sorted.sort_by(|((ak, aq, ae), _), ((bk, bq, be), _)| (ae, aq, ak).cmp(&(be, bq, bk)));
    sorted
}

impl ResetRow<'_> {
    fn cells(&self, view: &UsageView) -> [(String, Tone); 7] {
        let seconds = self.expires_at.0.saturating_sub(view.now.0);
        let (status, status_tone, in_tone, date_tone) = if self.queued {
            ("queued", Tone::Dim, Tone::Dim, Tone::Dim)
        } else {
            (
                "ready",
                Tone::Plain,
                text::deadline_tone(seconds),
                text::deadline_date_tone(seconds),
            )
        };
        [
            (self.provider.to_owned(), Tone::Plain),
            (self.label.clone(), Tone::Plain),
            (kind_label(self.kind), Tone::Plain),
            (format!("{} {status}", self.remaining), status_tone),
            (text::rel(seconds), in_tone),
            (
                text::deadline_date(self.expires_at, view.now, view.utc_offset_secs),
                date_tone,
            ),
            self.note(view, seconds),
        ]
    }

    fn note(&self, view: &UsageView, seconds: i64) -> (String, Tone) {
        if self.queued {
            return ("Queued behind active".to_owned(), Tone::Dim);
        }
        let matched = self
            .account
            .meters()
            .filter_map(|meter| {
                let at = meter.resets_at?;
                (!meter.rolled_over && at > view.now && reset_matches_meter(self.kind, meter))
                    .then_some((meter, at))
            })
            .min_by_key(|(meter, at)| {
                (
                    meter.key != self.kind,
                    meter.role,
                    !is_long_window(meter),
                    *at,
                )
            });
        let claim_at_cap = || ("Ready; claim at cap".to_owned(), Tone::Plain);
        let Some((meter, at)) = matched else {
            return claim_at_cap();
        };
        let used = meter.fraction();
        let left = 1.0 - used.get();
        let scope = quota_scope(meter);
        if used.get() < 0.95 && self.expires_at.0 <= at.0.saturating_add(DAY) {
            let percent = text::percent(UsedFraction::new(left));
            let cutoff = self.expires_at.min(at);
            let date = text::deadline_date(cutoff, view.now, view.utc_offset_secs);
            let tone = if cutoff.0.saturating_sub(view.now.0) <= DAY {
                Tone::Crit
            } else {
                Tone::Warn
            };
            let note = if self.expires_at < at {
                format!("Burn {percent} {scope} & claim by {date}")
            } else {
                format!("Burn {percent} {scope} before {date}")
            };
            (note, tone)
        } else if used.get() < 0.50 {
            let percent = text::percent(used);
            if seconds > 30 * DAY {
                (format!("Reserve; {percent} used"), Tone::Dim)
            } else {
                (format!("Hold; {scope} {percent} used"), Tone::Dim)
            }
        } else {
            claim_at_cap()
        }
    }
}

pub(super) fn kind_label(kind: &str) -> String {
    if kind == "reset" {
        return "Limit".to_owned();
    }
    let mut chars = kind.chars();
    chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(chars)
        .collect()
}

fn quota_scope(meter: &Meter) -> &str {
    match meter.name.as_str() {
        "General weekly" | "Weekly" => "weekly",
        "General 5h" | "Session" => "session",
        "Monthly" => "monthly",
        "Fable weekly" => "Fable",
        name => name,
    }
}
