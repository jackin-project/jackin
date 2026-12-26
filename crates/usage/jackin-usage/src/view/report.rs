// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;

use super::card::{self, reset_phrase};
use super::model::{
    AccountQuota, Attention, Currency, Note, OfferState, ProviderGroup, SHORT_ID, UsageView,
    short_id,
};
use super::render::{self, Align, Cell, Ctx, Depth, Line, Report, RowKind, Segment, Span, Tone};
use super::text::{self, DeadlineKind, Part};
use super::{accounts, balances, first, observed, priority};
use crate::fx;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

const MAX_ATTENTION_WIDTH: usize = 140;
const ATTENTION_TABLE_MIN_WIDTH: u16 = 100;
const TAG_WIDTH: usize = 10;
const DETAIL_INDENT: usize = 12;
const BANNER: &str = "Saved readings only; no provider or credential access.";
const STALE_TAG: &str = "Stale";
const BROWSER_TAG: &str = "Browser";
const HOOK_TAG: &str = "Hook";
const TITLE_INDENT: usize = 2;
const REFRESH_COMMAND: &str = "jackin usage refresh";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttentionText {
    pub tag: &'static str,
    pub tone: Tone,
    pub subject: String,
    pub detail: String,
    pub command: Option<String>,
}

pub fn report(view: &UsageView, ctx: &Ctx, kind: Report) -> Vec<Line> {
    let depth = if kind == Report::Details {
        Depth::Full
    } else {
        Depth::Summary
    };
    let mut lines = title(view, kind, ctx);
    if kind == Report::Snapshot {
        lines.extend(text::wrap(
            Vec::new(),
            0,
            &[Part::new(BANNER, Tone::Dim)],
            ctx.columns(),
        ));
    }
    let mut before = Vec::new();
    if kind != Report::Details {
        before.extend(attention_lines(view, ctx));
    }
    before.extend(stale_lines(view, ctx));
    if kind != Report::Details {
        let actions = first::lines(view, ctx, !before.is_empty());
        if !actions.is_empty() {
            lines.push(Line::blank());
            lines.extend(actions);
        }
    }
    if !before.is_empty() {
        lines.push(Line::blank());
        lines.extend(before);
    }
    if kind != Report::Details {
        let spend = priority::spend_priority_lines(view, ctx);
        if !spend.is_empty() {
            lines.push(Line::blank());
            lines.extend(spend);
        }
        let observed = observed::observed_lines(view, ctx.columns());
        if !observed.is_empty() {
            lines.push(Line::blank());
            lines.extend(observed);
        }
    }
    if kind != Report::Details && ctx.width >= accounts::ACCOUNTS_TABLE_MIN_WIDTH {
        for section in [
            accounts::accounts_lines(view, ctx),
            balances::balances_lines(view, ctx),
            missing_email_lines(view, *ctx),
        ] {
            if !section.is_empty() {
                lines.push(Line::blank());
                lines.extend(section);
            }
        }
        return lines;
    }
    if kind != Report::Details {
        lines.extend(subscription_card_lines(view, *ctx, depth));
        let bal_lines = balances::balances_card_lines(view, *ctx);
        if !bal_lines.is_empty() {
            lines.push(Line::blank());
            lines.extend(bal_lines);
        }
        let email_lines = missing_email_lines(view, *ctx);
        if !email_lines.is_empty() {
            lines.push(Line::blank());
            lines.extend(email_lines);
        }
        return lines;
    }
    for group in &view.groups {
        if group.accounts.is_empty() {
            continue;
        }
        lines.push(Line::blank());
        lines.push(card::heading(group.name, group.accounts.len(), ctx));
        for (position, account) in group.accounts.iter().enumerate() {
            if position > 0 {
                lines.push(Line::blank());
            }
            lines.extend(card::card(account, view, ctx, depth));
        }
    }
    lines
}

