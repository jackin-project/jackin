// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;

use super::detail;
use super::model::{
    AccountQuota, Meter, Note, OfferState, ResetCredit, ResetStatus, TodayTokens, Unit, UsageView,
    Used,
};
use super::render::{Ctx, Depth, Line, Span, Tone};
use super::text::{self, Part};
use crate::accounts::UsageProvider;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

const MAIN_INDENT: usize = 4;
const MAIN_NAME: usize = 16;
const SIDE_INDENT: usize = 6;
const SIDE_NAME: usize = 14;
const MAX_SIDE_NAME: usize = 22;
const SUB_INDENT: usize = 21;
const MIN_GAP: usize = 2;
const FAILURE_INDENT: usize = 6;
const MAX_CARD_WIDTH: usize = 140;

pub fn card(account: &AccountQuota, view: &UsageView, ctx: &Ctx, depth: Depth) -> Vec<Line> {
    let ctx = *ctx;
    let side_name = card_side_name_width(account, view, ctx);
    let mut lines = header(account, view, ctx);
    if let Some(main) = &account.main {
        lines.extend(meter_block(
            main,
            (MAIN_INDENT, MAIN_NAME),
            account,
            view,
            ctx,
            depth,
        ));
    }
    for meter in &account.secondary {
        lines.extend(meter_block(
            meter,
            (SIDE_INDENT, SIDE_NAME),
            account,
            view,
            ctx,
            depth,
        ));
    }
    for note in &account.notes {
        let (note_lines, detail_indent) = note_block(note, view, side_name, ctx);
        lines.extend(note_lines);
        if depth == Depth::Full {
            lines.extend(detail::note_lines_at(
                account,
                note,
                view,
                detail_indent,
                &ctx,
            ));
        }
    }
    lines.extend(failure_lines(account, view, ctx));
    lines.extend(feed_lines(account, view, ctx, depth));
    lines.extend(duplicate_lines(account, ctx));
    if depth == Depth::Full {
        lines.extend(detail::footer(account, view, &ctx));
    }
    lines
}

fn card_side_name_width(account: &AccountQuota, view: &UsageView, ctx: Ctx) -> usize {
    if ctx.narrow() {
        return SIDE_NAME;
    }
    account
        .notes
        .iter()
        .map(|note| text::width(&note_parts(note, view).0))
        .max()
        .unwrap_or(0)
        .clamp(SIDE_NAME, MAX_SIDE_NAME)
}

pub fn heading(name: &str, accounts: usize, ctx: &Ctx) -> Line {
    let count = if accounts == 1 {
        "1 account".to_owned()
    } else {
        format!("{accounts} accounts")
    };
    heading_with_count(name, count, *ctx)
}

pub fn heading_partial(name: &str, visible: usize, total: usize, ctx: &Ctx) -> Line {
    heading_with_count(name, format!("{visible} of {total} accounts"), *ctx)
}

fn heading_with_count(name: &str, count: String, ctx: Ctx) -> Line {
    let gap = ctx
        .columns()
        .min(MAX_CARD_WIDTH)
        .saturating_sub(text::width(name) + text::width(&count))
        .max(MIN_GAP);
    Line::of(vec![
        Span::strong(name),
        Span::plain(" ".repeat(gap)),
        Span::dim(count),
    ])
}

