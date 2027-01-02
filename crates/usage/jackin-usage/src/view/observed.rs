// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use jackin_core::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::build::split_meters;
use super::model::{AccountQuota, Meter, ProviderGroup, Role, UsageView, Used};
use super::priority::is_long_window;
use super::render::{Line, Span, Tone};
use super::text::{self, Part};
use crate::accounts::UsageProvider;

pub(crate) const FAILED_SINCE: &str = "failed_since_read";
const RECORDS: &str = "observed_resets";
const CONFIRMED: &str = "confirmed";
const CARRIED: &str = "carried_windows";
pub(crate) const DOUBT: &str = "reset_doubt";
const ABSENT: &str = "absent_windows";
const CHANGED: &str = "entitlement_changed_at";
const ENTITLEMENT: &str = "last_known_entitlement";
const PROVIDER_RESETS: &str = "provider_resets";
const GRANTED: &str = "saved_reset_granted_at";
pub(crate) const MAX_SAVED_RESETS: usize = 256;
const MAX_WINDOWS: usize = 64;
const MAX_NAME_BYTES: usize = 256;
const MAX_SNAPSHOT_BYTES: usize = 4 << 20;
const MAX_EVIDENCE_BYTES: usize = 256 << 10;
const MAX_FIELD_BYTES: usize = 128 << 10;
const MAX_RECORDS: usize = 256;
const MAX_LANDINGS: usize = 256;
const ABSENT_SECS: i64 = 31 * DAY_SECS;
const CLEAR_FALL_BP: u16 = 500;
const CLOCK_SKEW_SECS: i64 = 300;
const MOVED_SECS: i64 = 3_600;
const RETURN_SECS: i64 = 3_600;
const LAG_SECS: i64 = 3_600;
const RETURN_BP: u16 = 2_000;
const END_JITTER_SECS: i64 = 60;
const DAY_SECS: i64 = 86_400;
const KEPT_SECS: i64 = 30 * 86_400;
const BP_PER_PERCENT: u16 = 100;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Fact {
    Plan,
    SavedResets,
}

impl Fact {
    fn key(self) -> &'static str {
        match self {
            Fact::Plan => "plan",
            Fact::SavedResets => "saved_resets",
        }
    }
}

pub(crate) fn confirm(snapshot: &mut Value, fact: Fact) {
    snapshot[CONFIRMED][fact.key()] = json!(true);
}

fn size_of(value: &Value) -> usize {
    value.to_string().len()
}

pub(crate) fn is_oversized(provider: UsageProvider, snapshot: &Value, at: i64) -> bool {
    let mut windows: BTreeSet<String> = last_windows(snapshot).into_keys().collect();
    windows.extend(long_windows(provider, snapshot, at).into_keys());
    size_of(snapshot) > MAX_SNAPSHOT_BYTES
        || snapshot["plan"]
            .as_str()
            .is_some_and(|plan| plan.len() > MAX_NAME_BYTES)
        || windows.len() > MAX_WINDOWS
        || windows.iter().any(|key| key.len() > MAX_NAME_BYTES)
        || snapshot["resets"].as_array().is_some_and(|grants| {
            grants.len() > MAX_SAVED_RESETS
                || grants.iter().any(|grant| {
                    grant["id"]
                        .as_str()
                        .is_some_and(|id| id.len() > MAX_NAME_BYTES)
                })
        })
}

pub(crate) fn carry_window(snapshot: &mut Value, prior: &Value, window: &str) {
    snapshot[CARRIED][window] = prior[CARRIED][window].clone();
}

