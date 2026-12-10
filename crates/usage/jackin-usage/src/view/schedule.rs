// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use super::model::UsageView;
use super::priority::{
    Candidate, DAY, SpendKind, SpendRoute, Step, StepPace, UrgencyTier, candidate_metrics,
    deadline_date, round2, seconds_left, spend_priority_candidates,
};
use super::render::{self, Ctx, Line, Span, Tone};
use super::text::{self, Part};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleActionKind {
    Wait,
    Burn,
    RedeemReset,
    SpendBalance,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchedulePhase {
    pub kind: ScheduleActionKind,
    pub starts_at: Timestamp,
    pub ends_at: Option<Timestamp>,
    pub target_pct_per_hour: Option<f64>,
    pub reset_number: Option<usize>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountSpendPlan {
    pub rank: usize,
    pub account_id: Uuid,
    pub provider: String,
    pub account: String,
    pub route: SpendRoute,
    pub urgency: UrgencyTier,
    pub current_action: String,
    pub phases: Vec<SchedulePhase>,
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
        return Vec::new();
    }
    let columns = ctx.columns();
    let (running, other): (Vec<_>, Vec<_>) = plans
        .into_iter()
        .partition(|plan| plan.route == SpendRoute::RunningClient);
    let mut lines = vec![Line::of(vec![Span::strong("Spend when")])];
    if !running.is_empty() {
        lines.push(Line::blank());
        lines.push(Line::of(vec![Span::strong(format!(
            "Running clients ({})",
            running.len()
        ))]));
        for (index, plan) in running.iter().enumerate() {
            if index > 0 {
                lines.push(Line::blank());
            }
            lines.extend(plan_lines(plan, columns));
        }
    }
    if !other.is_empty() {
        lines.push(Line::blank());
        lines.push(Line::of(vec![Span::strong(format!(
            "Other clients ({})",
            other.len()
        ))]));
        for (index, plan) in other.iter().enumerate() {
            if index > 0 {
                lines.push(Line::blank());
            }
            lines.extend(plan_lines(plan, columns));
        }
    }
    lines
}

fn account_plan(view: &UsageView, candidate: &Candidate) -> AccountSpendPlan {
    let route = candidate.row.route;
    let steps = &candidate.steps;
    let mut consumed = vec![false; steps.len()];
    let mut phases = Vec::new();
    let mut best_active: Option<((UrgencyTier, Timestamp, i64), String)> = None;
    let mut wait_fallback: Option<((bool, i64, UrgencyTier), String)> = None;

    for index in 0..steps.len() {
        if consumed[index] {
            continue;
        }
        let step = &steps[index];
        let unit_start = phases.len();
        let action = emit_step_unit(view, steps, &mut consumed, index, route, &mut phases);
        let unit_urgency = candidate_metrics(view, step, route).0;
        let first_active = phases[unit_start..]
            .iter()
            .filter(|phase| {
                phase.starts_at <= view.now && !matches!(phase.kind, ScheduleActionKind::Wait)
            })
            .min_by_key(|phase| (phase.starts_at, phase.ends_at.map_or(i64::MAX, |t| t.0)));
        if let Some(active_phase) = first_active {
            let key = (
                unit_urgency,
                active_phase.starts_at,
                active_phase.ends_at.map_or(i64::MAX, |t| t.0),
            );
            if best_active
                .as_ref()
                .is_none_or(|(best_key, _)| key < *best_key)
            {
                best_active = Some((key, action));
            }
        } else {
            let has_wait = phases[unit_start..]
                .iter()
                .any(|phase| matches!(phase.kind, ScheduleActionKind::Wait));
            let wait_ends_at = phases[unit_start..]
                .iter()
                .filter_map(|phase| match phase.kind {
                    ScheduleActionKind::Wait => phase.ends_at.map(|t| t.0),
                    ScheduleActionKind::Burn
                    | ScheduleActionKind::RedeemReset
                    | ScheduleActionKind::SpendBalance => Some(phase.starts_at.0),
                })
                .min()
                .unwrap_or(i64::MAX);
            let wait_key = (!has_wait, wait_ends_at, unit_urgency);
            if wait_fallback
                .as_ref()
                .is_none_or(|(best_key, _)| wait_key < *best_key)
            {
                wait_fallback = Some((wait_key, action));
            }
        }
    }

    let mut ordered: Vec<(usize, SchedulePhase)> = phases.into_iter().enumerate().collect();
    ordered.sort_by_key(|(causal_idx, phase)| {
        (
            phase.starts_at,
            matches!(phase.kind, ScheduleActionKind::Wait),
            phase.ends_at.map_or(i64::MAX, |t| t.0),
            *causal_idx,
        )
    });
    let phases = ordered.into_iter().map(|(_, phase)| phase).collect();

    let mut current_action = best_active
        .map(|(_, action)| action)
        .or_else(|| wait_fallback.map(|(_, action)| action))
        .unwrap_or_default();
    if candidate.failed {
        current_action.push_str(" (stale)");
    }

    AccountSpendPlan {
        rank: candidate.row.rank,
        account_id: candidate.row.account_id,
        provider: candidate.row.provider.clone(),
        account: candidate.row.account.clone(),
        route,
        urgency: candidate.row.urgency,
        current_action,
        phases,
    }
}

fn emit_step_unit(
    view: &UsageView,
    steps: &[Step],
    consumed: &mut [bool],
    index: usize,
    route: SpendRoute,
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let step = &steps[index];
    match &step.pace {
        StepPace::CappedBranch1 {
            name,
            resets_at,
            reset_expires_at,
            ..
        } if step.kind == SpendKind::QuotaWindow => {
            let resets = collect_pool_resets(steps, consumed, index + 1, |other| {
                matches!(
                    &other.pace,
                    StepPace::CappedBranch1 {
                        name: n,
                        resets_at: r,
                        reset_expires_at: e,
                        ..
                    } if n == name && r == resets_at && e == reset_expires_at
                )
            });
            emit_capped_branch1(
                view,
                step,
                route,
                name,
                *resets_at,
                *reset_expires_at,
                &resets,
                phases,
            )
        }
        StepPace::CappedBranch2 {
            name,
            burn_start,
            reset_expires_at,
            resets_at,
            ..
        } => emit_capped_branch2(
            view,
            steps,
            consumed,
            index,
            route,
            name,
            *burn_start,
            *reset_expires_at,
            *resets_at,
            phases,
        ),
        StepPace::ActiveQuota {
            name,
            resets_at,
            collision,
            ..
        } => emit_active_quota(
            view, steps, consumed, index, route, name, *resets_at, *collision, phases,
        ),
        StepPace::ResetCredit | StepPace::BufferReset { .. } | StepPace::CappedBranch1 { .. } => {
            let starts_at = match &step.pace {
                StepPace::CappedBranch1 { resets_at, .. } => (*resets_at).max(view.now),
                StepPace::BufferReset { starts_at } => {
                    starts_at.map_or(view.now, |ts| ts.max(view.now))
                }
                _ => view.now,
            };
            emit_reset_step_phases(
                view,
                &step.reset_numbers,
                starts_at,
                step.deadline_at,
                phases,
            )
        }
        StepPace::ExpiringBalance => {
            let date = deadline_date(view, step.deadline_at);
            let action = balance_action(route, &step.plain_label, &date);
            phases.push(SchedulePhase {
                kind: ScheduleActionKind::SpendBalance,
                starts_at: view.now,
                ends_at: Some(step.deadline_at),
                target_pct_per_hour: None,
                reset_number: None,
                summary: action.clone(),
            });
            action
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "capped branch 1 phase emitter")]
fn emit_capped_branch1(
    view: &UsageView,
    step: &Step,
    route: SpendRoute,
    name: &str,
    resets_at: Timestamp,
    reset_expires_at: Timestamp,
    resets: &[(Timestamp, usize)],
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let first = resets.first().copied();
    let first_deadline = first.map_or(reset_expires_at, |(deadline, _)| deadline);
    let reset_number = first.map(|(_, num)| num);
    let rate = suffix_chained_burn_rate(route, resets, resets_at, 0, false)
        .or_else(|| candidate_metrics(view, step, route).1);
    let rate_text = format_rate(rate);
    let clock = deadline_date(view, resets_at);
    let date = deadline_date(view, first_deadline);
    let reset_tag = reset_label(reset_number);

    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Wait,
        starts_at: view.now,
        ends_at: Some(resets_at),
        target_pct_per_hour: None,
        reset_number: None,
        summary: format!("Wait until {clock} for {name} reset"),
    });
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: resets_at,
        ends_at: Some(first_deadline),
        target_pct_per_hour: rate.map(round2),
        reset_number: None,
        summary: format!("Burn {name} to cap at {rate_text} before {date}"),
    });
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::RedeemReset,
        starts_at: resets_at,
        ends_at: Some(first_deadline),
        target_pct_per_hour: None,
        reset_number,
        summary: format!("Redeem {reset_tag} at cap before {date}"),
    });
    for (idx, &(deadline_k, num_k)) in resets.iter().enumerate().skip(1) {
        let rate_k = suffix_chained_burn_rate(route, resets, resets_at, idx, false);
        emit_chained_burn_and_redeem(view, name, num_k, resets_at, deadline_k, rate_k, phases);
    }
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: resets_at,
        ends_at: None,
        target_pct_per_hour: None,
        reset_number: None,
        summary: format!("Burn fresh {name} window"),
    });

    format!(
        "Wait until {clock} for {name} reset, then burn at {rate_text} & redeem {reset_tag} before {date}"
    )
}

