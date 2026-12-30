// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;
use std::collections::VecDeque;

use jackin_core::Timestamp;

use super::card;
use super::model::{
    AccountQuota, Attention, Currency, Meter, Note, ProviderGroup, SHORT_ID, Unit, UsageView, Used,
    short_id,
};
use super::render::{self, Align, Cell, Ctx, Line, RowKind, Segment, Span, Tone};
use super::text::{self, DeadlineKind, IdForm, Part};
use super::{expected, resets};
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

pub const ACCOUNTS_TABLE_MIN_WIDTH: u16 = 120;

const MAX_ACCOUNTS_WIDTH: usize = 140;
const USAGE_WIDTH: usize = 13;
const UPDATED_WIDTH: usize = 13;
const HINT_WIDTH: usize = 14;
const HEADERS: [&str; 7] = [
    "Provider", "Account", "Meter", "Usage", "In", "Date", "Updated",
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

struct AccountBlock<'a> {
    first_in_group: bool,
    group: &'a ProviderGroup,
    account: &'a AccountQuota,
}

enum Content<'a> {
    Meter(&'a Meter, Option<String>),
    ResetBucket {
        kind: &'a str,
        queued: bool,
        expires_at: Timestamp,
        remaining: u128,
    },
    InlineBalance {
        label: &'a str,
        amount: f64,
        unit: Unit,
        approx: Option<(f64, Currency)>,
        expires_at: Option<Timestamp>,
        next_expires_at: Option<Timestamp>,
    },
    Note(&'a Note),
    Wide(Vec<Part>),
}

pub(super) fn is_subscription_extra_balance(key: &str) -> bool {
    key == "credits" || key == "payAsYouGo" || key == "booster" || key.ends_with("/booster")
}

#[derive(Clone, Copy)]
enum Branch {
    Main,
    Child { last: bool },
    Quantity { parent_last: bool },
}

impl Branch {
    fn connector(self) -> &'static str {
        match self {
            Self::Main => "",
            Self::Child { last: false } => "├─ ",
            Self::Child { last: true } => "└─ ",
            Self::Quantity { parent_last: false } => "│  └─ ",
            Self::Quantity { parent_last: true } => "   └─ ",
        }
    }

    fn hanging(self) -> &'static str {
        match self {
            Self::Child { last: false } | Self::Quantity { parent_last: false } => "│    ",
            _ => "     ",
        }
    }
}

struct Geometry {
    widths: [usize; 7],
}

impl Geometry {
    fn room(&self, columns: std::ops::Range<usize>) -> usize {
        render::segment_width(&self.widths[columns])
    }
}

pub fn accounts_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    if ctx.width < ACCOUNTS_TABLE_MIN_WIDTH {
        return Vec::new();
    }
    let blocks: Vec<_> = view
        .groups
        .iter()
        .flat_map(|group| {
            group
                .accounts
                .iter()
                .filter(|account| account.is_subscription_account(group.provider))
                .enumerate()
                .map(|(index, account)| AccountBlock {
                    first_in_group: index == 0,
                    group,
                    account,
                })
        })
        .collect();
    if blocks.is_empty() {
        return Vec::new();
    }

    let mut widths = render::column_widths(HEADERS, &table_rows(&blocks, view, None));
    let columns = ctx.columns().min(MAX_ACCOUNTS_WIDTH);
    let rolled_times = blocks
        .iter()
        .flat_map(|block| block.account.meters())
        .filter_map(|meter| {
            let at = meter.resets_at.filter(|_| meter.rolled_over)?;
            Some(rolled_times(meter, at, view))
        });
    let (full, short) = rolled_times.fold((0, 0), |(full_max, short_max), (full, short)| {
        (
            full_max.max(text::width(&full)),
            short_max.max(text::width(&short)),
        )
    });
    let account_floor = if blocks.iter().any(|block| block.account.is_duplicate()) {
        SHORT_ID + 3
    } else {
        text::width(HEADERS[1])
    };
    let mark_width = blocks
        .iter()
        .flat_map(|block| {
            block
                .account
                .meters()
                .filter_map(move |meter| expected::meter_mark(view, block.account, meter))
        })
        .map(|mark| text::width(&mark))
        .max()
        .unwrap_or_default();
    shrink(&mut widths, columns, account_floor, full, short, mark_width);
    let command_width = blocks
        .iter()
        .flat_map(|block| block.alerts(view, false, ""))
        .flatten()
        .map(|part| part.atom_width())
        .max()
        .unwrap_or(0);
    if command_width > 0 {
        reserve_command_room(
            &mut widths,
            columns,
            account_floor,
            command_width + text::width("     "),
        );
    }

    let geometry = Geometry { widths };
    let rows = table_rows(&blocks, view, Some(&geometry));
    let heading = format!("Subscriptions ({})", blocks.len());
    let mut lines = vec![Line::of(vec![Span::strong(heading)])];
    lines.extend(render::table_rich(HEADERS, ALIGNS, &rows, |widths| {
        *widths = geometry.widths;
    }));
    lines
}

