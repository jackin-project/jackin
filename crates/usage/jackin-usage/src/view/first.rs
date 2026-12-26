// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_core::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use super::expected::HintStatus;
use super::model::{AccountQuota, Meter, Note, ProviderGroup, Role, UsageView};
use super::observed::ResetCause;
use super::priority::{
    Candidate, ResetAttention, SpendKind, SpendRoute, account_candidate, is_long_window,
    ready_reset_expiry, round2, spend_accounts,
};
use super::render::{Ctx, Line, Span, Tone};
use super::text::{self, Part};
use super::timing;
use crate::accounts::UsageProvider;
use crate::state::{FreshnessState, LastOutcome};

const REFILL_HORIZON: i64 = 86_400;
const RESERVE_PERCENT: u8 = 30;
pub(super) const ANNOUNCED_TARGET: u8 = 100 - RESERVE_PERCENT;
const PAID_WARNING_AT: u16 = 9_700;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Reserve {
    SpendTo(u8),
    SharedSpendTo { target: u8, room: f64 },
    HoldFreshReading,
    HoldTarget,
    HoldShared,
}

impl Reserve {
    pub(super) fn hold_message(self, scope: &str) -> Option<String> {
        match self {
            Self::SpendTo(_) | Self::SharedSpendTo { .. } => None,
            Self::HoldFreshReading => Some(format!(
                "Wait for a fresh reading before spending or claiming on {scope}"
            )),
            Self::HoldTarget => Some(format!(
                "Hold {scope} reserve at the {ANNOUNCED_TARGET}% target until a refill is confirmed"
            )),
            Self::HoldShared => Some(format!(
                "Hold {scope} work while its covering allowance is reserved"
            )),
        }
    }

    pub(super) const fn target(self) -> Option<u8> {
        match self {
            Self::SpendTo(target) | Self::SharedSpendTo { target, .. } => Some(target),
            _ => None,
        }
    }

    pub(super) const fn allows_cap(self) -> bool {
        matches!(self.target(), Some(100))
    }