#[expect(clippy::too_many_arguments, reason = "capped branch 2 phase emitter")]
fn emit_capped_branch2(
    view: &UsageView,
    steps: &[Step],
    consumed: &mut [bool],
    index: usize,
    route: SpendRoute,
    name: &str,
    burn_start: Timestamp,
    reset_expires_at: Timestamp,
    resets_at: Timestamp,
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let step = &steps[index];
    let same_pool = |other: &Step| {
        matches!(
            &other.pace,
            StepPace::CappedBranch2 {
                name: n,
                burn_start: b,
                reset_expires_at: e,
                resets_at: r,
                ..
            } if n == name && *b == burn_start && *e == reset_expires_at && *r == resets_at
        )
    };

    if step.kind == SpendKind::QuotaWindow
        && step.deadline_at == burn_start
        && burn_start > view.now
    {
        let resets = collect_pool_resets(steps, consumed, index + 1, same_pool);
        if let Some(k) = find_partner(steps, consumed, index + 1, |other| {
            other.kind == SpendKind::QuotaWindow
                && other.deadline_at == resets_at
                && same_pool(other)
        }) {
            consumed[k] = true;
        }
        let wait_clock = deadline_date(view, burn_start);
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Wait,
            starts_at: view.now,
            ends_at: Some(burn_start),
            target_pct_per_hour: None,
            reset_number: None,
            summary: format!("Wait until {wait_clock} for reset"),
        });
        let (date, rate_text, reset_tag, _) = emit_branch2_resets_and_burn(
            view,
            step,
            route,
            name,
            burn_start,
            reset_expires_at,
            resets_at,
            &resets,
            phases,
        );
        return format!(
            "Wait until {wait_clock} for reset, then redeem {reset_tag} before {date} & burn {name} at {rate_text}"
        );
    }

    if step.kind == SpendKind::ResetCredit
        && step.deadline_at == reset_expires_at
        && let Some(k) = find_partner(steps, consumed, index + 1, |other| {
            other.kind == SpendKind::QuotaWindow
                && other.deadline_at == resets_at
                && same_pool(other)
        })
    {
        consumed[k] = true;
        let mut resets: Vec<(Timestamp, usize)> = step
            .reset_numbers
            .iter()
            .map(|&num| (step.deadline_at, num))
            .collect();
        resets.extend(collect_pool_resets(steps, consumed, index + 1, same_pool));
        resets.sort_by_key(|&(deadline, num)| (deadline, num));
        let (date, rate_text, reset_tag, until) = emit_branch2_resets_and_burn(
            view,
            step,
            route,
            name,
            burn_start,
            reset_expires_at,
            resets_at,
            &resets,
            phases,
        );
        return format!(
            "Redeem {reset_tag} before {date}, then burn {name} at {rate_text} until {until}"
        );
    }

    emit_reset_step_phases(
        view,
        &step.reset_numbers,
        burn_start.max(view.now),
        step.deadline_at,
        phases,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "capped branch 2 reset chain and burn emitter"
)]
fn emit_branch2_resets_and_burn(
    view: &UsageView,
    step: &Step,
    route: SpendRoute,
    name: &str,
    burn_start: Timestamp,
    reset_expires_at: Timestamp,
    resets_at: Timestamp,
    resets: &[(Timestamp, usize)],
    phases: &mut Vec<SchedulePhase>,
) -> (String, String, String, String) {
    let first = resets.first().copied();
    let first_deadline = first.map_or(reset_expires_at, |(deadline, _)| deadline);
    let reset_number = first.map(|(_, num)| num);
    let date = deadline_date(view, first_deadline);
    let reset_tag = reset_label(reset_number);
    let post_start = resets_at.max(burn_start);

    phases.push(SchedulePhase {
        kind: ScheduleActionKind::RedeemReset,
        starts_at: burn_start,
        ends_at: Some(first_deadline),
        target_pct_per_hour: None,
        reset_number,
        summary: format!("Redeem {reset_tag} before {date}"),
    });
    let split = resets.partition_point(|&(deadline, _)| deadline <= resets_at);
    let (pre_resets, post_resets) = resets.split_at(split);
    for (idx, &(deadline_k, num_k)) in pre_resets.iter().enumerate().skip(1) {
        let chained_rate = suffix_chained_burn_rate(route, pre_resets, burn_start, idx, true);
        emit_chained_burn_and_redeem(
            view,
            name,
            num_k,
            burn_start,
            deadline_k,
            chained_rate,
            phases,
        );
    }
    let rate = candidate_metrics(view, step, route).1;
    let rate_text = format_rate(rate);
    let until = deadline_date(view, resets_at);
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: burn_start,
        ends_at: Some(resets_at),
        target_pct_per_hour: rate.map(round2),
        reset_number: None,
        summary: format!("Burn {name} at {rate_text} until {until}"),
    });
    for (idx, &(deadline_k, num_k)) in post_resets.iter().enumerate() {
        let chained_rate = suffix_chained_burn_rate(route, post_resets, post_start, idx, false);
        emit_chained_burn_and_redeem(
            view,
            name,
            num_k,
            post_start,
            deadline_k,
            chained_rate,
            phases,
        );
    }
    if !post_resets.is_empty() {
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Burn,
            starts_at: post_start,
            ends_at: None,
            target_pct_per_hour: None,
            reset_number: None,
            summary: format!("Burn fresh {name} window"),
        });
    }
    (date, rate_text, reset_tag, until)
}

