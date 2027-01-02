// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;

use super::model::{
    AccountQuota, Meter, Note, OfferState, ResetCredit, ResetStatus, TodayTokens, Unit, UsageView,
    Used,
};
use super::render::{self, Ctx, Depth, Line, Span, Tone};
use super::resets;
use super::text::{self, Part};
use super::{detail, expected, observed};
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
    let tree_name_width = card_tree_name_width(account, view.now, ctx);
    let mut lines = header(account, view, ctx);
    let buckets = resets::reset_buckets(account, view.now);
    let mut rendered_resets = push_meter_trees_and_resets(
        &mut lines,
        account,
        tree_name_width,
        &buckets,
        view,
        ctx,
        depth,
    );
    for note in &account.notes {
        if let Note::Balance {
            amount,
            unit,
            expires_at,
            amount_at_risk_verified,
            observed,
            ..
        } = note
        {
            let expired = expires_at.filter(|at| *at <= view.now);
            if depth == Depth::Summary && expired.is_some() && *amount_at_risk_verified {
                continue;
            }
            let age = super::balances::stale_age(*observed, account, view.now);
            if expired.is_some() || age.is_some() {
                let (name, mut parts) = note_parts(note, view);
                if let Some(at) = expired
                    && *amount_at_risk_verified
                    && *amount > 0.0
                {
                    parts = vec![super::balances::loss_text(*amount, *unit, at, view)];
                }
                if let Some(age) = age {
                    parts.push(format!("stale {}", text::rel(age)));
                    parts.extend(super::balances::renew_command(
                        observed.map_or(account.acquisition, |(_, mode)| mode),
                        account.id,
                        account.acquisition,
                        view.organization.as_deref(),
                    ));
                }
                let detail = format!("{name} · {}", parts.join(" · "));
                lines.extend(text::wrap(
                    Vec::new(),
                    MAIN_INDENT,
                    &[Part::new(detail, Tone::Warn)],
                    ctx.columns(),
                ));
                if depth == Depth::Full {
                    lines.extend(detail::note_lines_at(
                        account,
                        note,
                        view,
                        MAIN_INDENT + 3,
                        &ctx,
                    ));
                }
                continue;
            }
        }
        if let Note::Resets(_) = note {
            if rendered_resets {
                continue;
            }
            if !buckets.is_empty() {
                lines.extend(reset_bucket_lines(&buckets, tree_name_width, view, ctx));
                if depth == Depth::Full {
                    lines.extend(detail::note_lines_at(
                        account,
                        note,
                        view,
                        MAIN_INDENT + 3,
                        &ctx,
                    ));
                }
                rendered_resets = true;
                continue;
            }
        }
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
    lines.extend(observed::card_lines(
        account,
        view,
        MAIN_INDENT,
        ctx.columns(),
    ));
    lines.extend(failure_lines(account, view, ctx));
    lines.extend(feed_lines(account, view, ctx, depth));
    lines.extend(duplicate_lines(account, ctx));
    if depth == Depth::Full {
        lines.extend(detail::footer(account, view, &ctx));
    }
    lines
}

fn push_meter_trees_and_resets(
    lines: &mut Vec<Line>,
    account: &AccountQuota,
    tree_name_width: usize,
    buckets: &[((&str, bool, Timestamp), u128)],
    view: &UsageView,
    ctx: Ctx,
    depth: Depth,
) -> bool {
    let tree_count = account.meter_trees.len();
    let mut rendered_resets = false;
    for (tree_idx, tree) in account.meter_trees.iter().enumerate() {
        let is_last_tree = tree_idx + 1 == tree_count;
        lines.extend(meter_block(
            &tree.root,
            (MAIN_INDENT, tree_name_width),
            None,
            account,
            view,
            ctx,
            depth,
        ));
        let child_count = tree.children.len();
        let append_buckets = is_last_tree && !buckets.is_empty();
        for (index, child) in tree.children.iter().enumerate() {
            let connector = if index + 1 == child_count && !append_buckets {
                "└─ "
            } else {
                "├─ "
            };
            lines.extend(meter_block(
                child,
                (MAIN_INDENT, tree_name_width),
                Some(connector),
                account,
                view,
                ctx,
                depth,
            ));
        }
        if append_buckets {
            lines.extend(reset_bucket_lines(buckets, tree_name_width, view, ctx));
            if depth == Depth::Full {
                append_reset_details(lines, account, view, ctx);
            }
            rendered_resets = true;
        }
    }
    rendered_resets
}

