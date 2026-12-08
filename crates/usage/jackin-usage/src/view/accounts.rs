// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;

use jackin_core::Timestamp;

use super::card;
use super::model::{
    AccountQuota, Attention, Meter, Note, ProviderGroup, SHORT_ID, UsageView, Used, short_id,
};
use super::render::{self, Align, Cell, Ctx, Line, RowKind, Segment, Span, Tone};
use super::text::{self, IdForm, Part};
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

pub const ACCOUNTS_TABLE_MIN_WIDTH: u16 = 120;

const MAX_ACCOUNTS_WIDTH: usize = 140;
const USAGE_WIDTH: usize = 13;
const UPDATED_WIDTH: usize = 13;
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
    Meter(&'a Meter),
    Note(&'a Note),
    Wide(Vec<Part>),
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
                .filter(|account| !account.is_balance_only() || !account.is_healthy_live())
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
    shrink(&mut widths, columns, account_floor, full, short);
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
    let visible = blocks.len();
    let total = view.account_count();
    let heading = if visible == total {
        format!("Accounts ({visible})")
    } else {
        format!("Accounts ({visible} of {total})")
    };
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
) {
    widths[3] = USAGE_WIDTH;
    let mut minimums = HEADERS.map(text::width);
    minimums[1] = account_floor;
    minimums[3] = USAGE_WIDTH;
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

impl AccountBlock<'_> {
    fn push_rows(&self, rows: &mut Vec<RowKind>, view: &UsageView, geometry: Option<&Geometry>) {
        let account = self.account;
        let note = account.notes.first().filter(|_| account.main.is_none());
        let failure = match &account.outcome {
            LastOutcome::Failed { message, .. } if account.main.is_none() && note.is_none() => {
                Some(single_line(message))
            }
            _ => None,
        };
        let failed_only = failure.is_some();
        let (summary, remaining) = failure
            .as_deref()
            .map_or(("", ""), |message| failure_summary(message, geometry));

        let mut children = Vec::new();
        if let Some(part) = account.main.as_ref().and_then(quantity) {
            children.push(Content::Wide(vec![part]));
        }
        children.extend(account.secondary.iter().map(Content::Meter));
        children.extend(
            account
                .notes
                .iter()
                .skip(usize::from(note.is_some()))
                .map(Content::Note),
        );
        children.extend(
            self.alerts(view, failed_only, remaining)
                .into_iter()
                .map(Content::Wide),
        );

        let display_label =
            text::compact_account_label(self.group.provider, self.group.name, &account.label);
        let mut label = Cell::styled(single_line(&display_label), Tone::Strong);
        if account.is_duplicate() {
            label
                .spans
                .push(Span::dim(format!(" #{}", account.short())));
        }
        let primary_width = label.width();
        if let Some(geometry) = geometry
            && let [name, short] = label.spans.as_mut_slice()
        {
            name.text =
                text::truncate(&name.text, geometry.widths[1].saturating_sub(short.width()));
        }
        let mut moved = None;
        if let Some(subtitle) = card::account_subtitle(Some(self.group.provider), account) {
            let subtitle = single_line(&subtitle);
            if !children.is_empty()
                && geometry.is_some_and(|geometry| {
                    primary_width + 3 + text::width(&subtitle) > geometry.widths[1]
                })
            {
                moved = Some(Cell::styled(format!("  · {subtitle}"), Tone::Dim));
            } else {
                label.spans.push(Span::dim(format!(" · {subtitle}")));
            }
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
        if let Some(note) = note {
            push_note_rows(
                rows,
                [provider_cell, single(label)],
                note,
                Branch::Main,
                Some(updated_cell),
                &mut moved,
                (view, geometry),
            );
        } else {
            let mut root = vec![provider_cell, single(label)];
            if let Some(meter) = &account.main {
                root.extend(meter_cells(meter, Branch::Main, view, geometry));
            } else if failed_only {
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

        let count = children.len();
        for (index, child) in children.into_iter().enumerate() {
            let last = index + 1 == count;
            let branch = Branch::Child { last };
            let account_cell = moved.take().unwrap_or_else(|| Cell::plain(""));
            match child {
                Content::Meter(meter) => {
                    push_child(
                        rows,
                        account_cell,
                        meter_cells(meter, branch, view, geometry),
                    );
                    if let Some(part) = quantity(meter) {
                        push_wide(
                            rows,
                            Cell::plain(""),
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

fn meter_cells(
    meter: &Meter,
    branch: Branch,
    view: &UsageView,
    geometry: Option<&Geometry>,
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
        let (when, date) = match meter.resets_at {
            Some(at) if at > view.now => (
                Cell::plain(text::rel(at.0.saturating_sub(view.now.0))),
                Cell::plain(text::clock(at, view.now, view.utc_offset_secs)),
            ),
            Some(at) => (
                Cell::styled("-", Tone::Dim),
                Cell::styled(text::clock(at, view.now, view.utc_offset_secs), Tone::Dim),
            ),
            None => (
                Cell::styled("-", Tone::Dim),
                Cell::styled("not reported", Tone::Dim),
            ),
        };
        cells.extend([segment(1, Align::Right, when), single(date)]);
    }
    if !matches!(branch, Branch::Main) {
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

fn updated(account: &AccountQuota, now: Timestamp) -> Cell {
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