fn header(account: &AccountQuota, view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let (provider, display_label) = view.account(account.id).map_or_else(
        || (None, account.label.clone()),
        |(group, _)| {
            (
                Some(group.provider),
                text::compact_account_label(group.provider, group.name, &account.label),
            )
        },
    );
    let subtitle = account_subtitle(provider, account);
    let right = text::freshness(
        account.acquisition,
        account.freshness,
        &account.outcome,
        view.now,
        ctx.narrow(),
    );
    let right_width: usize = right.iter().map(Span::width).sum();
    let short = account.is_duplicate().then(|| account.short());
    let short_width = short.as_ref().map_or(0, |short| 2 + text::width(short));
    let columns = ctx.columns().min(MAX_CARD_WIDTH);
    let room = columns.saturating_sub(right_width + MIN_GAP);
    let build = |label: String, plan: Option<&str>| -> Line {
        let mut spans = vec![Span::plain("  "), Span::strong(label)];
        if let Some(short) = &short {
            spans.push(Span::plain(" "));
            spans.push(Span::dim(format!("#{short}")));
        }
        if let Some(plan) = plan {
            spans.push(Span::plain(" · "));
            spans.push(Span::plain(plan));
        }
        let left_width: usize = spans.iter().map(Span::width).sum();
        spans.push(Span::plain(
            " ".repeat(
                columns
                    .saturating_sub(left_width + right_width)
                    .max(MIN_GAP),
            ),
        ));
        spans.extend(right.clone());
        Line::of(spans)
    };
    let wrapped_label = |label: &str| -> Vec<Line> {
        let display = match &short {
            Some(short) => format!("{label} #{short}"),
            None => label.to_owned(),
        };
        let mut lines = text::wrap(
            vec![Span::plain("  ")],
            MAIN_INDENT,
            &[Part::new(display, Tone::Strong)],
            room,
        );
        if let Some(first) = lines.first_mut() {
            let pad = columns
                .saturating_sub(first.width() + right_width)
                .max(MIN_GAP);
            first.0.push(Span::plain(" ".repeat(pad)));
            first.0.extend(right.clone());
        }
        lines
    };
    if let Some(plan) = &subtitle {
        let fits = 2 + text::width(&display_label) + short_width + 3 + text::width(plan) <= room;
        if fits {
            return vec![build(display_label, Some(plan))];
        }
        let mut lines = wrapped_label(&display_label);
        lines.extend(text::wrap(
            vec![Span::plain(" ".repeat(MAIN_INDENT))],
            MAIN_INDENT,
            &[Part::new(plan.clone(), Tone::Plain)],
            columns,
        ));
        return lines;
    }
    if 2 + text::width(&display_label) + short_width <= room {
        return vec![build(display_label, None)];
    }
    wrapped_label(&display_label)
}

pub(super) fn account_subtitle(
    provider: Option<UsageProvider>,
    account: &AccountQuota,
) -> Option<String> {
    let shown_identity = provider
        .filter(|p| {
            matches!(
                p,
                UsageProvider::OpenAiPlatform | UsageProvider::GoogleCloudBilling
            )
        })
        .and(account.identity.as_deref())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(text::short_identity);
    match (account.plan.as_deref(), shown_identity) {
        (Some(plan), Some(id)) => Some(format!("{plan} · {id}")),
        (Some(plan), None) => Some(plan.to_owned()),
        (None, id) => id,
    }
}

fn meter_block(
    meter: &Meter,
    (indent, name_width): (usize, usize),
    account: &AccountQuota,
    view: &UsageView,
    ctx: Ctx,
    depth: Depth,
) -> Vec<Line> {
    let mut lines = gauge(meter, indent, name_width, view, ctx);
    if let Used::Amount { used, limit, unit } = &meter.used {
        lines.extend(text::wrap(
            vec![Span::plain(" ".repeat(SUB_INDENT))],
            SUB_INDENT,
            &text::split_parts(&text::quantity(*used, limit.get(), *unit), Tone::Dim),
            ctx.columns(),
        ));
    }
    if depth == Depth::Full {
        lines.extend(detail::meter_lines(account, meter, view, &ctx));
    }
    lines
}

