// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

use jackin_core::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::build::split_meters;
use super::model::{AccountQuota, Meter, ProviderGroup, UsageView, Used};
use super::priority::is_long_window;
use super::render::{Line, Span, Tone};
use super::text::{self, Part};
use crate::accounts::UsageProvider;

pub(crate) const FAILED_SINCE: &str = "failed_since_read";
const RECORDS: &str = "observed_resets";
const CONFIRMED: &str = "confirmed";
const CARRIED: &str = "carried_windows";
const PROVIDER_RESETS: &str = "provider_resets";
const CLEAR_FALL_BP: u16 = 500;
const CLOCK_SKEW_SECS: i64 = 300;
const MOVED_SECS: i64 = 3_600;
const RETURN_SECS: i64 = 3_600;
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SavedResets {
    total: Option<u64>,
    by_expiry: BTreeMap<i64, u64>,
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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Provider,
    Unknown,
    Returned,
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
    if let Some(windows) = snapshot.get_mut(CARRIED).and_then(Value::as_object_mut) {
        for read_at in windows.values_mut().filter(|read_at| read_at.is_null()) {
            *read_at = json!(prior_at);
        }
    }
    let new = long_windows(provider, snapshot, at);
    let mut resets = provider_resets(prior);
    let mut records = stored(prior);
    let returned: Vec<(String, i64)> = records
        .iter()
        .filter(|record| has_returned(record, &new, at))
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
                record.verdict = Verdict::Returned;
            }
        }
    }
    let fresh = restarts(provider, prior_at, prior, at, snapshot, &new, &records);
    records.extend(fresh);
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
    store_resets(snapshot, &resets);
    if let Some(body) = snapshot.as_object_mut() {
        if kept.is_empty() {
            body.remove(RECORDS);
        } else {
            body.insert(RECORDS.to_owned(), json!(kept));
        }
    }
}

pub(crate) fn keep_provider_resets(prior: &Value, snapshot: &mut Value) {
    store_resets(snapshot, &provider_resets(prior));
}

fn store_resets(snapshot: &mut Value, resets: &BTreeMap<String, Timestamp>) {
    if !resets.is_empty() {
        snapshot[PROVIDER_RESETS] = resets
            .iter()
            .map(|(window, reset_at)| (window.clone(), json!(reset_at.0)))
            .collect();
    }
}

fn has_returned(record: &Record, new: &BTreeMap<String, Meter>, at: i64) -> bool {
    is_clear_fall(record.before, record.after)
        && at.saturating_sub(record.after.at) <= RETURN_SECS
        && new
            .get(&record.window)
            .is_some_and(|meter| meter.used_bp() >= record.before.used_bp)
}

impl Record {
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
    if provider.is_balance_only_provider() || at <= prior_at {
        return Vec::new();
    }
    let unused: BTreeSet<String> = new
        .iter()
        .filter(|(_, meter)| meter.used_bp() < CLEAR_FALL_BP)
        .map(|(window, _)| window.clone())
        .collect();
    long_windows(provider, prior, prior_at)
        .into_iter()
        .filter_map(|(window, meter)| {
            let current = new.get(&window)?;
            let carried = prior[CARRIED][&window].as_i64();
            let before = point(&meter, carried.unwrap_or(prior_at));
            let after = point(current, at);
            let end = before.ends_at?;
            if end <= at.saturating_add(CLOCK_SKEW_SECS)
                || !(is_clear_fall(before, after) || was_restarted(&meter, before, after, end))
            {
                return None;
            }
            let plan = prior["plan"].as_str().map(str::to_owned);
            let saved = keeps_saved_resets(provider).then(|| saved_resets(prior));
            let unsteady = earlier.iter().any(|record| {
                record.window == window
                    && record.verdict == Verdict::Returned
                    && record.before.ends_at.is_some_and(|end| end > at)
            });
            let comparable = prior[FAILED_SINCE] != true
                && carried.is_none()
                && !unsteady
                && !is_normal_end(&meter, after, end)
                && prior["period_start"] == snapshot["period_start"]
                && saved.as_ref().is_none_or(SavedResets::is_complete)
                && same_limit(&meter.used, &current.used)
                && after
                    .ends_at
                    .is_some_and(|later| later >= end.saturating_sub(CLOCK_SKEW_SECS));
            Some(Record {
                window,
                before,
                after,
                unused: unused.clone(),
                verdict: Verdict::Open {
                    doubtful: !comparable || plan.is_none(),
                    plan,
                    saved,
                },
            })
        })
        .collect()
}

fn is_normal_end(meter: &Meter, after: WindowPoint, end: i64) -> bool {
    let Some(window) = meter.window_secs else {
        return false;
    };
    let next = end.saturating_add(i64::from(window));
    end.saturating_sub(after.at) <= MOVED_SECS
        && after
            .ends_at
            .is_some_and(|later| later.abs_diff(next) <= MOVED_SECS.unsigned_abs())
}

fn was_restarted(meter: &Meter, before: WindowPoint, after: WindowPoint, end: i64) -> bool {
    let Some(window) = meter.window_secs else {
        return false;
    };
    let floating = before.at.saturating_add(i64::from(window));
    let unstarted = before.used_bp == 0 && end.abs_diff(floating) <= MOVED_SECS.unsigned_abs();
    !unstarted
        && after.used_bp <= before.used_bp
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
        | UsageProvider::OpenAiPlatform
        | UsageProvider::GoogleCloudBilling => false,
    }
}

fn saved_resets(snapshot: &Value) -> SavedResets {
    let mut by_expiry: BTreeMap<i64, u64> = BTreeMap::new();
    let mut listed: u64 = 0;
    let rows = snapshot["resets"].as_array();
    for grant in rows.into_iter().flatten() {
        let remaining = grant["remaining"].as_u64().unwrap_or(1);
        listed = listed.saturating_add(remaining);
        if let Some(expires_at) = grant["expiresAt"].as_i64() {
            let count = by_expiry.entry(expires_at).or_default();
            *count = count.saturating_add(remaining);
        }
    }
    let total = snapshot["resources"]["rateLimitResets"]["available"]
        .as_u64()
        .or_else(|| rows.map(|_| listed));
    SavedResets { total, by_expiry }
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
    } else if gone.is_empty() && now.total >= before.total {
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
    if let Some(before) = &plan
        && is_confirmed(snapshot, Fact::Plan)
    {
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
    Some(Record { verdict, ..record })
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
                Verdict::Unknown | Verdict::Returned | Verdict::Open { .. } => ResetCause::Unknown,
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

fn tone(reset: &ObservedReset) -> Tone {
    match reset.cause {
        ResetCause::Provider => Tone::Plain,
        ResetCause::Unknown => Tone::Dim,
    }
}

pub fn observed_lines(view: &UsageView, columns: usize) -> Vec<Line> {
    let shown: Vec<(&ProviderGroup, &AccountQuota, &ObservedReset)> = view
        .accounts()
        .filter(|(group, account)| {
            !group
                .accounts
                .iter()
                .take_while(|other| other.id != account.id)
                .any(|other| account.duplicates.contains(&other.id) && !other.observed.is_empty())
        })
        .flat_map(|(group, account)| {
            account
                .observed
                .iter()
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
