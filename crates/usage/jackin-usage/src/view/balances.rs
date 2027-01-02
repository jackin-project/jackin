// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::cmp::Reverse;
use std::collections::BTreeMap;

use jackin_core::Timestamp;
use uuid::Uuid;

use crate::accounts::UsageProvider;
use crate::credits;
use crate::state::{AcquisitionMode, LastOutcome};

use super::accounts;
use super::card::{self, card as render_account_card};
use super::model::{
    AccountQuota, Currency, MatchedLocalProfile, Meter, Note, ProviderGroup, SHORT_ID, Unit,
    UsageView, Used,
};
use super::render::{self, Align, Cell, Ctx, Depth, Line, RowKind, Segment, Span, Tone};
use super::text::{self, DAY, DeadlineKind};

pub const BALANCES_MIN_WIDTH: u16 = 120;
const MAX_BALANCES_WIDTH: usize = 140;
pub const MAX_BALANCE_RESOURCES: usize = 256;

#[derive(Clone, Debug, PartialEq)]
pub struct BalanceRow {
    pub provider: String,
    pub account_id: Uuid,
    pub account: String,
    pub account_spans: Vec<Span>,
    pub is_duplicate: bool,
    pub wallet: String,
    pub balance: String,
    pub balance_spans: Vec<Span>,
    pub balance_tone: Tone,
    pub approx_usd: String,
    pub approx_tone: Tone,
    pub has_approx: bool,
    pub in_text: String,
    pub in_tone: Tone,
    pub date_text: String,
    pub date_tone: Tone,
    pub date_spans: Vec<Span>,
    pub updated: String,
    pub updated_tone: Tone,
    pub expires_at: Option<Timestamp>,
    pub next_expires_at: Option<Timestamp>,
    pub amount_at_risk_verified: bool,
    pub parts: Vec<String>,
    pub matched_profiles: Vec<MatchedLocalProfile>,
}

fn org_id(account: &AccountQuota) -> Option<String> {
    account
        .identity
        .as_deref()
        .map(str::trim)
        .filter(|id| id.starts_with("org-") && id.len() > 4)
        .map(str::to_owned)
}

type AccountRank = (bool, bool, Option<i64>, Reverse<usize>);
type RowRank = (bool, Option<i64>, bool, Option<i64>, Reverse<usize>);
type RowIdentity = (Option<String>, String);
type RowSlot = (String, RowIdentity, RowRank, BalanceRow);

#[derive(Default)]
struct RowBucket {
    slots: Vec<RowSlot>,
    by_identity: BTreeMap<RowIdentity, usize>,
    by_raw: BTreeMap<String, Vec<usize>>,
}

impl RowBucket {
    fn find(&self, key: &str, identity: &RowIdentity) -> Option<usize> {
        if let Some(&index) = self.by_identity.get(identity) {
            return Some(index);
        }
        self.by_raw
            .get(key)
            .into_iter()
            .flatten()
            .copied()
            .find(|&index| {
                let (_, known, _, _) = &self.slots[index];
                known.0.is_none() || identity.0.is_none() || known.0 == identity.0
            })
    }

    fn insert(&mut self, key: String, identity: RowIdentity, rank: RowRank, row: BalanceRow) {
        let index = self.slots.len();
        self.by_identity.insert(identity.clone(), index);
        self.by_raw.entry(key.clone()).or_default().push(index);
        self.slots.push((key, identity, rank, row));
    }

    fn remove_raw(&mut self, raw: &str, index: usize) {
        if let Some(indices) = self.by_raw.get_mut(raw) {
            indices.retain(|&slot| slot != index);
            if indices.is_empty() {
                self.by_raw.remove(raw);
            }
        }
    }
}

fn merge_row(
    bucket: &mut RowBucket,
    key: String,
    identity: RowIdentity,
    rank: RowRank,
    row: BalanceRow,
) {
    let Some(index) = bucket.find(&key, &identity) else {
        bucket.insert(key, identity, rank, row);
        return;
    };
    if bucket.slots[index].1.0.is_none() && identity.0.is_some() {
        let old_identity = std::mem::replace(&mut bucket.slots[index].1, identity.clone());
        if bucket.by_identity.get(&old_identity) == Some(&index) {
            bucket.by_identity.remove(&old_identity);
        }
        bucket.by_identity.insert(identity, index);
    }
    if rank > bucket.slots[index].2 {
        let old_raw = std::mem::replace(&mut bucket.slots[index].0, key.clone());
        if old_raw != key {
            bucket.remove_raw(&old_raw, index);
            bucket.by_raw.entry(key).or_default().push(index);
        }
        bucket.slots[index].2 = rank;
        bucket.slots[index].3 = row;
    }
}

fn account_rank(account: &AccountQuota, index: usize) -> AccountRank {
    (
        !matches!(account.outcome, LastOutcome::Failed { .. }),
        account.is_healthy_live(),
        account.fetched_at().map(|ts| ts.0),
        Reverse(index),
    )
}

