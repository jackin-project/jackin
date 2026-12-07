// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;

use crate::accounts::UsageProvider;

use super::model::{Note, Unit, UsageView};
use super::render::{Ctx, Line, Span};
use super::text;

pub const BALANCES_MIN_WIDTH: u16 = 120;

const HEADERS: [&str; 5] = ["Provider", "Account", "Wallet/Org", "Balance", "Expiry"];
const FLEXIBLE: [bool; 5] = [true, true, true, false, false];
const MIN_FLEXIBLE: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct BalanceRow {
    pub provider: String,
    pub account: String,
    pub wallet: String,
    pub balance: String,
    pub expiry: String,
    pub expires_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlatformLinkRow {
    pub codex: Option<String>,
    pub platform: String,
    pub org: String,
    pub balance: String,
    pub expiry: String,
}

fn org_id(account: &super::model::AccountQuota) -> Option<String> {
    account
        .identity
        .as_deref()
        .map(str::trim)
        .filter(|id| id.starts_with("org-") && id.len() > 4)
        .map(str::to_owned)
}

fn short_org(org: &str) -> String {
    if org.chars().count() > 12 {
        format!("{}…", org.chars().take(12).collect::<String>())
    } else {
        org.to_owned()
    }
}

pub fn balance_rows(view: &UsageView) -> Vec<BalanceRow> {
    let mut rows: Vec<BalanceRow> = view
        .accounts()
        .flat_map(|(group, account)| {
            account.notes.iter().filter_map(move |note| match note {
                Note::Balance {
                    label,
                    amount,
                    unit,
                    approx,
                    expires_at,
                    ..
                } => Some(BalanceRow {
                    provider: group.name.to_owned(),
                    account: account.label.clone(),
                    wallet: if group.provider == UsageProvider::OpenAiPlatform {
                        org_id(account).map_or_else(|| label.clone(), |org| short_org(&org))
                    } else {
                        label.clone()
                    },
                    balance: balance_text(*amount, *unit, *approx),
                    expiry: expiry_text(*expires_at, view),
                    expires_at: *expires_at,
                }),
                _ => None,
            })
        })
        .collect();
    rows.sort_by(|left, right| {
        match (left.expires_at, right.expires_at) {
            (Some(a), Some(b)) => a.0.cmp(&b.0),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.provider.cmp(&right.provider))
        .then_with(|| left.account.cmp(&right.account))
        .then_with(|| left.wallet.cmp(&right.wallet))
    });
    rows
}

fn balance_text(amount: f64, unit: Unit, approx: Option<(f64, super::model::Currency)>) -> String {
    let base = text::amount(amount, unit);
    match approx {
        Some((value, currency)) => format!("{base} ≈ {}", text::money(value, currency)),
        None => base,
    }
}

fn expiry_text(expires_at: Option<Timestamp>, view: &UsageView) -> String {
    let Some(at) = expires_at else {
        return "-".to_owned();
    };
    let date = text::date(at, view.now, view.utc_offset_secs);
    if at > view.now {
        format!("{date} (in {})", text::rel(at.0 - view.now.0))
    } else {
        format!("{date} ({} ago)", text::rel(view.now.0 - at.0))
    }
}

pub fn balances_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    if ctx.width < BALANCES_MIN_WIDTH {
        return Vec::new();
    }
    let rows = balance_rows(view);
    if rows.is_empty() {
        return Vec::new();
    }
    let mut widths: Vec<usize> = HEADERS.iter().map(|header| text::width(header)).collect();
    for row in &rows {
        for (index, cell) in row_cells(row).iter().enumerate() {
            widths[index] = widths[index].max(text::width(cell));
        }
    }
    shrink(&mut widths, ctx.columns());
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Balances ({})",
        rows.len()
    ))])];
    lines.push(Line::of(vec![Span::plain(border(&widths, "┌", "┬", "┐"))]));
    lines.push(Line::of(vec![Span::strong(row_line(&widths, &HEADERS))]));
    lines.push(Line::of(vec![Span::plain(border(&widths, "├", "┼", "┤"))]));
    for row in &rows {
        let cells = row_cells(row);
        let refs: Vec<&str> = cells.iter().map(String::as_str).collect();
        lines.push(Line::of(vec![Span::plain(row_line(&widths, &refs))]));
    }
    lines.push(Line::of(vec![Span::plain(border(&widths, "└", "┴", "┘"))]));
    lines.extend(platform_link_lines(view, *ctx));
    lines
}

const LINK_HEADERS: [&str; 5] = [
    "ChatGPT / Codex",
    "OpenAI Platform billing",
    "Org ID",
    "Balance",
    "Expiry",
];