fn gauge(meter: &Meter, indent: usize, name_width: usize, view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let name_width = name_width.min(ctx.columns().saturating_sub(indent + 21).max(1));
    let lead = Span::plain(format!(
        "{:indent$}{} ",
        "",
        text::pad(&text::truncate(&meter.name, name_width), name_width)
    ));
    let fraction = meter.fraction();
    let mut head = vec![lead];
    if meter.rolled_over {
        head.push(Span::dim(text::track()));
        head.push(Span::plain(" "));
        head.push(Span::dim("   -"));
        head.push(Span::plain(" ".repeat(7)));
    } else {
        let tone = text::tone_for(fraction, view.warn_at, view.critical_at);
        let (filled, free) = text::bar(fraction);
        head.push(Span::new(filled, tone));
        head.push(Span::dim(free));
        head.push(Span::plain(" "));
        head.push(Span::new(
            format!("{:>4}", text::percent(fraction)),
            if tone == Tone::Ok { Tone::Plain } else { tone },
        ));
        head.push(Span::plain(" used  "));
    }
    let variants: &[(bool, bool)] = match (meter.rolled_over, ctx.narrow()) {
        (true, true) => &[(false, true), (false, false)],
        (true, false) => &[(true, true), (false, true), (false, false)],
        (false, true) => &[(false, true)],
        (false, false) => &[(true, true), (false, true)],
    };
    for (clock, was) in variants {
        let mut spans = head.clone();
        spans.extend(reset_spans(meter, view, *clock, *was));
        let line = Line::of(spans);
        if line.width() <= ctx.columns() {
            return vec![line];
        }
    }
    let mut lines = vec![Line::of(head)];
    let mut phrase = reset_phrase(meter.resets_at, view, true);
    if meter.rolled_over {
        phrase.push_str(&format!(" · was {}", text::percent(meter.fraction())));
    }
    let tone = if meter.rolled_over || meter.resets_at.is_none() {
        Tone::Dim
    } else {
        Tone::Plain
    };
    lines.extend(text::wrap(
        vec![Span::plain(" ".repeat(SUB_INDENT))],
        SUB_INDENT,
        &text::split_parts(&phrase, tone),
        ctx.columns(),
    ));
    lines
}

pub fn reset_phrase(resets_at: Option<Timestamp>, view: &UsageView, with_clock: bool) -> String {
    let Some(at) = resets_at else {
        return "reset not reported".to_owned();
    };
    let distance = text::rel(at.0 - view.now.0);
    let phrase = if at > view.now {
        format!("resets in {distance}")
    } else {
        format!("reset {distance} ago")
    };
    if with_clock {
        format!(
            "{phrase} · {}",
            text::clock(at, view.now, view.utc_offset_secs)
        )
    } else {
        phrase
    }
}

fn reset_spans(meter: &Meter, view: &UsageView, with_clock: bool, with_was: bool) -> Vec<Span> {
    let phrase = reset_phrase(meter.resets_at, view, with_clock);
    if meter.rolled_over {
        let mut spans = vec![Span::dim(phrase)];
        if with_was {
            spans.push(Span::plain(" "));
            spans.push(Span::dim(format!(
                "· was {}",
                text::percent(meter.fraction())
            )));
        }
        spans
    } else if meter.resets_at.is_none() {
        vec![Span::dim(phrase)]
    } else {
        vec![Span::plain(phrase)]
    }
}

fn note_block(note: &Note, view: &UsageView, side_name: usize, ctx: Ctx) -> (Vec<Line>, usize) {
    let sub_indent = SIDE_INDENT + side_name + 1;
    let (name, raw_parts) = note_parts(note, view);
    let first_width = raw_parts.first().map_or(0, |part| text::width(part));
    let parts: Vec<Part> = raw_parts
        .into_iter()
        .map(|part| Part::new(part, Tone::Plain))
        .collect();
    if text::width(&name) > side_name || sub_indent + first_width > ctx.columns() {
        let mut lines = text::wrap(
            vec![Span::plain(" ".repeat(SIDE_INDENT))],
            SIDE_INDENT,
            &[Part::new(name, Tone::Plain)],
            ctx.columns(),
        );
        lines.extend(text::wrap(
            vec![Span::plain(" ".repeat(SUB_INDENT))],
            SUB_INDENT,
            &parts,
            ctx.columns(),
        ));
        return (lines, SUB_INDENT);
    }
    let prefix = vec![Span::plain(format!(
        "{:SIDE_INDENT$}{} ",
        "",
        text::pad(&name, side_name)
    ))];
    (
        text::wrap(prefix, sub_indent, &parts, ctx.columns()),
        sub_indent,
    )
}

