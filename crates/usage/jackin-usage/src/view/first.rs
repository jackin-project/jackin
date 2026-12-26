// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::model::{AccountQuota, Note, ProviderGroup, UsageView};
use super::priority::{
    Candidate, SpendKind, canonical_accounts, clock_at, pace_text, spend_priority_candidates,
    start_text,
};
use super::render::{Ctx, Line, Span, Tone};
use super::text::{self, Part};
use super::timing::StartState;
use crate::state::{FreshnessState, LastOutcome};

const TAG_WIDTH: usize = 9;
const NAMES_SHOWN: usize = 3;

pub fn spend_summary_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let candidates = spend_priority_candidates(view);
    let (claims, others): (Vec<_>, Vec<_>) = candidates
        .iter()
        .partition(|candidate| is_claimable(view, candidate));
    let mut now: Vec<Vec<Part>> = others
        .iter()
        .filter(|candidate| candidate.row.start == StartState::Now)
        .map(|candidate| start_parts(view, candidate))
        .collect();
    if now.is_empty()
        && let Some(next) = others.iter().find(|candidate| !candidate.row.spare)
    {
        let row = &next.row;
        let (start, _) = start_text(view, row.start, row.start_by, row.available_at);
        now.push(vec![
            Part::new("nothing has to start yet", Tone::Dim),
            Part::new(format!("next: {}, {start}", who(next)), Tone::Plain),
        ]);
    }
    let claims = claims
        .iter()
        .map(|candidate| claim_parts(view, candidate))
        .collect();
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

fn is_claimable(view: &UsageView, candidate: &Candidate) -> bool {
    candidate.steps.first().is_some_and(|step| {
        step.kind == SpendKind::ResetCredit
            && step.carries_work()
            && step.available_at.is_none_or(|at| at <= view.now)
    })
}

fn who(candidate: &Candidate) -> String {
    format!("{} · {}", candidate.row.provider, candidate.row.account)
}

fn start_parts(view: &UsageView, candidate: &Candidate) -> Vec<Part> {
    let row = &candidate.row;
    let until = format!("until {}", clock_at(view, row.deadline_at));
    let goal = row.required_pct_per_hour.map_or(until.clone(), |rate| {
        format!("needs {} {until}", pace_text(rate))
    });
    vec![
        Part::new(who(candidate), Tone::Plain),
        Part::new(&row.spendable, Tone::Plain),
        Part::new(goal, Tone::Strong),
    ]
}

fn claim_parts(view: &UsageView, candidate: &Candidate) -> Vec<Part> {
    let step = &candidate.steps[0];
    vec![
        Part::new(who(candidate), Tone::Plain),
        Part::new(&step.plain_label, Tone::Plain),
        Part::new(
            format!("by {}", clock_at(view, step.deadline_at)),
            Tone::Strong,
        ),
    ]
}

fn look_at(view: &UsageView, columns: usize) -> Vec<Vec<Part>> {
    let mut failed = Vec::new();
    let mut unread = Vec::new();
    let mut old = Vec::new();
    let mut undated = Vec::new();
    for (group, account) in canonical_accounts(view) {
        let name = name_of(group, account);
        if has_undated_balance(account) {
            undated.push(name.clone());
        }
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
        ("balance without an end date", undated),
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

fn has_undated_balance(account: &AccountQuota) -> bool {
    account.notes.iter().any(|note| {
        matches!(note, Note::Balance { key, amount, expires_at: None, .. }
            if key != "payAsYouGo" && amount.is_finite() && *amount > 0.0)
    })
}