fn subscription_card_lines(view: &UsageView, ctx: Ctx, depth: Depth) -> Vec<Line> {
    let sub_groups: Vec<_> = view
        .groups
        .iter()
        .filter_map(|group| {
            let visible: Vec<&AccountQuota> = group
                .accounts
                .iter()
                .filter(|account| account.is_subscription_account(group.provider))
                .collect();
            (!visible.is_empty()).then_some((group, visible))
        })
        .collect();
    if sub_groups.is_empty() {
        return Vec::new();
    }
    let sub_count: usize = sub_groups.iter().map(|(_, accs)| accs.len()).sum();
    let mut lines = vec![
        Line::blank(),
        Line::of(vec![Span::strong(format!("Subscriptions ({sub_count})"))]),
    ];
    for (group, visible) in sub_groups {
        lines.push(Line::blank());
        lines.push(card::heading(group.name, visible.len(), &ctx));
        for (position, account) in visible.iter().enumerate() {
            if position > 0 {
                lines.push(Line::blank());
            }
            lines.extend(card::card(account, view, &ctx, depth));
        }
    }
    lines
}

pub fn title(view: &UsageView, kind: Report, ctx: &Ctx) -> Vec<Line> {
    let word = match kind {
        Report::Usage => "Usage",
        Report::Snapshot => "Usage snapshot",
        Report::Details => "Usage details",
    };
    let offset = text::offset_label(view.utc_offset_secs);
    let stamps = [
        text::full_date(view.now, view.now, view.utc_offset_secs, true),
        format!(
            "{} {}",
            text::date(view.now, view.now, view.utc_offset_secs),
            text::clock(view.now, view.now, view.utc_offset_secs)
        ),
    ];
    let mut lines = Vec::new();
    for stamp in stamps {
        let mut parts = vec![
            Part::new(word, Tone::Strong),
            Part::new(format!("{stamp} ({offset})"), Tone::Plain),
        ];
        if let Some(organization) = &view.organization {
            parts.push(Part::new(
                format!("organization {organization}"),
                Tone::Plain,
            ));
        }
        parts.push(Part::new(
            text::plural(view.account_count(), "account"),
            Tone::Plain,
        ));
        parts.push(Part::new(
            text::plural(view.groups.len(), "provider"),
            Tone::Plain,
        ));
        lines = text::wrap(Vec::new(), TITLE_INDENT, &parts, ctx.columns());
        if lines.len() == 1 {
            break;
        }
    }
    lines
}

fn age_range_banner(
    tag: &str,
    tone: Tone,
    ages: &[i64],
    total: usize,
    verb: &str,
    command: Option<&str>,
    ctx: Ctx,
) -> Vec<Line> {
    let (Some(youngest), Some(oldest)) = (ages.first(), ages.last()) else {
        return Vec::new();
    };
    let who = if ages.len() < total {
        format!("{} of {total} readings", ages.len())
    } else if total == 1 {
        "the reading".to_owned()
    } else {
        format!("all {total} readings")
    };
    let (near, far) = (text::rel(*youngest), text::rel(*oldest));
    let range = if near == far {
        near
    } else {
        format!("{near} to {far}")
    };
    let mut parts = vec![Part::new(format!("{who}, {verb} {range} ago"), Tone::Plain)];
    if let Some(cmd) = command {
        parts.push(Part::new(cmd, Tone::Plain).atom(cmd));
    }
    text::wrap(
        vec![Span::new(tag, tone), Span::plain("  ")],
        text::width(tag) + 2,
        &parts,
        ctx.columns(),
    )
}

