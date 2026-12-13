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

const MAX_EXPANDED_RESETS_PER_ACCOUNT: usize = 64;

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
    let mut sort_ends = Vec::new();
    let mut reset_budget = MAX_EXPANDED_RESETS_PER_ACCOUNT;
    let mut best_active: Option<((UrgencyTier, Timestamp, i64), String)> = None;
    let mut wait_fallback: Option<((bool, i64, UrgencyTier), String)> = None;

    for index in 0..steps.len() {
        if consumed[index] {
            continue;
        }
        let step = &steps[index];
        let unit_start = phases.len();
        let action = emit_step_unit(
            view,
            steps,
            &mut consumed,
            index,
            route,
            &mut reset_budget,
            &mut phases,
        );
        let unit_len = phases.len() - unit_start;
        if unit_len == 0 {
            continue;
        }
        let mut unit_ends: Vec<i64> = phases[unit_start..]
            .iter()
            .map(|phase| phase.ends_at.map_or(i64::MAX, |t| t.0))
            .collect();
        for idx in (0..unit_len.saturating_sub(1)).rev() {
            let cur = &phases[unit_start + idx];
            let next = &phases[unit_start + idx + 1];
            if cur.starts_at == next.starts_at
                && matches!(cur.kind, ScheduleActionKind::Wait)
                    == matches!(next.kind, ScheduleActionKind::Wait)
            {
                unit_ends[idx] = unit_ends[idx].min(unit_ends[idx + 1]);
            }
        }
        sort_ends.extend(unit_ends);
        let unit_urgency = candidate_metrics(view, step, route).0;
        let first_active = (unit_start..phases.len())
            .filter(|&i| {
                phases[i].starts_at <= view.now
                    && !matches!(phases[i].kind, ScheduleActionKind::Wait)
            })
            .min_by_key(|&i| (phases[i].starts_at, sort_ends[i]));
        if let Some(active_idx) = first_active {
            let key = (
                unit_urgency,
                phases[active_idx].starts_at,
                sort_ends[active_idx],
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

    let mut ordered: Vec<(usize, i64, SchedulePhase)> = phases
        .into_iter()
        .zip(sort_ends)
        .enumerate()
        .map(|(causal_idx, (phase, sort_end))| (causal_idx, sort_end, phase))
        .collect();
    ordered.sort_by_key(|(causal_idx, sort_end, phase)| {
        (
            phase.starts_at,
            matches!(phase.kind, ScheduleActionKind::Wait),
            *sort_end,
            *causal_idx,
        )
    });
    let phases = ordered.into_iter().map(|(_, _, phase)| phase).collect();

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
    budget: &mut usize,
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
            let resets = collect_pool_resets(
                steps,
                consumed,
                index + 1,
                |other| {
                    matches!(
                        &other.pace,
                        StepPace::CappedBranch1 {
                            name: n,
                            resets_at: r,
                            reset_expires_at: e,
                            ..
                        } if n == name && r == resets_at && e == reset_expires_at
                    )
                },
                budget,
            );
            emit_capped_branch1(view, route, name, *resets_at, &resets, phases)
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
            budget,
            phases,
        ),
        StepPace::ActiveQuota {
            name,
            resets_at,
            collision,
            unlocks_at,
            ..
        } => emit_active_quota(
            view,
            steps,
            consumed,
            index,
            route,
            name,
            *resets_at,
            *collision,
            *unlocks_at,
            budget,
            phases,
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
                &step.reset_credits,
                starts_at,
                step.deadline_at,
                budget,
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

fn emit_capped_branch1(
    view: &UsageView,
    route: SpendRoute,
    name: &str,
    resets_at: Timestamp,
    resets: &[(Timestamp, usize)],
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let clock = deadline_date(view, resets_at);
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Wait,
        starts_at: view.now,
        ends_at: Some(resets_at),
        target_pct_per_hour: None,
        reset_number: None,
        summary: format!("Wait until {clock} for {name} reset"),
    });
    let Some(&(first_deadline, first_number)) = resets.first() else {
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Burn,
            starts_at: resets_at,
            ends_at: None,
            target_pct_per_hour: None,
            reset_number: None,
            summary: format!("Burn fresh {name} window"),
        });
        return format!("Wait until {clock} for {name} reset, then burn fresh {name} window");
    };
    let burns: Vec<(f64, Timestamp)> = resets.iter().map(|&(d, _)| (100.0, d)).collect();
    let rate = suffix_burn_rate(route, resets_at, &burns, 0);
    let rate_text = format_rate(rate);
    let date = deadline_date(view, first_deadline);
    let reset_number = Some(first_number);
    let reset_tag = reset_label(reset_number);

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
        let rate_k = suffix_burn_rate(route, resets_at, &burns, idx);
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
    budget: &mut usize,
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
        let resets = collect_pool_resets(steps, consumed, index + 1, same_pool, budget);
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
        let (date, rate_text, reset_tag, until) =
            emit_branch2_resets_and_burn(view, route, name, burn_start, resets_at, &resets, phases);
        if resets.is_empty() {
            return format!(
                "Wait until {wait_clock} for reset, then burn {name} at {rate_text} until {until}"
            );
        }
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
        let step_nums = take_reset_numbers(&step.reset_credits, budget);
        let mut resets: Vec<(Timestamp, usize)> = step_nums
            .iter()
            .map(|&num| (step.deadline_at, num))
            .collect();
        resets.extend(collect_pool_resets(
            steps,
            consumed,
            index + 1,
            same_pool,
            budget,
        ));
        resets.sort_by_key(|&(deadline, num)| (deadline, num));
        let (date, rate_text, reset_tag, until) =
            emit_branch2_resets_and_burn(view, route, name, burn_start, resets_at, &resets, phases);
        if resets.is_empty() {
            return format!("Burn {name} at {rate_text} until {until}");
        }
        return format!(
            "Redeem {reset_tag} before {date}, then burn {name} at {rate_text} until {until}"
        );
    }

    emit_reset_step_phases(
        view,
        &step.reset_credits,
        burn_start.max(view.now),
        step.deadline_at,
        budget,
        phases,
    )
}