fn table_rows(
    blocks: &[AccountBlock<'_>],
    view: &UsageView,
    geometry: Option<&Geometry>,
) -> Vec<RowKind> {
    let mut rows = Vec::new();
    for block in blocks {
        if block.first_in_group && !rows.is_empty() {
            rows.push(RowKind::Divider);
        }
        block.push_rows(&mut rows, view, geometry);
    }
    rows
}

fn shrink(
    widths: &mut [usize; 7],
    columns: usize,
    account_floor: usize,
    full: usize,
    short: usize,
    mark_width: usize,
) {
    widths[3] = widths[3].max(USAGE_WIDTH);
    let mut minimums = HEADERS.map(text::width);
    minimums[1] = account_floor;
    minimums[3] = USAGE_WIDTH;
    minimums[5] = minimums[5].max(mark_width.min(HINT_WIDTH));
    if short > 0 {
        minimums[4] = 6;
        minimums[5] = minimums[5].max(short.saturating_sub(minimums[4] + 3));
        widths[4] = widths[4].max(minimums[4]);
        widths[5] = widths[5]
            .max(full.saturating_sub(widths[4] + 3))
            .max(minimums[5]);
    }
    let locked = usize::MAX;
    for floors in [
        [15, 20, locked, locked, locked, 14, locked],
        [13, 16, locked, locked, locked, 12, locked],
        [10, 12, locked, locked, locked, 10, locked],
        [locked, locked, 15, locked, locked, locked, locked],
        [locked, locked, 12, locked, locked, locked, locked],
        [locked, locked, locked, locked, locked, locked, 11],
        [locked, locked, locked, locked, locked, locked, 8],
        [locked, locked, locked, locked, 7, locked, locked],
        [locked, locked, locked, locked, 6, locked, locked],
        [locked, locked, locked, USAGE_WIDTH, locked, locked, locked],
        minimums,
    ] {
        let floors = std::array::from_fn(|column| floors[column].max(minimums[column]));
        render::shrink_columns(widths, columns, floors);
    }
}

fn reserve_command_room(
    widths: &mut [usize; 7],
    columns: usize,
    account_floor: usize,
    needed: usize,
) {
    let missing = needed.saturating_sub(render::segment_width(&widths[2..]));
    if missing > 0 {
        let locked = usize::MAX;
        render::shrink_columns(
            widths,
            columns - missing,
            [
                text::width(HEADERS[0]),
                account_floor,
                locked,
                locked,
                locked,
                locked,
                locked,
            ],
        );
        widths[2] += missing;
    }
}

fn collect_inline_notes(
    account: &AccountQuota,
    now: Timestamp,
    utc_offset_secs: i32,
) -> Vec<Content<'_>> {
    let mut inline_notes = Vec::new();
    let mut seen_resets = false;
    for note in &account.notes {
        match note {
            Note::Resets(_) => {
                if !seen_resets {
                    seen_resets = true;
                    for ((kind, queued, expires_at), remaining) in
                        resets::reset_buckets(account, now)
                    {
                        inline_notes.push(Content::ResetBucket {
                            kind,
                            queued,
                            expires_at,
                            remaining,
                        });
                    }
                }
            }
            Note::Balance {
                key,
                label,
                amount,
                unit,
                approx,
                expires_at,
                next_expires_at,
                observed,
                amount_at_risk_verified,
                ..
            } => {
                if !is_subscription_extra_balance(key)
                    || (*amount_at_risk_verified && expires_at.is_some_and(|at| at <= now))
                {
                    continue;
                }
                if let Some(age) = super::balances::stale_age(*observed, account, now) {
                    let mut parts = vec![Part::new(
                        format!(
                            "{label} {} · stale {}",
                            text::amount(*amount, *unit),
                            text::rel(age)
                        ),
                        Tone::Warn,
                    )];
                    if let Some(at) = expires_at {
                        parts.push(Part::new(
                            format!(
                                " · {}",
                                super::balances::expiry_phrase(
                                    *at,
                                    *next_expires_at,
                                    now,
                                    utc_offset_secs
                                )
                            ),
                            Tone::Dim,
                        ));
                    }
                    if let Some((value, currency)) = approx {
                        parts.push(Part::new(
                            format!(" · ≈ {}", text::money(*value, *currency)),
                            Tone::Dim,
                        ));
                    }
                    inline_notes.push(Content::Wide(parts));
                    continue;
                }
                inline_notes.push(Content::InlineBalance {
                    label,
                    amount: *amount,
                    unit: *unit,
                    approx: *approx,
                    expires_at: *expires_at,
                    next_expires_at: *next_expires_at,
                });
            }
            _ => inline_notes.push(Content::Note(note)),
        }
    }
    inline_notes
}

