// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;

use crate::label::{display_label, shown};
use crate::model::{
    Account, AccountDetails, AccountId, AccountUsage, Acquisition, Activity, Amount, Balance,
    CatalogEntry, CatalogStatus, Consumption, CreditPart, EmailSource, ExpectedMark, ExpectedReset,
    ExtraUsageCap, FailureKind, Freshness, HintForm, HintKind, HintStatus, HintTime, History,
    KeyType, Number, ObservedReset, Offer, Outcome, PeriodSpend, ProviderId, Quota, Reading,
    Recovery, RefreshSummary, ResetCause, ResetGrant, Resource, SkipReason, Snapshot, SpendKind,
    SpendPriority, SpendRoute, SpendStep, StartState, Status, SubscriptionCredit, Totals,
    UnixSeconds, UsageRange,
};
use crate::{ClientError, SUPPORTED_SCHEMA, wire};

type Decoded<T> = Result<T, ClientError>;

fn invalid(detail: impl ToString) -> ClientError {
    ClientError::InvalidDocument {
        detail: detail.to_string(),
    }
}

fn parse<T: DeserializeOwned>(stdout: &[u8]) -> Decoded<T> {
    serde_json::from_slice(stdout).map_err(invalid)
}

fn document(stdout: &[u8]) -> Decoded<wire::Document> {
    let probe: wire::SchemaProbe = parse(stdout)?;
    if probe.schema != SUPPORTED_SCHEMA {
        return Err(ClientError::SchemaMismatch {
            found: probe.schema,
            expected: SUPPORTED_SCHEMA,
        });
    }
    parse(stdout)
}

pub fn decode_snapshot(stdout: &[u8]) -> Result<Snapshot, ClientError> {
    let document = document(stdout)?;
    let accounts = document
        .accounts
        .into_iter()
        .map(account)
        .collect::<Decoded<Vec<_>>>()?;
    Ok(Snapshot {
        generated_at: UnixSeconds::new(document.generated_at),
        has_usage: accounts.iter().any(|account| account.usage.is_some()),
        accounts,
        spend_priority: document
            .spend_priority
            .into_iter()
            .map(spend)
            .collect::<Decoded<_>>()?,
        expected_resets: document
            .expected_resets
            .into_iter()
            .map(expected_reset)
            .collect::<Decoded<_>>()?,
        providers: document
            .providers
            .into_iter()
            .map(catalog)
            .collect::<Decoded<_>>()?,
        summary: document.summary.map(|s| RefreshSummary {
            total: s.total,
            refreshed: s.refreshed,
            skipped: s.skipped,
            failed: s.failed,
            hubs_failed: s.hubs_failed,
        }),
    })
}

pub fn decode_details(stdout: &[u8]) -> Result<Vec<AccountDetails>, ClientError> {
    document(stdout)?
        .accounts
        .into_iter()
        .map(details)
        .collect()
}

fn seconds(value: i64) -> UnixSeconds {
    UnixSeconds::new(value)
}

