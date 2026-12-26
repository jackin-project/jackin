// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use jackin_core::{Hint, HintForm, HintId, HintKind, HintTime, Hints, Provider, Timestamp};
use serde::Serialize;
use uuid::Uuid;

use super::model::{AccountQuota, ExpectedDeadline, Meter, ProviderGroup, Role, UsageView, Used};
use super::observed::decisive_window;
use super::priority::is_long_window;
use super::render::{Line, Span, Tone};
use super::text::{self, Part};
use crate::accounts::UsageProvider;

const EPSILON: f64 = 1e-12;
const EARLY_SECS: i64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HintStatus {
    Active,
    Unconfirmed,
    Landed,
}

impl HintStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            HintStatus::Active => "active",
            HintStatus::Unconfirmed => "unconfirmed",
            HintStatus::Landed => "landed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedReset {
    pub id: HintId,
    pub provider: Provider,
    pub accounts: Vec<String>,
    pub pending_accounts: Vec<String>,
    pub kind: HintKind,
    pub time: HintTime,
    pub zone: Option<String>,
    pub status: HintStatus,
    pub note: Option<String>,
    pub url: Option<String>,
    pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedMark {
    pub hint: HintId,
    pub kind: HintKind,
    pub time: HintTime,
    pub provider_resets_at: Option<Timestamp>,
}

pub(super) struct Evaluation<'h> {
    id: &'h HintId,
    hint: &'h Hint,
    provider: UsageProvider,
    status: HintStatus,
    targets: BTreeSet<Uuid>,
    landed: BTreeSet<Uuid>,
}

pub(super) fn evaluate<'h>(
    hints: &'h Hints,
    all: &UsageView,
    now: Timestamp,
) -> Vec<Evaluation<'h>> {
    hints
        .iter()
        .filter_map(|(id, hint)| {
            let provider = usage_provider(hint.provider)?;
            let mut targets = BTreeSet::new();
            let mut landed = BTreeSet::new();
            for (group, account) in all.accounts() {
                if !targeted(hint, provider, group, account) {
                    continue;
                }
                targets.insert(account.id);
                let from = landing_starts(hint);
                let is_landed = match hint.kind {
                    HintKind::Credit => account.saved_reset_granted_at.is_some_and(|at| at > from),
                    HintKind::Refill | HintKind::Unknown => has_landed(account, from),
                };
                if is_landed {
                    landed.insert(account.id);
                    landed.extend(&account.duplicates);
                }
            }
            let status = if !targets.is_empty() && targets.is_subset(&landed) {
                HintStatus::Landed
            } else {
                passed_status(hint, now)
            };
            Some(Evaluation {
                id,
                hint,
                provider,
                status,
                targets,
                landed,
            })
        })
        .collect()
}