#[expect(clippy::too_many_arguments, reason = "active quota phase emitter")]
fn emit_active_quota(
    view: &UsageView,
    steps: &[Step],
    consumed: &mut [bool],
    index: usize,
    route: SpendRoute,
    name: &str,
    resets_at: Timestamp,
    collision: Option<Timestamp>,
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let step = &steps[index];
    let same_pool = |other: &Step| {
        matches!(
            &other.pace,
            StepPace::ActiveQuota {
                name: n,
                resets_at: r,
                collision: c,
                ..
            } if n == name && *r == resets_at && *c == collision
        )
    };

    if step.kind == SpendKind::ResetCredit {
        if let Some(j) = find_partner(steps, consumed, index + 1, |other| {
            other.kind == SpendKind::QuotaWindow && same_pool(other)
        }) {
            consumed[j] = true;
            let clear_at = step.deadline_at;
            let date = deadline_date(view, clear_at);
            let until = deadline_date(view, resets_at);
            let req = (route == SpendRoute::RunningClient).then(|| {
                let hours = seconds_left(view, resets_at).max(1) as f64 / 3600.0;
                100.0 / hours
            });
            let rate_text = format_rate(req);
            let reset_number = step.reset_numbers.first().copied();
            let reset_tag = reset_label(reset_number);

            phases.push(SchedulePhase {
                kind: ScheduleActionKind::RedeemReset,
                starts_at: view.now,
                ends_at: Some(clear_at),
                target_pct_per_hour: None,
                reset_number,
                summary: format!("Redeem {reset_tag} before {date}"),
            });
            emit_chained_post_redeem(
                view,
                name,
                &step.reset_numbers,
                view.now,
                clear_at,
                route,
                phases,
            );
            phases.push(SchedulePhase {
                kind: ScheduleActionKind::Burn,
                starts_at: view.now,
                ends_at: Some(resets_at),
                target_pct_per_hour: req.map(round2),
                reset_number: None,
                summary: format!("Burn {name} at {rate_text} until {until}"),
            });

            return format!(
                "Redeem {reset_tag} before {date}, then burn {name} at {rate_text} until {until}"
            );
        }

        return emit_reset_step_phases(
            view,
            &step.reset_numbers,
            view.now,
            step.deadline_at,
            phases,
        );
    }

    let req = candidate_metrics(view, step, route).1;
    let rate_text = format_rate(req);

    if collision.is_some()
        && let Some(j) = find_partner(steps, consumed, index + 1, |other| {
            other.kind == SpendKind::ResetCredit && same_pool(other)
        })
    {
        consumed[j] = true;
        return emit_active_colliding(view, step, &steps[j], route, name, resets_at, req, phases);
    }

    let until = deadline_date(view, resets_at);
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: view.now,
        ends_at: Some(resets_at),
        target_pct_per_hour: req.map(round2),
        reset_number: None,
        summary: format!("Burn {name} at {rate_text} until {until}"),
    });
    format!("Burn {name} now at {rate_text} until {until}")
}

