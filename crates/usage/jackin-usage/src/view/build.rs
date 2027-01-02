// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_core::{Hints, OrganizationScope, Timestamp, plain};
use jackin_usage_provider_core::Decimal;
use serde_json::{Value, json};
use uuid::Uuid;

use super::balances::MAX_BALANCE_RESOURCES;
use super::expected;
use super::model::{
    AccountQuota, Activity, Attention, Currency, Fact, Meter, MeterTree, Note, OfferState,
    PositiveAmount, ProviderGroup, ResetCredit, ResetStatus, Role, TodayTokens, Unit, UsageView,
    Used, UsedFraction,
};
use super::observed;
use crate::accounts::{
    AccountRegistry, ConnectedAccount, ConnectionError, RefreshFailure, SnapshotBundle,
    UsageProvider,
};
use crate::dashboard::{
    CONCEALED_FAILURE, DashboardSettings, concealed_label, visible_resource_reset,
};
use crate::fx;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome, is_rolled_over};

fn float(value: &Value) -> Option<f64> {
    match value {
        Value::String(text) => Decimal::parse_text(text).ok().map(|exact| exact.to_f64()),
        other => other.as_f64(),
    }
}

const TABLE: &[(&str, &str, Role)] = &[
    ("session", "Session", Role::Overall),
    ("weekly", "Weekly", Role::Overall),
    ("monthly", "Monthly", Role::Overall),
    ("monthlyTotal", "Monthly total", Role::Overall),
    ("monthlyCode", "Monthly code", Role::Overall),
    ("tokenPlan", "Token Plan", Role::Overall),
    ("unlimited", "Unlimited refill", Role::Overall),
    ("freeRequests", "Free requests", Role::Overall),
    ("general/interval", "General 5h", Role::Overall),
    ("general/weekly", "General weekly", Role::Overall),
    ("fable", "Fable weekly", Role::Scoped),
    ("sonnet", "Sonnet weekly", Role::Scoped),
    ("opus", "Opus weekly", Role::Scoped),
    ("spark", "Spark", Role::Scoped),
    ("sparkWeekly", "Spark weekly", Role::Scoped),
    ("3p-5h", "Claude Session", Role::Scoped),
    ("3p-weekly", "Claude Weekly", Role::Scoped),
    ("gemini-5h", "Session", Role::Scoped),
    ("gemini-weekly", "Weekly", Role::Scoped),
    ("gemini-argon-wtu-weekly", "Argon Weekly", Role::Scoped),
    ("extraUsage", "Extra usage", Role::Addon),
    ("webSearches", "Web searches", Role::Addon),
    ("booster", "Booster", Role::Addon),
    ("boosterPack", "Booster pack", Role::Addon),
    ("keyLimit", "Key limit", Role::Addon),
    ("budget", "Budget", Role::Addon),
    ("payAsYouGo", "Extra usage cap", Role::Addon),
];

#[derive(Clone, Debug, Default)]
pub struct ViewFilter {
    pub provider: Option<UsageProvider>,
    pub account: Option<Uuid>,
    pub organization: Option<OrganizationScope>,
    pub hints: Hints,
}

impl ViewFilter {
    pub fn admits(&self, account: &ConnectedAccount) -> bool {
        self.admits_organization(account) && self.admits_selection(account)
    }

    pub fn admits_organization(&self, account: &ConnectedAccount) -> bool {
        self.organization
            .as_ref()
            .is_none_or(|scope| scope.admits(account.id, account.email_str()))
    }

    fn admits_selection(&self, account: &ConnectedAccount) -> bool {
        self.provider
            .is_none_or(|provider| provider == account.provider)
            && self.account.is_none_or(|id| id == account.id)
    }

    pub fn narrows(&self) -> bool {
        self.provider.is_some() || self.account.is_some() || self.organization.is_some()
    }
}

struct Source {
    index: usize,
    identity: Option<String>,
    account: ConnectedAccount,
    fetched_at: Option<i64>,
    payload: Option<Value>,
    failure: Option<RefreshFailure>,
}

pub fn build(
    db: &AccountRegistry,
    filter: &ViewFilter,
    now: Timestamp,
    utc_offset_secs: i32,
) -> Result<UsageView, ConnectionError> {
    let bundle = db.snapshot_bundle()?;
    Ok(build_from_bundle(&bundle, filter, now, utc_offset_secs))
}

pub fn build_from_bundle(
    bundle: &SnapshotBundle,
    filter: &ViewFilter,
    now: Timestamp,
    utc_offset_secs: i32,
) -> UsageView {
    let mut view = assemble(
        &bundle.settings,
        &sources(bundle, filter),
        &authorized_sources(bundle, filter),
        filter
            .organization
            .as_ref()
            .map(|scope| scope.name().to_string()),
        now,
        utc_offset_secs,
    );
    if !filter.hints.is_empty() {
        let all = filter.narrows().then(|| {
            assemble(
                &bundle.settings,
                &sources(bundle, &ViewFilter::default()),
                &authorized_sources(bundle, &ViewFilter::default()),
                None,
                now,
                utc_offset_secs,
            )
        });
        let evaluations = expected::evaluate(&filter.hints, all.as_ref().unwrap_or(&view), now);
        expected::apply(&mut view, &evaluations, bundle.settings.conceal_names);
    }
    view
}

fn source_from(
    bundle: &SnapshotBundle,
    index: usize,
    account: &ConnectedAccount,
    fetched_at: Option<i64>,
    payload: Option<&Value>,
    failure: Option<&RefreshFailure>,
) -> Source {
    Source {
        index,
        identity: bundle.identities.get(&account.id).cloned(),
        account: account.clone(),
        fetched_at,
        payload: payload.cloned(),
        failure: failure.cloned(),
    }
}