fn is_confirmed(snapshot: &Value, fact: Fact) -> bool {
    snapshot[CONFIRMED][fact.key()] == true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetCause {
    Provider,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPoint {
    pub at: i64,
    pub used_bp: u16,
    pub ends_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbsentWindow {
    pub ends_at: i64,
    pub decides: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SavedResets {
    total: Option<u64>,
    by_expiry: BTreeMap<i64, u64>,
    by_id: BTreeMap<String, u64>,
}

impl SavedResets {
    fn is_complete(&self) -> bool {
        let listed = self
            .by_expiry
            .values()
            .copied()
            .fold(0, u64::saturating_add);
        self.total == Some(listed)
    }

    fn names_all(&self) -> bool {
        let named = self.by_id.values().copied().fold(0, u64::saturating_add);
        self.total == Some(named)
    }

    fn merged_names(&self, before: &Self) -> Option<BTreeMap<String, u64>> {
        let mut names = self.by_id.clone();
        for (id, count) in &before.by_id {
            let known = names.entry(id.clone()).or_default();
            *known = (*known).max(*count);
        }
        let count = names.values().copied().fold(0, u64::saturating_add);
        self.total
            .filter(|total| count <= *total && names.len() <= MAX_SAVED_RESETS)
            .map(|_| names)
    }

    fn with_names_from(mut self, before: Option<&Self>) -> Self {
        if let Some(before) = before
            && !self.names_all()
            && self.total == before.total
            && self.by_expiry == before.by_expiry
            && let Some(names) = self.merged_names(before)
        {
            self.by_id = names;
        }
        self
    }

    fn has_grant_since(&self, before: &Self) -> bool {
        if self.names_all() && before.names_all() {
            self.by_id
                .iter()
                .any(|(id, count)| before.by_id.get(id).is_none_or(|known| known < count))
        } else {
            self.total > before.total
        }
    }

    fn contradicts_names(&self, before: &Self) -> bool {
        !self.names_all()
            && self.total == before.total
            && self.by_expiry == before.by_expiry
            && self.merged_names(before).is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Provider,
    Unknown,
    Open {
        doubtful: bool,
        plan: Option<String>,
        saved: Option<SavedResets>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    window: String,
    before: WindowPoint,
    after: WindowPoint,
    unused: BTreeSet<String>,
    plan: Option<String>,
    returned: bool,
    verdict: Verdict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedReset {
    pub window: String,
    pub name: String,
    pub before: WindowPoint,
    pub after: WindowPoint,
    pub cause: ResetCause,
}

impl ObservedReset {
    fn is_same_event(&self, other: &Self) -> bool {
        self.window == other.window
            && self.before.at < other.after.at
            && other.before.at < self.after.at
    }

    pub fn returned_percent(&self) -> u16 {
        self.before
            .used_bp
            .saturating_sub(self.after.used_bp)
            .saturating_add(BP_PER_PERCENT / 2)
            / BP_PER_PERCENT
    }

    pub fn text(&self, now: Timestamp, utc_offset_secs: i32) -> String {
        let clock = |at| text::clock(Timestamp(at), now, utc_offset_secs);
        let between = format!(
            "between {} and {}",
            clock(self.before.at),
            clock(self.after.at)
        );
        let percent = self.returned_percent();
        match self.cause {
            ResetCause::Provider => {
                format!("reset by the provider {between}, {percent} percent came back")
            }
            ResetCause::Unknown => {
                format!("used fell, cause not known: {percent} percent came back {between}")
            }
        }
    }
}

pub(crate) fn carry(
    provider: UsageProvider,
    prior_at: i64,
    prior: &Value,
    at: i64,
    snapshot: &mut Value,
) {
    advance(provider, Some(prior_at), prior, at, snapshot);
}

pub(crate) fn doubt(prior: &mut Value) {
    if prior.is_object() {
        prior[DOUBT] = json!(true);
    }
}

pub(crate) fn note_claim(prior: &mut Value, claimed_at: i64) {
    if prior.is_object() {
        let known = prior[CHANGED].as_i64().unwrap_or(claimed_at);
        prior[CHANGED] = json!(known.max(claimed_at));
    }
}

pub(crate) fn keep_history(provider: UsageProvider, prior: &Value, at: i64, snapshot: &mut Value) {
    advance(provider, None, prior, at, snapshot);
}

fn advance(
    provider: UsageProvider,
    compared_at: Option<i64>,
    prior: &Value,
    at: i64,
    snapshot: &mut Value,
) {
    if let Some(prior_at) = compared_at
        && let Some(windows) = snapshot.get_mut(CARRIED).and_then(Value::as_object_mut)
    {
        for read_at in windows.values_mut().filter(|read_at| read_at.is_null()) {
            *read_at = json!(prior_at);
        }
    }
    let own = snapshot.clone();
    let new = long_windows(provider, snapshot, at);
    let mut resets = provider_resets(prior);
    let mut records = stored(prior);
    let plan = snapshot["plan"].as_str();
    let returned: Vec<(String, i64)> = records
        .iter()
        .filter(|record| record.has_plan(plan) && has_returned(record, &new, at))
        .map(|record| (record.window.clone(), record.after.at))
        .collect();
    for (window, fell_at) in returned {
        resets.retain(|_, reset_at| reset_at.0 != fell_at);
        for record in records
            .iter_mut()
            .filter(|record| record.after.at == fell_at)
        {
            record.unused.remove(&window);
            if record.window == window {
                record.returned = true;
                match &mut record.verdict {
                    Verdict::Open { doubtful, .. } => *doubtful = true,
                    verdict => *verdict = Verdict::Unknown,
                }
            }
        }
    }
    if let Some(prior_at) = compared_at {
        let fresh = restarts(provider, prior_at, prior, at, snapshot, &new, &records);
        records.extend(fresh);
        records.drain(..records.len().saturating_sub(MAX_RECORDS));
    }
    track_entitlement(provider, prior, at, snapshot);
    let mut absent = last_windows(prior);
    let known = long_windows(provider, prior, at);
    let decisive = decisive_window(known.values()).map(|meter| meter.key.clone());
    absent.extend(known.into_iter().filter_map(|(window, meter)| {
        let latest = at.saturating_add(i64::from(meter.window_secs?));
        let ends_at = meter
            .resets_at
            .map_or(latest, |end| end.0)
            .min(at.saturating_add(ABSENT_SECS));
        let decides = decisive.as_ref() == Some(&window);
        Some((window, AbsentWindow { ends_at, decides }))
    }));
    if !new.is_empty() {
        absent.retain(|_, window| window.ends_at > at);
    }
    absent.retain(|window, _| !new.contains_key(window));
    if !absent.is_empty() {
        snapshot[ABSENT] = json!(absent);
    }
    let kept: Vec<Record> = records
        .into_iter()
        .filter(|record| at.saturating_sub(record.after.at) < KEPT_SECS)
        .filter_map(|record| settle(record, at, snapshot))
        .collect();
    for record in &kept {
        if record.verdict == Verdict::Provider {
            let reset_at = Timestamp(record.after.at);
            for window in std::iter::once(&record.window).chain(&record.unused) {
                let latest = resets.entry(window.clone()).or_insert(reset_at);
                *latest = reset_at.max(*latest);
            }
        }
    }
    forget_oldest(&mut resets, |window| {
        new.contains_key(window) || absent.contains_key(window)
    });
    store_resets(snapshot, &resets);
    if let Some(body) = snapshot.as_object_mut() {
        if kept.is_empty() {
            body.remove(RECORDS);
        } else {
            body.insert(RECORDS.to_owned(), json!(kept));
        }
    }
    limit_evidence(snapshot, own);
}

fn limit_evidence(snapshot: &mut Value, own: Value) {
    let limit = size_of(&own)
        .saturating_add(MAX_EVIDENCE_BYTES)
        .min(MAX_SNAPSHOT_BYTES);
    if size_of(snapshot) <= limit {
        return;
    }
    drop_oversized_fields(snapshot, &own);
    let mut excess = size_of(snapshot).saturating_sub(limit);
    if let Some(records) = snapshot[RECORDS].as_array_mut() {
        let oldest = records
            .iter()
            .take_while(|record| {
                let is_needed = excess > 0;
                excess = excess.saturating_sub(size_of(record));
                is_needed
            })
            .count();
        records.drain(..oldest);
    }
    if excess > 0 {
        *snapshot = own;
        doubt(snapshot);
    }
}

fn drop_oversized_fields(snapshot: &mut Value, own: &Value) {
    let Some(body) = snapshot.as_object_mut() else {
        return;
    };
    let fields = body.len();
    body.retain(|key, value| {
        key == RECORDS || own.get(key) == Some(value) || size_of(value) <= MAX_FIELD_BYTES
    });
    if body.len() < fields {
        doubt(snapshot);
    }
}

fn forget_oldest(resets: &mut BTreeMap<String, Timestamp>, is_kept: impl Fn(&str) -> bool) {
    let excess = resets.len().saturating_sub(MAX_LANDINGS);
    if excess == 0 {
        return;
    }
    let mut gone: Vec<(Timestamp, String)> = resets
        .iter()
        .filter(|(window, _)| !is_kept(window))
        .map(|(window, reset_at)| (*reset_at, window.clone()))
        .collect();
    gone.sort_unstable();
    for (_, window) in gone.into_iter().take(excess) {
        resets.remove(&window);
    }
}

fn store_resets(snapshot: &mut Value, resets: &BTreeMap<String, Timestamp>) {
    if !resets.is_empty() {
        snapshot[PROVIDER_RESETS] = times(resets);
    }
}

fn times(windows: &BTreeMap<String, Timestamp>) -> Value {
    windows
        .iter()
        .map(|(window, at)| (window.clone(), json!(at.0)))
        .collect()
}

fn has_returned(record: &Record, new: &BTreeMap<String, Meter>, at: i64) -> bool {
    is_clear_fall(record.before, record.after)
        && at.saturating_sub(record.after.at) <= RETURN_SECS
        && record.ends_at().is_none_or(|end| end > at)
        && new.get(&record.window).is_some_and(|meter| {
            let used = meter.used_bp();
            used >= record.before.used_bp && used.saturating_sub(record.after.used_bp) >= RETURN_BP
        })
}

impl Record {
    fn has_plan(&self, plan: Option<&str>) -> bool {
        self.plan
            .as_deref()
            .zip(plan)
            .is_none_or(|(measured, now)| measured == now)
    }

    fn ends_at(&self) -> Option<i64> {
        self.after.ends_at.or(self.before.ends_at)
    }
}

fn is_clear_fall(before: WindowPoint, after: WindowPoint) -> bool {
    before.used_bp.saturating_sub(after.used_bp) >= CLEAR_FALL_BP
}

fn stored(snapshot: &Value) -> Vec<Record> {
    Vec::deserialize(&snapshot[RECORDS]).unwrap_or_default()
}

fn restarts(
    provider: UsageProvider,
    prior_at: i64,
    prior: &Value,
    at: i64,
    snapshot: &Value,
    new: &BTreeMap<String, Meter>,
    earlier: &[Record],
) -> Vec<Record> {
    if provider.is_balance_only_provider() || at < prior_at {
        return Vec::new();
    }
    let old = long_windows(provider, prior, prior_at);
    let unused: BTreeSet<String> = new
        .iter()
        .filter(|(window, meter)| {
            old.get(*window).is_some_and(|before| {
                meter.used_bp() == 0
                    && before.resets_at.is_some_and(|end| {
                        end.0 > at.saturating_add(CLOCK_SKEW_SECS)
                            && is_same_or_later(point(meter, at), end.0)
                            && !is_normal_end(before, point(meter, at), end.0)
                    })
            })
        })
        .map(|(window, _)| window.clone())
        .collect();
    old.into_iter()
        .filter_map(|(window, meter)| {
            let current = new.get(&window)?;
            let carried = prior[CARRIED][&window].as_i64();
            let before = point(&meter, carried.unwrap_or(prior_at));
            let after = point(current, at);
            let fell = is_clear_fall(before, after);
            let is_reset = before.ends_at.map_or(fell, |end| {
                end > at.saturating_add(CLOCK_SKEW_SECS)
                    && (fell || was_restarted(&meter, before, after, end))
            });
            if !is_reset {
                return None;
            }
            let plan = prior["plan"].as_str().map(str::to_owned);
            let known = Entitlement::last_known(provider, prior);
            let current_saved = keeps_saved_resets(provider).then(|| saved_resets(snapshot));
            let conflicting_names = known
                .saved
                .as_ref()
                .zip(current_saved.as_ref())
                .is_some_and(|(before, now)| now.contradicts_names(before));
            let saved = keeps_saved_resets(provider).then(|| {
                let saved = saved_resets(prior);
                if current_saved.as_ref().is_some_and(SavedResets::names_all) {
                    saved.with_names_from(known.saved.as_ref())
                } else {
                    saved
                }
            });
            let unsteady = earlier.iter().any(|record| {
                record.window == window
                    && record.returned
                    && record.ends_at().is_some_and(|end| end > at)
            });
            let comparable = prior[FAILED_SINCE] != true
                && prior[DOUBT] != true
                && snapshot[DOUBT] != true
                && !conflicting_names
                && prior[CHANGED]
                    .as_i64()
                    .is_none_or(|changed_at| prior_at.saturating_sub(changed_at) >= LAG_SECS)
                && carried.is_none()
                && !unsteady
                && before.ends_at.is_some_and(|end| {
                    is_same_or_later(after, end) && !is_normal_end(&meter, after, end)
                })
                && prior["period_start"] == snapshot["period_start"]
                && saved.as_ref().is_none_or(SavedResets::is_complete)
                && same_limit(&meter.used, &current.used);
            Some(Record {
                window,
                before,
                after,
                unused: unused.clone(),
                plan: snapshot["plan"].as_str().map(str::to_owned),
                returned: false,
                verdict: Verdict::Open {
                    doubtful: !comparable || plan.is_none(),
                    plan,
                    saved,
                },
            })
        })
        .collect()
}

fn is_same_or_later(after: WindowPoint, end: i64) -> bool {
    after
        .ends_at
        .is_some_and(|later| later >= end.saturating_sub(END_JITTER_SECS))
}

fn is_emptied(before: u16, after: u16) -> bool {
    after == 0 || (after < CLEAR_FALL_BP && after < before)
}

fn is_normal_end(meter: &Meter, after: WindowPoint, end: i64) -> bool {
    let Some(window) = meter.window_secs else {
        return false;
    };
    let window = i64::from(window);
    let month = 28 * DAY_SECS..=31 * DAY_SECS;
    let (shortest, longest) = if month.contains(&window) {
        (*month.start(), *month.end())
    } else {
        (window, window)
    };
    end.saturating_sub(after.at) <= MOVED_SECS
        && after.ends_at.is_some_and(|later| {
            let moved = later.saturating_sub(end);
            moved >= shortest.saturating_sub(MOVED_SECS)
                && moved <= longest.saturating_add(MOVED_SECS)
        })
}

fn was_restarted(meter: &Meter, before: WindowPoint, after: WindowPoint, end: i64) -> bool {
    let Some(window) = meter.window_secs else {
        return false;
    };
    let floating = before.at.saturating_add(i64::from(window));
    let unstarted = end.abs_diff(floating) <= MOVED_SECS.unsigned_abs();
    let began_anew = after
        .ends_at
        .is_some_and(|later| later >= floating.saturating_sub(MOVED_SECS));
    (before.used_bp > 0 || (!unstarted && began_anew))
        && is_emptied(before.used_bp, after.used_bp)
        && after
            .ends_at
            .is_some_and(|later| later > end.saturating_add(MOVED_SECS))
}

fn long_windows(provider: UsageProvider, snapshot: &Value, at: i64) -> BTreeMap<String, Meter> {
    let (meters, _) = split_meters(
        snapshot,
        provider,
        Some(at),
        Timestamp(at),
        &BTreeSet::new(),
    );
    meters
        .into_iter()
        .filter(is_long_window)
        .map(|meter| (meter.key.clone(), meter))
        .collect()
}

fn point(meter: &Meter, at: i64) -> WindowPoint {
    WindowPoint {
        at,
        used_bp: meter.used_bp(),
        ends_at: meter.resets_at.map(|end| end.0),
    }
}

fn same_limit(before: &Used, after: &Used) -> bool {
    match (before, after) {
        (Used::Fraction(_), Used::Fraction(_)) => true,
        (
            Used::Amount {
                limit: before,
                unit: old,
                ..
            },
            Used::Amount {
                limit: after,
                unit: new,
                ..
            },
        ) => before == after && old == new,
        _ => false,
    }
}

fn keeps_saved_resets(provider: UsageProvider) -> bool {
    match provider {
        UsageProvider::Claude
        | UsageProvider::ChatGpt
        | UsageProvider::Zai
        | UsageProvider::MiniMax => true,
        UsageProvider::Muse
        | UsageProvider::Grok
        | UsageProvider::Kimi
        | UsageProvider::Mimo
        | UsageProvider::Antigravity
        | UsageProvider::OpenCode
        | UsageProvider::OpenRouter
        | UsageProvider::AnthropicPlatform
        | UsageProvider::OpenAiPlatform
        | UsageProvider::GoogleCloudBilling
        | UsageProvider::Boundless => false,
    }
}

fn saved_resets(snapshot: &Value) -> SavedResets {
    let mut by_expiry: BTreeMap<i64, u64> = BTreeMap::new();
    let mut by_id: BTreeMap<String, u64> = BTreeMap::new();
    let mut listed: u64 = 0;
    let rows = snapshot["resets"].as_array();
    for grant in rows.into_iter().flatten() {
        let remaining = grant["remaining"].as_u64().unwrap_or(1);
        listed = listed.saturating_add(remaining);
        let id = match &grant["id"] {
            Value::String(id) => Some(id.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        };
        if let Some(id) = id {
            let count = by_id.entry(id).or_default();
            *count = count.saturating_add(remaining);
        }
        if let Some(expires_at) = grant["expiresAt"].as_i64() {
            let count = by_expiry.entry(expires_at).or_default();
            *count = count.saturating_add(remaining);
        }
    }
    let total = snapshot["resources"]["rateLimitResets"]["available"]
        .as_u64()
        .or_else(|| rows.map(|_| listed));
    SavedResets {
        total,
        by_expiry,
        by_id,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Entitlement {
    plan: Option<String>,
    saved: Option<SavedResets>,
}

impl Entitlement {
    fn read(provider: UsageProvider, snapshot: &Value) -> Entitlement {
        Entitlement {
            plan: snapshot["plan"].as_str().map(str::to_owned),
            saved: keeps_saved_resets(provider)
                .then(|| {
                    let saved = saved_resets(snapshot);
                    let none = is_confirmed(snapshot, Fact::SavedResets).then_some(0);
                    SavedResets {
                        total: saved.total.or(none),
                        ..saved
                    }
                })
                .filter(SavedResets::is_complete),
        }
    }

    fn last_known(provider: UsageProvider, snapshot: &Value) -> Entitlement {
        Option::deserialize(&snapshot[ENTITLEMENT])
            .ok()
            .flatten()
            .unwrap_or_else(|| Entitlement::read(provider, snapshot))
    }

    fn differs(&self, now: &Entitlement, at: i64) -> bool {
        let other_plan = self
            .plan
            .as_ref()
            .zip(now.plan.as_ref())
            .is_some_and(|(before, now)| before != now);
        other_plan
            || self
                .saved
                .as_ref()
                .zip(now.saved.as_ref())
                .is_some_and(|(before, now)| {
                    if now.contradicts_names(before) {
                        return true;
                    }
                    let mut before = before.clone();
                    if !now.names_all() {
                        before.by_id.clear();
                    }
                    !matches!(compare_saved(&before, now, at), Finding::Kept)
                })
    }
}

fn track_entitlement(provider: UsageProvider, prior: &Value, at: i64, snapshot: &mut Value) {
    let before = Entitlement::last_known(provider, prior);
    let now = Entitlement::read(provider, snapshot);
    if prior[DOUBT] == true || before.differs(&now, at) {
        snapshot[CHANGED] = json!(at);
    } else if let Some(changed_at) = prior[CHANGED].as_i64() {
        snapshot[CHANGED] = json!(changed_at);
    }
    let is_granted = before
        .saved
        .as_ref()
        .zip(now.saved.as_ref())
        .is_some_and(|(before, now)| now.has_grant_since(before));
    if is_granted {
        snapshot[GRANTED] = json!(at);
    } else if let Some(granted_at) = saved_reset_granted_at(prior) {
        snapshot[GRANTED] = json!(granted_at.0);
    }
    let known = Entitlement {
        plan: now.plan.clone().or(before.plan),
        saved: now
            .saved
            .clone()
            .map(|saved| saved.with_names_from(before.saved.as_ref()))
            .or(before.saved),
    };
    if known != now {
        snapshot[ENTITLEMENT] = json!(known);
    }
}

enum Finding {
    Kept,
    Explained,
    Unclear,
}

fn compare_saved(before: &SavedResets, now: &SavedResets, at: i64) -> Finding {
    let gone: Vec<i64> = before
        .by_expiry
        .iter()
        .filter(|(expires_at, count)| now.by_expiry.get(expires_at).copied().unwrap_or(0) < **count)
        .map(|(expires_at, _)| *expires_at)
        .collect();
    if gone.iter().any(|expires_at| *expires_at > at) {
        Finding::Explained
    } else if gone.is_empty()
        && now.total >= before.total
        && before
            .by_id
            .iter()
            .all(|(id, count)| now.by_id.get(id).is_some_and(|left| left >= count))
    {
        Finding::Kept
    } else {
        Finding::Unclear
    }
}

fn settle(record: Record, at: i64, snapshot: &Value) -> Option<Record> {
    let Verdict::Open {
        mut doubtful,
        mut plan,
        mut saved,
    } = record.verdict
    else {
        return Some(record);
    };
    let mut measured = record.plan.clone();
    if let Some(before) = &plan
        && is_confirmed(snapshot, Fact::Plan)
    {
        measured = measured.or_else(|| snapshot["plan"].as_str().map(str::to_owned));
        match snapshot["plan"].as_str() {
            Some(now) if now == before => {}
            Some(_) => return None,
            None => doubtful = true,
        }
        plan = None;
    }
    if let Some(before) = &saved
        && is_confirmed(snapshot, Fact::SavedResets)
    {
        match compare_saved(before, &saved_resets(snapshot), at) {
            Finding::Kept => {}
            Finding::Explained => return None,
            Finding::Unclear => doubtful = true,
        }
        saved = None;
    }
    let verdict = match (plan, saved, doubtful) {
        (None, None, true) => Verdict::Unknown,
        (None, None, false) => Verdict::Provider,
        (plan, saved, doubtful) => Verdict::Open {
            doubtful,
            plan,
            saved,
        },
    };
    Some(Record {
        verdict,
        plan: measured,
        ..record
    })
}

pub(crate) fn observed_resets(
    provider: UsageProvider,
    snapshot: &Value,
    hidden: &BTreeSet<String>,
    now: Timestamp,
) -> Vec<ObservedReset> {
    let records: BTreeMap<String, Record> = stored(snapshot)
        .into_iter()
        .filter(|record| is_clear_fall(record.before, record.after))
        .map(|record| (record.window.clone(), record))
        .collect();
    if records.is_empty() {
        return Vec::new();
    }
    let names: BTreeMap<String, String> =
        split_meters(snapshot, provider, None, now, &BTreeSet::new())
            .0
            .into_iter()
            .map(|meter| (meter.key, meter.name))
            .collect();
    records
        .into_values()
        .filter(|record| !hidden.contains(&record.window))
        .filter(|record| record.ends_at().is_none_or(|end| end > now.0))
        .filter(|record| now.0.saturating_sub(record.after.at) < KEPT_SECS)
        .map(|record| ObservedReset {
            name: names
                .get(&record.window)
                .cloned()
                .unwrap_or_else(|| record.window.clone()),
            window: record.window,
            before: record.before,
            after: record.after,
            cause: match record.verdict {
                Verdict::Provider => ResetCause::Provider,
                Verdict::Unknown | Verdict::Open { .. } => ResetCause::Unknown,
            },
        })
        .collect()
}

pub(crate) fn provider_resets(snapshot: &Value) -> BTreeMap<String, Timestamp> {
    snapshot[PROVIDER_RESETS]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(window, reset_at)| Some((window.clone(), Timestamp(reset_at.as_i64()?))))
        .collect()
}

pub(crate) fn saved_reset_granted_at(snapshot: &Value) -> Option<Timestamp> {
    snapshot[GRANTED].as_i64().map(Timestamp)
}

pub(super) fn decisive_window<'a>(
    meters: impl IntoIterator<Item = &'a Meter>,
) -> Option<&'a Meter> {
    meters
        .into_iter()
        .filter(|meter| meter.role == Role::Overall)
        .min_by_key(|meter| meter.window_secs.unwrap_or(u32::MAX))
}

pub(crate) fn absent_windows(snapshot: &Value, now: Timestamp) -> BTreeMap<String, AbsentWindow> {
    let mut absent = last_windows(snapshot);
    absent.retain(|_, window| window.ends_at > now.0);
    absent
}

pub(crate) fn last_windows(snapshot: &Value) -> BTreeMap<String, AbsentWindow> {
    BTreeMap::deserialize(&snapshot[ABSENT]).unwrap_or_default()
}

fn tone(reset: &ObservedReset) -> Tone {
    match reset.cause {
        ResetCause::Provider => Tone::Plain,
        ResetCause::Unknown => Tone::Dim,
    }
}

pub fn observed_lines(view: &UsageView, columns: usize) -> Vec<Line> {
    let shown: Vec<(&ProviderGroup, &AccountQuota, &ObservedReset)> = view
        .accounts()
        .flat_map(|(group, account)| {
            account
                .observed
                .iter()
                .filter(move |reset| {
                    !group
                        .accounts
                        .iter()
                        .take_while(|other| other.id != account.id)
                        .filter(|other| account.duplicates.contains(&other.id))
                        .flat_map(|other| &other.observed)
                        .any(|other| other.is_same_event(reset))
                })
                .map(move |reset| (group, account, reset))
        })
        .collect();
    if shown.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::of(vec![Span::strong(format!(
        "Resets seen ({})",
        shown.len()
    ))])];
    for (group, account, reset) in shown {
        let label: String = text::account_identity_spans(group, account)
            .iter()
            .map(|span| span.text.as_str())
            .collect();
        lines.extend(text::wrap(
            vec![Span::plain("  ")],
            4,
            &[
                Part::new(
                    format!("{} · {label} · {}", group.name, reset.name),
                    Tone::Plain,
                ),
                Part::new(reset.text(view.now, view.utc_offset_secs), tone(reset)),
            ],
            columns,
        ));
    }
    lines
}

pub(super) fn card_lines(
    account: &AccountQuota,
    view: &UsageView,
    indent: usize,
    columns: usize,
) -> Vec<Line> {
    account
        .observed
        .iter()
        .flat_map(|reset| {
            text::wrap(
                vec![Span::plain(" ".repeat(indent))],
                indent,
                &[Part::new(
                    format!(
                        "{}: {}",
                        reset.name,
                        reset.text(view.now, view.utc_offset_secs)
                    ),
                    tone(reset),
                )],
                columns,
            )
        })
        .collect()
}