pub(super) fn duplicate_cluster(account: &AccountQuota) -> Option<Uuid> {
    account
        .is_duplicate()
        .then(|| {
            std::iter::once(account.id)
                .chain(account.duplicates.iter().copied())
                .min()
        })
        .flatten()
}

fn balance_amount_spans(amount: f64, unit: Unit, tone: Tone) -> Vec<Span> {
    match unit {
        Unit::Credits => vec![Span::new(text::number(amount), tone), Span::dim(" credits")],
        _ => vec![Span::new(text::amount(amount, unit), tone)],
    }
}

fn approx_cell(unit: Unit, approx: Option<(f64, Currency)>) -> (String, Tone, bool) {
    match (unit, approx) {
        (_, Some((usd, Currency::USD))) => (
            format!("≈ {}", text::money(usd, Currency::USD)),
            Tone::Dim,
            true,
        ),
        (Unit::Money(c), None) if c == Currency::USD => ("-".to_owned(), Tone::Dim, false),
        (Unit::Money(_), None) => ("?".to_owned(), Tone::Dim, true),
        (_, _) => ("-".to_owned(), Tone::Dim, false),
    }
}

fn build_balance_row(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
    note: &Note,
) -> Option<(String, (Option<String>, String), BalanceRow)> {
    let Note::Balance {
        observed,
        key,
        label,
        credit_wallet,
        amount,
        unit,
        approx,
        expires_at,
        next_expires_at,
        amount_at_risk_verified,
        parts,
        ..
    } = note
    else {
        return None;
    };
    let updated_cell = accounts::updated(account, view.now);
    let updated = updated_cell
        .spans
        .iter()
        .map(|s| s.text.as_str())
        .collect::<String>();
    let updated_tone = updated_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
    let balance_tone = balance_tone(*amount, *expires_at, view.now);
    let wallet = if group.provider == UsageProvider::OpenAiPlatform {
        org_id(account).map_or_else(|| label.clone(), |org| text::short_identity(&org))
    } else {
        label.clone()
    };
    let mut balance_spans = balance_amount_spans(*amount, *unit, balance_tone);
    if !amount_at_risk_verified {
        balance_spans.push(Span::new(" · amount at risk not verified", Tone::Warn));
    }
    if let Some(age) = stale_age(*observed, account, view.now) {
        balance_spans.push(Span::new(
            format!(" · stale {}", text::rel(age)),
            Tone::Warn,
        ));
    }
    let balance = balance_spans
        .iter()
        .map(|s| s.text.as_str())
        .collect::<String>();
    let (approx_usd, approx_tone, has_approx) = approx_cell(*unit, *approx);
    let (in_cell, date_cell) = text::deadline_cells(
        *expires_at,
        view.now,
        view.utc_offset_secs,
        DeadlineKind::Balance,
    );
    let in_text = in_cell.spans.iter().map(|s| s.text.as_str()).collect();
    let in_tone = in_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
    let mut date_cell = date_cell;
    if let Some(next) = *next_expires_at {
        date_cell.spans.push(Span::dim(format!(
            " · next {}",
            text::date(next, view.now, view.utc_offset_secs)
        )));
    }
    let date_text = date_cell.spans.iter().map(|s| s.text.as_str()).collect();
    let date_tone = date_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
    let date_spans = date_cell.spans.clone();
    let account_spans = text::account_identity_spans(group, account);
    let account_text = account_spans.iter().map(|s| s.text.as_str()).collect();
    let (wallet_id, kind) = credits::identity_of(key, credit_wallet.as_deref());
    Some((
        key.clone(),
        (wallet_id.map(str::to_owned), kind.to_owned()),
        BalanceRow {
            provider: group.name.to_owned(),
            account_id: account.id,
            account: account_text,
            account_spans,
            is_duplicate: account.is_duplicate(),
            wallet,
            balance,
            balance_spans,
            balance_tone,
            approx_usd,
            approx_tone,
            has_approx,
            in_text,
            in_tone,
            date_text,
            date_tone,
            date_spans,
            updated,
            updated_tone,
            expires_at: *expires_at,
            next_expires_at: *next_expires_at,
            amount_at_risk_verified: *amount_at_risk_verified,
            parts: parts
                .iter()
                .map(|(at, amount)| {
                    format!(
                        "Part · {} · {}",
                        text::amount(*amount, *unit),
                        text::date(*at, view.now, view.utc_offset_secs)
                    )
                })
                .collect(),
            matched_profiles: account.matched_profiles.clone(),
        },
    ))
}

fn meter_balance_fields(meter: &Meter, view: &UsageView) -> (String, Vec<Span>, Tone, Cell, Cell) {
    let fraction = meter.fraction();
    let pct = format!("{} used", text::percent(fraction));
    let raw_tone = text::tone_for(fraction, view.warn_at, view.critical_at);
    let tone = if raw_tone == Tone::Ok {
        Tone::Plain
    } else {
        raw_tone
    };
    let (in_cell, date_cell) = text::deadline_cells(
        meter.resets_at,
        view.now,
        view.utc_offset_secs,
        DeadlineKind::Meter,
    );
    (
        pct.clone(),
        vec![Span::new(pct, tone)],
        tone,
        in_cell,
        date_cell,
    )
}