fn account_sub_cells(account: &AccountQuota, geometry: Option<&Geometry>) -> VecDeque<Cell> {
    let mut cells = VecDeque::new();
    if let Some(plan) = account.plan.as_deref().filter(|p| !p.trim().is_empty()) {
        cells.push_back(Cell::styled(single_line(plan), Tone::Dim));
    }
    if !account.matched_profiles.is_empty() {
        let max_w = geometry.map_or(usize::MAX, |g| g.widths[1]);
        let formatted = text::format_matched_profiles(&account.matched_profiles, max_w);
        if !formatted.is_empty() {
            cells.push_back(Cell::styled(formatted, Tone::Dim));
        }
    }
    cells
}

#[expect(clippy::too_many_arguments, reason = "table row builder context")]
fn push_unmetered_rows(
    rows: &mut Vec<RowKind>,
    provider_cell: Segment,
    label: Cell,
    updated_cell: Cell,
    first_note: bool,
    failed_only: bool,
    summary: &str,
    inline_notes: Vec<Content<'_>>,
    alerts: Vec<Vec<Part>>,
    next_account_cell: &mut impl FnMut() -> Cell,
    view: &UsageView,
    geometry: Option<&Geometry>,
) {
    let mut tail = inline_notes;
    tail.extend(alerts.into_iter().map(Content::Wide));
    let first = if first_note && !matches!(tail.first(), Some(Content::Wide(_))) {
        Some(tail.remove(0))
    } else {
        None
    };
    match first {
        Some(Content::Note(note)) => {
            let mut dummy = None;
            push_note_rows(
                rows,
                [provider_cell, single(label)],
                note,
                Branch::Main,
                Some(updated_cell),
                &mut dummy,
                (view, geometry),
            );
        }
        Some(Content::ResetBucket {
            kind,
            queued,
            expires_at,
            remaining,
        }) => {
            let mut root = vec![provider_cell, single(label)];
            root.extend(reset_bucket_cells(
                kind,
                queued,
                expires_at,
                remaining,
                Branch::Main,
                view,
            ));
            root.push(single(updated_cell));
            rows.push(RowKind::Data(root));
        }
        Some(Content::InlineBalance {
            label: bal_label,
            amount,
            unit,
            approx,
            expires_at,
            next_expires_at,
        }) => {
            let mut root = vec![provider_cell, single(label)];
            root.extend(inline_balance_cells(
                bal_label,
                amount,
                unit,
                expires_at,
                next_expires_at,
                Branch::Main,
                view,
            ));
            root.push(single(updated_cell));
            rows.push(RowKind::Data(root));
            if let Some((usd, Currency::USD)) = approx {
                let part = Part::new(format!("≈ {}", text::money(usd, Currency::USD)), Tone::Dim);
                push_wide(
                    rows,
                    next_account_cell(),
                    Branch::Quantity {
                        parent_last: tail.is_empty(),
                    },
                    &[part],
                    geometry,
                );
            }
        }
        _ => {
            let mut root = vec![provider_cell, single(label)];
            if failed_only {
                root.extend([
                    single(Cell::styled("! refresh failed", Tone::Crit)),
                    segment(3, Align::Left, Cell::styled(summary, Tone::Crit)),
                ]);
            } else {
                root.extend([
                    single(Cell::plain("")),
                    segment(3, Align::Left, Cell::plain("")),
                ]);
            }
            root.push(single(updated_cell));
            rows.push(RowKind::Data(root));
        }
    }
    push_children_list(rows, next_account_cell, tail, view, geometry);
}

