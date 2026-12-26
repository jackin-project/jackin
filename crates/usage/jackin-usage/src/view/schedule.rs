// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use super::expected::{self, ExpectedMark};
use super::model::UsageView;
use super::priority::{
    Candidate, SpendKind, SpendRoute, Step, clock_at, spend_priority_candidates, start_text,
};
use super::render::{self, Ctx, Line, Span, Tone};
use super::text::{self, Part};
use super::timing::StartState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleActionKind {
    Burn,
    RedeemReset,
    SpendBalance,
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhaseCredit {
    pub number: usize,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchedulePhase {
    pub kind: ScheduleActionKind,
    pub starts_at: Timestamp,
    pub ends_at: Option<Timestamp>,
    pub target_pct_per_hour: Option<f64>,
    pub reset_credits: Vec<PhaseCredit>,
    pub summary: String,
    pub assumed_cover: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountSpendPlan {
    pub rank: usize,
    pub account_id: Uuid,
    pub provider: String,
    pub account: String,
    pub route: SpendRoute,
    pub start: StartState,
    pub start_by: Timestamp,
    pub available_at: Timestamp,
    pub current_action: String,
    pub phases: Vec<SchedulePhase>,
    pub expected: Option<ExpectedMark>,
}

pub fn spend_plan(view: &UsageView) -> Vec<AccountSpendPlan> {
    spend_priority_candidates(view)
        .into_iter()
        .map(|candidate| account_plan(view, &candidate))
        .collect()
}

pub fn spend_plan_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let plans = spend_plan(view);
    if plans.is_empty() {
        return expected::expected_lines(view, ctx.columns());
    }
    let columns = ctx.columns();
    let mut lines = vec![Line::of(vec![Span::strong("Spend when")])];
    for plan in &plans {
        lines.push(Line::blank());
        lines.extend(plan_lines(view, plan, columns));
    }
    let expected = expected::expected_lines(view, columns);
    if !expected.is_empty() {
        lines.push(Line::blank());
        lines.extend(expected);
    }
    lines
}

fn account_plan(view: &UsageView, candidate: &Candidate) -> AccountSpendPlan {
    let row = &candidate.row;
    let assumed_cover = candidate
        .allowance
        .as_ref()
        .is_some_and(|plan| plan.cover_basis.is_estimate());
    let phases: Vec<SchedulePhase> = candidate
        .steps
        .iter()
        .map(|step| phase(view, row.route, assumed_cover, step))
        .collect();
    let first = phases.first().map_or("", |phase| phase.summary.as_str());
    let current_action = match row.start {
        _ if phases
            .first()
            .is_some_and(|phase| phase.kind == ScheduleActionKind::Hold) =>
        {
            first.to_owned()
        }
        _ if phases.first().is_some_and(|phase| phase.assumed_cover) => {
            format!("Estimate only; check shared allowance: {first}")
        }
        StartState::Now => format!("Now: {first}"),
        StartState::By => format!("Start by {}: {first}", clock_at(view, row.start_by)),
        StartState::From if row.start_by > row.available_at => format!(
            "From {}, start by {}: {first}",
            clock_at(view, row.available_at),
            clock_at(view, row.start_by)
        ),
        StartState::From => format!("From {}: {first}", clock_at(view, row.available_at)),
    };
    AccountSpendPlan {
        rank: row.rank,
        account_id: row.account_id,
        provider: row.provider.clone(),
        account: row.account.clone(),
        route: row.route,
        start: row.start,
        start_by: row.start_by,
        available_at: row.available_at,
        current_action,
        phases,
        expected: row.expected.clone(),
    }
}

fn phase(view: &UsageView, route: SpendRoute, assumed_cover: bool, step: &Step) -> SchedulePhase {
    let kind = match step.kind {
        _ if step.on_hold => ScheduleActionKind::Hold,
        SpendKind::QuotaWindow => ScheduleActionKind::Burn,
        SpendKind::ResetCredit => ScheduleActionKind::RedeemReset,
        SpendKind::ExpiringBalance => ScheduleActionKind::SpendBalance,
    };
    let summary = match step.plan.split_once(". ") {
        Some((number, rest)) if number.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => &step.plan,
    };
    let (starts_at, ends_at) = step.window(view.now);
    SchedulePhase {
        kind,
        starts_at,
        ends_at: Some(ends_at),
        target_pct_per_hour: if route == SpendRoute::RunningClient
            && kind == ScheduleActionKind::Burn
        {
            step.required_rate()
        } else {
            None
        },
        reset_credits: step
            .reset_credits
            .iter()
            .map(|&(number, count)| PhaseCredit {
                number,
                count: u64::try_from(count).unwrap_or(u64::MAX),
            })
            .collect(),
        summary: summary.to_owned(),
        assumed_cover: (assumed_cover || step.cover_basis.is_estimate())
            && !step.clears_cover
            && matches!(
                kind,
                ScheduleActionKind::Burn | ScheduleActionKind::RedeemReset
            ),
    }
}

fn route_suffix(route: SpendRoute) -> &'static str {
    match route {
        SpendRoute::RunningClient => "",
        SpendRoute::ApiKey => "  [API key]",
        SpendRoute::Browser => "  [Browser]",
    }
}

fn plan_lines(view: &UsageView, plan: &AccountSpendPlan, columns: usize) -> Vec<Line> {
    let rank = if plan.rank == 0 {
        "  —  ".to_owned()
    } else {
        format!("  #{}  ", plan.rank)
    };
    let suffix = route_suffix(plan.route);
    let (start, start_tone) = if plan
        .phases
        .first()
        .is_some_and(|phase| phase.kind == ScheduleActionKind::Hold)
    {
        ("hold".to_owned(), Tone::Warn)
    } else if plan.phases.first().is_some_and(|phase| phase.assumed_cover) {
        ("estimate".to_owned(), Tone::Warn)
    } else {
        start_text(view, plan.start, plan.start_by, plan.available_at)
    };
    let start_suffix = format!("  · {start}");
    let fixed = text::width(&rank) + text::width(suffix) + text::width(&start_suffix);
    let identity = format!("{} · {}", plan.provider, plan.account);
    let identity = if fixed + text::width(&identity) <= columns {
        identity
    } else {
        let provider_w = text::width(&plan.provider);
        let sep_w = text::width(" · ");
        let avail = columns.saturating_sub(fixed);
        if provider_w + sep_w < avail {
            format!(
                "{} · {}",
                plan.provider,
                text::truncate(&plan.account, avail - provider_w - sep_w)
            )
        } else {
            text::truncate(&identity, avail)
        }
    };
    let mut head = vec![Span::strong(rank), Span::plain(identity)];
    if !suffix.is_empty() {
        head.push(Span::dim(suffix));
    }
    head.push(Span::dim("  · "));
    head.push(Span::new(start, start_tone));
    let mut lines = vec![Line::of(render::truncate_spans(head, columns))];
    lines.extend(text::wrap(
        vec![Span::plain("      ")],
        6,
        &[Part::new(&plan.current_action, Tone::Plain)],
        columns,
    ));
    for (index, phase) in plan.phases.iter().enumerate() {
        let number = format!("{}. ", index + 1);
        let indent = 6 + text::width(&number);
        let summary = if phase.assumed_cover {
            format!("Estimate only: {}", phase.summary)
        } else {
            phase.summary.clone()
        };
        lines.extend(text::wrap(
            vec![Span::plain("      "), Span::dim(number)],
            indent,
            &[Part::new(summary, Tone::Plain)],
            columns,
        ));
    }
    if let Some(mark) = &plan.expected {
        lines.extend(text::wrap(
            vec![Span::plain("      ")],
            6,
            &[Part::new(expected::mark_text(view, mark), Tone::Warn)],
            columns,
        ));
    }
    lines
}