    pub(super) const fn shared_room(self) -> Option<f64> {
        match self {
            Self::SharedSpendTo { room, .. } => Some(room),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendFirstKind {
    ClaimReset,
    UseBalance,
    UseAllowance,
    UseAnnouncedAllowance,
    UseRefilledAllowance,
    HoldReserve,
    PaidFallback,
    VerifyReading,
    VerifyResetScope,
    VerifyClaimPace,
}

impl SpendFirstKind {
    const fn urgency(self) -> u8 {
        match self {
            Self::ClaimReset
            | Self::UseBalance
            | Self::UseAllowance
            | Self::UseRefilledAllowance => 0,
            Self::UseAnnouncedAllowance => 1,
            Self::HoldReserve => 2,
            Self::PaidFallback
            | Self::VerifyReading
            | Self::VerifyResetScope
            | Self::VerifyClaimPace => 3,
        }
    }

    const fn source(self) -> &'static str {
        match self {
            Self::ClaimReset | Self::VerifyResetScope | Self::VerifyClaimPace => "saved_reset",
            Self::UseBalance => "expiring_balance",
            Self::UseAllowance => "provider_window",
            Self::UseRefilledAllowance => "observed_provider_refill",
            Self::UseAnnouncedAllowance | Self::HoldReserve => "announced_reset",
            Self::PaidFallback => "saved_paid_credit_balance",
            Self::VerifyReading => "stale_reading",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SpendFirstAction {
    kind: SpendFirstKind,
    provider: &'static str,
    source: &'static str,
    pace: &'static str,
    account_ids: Vec<Uuid>,
    accounts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<SpendRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    balance_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset_scope: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    claim_after_prior_steps: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    available_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_by: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_pct_per_hour: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_rate_from: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    assumed_pct_per_hour: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_used_percent: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint_id: Option<String>,
}

impl SpendFirstAction {
    fn new(kind: SpendFirstKind, group: &ProviderGroup, account: &AccountQuota) -> Self {
        Self {
            kind,
            provider: group.name,
            source: kind.source(),
            pace: "not_measured",
            account_ids: vec![account.id],
            accounts: vec![
                text::account_identity_spans(group, account)
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect(),
            ],
            route: None,
            balance_label: None,
            window: None,
            window_label: None,
            reset_scope: None,
            claim_after_prior_steps: false,
            until: None,
            available_at: None,
            start_by: None,
            required_pct_per_hour: None,
            required_rate_from: None,
            assumed_pct_per_hour: None,
            target_used_percent: None,
            used_percent: None,
            hint_id: None,
        }
    }

    fn for_window(
        kind: SpendFirstKind,
        group: &ProviderGroup,
        account: &AccountQuota,
        meter: &Meter,
    ) -> Self {
        let mut action = Self::new(kind, group, account);
        action.window = Some(meter.key.clone());
        action.window_label = Some(meter.name.clone());
        action
    }

    fn with_timing(&mut self, candidate: &Candidate, meter: &Meter, view: &UsageView) {
        let row = &candidate.row;
        if row.assumed_cover {
            return;
        }
        self.available_at = (row.available_at > view.now).then_some(row.available_at.0);
        self.start_by = Some(row.start_by.0);
        self.assumed_pct_per_hour = Some(round2(
            360_000.0 / timing::full_burn_secs(meter.window_secs) as f64,
        ));
        if let Some((from, rate)) = candidate
            .steps
            .iter()
            .filter(|step| step.kind == SpendKind::QuotaWindow && !step.is_assumed_cover())
            .find_map(|step| step.required_rate_with_start())
        {
            self.required_pct_per_hour = Some(round2(rate));
            self.required_rate_from = Some(from.0);
        }
    }

    fn starts_now(&self, now: Timestamp) -> bool {
        self.kind.urgency() <= 1
            && self.available_at.is_none_or(|at| at <= now.0)
            && self.start_by.is_none_or(|at| at <= now.0)
            && (!self.claim_after_prior_steps || self.target_used_percent.is_some())
    }

    fn lines(&self, view: &UsageView, ctx: &Ctx) -> Vec<Line> {
        let time = self
            .until
            .map(|at| text::clock(Timestamp(at), view.now, view.utc_offset_secs));
        let opens_at = self.available_at.filter(|&at| at > view.now.0);
        let start_by = self.start_by.filter(|&at| at > view.now.0);
        let action_tag = match (opens_at, start_by) {
            (Some(at), _) => format!(
                "From {}:",
                text::clock(Timestamp(at), view.now, view.utc_offset_secs)
            ),
            (None, Some(at)) => format!(
                "Start by {}:",
                text::clock(Timestamp(at), view.now, view.utc_offset_secs)
            ),
            (None, None) => "Now:".to_owned(),
        };
        let (tag, tone, message) = match self.kind {
            SpendFirstKind::ClaimReset => {
                let at = time.as_deref().unwrap_or_default();
                let mut message = if self.used_percent.is_some_and(|used| used < 100.0) {
                    format!(
                        "claim at 100% before {at} if the remaining allowance can be used in time"
                    )
                } else if self.claim_after_prior_steps {
                    format!("claim the saved reset after the earlier plan steps, before {at}")
                } else {
                    format!("claim the saved reset before {at}")
                };
                if let Some(from) = opens_at {
                    message.push_str(&format!(
                        " · from {}",
                        text::clock(Timestamp(from), view.now, view.utc_offset_secs)
                    ));
                }
                ("Claim:", Tone::Warn, message)
            }
            SpendFirstKind::UseBalance => (
                action_tag.as_str(),
                Tone::Strong,
                format!(
                    "use the balance before {}",
                    time.as_deref().unwrap_or_default()
                ),
            ),
            SpendFirstKind::UseAllowance => (
                action_tag.as_str(),
                Tone::Strong,
                format!(
                    "use the allowance up to {}% before {}",
                    self.target_used_percent.unwrap_or(100),
                    time.as_deref().unwrap_or_default()
                ),
            ),
            SpendFirstKind::UseAnnouncedAllowance => {
                let window = time.as_deref().map_or_else(
                    || "in the current window".to_owned(),
                    |at| format!("by {at}"),
                );
                (
                    action_tag.as_str(),
                    Tone::Strong,
                    format!(
                        "use up to {}% {window} · keep a {RESERVE_PERCENT}% reserve until the reset is seen",
                        self.target_used_percent.unwrap_or(ANNOUNCED_TARGET)
                    ),
                )
            }
            SpendFirstKind::UseRefilledAllowance => (
                action_tag.as_str(),
                Tone::Strong,
                format!(
                    "use the refilled allowance up to {}% before {}",
                    self.target_used_percent.unwrap_or(100),
                    time.as_deref().unwrap_or_default()
                ),
            ),
            SpendFirstKind::HoldReserve => {
                let message = if self.target_used_percent.is_none() {
                    "wait while this window shares a reserved allowance".to_owned()
                } else {
                    let status = if self.until.is_none() {
                        "announcement passed without confirmation · "
                    } else {
                        ""
                    };
                    format!("{status}keep the {RESERVE_PERCENT}% reserve until the reset is seen")
                };
                ("Hold:", Tone::Warn, message)
            }
            SpendFirstKind::PaidFallback => (
                "Look at:",
                Tone::Warn,
                "stop at the plan limit or ChatGPT credits are used".to_owned(),
            ),
            SpendFirstKind::VerifyReading => (
                "Look at:",
                Tone::Warn,
                if let Some(at) = time.as_ref().filter(|_| self.balance_label.is_some()) {
                    format!("verify the balance before {at}")
                } else {
                    "check for a fresh reading before spending or claiming".to_owned()
                },
            ),
            SpendFirstKind::VerifyResetScope => (
                "Look at:",
                Tone::Warn,
                format!(
                    "verify the reset scope and cap before it expires at {}",
                    time.as_deref().unwrap_or_default()
                ),
            ),
            SpendFirstKind::VerifyClaimPace => (
                "Look at:",
                Tone::Warn,
                format!(
                    "the assumed pace misses the cap · check if it can be reached before {}",
                    time.as_deref().unwrap_or_default()
                ),
            ),
        };
        let mut parts = vec![
            Part::new(self.provider, Tone::Plain),
            Part::new(self.accounts.join(", "), Tone::Plain),
        ];
        if let Some(window) = self.window_label.as_ref().or(self.reset_scope.as_ref()) {
            parts.push(Part::new(window, Tone::Plain));
        }
        if let Some(label) = &self.balance_label {
            parts.push(Part::new(label, Tone::Plain));
        }
        if let Some(route) = self.route {
            let route = match route {
                SpendRoute::RunningClient => "running client",
                SpendRoute::ApiKey => "API key",
                SpendRoute::Browser => "browser",
            };
            parts.push(Part::new(route, Tone::Plain));
        }
        parts.push(Part::new(message, Tone::Plain));
        if self.kind.urgency() <= 1 {
            let source = match self.kind {
                SpendFirstKind::ClaimReset => "saved reset",
                SpendFirstKind::UseBalance => "expiring balance",
                SpendFirstKind::UseAllowance => "provider window",
                SpendFirstKind::UseRefilledAllowance => "provider refill seen",
                _ => "announcement",
            };
            let pace = match (self.required_pct_per_hour, self.required_rate_from) {
                (Some(rate), Some(from)) => {
                    let from = if from <= view.now.0 {
                        "now".to_owned()
                    } else {
                        text::clock(Timestamp(from), view.now, view.utc_offset_secs)
                    };
                    format!("need {rate:.2}%/h from {from} · running pace and projection unknown")
                }
                _ => "pace and projection not measured".to_owned(),
            };
            parts.push(Part::new(format!("{source} · {pace}"), Tone::Dim));
            if let Some(assumed) = self.assumed_pct_per_hour {
                let note = match (opens_at, start_by, self.kind) {
                    (Some(opens), Some(at), _) if at > opens => Some(at),
                    (_, Some(at), SpendFirstKind::ClaimReset) => Some(at),
                    _ => None,
                }
                .map_or_else(
                    || format!("latest start assumes {assumed:.2}%/h"),
                    |at| {
                        format!(
                            "start by {} assuming {assumed:.2}%/h",
                            text::clock(Timestamp(at), view.now, view.utc_offset_secs)
                        )
                    },
                );
                parts.push(Part::new(note, Tone::Dim));
            }
        }
        text::wrap(
            vec![Span::new(tag, tone), Span::plain(" ")],
            text::width(tag) + 1,
            &parts,
            ctx.columns(),
        )
    }
}

pub fn spend_first(view: &UsageView) -> Vec<SpendFirstAction> {
    let mut actions: Vec<SpendFirstAction> = Vec::new();
    for (group, account) in spend_accounts(view) {
        let candidates = account_candidate(view, group, account);
        let mut account_actions: Vec<_> = candidates
            .iter()
            .flat_map(|candidate| {
                balance_action(view, group, account, candidate)
                    .or_else(|| allowance_action(view, group, account, candidate))
                    .into_iter()
                    .chain(claim_actions(view, group, account, candidate))
            })
            .collect();
        if matches!(account.outcome, LastOutcome::Failed { .. }) {
            actions.extend(account_actions);
            continue;
        }
        for meter in account
            .meters()
            .filter(|meter| is_long_window(meter) && meter.live(view.now) && !meter.rolled_over)
        {
            if account_actions
                .iter()
                .any(|action| action.window.as_deref() == Some(meter.key.as_str()))
            {
                continue;
            }
            let target = match reserve(group.provider, account, meter, view.now, |window| {
                candidates.iter().any(|candidate| {
                    candidate
                        .allowance
                        .as_ref()
                        .is_some_and(|plan| plan.key == window.key && plan.claim_by.is_some())
                })
            }) {
                Some(Reserve::HoldTarget) => Some(ANNOUNCED_TARGET),
                Some(Reserve::HoldShared) => None,
                _ => continue,
            };
            let mut action =
                SpendFirstAction::for_window(SpendFirstKind::HoldReserve, group, account, meter);
            if let Some(hint) = meter.expected.as_ref() {
                action.until = (hint.status == HintStatus::Active).then_some(hint.at.0);
                action.hint_id = Some(hint.hint.as_str().to_owned());
            }
            action.target_used_percent = target;
            account_actions.push(action);
        }
        if !account_actions
            .iter()
            .any(|action| action.kind == SpendFirstKind::VerifyReading)
            && !matches!(account.freshness, FreshnessState::Fresh { .. })
            && let Some(step) = candidates
                .iter()
                .flat_map(|candidate| &candidate.steps)
                .filter(|step| step.kind == SpendKind::ResetCredit && step.on_hold)
                .min_by_key(|step| step.deadline_at)
        {
            let mut action = SpendFirstAction::new(SpendFirstKind::VerifyReading, group, account);
            action.until = Some(step.deadline_at.0);
            account_actions.push(action);
        }
        for action in account_actions {
            if action.hint_id.is_some()
                && let Some(existing) = actions.iter_mut().find(|existing| {
                    existing.kind == action.kind
                        && existing.hint_id == action.hint_id
                        && existing.until == action.until
                        && existing.available_at == action.available_at
                        && existing.start_by == action.start_by
                        && existing.assumed_pct_per_hour == action.assumed_pct_per_hour
                        && existing.window == action.window
                        && existing.target_used_percent == action.target_used_percent
                })
            {
                existing.account_ids.extend(action.account_ids);
                existing.accounts.extend(action.accounts);
                if existing.required_pct_per_hour != action.required_pct_per_hour
                    || existing.required_rate_from != action.required_rate_from
                {
                    existing.required_pct_per_hour = None;
                    existing.required_rate_from = None;
                }
            } else {
                actions.push(action);
            }
        }
        if group.provider == UsageProvider::ChatGpt && uses_paid_credits(view, account) {
            actions.push(SpendFirstAction::new(
                SpendFirstKind::PaidFallback,
                group,
                account,
            ));
        }
    }
    let certain_windows: BTreeSet<_> = actions
        .iter()
        .filter(|action| action.kind.urgency() == 0)
        .filter_map(|action| {
            action
                .window
                .clone()
                .map(|window| (action.provider, window))
        })
        .collect();
    actions.sort_by_key(|action| {
        let competing = action.kind == SpendFirstKind::UseAnnouncedAllowance
            && action
                .window
                .as_ref()
                .is_some_and(|window| certain_windows.contains(&(action.provider, window.clone())));
        (
            action.kind.urgency() > 1,
            !action.starts_now(view.now) || competing,
            action.kind.urgency(),
            action.start_by,
            action.until,
            action.kind,
        )
    });
    actions
}

pub(super) fn lines(view: &UsageView, ctx: &Ctx, has_report_attention: bool) -> Vec<Line> {
    let actions = spend_first(view);
    if actions.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    if !actions
        .iter()
        .any(|action| action.kind != SpendFirstKind::ClaimReset && action.starts_now(view.now))
    {
        lines.extend(summary_status(ctx, "Now:", "none"));
    }
    lines.extend(actions.iter().flat_map(|action| action.lines(view, ctx)));
    lines.extend(summary_status(
        ctx,
        "Slow down:",
        "unknown without measured pace",
    ));
    if !actions
        .iter()
        .any(|action| action.kind == SpendFirstKind::ClaimReset)
    {
        lines.extend(summary_status(ctx, "Claim:", "none"));
    }
    if has_report_attention {
        lines.extend(summary_status(ctx, "Look at:", "see warnings below"));
    } else if !actions.iter().any(|action| action.kind.urgency() == 3) {
        lines.extend(summary_status(ctx, "Look at:", "nothing flagged"));
    }
    lines
}

fn summary_status(ctx: &Ctx, label: &str, status: &str) -> Vec<Line> {
    text::wrap(
        vec![Span::new(label, Tone::Dim), Span::plain(" ")],
        text::width(label) + 1,
        &[Part::new(status, Tone::Dim)],
        ctx.columns(),
    )
}

fn balance_action(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
    candidate: &Candidate,
) -> Option<SpendFirstAction> {
    let step = candidate
        .steps
        .first()
        .filter(|step| step.kind == SpendKind::ExpiringBalance)?;
    let verify = step.on_hold;
    let kind = if verify {
        SpendFirstKind::VerifyReading
    } else {
        SpendFirstKind::UseBalance
    };
    let mut action = SpendFirstAction::new(kind, group, account);
    action.route = Some(candidate.row.route);
    action.balance_label = Some(step.plain_label.clone());
    action.until = Some(step.deadline_at.0);
    if !verify {
        action.start_by = Some(candidate.row.start_by.0);
        action.available_at =
            (candidate.row.available_at > view.now).then_some(candidate.row.available_at.0);
    }
    Some(action)
}

fn allowance_action(
    view: &UsageView,
    group: &ProviderGroup,
    account: &AccountQuota,
    candidate: &Candidate,
) -> Option<SpendFirstAction> {
    let planned = candidate.allowance.as_ref()?;
    let meter = account.meters().find(|meter| meter.key == planned.key)?;
    let hint = meter.expected.as_ref();
    let reserve = planned.reserve;
    if reserve == Some(Reserve::HoldFreshReading) {
        let mut action =
            SpendFirstAction::for_window(SpendFirstKind::VerifyReading, group, account, meter);
        action.until = ready_reset_expiry(account, meter, view.now).map(|at| at.0);
        if let Some(step) = candidate
            .steps
            .iter()
            .find(|step| step.kind == SpendKind::ExpiringBalance)
        {
            action.until = Some(
                action
                    .until
                    .map_or(step.deadline_at.0, |at| at.min(step.deadline_at.0)),
            );
            action.route = Some(candidate.row.route);
            action.balance_label = Some(step.plain_label.clone());
        }
        return Some(action);
    }
    if reserve == Some(Reserve::HoldShared) {
        return None;
    }
    if planned.claim_by.is_some() {
        return None;
    }
    if planned.cover_basis.is_estimate() {
        return None;
    }
    let burn = candidate
        .steps
        .first()
        .filter(|step| step.kind == SpendKind::QuotaWindow && step.carries_work());
    if let Some(hint) = hint {
        let kind = if reserve.and_then(Reserve::target).is_none() {
            SpendFirstKind::HoldReserve
        } else if burn.is_some() {
            SpendFirstKind::UseAnnouncedAllowance
        } else {
            return None;
        };
        let mut action = SpendFirstAction::for_window(kind, group, account, meter);
        action.until = (hint.status == HintStatus::Active).then_some(hint.at.0);
        action.target_used_percent = Some(if burn.is_some() {
            planned.target_used_percent
        } else {
            ANNOUNCED_TARGET
        });
        action.hint_id = Some(hint.hint.as_str().to_owned());
        if burn.is_some() {
            action.with_timing(candidate, meter, view);
        }
        return Some(action);
    }
    let burn = burn?;
    let kind = if recent_refill(account, meter, view.now) {
        SpendFirstKind::UseRefilledAllowance
    } else {
        SpendFirstKind::UseAllowance
    };
    let mut action = SpendFirstAction::for_window(kind, group, account, meter);
    action.until = Some(burn.window(view.now).1.0);
    action.target_used_percent = Some(planned.target_used_percent);
    action.with_timing(candidate, meter, view);
    Some(action)
}

fn claim_actions<'a>(
    view: &'a UsageView,
    group: &'a ProviderGroup,
    account: &'a AccountQuota,
    candidate: &'a Candidate,
) -> impl Iterator<Item = SpendFirstAction> + 'a {
    let meter = candidate
        .allowance
        .as_ref()
        .and_then(|planned| account.meters().find(|meter| meter.key == planned.key));
    candidate
        .steps
        .iter()
        .enumerate()
        .filter_map(move |(index, step)| {
            let scope = step.reset_scope.as_deref()?;
            if let Some(attention) = step.reset_attention {
                let kind = match attention {
                    ResetAttention::CapOrScopeUnverified => SpendFirstKind::VerifyResetScope,
                    ResetAttention::AssumedPace => SpendFirstKind::VerifyClaimPace,
                };
                let mut action = SpendFirstAction::new(kind, group, account);
                action.reset_scope = Some(scope.to_owned());
                action.until = Some(step.deadline_at.0);
                return Some(action);
            }
            if !step.carries_work() || step.is_assumed_cover() || step.on_hold {
                return None;
            }
            let mut action = if let Some(meter) = meter.filter(|_| step.claim_at_cap) {
                let mut action =
                    SpendFirstAction::for_window(SpendFirstKind::ClaimReset, group, account, meter);
                action.until = Some(step.deadline_at.0);
                action.target_used_percent = Some(100);
                action.used_percent = Some(meter.fraction().get() * 100.0);
                action.with_timing(candidate, meter, view);
                action
            } else {
                let mut action = SpendFirstAction::new(SpendFirstKind::ClaimReset, group, account);
                action.until = Some(step.deadline_at.0);
                if index == 0 {
                    action.start_by = Some(candidate.row.start_by.0);
                }
                action
            };
            let (starts_at, _) = step.window(view.now);
            action.available_at = (starts_at > view.now)
                .then_some(starts_at.0)
                .or(action.available_at);
            action.reset_scope = Some(scope.to_owned());
            action.claim_after_prior_steps = index > 0 && step.needs_prior_steps();
            Some(action)
        })
}

pub(super) fn reserve(
    provider: UsageProvider,
    account: &AccountQuota,
    meter: &Meter,
    now: Timestamp,
    can_claim: impl Fn(&Meter) -> bool,
) -> Option<Reserve> {
    let direct = direct_reserve(account, meter, now, can_claim(meter));
    if direct.is_some_and(|reserve| reserve.target().is_none()) {
        return direct;
    }
    let headroom = account
        .meters()
        .chain(&account.hidden_meters)
        .filter(|&other| {
            !std::ptr::eq(other, meter)
                && other.key != meter.key
                && other.role == Role::Overall
                && !other.rolled_over
                && other.live(now)
                && (provider != UsageProvider::Antigravity
                    || account.meter_trees.iter().any(|tree| {
                        tree.meters().any(|child| std::ptr::eq(child, meter))
                            && tree.meters().any(|child| std::ptr::eq(child, other))
                    }))
        })
        .filter_map(|other| {
            direct_reserve(account, other, now, can_claim(other)).map(|reserve| {
                reserve
                    .target()
                    .map_or(0.0, |target| shared_headroom(meter, other, target))
            })
        })
        .min_by(f64::total_cmp);
    let Some(headroom) = headroom else {
        return direct;
    };
    let used = meter.fraction().percent();
    let own_target = direct.and_then(Reserve::target).unwrap_or(100);
    let target = (0..=own_target)
        .rev()
        .find(|&whole| f64::from(whole) <= used + headroom + 1e-9);
    Some(
        target
            .filter(|&target| f64::from(target) > used + 1e-9 || (target == 100 && headroom > 1e-9))
            .map_or(Reserve::HoldShared, |target| Reserve::SharedSpendTo {
                target,
                room: headroom / 100.0,
            }),
    )
}

fn shared_headroom(meter: &Meter, covering: &Meter, target: u8) -> f64 {
    let left = (f64::from(target) / 100.0 - covering.fraction().get()).max(0.0);
    meter.fraction_from(covering, left).unwrap_or(0.0) * 100.0
}

fn direct_reserve(
    account: &AccountQuota,
    meter: &Meter,
    now: Timestamp,
    can_claim: bool,
) -> Option<Reserve> {
    if !matches!(account.freshness, FreshnessState::Fresh { .. })
        && (is_long_window(meter) || meter.expected.is_some() || recent_refill(account, meter, now))
    {
        return Some(Reserve::HoldFreshReading);
    }
    if can_claim {
        return None;
    }
    meter.expected.as_ref().map(|_| {
        if meter.fraction().get() >= f64::from(ANNOUNCED_TARGET) / 100.0 {
            Reserve::HoldTarget
        } else {
            Reserve::SpendTo(ANNOUNCED_TARGET)
        }
    })
}

fn recent_refill(account: &AccountQuota, meter: &Meter, now: Timestamp) -> bool {
    let Some(until) = meter.resets_at else {
        return false;
    };
    account.observed.iter().any(|reset| {
        reset.cause == ResetCause::Provider
            && reset.window == meter.key
            && (0..=REFILL_HORIZON).contains(&now.0.saturating_sub(reset.after.at))
            && reset.after.ends_at == Some(until.0)
    })
}

fn uses_paid_credits(view: &UsageView, account: &AccountQuota) -> bool {
    account.notes.iter().any(|note| {
        matches!(note, Note::Balance { key, amount, .. } if key == "credits" && *amount > 0.0)
    }) && account.meters().chain(&account.hidden_meters).any(|meter: &Meter| {
        meter.role == Role::Overall && !meter.rolled_over && meter.live(view.now) && meter.used_bp() >= PAID_WARNING_AT
    })
}
