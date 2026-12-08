// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::card::{self, reset_phrase};
use super::model::{AccountQuota, Attention, Note, OfferState, UsageView, short_id};
use super::render::{Ctx, Depth, Line, Report, Span, Tone};
use super::text::{self, Part};
use super::{accounts, balances, priority, resets};
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

const TAG_WIDTH: usize = 10;
const DETAIL_INDENT: usize = 14;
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
    if !before.is_empty() {
        lines.push(Line::blank());
        lines.extend(before);
    }
    if kind != Report::Details {
        for section in [
            priority::spend_priority_lines(view, ctx),
            balances::balances_lines(view, ctx),
            resets::resets_lines(view, ctx),
        ] {
            if !section.is_empty() {
                lines.push(Line::blank());
                lines.extend(section);
            }
        }
    }
    if kind != Report::Details && ctx.width >= accounts::ACCOUNTS_TABLE_MIN_WIDTH {
        let accounts = accounts::accounts_lines(view, ctx);
        if !accounts.is_empty() {
            lines.push(Line::blank());
            lines.extend(accounts);
        }
        return lines;
    }
    let omit_balance_only = kind != Report::Details && ctx.width >= balances::BALANCES_MIN_WIDTH;
    for group in &view.groups {
        let visible: Vec<&AccountQuota> = group
            .accounts
            .iter()
            .filter(|account| {
                !omit_balance_only || !account.is_balance_only() || !account.is_healthy_live()
            })
            .collect();
        if visible.is_empty() {
            continue;
        }
        lines.push(Line::blank());
        lines.push(if visible.len() == group.accounts.len() {
            card::heading(group.name, visible.len(), ctx)
        } else {
            card::heading_partial(group.name, visible.len(), group.accounts.len(), ctx)
        });
        for (position, account) in visible.iter().enumerate() {
            if position > 0 {
                lines.push(Line::blank());
            }
            lines.extend(card::card(account, view, ctx, depth));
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
        let parts = [
            Part::new(word, Tone::Strong),
            Part::new(format!("{stamp} ({offset})"), Tone::Plain),
            Part::new(text::plural(view.account_count(), "account"), Tone::Plain),
            Part::new(text::plural(view.groups.len(), "provider"), Tone::Plain),
        ];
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
    let mut lines = age_range_banner(
        STALE_TAG,
        Tone::Warn,
        &view.refreshable_stale_ages(),
        view.refreshable_count(),
        "fetched",
        Some(REFRESH_COMMAND),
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
        let refresh_command = format!("jackin usage refresh or {command}");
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

pub fn attention_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let entries: Vec<AttentionText> = attention_entries(view).collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::of(vec![Span::strong(attention_heading(
        entries.len(),
    ))])];
    for entry in entries {
        lines.extend(text::wrap(
            vec![
                Span::plain("  "),
                Span::new(text::pad(entry.tag, TAG_WIDTH), entry.tone),
                Span::plain("  "),
            ],
            DETAIL_INDENT,
            &text::split_parts(&entry.subject, Tone::Plain),
            ctx.columns(),
        ));
        lines.extend(text::wrap(
            vec![Span::plain(" ".repeat(DETAIL_INDENT))],
            DETAIL_INDENT,
            &text::split_atomic(&entry.detail, Tone::Plain, entry.command.as_slice()),
            ctx.columns(),
        ));
    }
    lines
}

fn subject(
    provider: crate::accounts::UsageProvider,
    provider_name: &str,
    account: &AccountQuota,
    shorts: &[String],
) -> String {
    let label = text::compact_account_label(provider, provider_name, &account.label);
    let mut subject = format!("{provider_name} · {label}");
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
                    text::clock(jackin_core::Timestamp(*at), view.now, view.utc_offset_secs)
                ),
                (Some(at), None) => {
                    format!("{message} · next retry in {}", text::rel(*at - view.now.0))
                }
                (None, _) => message.clone(),
            };
            Some(AttentionText {
                tag: "FAILING",
                tone: Tone::Crit,
                subject: subject(group.provider, group.name, account, &shorts),
                detail,
                command,
            })
        }
        Attention::NearLimit { accounts, meter } => {
            let (group, first) = view.account(*accounts.first()?)?;
            let found = first.meters().find(|candidate| &candidate.name == meter)?;
            let shorts: Vec<String> = if first.is_duplicate() {
                accounts.iter().copied().map(short_id).collect()
            } else {
                Vec::new()
            };
            Some(AttentionText {
                tag: "NEAR LIMIT",
                tone: Tone::Crit,
                subject: subject(group.provider, group.name, first, &shorts),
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
                subject: subject(group.provider, group.name, account, &shorts),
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
                subject: subject(group.provider, group.name, first, &shorts),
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
        subject: subject(group.provider, group.name, account, &shorts),
        detail: detail_text,
        command: None,
    })
}
