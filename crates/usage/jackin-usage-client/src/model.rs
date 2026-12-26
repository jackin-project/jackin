// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use uuid::Uuid;

use crate::ClientError;

macro_rules! string_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant,)+
            Unknown(String),
        }

        #[cfg(test)]
        impl schemars::JsonSchema for $name {
            fn schema_name() -> String {
                stringify!($name).to_owned()
            }

            fn json_schema(_: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
                schemars::schema::Schema::Object(schemars::schema::SchemaObject {
                    instance_type: Some(schemars::schema::InstanceType::String.into()),
                    enum_values: Some(vec![$(serde_json::Value::from($text)),+]),
                    ..schemars::schema::SchemaObject::default()
                })
            }
        }

        impl $name {
            pub(crate) fn from_wire(text: &str) -> Self {
                match text {
                    $($text => Self::$variant,)+
                    other => Self::Unknown(other.to_owned()),
                }
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $text,)+
                    Self::Unknown(text) => text,
                }
            }
        }
    };
}

string_enum!(Acquisition {
    PolledApi => "polled_api",
    PushStatusLine => "push_status_line",
    BrowserCapture => "browser_capture",
});

string_enum!(Freshness {
    NeverRead => "never_read",
    Fresh => "fresh",
    Stale => "stale",
    PastReset => "past_reset",
});

string_enum!(FailureKind {
    Authentication => "authentication",
    Network => "network",
    Service => "service",
    RateLimited => "rate_limited",
    Timeout => "timeout",
    Limitation => "limitation",
    Parse => "parse",
});

string_enum!(Recovery {
    Reconnect => "reconnect",
    Recapture => "recapture",
    WaitForStatusLine => "wait_for_status_line",
    RetryOrWait => "retry_or_wait",
});

string_enum!(SkipReason {
    PushFeedOnly => "push_feed_only",
    WithinPollCooldown => "within_poll_cooldown",
    RateLimitHold => "rate_limit_hold",
    BrowserNotConnected => "browser_not_connected",
    BrowserSignInRequired => "browser_sign_in_required",
    BrowserOnDemandOnly => "browser_on_demand_only",
});

string_enum!(Status {
    NotInPlan => "not_in_plan",
    Unlimited => "unlimited",
    Exhausted => "exhausted",
    Limited => "limited",
    Unreported => "unreported",
});

string_enum!(SpendKind {
    ExpiringBalance => "expiring_balance",
    ResetCredit => "reset_credit",
    QuotaWindow => "quota_window",
});

string_enum!(SpendFirstKind {
    ClaimReset => "claim_reset",
    UseBalance => "use_balance",
    UseAllowance => "use_allowance",
    UseAnnouncedAllowance => "use_announced_allowance",
    UseRefilledAllowance => "use_refilled_allowance",
    HoldReserve => "hold_reserve",
    PaidFallback => "paid_fallback",
    VerifyReading => "verify_reading",
    VerifyResetScope => "verify_reset_scope",
    VerifyClaimPace => "verify_claim_pace",
});

string_enum!(SpendFirstSource {
    SavedReset => "saved_reset",
    ExpiringBalance => "expiring_balance",
    ProviderWindow => "provider_window",
    ObservedProviderRefill => "observed_provider_refill",
    AnnouncedReset => "announced_reset",
    SavedPaidCreditBalance => "saved_paid_credit_balance",
    StaleReading => "stale_reading",
});

string_enum!(SpendFirstPace {
    NotMeasured => "not_measured",
});

string_enum!(SpendRoute {
    RunningClient => "running_client",
    ApiKey => "api_key",
    Browser => "browser",
});

string_enum!(StartState {
    Now => "now",
    From => "from",
    By => "by",
});

string_enum!(CatalogStatus {
    Connected => "connected",
    NotConnected => "not_connected",
});

string_enum!(KeyType {
    Standard => "standard",
    Management => "management",
});

string_enum!(EmailSource {
    Provider => "provider",
    User => "user",
});

string_enum!(ResetCause {
    Provider => "provider",
    NotKnown => "unknown",
});

string_enum!(HintKind {
    Refill => "refill",
    Credit => "credit",
    NotStated => "unknown",
});

