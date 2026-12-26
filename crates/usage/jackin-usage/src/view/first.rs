// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::model::{AccountQuota, ProviderGroup, UsageView};
use super::priority::{
    Candidate, SpendKind, SpendRoute, Step, canonical_accounts, clock_at, pace_text,
    route_plan_prefix, spend_priority_candidates, start_text, windows_start_now,
};
use super::render::{Ctx, Line, Span, Tone};
use super::text::{self, Part};
use super::timing::StartState;
use crate::state::{FreshnessState, LastOutcome};

const TAG_WIDTH: usize = 9;
const NAMES_SHOWN: usize = 3;

pub fn spend_summary_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let candidates = spend_priority_candidates(view);
    let mut now: Vec<Vec<Part>> = candidates
        .iter()
        .flat_map(|candidate| {
            starting_steps(view, candidate)
                .into_iter()
                .map(|step| start_parts(view, candidate, step))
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
        now.push(vec![
            Part::new("nothing has to start yet", Tone::Dim),
            Part::new(format!("next: {}, {start}", who(next)), Tone::Plain),
        ]);
    }
    [
        ("Now", Tone::Strong, now),
        ("Look at", Tone::Warn, look_at(view, ctx.columns())),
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
    let is_window_due = starting.is_empty() || windows_start_now(view.now, &candidate.steps);
    if is_window_due {
        let before_a_reset = candidate
            .steps
            .iter()
            .take_while(|step| step.kind != SpendKind::ResetCredit || !step.carries_work());
        let (windows, balances): (Vec<&Step>, Vec<&Step>) = before_a_reset
            .filter(open)
            .partition(|step| step.kind == SpendKind::QuotaWindow);
        starting.extend(windows.first());
        if starting.is_empty() {
            starting.extend(balances.first());
        }
    }
    starting
}

fn who(candidate: &Candidate) -> String {
    format!("{} · {}", candidate.row.provider, candidate.row.account)
}

fn start_parts(view: &UsageView, candidate: &Candidate, step: &Step) -> Vec<Part> {
    let route = candidate.row.route;
    let burn = step
        .required_burn()
        .filter(|_| route == SpendRoute::RunningClient);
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

fn look_at(view: &UsageView, columns: usize) -> Vec<Vec<Part>> {
    let mut failed = Vec::new();
    let mut unread = Vec::new();
    let mut old = Vec::new();
    for (group, account) in canonical_accounts(view) {
        let name = name_of(group, account);
        if matches!(account.outcome, LastOutcome::Failed { .. }) {
            failed.push(name);
            continue;
        }
        match account.freshness {
            FreshnessState::NeverRead => unread.push(name),
            FreshnessState::Stale { fetched_at } | FreshnessState::PastReset { fetched_at, .. } => {
                old.push((fetched_at, name));
            }
            FreshnessState::Fresh { .. } => {}
        }
    }
    old.sort();
    let old = old
        .into_iter()
        .map(|(fetched_at, name)| {
            let age = text::rel(view.now.0.saturating_sub(fetched_at));
            format!("{name} ({age})")
        })
        .collect();
    let room = columns.saturating_sub(TAG_WIDTH);
    [
        ("failed reading", failed),
        ("never read", unread),
        ("old reading", old),
    ]
    .into_iter()
    .filter(|(_, names)| !names.is_empty())
    .map(|(cause, names)| named(cause, &names, room))
    .collect()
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
