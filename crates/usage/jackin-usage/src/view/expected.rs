// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use jackin_core::{Hint, HintForm, HintId, HintKind, HintTime, Hints, Provider, Timestamp};
use serde::Serialize;
use uuid::Uuid;

use super::model::{AccountQuota, ExpectedDeadline, Meter, ProviderGroup, Role, UsageView};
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
                if hint.kind != HintKind::Credit && has_landed(account, landing_starts(hint)) {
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
    let mut listed: Vec<Vec<String>> = vec![Vec::new(); evaluations.len()];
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
                if !evaluation.hint.kind.moves_deadlines()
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
                    status: evaluation.status,
                    uncertain_start: (evaluation.status == HintStatus::Active
                        && time.form() != HintForm::At)
                        .then_some(time.start()),
                };
                project(account, &deadline, landing_starts(evaluation.hint), now);
                if evaluation.status == HintStatus::Active
                    && expected.as_ref().is_none_or(|other| at < other.at)
                {
                    expected = Some(deadline);
                }
            }
            account.expected = expected;
        }
    }
    view.expected_resets = evaluations
        .iter()
        .zip(listed)
        .filter(|(_, accounts)| !accounts.is_empty())
        .map(|(evaluation, accounts)| {
            describe(
                evaluation.id,
                evaluation.hint,
                evaluation.status,
                accounts,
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
    concealed: bool,
) -> ExpectedReset {
    ExpectedReset {
        id: id.clone(),
        provider: hint.provider,
        accounts,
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
                    describe(id, hint, status, Vec::new(), concealed)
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
        let since_rollover =
            meter
                .resets_at
                .zip(meter.window_secs)
                .is_some_and(|(end, seconds)| {
                    end.0.saturating_sub(i64::from(seconds)) >= expected.at.0
                });
        if !covers(meter, expected.at)
            || since_rollover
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
            if (other.status != HintStatus::Active, other.at)
                <= (expected.status != HintStatus::Active, expected.at)
            {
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
    let date = |at| text::full_date(at, now, utc_offset_secs, false);
    let zone = text::offset_label(utc_offset_secs);
    match time {
        HintTime::Between(range) => format!(
            "between {} and {} ({zone})",
            date(range.from()),
            date(range.until())
        ),
        HintTime::At(at) | HintTime::By(at) | HintTime::Around(at) => {
            format!("{} {} ({zone})", time.form().as_str(), date(at))
        }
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
    let expected = match kind {
        HintKind::Refill => "refill",
        HintKind::Unknown => "assumed refill",
        HintKind::Credit => "saved reset, order unchanged",
    };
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