pub fn platform_link_rows(view: &UsageView) -> Vec<PlatformLinkRow> {
    let codex: Vec<&str> = view
        .groups
        .iter()
        .filter(|group| group.provider == UsageProvider::ChatGpt)
        .flat_map(|group| group.accounts.iter().map(|account| account.label.as_str()))
        .collect();
    let mut platforms: Vec<PlatformLinkRow> = Vec::new();
    for (group, account) in view.accounts() {
        if group.provider != UsageProvider::OpenAiPlatform {
            continue;
        }
        let Some(org) = org_id(account) else {
            continue;
        };
        for note in &account.notes {
            if let Note::Balance {
                amount,
                unit,
                approx,
                expires_at,
                ..
            } = note
            {
                platforms.push(PlatformLinkRow {
                    codex: None,
                    platform: account.label.clone(),
                    org: org.clone(),
                    balance: balance_text(*amount, *unit, *approx),
                    expiry: expiry_text(*expires_at, view),
                });
            }
        }
    }
    let mut used: Vec<bool> = vec![false; codex.len()];
    for pass in 0..2 {
        let mut wanted: Vec<Option<usize>> = Vec::with_capacity(platforms.len());
        for row in &platforms {
            if row.codex.is_some() {
                wanted.push(None);
                continue;
            }
            let token = row
                .platform
                .split_whitespace()
                .last()
                .map(str::to_lowercase);
            let candidates: Vec<usize> = token
                .as_ref()
                .map(|token| {
                    codex
                        .iter()
                        .enumerate()
                        .filter(|(index, label)| {
                            !used[*index]
                                && email_part(label, pass == 0).is_some_and(|part| part == *token)
                        })
                        .map(|(index, _)| index)
                        .collect()
                })
                .unwrap_or_default();
            wanted.push((candidates.len() == 1).then(|| candidates[0]));
        }
        let mut claims: Vec<usize> = vec![0; codex.len()];
        for candidate in wanted.iter().flatten() {
            claims[*candidate] += 1;
        }
        for (row, candidate) in platforms.iter_mut().zip(&wanted) {
            if let Some(candidate) = candidate
                && claims[*candidate] == 1
                && !used[*candidate]
            {
                used[*candidate] = true;
                row.codex = Some(codex[*candidate].to_owned());
            }
        }
    }
    platforms
}

fn email_part(label: &str, domain: bool) -> Option<String> {
    let (local, host) = label.rsplit_once('@')?;
    if domain {
        host.split('.').next().map(str::to_lowercase)
    } else {
        Some(local.to_lowercase())
    }
}

fn platform_link_lines(view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let rows = platform_link_rows(view);
    if rows.is_empty() {
        return Vec::new();
    }
    let cells: Vec<[String; 5]> = rows
        .iter()
        .map(|row| {
            [
                row.codex.clone().unwrap_or_else(|| "-".to_owned()),
                row.platform.clone(),
                short_org(&row.org),
                row.balance.clone(),
                row.expiry.clone(),
            ]
        })
        .collect();
    let mut widths: Vec<usize> = LINK_HEADERS
        .iter()
        .map(|header| text::width(header))
        .collect();
    for row in &cells {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(text::width(cell));
        }
    }
    shrink(&mut widths, ctx.columns());
    let mut lines = vec![
        Line::blank(),
        Line::of(vec![Span::strong(format!(
            "OpenAI Platform credits ({})",
            rows.len()
        ))]),
        Line::of(vec![Span::plain(border(&widths, "┌", "┬", "┐"))]),
        Line::of(vec![Span::strong(row_line(&widths, &LINK_HEADERS))]),
        Line::of(vec![Span::plain(border(&widths, "├", "┼", "┤"))]),
    ];
    for row in &cells {
        let refs: Vec<&str> = row.iter().map(String::as_str).collect();
        lines.push(Line::of(vec![Span::plain(row_line(&widths, &refs))]));
    }
    lines.push(Line::of(vec![Span::plain(border(&widths, "└", "┴", "┘"))]));
    lines
}

fn row_cells(row: &BalanceRow) -> [String; 5] {
    [
        row.provider.clone(),
        row.account.clone(),
        row.wallet.clone(),
        row.balance.clone(),
        row.expiry.clone(),
    ]
}

fn total(widths: &[usize]) -> usize {
    widths.iter().map(|width| width + 2).sum::<usize>() + widths.len() + 1
}

fn shrink(widths: &mut [usize], columns: usize) {
    while total(widths) > columns {
        let Some(index) = widths
            .iter()
            .enumerate()
            .filter(|(index, width)| FLEXIBLE[*index] && **width > MIN_FLEXIBLE)
            .max_by_key(|(_, width)| **width)
            .map(|(index, _)| index)
        else {
            break;
        };
        widths[index] -= 1;
    }
}

fn border(widths: &[usize], left: &str, join: &str, right: &str) -> String {
    let mut out = left.to_owned();
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            out.push_str(join);
        }
        out.push_str(&"─".repeat(width + 2));
    }
    out.push_str(right);
    out
}

fn row_line(widths: &[usize], cells: &[&str]) -> String {
    let mut out = String::new();
    for (index, width) in widths.iter().enumerate() {
        out.push_str("│ ");
        let cell = cells.get(index).copied().unwrap_or_default();
        let shown = if FLEXIBLE[index] {
            text::truncate(cell, *width)
        } else {
            cell.to_owned()
        };
        out.push_str(&text::pad(&shown, *width));
        out.push(' ');
    }
    out.push('│');
    out
}