fn sources(bundle: &SnapshotBundle, filter: &ViewFilter) -> Vec<Source> {
    bundle
        .selected(filter)
        .map(|(index, ((account, fetched_at, payload), failure))| {
            source_from(
                bundle,
                index,
                account,
                *fetched_at,
                payload.as_ref(),
                failure.as_ref(),
            )
        })
        .collect()
}

fn authorized_sources(bundle: &SnapshotBundle, filter: &ViewFilter) -> Vec<Source> {
    bundle
        .authorized(filter)
        .map(|(index, ((account, fetched_at, payload), failure))| {
            source_from(
                bundle,
                index,
                account,
                *fetched_at,
                payload.as_ref(),
                failure.as_ref(),
            )
        })
        .collect()
}

fn threshold(remaining_percent: u8) -> UsedFraction {
    UsedFraction::new(f64::from(100u8.saturating_sub(remaining_percent)) / 100.0)
}

fn assemble(
    settings: &DashboardSettings,
    sources: &[Source],
    link_sources: &[Source],
    organization: Option<String>,
    now: Timestamp,
    utc_offset_secs: i32,
) -> UsageView {
    let mut providers = UsageProvider::ALL.to_vec();
    providers.sort_by_key(|provider| {
        settings
            .provider_order
            .iter()
            .position(|listed| listed == provider)
            .unwrap_or(usize::MAX)
    });
    let mut anthropic_by_org: std::collections::BTreeMap<String, Vec<&Source>> =
        std::collections::BTreeMap::new();
    let mut claude_org_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for source in link_sources {
        match source.account.provider {
            UsageProvider::AnthropicPlatform => {
                if let Some(org) = source
                    .identity
                    .as_deref()
                    .and_then(crate::credits::canonical_uuid)
                {
                    anthropic_by_org.entry(org).or_default().push(source);
                }
            }
            UsageProvider::Claude => {
                if let Some(org) = crate::credits::claude_primary_org(
                    source.identity.as_deref(),
                    source.payload.as_ref(),
                ) {
                    *claude_org_counts.entry(org).or_default() += 1;
                }
            }
            _ => {}
        }
    }
    let linked_credits: std::collections::BTreeMap<Uuid, crate::credits::LinkedPlatformCredit> =
        sources
            .iter()
            .filter(|source| source.account.provider == UsageProvider::Claude)
            .filter_map(|source| {
                let org = crate::credits::claude_primary_org(
                    source.identity.as_deref(),
                    source.payload.as_ref(),
                )?;
                if claude_org_counts.get(&org) != Some(&1) {
                    return None;
                }
                let [platform] = anthropic_by_org.get(&org)?.as_slice() else {
                    return None;
                };
                let credit = crate::credits::active_platform_credit(
                    platform.payload.as_ref()?,
                    platform.fetched_at,
                    now.0,
                )?;
                Some((source.account.id, credit))
            })
            .collect();
    let mut groups = Vec::new();
    for provider in providers {
        let members: Vec<&Source> = sources
            .iter()
            .filter(|source| source.account.provider == provider)
            .collect();
        if members.is_empty() {
            continue;
        }
        groups.push(ProviderGroup {
            provider,
            name: provider.display_name(),
            accounts: members
                .iter()
                .map(|source| quota(source, &members, &linked_credits, settings, now))
                .collect(),
        });
    }
    let critical_at = threshold(settings.critical);
    UsageView {
        organization,
        now,
        utc_offset_secs,
        warn_at: threshold(settings.warning),
        critical_at,
        attention: attention(&groups, critical_at, now),
        groups,
        expected_resets: Vec::new(),
    }
}

fn quota(
    source: &Source,
    members: &[&Source],
    linked_credits: &std::collections::BTreeMap<Uuid, crate::credits::LinkedPlatformCredit>,
    settings: &DashboardSettings,
    now: Timestamp,
) -> AccountQuota {
    let body = source.payload.as_ref();
    let hidden = &source.account.preferences.hidden;
    let (meters, hidden_meters) = body.map_or_default(|body| {
        split_meters(
            body,
            source.account.provider,
            source.fetched_at,
            now,
            hidden,
        )
    });
    let meter_trees = build_meter_trees(source.account.provider, meters, now);
    AccountQuota {
        id: source.account.id,
        email: if settings.conceal_names {
            None
        } else {
            source
                .account
                .email
                .as_ref()
                .map(|email| email.as_str().to_owned())
        },
        email_source: if settings.conceal_names {
            None
        } else {
            source.account.email_source
        },
        concealed: settings.conceal_names,
        label: if settings.conceal_names {
            concealed_label(source.index)
        } else {
            plain(&source.account.label)
        },
        identity: if settings.conceal_names {
            None
        } else {
            source.identity.clone()
        },
        plan: body
            .and_then(|body| body["plan"].as_str())
            .filter(|plan| !plan.trim().is_empty())
            .map(plain)
            .map(|plan| {
                let compacted = compact_plan_label(&source.account.label, &plan);
                let compacted = source
                    .account
                    .email
                    .as_ref()
                    .map_or(compacted.clone(), |email| {
                        compact_plan_label(email.as_str(), &compacted)
                    });
                let compacted = source
                    .identity
                    .as_deref()
                    .map_or(compacted.clone(), |id| compact_plan_label(id, &compacted));
                if settings.conceal_names {
                    compact_plan_segments(&compacted, |segment| {
                        segment.eq_ignore_ascii_case("individual org")
                            || strip_individual_org_owner(segment).is_some()
                    })
                } else {
                    compacted
                }
            })
            .filter(|plan| !plan.is_empty()),
        acquisition: source.account.acquisition,
        freshness: FreshnessState::evaluate(
            source.account.acquisition,
            source.account.provider,
            source.fetched_at,
            source.payload.as_ref(),
            Some(hidden),
            now.0,
        ),
        outcome: LastOutcome::from_stored(
            source.failure.as_ref(),
            source.payload.as_ref(),
            settings.conceal_names.then_some(CONCEALED_FAILURE),
        ),
        duplicates: members
            .iter()
            .filter(|other| {
                other.account.id != source.account.id
                    && source.identity.is_some()
                    && other.identity == source.identity
            })
            .map(|other| other.account.id)
            .collect(),
        meter_trees,
        hidden_meters,
        notes: body.map_or_default(|body| {
            notes(
                body,
                source.account.provider,
                linked_credits.get(&source.account.id),
                source.fetched_at,
                now,
                hidden,
            )
        }),
        facts: body.map_or_default(facts),
        matched_profiles: Vec::new(),
        expected: None,
        observed: body.map_or_default(|body| {
            observed::observed_resets(source.account.provider, body, hidden, now)
        }),
        provider_resets: body.map_or_default(observed::provider_resets),
        saved_reset_granted_at: body.and_then(observed::saved_reset_granted_at),
        absent_windows: body.map_or_default(|body| observed::absent_windows(body, now)),
        last_windows: body.map_or_default(observed::last_windows),
    }
}