pub(super) fn apply(view: &mut UsageView, evaluations: &[Evaluation<'_>], concealed: bool) {
    let now = view.now;
    let mut listed = vec![Vec::new(); evaluations.len()];
    let mut pending = vec![Vec::new(); evaluations.len()];
    for group in &mut view.groups {
        let labels: BTreeMap<Uuid, String> = group
            .accounts
            .iter()
            .map(|account| {
                let label = text::account_identity_spans(group, account)
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect();
                (account.id, label)
            })
            .collect();
        for account in &mut group.accounts {
            let mut expected: Option<ExpectedDeadline> = None;
            for (position, evaluation) in evaluations.iter().enumerate() {
                if evaluation.provider != group.provider
                    || !evaluation.targets.contains(&account.id)
                {
                    continue;
                }
                if let Some(label) = labels.get(&account.id) {
                    listed[position].push(label.clone());
                }
                if let Some(label) = labels.get(&account.id)
                    && !evaluation.landed.contains(&account.id)
                {
                    pending[position].push(label.clone());
                }
                if evaluation.status != HintStatus::Active
                    || !evaluation.hint.kind.moves_deadlines()
                    || evaluation.landed.contains(&account.id)
                {
                    continue;
                }
                let time = evaluation.hint.time;
                let at = if now < time.start() {
                    time.start()
                } else {
                    time.end()
                };
                let deadline = ExpectedDeadline {
                    hint: evaluation.id.clone(),
                    kind: evaluation.hint.kind,
                    time,
                    at,
                    uncertain_start: (time.form() != HintForm::At).then_some(time.start()),
                };
                project(account, &deadline, landing_starts(evaluation.hint), now);
                if expected.as_ref().is_none_or(|other| at < other.at) {
                    expected = Some(deadline);
                }
            }
            account.expected = expected;
        }
    }
    view.expected_resets = evaluations
        .iter()
        .zip(listed)
        .zip(pending)
        .filter(|((_, accounts), _)| !accounts.is_empty())
        .map(|((evaluation, accounts), pending_accounts)| {
            describe(
                evaluation.id,
                evaluation.hint,
                evaluation.status,
                accounts,
                pending_accounts,
                concealed,
            )
        })
        .collect();
}

fn describe(
    id: &HintId,
    hint: &Hint,
    status: HintStatus,
    accounts: Vec<String>,
    pending_accounts: Vec<String>,
    concealed: bool,
) -> ExpectedReset {
    ExpectedReset {
        id: id.clone(),
        provider: hint.provider,
        accounts,
        pending_accounts,
        kind: hint.kind,
        time: hint.time,
        zone: hint.zone.as_ref().map(|zone| zone.as_str().to_owned()),
        status,
        note: hint
            .note
            .as_ref()
            .filter(|_| !concealed)
            .map(|note| jackin_core::plain(note.as_str())),
        url: hint
            .url
            .as_ref()
            .filter(|_| !concealed)
            .map(|url| jackin_core::plain(url.as_str())),
        created_at: hint.created_at,
    }
}

pub fn recorded_hints(view: &UsageView, hints: &Hints, concealed: bool) -> Vec<ExpectedReset> {
    hints
        .iter()
        .map(|(id, hint)| {
            view.expected_resets
                .iter()
                .find(|reset| reset.id == *id)
                .cloned()
                .unwrap_or_else(|| {
                    let status = passed_status(hint, view.now);
                    describe(id, hint, status, Vec::new(), Vec::new(), concealed)
                })
        })
        .collect()
}

fn passed_status(hint: &Hint, now: Timestamp) -> HintStatus {
    if now >= hint.time.end() {
        HintStatus::Unconfirmed
    } else {
        HintStatus::Active
    }
}

fn usage_provider(provider: Provider) -> Option<UsageProvider> {
    UsageProvider::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == provider.as_str())
}

pub fn hint_provider_name(provider: Provider) -> &'static str {
    usage_provider(provider).map_or(provider.as_str(), UsageProvider::display_name)
}

pub(super) fn covers(meter: &Meter, at: Timestamp) -> bool {
    meter.window_secs.is_some()
        && is_long_window(meter)
        && !meter.rolled_over
        && meter.resets_at.is_none_or(|resets_at| resets_at > at)
}

fn exhausted(meter: &Meter) -> bool {
    meter.fraction().get() >= 1.0 - EPSILON
}

fn project(
    account: &mut AccountQuota,
    expected: &ExpectedDeadline,
    landing_from: Timestamp,
    now: Timestamp,
) {
    let capped = account.meters().chain(&account.hidden_meters).any(|meter| {
        meter.role == Role::Overall
            && meter.window_secs.is_some()
            && is_long_window(meter)
            && !meter.rolled_over
            && meter.live(now)
            && exhausted(meter)
    });
    if capped {
        return;
    }
    let resets = &account.provider_resets;
    let meters = account
        .meter_trees
        .iter_mut()
        .flat_map(|tree| std::iter::once(&mut tree.root).chain(tree.children.iter_mut()))
        .chain(account.hidden_meters.iter_mut());
    for meter in meters {
        if !covers(meter, expected.at)
            || exhausted(meter)
            || was_reset(resets, &meter.key, landing_from)
        {
            continue;
        }
        let mut uncertain_start = expected.uncertain_start;
        if let Some(other) = &mut meter.expected {
            uncertain_start = uncertain_start
                .into_iter()
                .chain(other.uncertain_start)
                .min();
            if other.at <= expected.at {
                other.uncertain_start = uncertain_start;
                continue;
            }
        }
        meter.expected = Some(ExpectedDeadline {
            uncertain_start,
            ..expected.clone()
        });
    }
}