fn emit_branch2_resets_and_burn(
    view: &UsageView,
    route: SpendRoute,
    name: &str,
    burn_start: Timestamp,
    resets_at: Timestamp,
    resets: &[(Timestamp, usize)],
    phases: &mut Vec<SchedulePhase>,
) -> (String, String, String, String) {
    let Some(&(first_deadline, first_num)) = resets.first() else {
        let rate = chained_burn_rate(route, 100.0, burn_start, resets_at);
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
        return (until.clone(), rate_text, reset_label(None), until);
    };
    let reset_number = Some(first_num);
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
    let mut pre_burns: Vec<(f64, Timestamp)> = pre_resets
        .iter()
        .skip(1)
        .map(|&(d, _)| (100.0, d))
        .collect();
    pre_burns.push((100.0, resets_at));
    for (idx, &(deadline_k, num_k)) in pre_resets.iter().enumerate().skip(1) {
        let chained_rate = suffix_burn_rate(route, burn_start, &pre_burns, idx - 1);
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
    let first_rate = suffix_burn_rate(route, burn_start, &pre_burns, 0);
    let first_rate_text = format_rate(first_rate);
    let final_rate = suffix_burn_rate(route, burn_start, &pre_burns, pre_burns.len() - 1);
    let final_rate_text = format_rate(final_rate);
    let until = deadline_date(view, resets_at);
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: burn_start,
        ends_at: Some(resets_at),
        target_pct_per_hour: final_rate.map(round2),
        reset_number: None,
        summary: format!("Burn {name} at {final_rate_text} until {until}"),
    });
    let post_burns: Vec<(f64, Timestamp)> = post_resets.iter().map(|&(d, _)| (100.0, d)).collect();
    for (idx, &(deadline_k, num_k)) in post_resets.iter().enumerate() {
        let chained_rate = suffix_burn_rate(route, post_start, &post_burns, idx);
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
    (date, first_rate_text, reset_tag, until)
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
    unlocks_at: Option<Timestamp>,
    budget: &mut usize,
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
                unlocks_at: u,
                ..
            } if n == name && *r == resets_at && *c == collision && *u == unlocks_at
        )
    };

    let burn_start = unlocks_at.map_or(view.now, |unlocks| unlocks.max(view.now));

    if step.kind == SpendKind::ResetCredit {
        if step.deadline_at > burn_start
            && let Some(j) = find_partner(steps, consumed, index + 1, |other| {
                other.kind == SpendKind::QuotaWindow && same_pool(other)
            })
        {
            consumed[j] = true;
            if let Some(unlocks) = unlocks_at {
                let wait_clock = deadline_date(view, unlocks);
                phases.push(SchedulePhase {
                    kind: ScheduleActionKind::Wait,
                    starts_at: view.now,
                    ends_at: Some(unlocks),
                    target_pct_per_hour: None,
                    reset_number: None,
                    summary: format!("Wait until {wait_clock} for session reset"),
                });
            }
            let clear_at = step.deadline_at;
            let step_nums = take_reset_numbers(&step.reset_credits, budget);
            let mut resets: Vec<(Timestamp, usize)> =
                step_nums.iter().map(|&num| (clear_at, num)).collect();
            resets.extend(collect_pool_resets(
                steps,
                consumed,
                index + 1,
                |other| same_pool(other) && other.deadline_at > burn_start,
                budget,
            ));
            let tail_start = usize::from(!step_nums.is_empty());
            if resets.len() > tail_start {
                resets[tail_start..].sort_by_key(|&(deadline, num)| (deadline, num));
            }
            let (date, rate_text, reset_tag, until) = emit_branch2_resets_and_burn(
                view, route, name, burn_start, resets_at, &resets, phases,
            );
            let (cap_verb, verb, rest) = if resets.is_empty() {
                (
                    "Burn",
                    "burn",
                    format!("{name} at {rate_text} until {until}"),
                )
            } else {
                (
                    "Redeem",
                    "redeem",
                    format!(
                        "{reset_tag} before {date}, then burn {name} at {rate_text} until {until}"
                    ),
                )
            };
            if let Some(unlocks) = unlocks_at {
                let wait_clock = deadline_date(view, unlocks);
                return format!("Wait until {wait_clock} for session reset, then {verb} {rest}");
            }
            return format!("{cap_verb} {rest}");
        }

        return emit_reset_step_phases(
            view,
            &step.reset_credits,
            view.now,
            step.deadline_at,
            budget,
            phases,
        );
    }

    if let Some(unlocks) = unlocks_at {
        let wait_clock = deadline_date(view, unlocks);
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Wait,
            starts_at: view.now,
            ends_at: Some(unlocks),
            target_pct_per_hour: None,
            reset_number: None,
            summary: format!("Wait until {wait_clock} for session reset"),
        });
    }

    let req = candidate_metrics(view, step, route).1;
    let rate_text = format_rate(req);

    if collision.is_some() {
        let resets = collect_pool_resets(
            steps,
            consumed,
            index + 1,
            |other| same_pool(other) && other.deadline_at > burn_start,
            budget,
        );
        if !resets.is_empty() {
            let action = emit_active_colliding(
                view, step, route, name, burn_start, resets_at, req, &resets, phases,
            );
            if let Some(unlocks) = unlocks_at {
                let wait_clock = deadline_date(view, unlocks);
                let lowered = action
                    .strip_prefix("Burn ")
                    .map_or_else(|| action.clone(), |rest| format!("burn {rest}"));
                return format!("Wait until {wait_clock} for session reset, then {lowered}");
            }
            return action;
        }
    }

    let until = deadline_date(view, resets_at);
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::Burn,
        starts_at: burn_start,
        ends_at: Some(resets_at),
        target_pct_per_hour: req.map(round2),
        reset_number: None,
        summary: format!("Burn {name} at {rate_text} until {until}"),
    });
    if let Some(unlocks) = unlocks_at {
        let wait_clock = deadline_date(view, unlocks);
        format!(
            "Wait until {wait_clock} for session reset, then burn {name} at {rate_text} until {until}"
        )
    } else {
        format!("Burn {name} now at {rate_text} until {until}")
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "colliding active quota phase emitter"
)]
fn emit_active_colliding(
    view: &UsageView,
    step: &Step,
    route: SpendRoute,
    name: &str,
    start: Timestamp,
    resets_at: Timestamp,
    req: Option<f64>,
    resets: &[(Timestamp, usize)],
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let split = resets.partition_point(|&(deadline, _)| deadline <= resets_at);
    let (pre_resets, post_resets) = resets.split_at(split);
    let first = resets[0];
    let last_deadline = resets.last().map_or(resets_at, |&(d, _)| d);
    let post_start = resets_at.max(start);
    let effective = resets_at.min(first.0);
    let clock = deadline_date(view, effective);
    let reset_tag = reset_label(Some(first.1));

    let cap_rate = if let Some(&(first_deadline, first_num)) = pre_resets.first() {
        let initial_pct = if let StepPace::ActiveQuota { used, .. } = step.pace {
            (1.0 - used) * 100.0
        } else {
            100.0
        };
        let mut pre_burns: Vec<(f64, Timestamp)> = Vec::with_capacity(pre_resets.len());
        pre_burns.push((initial_pct, first_deadline));
        for &(deadline, _) in pre_resets.iter().skip(1) {
            pre_burns.push((100.0, deadline));
        }
        let rate_0 = suffix_burn_rate(route, start, &pre_burns, 0);
        let rate_0_text = format_rate(rate_0);
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Burn,
            starts_at: start,
            ends_at: Some(first_deadline),
            target_pct_per_hour: rate_0.map(round2),
            reset_number: None,
            summary: format!("Burn {name} to cap at {rate_0_text} before {clock}"),
        });
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::RedeemReset,
            starts_at: start,
            ends_at: Some(first_deadline),
            target_pct_per_hour: None,
            reset_number: Some(first_num),
            summary: format!("Redeem {reset_tag} before {clock}"),
        });
        for (idx, &(deadline_k, num_k)) in pre_resets.iter().enumerate().skip(1) {
            let chained_rate = suffix_burn_rate(route, start, &pre_burns, idx);
            emit_chained_burn_and_redeem(
                view,
                name,
                num_k,
                start,
                deadline_k,
                chained_rate,
                phases,
            );
        }
        let pre_fresh_end = if post_resets.is_empty() {
            resets_at.max(last_deadline)
        } else {
            resets_at
        };
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Burn,
            starts_at: start,
            ends_at: Some(pre_fresh_end),
            target_pct_per_hour: None,
            reset_number: None,
            summary: format!("Burn fresh {name} window"),
        });
        rate_0
    } else {
        let rate_text = format_rate(req);
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Burn,
            starts_at: start,
            ends_at: Some(resets_at),
            target_pct_per_hour: req.map(round2),
            reset_number: None,
            summary: format!("Burn {name} to cap at {rate_text} before {clock}"),
        });
        req
    };

    if !post_resets.is_empty() {
        let post_burns: Vec<(f64, Timestamp)> =
            post_resets.iter().map(|&(d, _)| (100.0, d)).collect();
        for (idx, &(deadline_k, num_k)) in post_resets.iter().enumerate() {
            let post_rate = suffix_burn_rate(route, post_start, &post_burns, idx);
            emit_chained_burn_and_redeem(
                view, name, num_k, post_start, deadline_k, post_rate, phases,
            );
        }
        phases.push(SchedulePhase {
            kind: ScheduleActionKind::Burn,
            starts_at: post_start,
            ends_at: Some(resets_at.max(last_deadline)),
            target_pct_per_hour: None,
            reset_number: None,
            summary: format!("Burn fresh {name} window"),
        });
    }

    let cap_rate_text = format_rate(cap_rate);
    format!("Burn {name} to cap at {cap_rate_text} before {clock}, redeem {reset_tag}, then burn")
}