fn handle_matches_label(handle: &str, label: &str) -> bool {
    let handle = handle.trim().to_ascii_lowercase();
    let label = label.trim().to_ascii_lowercase();
    if handle.is_empty() || label.is_empty() {
        return false;
    }
    if handle == label {
        return true;
    }
    if label
        .split_whitespace()
        .last()
        .is_some_and(|last| last == handle)
    {
        return true;
    }
    label
        .split_once('@')
        .is_some_and(|(local, _)| local == handle)
}

fn strip_individual_org_owner(segment: &str) -> Option<&str> {
    let trimmed = segment.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in ["'s individual org", "’s individual org"] {
        if let Some(prefix_len) = lower.strip_suffix(suffix).map(str::len)
            && let Some(owner) = trimmed.get(..prefix_len)
        {
            let owner = owner.trim();
            if !owner.is_empty() {
                return Some(owner);
            }
        }
    }
    None
}

fn is_individual_org_segment(label: &str, segment: &str) -> bool {
    let trimmed = segment.trim();
    trimmed.eq_ignore_ascii_case("individual org")
        || strip_individual_org_owner(trimmed)
            .is_some_and(|handle| handle_matches_label(handle, label))
}

fn strip_usage_suffix(segment: &str) -> &str {
    let trimmed = segment.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in [" plan usage", " usage"] {
        if let Some(prefix_len) = lower.strip_suffix(suffix).map(str::len)
            && let Some(prefix) = trimmed.get(..prefix_len)
        {
            let prefix = prefix.trim();
            if !prefix.is_empty() {
                return prefix;
            }
        }
    }
    trimmed
}

fn compact_plan_segments(plan: &str, mut drop_segment: impl FnMut(&str) -> bool) -> String {
    let kept: Vec<&str> = plan
        .split(" · ")
        .map(str::trim)
        .filter(|segment| !segment.is_empty() && !drop_segment(segment))
        .map(strip_usage_suffix)
        .filter(|segment| !segment.is_empty())
        .collect();
    kept.join(" · ")
}

pub fn compact_plan_label(label: &str, plan: &str) -> String {
    compact_plan_segments(plan, |segment| is_individual_org_segment(label, segment))
}

pub fn compact_balance_label(label: &str) -> String {
    let kept: Vec<&str> = label
        .split(" · ")
        .map(str::trim)
        .filter_map(|segment| {
            if segment.is_empty() || segment.eq_ignore_ascii_case("individual org") {
                return None;
            }
            Some(strip_individual_org_owner(segment).unwrap_or(segment))
        })
        .collect();
    if kept.is_empty() {
        label.trim().to_owned()
    } else {
        kept.join(" · ")
    }
}

fn sort_meters(meters: &mut [Meter]) {
    meters.sort_by(|left, right| {
        (left.role, left.window_secs.unwrap_or(u32::MAX), &left.name).cmp(&(
            right.role,
            right.window_secs.unwrap_or(u32::MAX),
            &right.name,
        ))
    });
}

fn build_single_tree(mut meters: Vec<Meter>, now: Timestamp) -> Option<MeterTree> {
    if meters.is_empty() {
        return None;
    }
    sort_meters(&mut meters);
    let root_idx = pick_main(&meters, now).unwrap_or(0);
    let root = meters.remove(root_idx);
    Some(MeterTree {
        root,
        children: meters,
    })
}

fn build_pool_tree(mut meters: Vec<Meter>, order: &[&str]) -> Option<MeterTree> {
    if meters.is_empty() {
        return None;
    }
    meters.sort_by(|left, right| {
        let left_rank = order
            .iter()
            .position(|key| *key == left.key)
            .unwrap_or(usize::MAX);
        let right_rank = order
            .iter()
            .position(|key| *key == right.key)
            .unwrap_or(usize::MAX);
        (
            left_rank,
            left.role,
            left.window_secs.unwrap_or(u32::MAX),
            &left.name,
        )
            .cmp(&(
                right_rank,
                right.role,
                right.window_secs.unwrap_or(u32::MAX),
                &right.name,
            ))
    });
    let root = meters.remove(0);
    Some(MeterTree {
        root,
        children: meters,
    })
}

