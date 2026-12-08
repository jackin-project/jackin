// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::Timestamp;
use uuid::Uuid;

use super::model::{AccountQuota, Note, ResetStatus, UsageView};
use super::priority::canonical_accounts;
use super::render::{self, Ctx, Line, Span, Tone};
use super::text;

pub const RESETS_MIN_WIDTH: u16 = 100;

const HEADERS: [&str; 6] = ["Provider", "Account", "Kind", "Ready", "In", "Date"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetRow {
    pub account_id: Uuid,
    pub provider: String,
    pub account: String,
    pub kind: String,
    pub remaining: u128,
    pub expires_at: Timestamp,
    pub expires_in: String,
    pub expires_date: String,
}

pub(super) fn ready_reset_buckets(
    account: &AccountQuota,
    now: Timestamp,
) -> BTreeMap<(&str, Timestamp), u128> {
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

pub(super) fn reset_kind_name(kind: &str) -> &str {
    if kind == "reset" { "limit" } else { kind }
}

pub fn reset_rows(view: &UsageView) -> Vec<ResetRow> {
    let mut rows = Vec::new();
    for group in &view.groups {
        for account in canonical_accounts(group) {
            let buckets = ready_reset_buckets(account, view.now);
            for ((kind, expires_at), remaining) in buckets {
                rows.push(ResetRow {
                    account_id: account.id,
                    provider: group.name.to_owned(),
                    account: text::table_account_label(group, account),
                    kind: kind.to_owned(),
                    remaining,
                    expires_at,
                    expires_in: text::rel(expires_at.0.saturating_sub(view.now.0)),
                    expires_date: text::clock(expires_at, view.now, view.utc_offset_secs),
                });
            }
        }
    }
    rows.sort_by(|left, right| {
        (
            left.expires_at,
            &left.provider,
            &left.account,
            &left.kind,
            left.account_id,
        )
            .cmp(&(
                right.expires_at,
                &right.provider,
                &right.account,
                &right.kind,
                right.account_id,
            ))
    });
    for row in &mut rows {
        if row.kind == "reset" {
            row.kind = reset_kind_name(&row.kind).to_owned();
        }
    }
    rows
}

pub fn resets_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    if ctx.width < RESETS_MIN_WIDTH {
        return Vec::new();
    }
    let rows = reset_rows(view);
    if rows.is_empty() {
        return Vec::new();
    }
    let counts: Vec<_> = rows.iter().map(|row| row.remaining.to_string()).collect();
    let cells: Vec<_> = rows
        .iter()
        .zip(&counts)
        .map(|(row, count)| {
            [
                (row.provider.as_str(), Tone::Plain),
                (row.account.as_str(), Tone::Plain),
                (row.kind.as_str(), Tone::Plain),
                (count.as_str(), Tone::Plain),
                (row.expires_in.as_str(), Tone::Plain),
                (row.expires_date.as_str(), Tone::Plain),
            ]
        })
        .collect();
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Limit resets ({})",
        rows.len()
    ))])];
    lines.extend(render::table(HEADERS, &cells, |widths| {
        let minimums = HEADERS.map(text::width);
        while render::table_width(widths) > ctx.columns() {
            let Some(index) = (0..HEADERS.len())
                .filter(|&index| widths[index] > minimums[index])
                .max_by_key(|&index| {
                    let preference = match index {
                        0 | 1 => 2,
                        2 => 1,
                        _ => 0,
                    };
                    (preference, widths[index] - minimums[index])
                })
            else {
                break;
            };
            widths[index] -= 1;
        }
    }));
    lines
}
