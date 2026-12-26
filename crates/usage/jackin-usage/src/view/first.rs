// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::model::{AccountQuota, Meter, ProviderGroup, Role, UsageView};
use super::priority::{
    Candidate, DAY, SpendKind, SpendRoute, Step, canonical_accounts, clock_at, is_long_window,
    pace_text, reset_matches_meter, route_plan_prefix, spend_priority_candidates, start_text,
    windows_start_now,
};
use super::render::{Ctx, Line, Span, Tone};
use super::resets::reset_credits;
use super::text::{self, Part};
use super::timing::{self, StartState};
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
            .filter_map(|step| Some((step, claim_reason(view, candidate, step)?)))
            .collect();
        let is_claimed = !found.is_empty();
        claims.extend(
            found
                .into_iter()
                .map(|(step, reason)| claim_parts(view, candidate, step, reason)),
        );
        now.extend(
            starting_steps(view, candidate, is_claimed)
                .into_iter()
                .map(|step| start_parts(view, candidate, step)),
        );
    }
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

#[derive(Clone, Copy)]
enum ClaimReason {
    Capped,
    ExpiresFirst,
}

fn claim_reason(view: &UsageView, candidate: &Candidate, step: &Step) -> Option<ClaimReason> {
    if step.kind != SpendKind::ResetCredit {
        return None;
    }
    let (_, account) = view.account(candidate.row.account_id)?;
    let (number, _) = step.reset_credits.first()?;
    let credit = reset_credits(account).find(|credit| credit.number() == *number)?;
    let matching: Vec<&Meter> = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|meter| {
            is_long_window(meter)
                && !meter.rolled_over
                && meter.live(view.now)
                && reset_matches_meter(&credit.kind, meter)
        })
        .collect();
    let has_overall = matching.iter().any(|meter| meter.role == Role::Overall);
    let targets: Vec<&Meter> = matching
        .into_iter()
        .filter(|meter| !has_overall || meter.role == Role::Overall)
        .collect();
    if targets.is_empty() {
        return None;
    }
    let burn = |meter: &Meter| {
        let left = 1.0 - meter.fraction().get();
        left * timing::full_burn_secs(meter.window_secs) as f64
    };
    if targets.iter().all(|meter| meter.fraction().get() >= 1.0) {
        let is_open = step.carries_work() && step.available_at.is_none_or(|at| at <= view.now);
        return is_open.then_some(ClaimReason::Capped);
    }
    let room = step.deadline_at.0.saturating_sub(view.now.0);
    let is_used = targets.iter().any(|meter| meter.fraction().get() > 0.0);
    let is_lost = room <= DAY && targets.iter().any(|meter| burn(meter) > room as f64);
    (is_used && is_lost).then_some(ClaimReason::ExpiresFirst)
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

fn claim_parts(
    view: &UsageView,
    candidate: &Candidate,
    step: &Step,
    reason: ClaimReason,
) -> Vec<Part> {
    let count: u128 = step.reset_credits.iter().map(|(_, count)| *count).sum();
    let what = if count > 1 {
        format!("claim one of {}", step.plain_label)
    } else {
        step.plain_label.clone()
    };
    let by = clock_at(view, step.deadline_at);
    let mut parts = vec![
        Part::new(who(candidate), Tone::Plain),
        Part::new(what, Tone::Plain),
    ];
    match reason {
        ClaimReason::Capped => parts.push(Part::new(format!("by {by}"), Tone::Strong)),
        ClaimReason::ExpiresFirst => parts.extend([
            Part::new("expires before the window is used up", Tone::Warn),
            Part::new(format!("claim last, by {by}"), Tone::Strong),
        ]),
    }
    parts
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