fn build_meter_trees(
    provider: UsageProvider,
    meters: Vec<Meter>,
    now: Timestamp,
) -> Vec<MeterTree> {
    if provider != UsageProvider::Antigravity {
        return build_single_tree(meters, now).into_iter().collect();
    }
    let mut google = Vec::new();
    let mut claude = Vec::new();
    let mut other = Vec::new();
    for meter in meters {
        if meter.key.starts_with("gemini-") {
            google.push(meter);
        } else if meter.key.starts_with("3p-") {
            claude.push(meter);
        } else {
            other.push(meter);
        }
    }
    let mut trees = Vec::new();
    if let Some(tree) = build_pool_tree(
        google,
        &["gemini-weekly", "gemini-5h", "gemini-argon-wtu-weekly"],
    ) {
        trees.push(tree);
    }
    if let Some(tree) = build_pool_tree(claude, &["3p-weekly", "3p-5h"]) {
        trees.push(tree);
    }
    if let Some(tree) = build_single_tree(other, now) {
        trees.push(tree);
    }
    trees
}

fn pick_main(meters: &[Meter], now: Timestamp) -> Option<usize> {
    for role in [Role::Overall, Role::Scoped] {
        let live = best(
            meters,
            |meter| meter.role == role && meter.live(now),
            |meter| (meter.fraction().rounded(), meter.window_secs.unwrap_or(0)),
        );
        if live.is_some() {
            return live;
        }
    }
    best(
        meters,
        |meter| meter.role != Role::Addon,
        |meter| (0, meter.window_secs.unwrap_or(0)),
    )
}

fn best<K: Ord>(
    meters: &[Meter],
    keep: impl Fn(&Meter) -> bool,
    key: impl Fn(&Meter) -> K,
) -> Option<usize> {
    let mut found: Option<(usize, K)> = None;
    for (position, meter) in meters.iter().enumerate().filter(|(_, meter)| keep(meter)) {
        let candidate = key(meter);
        if found.as_ref().is_none_or(|(_, leader)| candidate > *leader) {
            found = Some((position, candidate));
        }
    }
    found.map(|(position, _)| position)
}

pub(super) fn split_meters(
    body: &Value,
    provider: UsageProvider,
    fetched_at: Option<i64>,
    now: Timestamp,
    hidden: &BTreeSet<String>,
) -> (Vec<Meter>, Vec<Meter>) {
    let mut shown = Vec::new();
    let mut masked = Vec::new();
    for (key, resource) in body["resources"].as_object().into_iter().flatten() {
        let Some(entry) = meter(key, resource, provider, fetched_at, now) else {
            continue;
        };
        if hidden.contains(key.as_str()) {
            masked.push(entry);
        } else {
            shown.push(entry);
        }
    }
    (shown, masked)
}

fn visible_resources<'a>(
    body: &'a Value,
    hidden: &'a BTreeSet<String>,
) -> impl Iterator<Item = (&'a String, &'a Value)> {
    body["resources"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !hidden.contains(key.as_str()))
}

fn meter(
    key: &str,
    resource: &Value,
    provider: UsageProvider,
    fetched_at: Option<i64>,
    now: Timestamp,
) -> Option<Meter> {
    if !matches!(resource["kind"].as_str()?, "consumption" | "quota") {
        return None;
    }
    let used = used_of(resource)?;
    let resets_at = resource["resets_at"]
        .as_i64()
        .or_else(|| resource["resetsAt"].as_i64())
        .map(Timestamp);
    let (name, role) = identify(key, resource, provider);
    Some(Meter {
        key: plain(key),
        name,
        role,
        window_secs: window(resource, resets_at),
        resets_at: resets_at
            .filter(|_| visible_resource_reset(provider, key, resource, now.0).is_some()),
        used,
        rolled_over: is_rolled_over(fetched_at, resets_at.map(|t| t.0), now.0),
        expected: None,
    })
}

fn collision_base(key: &str) -> &str {
    key.rsplit_once('-')
        .filter(|(_, suffix)| {
            !suffix.starts_with(['+', '0']) && suffix.parse::<u32>().is_ok_and(|suffix| suffix >= 2)
        })
        .map_or(key, |(base, _)| base)
}

fn identify(key: &str, resource: &Value, provider: UsageProvider) -> (String, Role) {
    let base = collision_base(key);
    let name = || {
        resource["label"]
            .as_str()
            .filter(|label| !label.trim().is_empty())
            .map_or_else(|| plain(key), plain)
    };
    if provider == UsageProvider::Boundless {
        return (name(), Role::Overall);
    }
    if let Some((_, known_name, role)) = TABLE.iter().find(|(known, _, _)| *known == base) {
        return ((*known_name).to_owned(), *role);
    }
    let role = if base == "window" || base.starts_with("general/") {
        Role::Overall
    } else if base.starts_with("spark")
        || base.starts_with("3p-")
        || base.starts_with("gemini-")
        || base.ends_with("/interval")
        || base.ends_with("/weekly")
    {
        Role::Scoped
    } else {
        Role::Addon
    };
    (name(), role)
}

fn window(resource: &Value, resets_at: Option<Timestamp>) -> Option<u32> {
    let seconds = resource["window_seconds"]
        .as_i64()
        .or_else(|| resource["windowSeconds"].as_i64())
        .or_else(|| resets_at?.0.checked_sub(resource["starts_at"].as_i64()?))?;
    u32::try_from(seconds).ok().filter(|seconds| *seconds > 0)
}