string_enum!(HintForm {
    At => "at",
    By => "by",
    Between => "between",
    Around => "around",
});

string_enum!(HintStatus {
    Active => "active",
    Unconfirmed => "unconfirmed",
    Landed => "landed",
});

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProviderId(String);

impl ProviderId {
    pub fn parse(text: &str) -> Result<Self, ClientError> {
        let valid = (1..=40).contains(&text.len())
            && !text.starts_with('-')
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(ClientError::InvalidDocument {
                detail: format!("invalid provider id {text:?}"),
            })
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AccountId(Uuid);

impl AccountId {
    #[must_use]
    pub const fn new(id: Uuid) -> Self {
        Self(id)
    }

    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixSeconds(i64);

impl UnixSeconds {
    #[must_use]
    pub const fn new(seconds: i64) -> Self {
        Self(seconds)
    }

    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Ok,
    Failed {
        kind: FailureKind,
        message: String,
        retry_at: Option<UnixSeconds>,
        recovery: Recovery,
    },
    Skipped {
        reason: SkipReason,
        retry_at: Option<UnixSeconds>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Number {
    pub value: f64,
    pub exact: Option<String>,
}

macro_rules! measures {
    ($($name:ident),+) => {$(
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct $name {
            pub unit: Option<String>,
            pub used: Option<Number>,
            pub limit: Option<Number>,
            pub remaining: Option<Number>,
            pub available: Option<Number>,
            pub amount: Option<Number>,
            pub utilization: Option<f64>,
            pub remaining_percent: Option<f64>,
            pub base_remaining_percent: Option<f64>,
            pub remaining_fraction: Option<f64>,
            pub remaining_ms: Option<i64>,
            pub boost_permille: Option<i64>,
            pub starts_at: Option<UnixSeconds>,
            pub resets_at: Option<UnixSeconds>,
            pub window_seconds: Option<i64>,
            pub expires_at: Vec<UnixSeconds>,
            pub exponent: Option<i32>,
            pub currency: Option<String>,
            pub usd: Option<f64>,
            pub status: Option<Status>,
            pub rolled_over: bool,
        }
    )+};
}

measures!(Consumption, Quota, Balance, Amount);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Offer {
    pub unit: Option<String>,
    pub state: Option<String>,
    pub label: Option<String>,
    pub detail: Option<String>,
    pub value: Option<Number>,
    pub expires_at: Vec<UnixSeconds>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reading {
    Consumption(Consumption),
    Quota(Quota),
    Balance(Balance),
    Amount(Amount),
    Offer(Offer),
    Unknown { kind: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Resource {
    pub key: String,
    pub reading: Reading,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountUsage {
    pub plan: Option<String>,
    pub notice: Option<String>,
    pub extra_usage_cap: Option<ExtraUsageCap>,
    pub key_type: Option<KeyType>,
    pub resources: Vec<Resource>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub id: AccountId,
    pub provider: ProviderId,
    pub email: Option<String>,
    pub email_source: Option<EmailSource>,
    pub label: String,
    pub acquisition: Acquisition,
    pub freshness: Freshness,
    pub stale: bool,
    pub fetched_at: Option<UnixSeconds>,
    pub expires_at: Option<UnixSeconds>,
    pub outcome: Outcome,
    pub usage: Option<AccountUsage>,
    pub observed_resets: Vec<ObservedReset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedReset {
    pub window: String,
    pub name: String,
    pub cause: ResetCause,
    pub from: UnixSeconds,
    pub until: UnixSeconds,
    pub used_percent_before: u16,
    pub used_percent_after: u16,
    pub returned_percent: u16,
    pub resets_at: Option<UnixSeconds>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HintTime {
    pub form: HintForm,
    pub at: UnixSeconds,
    pub until: Option<UnixSeconds>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedReset {
    pub id: String,
    pub provider: ProviderId,
    pub accounts: Vec<String>,
    pub kind: HintKind,
    pub time: HintTime,
    pub status: HintStatus,
    pub note: Option<String>,
    pub url: Option<String>,
    pub created_at: UnixSeconds,
    pub zone: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedMark {
    pub hint: String,
    pub kind: HintKind,
    pub time: HintTime,
    pub provider_resets_at: Option<UnixSeconds>,
}

impl Account {
    #[must_use]
    pub fn display_name(&self) -> String {
        match (self.email.as_deref(), self.label.trim()) {
            (Some(email), "") => email.to_owned(),
            (Some(email), nickname) if nickname.eq_ignore_ascii_case(email) => email.to_owned(),
            (Some(email), nickname) => format!("{email} · {nickname}"),
            (None, label) => label.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpendStep {
    pub kind: SpendKind,
    pub spendable: String,
    pub deadline: String,
    pub deadline_at: UnixSeconds,
    pub recommendation: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpendFirstAction {
    pub kind: SpendFirstKind,
    pub provider_name: String,
    pub source: SpendFirstSource,
    pub pace: SpendFirstPace,
    pub account_ids: Vec<AccountId>,
    pub account_labels: Vec<String>,
    pub window: Option<String>,
    pub window_label: Option<String>,
    pub reset_scope: Option<String>,
    pub route: Option<SpendRoute>,
    pub balance_label: Option<String>,
    pub claim_after_prior_steps: bool,
    pub until: Option<UnixSeconds>,
    pub start_by: Option<UnixSeconds>,
    pub available_at: Option<UnixSeconds>,
    pub target_used_percent: Option<u8>,
    pub used_percent: Option<f64>,
    pub required_pct_per_hour: Option<f64>,
    pub required_rate_from: Option<UnixSeconds>,
    pub assumed_pct_per_hour: Option<f64>,
    pub hint_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpendPriority {
    pub rank: u32,
    pub parallel_count: u32,
    pub account: AccountId,
    pub route: SpendRoute,
    pub start: StartState,
    pub start_by: UnixSeconds,
    pub available_at: UnixSeconds,
    pub kind: SpendKind,
    pub provider_name: String,
    pub account_label: String,
    pub spendable: String,
    pub deadline: String,
    pub deadline_at: UnixSeconds,
    pub run: String,
    pub recommendation: String,
    pub required_pct_per_hour: Option<f64>,
    pub spare: bool,
    pub steps: Vec<SpendStep>,
    pub expected_reset: Option<ExpectedMark>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: ProviderId,
    pub name: String,
    pub status: CatalogStatus,
    pub account_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefreshSummary {
    pub total: u32,
    pub refreshed: u32,
    pub skipped: u32,
    pub failed: u32,
    pub hubs_failed: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub generated_at: UnixSeconds,
    pub accounts: Vec<Account>,
    pub spend_first: Vec<SpendFirstAction>,
    pub spend_priority: Vec<SpendPriority>,
    pub expected_resets: Vec<ExpectedReset>,
    pub providers: Vec<CatalogEntry>,
    pub summary: Option<RefreshSummary>,
    pub has_usage: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResetGrant {
    pub number: u32,
    pub kind: String,
    pub expires_at: Option<UnixSeconds>,
    pub usable: bool,
    pub remaining: u32,
    pub clears: Vec<String>,
    pub gives_back_weekly: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Totals {
    pub values: BTreeMap<String, Number>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageRange {
    pub observed_days: Option<u32>,
    pub expected_days: Option<u32>,
    pub totals: Totals,
    pub by_model: BTreeMap<String, Totals>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    pub counts: BTreeMap<String, UsageRange>,
    pub credits: BTreeMap<String, UsageRange>,
    pub ranges: BTreeMap<String, UsageRange>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeriodSpend {
    pub today: Option<Totals>,
    pub this_week: Option<Totals>,
    pub this_month: Option<Totals>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExtraUsageCap {
    pub limit: f64,
    pub unit: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Activity {
    pub expected_days: Option<u32>,
    pub observed_days: Option<u32>,
    pub as_of: Option<String>,
    pub days: BTreeMap<String, UsageRange>,
    pub yesterday: Option<UsageRange>,
    pub prior_30_days: Option<Totals>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountDetails {
    pub account: AccountId,
    pub lines: Vec<String>,
    pub resets: Vec<ResetGrant>,
    pub history: Option<History>,
    pub period_spend: Option<PeriodSpend>,
    pub notice: Option<String>,
    pub extra_usage_cap: Option<ExtraUsageCap>,
    pub activity: Option<Activity>,
    pub key_type: Option<KeyType>,
}