pub fn takes_hints(account: &AccountQuota, provider: UsageProvider) -> bool {
    account.is_subscription_account(provider)
        || account.hidden_meters.iter().any(is_long_window)
        || !account.absent_windows.is_empty()
}

fn landing_starts(hint: &Hint) -> Timestamp {
    if hint.time.form() == HintForm::By {
        return hint.created_at;
    }
    Timestamp(hint.time.start().0.saturating_sub(EARLY_SECS)).max(hint.created_at)
}

fn targeted(
    hint: &Hint,
    provider: UsageProvider,
    group: &ProviderGroup,
    account: &AccountQuota,
) -> bool {
    group.provider == provider
        && std::iter::once(&account.id)
            .chain(&account.duplicates)
            .any(|id| hint.accounts.contains(id))
}

fn was_reset(resets: &BTreeMap<String, Timestamp>, window: &str, created_at: Timestamp) -> bool {
    resets.get(window).is_some_and(|at| *at > created_at)
}

fn has_landed(account: &AccountQuota, created_at: Timestamp) -> bool {
    let long = |meter: &&Meter| is_long_window(meter);
    let windows: Vec<&Meter> = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(long)
        .collect();
    let absent = if windows.is_empty() {
        &account.last_windows
    } else {
        &account.absent_windows
    };
    let decisive = absent
        .iter()
        .find(|(_, absent)| absent.decides)
        .map(|(window, _)| window)
        .or_else(|| decisive_window(windows.iter().copied()).map(|meter| &meter.key));
    if let Some(window) = decisive {
        return was_reset(&account.provider_resets, window, created_at);
    }
    let mut watched = windows
        .into_iter()
        .map(|meter| &meter.key)
        .chain(absent.keys())
        .peekable();
    watched.peek().is_some()
        && watched.all(|window| was_reset(&account.provider_resets, window, created_at))
}

pub(super) fn when_text(time: HintTime, now: Timestamp, utc_offset_secs: i32) -> String {
    let when = event_time(time, now, utc_offset_secs);
    format!("{when} ({})", text::offset_label(utc_offset_secs))
}

fn event_time(time: HintTime, now: Timestamp, utc_offset_secs: i32) -> String {
    let date = |at| text::full_date(at, now, utc_offset_secs, false);
    match time {
        HintTime::Between(range) => {
            format!("between {} and {}", date(range.from()), date(range.until()))
        }
        HintTime::At(at) | HintTime::By(at) | HintTime::Around(at) => {
            format!("{} {}", time.form().as_str(), date(at))
        }
    }
}

fn kind_text(kind: HintKind) -> &'static str {
    match kind {
        HintKind::Refill => "refill",
        HintKind::Unknown => "assumed refill",
        HintKind::Credit => "saved reset, order unchanged",
    }
}

pub fn expected_summary(
    time: HintTime,
    kind: HintKind,
    now: Timestamp,
    utc_offset_secs: i32,
) -> String {
    let left = if now >= time.end() {
        "time passed".to_owned()
    } else if now >= time.start() {
        format!("any time within {}", text::rel(time.end().0 - now.0))
    } else {
        format!("in {}", text::rel(time.start().0 - now.0))
    };
    let expected = kind_text(kind);
    let qualifier = match time {
        HintTime::At(_) => "",
        HintTime::By(_) => ", may land earlier",
        HintTime::Between(_) => ", may land at any point",
        HintTime::Around(_) => ", may land at another time",
    };
    format!(
        "{}, {left} · {expected}{qualifier}",
        when_text(time, now, utc_offset_secs)
    )
}