fn scale_of(resource: &Value) -> f64 {
    if resource["unit"] == "millionths_of_cent" {
        return 1e6;
    }
    let exponent = resource["exponent"]
        .as_u64()
        .filter(|n| *n <= 9)
        .unwrap_or(0);
    10f64.powi(i32::try_from(exponent).unwrap_or(0))
}

fn unit_of(resource: &Value) -> Option<Unit> {
    if let Some(currency) = resource["currency"].as_str().and_then(Currency::new) {
        return Some(Unit::Money(currency));
    }
    match resource["unit"].as_str()? {
        "credits" => Some(Unit::Credits),
        "tokens" => Some(Unit::Tokens),
        "requests" | "REQUESTS" => Some(Unit::Requests),
        "searches" => Some(Unit::Searches),
        "millionths_of_cent" => Some(Unit::Cents),
        "monetary units" => Some(Unit::Monetary),
        "day" => None,
        other => Currency::new(other).map(Unit::Money),
    }
}

fn used_of(resource: &Value) -> Option<Used> {
    if unavailable(resource) {
        return None;
    }
    if let Some(left) = float(&resource["remaining_fraction"]) {
        return Some(Used::Fraction(UsedFraction::new(1.0 - left)));
    }
    if let Some(left) = float(&resource["remaining_percent"]) {
        return Some(Used::Fraction(UsedFraction::new(1.0 - left / 100.0)));
    }
    let scale = scale_of(resource);
    let limit = float(&resource["limit"])
        .map(|limit| limit / scale)
        .and_then(PositiveAmount::new);
    let used = float(&resource["used"])
        .map(|used| used / scale)
        .or_else(|| Some(limit?.get() - float(&resource["remaining"])? / scale));
    match (used, limit) {
        (Some(used), Some(limit)) => Some(match unit_of(resource) {
            Some(unit) if resource["unit"] != "percent" => Used::Amount {
                used: used.max(0.0),
                limit,
                unit,
            },
            _ => Used::Fraction(UsedFraction::new(used / limit.get())),
        }),
        _ => float(&resource["utilization"]).map(|used| Used::Fraction(UsedFraction::new(used))),
    }
}

fn unavailable(resource: &Value) -> bool {
    matches!(
        resource["status"].as_str(),
        Some("unlimited" | "not_in_plan")
    )
}

fn notes(
    body: &Value,
    provider: UsageProvider,
    linked_platform: Option<&crate::credits::LinkedPlatformCredit>,
    fetched_at: Option<i64>,
    now: Timestamp,
    hidden: &BTreeSet<String>,
) -> Vec<Note> {
    let credit = (provider == UsageProvider::Claude)
        .then(|| crate::quota::claude::subscription_credit(body))
        .flatten()
        .filter(|credit| credit.source.is_none_or(|key| !hidden.contains(key)));
    let projected = crate::credits::wallets_at(body, provider, now.0);
    let mut notes = balances(&projected, hidden);
    if let Some(credit) = credit.filter(|_| !hidden.contains("subscriptionApiCredits")) {
        let use_platform = credit.source.is_none().then_some(linked_platform).flatten();
        let (linked, incomplete, remaining_usd, expires_at, credit_source, read_at) =
            if let Some(platform) = use_platform {
                (
                    true,
                    false,
                    Some(platform.remaining_usd),
                    platform.expires_at.map(Timestamp),
                    platform.credit_source.clone(),
                    platform.fetched_at.map(Timestamp),
                )
            } else {
                (
                    credit.linked.is_some(),
                    credit.guidance.is_some(),
                    credit.remaining_usd,
                    credit.expires_at.map(Timestamp),
                    None,
                    None,
                )
            };
        notes.push(Note::SubscriptionCredit {
            monthly_usd: credit.monthly_usd,
            linked,
            incomplete,
            remaining_usd,
            expires_at,
            credit_source,
            read_at,
        });
    }
    notes.extend(offers(body, hidden));
    notes.extend(
        visible_resources(body, hidden).filter_map(|(key, resource)| {
            remaining_quota(key, resource, provider, fetched_at, now)
        }),
    );
    notes.extend(cap(body, hidden));
    notes.extend(daily(body, hidden));
    if !hidden.contains("rateLimitResets") {
        notes.extend(resets(body, provider, now));
    }
    notes.extend(tokens(body, hidden, now));
    notes.extend(spend(body, hidden));
    notes
}

fn remaining_quota(
    key: &str,
    resource: &Value,
    provider: UsageProvider,
    fetched_at: Option<i64>,
    now: Timestamp,
) -> Option<Note> {
    if resource["kind"] != "quota"
        || resource["unit"] != "count"
        || unavailable(resource)
        || used_of(resource).is_some()
    {
        return None;
    }
    let amount = float(&resource["remaining"])? / scale_of(resource);
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    let resets_at = visible_resource_reset(provider, key, resource, now.0).map(Timestamp);
    Some(Note::RemainingQuota {
        key: plain(key),
        label: identify(key, resource, provider).0,
        amount,
        resets_at,
        rolled_over: is_rolled_over(fetched_at, resets_at.map(|t| t.0), now.0),
    })
}

fn cap(body: &Value, hidden: &BTreeSet<String>) -> Option<Note> {
    if hidden.contains("payAsYouGo") {
        return None;
    }
    let limit = float(&body["extraUsageCap"]["limit"])?;
    let unit = unit_of(&body["extraUsageCap"]).unwrap_or(Unit::Money(Currency::USD));
    Some(Note::Balance {
        observed: None,
        key: "payAsYouGo".to_owned(),
        label: "Extra cap".to_owned(),
        credit_wallet: None,
        amount_at_risk_verified: true,
        parts: Vec::new(),
        amount: limit,
        unit,
        approx: None,
        expires_at: None,
        next_expires_at: None,
    })
}

