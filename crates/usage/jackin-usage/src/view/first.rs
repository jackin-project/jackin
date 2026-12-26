// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::model::{AccountQuota, ProviderGroup, UsageView};
use super::priority::{
    Candidate, DAY, ResetWindow, SpendKind, SpendRoute, Step, canonical_accounts, clock_at,
    pace_text, route_plan_prefix, spend_priority_candidates, start_text, windows_start_now,
};
use super::render::{Ctx, Line, Span, Tone};
use super::text::{self, Part};
use super::timing::StartState;
use crate::state::{FreshnessState, LastOutcome};

const TAG_WIDTH: usize = 9;
const NAMES_SHOWN: usize = 3;

pub fn spend_summary_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let candidates = spend_priority_candidates(view);
    let mut now = Vec::new();
    let mut claims = Vec::new();
    for candidate in &candidates {
        let found: Vec<_> = candidate
            .steps
            .iter()
            .filter(|step| is_claimable(view, step))
            .collect();
        let is_claimed = !found.is_empty();
        claims.extend(
            found
                .into_iter()
                .map(|step| claim_parts(view, candidate, step)),
        );
        now.extend(
            starting_steps(view, candidate, is_claimed)
                .into_iter()
                .map(|step| start_parts(view, candidate, step)),
        );
    }
    let expiring = candidates.iter().flat_map(|candidate| {
        candidate
            .steps
            .iter()
            .filter(|step| !is_claimable(view, step))
            .filter_map(|step| expiring_parts(view, candidate, step))
    });
    let attention = expiring.chain(look_at(view, ctx.columns())).collect();
    let next = candidates.iter().find(|candidate| {
        !candidate.row.spare
            && candidate
                .steps
                .first()
                .is_some_and(|step| step.kind != SpendKind::ResetCredit)
    });
    if now.is_empty()
        && claims.is_empty()
        && let Some(next) = next
    {
        let row = &next.row;
        let (start, _) = start_text(view, row.start, row.start_by, row.available_at);
        now.push(vec![
            Part::new("nothing has to start yet", Tone::Dim),
            Part::new(format!("next: {}, {start}", who(next)), Tone::Plain),
        ]);
    }
    [
        ("Now", Tone::Strong, now),
        ("Claim", Tone::Strong, claims),
        ("Look at", Tone::Warn, attention),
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

fn starting_steps<'a>(
    view: &UsageView,
    candidate: &'a Candidate,
    is_claimed: bool,
) -> Vec<&'a Step> {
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
    if is_window_due && !is_claimed {
        starting.extend(of_kind(SpendKind::QuotaWindow).find(open));
    }
    starting
}

fn is_claimable(view: &UsageView, step: &Step) -> bool {
    step.window == Some(ResetWindow::UsedUp)
        && step.carries_work()
        && step.available_at.is_none_or(|at| at <= view.now)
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

fn claim_parts(view: &UsageView, candidate: &Candidate, step: &Step) -> Vec<Part> {
    let count: u128 = step.reset_credits.iter().map(|(_, count)| *count).sum();
    let what = if count > 1 {
        format!("claim one of {}", step.plain_label)
    } else {
        step.plain_label.clone()
    };
    vec![
        Part::new(who(candidate), Tone::Plain),
        Part::new(what, Tone::Plain),
        Part::new(
            format!("by {}", clock_at(view, step.deadline_at)),
            Tone::Strong,
        ),
    ]
}

fn expiring_parts(view: &UsageView, candidate: &Candidate, step: &Step) -> Option<Vec<Part>> {
    let is_last_day = step.deadline_at.0.saturating_sub(view.now.0) <= DAY;
    let window = step.window.filter(|_| is_last_day)?;
    let share = match window {
        ResetWindow::Used(used) => format!("window {} used", text::percent(used)),
        ResetWindow::UsedUp | ResetWindow::Blocked => "window 100% used".to_owned(),
        ResetWindow::Unknown => "used share not known".to_owned(),
    };
    Some(vec![
        Part::new(
            format!(
                "saved reset expires {}, {share}",
                clock_at(view, step.deadline_at)
            ),
            Tone::Warn,
        ),
        Part::new(who(candidate), Tone::Plain),
    ])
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