fn find_partner(
    steps: &[Step],
    consumed: &[bool],
    start: usize,
    predicate: impl Fn(&Step) -> bool,
) -> Option<usize> {
    (start..steps.len()).find(|&idx| !consumed[idx] && predicate(&steps[idx]))
}

fn take_reset_numbers(credits: &[(usize, u128)], budget: &mut usize) -> Vec<usize> {
    let mut numbers = Vec::new();
    for &(number, count) in credits {
        if *budget == 0 {
            break;
        }
        let take = usize::try_from(count).unwrap_or(*budget).min(*budget);
        numbers.extend(std::iter::repeat_n(number, take));
        *budget -= take;
    }
    numbers
}

fn collect_pool_resets(
    steps: &[Step],
    consumed: &mut [bool],
    start: usize,
    predicate: impl Fn(&Step) -> bool,
    budget: &mut usize,
) -> Vec<(Timestamp, usize)> {
    let mut resets = Vec::new();
    for idx in start..steps.len() {
        if !consumed[idx] && steps[idx].kind == SpendKind::ResetCredit && predicate(&steps[idx]) {
            consumed[idx] = true;
            for num in take_reset_numbers(&steps[idx].reset_credits, budget) {
                resets.push((steps[idx].deadline_at, num));
            }
        }
    }
    resets.sort_by_key(|&(deadline, num)| (deadline, num));
    resets
}

fn suffix_burn_rate(
    route: SpendRoute,
    start: Timestamp,
    obligations: &[(f64, Timestamp)],
    from_idx: usize,
) -> Option<f64> {
    obligations[from_idx..]
        .iter()
        .filter_map(|&(_, deadline_j)| {
            let total_pct: f64 = obligations
                .iter()
                .filter(|&&(_, deadline)| deadline <= deadline_j)
                .map(|&(pct, _)| pct)
                .sum();
            chained_burn_rate(route, total_pct, start, deadline_j)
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
    reset_credits: &[(usize, u128)],
    starts_at: Timestamp,
    ends_at: Timestamp,
    budget: &mut usize,
    phases: &mut Vec<SchedulePhase>,
) -> String {
    let reset_numbers = take_reset_numbers(reset_credits, budget);
    let Some(&first) = reset_numbers.first() else {
        return String::new();
    };
    let action = reset_action(view, ends_at, Some(first));
    phases.push(SchedulePhase {
        kind: ScheduleActionKind::RedeemReset,
        starts_at,
        ends_at: Some(ends_at),
        target_pct_per_hour: None,
        reset_number: Some(first),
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
