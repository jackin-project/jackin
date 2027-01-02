// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod details;
pub use details::details_account;

use crate::accounts::{ConnectedAccount, EmailSource, FailureKind, UsageProvider, credit_history};
use crate::credits;
use crate::state::{
    AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction, SkipReason, is_rolled_over,
};
use crate::view::observed::observed_resets;
use crate::view::priority::round2;
use crate::view::{
    AccountSpendPlan, ExpectedMark, ExpectedReset, ObservedReset, ResetCause, ScheduleActionKind,
    SchedulePhase, SpendKind, SpendPriorityRow, SpendPriorityStep, SpendRoute, StartState,
};
use jackin_core::{HintTime, Timestamp};
use jackin_usage_provider_core::Decimal;
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

pub const EXPORT_SCHEMA: u32 = 4;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UsageExportReport {
    pub schema: u32,
    pub generated_at: i64,
    pub accounts: Vec<AccountExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spend_priority: Vec<SpendPriorityExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spend_plan: Vec<SpendPlanExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_resets: Vec<ExpectedResetExport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub providers: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<RefreshSummaryExport>,
}

fn bounds(time: HintTime) -> (i64, Option<i64>) {
    match time {
        HintTime::At(at) | HintTime::By(at) | HintTime::Around(at) => (at.0, None),
        HintTime::Between(range) => (range.from().0, Some(range.until().0)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpectedMarkExport {
    pub id: String,
    pub kind: &'static str,
    pub form: &'static str,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_resets_at: Option<i64>,
}

impl From<ExpectedMark> for ExpectedMarkExport {
    fn from(mark: ExpectedMark) -> Self {
        let (at, until) = bounds(mark.time);
        Self {
            id: mark.hint.as_str().to_owned(),
            kind: mark.kind.as_str(),
            form: mark.time.form().as_str(),
            at,
            until,
            provider_resets_at: mark.provider_resets_at.map(|ts| ts.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExpectedResetExport {
    pub id: String,
    pub provider: String,
    pub accounts: Vec<String>,
    pub kind: &'static str,
    pub form: &'static str,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

impl From<ExpectedReset> for ExpectedResetExport {
    fn from(reset: ExpectedReset) -> Self {
        let (at, until) = bounds(reset.time);
        Self {
            id: reset.id.as_str().to_owned(),
            provider: reset.provider.as_str().to_owned(),
            accounts: reset.accounts,
            kind: reset.kind.as_str(),
            form: reset.time.form().as_str(),
            at,
            until,
            status: reset.status.as_str(),
            note: reset.note,
            url: reset.url,
            created_at: reset.created_at.0,
            zone: reset.zone,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SpendPriorityStepExport {
    pub kind: SpendKind,
    pub spendable: String,
    pub deadline: String,
    pub deadline_at: i64,
    pub recommendation: String,
}

impl From<SpendPriorityStep> for SpendPriorityStepExport {
    fn from(step: SpendPriorityStep) -> Self {
        Self {
            kind: step.kind,
            spendable: step.spendable,
            deadline: step.deadline,
            deadline_at: step.deadline_at.0,
            recommendation: step.recommendation,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SpendPriorityExport {
    pub rank: usize,
    pub parallel_count: usize,
    pub account_id: Uuid,
    pub route: SpendRoute,
    pub start: StartState,
    pub start_by: i64,
    pub available_at: i64,
    pub kind: SpendKind,
    pub provider: String,
    pub account: String,
    pub spendable: String,
    pub deadline: String,
    pub deadline_at: i64,
    pub run: String,
    pub recommendation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_pct_per_hour: Option<f64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub spare: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<SpendPriorityStepExport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_reset: Option<ExpectedMarkExport>,
}

impl From<SpendPriorityRow> for SpendPriorityExport {
    fn from(row: SpendPriorityRow) -> Self {
        let steps = if row.steps.len() > 1 {
            row.steps
                .into_iter()
                .map(SpendPriorityStepExport::from)
                .collect()
        } else {
            Vec::new()
        };
        Self {
            rank: row.rank,
            parallel_count: row.parallel_count,
            account_id: row.account_id,
            route: row.route,
            start: row.start,
            start_by: row.start_by.0,
            available_at: row.available_at.0,
            kind: row.kind,
            provider: row.provider,
            account: row.account,
            spendable: row.spendable,
            deadline: row.deadline,
            deadline_at: row.deadline_at.0,
            run: row.run,
            recommendation: row.recommendation,
            required_pct_per_hour: row.required_pct_per_hour.map(round2),
            spare: row.spare,
            steps,
            expected_reset: row.expected.map(ExpectedMarkExport::from),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PhaseCreditExport {
    pub number: usize,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SchedulePhaseExport {
    pub kind: ScheduleActionKind,
    pub starts_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_pct_per_hour: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reset_credits: Vec<PhaseCreditExport>,
    pub summary: String,
}

impl From<SchedulePhase> for SchedulePhaseExport {
    fn from(phase: SchedulePhase) -> Self {
        Self {
            kind: phase.kind,
            starts_at: phase.starts_at.0,
            ends_at: phase.ends_at.map(|ts| ts.0),
            target_pct_per_hour: phase.target_pct_per_hour.map(round2),
            reset_credits: phase
                .reset_credits
                .into_iter()
                .map(|credit| PhaseCreditExport {
                    number: credit.number,
                    count: credit.count,
                })
                .collect(),
            summary: phase.summary,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SpendPlanExport {
    pub rank: usize,
    pub account_id: Uuid,
    pub provider: String,
    pub account: String,
    pub route: SpendRoute,
    pub start: StartState,
    pub start_by: i64,
    pub available_at: i64,
    pub current_action: String,
    pub phases: Vec<SchedulePhaseExport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_reset: Option<ExpectedMarkExport>,
}

impl From<AccountSpendPlan> for SpendPlanExport {
    fn from(plan: AccountSpendPlan) -> Self {
        Self {
            rank: plan.rank,
            account_id: plan.account_id,
            provider: plan.provider,
            account: plan.account,
            route: plan.route,
            start: plan.start,
            start_by: plan.start_by.0,
            available_at: plan.available_at.0,
            current_action: plan.current_action,
            phases: plan
                .phases
                .into_iter()
                .map(SchedulePhaseExport::from)
                .collect(),
            expected_reset: plan.expected.map(ExpectedMarkExport::from),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UsagePlanExport {
    pub schema: u32,
    pub generated_at: i64,
    pub spend_plan: Vec<SpendPlanExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_resets: Vec<ExpectedResetExport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RefreshSummaryExport {
    pub total: usize,
    pub refreshed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub hubs_failed: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AccountExport {
    pub account: AccountRefExport,
    pub acquisition: AcquisitionMode,
    pub freshness: &'static str,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_reset_at: Option<i64>,
    pub outcome: OutcomeExport,
    pub usage: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub observed_resets: Vec<ObservedResetExport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ObservedResetExport {
    pub window: String,
    pub name: String,
    pub cause: ResetCause,
    pub from: i64,
    pub until: i64,
    pub used_percent_before: u16,
    pub used_percent_after: u16,
    pub returned_percent: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
}

impl From<ObservedReset> for ObservedResetExport {
    fn from(reset: ObservedReset) -> Self {
        Self {
            cause: reset.cause,
            from: reset.before.at,
            until: reset.after.at,
            used_percent_before: percent(reset.before.used_bp),
            used_percent_after: percent(reset.after.used_bp),
            returned_percent: reset.returned_percent(),
            resets_at: reset.after.ends_at,
            window: reset.window,
            name: reset.name,
        }
    }
}

fn percent(basis_points: u16) -> u16 {
    basis_points.saturating_add(50) / 100
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AccountRefExport {
    pub id: Uuid,
    pub provider: UsageProvider,
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email_source: Option<EmailSource>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum OutcomeExport {
    Ok,
    Failed {
        kind: FailureKind,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_at: Option<i64>,
        recovery: RecoveryAction,
    },
    Skipped {
        reason: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_at: Option<i64>,
    },
}

impl OutcomeExport {
    pub fn from_outcome(mode: AcquisitionMode, outcome: LastOutcome) -> Self {
        match outcome {
            LastOutcome::Ok => Self::Ok,
            LastOutcome::Failed {
                kind,
                message,
                retry_at,
                ..
            } => Self::Failed {
                kind,
                message,
                retry_at,
                recovery: mode.recovery_action(kind),
            },
            LastOutcome::RefreshSkipped {
                reason: SkipReason::PushFeedOnly,
            } => Self::Skipped {
                reason: "push_feed_only",
                retry_at: None,
            },
            LastOutcome::RefreshSkipped {
                reason: SkipReason::WithinPollCooldown,
            } => Self::Skipped {
                reason: "within_poll_cooldown",
                retry_at: None,
            },
            LastOutcome::RefreshSkipped {
                reason: SkipReason::RateLimitHold { retry_at },
            } => Self::Skipped {
                reason: "rate_limit_hold",
                retry_at: Some(retry_at),
            },
            LastOutcome::RefreshSkipped {
                reason: SkipReason::BrowserNotConnected,
            } => Self::Skipped {
                reason: "browser_not_connected",
                retry_at: None,
            },
            LastOutcome::RefreshSkipped {
                reason: SkipReason::BrowserSignInRequired,
            } => Self::Skipped {
                reason: "browser_sign_in_required",
                retry_at: None,
            },
            LastOutcome::RefreshSkipped {
                reason: SkipReason::BrowserOnDemandOnly,
            } => Self::Skipped {
                reason: "browser_on_demand_only",
                retry_at: None,
            },
        }
    }
}

pub(crate) fn amount(value: &Value) -> Option<Value> {
    match value {
        Value::Number(_) => Some(value.clone()),
        Value::String(text) => Decimal::parse_text(text)
            .ok()
            .map(|exact| Value::String(exact.to_string())),
        _ => None,
    }
}

fn float(value: &Value) -> Option<f64> {
    match value {
        Value::String(text) => Decimal::parse_text(text).ok().map(|exact| exact.to_f64()),
        other => other.as_f64(),
    }
}

pub fn export_account(
    account: &ConnectedAccount,
    fetched_at: Option<i64>,
    snapshot: Option<&Value>,
    outcome: LastOutcome,
    now: i64,
) -> AccountExport {
    let freshness = FreshnessState::evaluate(
        account.acquisition,
        account.provider,
        fetched_at,
        snapshot,
        Some(&account.preferences.hidden),
        now,
    );
    let stale = freshness.is_stale_with(&outcome);
    let expires_at =
        fetched_at.map(|at| at.saturating_add(account.acquisition.freshness_ttl_secs()));
    let oldest_reset_at = freshness.oldest_reset_at();
    AccountExport {
        account: AccountRefExport {
            id: account.id,
            provider: account.provider,
            email: account
                .email
                .as_ref()
                .map(|email| email.as_str().to_owned()),
            email_source: account.email_source,
            label: account.label.clone(),
        },
        acquisition: account.acquisition,
        freshness: freshness.as_str(),
        stale,
        fetched_at,
        expires_at,
        oldest_reset_at,
        outcome: OutcomeExport::from_outcome(account.acquisition, outcome),
        usage: snapshot.map(|s| public_usage(s, account, fetched_at, now)),
        observed_resets: snapshot.map_or_default(|snapshot| {
            observed_resets(
                account.provider,
                snapshot,
                &account.preferences.hidden,
                Timestamp(now),
            )
            .into_iter()
            .map(ObservedResetExport::from)
            .collect()
        }),
        details: None,
    }
}

pub fn snapshot_account(
    account: &ConnectedAccount,
    fetched_at: Option<i64>,
    snapshot: Option<&Value>,
    now: i64,
) -> Value {
    serde_json::to_value(export_account(
        account,
        fetched_at,
        snapshot,
        LastOutcome::Ok,
        now,
    ))
    .unwrap_or(Value::Null)
}

fn add_balance_advice(
    reading: &mut Value,
    key: &str,
    resource: &Value,
    account: &ConnectedAccount,
    fetched_at: Option<i64>,
    now: i64,
) {
    if let Some(crate::view::Note::Balance {
        amount,
        amount_at_risk_verified,
        parts,
        expires_at,
        next_expires_at,
        observed,
        ..
    }) = crate::view::build::balance(key, resource)
    {
        if !amount_at_risk_verified {
            reading["amount_at_risk_verified"] = json!(false);
        }
        if let Some(at) = next_expires_at {
            reading["next_expires_at"] = json!(at.0);
        }
        if let Some(at) = expires_at {
            let (amount, _) = credits::due(amount, None, &parts);
            let seconds = at.0.saturating_sub(now);
            if amount > 0.0 && seconds <= 0 && amount_at_risk_verified {
                reading["lost"] = json!(true);
            } else if amount > 0.0 {
                reading["needs_attention"] =
                    json!(seconds <= crate::view::build::EXPIRY_ATTENTION_SECS);
                if amount_at_risk_verified
                    && let Some(rate) = crate::view::balances::daily_rate(amount, seconds)
                {
                    reading["per_day"] = json!(rate);
                }
            }
        }
        if let Some(age) = observed
            .map(|(at, _)| at.0)
            .or(fetched_at)
            .map(|at| now.saturating_sub(at))
            .filter(|age| *age > 86_400)
        {
            reading["age_seconds"] = json!(age);
            if let Some(cmd) = crate::view::balances::renew_command(
                observed.map_or(account.acquisition, |(_, mode)| mode),
                account.id,
                account.acquisition,
                None,
            ) {
                reading["renew_command"] = json!(cmd);
            }
        }
    }
}

fn public_usage(
    snapshot: &Value,
    account: &ConnectedAccount,
    fetched_at: Option<i64>,
    now: i64,
) -> Value {
    let credit = (account.provider == UsageProvider::Claude)
        .then(|| crate::quota::claude::subscription_credit(snapshot))
        .flatten();
    let projected = credits::wallets_at(snapshot, account.provider, now);
    let mut resources = Map::new();
    let mut credit_balances = Vec::new();
    let mut losses = std::collections::BTreeMap::new();
    for (key, resource) in projected["resources"].as_object().into_iter().flatten() {
        if let Some(mut reading) = public_resource(resource, fetched_at, now) {
            add_balance_advice(&mut reading, key, resource, account, fetched_at, now);
            if resource["credit_parts"].is_array()
                && let Some(fields) = reading.as_object_mut()
            {
                fields.remove("per_day");
            }
            resources.insert(key.clone(), reading);
        }
        if !credits::is_wallet(account.provider, key) {
            continue;
        }
        let Some(mut reading) = public_credit(key, resource, account, fetched_at, now) else {
            continue;
        };
        if let Some(parts) = resource["credit_parts"].as_array() {
            reading["parts"] = json!(parts);
        }
        for loss in credits::losses(resource) {
            if let Some(entry) = public_credit(key, &loss, account, fetched_at, now)
                && entry["lost"] == true
                && let Some(at) = entry["expires_at"].as_i64()
            {
                losses.insert((credits::identity(key, resource), at), entry);
            }
        }
        credit_balances.push(reading);
    }
    for (key, resource) in credit_history(snapshot) {
        if let Some(reading) = public_credit(
            key,
            resource,
            account,
            resource["last_observed_at"].as_i64(),
            now,
        ) && reading["lost"] == true
            && let Some(at) = reading["expires_at"].as_i64()
        {
            losses
                .entry((credits::identity(key, resource), at))
                .or_insert(reading);
        }
    }
    if let Some(resets) = resources.get_mut("rateLimitResets") {
        let mut expiries: Vec<_> = snapshot["resets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|grant| grant["expiresAt"].as_i64())
            .collect();
        expiries.sort_unstable();
        if !expiries.is_empty() {
            resets["expires_at"] = json!(expiries);
        }
    }
    let mut usage = json!({"resources":resources});
    if !losses.is_empty() {
        usage["expired_credits"] = json!(losses.into_values().collect::<Vec<_>>());
    }
    if !credit_balances.is_empty() {
        usage["credit_balances"] = json!(credit_balances);
    }
    if let Some(credit) = credit {
        usage["subscription_api_credit"] = json!(credit);
    }
    if let Some(plan) = snapshot["plan"].as_str() {
        usage["plan"] = plan.into();
    }
    if let Some(notice) = snapshot["notice"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(jackin_core::plain)
    {
        usage["notice"] = notice.into();
    }
    if let Some(cap) = public_extra_usage_cap(&snapshot["extraUsageCap"]) {
        usage["extraUsageCap"] = cap;
    }
    if let Some(key_type @ ("management" | "standard")) = snapshot["key_type"].as_str() {
        usage["key_type"] = key_type.into();
    }
    usage
}

fn public_credit(
    key: &str,
    resource: &Value,
    account: &ConnectedAccount,
    fetched_at: Option<i64>,
    now: i64,
) -> Option<Value> {
    let mut reading = public_resource(resource, fetched_at, now)?;
    add_balance_advice(&mut reading, key, resource, account, fetched_at, now);
    let remaining = resource["subscription_api_credit"]["remaining_minor"].as_f64();
    reading["label"] = json!(
        if remaining.is_some() && remaining == resource["available"].as_f64() {
            "Subscription API credits"
        } else {
            "Credit balance"
        }
    );
    Some(reading)
}

pub fn apply_anthropic_credit_links(
    accounts: &mut [AccountExport],
    identities: &std::collections::BTreeMap<Uuid, String>,
    snapshots: &std::collections::BTreeMap<Uuid, (Option<i64>, &Value)>,
    link_accounts: &[(Uuid, UsageProvider)],
    now: i64,
) {
    let mut anthropic_by_org: std::collections::BTreeMap<String, Vec<Uuid>> =
        std::collections::BTreeMap::new();
    let mut claude_org_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for &(id, provider) in link_accounts {
        let identity = identities.get(&id).map(String::as_str);
        let payload = snapshots.get(&id).map(|(_, value)| *value);
        match provider {
            UsageProvider::AnthropicPlatform => {
                if let Some(org) = identity.and_then(credits::canonical_uuid) {
                    anthropic_by_org.entry(org).or_default().push(id);
                }
            }
            UsageProvider::Claude => {
                if let Some(org) = credits::claude_primary_org(identity, payload) {
                    *claude_org_counts.entry(org).or_default() += 1;
                }
            }
            _ => {}
        }
    }
    for entry in accounts.iter_mut() {
        if entry.account.provider != UsageProvider::Claude {
            continue;
        }
        let id = entry.account.id;
        let Some(org) = credits::claude_primary_org(
            identities.get(&id).map(String::as_str),
            snapshots.get(&id).map(|(_, value)| *value),
        ) else {
            continue;
        };
        if claude_org_counts.get(&org) != Some(&1) {
            continue;
        }
        let Some([platform_id]) = anthropic_by_org.get(&org).map(Vec::as_slice) else {
            continue;
        };
        let Some(&(fetched_at, payload)) = snapshots.get(platform_id) else {
            continue;
        };
        let Some(credit) = credits::active_platform_credit(payload, fetched_at, now) else {
            continue;
        };
        let Some(usage) = entry.usage.as_mut() else {
            continue;
        };
        let Some(target) = usage["subscription_api_credit"].as_object_mut() else {
            continue;
        };
        if target.get("linked").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        target.insert("linked".to_owned(), json!(true));
        target.insert("remaining_usd".to_owned(), json!(credit.remaining_usd));
        target.remove("guidance");
        if let Some(expires_at) = credit.expires_at {
            target.insert("expires_at".to_owned(), json!(expires_at));
        }
        if let Some(at) = credit.fetched_at {
            target.insert("fetched_at".to_owned(), json!(at));
        }
    }
}

fn public_extra_usage_cap(cap: &Value) -> Option<Value> {
    let limit = cap["limit"]
        .as_f64()
        .filter(|limit| limit.is_finite() && *limit >= 0.0)?;
    let unit = match &cap["unit"] {
        Value::Null => "usd".to_owned(),
        Value::String(raw) if raw.len() == 3 && raw.bytes().all(|b| b.is_ascii_alphabetic()) => {
            raw.to_ascii_lowercase()
        }
        _ => return None,
    };
    Some(json!({"limit": limit, "unit": unit}))
}

fn public_resource(resource: &Value, fetched_at: Option<i64>, now: i64) -> Option<Value> {
    let kind = resource["kind"].as_str()?;
    if !matches!(
        kind,
        "consumption" | "balance" | "amount" | "quota" | "offer"
    ) {
        return None;
    }
    let mut reading = json!({"kind": kind});
    if let Some(label) = resource["label"].as_str().filter(|s| !s.trim().is_empty()) {
        reading["label"] = credits::sanitized_label(label).into();
    }
    if kind == "offer" {
        if let Some(unit) = resource["unit"].as_str() {
            reading["unit"] = unit.into();
        }
        if let Some(state) = resource["state"].as_str().filter(|s| !s.trim().is_empty()) {
            reading["state"] = state.into();
        }
        if let Some(detail) = resource["detail"].as_str().filter(|s| !s.trim().is_empty()) {
            reading["detail"] = detail.into();
        }
        if let Some(value) = amount(&resource["value"]) {
            reading["value"] = value;
        }
    } else {
        let unit = resource["unit"].as_str()?;
        reading["unit"] = unit.into();
        for field in ["used", "limit", "remaining", "available", "amount"] {
            if let Some(value) = amount(&resource[field]) {
                reading[field] = value;
            }
        }
        for field in [
            "remaining_fraction",
            "remaining_percent",
            "utilization",
            "starts_at",
            "exponent",
            "boost_permille",
            "base_remaining_percent",
            "remaining_ms",
            "usd",
        ] {
            if resource[field].is_number() {
                reading[field] = resource[field].clone();
            }
        }
        if reading.get("utilization").is_none()
            && let Some(limit) = float(&reading["limit"]).filter(|n| *n > 0.0)
            && let Some(used) = float(&reading["used"])
        {
            reading["utilization"] = json!(used / limit);
        }
        if let Some(currency) = resource["currency"]
            .as_str()
            .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_alphabetic()))
        {
            reading["currency"] = currency.into();
        }
        if let Some(
            status @ ("not_in_plan" | "unlimited" | "exhausted" | "limited" | "unreported"),
        ) = resource["status"].as_str()
        {
            reading["status"] = status.into();
        }
        if let Some(credit_source @ ("profile" | crate::admin_api::ADMIN_CREDIT_SOURCE)) =
            resource["credit_source"].as_str()
        {
            reading["credit_source"] = credit_source.into();
        }
    }
    for (field, alias) in [
        ("resets_at", "resetsAt"),
        ("window_seconds", "windowSeconds"),
        ("expires_at", "expiresAt"),
    ] {
        if let Some(n) = resource[field]
            .as_i64()
            .or_else(|| resource[alias].as_i64())
        {
            reading[field] = n.into();
        }
    }
    if matches!(kind, "consumption" | "quota")
        && is_rolled_over(fetched_at, reading["resets_at"].as_i64(), now)
    {
        reading["rolled_over"] = json!(true);
    }
    Some(reading)
}