fn reset_note(credits: &[ResetCredit], view: &UsageView) -> (String, Vec<String>) {
    let with = |status| credits.iter().filter(move |credit| credit.status == status);
    let total = |status| {
        with(status)
            .map(|credit| u128::from(credit.remaining))
            .sum::<u128>()
    };
    let queued = total(ResetStatus::Queued);
    let unavailable = total(ResetStatus::Unavailable);
    let mut count = format!("{} ready", total(ResetStatus::Ready));
    if queued > 0 {
        count.push_str(&format!(", {queued} queued"));
    }
    if unavailable > 0 {
        count.push_str(&format!(", {unavailable} unavailable"));
    }
    let mut parts = vec![count];
    parts.extend(
        with(ResetStatus::Ready)
            .map(|credit| credit.expires_at)
            .min()
            .map(|at| {
                format!(
                    "next expires {}",
                    text::date(at, view.now, view.utc_offset_secs)
                )
            }),
    );
    ("Limit resets".to_owned(), parts)
}

pub fn note_parts(note: &Note, view: &UsageView) -> (String, Vec<String>) {
    match note {
        Note::RemainingQuota {
            label,
            amount,
            resets_at,
            rolled_over,
            ..
        } => {
            let mut parts = vec![if *rolled_over {
                format!("{amount} left at fetch")
            } else {
                format!("{amount} left")
            }];
            if resets_at.is_some() {
                parts.push(reset_phrase(*resets_at, view, true));
            }
            (label.clone(), parts)
        }
        Note::Balance {
            label,
            amount,
            unit,
            approx,
            expires_at,
            ..
        } => {
            let mut parts = vec![text::amount(*amount, *unit)];
            parts.extend(
                approx
                    .iter()
                    .map(|(value, currency)| format!("≈ {}", text::money(*value, *currency))),
            );
            parts.extend(
                expires_at.map(|at| {
                    format!("expires {}", text::date(at, view.now, view.utc_offset_secs))
                }),
            );
            (label.clone(), parts)
        }
        Note::Resets(credits) => reset_note(credits, view),
        Note::Tokens {
            today,
            yesterday,
            last30,
        } => {
            let total = |tokens: u64| text::number(tokens as f64);
            let mut parts: Vec<String> = match today {
                TodayTokens::Hidden => Vec::new(),
                TodayTokens::Unavailable => vec!["today n/a".to_owned()],
                TodayTokens::Count(tokens) => vec![format!("today {}", total(*tokens))],
            };
            parts.extend(
                yesterday
                    .iter()
                    .map(|activity| format!("yesterday {}", total(activity.tokens))),
            );
            parts.extend(
                last30
                    .iter()
                    .map(|activity| format!("30 days {}", total(activity.tokens))),
            );
            ("Tokens".to_owned(), parts)
        }
        Note::Spend {
            today,
            week,
            month,
            currency,
            ..
        } => {
            let period = |name: &str, spend: &Option<f64>| {
                spend.map(|value| format!("{name} {}", text::money(value, *currency)))
            };
            (
                "Spend".to_owned(),
                [
                    period("today", today),
                    period("week", week),
                    period("month", month),
                ]
                .into_iter()
                .flatten()
                .collect(),
            )
        }
        Note::Offer {
            label,
            state,
            amount,
            unit,
            expires_at,
            detail,
            ..
        } => offer_parts(
            label,
            *state,
            *amount,
            *unit,
            *expires_at,
            detail.as_ref(),
            view,
        ),
        Note::Daily {
            label,
            records,
            lines,
            ..
        } => {
            let mut parts: Vec<String> = records
                .iter()
                .map(|count| {
                    if *count == 1 {
                        "1 record".to_owned()
                    } else {
                        format!("{count} records")
                    }
                })
                .collect();
            parts.extend(lines.first().cloned());
            (label.clone(), parts)
        }
    }
}