impl AccountBlock<'_> {
    fn push_rows(&self, rows: &mut Vec<RowKind>, view: &UsageView, geometry: Option<&Geometry>) {
        let account = self.account;
        let has_meters = !account.meter_trees.is_empty();
        let inline_notes = collect_inline_notes(account, view.now, view.utc_offset_secs);
        let first_note = !has_meters && !inline_notes.is_empty();
        let failure = match &account.outcome {
            LastOutcome::Failed { message, .. } if !has_meters && !first_note => {
                Some(single_line(message))
            }
            _ => None,
        };
        let failed_only = failure.is_some();
        let (summary, remaining) = failure
            .as_deref()
            .map_or(("", ""), |message| failure_summary(message, geometry));

        let mut account_sub_cells = account_sub_cells(account, geometry);
        let mut next_account_cell = || {
            account_sub_cells
                .pop_front()
                .unwrap_or_else(|| Cell::plain(""))
        };

        let mut label = Cell::from_spans(text::account_identity_spans(self.group, account));
        if let Some(geometry) = geometry {
            label = Cell::from_spans(render::truncate_account_spans(
                label.spans,
                account.is_duplicate(),
                geometry.widths[1],
            ));
        }

        let provider = if self.first_in_group {
            single_line(self.group.name)
        } else {
            Cow::Borrowed("")
        };
        let provider_cell = single(Cell::plain(provider));
        let updated_cell = if failed_only {
            Cell::styled("failed", Tone::Crit)
        } else {
            updated(account, view.now)
        };

        let alerts: Vec<Vec<Part>> = self.alerts(view, failed_only, remaining);
        if has_meters {
            push_meter_tree_rows(
                account,
                rows,
                provider_cell,
                label,
                updated_cell,
                inline_notes,
                &alerts,
                &mut next_account_cell,
                view,
                geometry,
            );
        } else {
            push_unmetered_rows(
                rows,
                provider_cell,
                label,
                updated_cell,
                first_note,
                failed_only,
                summary,
                inline_notes,
                alerts,
                &mut next_account_cell,
                view,
                geometry,
            );
        }

        while let Some(extra_acc) = account_sub_cells.pop_front() {
            rows.push(RowKind::Data(vec![
                single(Cell::plain("")),
                single(extra_acc),
                single(Cell::plain("")),
                segment(3, Align::Left, Cell::plain("")),
                single(Cell::plain("")),
            ]));
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "table row builder context")]
fn push_meter_tree_rows<'a>(
    account: &'a AccountQuota,
    rows: &mut Vec<RowKind>,
    provider_cell: Segment,
    label: Cell,
    updated_cell: Cell,
    mut inline_notes: Vec<Content<'a>>,
    alerts: &[Vec<Part>],
    next_account_cell: &mut impl FnMut() -> Cell,
    view: &UsageView,
    geometry: Option<&Geometry>,
) {
    let tree_count = account.meter_trees.len();
    let multi_tree = tree_count > 1;
    for (tree_idx, tree) in account.meter_trees.iter().enumerate() {
        let is_first_row = tree_idx == 0;
        let is_last_tree = tree_idx + 1 == tree_count;
        let mut tree_children: Vec<Content<'_>> = tree
            .children
            .iter()
            .map(|meter| Content::Meter(meter, expected::meter_mark(view, account, meter)))
            .collect();
        if is_last_tree {
            tree_children.append(&mut inline_notes);
        }
        if is_last_tree && !multi_tree {
            tree_children.extend(alerts.iter().cloned().map(Content::Wide));
        }
        let mut root = if is_first_row {
            vec![provider_cell.clone(), single(label.clone())]
        } else {
            vec![single(Cell::plain("")), single(next_account_cell())]
        };
        root.extend(meter_cells(&tree.root, Branch::Main, view, geometry, true));
        root.push(single(if is_first_row {
            updated_cell.clone()
        } else {
            Cell::plain("")
        }));
        rows.push(RowKind::Data(root));
        if let Some(mark) = expected::meter_mark(view, account, &tree.root) {
            push_meter_mark(rows, next_account_cell, &mark, geometry);
        }
        if let Some(part) = quantity(&tree.root) {
            push_wide(
                rows,
                next_account_cell(),
                Branch::Quantity {
                    parent_last: tree_children.is_empty(),
                },
                &[part],
                geometry,
            );
        }
        push_children_list(rows, next_account_cell, tree_children, view, geometry);
    }
    if multi_tree {
        for alert in alerts {
            push_wide(rows, next_account_cell(), Branch::Main, alert, geometry);
        }
    }
}

