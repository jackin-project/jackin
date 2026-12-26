// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::model::{AccountQuota, ProviderGroup, UsageView};
use super::priority::{
    Candidate, SpendKind, SpendRoute, Step, canonical_accounts, clock_at, pace_text,
    route_plan_prefix, shortfall, spend_priority_candidates, start_text, windows_start_now,
};
use super::render::{Ctx, Line, Span, Tone};
use super::text::{self, Part};
use super::timing::StartState;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

const TAG_WIDTH: usize = 9;
const NAMES_SHOWN: usize = 3;

pub fn spend_summary_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    summary_lines(view, *ctx, false, &spend_priority_candidates(view))
}

pub(super) fn dashboard_summary_lines(
    view: &UsageView,
    ctx: Ctx,
    candidates: &[Candidate],
) -> Vec<Line> {
    summary_lines(view, ctx, true, candidates)
}

fn summary_lines(view: &UsageView, ctx: Ctx, compact: bool, candidates: &[Candidate]) -> Vec<Line> {
    let mut now: Vec<Vec<Part>> = candidates
        .iter()
        .flat_map(|candidate| {
            starting_steps(view, candidate)
                .into_iter()
                .map(|step| start_parts(view, candidate, step, compact))
        })
        .collect();
    let is_quiet = candidates
        .iter()
        .all(|candidate| candidate.row.start != StartState::Now);
    let next = candidates.iter().find(|candidate| {
        !candidate.row.spare
            && candidate
                .steps
                .first()
                .is_some_and(|step| step.kind != SpendKind::ResetCredit)
    });
    if is_quiet && let Some(next) = next {
        let row = &next.row;
        let (start, _) = start_text(view, row.start, row.start_by, row.available_at);
        let quiet = Part::new("nothing has to start yet", Tone::Dim);
        if compact {
            let step = &next.steps[0];
            let label = step.window_name().unwrap_or(&step.plain_label);
            let start = if row.start == StartState::By {
                format!("start {start}")
            } else {
                start
            };
            now.push(vec![quiet]);
            now.push(vec![
                Part::new(format!("next: {}", who(next)), Tone::Plain),
                Part::new(label, Tone::Plain),
                Part::new(start, Tone::Strong),
            ]);
        } else {
            now.push(vec![
                quiet,
                Part::new(format!("next: {}, {start}", who(next)), Tone::Plain),
            ]);
        }
    } else if compact && candidates.is_empty() {
        if view.account_count() == 0 {
            now.push(vec![
                Part::new("No accounts in this scope", Tone::Plain),
                Part::new("jackin usage providers", Tone::Plain).atom("jackin usage providers"),
            ]);
        } else if view.accounts().any(|(_, account)| {
            !matches!(account.freshness, FreshnessState::NeverRead)
                && !matches!(account.outcome, LastOutcome::Failed { .. })
        }) {
            now.push(vec![Part::new("No spending scheduled", Tone::Dim)]);
        }
    }
    [
        ("Now", Tone::Strong, now),
        ("Look at", Tone::Warn, look_at(view, ctx.columns(), compact)),
    ]
    .into_iter()
    .flat_map(|(tag, tone, entries)| tagged(tag, tone, &entries, ctx.columns()))
    .collect()
}

fn tagged(tag: &str, tone: Tone, entries: &[Vec<Part>], columns: usize) -> Vec<Line> {
    entries
        .iter()
        .enumerate()
        .flat_map(|(index, parts)| {
            let shown = if index == 0 { tag } else { "" };
            let prefix = vec![Span::new(text::pad(shown, TAG_WIDTH), tone)];
            text::wrap(prefix, TAG_WIDTH, parts, columns)
        })
        .collect()
}

fn starting_steps<'a>(view: &UsageView, candidate: &'a Candidate) -> Vec<&'a Step> {
    if candidate.row.start != StartState::Now {
        return Vec::new();
    }
    let open =
        |step: &&Step| step.carries_work() && step.available_at.is_none_or(|at| at <= view.now);
    let of_kind = |kind| candidate.steps.iter().filter(move |step| step.kind == kind);
    let mut starting: Vec<&Step> = of_kind(SpendKind::ExpiringBalance)
        .filter(open)
        .filter(|step| step.is_due_now(view.now))
        .collect();
    let before_a_reset: Vec<&Step> = candidate
        .steps
        .iter()
        .take_while(|step| step.kind != SpendKind::ResetCredit || !step.carries_work())
        .filter(open)
        .collect();
    if windows_start_now(view.now, &candidate.steps) {
        let mut windows = before_a_reset
            .iter()
            .filter(|step| step.kind == SpendKind::QuotaWindow);
        starting.extend(windows.next());
    }
    if starting.is_empty() {
        starting.extend(before_a_reset.first());
    }
    starting
}

fn who(candidate: &Candidate) -> String {
    format!("{} · {}", candidate.row.provider, candidate.row.account)
}