pub(super) fn mark_text(view: &UsageView, mark: &ExpectedMark) -> String {
    format!("expected reset {} (your hint)", mark.hint)
        + &format!(" · {}", provider_text(view, mark))
}

pub(super) fn provider_text(view: &UsageView, mark: &ExpectedMark) -> String {
    mark.provider_resets_at.map_or_else(
        || "provider reset not reported".to_owned(),
        |at| {
            format!(
                "provider reset {}",
                text::full_date(at, view.now, view.utc_offset_secs, false)
            )
        },
    )
}

pub(super) fn meter_mark(
    view: &UsageView,
    account: &AccountQuota,
    meter: &Meter,
) -> Option<String> {
    if meter.rolled_over {
        return None;
    }
    let at_limit = match &meter.used {
        Used::Fraction(value) => value.get() >= 1.0,
        Used::Amount { used, limit, .. } => *used >= limit.get(),
    };
    let hint = meter.expected.as_ref().or_else(|| {
        account
            .expected
            .as_ref()
            .filter(|deadline| at_limit && meter.live(view.now) && covers(meter, deadline.at))
    });
    let Some(hint) = hint else {
        return at_limit.then(|| "at limit".to_owned());
    };
    let clock = text::clock(hint.at, view.now, view.utc_offset_secs);
    let mut mark = if at_limit {
        format!("at limit · hint {clock}")
    } else {
        format!("hint {clock}")
    };
    let resets = &view.expected_resets;
    if let Some(chosen) = resets.iter().find(|reset| reset.id == hint.hint)
        && resets.iter().any(|other| {
            other.provider == chosen.provider
                && other.status == HintStatus::Active
                && other.kind.moves_deadlines()
                && other.time != hint.time
        })
    {
        mark.push_str(&format!(" {}", hint.hint));
    }
    Some(mark)
}

pub(super) fn announcement_lines(view: &UsageView, columns: usize) -> Vec<Line> {
    if view
        .expected_resets
        .iter()
        .all(|reset| reset.pending_accounts.is_empty())
    {
        return Vec::new();
    }
    let heading = "Announcements (your hints)";
    let command = "remove: jackin usage hint rm <id>";
    let mut lines = vec![Line::of(vec![Span::strong(heading)])];
    if text::width(heading) + 3 + text::width(command) <= columns {
        lines[0].0.push(Span::dim(format!(" · {command}")));
    } else {
        lines.extend(text::wrap_hanging(
            vec![Span::plain("  ")],
            "  ",
            &[Part::new(command, Tone::Dim)],
            columns,
        ));
    }
    for provider in &view.groups {
        let mut groups: Vec<Vec<&ExpectedReset>> = Vec::new();
        for reset in view.expected_resets.iter().filter(|reset| {
            usage_provider(reset.provider) == Some(provider.provider)
                && !reset.pending_accounts.is_empty()
        }) {
            if let Some(group) = groups.iter_mut().find(|group| {
                let event = group[0];
                event.time == reset.time && event.kind == reset.kind && event.status == reset.status
            }) {
                group.push(reset);
            } else {
                groups.push(vec![reset]);
            }
        }
        for (index, group) in groups.iter().enumerate() {
            let name = (index == 0).then_some(provider.name);
            lines.extend(announcement_group(view, group, name, columns));
        }
    }
    lines
}

fn time_left(reset: &ExpectedReset, now: Timestamp) -> String {
    if reset.status == HintStatus::Unconfirmed {
        return "time passed, not reported yet".to_owned();
    }
    let left = text::rel(reset.time.start().0.saturating_sub(now.0));
    match reset.time {
        HintTime::At(_) => format!("in {left}"),
        HintTime::By(_) => format!("within {left}"),
        HintTime::Around(_) => format!("in about {left}"),
        HintTime::Between(range) if now >= range.from() => {
            let until = text::rel(range.until().0.saturating_sub(now.0));
            format!("any time within {until}")
        }
        HintTime::Between(_) => format!("starts in {left}"),
    }
}