fn spend_summary_periods(notes: &[Note]) -> Vec<String> {
    notes
        .iter()
        .find_map(|note| match note {
            Note::Spend {
                today,
                week,
                month,
                currency,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(v) = today {
                    parts.push(format!("today {}", text::money(*v, *currency)));
                }
                if let Some(v) = week {
                    parts.push(format!("week {}", text::money(*v, *currency)));
                }
                if let Some(v) = month {
                    parts.push(format!("month {}", text::money(*v, *currency)));
                }
                (!parts.is_empty()).then_some(parts)
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn build_empty_balance_row(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
) -> BalanceRow {
    let updated_cell = accounts::updated(account, view.now);
    let updated = updated_cell
        .spans
        .iter()
        .map(|s| s.text.as_str())
        .collect::<String>();
    let updated_tone = updated_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
    let default_wallet = if group.provider == UsageProvider::OpenAiPlatform {
        org_id(account).map_or_else(|| "-".to_owned(), |org| text::short_identity(&org))
    } else {
        "-".to_owned()
    };
    let (wallet, balance, balance_spans, balance_tone, in_cell, date_cell) = if let Some(tree) =
        account.meter_trees.first()
    {
        let meter = &tree.root;
        let (pct, spans, tone, in_cell, date_cell) = meter_balance_fields(meter, view);
        (meter.name.clone(), pct, spans, tone, in_cell, date_cell)
    } else if let Some(first_period) = spend_summary_periods(&account.notes).into_iter().next() {
        (
            "Spend".to_owned(),
            first_period.clone(),
            vec![Span::plain(first_period)],
            Tone::Plain,
            Cell::styled("-", Tone::Dim),
            Cell::styled("-", Tone::Dim),
        )
    } else {
        (
            default_wallet,
            "-".to_owned(),
            vec![Span::dim("-")],
            Tone::Dim,
            Cell::styled("-", Tone::Dim),
            Cell::styled("-", Tone::Dim),
        )
    };
    let in_text = in_cell.spans.iter().map(|s| s.text.as_str()).collect();
    let in_tone = in_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
    let date_text = date_cell.spans.iter().map(|s| s.text.as_str()).collect();
    let date_tone = date_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
    let date_spans = date_cell.spans;
    let account_spans = text::account_identity_spans(group, account);
    let account_text = account_spans.iter().map(|s| s.text.as_str()).collect();
    BalanceRow {
        provider: group.name.to_owned(),
        account_id: account.id,
        account: account_text,
        account_spans,
        is_duplicate: account.is_duplicate(),
        wallet,
        balance,
        balance_spans,
        balance_tone,
        approx_usd: "-".to_owned(),
        approx_tone: Tone::Dim,
        has_approx: false,
        in_text,
        in_tone,
        date_text,
        date_tone,
        date_spans,
        updated,
        updated_tone,
        expires_at: None,
        next_expires_at: None,
        amount_at_risk_verified: true,
        parts: Vec::new(),
        matched_profiles: account.matched_profiles.clone(),
    }
}

pub fn balance_rows(view: &UsageView) -> Vec<BalanceRow> {
    selected_rows(view, false)
        .into_iter()
        .map(|(_, row)| row)
        .collect()
}

pub(super) fn selected_rows(view: &UsageView, include_inline: bool) -> Vec<(String, BalanceRow)> {
    let linked_anthropic_orgs: std::collections::BTreeSet<String> =
        view.groups
            .iter()
            .filter(|group| group.provider == UsageProvider::AnthropicPlatform)
            .flat_map(|group| &group.accounts)
            .filter(|account| {
                account.notes.iter().any(
                    |note| matches!(note, Note::Balance { key, .. } if key == "platformCredits"),
                )
            })
            .filter_map(|account| {
                account
                    .identity
                    .as_deref()
                    .and_then(credits::canonical_uuid)
            })
            .collect();
    let mut deduplicated: BTreeMap<(&str, Uuid), RowBucket> = BTreeMap::new();
    for group in &view.groups {
        for (index, account) in group.accounts.iter().enumerate() {
            let is_sub = account.is_subscription_account(group.provider);
            let cluster = duplicate_cluster(account);
            let rank = account_rank(account, index);
            let mut account_rows = Vec::new();
            for note in &account.notes {
                let skip_balance = match note {
                    Note::Balance {
                        key, credit_wallet, ..
                    } => {
                        let inline_extra = !include_inline
                            && is_sub
                            && accounts::is_subscription_extra_balance(key);
                        let linked_prepaid = group.provider == UsageProvider::Claude
                            && credits::is_prepaid_key(key)
                            && credit_wallet
                                .as_deref()
                                .and_then(credits::canonical_uuid)
                                .is_some_and(|wallet| linked_anthropic_orgs.contains(&wallet));
                        inline_extra || linked_prepaid
                    }
                    _ => false,
                };
                if skip_balance {
                    continue;
                }
                if let Some((key, identity, row)) = build_balance_row(view, group, account, note) {
                    let read_at = match note {
                        Note::Balance { observed, .. } => observed.map(|(at, _)| at.0),
                        _ => None,
                    };
                    account_rows.push((key, identity, read_at, row));
                }
            }
            if account_rows.is_empty() && !is_sub {
                account_rows.push((
                    "empty".to_owned(),
                    (None, "empty".to_owned()),
                    None,
                    build_empty_balance_row(view, group, account),
                ));
            }
            let holder = cluster.unwrap_or(account.id);
            for (key, identity, read_at, row) in account_rows {
                let (healthy, live, polled, order) = rank;
                let rank = (healthy, read_at.or(polled), live, polled, order);
                let bucket = deduplicated
                    .entry((group.provider.as_str(), holder))
                    .or_default();
                merge_row(bucket, key, identity, rank, row);
            }
        }
    }
    let mut rows: Vec<(String, BalanceRow)> = deduplicated
        .into_values()
        .flat_map(|bucket| bucket.slots)
        .map(|(key, _, _, row)| (key, row))
        .collect();
    rows.sort_by(|(_, left), (_, right)| {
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

fn balance_tone(amount: f64, expires_at: Option<Timestamp>, now: Timestamp) -> Tone {
    let seconds = expires_at.map(|at| at.0.saturating_sub(now.0));
    if seconds.is_some_and(|seconds| seconds <= 14 * DAY) {
        Tone::Strong
    } else if amount == 0.0 {
        Tone::Dim
    } else {
        Tone::Plain
    }
}

pub(super) fn short_amount(amount: f64, unit: Unit) -> String {
    text::amount(amount, unit)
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

fn expiry_phrase_with(
    at: Timestamp,
    next: Option<Timestamp>,
    now: Timestamp,
    utc_offset_secs: i32,
    full: bool,
) -> String {
    let date = |at: Timestamp| {
        if full {
            text::full_date(at, now, utc_offset_secs, true)
        } else {
            text::date(at, now, utc_offset_secs)
        }
    };
    let (verb, relative) = if at <= now {
        ("deadline", "passed, check balance".to_owned())
    } else {
        let days = at.0.saturating_sub(now.0) / DAY;
        let relative = if days >= 1 {
            format!("in {days}d")
        } else {
            "in <1d".to_owned()
        };
        ("expires", relative)
    };
    let mut phrase = format!("{verb} {} ({relative})", date(at));
    if let Some(next) = next {
        phrase.push_str(&format!(" · next {}", date(next)));
    }
    phrase
}

pub fn expiry_phrase(
    at: Timestamp,
    next: Option<Timestamp>,
    now: Timestamp,
    utc_offset_secs: i32,
) -> String {
    expiry_phrase_with(at, next, now, utc_offset_secs, false)
}

pub fn expiry_full_phrase(
    at: Timestamp,
    next: Option<Timestamp>,
    now: Timestamp,
    utc_offset_secs: i32,
) -> String {
    expiry_phrase_with(at, next, now, utc_offset_secs, true)
}

fn active_rows(view: &UsageView) -> Vec<BalanceRow> {
    balance_rows(view)
        .into_iter()
        .filter(|row| !row.amount_at_risk_verified || row.expires_at.is_none_or(|at| at > view.now))
        .collect()
}

pub(crate) fn daily_rate(amount: f64, seconds: i64) -> Option<f64> {
    if seconds <= 0 || amount <= 0.0 || !amount.is_finite() {
        return None;
    }
    let rate = amount * DAY as f64 / seconds as f64;
    let cents = rate * 100.0;
    let rounded = if (cents - cents.round()).abs() <= cents.abs() * f64::EPSILON * 4.0 {
        cents.round()
    } else {
        cents.ceil()
    };
    (rounded.is_finite() && rounded > 0.0).then_some(rounded / 100.0)
}

pub(super) fn stale_age(
    observed: Option<(Timestamp, AcquisitionMode)>,
    account: &AccountQuota,
    now: Timestamp,
) -> Option<i64> {
    observed
        .map(|(at, _)| at)
        .or_else(|| account.fetched_at())
        .map(|at| now.0.saturating_sub(at.0))
        .filter(|age| *age > DAY)
}

pub(crate) fn renew_command(
    mode: AcquisitionMode,
    id: Uuid,
    acquisition: AcquisitionMode,
    organization: Option<&str>,
) -> Option<String> {
    match mode {
        AcquisitionMode::BrowserCapture if acquisition == AcquisitionMode::PolledApi => {
            Some(format!(
                "{} < capture.json",
                text::capture_command(id, text::IdForm::Hyphenated)
            ))
        }
        AcquisitionMode::BrowserCapture => {
            Some(text::capture_command(id, text::IdForm::Hyphenated))
        }
        AcquisitionMode::PolledApi => {
            Some(text::scoped_command("jackin usage refresh", organization))
        }
        AcquisitionMode::PushStatusLine => None,
    }
}

pub(super) fn loss_text(amount: f64, unit: Unit, at: Timestamp, view: &UsageView) -> String {
    format!(
        "lost: {} on {}",
        text::amount(amount, unit),
        text::date(at, view.now, view.utc_offset_secs)
    )
}

pub fn balances_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    render_rows(view, *ctx, balance_rows(view))
}

pub(super) fn active_balance_lines(view: &UsageView, ctx: Ctx) -> Vec<Line> {
    render_rows(view, ctx, active_rows(view))
}

fn render_rows(view: &UsageView, ctx: Ctx, rows: Vec<BalanceRow>) -> Vec<Line> {
    if ctx.width < BALANCES_MIN_WIDTH {
        return Vec::new();
    }
    if rows.is_empty() {
        return Vec::new();
    }
    let show_approx = rows.iter().any(|row| row.has_approx);
    let columns = ctx.columns().min(MAX_BALANCES_WIDTH);
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Balances ({})",
        rows.len()
    ))])];
    lines.extend(render_balances_table(view, &rows, show_approx, columns));
    lines
}

fn build_balances_table_rows(
    view: &UsageView,
    rows: &[BalanceRow],
    show_approx: bool,
    account_width: Option<usize>,
) -> Vec<RowKind> {
    let mut table_rows = Vec::new();
    let mut seen_accounts = std::collections::HashSet::new();
    for row in rows {
        table_rows.push(balance_table_row(row, show_approx, account_width));
        for part in &row.parts {
            push_detail_row(
                &mut table_rows,
                "",
                "",
                part.clone(),
                if show_approx { 6 } else { 5 },
            );
        }
        if seen_accounts.insert(row.account_id) {
            if let Some((_, account)) = view.account(row.account_id)
                && is_metered_balance_card(account)
            {
                table_rows.extend(balance_detail_subrows(view, account, show_approx));
            }
            if !row.matched_profiles.is_empty()
                && let Some(sub) = balance_profile_subrow(row, show_approx)
            {
                table_rows.push(sub);
            }
        }
    }
    table_rows
}

fn balance_table_row(row: &BalanceRow, show_approx: bool, account_width: Option<usize>) -> RowKind {
    let account_spans = match account_width {
        Some(width) => {
            render::truncate_account_spans(row.account_spans.clone(), row.is_duplicate, width)
        }
        None => row.account_spans.clone(),
    };
    let mut data = vec![
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(&row.provider),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::from_spans(account_spans),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(&row.wallet),
        },
        Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::from_spans(row.balance_spans.clone()),
        },
    ];
    if show_approx {
        data.push(Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::styled(&row.approx_usd, row.approx_tone),
        });
    }
    data.extend([
        Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::styled(&row.in_text, row.in_tone),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::from_spans(row.date_spans.clone()),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::styled(&row.updated, row.updated_tone),
        },
    ]);
    RowKind::Data(data)
}