fn parse_email(raw: &str) -> Decoded<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 320
        || trimmed.chars().any(crate::label::is_invisible_or_separator)
    {
        return Err(invalid(format!("invalid account email {raw:?}")));
    }
    let Some((user, domain)) = trimmed.split_once('@') else {
        return Err(invalid(format!("invalid account email {raw:?}")));
    };
    if user.is_empty() || domain.is_empty() || domain.contains('@') {
        return Err(invalid(format!("invalid account email {raw:?}")));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn account(wire: wire::Account) -> Decoded<Account> {
    let email = wire.account.email.as_deref().map(parse_email).transpose()?;
    let email_source = wire
        .account
        .email_source
        .as_deref()
        .map(EmailSource::from_wire);
    if email.is_none() && email_source.is_some() {
        return Err(invalid("email_source requires email"));
    }
    let label = if email.is_some() {
        shown(&wire.account.label).unwrap_or_default()
    } else {
        display_label(&wire.account.label)
    };
    let usage = wire.usage.map(usage_of);
    Ok(Account {
        id: AccountId::new(wire.account.id),
        provider: ProviderId::parse(&wire.account.provider)?,
        email,
        email_source,
        label,
        acquisition: Acquisition::from_wire(&wire.acquisition),
        freshness: Freshness::from_wire(&wire.freshness),
        stale: wire.stale,
        fetched_at: wire.fetched_at.map(seconds),
        expires_at: wire.expires_at.map(seconds),
        outcome: outcome(wire.outcome),
        usage: usage.transpose()?,
        observed_resets: wire
            .observed_resets
            .into_iter()
            .map(observed_reset)
            .collect(),
    })
}

fn observed_reset(wire: wire::ObservedReset) -> ObservedReset {
    ObservedReset {
        window: wire.window,
        name: wire.name,
        cause: ResetCause::from_wire(&wire.cause),
        from: seconds(wire.from),
        until: seconds(wire.until),
        used_percent_before: wire.used_percent_before,
        used_percent_after: wire.used_percent_after,
        returned_percent: wire.returned_percent,
        resets_at: wire.resets_at.map(seconds),
    }
}

fn hint_time(form: &str, at: i64, until: Option<i64>) -> HintTime {
    HintTime {
        form: HintForm::from_wire(form),
        at: seconds(at),
        until: until.map(seconds),
    }
}

fn expected_reset(wire: wire::ExpectedReset) -> Decoded<ExpectedReset> {
    Ok(ExpectedReset {
        provider: ProviderId::parse(&wire.provider)?,
        accounts: wire
            .accounts
            .iter()
            .map(|account| display_label(account))
            .collect(),
        kind: HintKind::from_wire(&wire.kind),
        time: hint_time(&wire.form, wire.at, wire.until),
        status: HintStatus::from_wire(&wire.status),
        note: wire.note.as_deref().and_then(shown),
        url: wire.url.as_deref().and_then(shown),
        created_at: seconds(wire.created_at),
        zone: wire.zone,
        id: wire.id,
    })
}

fn expected_mark(wire: wire::ExpectedMark) -> ExpectedMark {
    ExpectedMark {
        kind: HintKind::from_wire(&wire.kind),
        time: hint_time(&wire.form, wire.at, wire.until),
        provider_resets_at: wire.provider_resets_at.map(seconds),
        hint: wire.id,
    }
}

fn outcome(wire: wire::Outcome) -> Outcome {
    match wire {
        wire::Outcome::Ok => Outcome::Ok,
        wire::Outcome::Failed {
            kind,
            message,
            retry_at,
            recovery,
        } => Outcome::Failed {
            kind: FailureKind::from_wire(&kind),
            message,
            retry_at: retry_at.map(seconds),
            recovery: Recovery::from_wire(&recovery),
        },
        wire::Outcome::Skipped { reason, retry_at } => Outcome::Skipped {
            reason: SkipReason::from_wire(&reason),
            retry_at: retry_at.map(seconds),
        },
    }
}

fn extra_usage_cap_of(cap: wire::ExtraUsageCap) -> ExtraUsageCap {
    ExtraUsageCap {
        limit: cap.limit,
        unit: cap.unit,
    }
}

fn trimmed_non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn usage_of(wire: wire::Usage) -> Decoded<AccountUsage> {
    Ok(AccountUsage {
        credit_balances: wire
            .credit_balances
            .into_iter()
            .map(reading_only)
            .collect::<Decoded<_>>()?,
        expired_credits: wire
            .expired_credits
            .into_iter()
            .map(reading_only)
            .collect::<Decoded<_>>()?,
        subscription_api_credit: wire
            .subscription_api_credit
            .map(|credit| SubscriptionCredit {
                linked: credit.linked,
                monthly_usd: credit.monthly_usd,
                remaining_usd: credit.remaining_usd,
                expires_at: credit.expires_at.map(seconds),
                fetched_at: credit.fetched_at.map(seconds),
                guidance: trimmed_non_empty(credit.guidance),
            }),
        plan: wire.plan,
        notice: trimmed_non_empty(wire.notice),
        extra_usage_cap: wire.extra_usage_cap.map(extra_usage_cap_of),
        key_type: wire.key_type.as_deref().map(KeyType::from_wire),
        resources: wire
            .resources
            .into_iter()
            .map(|(key, reading)| {
                let (label, reading) = self::reading(reading)?;
                Ok(Resource {
                    key,
                    label,
                    reading,
                })
            })
            .collect::<Decoded<_>>()?,
    })
}

fn number(wire: wire::Num) -> Decoded<Number> {
    match wire {
        wire::Num::Number(value) => Ok(Number { value, exact: None }),
        wire::Num::Text(text) => match text.trim().parse::<f64>() {
            Ok(value) if value.is_finite() => Ok(Number {
                value,
                exact: Some(text),
            }),
            _ => Err(invalid(format!("{text:?} is not a decimal number"))),
        },
    }
}

fn number_opt(wire: Option<wire::Num>) -> Decoded<Option<Number>> {
    wire.map(number).transpose()
}

fn expiries(wire: Option<wire::OneOrMany>) -> Vec<UnixSeconds> {
    match wire {
        None => Vec::new(),
        Some(wire::OneOrMany::One(at)) => vec![seconds(at)],
        Some(wire::OneOrMany::Many(all)) => all.into_iter().map(seconds).collect(),
    }
}

fn credit_parts(parts: Vec<wire::CreditPart>) -> Decoded<Vec<CreditPart>> {
    parts
        .into_iter()
        .map(|part| {
            Ok(CreditPart {
                available: number_opt(part.available)?,
                expires_at: seconds(part.expires_at),
            })
        })
        .collect()
}

macro_rules! measure {
    ($ty:ident, $wire:expr) => {{
        let wire = $wire;
        $ty {
            label: wire.label.as_deref().and_then(shown),
            unit: wire.unit,
            used: number_opt(wire.used)?,
            limit: number_opt(wire.limit)?,
            remaining: number_opt(wire.remaining)?,
            available: number_opt(wire.available)?,
            amount: number_opt(wire.amount)?,
            utilization: wire.utilization,
            remaining_percent: wire.remaining_percent,
            base_remaining_percent: wire.base_remaining_percent,
            remaining_fraction: wire.remaining_fraction,
            remaining_ms: wire.remaining_ms,
            boost_permille: wire.boost_permille,
            starts_at: wire.starts_at.map(seconds),
            resets_at: wire.resets_at.map(seconds),
            window_seconds: wire.window_seconds,
            expires_at: expiries(wire.expires_at),
            next_expires_at: wire.next_expires_at.map(seconds),
            parts: credit_parts(wire.parts.unwrap_or_default())?,
            exponent: wire.exponent,
            currency: wire.currency,
            usd: wire.usd,
            status: wire.status.as_deref().map(Status::from_wire),
            rolled_over: wire.rolled_over,
            amount_at_risk_verified: wire.amount_at_risk_verified,
            needs_attention: wire.needs_attention,
            per_day: wire.per_day,
            age_seconds: wire.age_seconds,
            renew_command: trimmed_non_empty(wire.renew_command),
            credit_source: trimmed_non_empty(wire.credit_source),
            lost: wire.lost,
        }
    }};
}

fn reading_only(wire: wire::Reading) -> Decoded<Reading> {
    reading(wire).map(|(_, reading)| reading)
}

fn reading(wire: wire::Reading) -> Decoded<(Option<String>, Reading)> {
    let wire = match wire {
        wire::Reading::Known(fields) => *fields,
        wire::Reading::Unknown { kind } => return Ok((None, Reading::Unknown { kind })),
    };
    let label = wire.label.as_deref().and_then(shown);
    let reading = match wire.kind {
        wire::Kind::Consumption => Reading::Consumption(measure!(Consumption, wire)),
        wire::Kind::Quota => Reading::Quota(measure!(Quota, wire)),
        wire::Kind::Balance => Reading::Balance(measure!(Balance, wire)),
        wire::Kind::Amount => Reading::Amount(measure!(Amount, wire)),
        wire::Kind::Offer => Reading::Offer(Offer {
            unit: wire.unit,
            state: wire.state,
            label: label.clone(),
            detail: wire.detail,
            value: number_opt(wire.value)?,
            expires_at: expiries(wire.expires_at),
        }),
    };
    Ok((label, reading))
}

fn spend(wire: wire::Spend) -> Decoded<SpendPriority> {
    Ok(SpendPriority {
        rank: wire.rank,
        parallel_count: wire.parallel_count,
        account: AccountId::new(wire.account_id),
        route: SpendRoute::from_wire(&wire.route),
        start: StartState::from_wire(&wire.start),
        start_by: seconds(wire.start_by),
        available_at: seconds(wire.available_at),
        kind: SpendKind::from_wire(&wire.kind),
        provider_name: wire.provider,
        account_label: display_label(&wire.account),
        spendable: wire.spendable,
        deadline: wire.deadline,
        deadline_at: seconds(wire.deadline_at),
        run: wire.run,
        recommendation: wire.recommendation,
        required_pct_per_hour: wire.required_pct_per_hour,
        spare: wire.spare,
        expected_reset: wire.expected_reset.map(expected_mark),
        steps: wire
            .steps
            .into_iter()
            .map(|step| SpendStep {
                kind: SpendKind::from_wire(&step.kind),
                spendable: step.spendable,
                deadline: step.deadline,
                deadline_at: seconds(step.deadline_at),
                recommendation: step.recommendation,
            })
            .collect(),
    })
}

fn catalog(wire: wire::Catalog) -> Decoded<CatalogEntry> {
    Ok(CatalogEntry {
        id: ProviderId::parse(&wire.id)?,
        name: wire.name,
        status: CatalogStatus::from_wire(&wire.status),
        account_count: wire.account_count,
    })
}

fn totals(wire: BTreeMap<String, wire::Num>) -> Decoded<Totals> {
    Ok(Totals {
        values: wire
            .into_iter()
            .map(|(key, value)| Ok((key, number(value)?)))
            .collect::<Decoded<_>>()?,
    })
}

fn range(wire: wire::Range) -> Decoded<UsageRange> {
    Ok(UsageRange {
        observed_days: wire.observed_days,
        expected_days: wire.expected_days,
        totals: totals(wire.totals)?,
        by_model: wire
            .by_model
            .into_iter()
            .map(|(model, values)| Ok((model, totals(values)?)))
            .collect::<Decoded<_>>()?,
    })
}

fn ranges(wire: BTreeMap<String, wire::Range>) -> Decoded<BTreeMap<String, UsageRange>> {
    wire.into_iter()
        .map(|(key, value)| Ok((key, range(value)?)))
        .collect()
}

fn history(wire: wire::History) -> Decoded<History> {
    Ok(History {
        counts: ranges(wire.counts.map_or_default(|d| d.days))?,
        credits: ranges(wire.credits.map_or_default(|d| d.days))?,
        ranges: ranges(wire.ranges)?,
    })
}

fn period_spend(wire: wire::PeriodSpend) -> Decoded<PeriodSpend> {
    Ok(PeriodSpend {
        today: wire.today.map(totals).transpose()?,
        this_week: wire.this_week.map(totals).transpose()?,
        this_month: wire.this_month.map(totals).transpose()?,
    })
}

fn activity(wire: wire::Activity) -> Decoded<Activity> {
    Ok(Activity {
        expected_days: wire.expected_days,
        observed_days: wire.observed_days,
        as_of: wire.as_of,
        days: ranges(wire.days)?,
        yesterday: wire.yesterday.map(range).transpose()?,
        prior_30_days: wire.prior_30_days.map(totals).transpose()?,
    })
}

fn reset(index: usize, wire: wire::Reset) -> Decoded<ResetGrant> {
    let number = u32::try_from(index + 1).map_err(invalid)?;
    Ok(ResetGrant {
        number,
        kind: wire.kind.unwrap_or_else(|| "reset".to_owned()),
        expires_at: wire.expires_at.map(seconds),
        usable: wire.usable.unwrap_or(false),
        remaining: wire.remaining.unwrap_or(0),
        clears: wire.clears,
        gives_back_weekly: wire.gives_back_weekly.unwrap_or(false),
    })
}

fn details(wire: wire::Account) -> Decoded<AccountDetails> {
    let usage = wire.usage;
    let (resets, history_of, period, notice, cap, act, key_type) = match usage {
        Some(usage) => (
            usage.resets,
            usage.history,
            usage.period_spend,
            usage.notice,
            usage.extra_usage_cap,
            usage.activity,
            usage.key_type,
        ),
        None => (Vec::new(), None, None, None, None, None, None),
    };
    Ok(AccountDetails {
        account: AccountId::new(wire.account.id),
        lines: wire.details.unwrap_or_default(),
        resets: resets
            .into_iter()
            .enumerate()
            .map(|(index, grant)| reset(index, grant))
            .collect::<Decoded<_>>()?,
        history: history_of.map(history).transpose()?,
        period_spend: period.map(period_spend).transpose()?,
        notice: trimmed_non_empty(notice),
        extra_usage_cap: cap.map(extra_usage_cap_of),
        activity: act.map(activity).transpose()?,
        key_type: key_type.as_deref().map(KeyType::from_wire),
    })
}
