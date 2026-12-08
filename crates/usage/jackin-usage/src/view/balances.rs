// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

use jackin_core::Timestamp;
use uuid::Uuid;

use crate::accounts::UsageProvider;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

use super::model::{AccountQuota, Note, ProviderGroup, Unit, UsageView};
use super::render::{self, Ctx, Line, Span, Tone};
use super::text::{self, DAY};

pub const BALANCES_MIN_WIDTH: u16 = 120;

const HEADERS: [&str; 7] = [
    "Provider",
    "Account",
    "Wallet/Org",
    "Balance",
    "Expiry",
    "Tracking",
    "Updated",
];
const FLEXIBLE: [bool; 7] = [true, true, true, false, false, false, false];
const MIN_FLEXIBLE: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct BalanceRow {
    pub provider: String,
    pub account: String,
    pub wallet: String,
    pub balance: String,
    pub balance_tone: Tone,
    pub expiry: String,
    pub expiry_tone: Tone,
    pub tracking: String,
    pub tracking_tone: Tone,
    pub updated: String,
    pub updated_tone: Tone,
    pub expires_at: Option<Timestamp>,
}

fn org_id(account: &AccountQuota) -> Option<String> {
    account
        .identity
        .as_deref()
        .map(str::trim)
        .filter(|id| id.starts_with("org-") && id.len() > 4)
        .map(str::to_owned)
}