fn offer_parts(
    label: &str,
    state: OfferState,
    amount: Option<f64>,
    unit: Option<Unit>,
    expires_at: Option<Timestamp>,
    detail: Option<&String>,
    view: &UsageView,
) -> (String, Vec<String>) {
    let state_text = match state {
        OfferState::Eligible => "claimable",
        OfferState::Claimed => "claimed",
        OfferState::Enrolled => "enrolled",
    };
    let mut parts = vec![state_text.to_owned()];
    if let Some(amount) = amount {
        parts.push(match unit {
            Some(unit) => text::amount(amount, unit),
            None => text::number(amount),
        });
    }
    parts.extend(
        expires_at.map(|at| format!("expires {}", text::date(at, view.now, view.utc_offset_secs))),
    );
    parts.extend(detail.cloned());
    (label.to_owned(), parts)
}

fn failure_lines(account: &AccountQuota, view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let LastOutcome::Failed {
        message, retry_at, ..
    } = &account.outcome
    else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    if let Some(at) = retry_at {
        parts.push(Part::new(
            format!(
                "{}{}: {message}",
                " ".repeat(MAIN_INDENT),
                text::failure_prefix(account)
            ),
            Tone::Crit,
        ));
        parts.push(failure_followup(account, view, *at));
    } else {
        parts.push(Part::new(
            format!("{}! {message}", " ".repeat(MAIN_INDENT)),
            Tone::Crit,
        ));
    }
    text::wrap(Vec::new(), FAILURE_INDENT, &parts, ctx.columns())
}

pub(super) fn failure_followup(account: &AccountQuota, view: &UsageView, at: i64) -> Part {
    if let Some(command) = text::failure_recovery_command(account, text::IdForm::Hyphenated) {
        return Part::new(format!("run: {command}"), Tone::Plain).atom(command);
    }
    let retry = if at <= view.now.0 {
        format!(
            "retry due since {}",
            text::clock(Timestamp(at), view.now, view.utc_offset_secs)
        )
    } else {
        format!("next retry in {}", text::rel(at - view.now.0))
    };
    Part::new(retry, Tone::Dim)
}

fn feed_lines(account: &AccountQuota, view: &UsageView, ctx: Ctx, depth: Depth) -> Vec<Line> {
    if !matches!(account.outcome, LastOutcome::Ok) || depth == Depth::Full {
        return Vec::new();
    }
    match (account.acquisition, account.freshness) {
        (
            AcquisitionMode::BrowserCapture,
            FreshnessState::Stale { .. } | FreshnessState::NeverRead,
        ) => {
            let cmd = text::capture_command(account.id, text::IdForm::Hyphenated);
            text::wrap(
                vec![Span::plain(" ".repeat(MAIN_INDENT))],
                MAIN_INDENT,
                &text::split_atomic(
                    &text::capture_note(account.id, account.fetched_at(), view.now),
                    Tone::Dim,
                    &[cmd],
                ),
                ctx.columns(),
            )
        }
        _ => Vec::new(),
    }
}

fn duplicate_lines(account: &AccountQuota, ctx: Ctx) -> Vec<Line> {
    account
        .duplicates
        .iter()
        .flat_map(|other| {
            let short = super::model::short_id(*other);
            let line = Line::of(vec![
                Span::new(format!("    ! also connected as #{short}"), Tone::Warn),
                Span::dim(" (same provider and label)"),
            ]);
            if line.width() <= ctx.columns() {
                vec![line]
            } else {
                text::wrap(
                    vec![Span::plain(" ".repeat(MAIN_INDENT))],
                    MAIN_INDENT,
                    &[Part::new(
                        format!("! also connected as #{short} (same provider and label)"),
                        Tone::Warn,
                    )],
                    ctx.columns(),
                )
            }
        })
        .collect()
}