fn daily(body: &Value, hidden: &BTreeSet<String>) -> Vec<Note> {
    body["resources"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, resource)| !hidden.contains(key.as_str()) && resource["kind"] == "history")
        .map(|(key, resource)| Note::Daily {
            key: plain(key),
            label: match key.as_str() {
                "daily/consumption" => "Daily usage".to_owned(),
                other => resource["label"]
                    .as_str()
                    .map_or_else(|| plain(other), plain),
            },
            records: resource["amount"].as_u64(),
            lines: resource["details"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(plain)
                .collect(),
        })
        .collect()
}

fn offers(body: &Value, hidden: &BTreeSet<String>) -> Vec<Note> {
    visible_resources(body, hidden)
        .filter_map(|(key, resource)| offer(key, resource))
        .collect()
}

fn offer(key: &str, resource: &Value) -> Option<Note> {
    if resource["kind"].as_str() != Some("offer") {
        return None;
    }
    let state = match resource["state"].as_str() {
        Some("eligible") => OfferState::Eligible,
        Some("claimed") => OfferState::Claimed,
        Some("enrolled") => OfferState::Enrolled,
        _ => return None,
    };
    let amount = match float(&resource["value"]) {
        Some(value) => {
            let scaled = value / scale_of(resource);
            if !scaled.is_finite() {
                return None;
            }
            Some(scaled)
        }
        None => None,
    };
    Some(Note::Offer {
        key: plain(key),
        label: resource["label"]
            .as_str()
            .filter(|label| !label.trim().is_empty())
            .map_or_else(|| plain(key), plain),
        state,
        amount,
        unit: unit_of(resource),
        expires_at: resource["expires_at"]
            .as_i64()
            .or_else(|| resource["expiresAt"].as_i64())
            .map(Timestamp),
        detail: resource["detail"]
            .as_str()
            .filter(|detail| !detail.trim().is_empty())
            .map(plain),
    })
}

fn balances(body: &Value, hidden: &BTreeSet<String>) -> Vec<Note> {
    let mut found: Vec<(&String, Note)> = visible_resources(body, hidden)
        .filter_map(|(key, resource)| Some((key, balance(key, resource)?)))
        .collect();
    found.sort_by_key(|(key, _)| (key.as_str() != "credits", wallet_rank(key)));
    found.truncate(MAX_BALANCE_RESOURCES);
    found.into_iter().map(|(_, note)| note).collect()
}

fn wallet_rank(key: &str) -> u8 {
    match key.rsplit_once('/').map(|(_, field)| field) {
        Some("totalAvailable") => 0,
        Some("cash") => 1,
        Some("gift") => 2,
        Some("frozen") => 3,
        Some("creditLimit") => 4,
        Some("creditAvailable") => 5,
        _ => 0,
    }
}

fn balance_label(key: &str, resource: &Value, unit: Unit) -> String {
    if unit == Unit::Credits {
        return "Credits".to_owned();
    }
    if let Some(label) = resource["label"]
        .as_str()
        .filter(|label| !label.trim().is_empty())
    {
        return compact_balance_label(&plain(label));
    }
    let named = match key.rsplit_once('/').map_or(key, |(_, field)| field) {
        "booster" => "Booster",
        "monthlyChargeLimit" => "Charge limit",
        "monthlyChargeUsed" => "Charged",
        "totalAvailable" => "Available",
        "cash" => "Cash",
        "gift" => "Gift",
        "frozen" => "Frozen",
        "creditLimit" => "Credit limit",
        "creditAvailable" => "Credit left",
        _ => "Balance",
    };
    named.to_owned()
}

pub(crate) fn balance(key: &str, resource: &Value) -> Option<Note> {
    if !matches!(resource["kind"].as_str(), Some("balance" | "amount"))
        || key == "rateLimitResets"
        || resource["unit"] == "resets"
    {
        return None;
    }
    let scale = scale_of(resource);
    let amount = float(&resource["available"])
        .or_else(|| float(&resource["amount"]))
        .or_else(|| float(&resource["remaining"]))?
        / scale;
    let unit = unit_of(resource)?;
    let optional = ["gift", "frozen", "creditLimit", "creditAvailable"]
        .iter()
        .any(|field| key.ends_with(&format!("/{field}")));
    if optional && amount == 0.0 {
        return None;
    }
    let approx = match unit {
        Unit::Credits => float(&resource["usd"]).map(|usd| (usd, Currency::USD)),
        Unit::Money(currency) if currency != Currency::USD => float(&resource["usd"])
            .or_else(|| fx::to_usd(amount, currency))
            .map(|usd| (usd, Currency::USD)),
        _ => None,
    };
    Some(Note::Balance {
        observed: resource["captured_at"]
            .as_i64()
            .map(|at| (Timestamp(at), AcquisitionMode::BrowserCapture))
            .or_else(|| {
                resource["fetched_at"]
                    .as_i64()
                    .map(|at| (Timestamp(at), AcquisitionMode::PolledApi))
            }),
        key: plain(key),
        label: balance_label(key, resource, unit),
        credit_wallet: resource["credit_wallet"].as_str().map(str::to_owned),
        amount_at_risk_verified: resource["amount_at_risk_verified"] != false,
        parts: resource["credit_parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| {
                Some((
                    Timestamp(part["expires_at"].as_i64()?),
                    float(&part["available"])? / scale,
                ))
            })
            .collect(),
        amount,
        unit,
        approx,
        expires_at: resource["expires_at"]
            .as_i64()
            .or_else(|| resource["expiresAt"].as_i64())
            .map(Timestamp),
        next_expires_at: resource["next_expires_at"].as_i64().map(Timestamp),
    })
}