fn spend_detail_lines(notes: &[Note], skip_first: bool) -> Vec<String> {
    let mut periods = spend_summary_periods(notes);
    if periods.is_empty() {
        return Vec::new();
    }
    if skip_first {
        periods.remove(0);
        return periods;
    }
    let single = format!("Spend · {}", periods.join(" · "));
    if text::width(&single) <= 50 {
        return vec![single];
    }
    periods
        .into_iter()
        .enumerate()
        .map(|(index, part)| {
            if index == 0 {
                format!("Spend · {part}")
            } else {
                format!("        {part}")
            }
        })
        .collect()
}

fn push_detail_row(
    rows: &mut Vec<RowKind>,
    account_text: &str,
    connector: &str,
    line: String,
    detail_span: usize,
) {
    rows.push(RowKind::Data(vec![
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(""),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::styled(account_text, Tone::Dim),
        },
        Segment {
            span: detail_span,
            align: Align::Left,
            cell: Cell::from_spans(vec![Span::dim(connector), Span::dim(line)]),
        },
    ]));
}

fn meter_table_row(
    account_text: &str,
    meter: &Meter,
    view: &UsageView,
    show_approx: bool,
) -> RowKind {
    let (_pct, spans, _tone, in_cell, date_cell) = meter_balance_fields(meter, view);
    let mut data = vec![
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(""),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::styled(account_text, Tone::Dim),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(&meter.name),
        },
        Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::from_spans(spans),
        },
    ];
    if show_approx {
        data.push(Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::plain(""),
        });
    }
    data.extend([
        Segment {
            span: 1,
            align: Align::Right,
            cell: in_cell,
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: date_cell,
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(""),
        },
    ]);
    RowKind::Data(data)
}