impl AccountBlock<'_> {
    fn alerts(&self, view: &UsageView, failed_only: bool, remaining: &str) -> Vec<Vec<Part>> {
        let account = self.account;
        let mut alerts = Vec::new();
        if let LastOutcome::Failed {
            message, retry_at, ..
        } = &account.outcome
        {
            let mut parts = Vec::new();
            if !failed_only {
                parts.push(Part::new(
                    format!(
                        "{}: {}",
                        text::failure_prefix(account),
                        single_line(message)
                    ),
                    Tone::Crit,
                ));
            } else if !remaining.is_empty() {
                parts.push(Part::new(remaining, Tone::Crit));
            }
            if let Some(command) = text::failure_recovery_command(account, IdForm::Hyphenated) {
                parts.push(run_command(&command));
            } else if let Some(at) = retry_at {
                parts.push(card::failure_followup(account, view, *at));
            }
            if !parts.is_empty() {
                alerts.push(parts);
            }
        } else if matches!(account.outcome, LastOutcome::Ok)
            && account.acquisition == AcquisitionMode::BrowserCapture
            && matches!(
                account.freshness,
                FreshnessState::Stale { .. }
                    | FreshnessState::PastReset { .. }
                    | FreshnessState::NeverRead
            )
        {
            let command = format!(
                "run: {}",
                text::capture_command(account.id, IdForm::Hyphenated)
            );
            alerts.push(text::split_atomic(
                &text::capture_note(account.id, account.fetched_at(), view.now),
                Tone::Dim,
                &[command],
            ));
        }
        let remove = view.attention.iter().any(|attention| {
            matches!(attention, Attention::Duplicate { remove, .. } if *remove == account.id)
        });
        for (index, other) in account.duplicates.iter().enumerate() {
            let mut parts = vec![Part::new(
                format!(
                    "! also connected as #{} (same provider and label)",
                    short_id(*other)
                ),
                Tone::Warn,
            )];
            if remove && index == 0 {
                let command = text::remove_command(account.id, IdForm::Hyphenated);
                parts.push(run_command(&command));
            }
            alerts.push(parts);
        }
        alerts
    }
}

fn run_command(command: &str) -> Part {
    let label = format!("run: {command}");
    Part::new(&label, Tone::Plain).atom(label)
}

fn single_line(text: &str) -> Cow<'_, str> {
    if text
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        Cow::Owned(jackin_core::plain(text))
    } else {
        Cow::Borrowed(text)
    }
}

fn failure_summary<'a>(message: &'a str, geometry: Option<&Geometry>) -> (&'a str, &'a str) {
    let Some(room) = geometry.map(|geometry| geometry.room(3..6)) else {
        return (message, "");
    };
    if text::width(message) <= room {
        return (message, "");
    }
    let end = text::fitting_prefix(message, room);
    let first = &message[..end];
    let split = first
        .rfind(char::is_whitespace)
        .filter(|space| *space > 0)
        .unwrap_or(end);
    (message[..split].trim_end(), message[split..].trim_start())
}

