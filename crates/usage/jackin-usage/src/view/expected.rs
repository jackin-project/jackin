// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use jackin_core::{
    Hint, HintBaseline, HintId, HintKind, HintTime, Hints, Provider, Timestamp, WindowBaseline,
};
use serde::Serialize;
use uuid::Uuid;

use super::model::{
    AccountQuota, ExpectedDeadline, Meter, ProviderGroup, ResetStatus, Role, UsageView,
};
use super::priority::is_long_window;
use super::render::{Line, Span, Tone};
use super::resets::reset_credits;
use super::text::{self, Part};
use crate::accounts::UsageProvider;

const EPSILON: f64 = 1e-12;
const MOVED_SECS: i64 = 3_600;
const BASIS_POINTS: f64 = 10_000.0;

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
                if baseline(hint, account)
                    .is_some_and(|before| has_landed(account, before, hint.created_at))
                {
                    landed.insert(account.id);
                }
            }
            let status = if !targets.is_empty() && targets == landed {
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
                if expected.as_ref().is_none_or(|other| at < other.at) {
                    expected = Some(ExpectedDeadline {
                        hint: evaluation.id.clone(),
                        kind: evaluation.hint.kind,
                        time,
                        at,
                    });
                }
            }
            if let Some(expected) = expected {
                project(account, &expected, now);
                account.expected = Some(expected);
            }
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

fn project(account: &mut AccountQuota, expected: &ExpectedDeadline, now: Timestamp) {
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
    let meters = account
        .meter_trees
        .iter_mut()
        .flat_map(|tree| std::iter::once(&mut tree.root).chain(tree.children.iter_mut()))
        .chain(account.hidden_meters.iter_mut());
    for meter in meters {
        if covers(meter, expected.at) && !exhausted(meter) {
            meter.expected = Some(expected.clone());
        }
    }
}

fn targeted(
    hint: &Hint,
    provider: UsageProvider,
    group: &ProviderGroup,
    account: &AccountQuota,
) -> bool {
    group.provider == provider
        && account.is_subscription_account(provider)
        && std::iter::once(&account.id)
            .chain(&account.duplicates)
            .any(|id| hint.accounts.contains(id))
}

fn baseline<'h>(hint: &'h Hint, account: &AccountQuota) -> Option<&'h HintBaseline> {
    std::iter::once(&account.id)
        .chain(&account.duplicates)
        .find_map(|id| hint.observed.get(id))
}

fn used_bp(meter: &Meter) -> u16 {
    let scaled = (meter.fraction().get() * BASIS_POINTS).round();
    (0..=10_000u16)
        .find(|step| f64::from(*step) >= scaled)
        .unwrap_or(10_000)
}

fn ready_resets(account: &AccountQuota, after: Timestamp) -> BTreeMap<Timestamp, u64> {
    let mut resets = BTreeMap::new();
    for credit in reset_credits(account) {
        if credit.status == ResetStatus::Ready && credit.remaining > 0 && credit.expires_at > after
        {
            let count: &mut u64 = resets.entry(credit.expires_at).or_default();
            *count = count.saturating_add(credit.remaining);
        }
    }
    resets
}

fn has_landed(account: &AccountQuota, before: &HintBaseline, created_at: Timestamp) -> bool {
    let Some(fetched) = account.fetched_at().filter(|&at| at > created_at) else {
        return false;
    };
    let ready: u64 = ready_resets(account, fetched).values().sum();
    let kept: u64 = before
        .ready_resets
        .iter()
        .filter(|(expires, _)| **expires > fetched)
        .map(|(_, count)| count)
        .sum();
    if ready < kept {
        return false;
    }
    before.windows.iter().any(|(key, window)| {
        if window
            .resets_at
            .is_some_and(|resets_at| fetched >= resets_at)
        {
            return false;
        }
        account
            .meters()
            .chain(&account.hidden_meters)
            .find(|meter| &meter.key == key)
            .is_some_and(|meter| {
                used_bp(meter) < window.used_bp()
                    || matches!(
                        (meter.resets_at, window.resets_at),
                        (Some(after), Some(then)) if after.0 > then.0.saturating_add(MOVED_SECS)
                    )
            })
    })
}

pub fn hint_baseline(account: &AccountQuota, now: Timestamp) -> HintBaseline {
    let fetched = account.fetched_at();
    let windows = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|meter| meter.window_secs.is_some() && is_long_window(meter) && !meter.rolled_over)
        .map(|meter| {
            let used = used_bp(meter);
            let floating = used == 0
                && matches!(
                    (meter.resets_at, fetched, meter.window_secs),
                    (Some(resets_at), Some(fetched), Some(window))
                        if resets_at
                            .0
                            .abs_diff(fetched.0.saturating_add(i64::from(window)))
                            <= MOVED_SECS.unsigned_abs()
                );
            let resets_at = meter.resets_at.filter(|_| !floating);
            (meter.key.clone(), WindowBaseline::new(used, resets_at))
        })
        .collect();
    HintBaseline {
        ready_resets: ready_resets(account, now),
        windows,
    }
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