fn resets(body: &Value, provider: UsageProvider, now: Timestamp) -> Option<Note> {
    let queues = provider == UsageProvider::Zai;
    let mut credits: Vec<ResetCredit> = body["resets"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, grant)| {
            let at = grant["expiresAt"].as_i64()?;
            let live = at > now.0;
            let remaining = grant["remaining"].as_u64().unwrap_or(1);
            let usable = grant["usable"] == true && live && remaining > 0;
            Some(ResetCredit {
                kind: plain(grant["kind"].as_str().unwrap_or("reset")),
                status: match (usable, live && queues) {
                    (true, _) => ResetStatus::Ready,
                    (false, true) if remaining > 0 => ResetStatus::Queued,
                    (false, _) => ResetStatus::Unavailable,
                },
                expires_at: Timestamp(at),
                remaining,
                index,
            })
        })
        .collect();
    if credits.is_empty() {
        credits = body["resources"]["rateLimitResets"]["expires_at"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .enumerate()
            .map(|(index, at)| ResetCredit {
                kind: "reset".to_owned(),
                status: if at > now.0 {
                    ResetStatus::Ready
                } else {
                    ResetStatus::Unavailable
                },
                expires_at: Timestamp(at),
                remaining: 1,
                index,
            })
            .collect();
    }
    (!credits.is_empty()).then_some(Note::Resets(credits))
}

fn count(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        let number = value.as_f64().filter(|n| n.is_finite() && *n >= 0.0)?;
        u64::try_from(number.round() as i64).ok()
    })
}

fn days(value: &Value) -> u8 {
    count(value)
        .and_then(|days| u8::try_from(days).ok())
        .unwrap_or(0)
}

fn activity(range: &Value) -> Option<Activity> {
    let totals = &range["totals"];
    let tokens = count(&totals["tokens"])?;
    let mut models: Vec<(String, u64)> = range
        .get("by_model")
        .or_else(|| range.get("byModel"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, usage)| Some((plain(name), count(&usage["turns"])?)))
        .collect();
    models.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    Some(Activity {
        tokens,
        turns: count(&totals["turns"]).unwrap_or(0),
        cached_in: count(&totals["cacheReadTokens"]).unwrap_or(0),
        input: count(&totals["inputTokens"]).unwrap_or(0),
        output: count(&totals["outputTokens"]).unwrap_or(0),
        observed: (days(&range["observedDays"]), days(&range["expectedDays"])),
        models,
    })
}

fn tokens(body: &Value, hidden: &BTreeSet<String>, now: Timestamp) -> Option<Note> {
    let ranges = &body["history"]["ranges"];
    let shown = |key: &str| !hidden.contains(key);
    let (today, yesterday, last30) = if ranges.is_object() {
        (
            today_tokens(count(&ranges["today"]["totals"]["tokens"]), shown("today")),
            activity(&ranges["yesterday"]).filter(|_| shown("yesterday")),
            activity(&ranges["last30"]).filter(|_| shown("last30")),
        )
    } else {
        let log = &body["activity"];
        if !crate::current_activity(log, now.0) {
            return None;
        }
        let prior = json!({
            "totals": log["prior30Days"],
            "observedDays": log["observed_days"],
            "expectedDays": log["expected_days"],
        });
        (
            today_tokens(None, shown("today")),
            activity(&log["yesterday"]).filter(|_| shown("yesterday")),
            activity(&prior).filter(|_| shown("prior30")),
        )
    };
    (matches!(today, TodayTokens::Count(_)) || yesterday.is_some() || last30.is_some()).then_some(
        Note::Tokens {
            today,
            yesterday,
            last30,
        },
    )
}

fn today_tokens(count: Option<u64>, shown: bool) -> TodayTokens {
    match (shown, count) {
        (false, _) => TodayTokens::Hidden,
        (true, Some(tokens)) => TodayTokens::Count(tokens),
        (true, None) => TodayTokens::Unavailable,
    }
}

fn spend(body: &Value, hidden: &BTreeSet<String>) -> Option<Note> {
    let period = |key: &str, field: &str| float(&body["period_spend"][key][field]);
    let shown = |key: &str| !hidden.contains(key);
    let (today, week, month) = (
        period("today", "spend").filter(|_| shown("today")),
        period("thisWeek", "spend").filter(|_| shown("week")),
        period("thisMonth", "spend").filter(|_| shown("month")),
    );
    if today.is_none() && week.is_none() && month.is_none() {
        return None;
    }
    Some(Note::Spend {
        today,
        week,
        month,
        byok: period("thisMonth", "byokSpend").filter(|_| shown("month")),
        currency: Currency::USD,
    })
}

fn facts(body: &Value) -> Vec<Fact> {
    let text = |key: &str| body[key].as_str().map(plain);
    let mut facts = Vec::new();
    facts.extend(text("region").map(Fact::Region));
    facts.extend(body["auto_renew"].as_bool().map(Fact::AutoRenew));
    facts.extend(body["claw_enabled"].as_bool().map(Fact::MimoClaw));
    match body["authMethod"].as_str() {
        Some("key") => facts.push(Fact::ApiKeyAuth),
        Some("device") => facts.push(Fact::DeviceAuth),
        _ => {}
    }
    facts.extend(text("project").map(Fact::GoogleProject));
    facts.extend(text("key_type").map(Fact::KeyType));
    facts.extend(
        body["period_start"]
            .as_i64()
            .map(|at| Fact::PeriodStart(Timestamp(at))),
    );
    facts.extend(text("plan_status").map(Fact::PlanStatus));
    facts.extend(body["overage"].as_bool().map(Fact::Overage));
    facts.extend(
        crate::view::text::credits_amount(&body["team_credits"], body["currency"].as_str())
            .map(Fact::TeamCredits),
    );
    facts
}