fn announcement_group(
    view: &UsageView,
    group: &[&ExpectedReset],
    name: Option<&str>,
    columns: usize,
) -> Vec<Line> {
    let Some(first) = group.first() else {
        return Vec::new();
    };
    let passed = first.status == HintStatus::Unconfirmed;
    let tone = if passed { Tone::Warn } else { Tone::Plain };
    let when = event_time(first.time, view.now, view.utc_offset_secs);
    let event = format!("{} {when}", kind_text(first.kind));
    let mut parts = Vec::new();
    if let Some(provider) = name {
        parts.push(Part::new(provider, Tone::Strong));
    }
    parts.push(Part::new(
        event,
        if passed { Tone::Warn } else { Tone::Strong },
    ));
    parts.push(Part::new(time_left(first, view.now), tone));
    let indent = if name.is_some() { "  " } else { "    " };
    let mut lines = text::wrap_hanging(vec![Span::plain(indent)], indent, &parts, columns);
    let mut previous = None;
    for reset in group {
        if previous != Some(&reset.pending_accounts) {
            lines.extend(text::wrap_hanging(
                vec![Span::plain("    ")],
                "    ",
                &[Part::new(reset.pending_accounts.join(", "), Tone::Plain)],
                columns,
            ));
            previous = Some(&reset.pending_accounts);
        }
        let mut detail = vec![Part::new(reset.id.to_string(), Tone::Plain)];
        if let Some(note) = &reset.note {
            detail.push(Part::new(note, Tone::Plain));
        }
        if let Some(url) = &reset.url {
            detail.push(Part::new(url, Tone::Plain));
        }
        lines.extend(text::wrap_hanging(
            vec![Span::plain("    ")],
            "      ",
            &detail,
            columns,
        ));
        if passed {
            let remove = format!("jackin usage hint rm {}", reset.id);
            let mut removal = Part::new(&remove, Tone::Warn);
            if text::width(&remove) <= columns {
                removal = removal.atom(&remove);
            }
            lines.extend(text::wrap_hanging(
                vec![Span::plain("      ")],
                "      ",
                &[
                    Part::new("jackin usage refresh", Tone::Warn).atom("jackin usage refresh"),
                    removal,
                ],
                columns,
            ));
        }
    }
    lines
}

pub fn expected_lines(view: &UsageView, columns: usize) -> Vec<Line> {
    let shown: Vec<&ExpectedReset> = view
        .expected_resets
        .iter()
        .filter(|reset| reset.status != HintStatus::Landed)
        .collect();
    if shown.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Expected resets ({})",
        shown.len()
    ))])];
    for reset in shown {
        let head = format!("  {}  ", reset.id);
        let indent = text::width(&head);
        let mut body = format!(
            "{} · {}",
            hint_provider_name(reset.provider),
            expected_summary(reset.time, reset.kind, view.now, view.utc_offset_secs)
        );
        let tone = if reset.status == HintStatus::Unconfirmed {
            body.push_str(&format!(
                ": not reported yet, run jackin usage refresh, or jackin usage hint rm {}",
                reset.id
            ));
            Tone::Warn
        } else {
            Tone::Plain
        };
        lines.extend(text::wrap(
            vec![Span::strong(head)],
            indent,
            &[Part::new(body, tone)],
            columns,
        ));
        let detail: Vec<Part> = reset
            .note
            .iter()
            .chain(reset.url.iter())
            .map(|part| Part::new(part.clone(), Tone::Dim))
            .collect();
        if !detail.is_empty() {
            lines.extend(text::wrap(
                vec![Span::plain(" ".repeat(indent))],
                indent,
                &detail,
                columns,
            ));
        }
    }
    lines
}