fn balance_detail_subrows(
    view: &UsageView,
    account: &AccountQuota,
    show_approx: bool,
) -> Vec<RowKind> {
    let plan = account
        .plan
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let detail_span = if show_approx { 6 } else { 5 };
    let meters: Vec<&Meter> = account.meters().collect();
    if meters.is_empty() {
        let mut rows = Vec::new();
        let spend_lines = spend_detail_lines(&account.notes, true);
        let mut plan_pending = plan;
        let spend_count = spend_lines.len();
        for (idx, line) in spend_lines.into_iter().enumerate() {
            let connector = if idx + 1 == spend_count {
                "└─ "
            } else {
                "├─ "
            };
            let account_col = plan_pending.take().unwrap_or("");
            push_detail_row(&mut rows, account_col, connector, line, detail_span);
        }
        if let Some(p) = plan_pending {
            rows.push(RowKind::Data(vec![
                Segment {
                    span: 1,
                    align: Align::Left,
                    cell: Cell::plain(""),
                },
                Segment {
                    span: 1,
                    align: Align::Left,
                    cell: Cell::styled(p, Tone::Dim),
                },
                Segment {
                    span: detail_span,
                    align: Align::Left,
                    cell: Cell::plain(""),
                },
            ]));
        }
        return rows;
    }
    let spend_lines = spend_detail_lines(&account.notes, false);
    let mut rows = Vec::new();
    let mut plan_pending = plan;
    for (index, meter) in meters.iter().enumerate() {
        let has_more_meters = index + 1 < meters.len();
        if index > 0 {
            let account_col = plan_pending.take().unwrap_or("");
            rows.push(meter_table_row(account_col, meter, view, show_approx));
        }
        if let Used::Amount { used, limit, unit } = meter.used {
            let connector = if !has_more_meters && !spend_lines.is_empty() {
                "├─ "
            } else {
                "└─ "
            };
            let account_col = plan_pending.take().unwrap_or("");
            push_detail_row(
                &mut rows,
                account_col,
                connector,
                text::quantity(used, limit.get(), unit),
                detail_span,
            );
        }
    }
    let spend_count = spend_lines.len();
    for (idx, line) in spend_lines.into_iter().enumerate() {
        let connector = if idx + 1 == spend_count {
            "└─ "
        } else {
            "├─ "
        };
        let account_col = plan_pending.take().unwrap_or("");
        push_detail_row(&mut rows, account_col, connector, line, detail_span);
    }
    if let Some(p) = plan_pending {
        rows.push(RowKind::Data(vec![
            Segment {
                span: 1,
                align: Align::Left,
                cell: Cell::plain(""),
            },
            Segment {
                span: 1,
                align: Align::Left,
                cell: Cell::styled(p, Tone::Dim),
            },
            Segment {
                span: detail_span,
                align: Align::Left,
                cell: Cell::plain(""),
            },
        ]));
    }
    rows
}