#[expect(
    clippy::too_many_arguments,
    reason = "colliding active quota phase emitter"
)]
fn emit_active_colliding(
    view: &UsageView,
    step: &Step,
    reset_step: &Step,
    route: SpendRoute,
    name: &str,
    resets_at: Timestamp,
    req: Option<f64>,
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let reset_expires_at = reset_step.deadline_at;
    let effective = resets_at.min(reset_expires_at);
    let clock = deadline_date(view, effective);
    let reset_number = reset_step.reset_numbers.first().copied();
    let reset_tag = reset_label(reset_number);

    let post_reset_chained = reset_step.reset_numbers.len() > 1 && resets_at < reset_expires_at;
    let req = if !post_reset_chained
        && reset_step.reset_numbers.len() > 1
        && let StepPace::ActiveQuota { used, .. } = step.pace
    {
        let total_pct = ((1.0 - used) + (reset_step.reset_numbers.len() - 1) as f64) * 100.0;
        chained_burn_rate(route, total_pct, view.now, effective)
    } else {
        req
    };
    let rate_text = format_rate(req);

    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: view.now,
        ends_at: Some(effective),
        target_pct_per_hour: req.map(round2),
        reset_number: None,
        summary: format!("Burn {name} to cap at {rate_text} before {clock}"),
    });

    let fresh_start = if post_reset_chained {
        let post_start = resets_at.max(view.now);
        let post_rate = chained_burn_rate(
            route,
            100.0 * reset_step.reset_numbers.len() as f64,
            post_start,
            reset_expires_at,
        );
        emit_chained_quota_resets(
            view,
            name,
            &reset_step.reset_numbers,
            post_start,
            reset_expires_at,
            post_rate,
            phases,
        );
        post_start
    } else {
        let reset_date = deadline_date(view, reset_expires_at);
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::RedeemReset,
            starts_at: view.now,
            ends_at: Some(reset_expires_at),
            target_pct_per_hour: None,
            reset_number,
            summary: format!("Redeem {reset_tag} before {reset_date}"),
        });
        if let Some((_, extra_numbers)) = reset_step.reset_numbers.split_first()
            && !extra_numbers.is_empty()
        {
            emit_chained_quota_resets(
                view,
                name,
                extra_numbers,
                view.now,
                reset_expires_at,
                req,
                phases,
            );
        }
        view.now
    };

    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: fresh_start,
        ends_at: Some(resets_at.max(reset_expires_at)),
        target_pct_per_hour: None,
        reset_number: None,
        summary: format!("Burn fresh {name} window"),
    });

    format!("Burn {name} to cap at {rate_text} before {clock}, redeem {reset_tag}, then burn")
}