pub fn stale_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let refresh_command = text::scoped_command(REFRESH_COMMAND, view.organization.as_deref());
    let mut lines = age_range_banner(
        STALE_TAG,
        Tone::Warn,
        &view.refreshable_stale_ages(),
        view.refreshable_count(),
        "fetched",
        Some(&refresh_command),
        *ctx,
    );
    let browser_stale: Vec<_> = view
        .accounts()
        .filter(|(_, account)| {
            account.acquisition == AcquisitionMode::BrowserCapture
                && account.age(view.now).is_some_and(|age| age >= 86_400)
                && !matches!(
                    account.freshness,
                    FreshnessState::NeverRead | FreshnessState::Fresh { .. }
                )
        })
        .collect();
    if !browser_stale.is_empty() {
        let mut ages: Vec<_> = browser_stale
            .iter()
            .filter_map(|(_, account)| account.age(view.now))
            .collect();
        ages.sort_unstable();
        let youngest = text::rel(ages[0]);
        let oldest = text::rel(*ages.last().unwrap_or(&ages[0]));
        let range = if youngest == oldest {
            youngest
        } else {
            format!("{youngest} to {oldest}")
        };
        let who = text::plural(browser_stale.len(), "account");
        let command = if let [(_, account)] = browser_stale.as_slice() {
            text::capture_command(account.id, text::IdForm::Hyphenated)
        } else {
            "jackin usage capture <id>".to_owned()
        };
        let refresh_command = format!("{refresh_command} or {command}");
        let parts = vec![
            Part::new(format!("{who}, captured {range} ago"), Tone::Plain),
            Part::new(refresh_command, Tone::Plain).atom(command),
        ];
        lines.extend(text::wrap(
            vec![Span::new(BROWSER_TAG, Tone::Warn), Span::plain("  ")],
            text::width(BROWSER_TAG) + 2,
            &parts,
            ctx.columns(),
        ));
    }
    let awaiting: Vec<_> = view
        .accounts()
        .filter(|(_, account)| {
            account.acquisition == AcquisitionMode::BrowserCapture
                && matches!(account.freshness, FreshnessState::NeverRead)
        })
        .collect();
    if !awaiting.is_empty() {
        let command = if let [(_, account)] = awaiting.as_slice() {
            text::capture_command(account.id, text::IdForm::Hyphenated)
        } else {
            "jackin usage capture <id>".to_owned()
        };
        let parts = vec![
            Part::new(
                format!(
                    "{} awaiting capture",
                    text::plural(awaiting.len(), "account")
                ),
                Tone::Plain,
            ),
            Part::new(command.clone(), Tone::Plain).atom(command),
        ];
        lines.extend(text::wrap(
            vec![Span::new(BROWSER_TAG, Tone::Warn), Span::plain("  ")],
            text::width(BROWSER_TAG) + 2,
            &parts,
            ctx.columns(),
        ));
    }
    let hook_total = view
        .accounts()
        .filter(|(_, account)| account.acquisition == AcquisitionMode::PushStatusLine)
        .count();
    lines.extend(age_range_banner(
        HOOK_TAG,
        Tone::Dim,
        &view.hook_stale_ages(),
        hook_total,
        "updated",
        None,
        *ctx,
    ));
    lines
}

pub fn attention_entries(view: &UsageView) -> impl Iterator<Item = AttentionText> + '_ {
    view.attention
        .iter()
        .filter_map(|item| attention_text(view, item))
}

pub fn attention_heading(count: usize) -> String {
    format!("Needs attention ({count})")
}

struct CliAttentionRow {
    tag: &'static str,
    tone: Tone,
    provider: &'static str,
    account: Vec<Span>,
    is_duplicate: bool,
    detail: String,
    command: Option<String>,
    deadline_at: Option<Timestamp>,
}