fn balance_profile_subrow(row: &BalanceRow, show_approx: bool) -> Option<RowKind> {
    let profile_text = text::format_matched_profiles(&row.matched_profiles, 28);
    if profile_text.is_empty() {
        return None;
    }
    let mut sub = vec![
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(""),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::styled(profile_text, Tone::Dim),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(""),
        },
        Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::plain(""),
        },
    ];
    if show_approx {
        sub.push(Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::plain(""),
        });
    }
    sub.extend([
        Segment {
            span: 1,
            align: Align::Right,
            cell: Cell::plain(""),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(""),
        },
        Segment {
            span: 1,
            align: Align::Left,
            cell: Cell::plain(""),
        },
    ]);
    Some(RowKind::Data(sub))
}

fn expand_spanned_widths(widths: &mut [usize], table_rows: &[RowKind]) {
    for row in table_rows {
        let RowKind::Data(segments) = row else {
            continue;
        };
        let mut column = 0;
        for segment in segments {
            let start = column;
            column += segment.span;
            if segment.span <= 1 {
                continue;
            }
            let Some(slice) = widths.get_mut(start..column) else {
                continue;
            };
            let deficit = segment
                .cell
                .width()
                .saturating_sub(render::segment_width(slice));
            if deficit == 0 {
                continue;
            }
            let per = deficit / segment.span;
            let rem = deficit % segment.span;
            for (offset, width) in slice.iter_mut().enumerate() {
                *width += per + usize::from(offset < rem);
            }
        }
    }
}

fn render_balances_table(
    view: &UsageView,
    rows: &[BalanceRow],
    show_approx: bool,
    columns: usize,
) -> Vec<Line> {
    let mut table_rows = build_balances_table_rows(view, rows, show_approx, None);
    let account_floor = if rows.iter().any(|row| row.is_duplicate) {
        SHORT_ID + 3
    } else {
        0
    };
    if show_approx {
        let headers = [
            "Provider", "Account", "Wallet", "Balance", "≈ USD", "In", "Date", "Updated",
        ];
        let aligns = [
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Left,
            Align::Left,
        ];
        let mut widths = render::column_widths(headers, &table_rows);
        expand_spanned_widths(&mut widths, &table_rows);
        let initial_account_width = widths[1];
        let locked = usize::MAX;
        let mins = headers.map(text::width);
        let acct_min = mins[1].max(account_floor);
        for floors in [
            [locked, locked, 10, locked, locked, 6, 10, locked],
            [
                locked,
                12.max(account_floor),
                8,
                locked,
                locked,
                6,
                10,
                locked,
            ],
            [8, 10.max(account_floor), 8, locked, locked, 6, 10, 8],
            [
                mins[0], acct_min, mins[2], mins[3], mins[4], mins[5], mins[6], mins[7],
            ],
            mins,
        ] {
            render::shrink_columns(&mut widths, columns, floors);
        }
        if widths[1] < initial_account_width {
            table_rows = build_balances_table_rows(view, rows, show_approx, Some(widths[1]));
        }
        render::table_rich(headers, aligns, &table_rows, |target| {
            *target = widths;
        })
    } else {
        let headers = [
            "Provider", "Account", "Wallet", "Balance", "In", "Date", "Updated",
        ];
        let aligns = [
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Left,
            Align::Left,
        ];
        let mut widths = render::column_widths(headers, &table_rows);
        expand_spanned_widths(&mut widths, &table_rows);
        let initial_account_width = widths[1];
        let locked = usize::MAX;
        let mins = headers.map(text::width);
        let acct_min = mins[1].max(account_floor);
        for floors in [
            [locked, locked, 10, locked, 6, 10, locked],
            [locked, 12.max(account_floor), 8, locked, 6, 10, locked],
            [8, 10.max(account_floor), 8, locked, 6, 10, 8],
            [
                mins[0], acct_min, mins[2], mins[3], mins[4], mins[5], mins[6],
            ],
            mins,
        ] {
            render::shrink_columns(&mut widths, columns, floors);
        }
        if widths[1] < initial_account_width {
            table_rows = build_balances_table_rows(view, rows, show_approx, Some(widths[1]));
        }
        render::table_rich(headers, aligns, &table_rows, |target| {
            *target = widths;
        })
    }
}