fn append_reset_details(lines: &mut Vec<Line>, account: &AccountQuota, view: &UsageView, ctx: Ctx) {
    for note in &account.notes {
        if matches!(note, Note::Resets(_)) {
            lines.extend(detail::note_lines_at(
                account,
                note,
                view,
                MAIN_INDENT + 3,
                &ctx,
            ));
        }
    }
}

fn reset_bucket_lines(
    buckets: &[((&str, bool, Timestamp), u128)],
    tree_name_width: usize,
    view: &UsageView,
    ctx: Ctx,
) -> Vec<Line> {
    if buckets.is_empty() {
        return Vec::new();
    }
    let count = buckets.len();
    let name_room = tree_name_width.saturating_sub(3);
    buckets
        .iter()
        .enumerate()
        .map(|(index, &((kind, queued, expires_at), remaining))| {
            let connector = if index + 1 == count {
                "└─ "
            } else {
                "├─ "
            };
            let label = format!("{} reset", resets::kind_label(kind));
            let status = if queued {
                format!("{remaining} queued")
            } else {
                format!("{remaining} ready")
            };
            let secs = expires_at.0.saturating_sub(view.now.0);
            let rel = text::rel(secs);
            let date = text::deadline_date(expires_at, view.now, view.utc_offset_secs);
            let (status_tone, rel_tone, date_tone) = if queued {
                (Tone::Dim, Tone::Dim, Tone::Dim)
            } else {
                let s_tone = if secs <= 3 * text::DAY {
                    text::deadline_tone(secs)
                } else {
                    Tone::Plain
                };
                (
                    s_tone,
                    text::deadline_tone(secs),
                    text::deadline_date_tone(secs),
                )
            };
            Line::of(render::truncate_spans(
                vec![
                    Span::plain(" ".repeat(MAIN_INDENT)),
                    Span::dim(connector),
                    Span::plain(text::pad(&text::truncate(&label, name_room), name_room)),
                    Span::plain(" "),
                    Span::new(text::pad(&status, 18), status_tone),
                    Span::plain("  "),
                    Span::new(format!("{rel:>6}"), rel_tone),
                    Span::plain("  "),
                    Span::new(date, date_tone),
                ],
                ctx.columns(),
            ))
        })
        .collect()
}