fn cli_attention_rows(view: &UsageView) -> Vec<CliAttentionRow> {
    let mut rows = Vec::new();
    for item in &view.attention {
        match item {
            Attention::Failing { account } => {
                let Some((group, account)) = view.account(*account) else {
                    continue;
                };
                let LastOutcome::Failed {
                    message, retry_at, ..
                } = &account.outcome
                else {
                    continue;
                };
                let command = text::failure_recovery_command(account, text::IdForm::Hyphenated);
                let detail = if command.is_some()
                    && account.acquisition == AcquisitionMode::BrowserCapture
                    && !message.to_ascii_lowercase().contains("browser capture")
                {
                    format!("{message} · browser capture needed")
                } else {
                    message.clone()
                };
                rows.push(CliAttentionRow {
                    tag: "FAILING",
                    tone: Tone::Crit,
                    provider: group.name,
                    account: text::account_identity_spans(group, account),
                    is_duplicate: account.is_duplicate(),
                    detail,
                    command,
                    deadline_at: retry_at.map(Timestamp),
                });
            }
            Attention::Claimable { accounts, meter } => {
                let Some(first_id) = accounts.first() else {
                    continue;
                };
                let Some((group, account)) = view.account(*first_id) else {
                    continue;
                };
                let Some((label, amount, unit, expires_at, detail)) =
                    account.notes.iter().find_map(|note| match note {
                        Note::Offer {
                            key,
                            label,
                            state: OfferState::Eligible,
                            amount,
                            unit,
                            expires_at,
                            detail,
                        } if key == meter => {
                            Some((label.clone(), *amount, *unit, *expires_at, detail.clone()))
                        }
                        _ => None,
                    })
                else {
                    continue;
                };
                let amount_text = amount.map(|value| match unit {
                    Some(super::model::Unit::Money(currency)) if currency != Currency::USD => {
                        let base = text::money(value, currency);
                        match fx::to_usd(value, currency) {
                            Some(usd) => format!("{base} ≈ {}", text::money(usd, Currency::USD)),
                            None => base,
                        }
                    }
                    Some(unit) => text::amount(value, unit),
                    None => text::number(value),
                });
                let detail_text = match detail.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
                    Some(detail) => match amount_text {
                        Some(amount) if !detail.contains(amount.as_str()) => {
                            format!("{label} · {detail} ({amount})")
                        }
                        _ => format!("{label} · {detail}"),
                    },
                    None => match amount_text {
                        Some(amount) => format!("{label} · claim {amount}"),
                        None => format!("{label} · claimable"),
                    },
                };
                rows.push(CliAttentionRow {
                    tag: "CLAIMABLE",
                    tone: Tone::Warn,
                    provider: group.name,
                    account: text::account_identity_spans(group, account),
                    is_duplicate: account.is_duplicate(),
                    detail: detail_text,
                    command: None,
                    deadline_at: expires_at,
                });
            }
            Attention::Duplicate { accounts, remove } => {
                let Some((group, remove_account)) = view
                    .account(*remove)
                    .or_else(|| accounts.first().and_then(|id| view.account(*id)))
                else {
                    continue;
                };
                let others: Vec<String> = accounts
                    .iter()
                    .filter(|id| **id != *remove)
                    .map(|id| format!("#{}", short_id(*id)))
                    .collect();
                let detail = if others.is_empty() {
                    "Duplicate connected account".to_owned()
                } else {
                    format!("Duplicate of {}", others.join(", "))
                };
                rows.push(CliAttentionRow {
                    tag: "DUPLICATE",
                    tone: Tone::Warn,
                    provider: group.name,
                    account: text::account_identity_spans(group, remove_account),
                    is_duplicate: remove_account.is_duplicate(),
                    detail,
                    command: Some(text::remove_command(*remove, text::IdForm::Hyphenated)),
                    deadline_at: None,
                });
            }
            Attention::NearLimit { .. } | Attention::ExpiringBalance { .. } => {}
        }
    }
    for (group, account) in view.accounts() {
        if matches!(account.outcome, LastOutcome::Ok)
            && account.acquisition == AcquisitionMode::BrowserCapture
            && matches!(account.freshness, FreshnessState::NeverRead)
        {
            rows.push(CliAttentionRow {
                tag: "CAPTURE",
                tone: Tone::Warn,
                provider: group.name,
                account: text::account_identity_spans(group, account),
                is_duplicate: account.is_duplicate(),
                detail: "Browser capture needed".to_owned(),
                command: Some(text::capture_command(account.id, text::IdForm::Hyphenated)),
                deadline_at: None,
            });
        }
    }
    rows
}

pub fn attention_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let entries = cli_attention_rows(view);
    if entries.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::of(vec![Span::strong(attention_heading(
        entries.len(),
    ))])];
    if ctx.width >= ATTENTION_TABLE_MIN_WIDTH
        && let Some(table) = attention_table_lines(view, &entries, ctx.columns())
    {
        lines.extend(table);
        return lines;
    }
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            lines.push(Line::blank());
        }
        let prefix = vec![
            Span::new(text::pad(entry.tag, TAG_WIDTH), entry.tone),
            Span::plain("  "),
            Span::plain(entry.provider),
            Span::plain(" · "),
        ];
        let prefix_width: usize = prefix.iter().map(Span::width).sum();
        let line_spans = if ctx.columns() > prefix_width {
            let mut head = prefix;
            head.extend(render::truncate_account_spans(
                entry.account.clone(),
                entry.is_duplicate,
                ctx.columns() - prefix_width,
            ));
            head
        } else {
            render::truncate_spans(prefix, ctx.columns())
        };
        lines.push(Line::of(line_spans));
        let mut detail_parts = vec![Part::new(&entry.detail, Tone::Plain)];
        if let Some(at) = entry.deadline_at {
            let (in_cell, date_cell) = text::deadline_cells(
                Some(at),
                view.now,
                view.utc_offset_secs,
                DeadlineKind::Attention,
            );
            let in_text: String = in_cell.spans.iter().map(|s| s.text.as_str()).collect();
            let in_tone = in_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
            let date_text: String = date_cell.spans.iter().map(|s| s.text.as_str()).collect();
            let summary = if at > view.now {
                format!("in {in_text} · {date_text}")
            } else {
                format!("{in_text} · {date_text}")
            };
            detail_parts.push(Part::new(summary, in_tone));
        }
        lines.extend(text::wrap(
            vec![Span::plain(" ".repeat(DETAIL_INDENT))],
            DETAIL_INDENT,
            &detail_parts,
            ctx.columns(),
        ));
        if let Some(cmd) = &entry.command {
            let cmd_w = text::width(cmd);
            if 2 + cmd_w <= ctx.columns() {
                let indent = ctx.columns().saturating_sub(2 + cmd_w).min(DETAIL_INDENT);
                let lead = if indent > 0 {
                    vec![Span::plain(" ".repeat(indent)), Span::dim("↳ ")]
                } else {
                    vec![Span::dim("↳ ")]
                };
                lines.extend(text::wrap(
                    lead,
                    indent + 2,
                    &[Part::new(cmd, Tone::Plain).atom(cmd)],
                    ctx.columns(),
                ));
            } else {
                lines.extend(text::wrap(
                    Vec::new(),
                    0,
                    &[Part::new(cmd, Tone::Plain).atom(cmd)],
                    ctx.columns(),
                ));
            }
        }
    }
    lines
}