fn find_partner(
    steps: &[Step],
    consumed: &[bool],
    start: usize,
    predicate: impl Fn(&Step) -> bool,
) -> Option<usize> {
    (start..steps.len()).find(|&idx| !consumed[idx] && predicate(&steps[idx]))
}

fn collect_pool_resets(
    steps: &[Step],
    consumed: &mut [bool],
    start: usize,
    predicate: impl Fn(&Step) -> bool,
) -> Vec<(Timestamp, usize)> {
    let mut resets = Vec::new();
    for idx in start..steps.len() {
        if !consumed[idx] && steps[idx].kind == SpendKind::ResetCredit && predicate(&steps[idx]) {
            consumed[idx] = true;
            for &num in &steps[idx].reset_numbers {
                resets.push((steps[idx].deadline_at, num));
            }
        }
    }
    resets.sort_by_key(|&(deadline, num)| (deadline, num));
    resets
}

fn suffix_chained_burn_rate(
    route: SpendRoute,
    resets: &[(Timestamp, usize)],
    start: Timestamp,
    from_idx: usize,
    free_first: bool,
) -> Option<f64> {
    let free = usize::from(free_first);
    resets[from_idx..]
        .iter()
        .filter_map(|&(deadline_j, _)| {
            let count = resets
                .iter()
                .filter(|&&(deadline, _)| deadline <= deadline_j)
                .count()
                .saturating_sub(free);
            chained_burn_rate(route, 100.0 * count as f64, start, deadline_j)
        })
        .max_by(f64::total_cmp)
}