fn is_metered_balance_card(account: &AccountQuota) -> bool {
    !account
        .notes
        .iter()
        .any(|note| matches!(note, Note::Balance { .. }))
        && (!account.meter_trees.is_empty()
            || account
                .notes
                .iter()
                .any(|note| matches!(note, Note::Spend { .. })))
}

pub(super) fn balances_card_lines(view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let rows = active_rows(view);
    if rows.is_empty() {
        return Vec::new();
    }
    let mut by_provider: BTreeMap<&str, Vec<&BalanceRow>> = BTreeMap::new();
    for row in &rows {
        by_provider.entry(&row.provider).or_default().push(row);
    }
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Balances ({})",
        rows.len()
    ))])];
    let columns = ctx.columns().min(MAX_BALANCES_WIDTH);
    for (provider, group_rows) in by_provider {
        lines.push(Line::blank());
        let account_count = group_rows
            .iter()
            .map(|row| row.account_id)
            .collect::<std::collections::HashSet<_>>()
            .len();
        lines.push(card::heading(provider, account_count, &ctx));
        let mut last_account: Option<Uuid> = None;
        for row in group_rows {
            if let Some((_, account)) = view.account(row.account_id)
                && is_metered_balance_card(account)
            {
                if last_account != Some(row.account_id) {
                    last_account = Some(row.account_id);
                    lines.extend(render_account_card(account, view, &ctx, Depth::Summary));
                }
                continue;
            }
            if last_account != Some(row.account_id) {
                last_account = Some(row.account_id);
                push_balance_card_header(&mut lines, row, columns);
            }
            push_balance_card_detail(&mut lines, row, columns);
            for part in &row.parts {
                lines.push(Line::of(render::truncate_spans(
                    vec![Span::plain("      "), Span::dim(part)],
                    columns,
                )));
            }
        }
    }
    lines
}

fn push_balance_card_header(lines: &mut Vec<Line>, row: &BalanceRow, columns: usize) {
    let prefix = Span::plain("  ");
    let prefix_w = prefix.width();
    let right = Span::new(&row.updated, row.updated_tone);
    let right_w = right.width();
    let min_gap = 2;
    let account_spans = if prefix_w + right_w + min_gap < columns {
        render::truncate_account_spans(
            row.account_spans.clone(),
            row.is_duplicate,
            columns - prefix_w - right_w - min_gap,
        )
    } else {
        row.account_spans.clone()
    };
    let mut header = vec![prefix];
    header.extend(account_spans);
    let left_w: usize = header.iter().map(Span::width).sum();
    let gap = columns.saturating_sub(left_w + right_w).max(min_gap);
    header.push(Span::plain(" ".repeat(gap)));
    header.push(right);
    lines.push(Line::of(render::truncate_spans(header, columns)));
    if !row.matched_profiles.is_empty() {
        let profile =
            text::format_matched_profiles(&row.matched_profiles, columns.saturating_sub(4));
        if !profile.is_empty() {
            lines.push(Line::of(vec![Span::plain("    "), Span::dim(profile)]));
        }
    }
}