fn attention_table_rows(
    view: &UsageView,
    entries: &[CliAttentionRow],
    has_deadlines: bool,
    account_width: Option<usize>,
) -> Vec<RowKind> {
    let mut rows = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            rows.push(RowKind::Divider);
        }
        let account_spans = match account_width {
            Some(width) => {
                render::truncate_account_spans(entry.account.clone(), entry.is_duplicate, width)
            }
            None => entry.account.clone(),
        };
        let account_cell = Cell::from_spans(account_spans);
        let mut data = vec![
            Segment {
                span: 1,
                align: Align::Left,
                cell: Cell::styled(entry.tag, entry.tone),
            },
            Segment {
                span: 1,
                align: Align::Left,
                cell: Cell::plain(entry.provider),
            },
            Segment {
                span: 1,
                align: Align::Left,
                cell: account_cell,
            },
            Segment {
                span: 1,
                align: Align::Left,
                cell: Cell::plain(&entry.detail),
            },
        ];
        if has_deadlines {
            let (in_cell, date_cell) = text::deadline_cells(
                entry.deadline_at,
                view.now,
                view.utc_offset_secs,
                DeadlineKind::Attention,
            );
            data.push(Segment {
                span: 1,
                align: Align::Right,
                cell: in_cell,
            });
            data.push(Segment {
                span: 1,
                align: Align::Left,
                cell: date_cell,
            });
        }
        rows.push(RowKind::Data(data));
        if let Some(cmd) = &entry.command {
            let mut sub = vec![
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
                Segment {
                    span: 1,
                    align: Align::Left,
                    cell: Cell::plain(""),
                },
                Segment {
                    span: 1,
                    align: Align::Left,
                    cell: Cell::from_spans(vec![Span::dim("↳ "), Span::plain(cmd)]),
                },
            ];
            if has_deadlines {
                sub.push(Segment {
                    span: 1,
                    align: Align::Right,
                    cell: Cell::plain(""),
                });
                sub.push(Segment {
                    span: 1,
                    align: Align::Left,
                    cell: Cell::plain(""),
                });
            }
            rows.push(RowKind::Data(sub));
        }
    }
    rows
}