fn attention(
    groups: &[ProviderGroup],
    critical_at: UsedFraction,
    now: Timestamp,
) -> Vec<Attention> {
    let mut entries: Vec<Attention> = groups
        .iter()
        .flat_map(|group| &group.accounts)
        .filter(|account| matches!(account.outcome, LastOutcome::Failed { .. }))
        .map(|account| Attention::Failing {
            account: account.id,
        })
        .collect();
    entries.extend(near_limit(groups, critical_at, now));
    entries.extend(duplicates(groups));
    entries.extend(expiring_balances(groups, now));
    entries.extend(claimable(groups, now));
    entries
}

type ClaimableKey = (UsageProvider, Uuid, String);

fn claimable(groups: &[ProviderGroup], now: Timestamp) -> Vec<Attention> {
    let mut findings: Vec<(ClaimableKey, Vec<Uuid>)> = Vec::new();
    for group in groups {
        for account in &group.accounts {
            for note in &account.notes {
                let Note::Offer {
                    key,
                    state: OfferState::Eligible,
                    expires_at,
                    ..
                } = note
                else {
                    continue;
                };
                if expires_at.is_some_and(|at| at <= now) {
                    continue;
                }
                let group_key = (group.provider, account.id, key.clone());
                add_claimable(&mut findings, group_key, account.id);
            }
        }
    }
    findings
        .into_iter()
        .map(|((_, _, meter), accounts)| Attention::Claimable { accounts, meter })
        .collect()
}

fn add_claimable(findings: &mut Vec<(ClaimableKey, Vec<Uuid>)>, key: ClaimableKey, account: Uuid) {
    match findings.iter_mut().find(|(known, _)| *known == key) {
        Some((_, accounts)) if !accounts.contains(&account) => accounts.push(account),
        Some(_) => {}
        None => findings.push((key, vec![account])),
    }
}

pub(crate) const EXPIRY_ATTENTION_SECS: i64 = 14 * 24 * 3600;

fn expiring_balances(groups: &[ProviderGroup], now: Timestamp) -> Vec<Attention> {
    let mut entries: Vec<(Timestamp, Attention)> = Vec::new();
    for group in groups {
        for account in &group.accounts {
            for note in &account.notes {
                if let Note::Balance {
                    key,
                    amount,
                    expires_at: Some(at),
                    amount_at_risk_verified,
                    ..
                } = note
                    && *amount > 0.0
                    && (at.0 > now.0 || !amount_at_risk_verified)
                    && at.0.saturating_sub(now.0) <= EXPIRY_ATTENTION_SECS
                {
                    entries.push((
                        *at,
                        Attention::ExpiringBalance {
                            account: account.id,
                            key: key.clone(),
                        },
                    ));
                }
            }
        }
    }
    entries.sort_by_key(|(at, _)| *at);
    entries.into_iter().map(|(_, entry)| entry).collect()
}

fn near_limit(
    groups: &[ProviderGroup],
    critical_at: UsedFraction,
    now: Timestamp,
) -> Vec<Attention> {
    type Key = (UsageProvider, Uuid, String, u8, Option<i64>);
    let mut findings: Vec<(Key, Vec<Uuid>)> = Vec::new();
    for group in groups {
        for account in &group.accounts {
            let cluster_id = account
                .duplicates
                .iter()
                .copied()
                .chain(std::iter::once(account.id))
                .min()
                .unwrap_or(account.id);
            for meter in account.meters() {
                if meter.rolled_over || !meter.live(now) || !meter.fraction().at_least(critical_at)
                {
                    continue;
                }
                let key = (
                    group.provider,
                    cluster_id,
                    meter.name.clone(),
                    meter.fraction().rounded(),
                    meter.resets_at.map(|at| at.0),
                );
                match findings.iter_mut().find(|(known, _)| *known == key) {
                    Some((_, accounts)) => accounts.push(account.id),
                    None => findings.push((key, vec![account.id])),
                }
            }
        }
    }
    findings
        .into_iter()
        .map(|((_, _, meter, _, _), accounts)| Attention::NearLimit { accounts, meter })
        .collect()
}

fn duplicates(groups: &[ProviderGroup]) -> Vec<Attention> {
    let mut entries = Vec::new();
    for group in groups {
        let mut seen: BTreeSet<Uuid> = BTreeSet::new();
        for account in group
            .accounts
            .iter()
            .filter(|account| account.is_duplicate())
        {
            if seen.contains(&account.id) {
                continue;
            }
            let members: Vec<&AccountQuota> = group
                .accounts
                .iter()
                .filter(|other| other.id == account.id || account.duplicates.contains(&other.id))
                .collect();
            seen.extend(members.iter().map(|member| member.id));
            let remove = members
                .iter()
                .find(|member| matches!(member.outcome, LastOutcome::Failed { .. }))
                .or_else(|| members.last())
                .map_or(account.id, |member| member.id);
            entries.push(Attention::Duplicate {
                accounts: members.iter().map(|member| member.id).collect(),
                remove,
            });
        }
    }
    entries
}
