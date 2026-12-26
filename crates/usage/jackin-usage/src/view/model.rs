// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{HintId, HintKind, HintTime, Timestamp};
use uuid::Uuid;

use super::expected::{ExpectedReset, HintStatus};
use super::observed::{AbsentWindow, ObservedReset};
use crate::accounts::{EmailSource, UsageProvider, format_account_display};
use crate::local::{LocalProfile, LocalTool};
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction};

pub(super) const SHORT_ID: usize = 8;
const COMPARE_EPSILON: f64 = 1e-9;
const BASIS_POINTS: f64 = 10_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct UsageView {
    pub organization: Option<String>,
    pub now: Timestamp,
    pub utc_offset_secs: i32,
    pub warn_at: UsedFraction,
    pub critical_at: UsedFraction,
    pub groups: Vec<ProviderGroup>,
    pub attention: Vec<Attention>,
    pub expected_resets: Vec<ExpectedReset>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderGroup {
    pub provider: UsageProvider,
    pub name: &'static str,
    pub accounts: Vec<AccountQuota>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeterTree {
    pub root: Meter,
    pub children: Vec<Meter>,
}

impl MeterTree {
    pub fn meters(&self) -> impl Iterator<Item = &Meter> {
        std::iter::once(&self.root).chain(self.children.iter())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchedLocalProfile {
    pub tool: LocalTool,
    pub display_path: String,
    pub alias: Option<String>,
    pub active_in_env: bool,
    pub recent: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountQuota {
    pub id: Uuid,
    pub email: Option<String>,
    pub email_source: Option<EmailSource>,
    pub concealed: bool,
    pub label: String,
    pub identity: Option<String>,
    pub plan: Option<String>,
    pub acquisition: AcquisitionMode,
    pub freshness: FreshnessState,
    pub outcome: LastOutcome,
    pub duplicates: Vec<Uuid>,
    pub meter_trees: Vec<MeterTree>,
    pub hidden_meters: Vec<Meter>,
    pub notes: Vec<Note>,
    pub facts: Vec<Fact>,
    pub matched_profiles: Vec<MatchedLocalProfile>,
    pub expected: Option<ExpectedDeadline>,
    pub observed: Vec<ObservedReset>,
    pub provider_resets: BTreeMap<String, Timestamp>,
    pub absent_windows: BTreeMap<String, AbsentWindow>,
    pub last_windows: BTreeMap<String, AbsentWindow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    pub key: String,
    pub name: String,
    pub role: Role,
    pub window_secs: Option<u32>,
    pub resets_at: Option<Timestamp>,
    pub used: Used,
    pub rolled_over: bool,
    pub expected: Option<ExpectedDeadline>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedDeadline {
    pub hint: HintId,
    pub kind: HintKind,
    pub time: HintTime,
    pub at: Timestamp,
    pub status: HintStatus,
    pub(super) uncertain_start: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Overall,
    Scoped,
    Addon,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Used {
    Fraction(UsedFraction),
    Amount {
        used: f64,
        limit: PositiveAmount,
        unit: Unit,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct UsedFraction(f64);

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct PositiveAmount(f64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unit {
    Credits,
    Tokens,
    Requests,
    Searches,
    Cents,
    Monetary,
    Money(Currency),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Currency([u8; 3]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodayTokens {
    Hidden,
    Unavailable,
    Count(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    RemainingQuota {
        key: String,
        label: String,
        amount: f64,
        resets_at: Option<Timestamp>,
        rolled_over: bool,
    },
    Balance {
        key: String,
        label: String,
        amount: f64,
        unit: Unit,
        approx: Option<(f64, Currency)>,
        expires_at: Option<Timestamp>,
    },
    Resets(Vec<ResetCredit>),
    Tokens {
        today: TodayTokens,
        yesterday: Option<Activity>,
        last30: Option<Activity>,
    },
    Spend {
        today: Option<f64>,
        week: Option<f64>,
        month: Option<f64>,
        byok: Option<f64>,
        currency: Currency,
    },
    Daily {
        key: String,
        label: String,
        records: Option<u64>,
        lines: Vec<String>,
    },
    Offer {
        key: String,
        label: String,
        state: OfferState,
        amount: Option<f64>,
        unit: Option<Unit>,
        expires_at: Option<Timestamp>,
        detail: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferState {
    Eligible,
    Claimed,
    Enrolled,
}

impl OfferState {
    pub fn as_str(self) -> &'static str {
        match self {
            OfferState::Eligible => "eligible",
            OfferState::Claimed => "claimed",
            OfferState::Enrolled => "enrolled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetStatus {
    Ready,
    Unverified,
    Queued,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetCredit {
    pub kind: String,
    pub status: ResetStatus,
    pub expires_at: Timestamp,
    pub remaining: u64,
    pub index: usize,
}

impl ResetCredit {
    pub fn number(&self) -> usize {
        self.index + 1
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub tokens: u64,
    pub turns: u64,
    pub cached_in: u64,
    pub input: u64,
    pub output: u64,
    pub observed: (u8, u8),
    pub models: Vec<(String, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fact {
    Region(String),
    AutoRenew(bool),
    MimoClaw(bool),
    ApiKeyAuth,
    DeviceAuth,
    GoogleProject(String),
    KeyType(String),
    PeriodStart(Timestamp),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attention {
    Failing { account: Uuid },
    NearLimit { accounts: Vec<Uuid>, meter: String },
    Duplicate { accounts: Vec<Uuid>, remove: Uuid },
    ExpiringBalance { account: Uuid, key: String },
    Claimable { accounts: Vec<Uuid>, meter: String },
}

impl UsedFraction {
    pub fn new(value: f64) -> UsedFraction {
        if value.is_nan() {
            UsedFraction(0.0)
        } else {
            UsedFraction(value.clamp(0.0, 1.0))
        }
    }

    pub fn get(self) -> f64 {
        self.0
    }

    pub fn percent(self) -> f64 {
        self.0 * 100.0
    }

    pub fn rounded(self) -> u8 {
        (0..=100u8)
            .find(|whole| self.percent() < f64::from(*whole) + 0.5)
            .unwrap_or(100)
    }

    pub fn at_least(self, threshold: UsedFraction) -> bool {
        self.0 + COMPARE_EPSILON >= threshold.0
    }
}

impl PositiveAmount {
    pub fn new(value: f64) -> Option<PositiveAmount> {
        (value.is_finite() && value > 0.0).then_some(PositiveAmount(value))
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

impl Currency {
    pub const USD: Currency = Currency(*b"USD");

    pub fn new(code: &str) -> Option<Currency> {
        let bytes: [u8; 3] = code.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(u8::is_ascii_alphabetic)
            .then(|| Currency(bytes.map(|byte| byte.to_ascii_uppercase())))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or_default()
    }
}

impl Meter {
    pub fn fraction(&self) -> UsedFraction {
        match &self.used {
            Used::Fraction(fraction) => *fraction,
            Used::Amount { used, limit, .. } => UsedFraction::new(used / limit.get()),
        }
    }

    pub(super) fn fraction_from(&self, covering: &Meter, fraction: f64) -> Option<f64> {
        match (&self.used, &covering.used) {
            (
                Used::Amount { unit, limit, .. },
                Used::Amount {
                    unit: covering_unit,
                    limit: covering_limit,
                    ..
                },
            ) if unit == covering_unit => {
                Some((fraction * covering_limit.get() / limit.get()).min(1.0))
            }
            _ => None,
        }
    }

    pub fn used_bp(&self) -> u16 {
        let scaled = (self.fraction().get() * BASIS_POINTS).round();
        (0..=10_000u16)
            .find(|step| f64::from(*step) >= scaled)
            .unwrap_or(10_000)
    }

    pub fn live(&self, now: Timestamp) -> bool {
        self.resets_at.is_none_or(|at| at > now)
    }

    pub fn deadline(&self) -> Option<Timestamp> {
        match (self.resets_at, self.active_expected()) {
            (Some(resets_at), Some(expected)) => Some(resets_at.min(expected.at)),
            (resets_at, expected) => resets_at.or_else(|| expected.map(|expected| expected.at)),
        }
    }

    pub(super) fn active_expected(&self) -> Option<&ExpectedDeadline> {
        self.expected
            .as_ref()
            .filter(|hint| hint.status == HintStatus::Active)
    }
}

impl AccountQuota {
    pub fn short(&self) -> String {
        short_id(self.id)
    }

    pub fn display_name(&self) -> String {
        if self.concealed {
            return self.label.clone();
        }
        format_account_display(self.email.as_deref(), &self.label)
    }

    pub fn has_missing_email(&self) -> bool {
        !self.concealed && self.email.is_none()
    }

    pub fn fetched_at(&self) -> Option<Timestamp> {
        self.freshness.fetched_at().map(Timestamp)
    }

    pub fn age(&self, now: Timestamp) -> Option<i64> {
        self.freshness.age(now.0)
    }

    pub fn recovery_action(&self) -> Option<RecoveryAction> {
        match &self.outcome {
            LastOutcome::Failed { kind, .. } => Some(self.acquisition.recovery_action(*kind)),
            _ => None,
        }
    }

    pub fn meters(&self) -> impl Iterator<Item = &Meter> {
        self.meter_trees.iter().flat_map(MeterTree::meters)
    }

    pub fn is_duplicate(&self) -> bool {
        !self.duplicates.is_empty()
    }

    pub fn is_balance_only(&self) -> bool {
        self.meter_trees.is_empty()
            && matches!(self.outcome, LastOutcome::Ok)
            && !self.is_duplicate()
            && !self.notes.is_empty()
            && self
                .notes
                .iter()
                .all(|note| matches!(note, Note::Balance { .. }))
    }

    pub fn is_subscription_account(&self, provider: UsageProvider) -> bool {
        if provider.is_balance_only_provider() {
            return false;
        }
        !self.meter_trees.is_empty() || !self.is_balance_only()
    }

    pub fn is_healthy_live(&self) -> bool {
        self.acquisition.supports_active_refresh()
            && matches!(self.freshness, FreshnessState::Fresh { .. })
            && matches!(self.outcome, LastOutcome::Ok)
    }
}

impl UsageProvider {
    pub fn is_balance_only_provider(self) -> bool {
        matches!(
            self,
            Self::OpenAiPlatform | Self::GoogleCloudBilling | Self::OpenRouter
        )
    }
}

impl UsageView {
    pub fn attach_local_profiles(&mut self, profiles: &[LocalProfile]) {
        const MONTH_SECS: i64 = 30 * 86_400;
        let now = self.now.0;
        for group in &mut self.groups {
            for account in &mut group.accounts {
                let mut matched: Vec<MatchedLocalProfile> = profiles
                    .iter()
                    .filter(|profile| {
                        profile
                            .linked
                            .as_ref()
                            .is_some_and(|linked| linked.account_id == account.id)
                    })
                    .map(|profile| {
                        let recent = profile.active_in_env
                            || profile.metrics.tokens_30d.is_some_and(|t| t > 0)
                            || profile
                                .metrics
                                .last_active
                                .is_some_and(|ts| now.saturating_sub(ts.0) <= MONTH_SECS);
                        MatchedLocalProfile {
                            tool: profile.tool,
                            display_path: profile.display_path.clone(),
                            alias: profile.aliases.first().cloned(),
                            active_in_env: profile.active_in_env,
                            recent,
                        }
                    })
                    .collect();
                matched.sort_by(|left, right| {
                    (!left.active_in_env, !left.recent, left.display_path.len())
                        .cmp(&(
                            !right.active_in_env,
                            !right.recent,
                            right.display_path.len(),
                        ))
                        .then_with(|| left.display_path.cmp(&right.display_path))
                });
                account.matched_profiles = matched;
            }
        }
    }

    pub fn accounts(&self) -> impl Iterator<Item = (&ProviderGroup, &AccountQuota)> {
        self.groups
            .iter()
            .flat_map(|group| group.accounts.iter().map(move |account| (group, account)))
    }

    pub fn account(&self, id: Uuid) -> Option<(&ProviderGroup, &AccountQuota)> {
        self.accounts().find(|(_, account)| account.id == id)
    }

    pub fn account_count(&self) -> usize {
        self.groups.iter().map(|group| group.accounts.len()).sum()
    }

    fn stale_ages_matching(&self, predicate: impl Fn(&AccountQuota) -> bool) -> Vec<i64> {
        let mut ages: Vec<i64> = self
            .accounts()
            .filter(|(_, account)| {
                predicate(account)
                    && matches!(
                        account.freshness,
                        FreshnessState::Stale { .. } | FreshnessState::PastReset { .. }
                    )
            })
            .filter_map(|(_, account)| account.age(self.now))
            .collect();
        ages.sort_unstable();
        ages
    }

    pub fn stale_ages(&self) -> Vec<i64> {
        self.stale_ages_matching(|_| true)
    }

    pub fn refreshable_stale_ages(&self) -> Vec<i64> {
        self.stale_ages_matching(|account| account.acquisition == AcquisitionMode::PolledApi)
    }

    pub fn refreshable_count(&self) -> usize {
        self.accounts()
            .filter(|(_, account)| account.acquisition == AcquisitionMode::PolledApi)
            .count()
    }

    pub fn browser_capture_ids(&self) -> Vec<Uuid> {
        self.accounts()
            .filter(|(_, account)| account.acquisition == AcquisitionMode::BrowserCapture)
            .map(|(_, account)| account.id)
            .collect()
    }

    pub fn hook_stale_ages(&self) -> Vec<i64> {
        self.stale_ages_matching(|account| account.acquisition == AcquisitionMode::PushStatusLine)
    }
}

pub fn short_id(id: Uuid) -> String {
    id.hyphenated().to_string().chars().take(SHORT_ID).collect()
}