fn attention_table_lines(
    view: &UsageView,
    entries: &[CliAttentionRow],
    columns: usize,
) -> Option<Vec<Line>> {
    let has_deadlines = entries.iter().any(|entry| entry.deadline_at.is_some());
    let columns = columns.min(MAX_ATTENTION_WIDTH);
    let mut rows = attention_table_rows(view, entries, has_deadlines, None);
    let max_cmd_width = entries
        .iter()
        .filter_map(|entry| entry.command.as_deref())
        .map(|cmd| 2 + text::width(cmd))
        .max()
        .unwrap_or(0);
    let detail_floor = 24.max(max_cmd_width);
    let account_floor = if entries.iter().any(|entry| entry.is_duplicate) {
        SHORT_ID + 7
    } else {
        text::width("Account").max(12)
    };
    if has_deadlines {
        let headers = ["Status", "Provider", "Account", "Detail", "In", "Date"];
        let aligns = [
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Left,
        ];
        let mut widths = render::column_widths(headers, &rows);
        let initial_account_width = widths[2];
        let locked = usize::MAX;
        let mins = headers.map(text::width);
        let acct_min = mins[2].max(account_floor);
        for floors in [
            [
                locked,
                locked,
                16.max(account_floor),
                detail_floor,
                locked,
                locked,
            ],
            [locked, locked, acct_min, detail_floor, locked, locked],
        ] {
            render::shrink_columns(&mut widths, columns, floors);
        }
        if render::table_width(&widths) > columns || widths[3] < detail_floor {
            return None;
        }
        if widths[2] < initial_account_width {
            rows = attention_table_rows(view, entries, has_deadlines, Some(widths[2]));
        }
        Some(render::table_rich(headers, aligns, &rows, |target| {
            *target = widths;
        }))
    } else {
        let headers = ["Status", "Provider", "Account", "Detail"];
        let aligns = [Align::Left, Align::Left, Align::Left, Align::Left];
        let mut widths = render::column_widths(headers, &rows);
        let initial_account_width = widths[2];
        let locked = usize::MAX;
        let mins = headers.map(text::width);
        let acct_min = mins[2].max(account_floor);
        for floors in [
            [locked, locked, 16.max(account_floor), detail_floor],
            [locked, locked, acct_min, detail_floor],
        ] {
            render::shrink_columns(&mut widths, columns, floors);
        }
        if render::table_width(&widths) > columns || widths[3] < detail_floor {
            return None;
        }
        if widths[2] < initial_account_width {
            rows = attention_table_rows(view, entries, has_deadlines, Some(widths[2]));
        }
        Some(render::table_rich(headers, aligns, &rows, |target| {
            *target = widths;
        }))
    }
}

fn missing_email_lines(view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let mut lines = Vec::new();
    for (group, quota) in view.accounts() {
        if !quota.has_missing_email() {
            continue;
        }
        let command = text::set_email_command(quota.id, text::IdForm::Hyphenated);
        let subject = text::missing_email_subject(group.provider, group.name, quota);
        lines.extend(text::wrap(
            Vec::new(),
            TITLE_INDENT,
            &[
                Part::new(format!("! {subject} has no email · {command}"), Tone::Warn)
                    .atom(quota.id.hyphenated().to_string()),
            ],
            ctx.columns(),
        ));
    }
    lines
}

fn subject(group: &ProviderGroup, account: &AccountQuota, shorts: &[String]) -> String {
    if shorts.is_empty() && !account.is_duplicate() {
        return format!(
            "{} · {}",
            group.name,
            text::account_identity_text(group, account)
        );
    }
    let base = if account.concealed {
        account.label.clone()
    } else {
        let compact = text::compact_account_label(group.provider, group.name, &account.label);
        let trimmed = compact.trim();
        let nickname = (!trimmed.is_empty()
            && !group.provider.is_generic_placeholder_label(trimmed))
        .then_some(trimmed);
        crate::accounts::format_account_display(account.email.as_deref(), nickname.unwrap_or(""))
    };
    let mut subject = format!("{} · {base}", group.name);
    for short in shorts {
        subject.push_str(" #");
        subject.push_str(short);
    }
    subject
}