fn card_tree_name_width(account: &AccountQuota, now: Timestamp, ctx: Ctx) -> usize {
    let meter_max = account
        .meter_trees
        .iter()
        .flat_map(|tree| {
            std::iter::once(text::width(&tree.root.name)).chain(
                tree.children
                    .iter()
                    .map(|child| 3 + text::width(&child.name)),
            )
        })
        .max()
        .unwrap_or(0);
    let reset_max = resets::reset_buckets(account, now)
        .into_iter()
        .map(|((kind, _, _), _)| 3 + text::width(&format!("{} reset", resets::kind_label(kind))))
        .max()
        .unwrap_or(0);
    let max_needed = meter_max.max(reset_max).max(MAIN_NAME);
    if ctx.narrow() {
        max_needed.min(16)
    } else {
        max_needed.min(20)
    }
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
    let (provider, account_spans) = view.account(account.id).map_or_else(
        || (None, vec![Span::strong(&account.label)]),
        |(group, _)| {
            (
                Some(group.provider),
                text::account_identity_spans(group, account),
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
    let columns = ctx.columns().min(MAX_CARD_WIDTH);
    let mut header_spans = vec![Span::plain("  ")];
    header_spans.extend(account_spans);
    let left_width: usize = header_spans.iter().map(Span::width).sum();
    let mut lines = if left_width + MIN_GAP + right_width <= columns {
        header_spans.push(Span::plain(
            " ".repeat(columns.saturating_sub(left_width + right_width)),
        ));
        header_spans.extend(right);
        vec![Line::of(header_spans)]
    } else {
        let room = columns.saturating_sub(right_width + MIN_GAP);
        let display: String = header_spans.into_iter().skip(1).map(|s| s.text).collect();
        let mut wrapped = text::wrap(
            vec![Span::plain("  ")],
            MAIN_INDENT,
            &[Part::new(display, Tone::Strong)],
            room,
        );
        if let Some(first) = wrapped.first_mut() {
            let pad = columns
                .saturating_sub(first.width() + right_width)
                .max(MIN_GAP);
            first.0.push(Span::plain(" ".repeat(pad)));
            first.0.extend(right);
        }
        wrapped
    };

    let matched = text::format_matched_profiles(
        &account.matched_profiles,
        columns.saturating_sub(MAIN_INDENT),
    );
    match (subtitle, matched.is_empty()) {
        (Some(plan), true) => {
            lines.extend(text::wrap(
                vec![Span::plain(" ".repeat(MAIN_INDENT))],
                MAIN_INDENT,
                &[Part::new(plan, Tone::Dim)],
                columns,
            ));
        }
        (None, false) => {
            lines.extend(text::wrap(
                vec![Span::plain(" ".repeat(MAIN_INDENT))],
                MAIN_INDENT,
                &[Part::new(matched, Tone::Dim)],
                columns,
            ));
        }
        (Some(plan), false) => {
            let combined = format!("{plan} · {matched}");
            if !ctx.narrow() && MAIN_INDENT + text::width(&combined) <= columns {
                lines.push(Line::of(vec![
                    Span::plain(" ".repeat(MAIN_INDENT)),
                    Span::dim(combined),
                ]));
            } else {
                lines.extend(text::wrap(
                    vec![Span::plain(" ".repeat(MAIN_INDENT))],
                    MAIN_INDENT,
                    &[Part::new(plan, Tone::Dim)],
                    columns,
                ));
                lines.extend(text::wrap(
                    vec![Span::plain(" ".repeat(MAIN_INDENT))],
                    MAIN_INDENT,
                    &[Part::new(matched, Tone::Dim)],
                    columns,
                ));
            }
        }
        (None, true) => {}
    }
    lines
}

pub(super) fn account_subtitle(
    provider: Option<UsageProvider>,
    account: &AccountQuota,
) -> Option<String> {
    let shown_identity = provider
        .filter(|p| {
            matches!(
                p,
                UsageProvider::AnthropicPlatform
                    | UsageProvider::OpenAiPlatform
                    | UsageProvider::GoogleCloudBilling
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
    connector: Option<&str>,
    account: &AccountQuota,
    view: &UsageView,
    ctx: Ctx,
    depth: Depth,
) -> Vec<Line> {
    let mark = (depth == Depth::Summary)
        .then(|| expected::meter_mark(view, account, meter))
        .flatten();
    let mut lines = gauge(
        meter,
        indent,
        name_width,
        connector,
        view,
        ctx,
        mark.as_deref(),
    );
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

fn gauge(
    meter: &Meter,
    indent: usize,
    name_width: usize,
    connector: Option<&str>,
    view: &UsageView,
    ctx: Ctx,
    mark: Option<&str>,
) -> Vec<Line> {
    let name_width = name_width.min(ctx.columns().saturating_sub(indent + 21).max(1));
    let mut head = vec![Span::plain(" ".repeat(indent))];
    if let Some(conn) = connector {
        let conn_w = text::width(conn);
        let room = name_width.saturating_sub(conn_w).max(1);
        head.push(Span::dim(conn));
        head.push(Span::plain(format!(
            "{} ",
            text::pad(&text::truncate(&meter.name, room), room)
        )));
    } else {
        head.push(Span::plain(format!(
            "{} ",
            text::pad(&text::truncate(&meter.name, name_width), name_width)
        )));
    }
    let fraction = meter.fraction();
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
        let mut line = Line::of(spans);
        if line.width() > ctx.columns() {
            continue;
        }
        let Some(mark) = mark else {
            return vec![line];
        };
        let provider_date = (!clock).then(|| {
            meter.resets_at.map_or_else(
                || "provider reset not reported".to_owned(),
                |at| text::deadline_date(at, view.now, view.utc_offset_secs),
            )
        });
        if provider_date.is_none() && line.width() + 2 + text::width(mark) <= ctx.columns() {
            line.0.push(Span::new(format!("  {mark}"), Tone::Warn));
            return vec![line];
        }
        let indent = " ".repeat(SUB_INDENT);
        let mut parts: Vec<_> = provider_date
            .into_iter()
            .map(|date| Part::new(date, Tone::Plain))
            .collect();
        parts.push(Part::new(mark, Tone::Warn));
        let mut lines = vec![line];
        lines.extend(text::wrap_hanging(
            vec![Span::plain(&indent)],
            &indent,
            &parts,
            ctx.columns(),
        ));
        return lines;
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
    let mut parts = text::split_parts(&phrase, tone);
    if let Some(mark) = mark {
        parts.push(Part::new(mark, Tone::Warn));
    }
    lines.extend(text::wrap(
        vec![Span::plain(" ".repeat(SUB_INDENT))],
        SUB_INDENT,
        &parts,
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
    if meter.rolled_over {
        let phrase = reset_phrase(meter.resets_at, view, with_clock);
        let mut spans = vec![Span::dim(phrase)];
        if with_was {
            spans.push(Span::plain(" "));
            spans.push(Span::dim(format!(
                "· was {}",
                text::percent(meter.fraction())
            )));
        }
        return spans;
    }
    let Some(at) = meter.resets_at else {
        return if with_clock {
            vec![Span::dim(format!("{:>6}  not reported", "-"))]
        } else {
            vec![Span::dim(format!("{:>6}", "-"))]
        };
    };
    if at <= view.now {
        return if with_clock {
            vec![Span::dim(format!(
                "{:>6}  {}",
                "-",
                text::deadline_date(at, view.now, view.utc_offset_secs)
            ))]
        } else {
            vec![Span::dim(format!("{:>6}", "-"))]
        };
    }
    let secs = at.0.saturating_sub(view.now.0);
    let mut spans = vec![Span::new(
        format!("{:>6}", text::rel(secs)),
        text::deadline_tone(secs),
    )];
    if with_clock {
        spans.push(Span::plain("  "));
        spans.push(Span::new(
            text::deadline_date(at, view.now, view.utc_offset_secs),
            text::deadline_date_tone(secs),
        ));
    }
    spans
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
        Note::SubscriptionCredit {
            monthly_usd,
            linked,
            incomplete,
            remaining_usd,
            expires_at,
            credit_source,
            read_at,
        } => subscription_credit_parts(
            *monthly_usd,
            *linked,
            *incomplete,
            *remaining_usd,
            *expires_at,
            (credit_source.as_deref(), *read_at),
            view,
        ),
        Note::RemainingQuota {
            label,
            amount,
            resets_at,
            rolled_over,
            ..
        } => {
            let mut parts = vec![if *rolled_over {
                format!("{} left at fetch", text::number(*amount))
            } else {
                format!("{} left", text::number(*amount))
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
            next_expires_at,
            amount_at_risk_verified,
            ..
        } => {
            let mut parts = vec![text::amount(*amount, *unit)];
            if !amount_at_risk_verified {
                parts.push("amount at risk not verified".to_owned());
            }
            parts.extend(
                approx
                    .iter()
                    .map(|(value, currency)| format!("≈ {}", text::money(*value, *currency))),
            );
            parts.extend(expires_at.map(|at| {
                super::balances::expiry_phrase(at, *next_expires_at, view.now, view.utc_offset_secs)
            }));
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

fn subscription_credit_parts(
    monthly_usd: Option<u16>,
    linked: bool,
    incomplete: bool,
    remaining_usd: Option<f64>,
    expires_at: Option<Timestamp>,
    (credit_source, read_at): (Option<&str>, Option<Timestamp>),
    view: &UsageView,
) -> (String, Vec<String>) {
    let mut parts = Vec::new();
    if let Some(amount) = monthly_usd {
        parts.push(format!(
            "{} monthly",
            text::money(f64::from(amount), super::model::Currency::USD)
        ));
    }
    if let Some(remaining) = remaining_usd {
        parts.push(format!(
            "{} left",
            text::money(remaining, super::model::Currency::USD)
        ));
    }
    if let Some(at) = expires_at {
        parts.push(super::balances::expiry_phrase(
            at,
            None,
            view.now,
            view.utc_offset_secs,
        ));
    }
    if let Some(source) = credit_source {
        parts.push(source.to_owned());
    }
    if let Some(at) = read_at {
        parts.push(format!(
            "read {}",
            text::date(at, view.now, view.utc_offset_secs)
        ));
    }
    if linked {
        parts.push("linked".to_owned());
    }
    if incomplete {
        parts.push(crate::quota::claude::BILLING_GUIDANCE.to_owned());
    }
    ("API credits".to_owned(), parts)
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