fn push_children_list(
    rows: &mut Vec<RowKind>,
    next_account_cell: &mut impl FnMut() -> Cell,
    children: Vec<Content<'_>>,
    view: &UsageView,
    geometry: Option<&Geometry>,
) {
    let count = children.len();
    for (index, child) in children.into_iter().enumerate() {
        let last = index + 1 == count;
        let branch = Branch::Child { last };
        let account_cell = next_account_cell();
        match child {
            Content::Meter(meter, mark) => {
                push_child(
                    rows,
                    account_cell,
                    meter_cells(meter, branch, view, geometry, false),
                );
                if let Some(mark) = mark {
                    push_meter_mark(rows, next_account_cell, &mark, geometry);
                }
                if let Some(part) = quantity(meter) {
                    push_wide(
                        rows,
                        next_account_cell(),
                        Branch::Quantity { parent_last: last },
                        &[part],
                        geometry,
                    );
                }
            }
            Content::ResetBucket {
                kind,
                queued,
                expires_at,
                remaining,
            } => {
                push_child(
                    rows,
                    account_cell,
                    reset_bucket_cells(kind, queued, expires_at, remaining, branch, view),
                );
            }
            Content::InlineBalance {
                label,
                amount,
                unit,
                approx,
                expires_at,
                next_expires_at,
            } => {
                let mut cells = inline_balance_cells(
                    label,
                    amount,
                    unit,
                    expires_at,
                    next_expires_at,
                    branch,
                    view,
                );
                cells.push(single(Cell::plain("")));
                push_child(rows, account_cell, cells);
                if let Some((usd, Currency::USD)) = approx {
                    let part =
                        Part::new(format!("≈ {}", text::money(usd, Currency::USD)), Tone::Dim);
                    push_wide(
                        rows,
                        next_account_cell(),
                        Branch::Quantity { parent_last: last },
                        &[part],
                        geometry,
                    );
                }
            }
            Content::Note(note) => {
                push_note_rows(
                    rows,
                    [single(Cell::plain("")), single(account_cell)],
                    note,
                    branch,
                    None,
                    &mut None,
                    (view, geometry),
                );
            }
            Content::Wide(parts) => push_wide(rows, account_cell, branch, &parts, geometry),
        }
    }
}

fn reset_bucket_cells(
    kind: &str,
    queued: bool,
    expires_at: Timestamp,
    remaining: u128,
    branch: Branch,
    view: &UsageView,
) -> Vec<Segment> {
    let label = format!("{} reset", resets::kind_label(kind));
    let seconds = expires_at.0.saturating_sub(view.now.0);
    let (status_text, status_tone) = if queued {
        (format!("{remaining} queued"), Tone::Dim)
    } else {
        let tone = if seconds <= 3 * text::DAY {
            text::deadline_tone(seconds)
        } else {
            Tone::Plain
        };
        (format!("{remaining} ready"), tone)
    };
    let (in_cell, date_cell) = text::deadline_cells(
        Some(expires_at),
        view.now,
        view.utc_offset_secs,
        DeadlineKind::Reset { queued },
    );
    let mut cells = vec![
        single(Cell::from_spans(vec![
            Span::dim(branch.connector()),
            Span::plain(label),
        ])),
        single(Cell::styled(status_text, status_tone)),
        segment(1, Align::Right, in_cell),
        single(date_cell),
    ];
    if !matches!(branch, Branch::Main) {
        cells.push(single(Cell::plain("")));
    }
    cells
}

fn inline_balance_cells(
    label: &str,
    amount: f64,
    unit: Unit,
    expires_at: Option<Timestamp>,
    next_expires_at: Option<Timestamp>,
    branch: Branch,
    view: &UsageView,
) -> Vec<Segment> {
    let usage_cell = match unit {
        Unit::Credits => Cell::from_spans(vec![
            Span::plain(text::number(amount)),
            Span::dim(" credits"),
        ]),
        _ => Cell::plain(text::amount(amount, unit)),
    };
    let (in_cell, mut date_cell) = text::deadline_cells(
        expires_at,
        view.now,
        view.utc_offset_secs,
        DeadlineKind::Balance,
    );
    if let Some(next) = next_expires_at {
        date_cell.spans.push(Span::dim(format!(
            " · next {}",
            text::date(next, view.now, view.utc_offset_secs)
        )));
    }
    vec![
        single(Cell::from_spans(vec![
            Span::dim(branch.connector()),
            Span::plain(single_line(label)),
        ])),
        single(usage_cell),
        segment(1, Align::Right, in_cell),
        single(date_cell),
    ]
}