fn push_balance_card_detail(lines: &mut Vec<Line>, row: &BalanceRow, columns: usize) {
    if row.wallet == "-" && row.balance == "-" && row.in_text == "-" {
        lines.push(Line::of(vec![Span::plain("    "), Span::dim("no balance")]));
        return;
    }
    let has_expiry = row.in_text != "-" || !matches!(row.date_text.as_str(), "no expiry" | "-");
    let mut detail = vec![
        Span::plain("    "),
        Span::plain(&row.wallet),
        Span::plain("  "),
    ];
    detail.extend(row.balance_spans.clone());
    if row.has_approx {
        detail.push(Span::plain(" "));
        detail.push(Span::new(&row.approx_usd, row.approx_tone));
    }
    if has_expiry {
        detail.push(Span::plain("  "));
        detail.push(Span::new(&row.in_text, row.in_tone));
        detail.push(Span::dim(" · "));
        detail.extend(row.date_spans.clone());
    }
    let line = Line::of(detail);
    if line.width() <= columns {
        lines.push(line);
        return;
    }
    let mut line1 = vec![
        Span::plain("    "),
        Span::plain(&row.wallet),
        Span::plain("  "),
    ];
    line1.extend(row.balance_spans.clone());
    if row.has_approx {
        line1.push(Span::plain(" "));
        line1.push(Span::new(&row.approx_usd, row.approx_tone));
    }
    lines.push(Line::of(render::truncate_spans(line1, columns)));
    if has_expiry {
        let mut line = vec![
            Span::plain("    "),
            Span::new(&row.in_text, row.in_tone),
            Span::dim(" · "),
        ];
        line.extend(row.date_spans.clone());
        lines.push(Line::of(line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(wallet: &str) -> BalanceRow {
        BalanceRow {
            provider: "OpenAI API".to_owned(),
            account_id: Uuid::nil(),
            account: String::new(),
            account_spans: Vec::new(),
            is_duplicate: false,
            wallet: wallet.to_owned(),
            balance: String::new(),
            balance_spans: Vec::new(),
            balance_tone: Tone::Plain,
            approx_usd: String::new(),
            approx_tone: Tone::Dim,
            has_approx: false,
            in_text: String::new(),
            in_tone: Tone::Dim,
            date_text: String::new(),
            date_tone: Tone::Dim,
            date_spans: Vec::new(),
            updated: String::new(),
            updated_tone: Tone::Dim,
            expires_at: None,
            next_expires_at: None,
            amount_at_risk_verified: true,
            parts: Vec::new(),
            matched_profiles: Vec::new(),
        }
    }

    #[test]
    fn row_bucket_deduplicates_by_identity_and_raw_key_with_higher_rank_replacement() {
        let low = (false, None, false, None, Reverse(2));
        let middle = (false, None, false, None, Reverse(1));
        let high = (true, Some(20), false, None, Reverse(1));
        let highest = (true, Some(30), false, None, Reverse(0));
        let mut bucket = RowBucket::default();

        merge_row(
            &mut bucket,
            "old".to_owned(),
            (None, "kind".to_owned()),
            low,
            row("old"),
        );
        merge_row(
            &mut bucket,
            "new".to_owned(),
            (None, "kind".to_owned()),
            middle,
            row("new"),
        );
        assert_eq!(bucket.slots.len(), 1);
        assert_eq!(bucket.slots[0].0, "new");
        assert_eq!(bucket.slots[0].3.wallet, "new");
        assert!(!bucket.by_raw.contains_key("old"));
        assert!(
            bucket
                .by_raw
                .get("new")
                .is_some_and(|indices| indices == &[0])
        );

        merge_row(
            &mut bucket,
            "new".to_owned(),
            (Some("wallet".to_owned()), "kind".to_owned()),
            low,
            row("promoted"),
        );
        assert_eq!(bucket.slots.len(), 1);
        assert_eq!(
            bucket.slots[0].1,
            (Some("wallet".to_owned()), "kind".to_owned())
        );
        assert!(!bucket.by_identity.contains_key(&(None, "kind".to_owned())));
        assert_eq!(
            bucket
                .by_identity
                .get(&(Some("wallet".to_owned()), "kind".to_owned())),
            Some(&0)
        );

        merge_row(
            &mut bucket,
            "other".to_owned(),
            (Some("wallet".to_owned()), "kind".to_owned()),
            high,
            row("identity"),
        );
        assert_eq!(bucket.slots.len(), 1);
        assert_eq!(bucket.slots[0].0, "other");
        assert_eq!(bucket.slots[0].3.wallet, "identity");
        assert!(!bucket.by_raw.contains_key("new"));
        assert!(
            bucket
                .by_raw
                .get("other")
                .is_some_and(|indices| indices == &[0])
        );

        merge_row(
            &mut bucket,
            "other".to_owned(),
            (Some("different".to_owned()), "kind".to_owned()),
            highest,
            row("distinct"),
        );
        assert_eq!(bucket.slots.len(), 2);
        assert!(
            bucket
                .by_raw
                .get("other")
                .is_some_and(|indices| indices == &[0, 1])
        );
        assert_eq!(
            bucket
                .by_identity
                .get(&(Some("different".to_owned()), "kind".to_owned())),
            Some(&1)
        );
        assert_eq!(bucket.slots[0].3.wallet, "identity");

        merge_row(
            &mut bucket,
            "other".to_owned(),
            (None, "otherKind".to_owned()),
            highest,
            row("fallback"),
        );
        assert_eq!(bucket.slots.len(), 2);
        assert_eq!(bucket.slots[0].0, "other");
        assert_eq!(bucket.slots[0].3.wallet, "fallback");
        assert!(
            bucket
                .by_raw
                .get("other")
                .is_some_and(|indices| indices == &[0, 1])
        );
    }
}