fn chained_burn_rate(
    route: SpendRoute,
    total_pct: f64,
    starts_at: Timestamp,
    ends_at: Timestamp,
) -> Option<f64> {
    (route == SpendRoute::RunningClient).then(|| {
        let burn_hours = ends_at.0.saturating_sub(starts_at.0).max(1) as f64 / 3600.0;
        total_pct / burn_hours
    })
}

fn emit_chained_post_redeem(
    view: &UsageView,
    name: &str,
    reset_numbers: &[usize],
    starts_at: Timestamp,
    ends_at: Timestamp,
    route: SpendRoute,
    phases: &mut Vec<SchedulePhase>,
) {
    let Some((_, extra_numbers)) = reset_numbers.split_first() else {
        return;
    };
    if extra_numbers.is_empty() {
        return;
    }
    let chained_rate = chained_burn_rate(
        route,
        100.0 * extra_numbers.len() as f64,
        starts_at,
        ends_at,
    );
    emit_chained_quota_resets(
        view,
        name,
        extra_numbers,
        starts_at,
        ends_at,
        chained_rate,
        phases,
    );
}

fn emit_chained_quota_resets(
    view: &UsageView,
    name: &str,
    extra_numbers: &[usize],
    starts_at: Timestamp,
    ends_at: Timestamp,
    rate: Option<f64>,
    phases: &mut Vec<SchedulePhase>,
) {
    for &number in extra_numbers {
        emit_chained_burn_and_redeem(view, name, number, starts_at, ends_at, rate, phases);
    }
}