fn push_meter_mark(
    rows: &mut Vec<RowKind>,
    next_account_cell: &mut impl FnMut() -> Cell,
    mark: &str,
    geometry: Option<&Geometry>,
) {
    let width = geometry.map_or(usize::MAX, |geometry| geometry.widths[5]);
    for line in text::wrap_hanging(Vec::new(), "", &[Part::new(mark, Tone::Warn)], width) {
        push_child(
            rows,
            next_account_cell(),
            [
                segment(3, Align::Left, Cell::plain("")),
                single(Cell::from_spans(line.0)),
                single(Cell::plain("")),
            ],
        );
    }
}

fn meter_cells(
    meter: &Meter,
    branch: Branch,
    view: &UsageView,
    geometry: Option<&Geometry>,
    is_root: bool,
) -> Vec<Segment> {
    let mut cells = vec![single(Cell::from_spans(vec![
        Span::dim(branch.connector()),
        Span::plain(single_line(&meter.name)),
    ]))];
    let fraction = meter.fraction();
    let percent = text::percent(fraction);
    let spans = if meter.rolled_over {
        vec![
            Span::dim(text::track()),
            Span::plain(" "),
            Span::dim("   -"),
        ]
    } else {
        let tone = text::tone_for(fraction, view.warn_at, view.critical_at);
        let (filled, free) = text::bar(fraction);
        let percent_tone = if tone == Tone::Ok { Tone::Plain } else { tone };
        vec![
            Span::new(filled, tone),
            Span::dim(free),
            Span::plain(" "),
            Span::new(format!("{percent:>4}"), percent_tone),
        ]
    };
    cells.push(single(Cell::from_spans(spans)));
    if let Some(at) = meter.resets_at.filter(|_| meter.rolled_over) {
        let (full, short) = rolled_times(meter, at, view);
        let timing = if geometry.is_some_and(|geometry| text::width(&full) > geometry.room(4..6)) {
            short
        } else {
            full
        };
        cells.push(segment(2, Align::Left, Cell::styled(timing, Tone::Dim)));
    } else {
        let (when, date) = text::deadline_cells(
            meter.resets_at,
            view.now,
            view.utc_offset_secs,
            DeadlineKind::Meter,
        );
        cells.extend([segment(1, Align::Right, when), single(date)]);
    }
    if !is_root {
        cells.push(single(Cell::plain("")));
    }
    cells
}

fn rolled_times(meter: &Meter, at: Timestamp, view: &UsageView) -> (String, String) {
    let age = text::rel(view.now.0.saturating_sub(at.0));
    let clock = text::clock(at, view.now, view.utc_offset_secs);
    let percent = text::percent(meter.fraction());
    (
        format!("{age} ago · {clock} · was {percent}"),
        format!("{age} ago · was {percent}"),
    )
}

fn push_note_rows(
    rows: &mut Vec<RowKind>,
    leading: [Segment; 2],
    note: &Note,
    branch: Branch,
    trailing: Option<Cell>,
    moved: &mut Option<Cell>,
    render_ctx: (&UsageView, Option<&Geometry>),
) {
    let (view, geometry) = render_ctx;
    let (label, parts) = card::note_parts(note, view);
    let span = if trailing.is_some() { 3 } else { 4 };
    let wrapped = match geometry {
        Some(geometry) => {
            let wrapped_parts: Vec<_> = parts
                .into_iter()
                .map(|part| Part::new(single_line(&part), Tone::Plain))
                .collect();
            text::wrap(Vec::new(), 0, &wrapped_parts, geometry.room(3..3 + span))
        }
        None => vec![Line::of(vec![Span::plain(single_line(&parts.join(" · ")))])],
    };
    let mut lines = wrapped.into_iter();
    let first = lines.next().unwrap_or_default();
    let [provider, account] = leading;
    let mut first_row = vec![
        provider,
        account,
        single(Cell::from_spans(vec![
            Span::dim(branch.connector()),
            Span::plain(single_line(&label)),
        ])),
        segment(span, Align::Left, Cell::from_spans(first.0)),
    ];
    if let Some(updated) = trailing.as_ref() {
        first_row.push(single(updated.clone()));
    }
    rows.push(RowKind::Data(first_row));
    for line in lines {
        let account_cell = moved.take().unwrap_or_else(|| Cell::plain(""));
        let mut row = vec![
            single(Cell::plain("")),
            single(account_cell),
            single(Cell::plain("")),
            segment(span, Align::Left, Cell::from_spans(line.0)),
        ];
        if trailing.is_some() {
            row.push(single(Cell::plain("")));
        }
        rows.push(RowKind::Data(row));
    }
}