fn start_parts(view: &UsageView, candidate: &Candidate, step: &Step, compact: bool) -> Vec<Part> {
    let route = candidate.row.route;
    let burn = step
        .required_burn()
        .filter(|_| route == SpendRoute::RunningClient);
    if compact
        && candidate.steps.len() == 1
        && let Some(window) = step.window_name()
    {
        let due = burn.map_or(step.deadline_at, |(_, at)| at);
        let mut parts = vec![
            Part::new(&candidate.row.provider, Tone::Plain),
            Part::new(&candidate.row.account, Tone::Strong),
            Part::new(window, Tone::Plain),
            Part::new(
                format!("{}until {}", route_plan_prefix(route), clock_at(view, due)),
                Tone::Strong,
            ),
        ];
        let short = shortfall(view, candidate, step);
        if let Some((rate, _)) = burn {
            let tone = if short.is_some() {
                Tone::Crit
            } else {
                Tone::Plain
            };
            parts.push(Part::new(format!("needs {}", pace_text(rate)), tone));
        }
        if let Some(short) = short {
            parts.push(Part::new(short, Tone::Crit));
        }
        return parts;
    }
    let goal = match burn {
        Some((rate, due)) => format!("needs {} until {}", pace_text(rate), clock_at(view, due)),
        None => format!("until {}", clock_at(view, step.deadline_at)),
    };
    vec![
        Part::new(who(candidate), Tone::Plain),
        Part::new(&step.plain_label, Tone::Plain),
        Part::new(format!("{}{goal}", route_plan_prefix(route)), Tone::Strong),
    ]
}

fn look_at(view: &UsageView, columns: usize, compact: bool) -> Vec<Vec<Part>> {
    let mut failed = Vec::new();
    let mut unread = Vec::new();
    let mut old = Vec::new();
    let mut browser = 0;
    if compact {
        for (group, account) in view.accounts() {
            if matches!(account.outcome, LastOutcome::Failed { .. }) {
                failed.push(format!(
                    "{} · {}",
                    group.name,
                    text::account_identity_text(group, account)
                ));
            }
        }
    }
    for (group, account) in canonical_accounts(view) {
        if matches!(account.outcome, LastOutcome::Failed { .. }) {
            if !compact {
                failed.push(name_of(group, account));
            }
            continue;
        }
        let name = name_of(group, account);
        match account.freshness {
            FreshnessState::NeverRead => unread.push(name),
            FreshnessState::Stale { fetched_at } | FreshnessState::PastReset { fetched_at, .. } => {
                if compact && account.acquisition == AcquisitionMode::BrowserCapture {
                    browser += 1;
                } else {
                    old.push((fetched_at, name));
                }
            }
            FreshnessState::Fresh { .. } => {}
        }
    }
    let room = columns.saturating_sub(TAG_WIDTH);
    let mut entries: Vec<_> = if compact {
        let mut entries = Vec::new();
        if !failed.is_empty() {
            let mut failure = vec![Part::new(
                text::plural(failed.len(), "failed reading"),
                Tone::Crit,
            )];
            if let [name] = failed.as_slice() {
                failure.push(Part::new(name, Tone::Plain));
            }
            entries.push(failure);
        }
        if !unread.is_empty() {
            entries.push(vec![Part::new(
                format!("{} never read", text::plural(unread.len(), "account")),
                Tone::Warn,
            )]);
        }
        if browser > 0 {
            entries.push(vec![Part::new(
                text::plural(browser, "old browser reading"),
                Tone::Warn,
            )]);
        }
        entries
    } else {
        [("failed reading", failed), ("never read", unread)]
            .into_iter()
            .filter(|(_, names)| !names.is_empty())
            .map(|(cause, names)| named(cause, &names, room))
            .collect()
    };
    if old.is_empty() {
        return entries;
    }
    if compact && old.len() > 1 {
        entries.push(vec![Part::new(
            text::plural(old.len(), "old reading"),
            Tone::Warn,
        )]);
        return entries;
    }
    old.sort();
    let old = old
        .into_iter()
        .map(|(fetched_at, name)| {
            let age = text::rel(view.now.0.saturating_sub(fetched_at));
            format!("{name} ({age})")
        })
        .collect::<Vec<_>>();
    entries.push(named("old reading", &old, room));
    entries
}

fn named(cause: &str, names: &[String], room: usize) -> Vec<Part> {
    let more = names.len().saturating_sub(NAMES_SHOWN);
    std::iter::once(Part::new(cause, Tone::Warn))
        .chain(
            names
                .iter()
                .take(NAMES_SHOWN)
                .map(|name| Part::new(text::truncate(name, room), Tone::Plain)),
        )
        .chain((more > 0).then(|| Part::new(format!("{more} more"), Tone::Dim)))
        .collect()
}

fn name_of(group: &ProviderGroup, account: &AccountQuota) -> String {
    let identity: String = text::account_identity_spans(group, account)
        .iter()
        .map(|span| span.text.as_str())
        .collect();
    format!("{} {}", group.name, identity.replace(" · ", " "))
}