pub fn attention_text(view: &UsageView, item: &Attention) -> Option<AttentionText> {
    match item {
        Attention::Failing { account } => {
            let (group, account) = view.account(*account)?;
            let LastOutcome::Failed {
                message, retry_at, ..
            } = &account.outcome
            else {
                return None;
            };
            let shorts: Vec<String> = account
                .is_duplicate()
                .then(|| account.short())
                .into_iter()
                .collect();
            let mut command = None;
            let detail = match (
                retry_at,
                text::failure_recovery_command(account, text::IdForm::Hyphenated),
            ) {
                (Some(_), Some(run)) => {
                    let detail = format!("{message} · run: {run}");
                    command = Some(run);
                    detail
                }
                (Some(at), None) if *at <= view.now.0 => format!(
                    "{message} · retry due since {}",
                    text::clock(Timestamp(*at), view.now, view.utc_offset_secs)
                ),
                (Some(at), None) => {
                    format!("{message} · next retry in {}", text::rel(*at - view.now.0))
                }
                (None, _) => message.clone(),
            };
            Some(AttentionText {
                tag: "FAILING",
                tone: Tone::Crit,
                subject: subject(group, account, &shorts),
                detail,
                command,
            })
        }
        Attention::NearLimit { accounts, meter } => {
            let (group, first) = view.account(*accounts.first()?)?;
            let found = first.meters().find(|candidate| &candidate.name == meter)?;
            let shorts: Vec<String> = if first.is_duplicate() || accounts.len() > 1 {
                accounts.iter().copied().map(short_id).collect()
            } else {
                Vec::new()
            };
            Some(AttentionText {
                tag: "NEAR LIMIT",
                tone: Tone::Crit,
                subject: subject(group, first, &shorts),
                detail: format!(
                    "{} {} used · {}",
                    found.name,
                    text::percent(found.fraction()),
                    reset_phrase(found.resets_at, view, true)
                ),
                command: None,
            })
        }
        Attention::ExpiringBalance { account, key } => {
            let (group, account) = view.account(*account)?;
            let note = account.notes.iter().find_map(|note| match note {
                Note::Balance {
                    key: known,
                    label,
                    amount,
                    unit,
                    expires_at: Some(at),
                    ..
                } if known == key => Some((label.clone(), *amount, *unit, *at)),
                _ => None,
            })?;
            let (label, amount, unit, at) = note;
            let shorts: Vec<String> = account
                .is_duplicate()
                .then(|| account.short())
                .into_iter()
                .collect();
            let days = at.0.saturating_sub(view.now.0) / 86_400;
            let relative = if days >= 1 {
                format!("in {days}d")
            } else {
                "in <1d".to_owned()
            };
            Some(AttentionText {
                tag: "EXPIRING",
                tone: Tone::Warn,
                subject: subject(group, account, &shorts),
                detail: format!(
                    "{label} {} · expires {} ({relative})",
                    text::amount(amount, unit),
                    text::date(at, view.now, view.utc_offset_secs)
                ),
                command: None,
            })
        }
        Attention::Claimable { accounts, meter } => claimable_text(view, accounts, meter),
        Attention::Duplicate { accounts, remove } => {
            let (group, first) = view.account(*accounts.first()?)?;
            let shorts: Vec<String> = accounts.iter().copied().map(short_id).collect();
            let command = text::remove_command(*remove, text::IdForm::Hyphenated);
            Some(AttentionText {
                tag: "DUPLICATE",
                tone: Tone::Warn,
                subject: subject(group, first, &shorts),
                detail: command.clone(),
                command: Some(command),
            })
        }
    }
}

fn claimable_text(view: &UsageView, accounts: &[uuid::Uuid], meter: &str) -> Option<AttentionText> {
    let (group, account) = view.account(*accounts.first()?)?;
    let note = account.notes.iter().find_map(|note| match note {
        Note::Offer {
            key,
            label,
            state: OfferState::Eligible,
            amount,
            unit,
            expires_at,
            detail,
        } if key == meter => Some((label.clone(), *amount, *unit, *expires_at, detail.clone())),
        _ => None,
    })?;
    let (label, amount, unit, expires_at, detail) = note;
    let shorts: Vec<String> = if account.is_duplicate() {
        accounts.iter().copied().map(short_id).collect()
    } else {
        Vec::new()
    };
    let amount_text = amount.map(|value| match unit {
        Some(unit) => text::amount(value, unit),
        None => text::number(value),
    });
    let date = expires_at.map(|at| text::date(at, view.now, view.utc_offset_secs));
    let detail_text = match detail.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(detail) => {
            let mut parts = vec![label, detail.to_owned()];
            if let Some(amount) = &amount_text
                && !detail.contains(amount.as_str())
            {
                parts.push(amount.clone());
            }
            if let Some(date) = date {
                parts.push(format!("expires {date}"));
            }
            parts.join(" · ")
        }
        None => match (amount_text, date) {
            (Some(amount), Some(date)) => format!("{label} · claim {amount} before {date}"),
            (Some(amount), None) => format!("{label} · claim {amount}"),
            (None, Some(date)) => format!("{label} · claim before {date}"),
            (None, None) => format!("{label} · claimable"),
        },
    };
    Some(AttentionText {
        tag: "CLAIMABLE",
        tone: Tone::Warn,
        subject: subject(group, account, &shorts),
        detail: detail_text,
        command: None,
    })
}