fn emit_chained_burn_and_redeem(
    view: &UsageView,
    name: &str,
    number: usize,
    starts_at: Timestamp,
    ends_at: Timestamp,
    rate: Option<f64>,
    phases: &mut Vec<SchedulePhase>,
) {
    let date = deadline_date(view, ends_at);
    let rate_text = format_rate(rate);
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at,
        ends_at: Some(ends_at),
        target_pct_per_hour: rate.map(round2),
        reset_number: None,
        summary: format!("Burn {name} to cap at {rate_text} before {date}"),
    });
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::RedeemReset,
        starts_at,
        ends_at: Some(ends_at),
        target_pct_per_hour: None,
        reset_number: Some(number),
        summary: reset_action(view, ends_at, Some(number)),
    });
}

fn emit_extra_resets(
    view: &UsageView,
    extra_numbers: &[usize],
    starts_at: Timestamp,
    ends_at: Timestamp,
    phases: &mut Vec<SchedulePhase>,
) {
    for &number in extra_numbers {
        let summary = reset_action(view, ends_at, Some(number));
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::RedeemReset,
            starts_at,
            ends_at: Some(ends_at),
            target_pct_per_hour: None,
            reset_number: Some(number),
            summary,
        });
    }
}

fn emit_reset_step_phases(
    view: &UsageView,
    reset_numbers: &[usize],
    starts_at: Timestamp,
    ends_at: Timestamp,
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let first = reset_numbers.first().copied();
    let action = reset_action(view, ends_at, first);
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::RedeemReset,
        starts_at,
        ends_at: Some(ends_at),
        target_pct_per_hour: None,
        reset_number: first,
        summary: action.clone(),
    });
    if reset_numbers.len() > 1 {
        emit_extra_resets(view, &reset_numbers[1..], starts_at, ends_at, phases);
    }
    action
}

fn format_rate(rate: Option<f64>) -> String {
    rate.map_or_else(
        || "steady pace".to_owned(),
        |value| format!("~{value:.1}%/h"),
    )
}

fn reset_label(reset_number: Option<usize>) -> String {
    reset_number.map_or_else(|| "reset".to_owned(), |n| format!("reset #{n}"))
}

fn reset_action(view: &UsageView, expires_at: Timestamp, reset_number: Option<usize>) -> String {
    let date = deadline_date(view, expires_at);
    let tag = reset_label(reset_number);
    if seconds_left(view, expires_at) > 3 * DAY {
        format!("Hold {tag} until cap; redeem before {date}")
    } else {
        format!("Redeem {tag} before {date}")
    }
}

fn balance_action(route: SpendRoute, label: &str, date: &str) -> String {
    match route {
        SpendRoute::RunningClient => format!("Spend {label} before {date}"),
        SpendRoute::ApiKey => format!("Route API key traffic to spend {label} before {date}"),
        SpendRoute::Browser => format!("Route browser usage to spend {label} before {date}"),
    }
}

fn route_suffix(route: SpendRoute) -> &'static str {
    match route {
        SpendRoute::RunningClient => "",
        SpendRoute::ApiKey => "  [API key]",
        SpendRoute::Browser => "  [Browser]",
    }
}

fn plan_lines(plan: &AccountSpendPlan, columns: usize) -> Vec<Line> {
    let rank = format!("  #{}  ", plan.rank);
    let suffix = route_suffix(plan.route);
    let fixed = text::width(&rank) + text::width(suffix);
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
    let mut lines = vec![Line::of(render::truncate_spans(head, columns))];
    let now_tone = match plan.urgency {
        UrgencyTier::UrgentNow => Tone::Crit,
        UrgencyTier::ActiveSoon => Tone::Warn,
        UrgencyTier::Low | UrgencyTier::OtherClient => Tone::Strong,
    };
    lines.extend(text::wrap(
        vec![Span::plain("      "), Span::new("Now: ", now_tone)],
        11,
        &[Part::new(&plan.current_action, Tone::Plain)],
        columns,
    ));
    for (index, phase) in plan.phases.iter().enumerate() {
        let number = format!("{}. ", index + 1);
        let indent = 6 + text::width(&number);
        lines.extend(text::wrap(
            vec![Span::plain("      "), Span::dim(number)],
            indent,
            &[Part::new(&phase.summary, Tone::Plain)],
            columns,
        ));
    }
    lines
}