fn quantity(meter: &Meter) -> Option<Part> {
    match &meter.used {
        Used::Amount { used, limit, unit } => Some(Part::new(
            text::quantity(*used, limit.get(), *unit),
            Tone::Dim,
        )),
        Used::Fraction(_) => None,
    }
}

pub(super) fn updated(account: &AccountQuota, now: Timestamp) -> Cell {
    let seconds = account.age(now);
    let age = seconds.map(text::rel);
    let age_text = |prefix: &str, suffix: &str| {
        let age = age.as_deref().unwrap_or_default();
        let room = UPDATED_WIDTH - (prefix.len() + suffix.len());
        let age = if text::width(age) > room {
            age.split_whitespace().next().unwrap_or_default()
        } else {
            age
        };
        format!("{prefix}{}{suffix}", text::truncate(age, room))
    };
    let (label, tone) = if matches!(account.outcome, LastOutcome::Failed { .. }) {
        (
            if age.is_none() {
                "failed".to_owned()
            } else {
                age_text("failed ", "")
            },
            Tone::Crit,
        )
    } else {
        let stale_tone = if seconds.is_some_and(|age| age > 3600) {
            Tone::Warn
        } else {
            Tone::Dim
        };
        match (account.acquisition, account.freshness) {
            (AcquisitionMode::BrowserCapture, FreshnessState::NeverRead) => {
                ("browser never".to_owned(), Tone::Dim)
            }
            (_, FreshnessState::NeverRead) => ("waiting".to_owned(), Tone::Dim),
            (AcquisitionMode::BrowserCapture, FreshnessState::Fresh { .. }) => {
                (age_text("browser ", ""), Tone::Dim)
            }
            (AcquisitionMode::BrowserCapture, _) => ("browser stale".to_owned(), Tone::Warn),
            (AcquisitionMode::PushStatusLine, FreshnessState::Fresh { .. }) => {
                (age_text("hook ", ""), Tone::Dim)
            }
            (AcquisitionMode::PushStatusLine, _) => (age_text("hook ", ""), stale_tone),
            (AcquisitionMode::PolledApi, FreshnessState::Fresh { .. }) => {
                (age_text("", " ago"), Tone::Dim)
            }
            (AcquisitionMode::PolledApi, FreshnessState::Stale { .. }) => {
                (age_text("stale ", ""), stale_tone)
            }
            (AcquisitionMode::PolledApi, FreshnessState::PastReset { .. }) => {
                (age_text("reset ", ""), stale_tone)
            }
        }
    };
    Cell::styled(label, tone)
}

fn push_wide(
    rows: &mut Vec<RowKind>,
    account: Cell,
    branch: Branch,
    parts: &[Part],
    geometry: Option<&Geometry>,
) {
    let columns = geometry.map_or(usize::MAX, |geometry| geometry.room(2..7));
    let lines = text::wrap_hanging(
        vec![Span::dim(branch.connector())],
        branch.hanging(),
        parts,
        columns,
    );
    let mut account = Some(account);
    for line in lines {
        push_child(
            rows,
            account.take().unwrap_or_else(|| Cell::plain("")),
            [segment(5, Align::Left, Cell::from_spans(line.0))],
        );
    }
}

fn push_child(rows: &mut Vec<RowKind>, account: Cell, tail: impl IntoIterator<Item = Segment>) {
    let mut cells = vec![single(Cell::plain("")), single(account)];
    cells.extend(tail);
    rows.push(RowKind::Data(cells));
}

fn single(cell: Cell) -> Segment {
    segment(1, Align::Left, cell)
}

fn segment(span: usize, align: Align, cell: Cell) -> Segment {
    Segment { span, align, cell }
}