fn platform_codex_links(view: &UsageView) -> HashMap<(Uuid, String), String> {
    let codex: Vec<&str> = view
        .groups
        .iter()
        .filter(|group| group.provider == UsageProvider::ChatGpt)
        .flat_map(|group| group.accounts.iter().map(|account| account.label.as_str()))
        .collect();
    let platforms: Vec<(Uuid, String)> = view
        .accounts()
        .filter(|(group, account)| {
            group.provider == UsageProvider::OpenAiPlatform && org_id(account).is_some()
        })
        .map(|(_, account)| (account.id, account.label.clone()))
        .collect();
    let mut matched: Vec<Option<String>> = vec![None; platforms.len()];
    let mut used: Vec<bool> = vec![false; codex.len()];
    for pass in 0..2 {
        let mut wanted: Vec<Option<usize>> = Vec::with_capacity(platforms.len());
        for (idx, (_, label)) in platforms.iter().enumerate() {
            if matched[idx].is_some() {
                wanted.push(None);
                continue;
            }
            let token = label.split_whitespace().last().map(str::to_lowercase);
            let candidates: Vec<usize> = token
                .as_ref()
                .map(|token| {
                    codex
                        .iter()
                        .enumerate()
                        .filter(|(index, codex_label)| {
                            !used[*index]
                                && email_part(codex_label, pass == 0)
                                    .is_some_and(|part| part == *token)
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
        for (slot, candidate) in matched.iter_mut().zip(&wanted) {
            if let Some(candidate) = candidate
                && claims[*candidate] == 1
                && !used[*candidate]
            {
                used[*candidate] = true;
                *slot = Some(codex[*candidate].to_owned());
            }
        }
    }
    platforms
        .into_iter()
        .zip(matched)
        .filter_map(|(key, codex_label)| codex_label.map(|label| (key, label)))
        .collect()
}

type AccountRank = (bool, bool, Option<i64>, Reverse<usize>);

struct RankedBalance {
    rank: AccountRank,
    row: BalanceRow,
}

fn account_rank(account: &AccountQuota, index: usize) -> AccountRank {
    (
        !matches!(account.outcome, LastOutcome::Failed { .. }),
        account.is_healthy_live(),
        account.fetched_at().map(|ts| ts.0),
        Reverse(index),
    )
}

fn duplicate_cluster(account: &AccountQuota) -> Option<Uuid> {
    account
        .is_duplicate()
        .then(|| {
            std::iter::once(account.id)
                .chain(account.duplicates.iter().copied())
                .min()
        })
        .flatten()
}

fn build_balance_row(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
    note: &Note,
    links: &HashMap<(Uuid, String), String>,
) -> Option<(String, BalanceRow)> {
    let Note::Balance {
        key,
        label,
        amount,
        unit,
        approx,
        expires_at,
    } = note
    else {
        return None;
    };
    let (updated, updated_tone) = balance_updated(account, view);
    let (balance_tone, expiry_tone) = balance_tones(*amount, *expires_at, view.now);
    let wallet = if group.provider == UsageProvider::OpenAiPlatform {
        let base = org_id(account).map_or_else(|| label.clone(), |org| text::short_identity(&org));
        match links.get(&(account.id, account.label.clone())) {
            Some(codex) => format!("{codex} · {base}"),
            None => base,
        }
    } else {
        label.clone()
    };
    Some((
        key.clone(),
        BalanceRow {
            provider: group.name.to_owned(),
            account: text::table_account_label(group, account),
            wallet,
            balance: balance_text(*amount, *unit, *approx),
            balance_tone,
            expiry: expiry_text(*expires_at, view),
            expiry_tone,
            tracking: account.acquisition.tracking_label().to_owned(),
            tracking_tone: Tone::Dim,
            updated,
            updated_tone,
            expires_at: *expires_at,
        },
    ))
}

pub fn balance_rows(view: &UsageView) -> Vec<BalanceRow> {
    let links = platform_codex_links(view);
    let mut rows = Vec::new();
    let mut deduplicated: BTreeMap<(&'static str, Uuid, String), RankedBalance> = BTreeMap::new();
    for group in &view.groups {
        for (index, account) in group.accounts.iter().enumerate() {
            let cluster = duplicate_cluster(account);
            let rank = account_rank(account, index);
            for (key, row) in account
                .notes
                .iter()
                .filter_map(|note| build_balance_row(view, group, account, note, &links))
            {
                let Some(cluster_id) = cluster else {
                    rows.push(row);
                    continue;
                };
                let dedup_key = (group.provider.as_str(), cluster_id, key);
                if deduplicated
                    .get(&dedup_key)
                    .is_none_or(|existing| rank > existing.rank)
                {
                    deduplicated.insert(dedup_key, RankedBalance { rank, row });
                }
            }
        }
    }
    rows.extend(deduplicated.into_values().map(|entry| entry.row));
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

fn balance_tones(amount: f64, expires_at: Option<Timestamp>, now: Timestamp) -> (Tone, Tone) {
    let seconds = expires_at.map(|at| at.0.saturating_sub(now.0));
    let balance = if seconds.is_some_and(|seconds| seconds <= 14 * DAY) {
        Tone::Strong
    } else if amount == 0.0 {
        Tone::Dim
    } else {
        Tone::Plain
    };
    let expiry = match seconds {
        Some(seconds) if seconds <= DAY => Tone::Crit,
        Some(seconds) if seconds <= 14 * DAY => Tone::Warn,
        Some(_) => Tone::Plain,
        None => Tone::Dim,
    };
    (balance, expiry)
}

pub(super) fn short_amount(amount: f64, unit: Unit) -> String {
    text::amount(amount, unit)
}

fn balance_updated(account: &AccountQuota, view: &UsageView) -> (String, Tone) {
    if matches!(account.outcome, LastOutcome::Failed { .. }) {
        let text = match account.age(view.now) {
            Some(age) => format!("failed {}", text::rel(age)),
            None => "failed".to_owned(),
        };
        return (text, Tone::Crit);
    }
    match account.freshness {
        FreshnessState::NeverRead => ("never".to_owned(), Tone::Dim),
        FreshnessState::Fresh { fetched_at } => (
            format!("{} ago", text::rel(view.now.0.saturating_sub(fetched_at))),
            Tone::Dim,
        ),
        FreshnessState::Stale { fetched_at } => (
            format!("stale {}", text::rel(view.now.0.saturating_sub(fetched_at))),
            Tone::Warn,
        ),
        FreshnessState::PastReset { fetched_at, .. } => {
            let secs = view.now.0.saturating_sub(fetched_at);
            let tone = if account.acquisition == AcquisitionMode::BrowserCapture || secs > 3600 {
                Tone::Warn
            } else {
                Tone::Dim
            };
            (format!("reset {}", text::rel(secs)), tone)
        }
    }
}

pub(super) fn balance_text(
    amount: f64,
    unit: Unit,
    approx: Option<(f64, super::model::Currency)>,
) -> String {
    let base = short_amount(amount, unit);
    match approx {
        Some((value, currency)) => format!("{base} ≈ {}", text::money(value, currency)),
        None => base,
    }
}

pub(super) fn expiry_text(expires_at: Option<Timestamp>, view: &UsageView) -> String {
    let Some(at) = expires_at else {
        return "-".to_owned();
    };
    let date = text::date(at, view.now, view.utc_offset_secs);
    if at > view.now {
        format!("{date} (in {})", text::rel(at.0.saturating_sub(view.now.0)))
    } else {
        format!(
            "{date} ({} ago)",
            text::rel(view.now.0.saturating_sub(at.0))
        )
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
    let cells: Vec<_> = rows.iter().map(row_cells).collect();
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Balances ({})",
        rows.len()
    ))])];
    lines.extend(render::table(HEADERS, &cells, |widths| {
        shrink(widths, ctx.columns());
    }));
    lines
}

fn email_part(label: &str, domain: bool) -> Option<String> {
    let (local, host) = label.rsplit_once('@')?;
    if domain {
        host.split('.').next().map(str::to_lowercase)
    } else {
        Some(local.to_lowercase())
    }
}

fn row_cells(row: &BalanceRow) -> [(&str, Tone); 7] {
    [
        (&row.provider, Tone::Plain),
        (&row.account, Tone::Plain),
        (&row.wallet, Tone::Plain),
        (&row.balance, row.balance_tone),
        (&row.expiry, row.expiry_tone),
        (&row.tracking, row.tracking_tone),
        (&row.updated, row.updated_tone),
    ]
}

fn shrink(widths: &mut [usize], columns: usize) {
    while render::table_width(widths) > columns {
        if widths.get(2).copied().unwrap_or(0) > MIN_FLEXIBLE {
            widths[2] -= 1;
            continue;
        }
        if let Some(index) = widths
            .iter()
            .enumerate()
            .filter(|(index, width)| FLEXIBLE[*index] && **width > MIN_FLEXIBLE)
            .max_by_key(|(_, width)| **width)
            .map(|(index, _)| index)
        {
            widths[index] -= 1;
            continue;
        }
        if let Some(index) = widths
            .iter()
            .enumerate()
            .filter(|(index, width)| FLEXIBLE[*index] && **width > 1)
            .max_by_key(|(_, width)| **width)
            .map(|(index, _)| index)
        {
            widths[index] -= 1;
            continue;
        }
        let Some(index) = widths
            .iter()
            .enumerate()
            .filter(|(_, width)| **width > 1)
            .max_by_key(|(_, width)| **width)
            .map(|(index, _)| index)
        else {
            break;
        };
        widths[index] -= 1;
    }
}
