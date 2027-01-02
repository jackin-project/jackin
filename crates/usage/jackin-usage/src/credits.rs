// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::accounts::UsageProvider;
use crate::view::Currency;

const UNVERIFIED: &str = "amount_at_risk_verified";
const PARTS: &str = "credit_parts";
const EXPIRED: &str = "expired_parts";
const KNOWN_DATES: &str = "known_dates";
const SETTLED_AT: &str = "dates_settled_at";
const LINK: &str = "subscription_api_credit";
const ROUNDING: f64 = 1e-6;
pub(crate) const MAX_CREDIT_PARTS: usize = 256;
pub(crate) const MAX_LABEL_BYTES: usize = 256;

pub(crate) fn truncate_label(value: &str) -> &str {
    if value.len() <= MAX_LABEL_BYTES {
        return value;
    }
    let mut end = MAX_LABEL_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

pub(crate) fn sanitized_label(value: &str) -> String {
    let plain = jackin_core::plain(value.trim());
    truncate_label(&plain).to_owned()
}

pub(crate) fn currency_exponent(currency: &str) -> u8 {
    match currency.trim().to_ascii_uppercase().as_str() {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" | "BIF" | "DJF" | "GNF" | "KMF" | "PYG"
        | "RWF" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

pub(crate) fn minor_scale(currency: &str) -> f64 {
    10_f64.powi(i32::from(currency_exponent(currency)))
}

pub(crate) fn format_minor(minor: i64) -> String {
    let sign = if minor < 0 { "-" } else { "" };
    let magnitude = minor.unsigned_abs();
    format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100)
}

pub(crate) fn checked_add_finite(left: f64, right: f64) -> Option<f64> {
    let sum = || left + right;
    (left.is_finite() && right.is_finite())
        .then(sum)
        .filter(|sum| sum.is_finite())
}

fn add_part(parts: &mut Parts, overflow: &mut Dates, date: i64, amount: f64) {
    if overflow.contains(&date) {
        parts.remove(&date);
        return;
    }
    let Some(current) = parts.get_mut(&date) else {
        parts.insert(date, amount);
        return;
    };
    if let Some(sum) = checked_add_finite(*current, amount) {
        *current = sum;
    } else {
        parts.remove(&date);
        overflow.insert(date);
    }
}

type Parts = BTreeMap<i64, f64>;
type Dates = BTreeSet<i64>;

pub(crate) fn is_prepaid_key(key: &str) -> bool {
    key == "prepaidCredits" || key.starts_with("prepaidCredits/")
}

pub(crate) fn is_wallet(provider: UsageProvider, key: &str) -> bool {
    matches!(key, "platformCredits" | "cloudCredits")
        || (provider == UsageProvider::Claude && is_prepaid_key(key))
}

pub(crate) fn prepaid_fetched_at(resource: &Value, snapshot: &Value) -> Option<i64> {
    resource["fetched_at"]
        .as_i64()
        .or_else(|| resource["captured_at"].as_i64())
        .or_else(|| snapshot["prepaidReadAt"].as_i64())
}

pub(crate) fn identity_of<'a>(key: &'a str, wallet: Option<&'a str>) -> (Option<&'a str>, &'a str) {
    let kind = if wallet.is_some() && is_prepaid_key(key) {
        "prepaidCredits"
    } else {
        key
    };
    (wallet, kind)
}

pub(crate) fn identity<'a>(key: &'a str, resource: &'a Value) -> (Option<&'a str>, &'a str) {
    identity_of(key, resource["credit_wallet"].as_str())
}

pub(crate) fn observed_at(resource: &Value) -> Option<i64> {
    [
        resource["captured_at"].as_i64(),
        resource["fetched_at"].as_i64(),
    ]
    .into_iter()
    .flatten()
    .max()
}

pub(crate) fn prepaid_previous<'a>(
    snapshot: &'a Value,
    key: &str,
    primary: Option<&str>,
) -> Option<&'a Value> {
    if !is_prepaid_key(key) {
        return None;
    }
    let org = if key == "prepaidCredits" {
        primary
    } else {
        key.strip_prefix("prepaidCredits/")
    }?;
    let resources = snapshot["resources"].as_object()?;
    if snapshot["prepaidPrimary"].as_str() == Some(org)
        && let Some(resource) = resources.get("prepaidCredits")
    {
        return Some(resource);
    }
    resources.get(&format!("prepaidCredits/{org}"))
}

fn is_verified(balance: &Value) -> bool {
    balance[UNVERIFIED] != false
}

pub(crate) fn total(balance: &Value) -> f64 {
    balance["available"].as_f64().unwrap_or_default()
}

fn dates(balance: &Value) -> Dates {
    balance[KNOWN_DATES]
        .as_array()
        .into_iter()
        .flatten()
        .chain([&balance["expires_at"]])
        .filter_map(Value::as_i64)
        .collect()
}

fn amounts(list: &Value) -> (Parts, Dates) {
    let mut parts = Parts::new();
    let mut overflow = Dates::new();
    for part in list.as_array().into_iter().flatten() {
        if let Some(at) = part["expires_at"].as_i64()
            && let Some(amount) = part["available"]
                .as_f64()
                .filter(|amount| amount.is_finite() && *amount > 0.0)
        {
            add_part(&mut parts, &mut overflow, at, amount);
        }
    }
    (parts, overflow)
}

fn listed(parts: &Parts) -> Value {
    parts
        .iter()
        .map(|(at, amount)| json!({"available": amount, "expires_at": at}))
        .collect()
}

fn cap_expired(parts: &mut Parts, limit: usize) {
    if parts.len() <= limit {
        return;
    }
    if limit == 0 {
        parts.clear();
        return;
    }
    let keep = limit - 1;
    let coalesce = parts.len() - keep;
    let mut iter = std::mem::take(parts).into_iter();
    let Some((first_at, first_amount)) = iter.next() else {
        return;
    };
    let oldest: Vec<_> = iter.by_ref().take(coalesce.saturating_sub(1)).collect();
    let total = oldest
        .into_iter()
        .try_fold(first_amount, |acc, (_, amount)| {
            checked_add_finite(acc, amount)
        });
    let mut capped = Parts::new();
    if let Some(total) = total {
        capped.insert(first_at, total);
    }
    for (at, amount) in iter {
        capped.insert(at, amount);
    }
    *parts = capped;
}

pub(crate) fn bound_raw_parts(parts: Vec<Value>, at: i64) -> Vec<Value> {
    if parts.len() <= MAX_CREDIT_PARTS {
        return parts;
    }
    let mut expired = Parts::new();
    let mut expired_overflow = Dates::new();
    let mut open = Parts::new();
    let mut open_overflow = Dates::new();
    let mut unknown = Dates::new();
    for part in parts {
        let Some(date) = part["expires_at"].as_i64() else {
            continue;
        };
        match part["available"].as_f64() {
            Some(amount) if amount.is_finite() && amount > 0.0 => {
                if date <= at {
                    add_part(&mut expired, &mut expired_overflow, date, amount);
                } else {
                    add_part(&mut open, &mut open_overflow, date, amount);
                }
            }
            None if date > at => {
                unknown.insert(date);
            }
            _ => {}
        }
    }
    cap_expired(&mut expired, MAX_CREDIT_PARTS);
    let mut bounded: Vec<Value> = listed(&expired).as_array().cloned().unwrap_or_default();
    let open_len = open.len();
    let open: Parts = open
        .into_iter()
        .take(if open_len > MAX_CREDIT_PARTS {
            MAX_CREDIT_PARTS + 1
        } else {
            MAX_CREDIT_PARTS
        })
        .collect();
    if !open.is_empty() {
        bounded.extend(listed(&open).as_array().cloned().unwrap_or_default());
    }
    unknown.extend(open_overflow);
    for date in unknown.into_iter().take(MAX_CREDIT_PARTS) {
        bounded.push(json!({"available": null, "expires_at": date}));
    }
    bounded
}

fn remove(balance: &mut Value, fields: &[&str]) {
    if let Some(entries) = balance.as_object_mut() {
        for field in fields {
            entries.remove(*field);
        }
    }
}

fn set_date(balance: &mut Value, at: Option<i64>) {
    if at.is_some() || balance.get("expires_at").is_some() {
        balance["expires_at"] = json!(at);
    }
}

fn set_unverified(balance: &mut Value, dates: &Dates) {
    remove(balance, &[UNVERIFIED, KNOWN_DATES]);
    let bounded: Dates = dates.iter().copied().take(MAX_CREDIT_PARTS).collect();
    set_date(balance, bounded.first().copied());
    if !bounded.is_empty() {
        balance[UNVERIFIED] = json!(false);
    }
    if bounded.len() > 1 {
        balance[KNOWN_DATES] = json!(bounded);
    }
}

pub(crate) fn settle(balance: &mut Value, at: i64, grants_read: bool) {
    let has_list = balance[PARTS].is_array();
    let (mut parts, part_overflow) = amounts(&balance[PARTS]);
    let mut unknown: Dates = balance[PARTS]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| match part["available"].as_f64() {
            Some(amount) => !grants_read && amount > 0.0,
            None => true,
        })
        .filter_map(|part| part["expires_at"].as_i64())
        .filter(|date| *date > at)
        .collect();
    if !grants_read {
        parts.clear();
    }
    let total = total(balance);
    let stated = balance["expires_at"].as_i64();
    if grants_read && has_list {
        balance[PARTS] = json!([]);
    } else {
        remove(balance, &[PARTS]);
    }
    if total <= 0.0 {
        parts.retain(|date, _| *date <= at);
        unknown.clear();
    } else if grants_read && !has_list {
        return;
    }
    let open: Parts = parts
        .iter()
        .filter(|(date, _)| **date > at)
        .map(|(date, amount)| (*date, *amount))
        .collect();
    let sum = open
        .values()
        .try_fold(0.0, |total, amount| checked_add_finite(total, *amount));
    let sum_overflow = sum.is_none();
    let sum = sum.unwrap_or(0.0);
    let overflowed_open: Dates = part_overflow
        .into_iter()
        .filter(|date| *date > at)
        .collect();
    let open_overflow = open.len() > MAX_CREDIT_PARTS
        || (total > 0.0 && (sum_overflow || !overflowed_open.is_empty()));
    if !open_overflow && total > 0.0 && sum < total - ROUNDING {
        let nothing_open = open.is_empty() && unknown.is_empty();
        unknown
            .extend(stated.filter(|date| !open.contains_key(date) && (*date > at || nothing_open)));
    }
    if open_overflow {
        parts.retain(|date, _| *date <= at);
        unknown.extend(open.keys().copied());
        unknown.extend(overflowed_open);
        set_unverified(balance, &unknown);
    } else if unknown.is_empty() && sum <= total + ROUNDING {
        set_date(balance, open.keys().next().copied());
    } else {
        parts.retain(|date, _| *date <= at);
        unknown.extend(open.into_keys());
        set_unverified(balance, &unknown);
    }
    let current = parts.split_off(&at.saturating_add(1));
    if !current.is_empty() {
        balance[PARTS] = listed(&current);
    }
    if !parts.is_empty() {
        cap_expired(&mut parts, MAX_CREDIT_PARTS);
        balance[EXPIRED] = listed(&parts);
    }
}

pub(crate) fn join(
    previous: &Value,
    previous_at: Option<i64>,
    balance: &mut Value,
    at: i64,
    grants_read: bool,
) {
    if grants_read || total(balance) <= 0.0 || previous["unit"] != balance["unit"] {
        return;
    }
    let read_grants =
        previous[PARTS].is_array() || (is_verified(previous) && previous["expires_at"].is_i64());
    let settled_at = if read_grants {
        previous_at
    } else {
        previous[SETTLED_AT].as_i64()
    };
    let mut known = dates(previous);
    if is_verified(previous) {
        let (previous_parts, previous_overflow) = amounts(&previous[PARTS]);
        known.extend(previous_parts.into_keys());
        known.extend(previous_overflow.into_iter().filter(|date| *date > at));
        known.retain(|date| *date > at);
    }
    let mut own = dates(balance);
    let (mut parts, own_overflow) = amounts(&balance[PARTS]);
    own.extend(parts.split_off(&at.saturating_add(1)).into_keys());
    own.extend(own_overflow.into_iter().filter(|date| *date > at));
    if let Some(next) = own.range(at.saturating_add(1)..).next().copied() {
        known.retain(|date| *date > next);
        known.extend(own.range(next..));
    } else {
        known.extend(
            own.iter()
                .filter(|date| settled_at.is_none_or(|settled| **date > settled)),
        );
    }
    cap_expired(&mut parts, MAX_CREDIT_PARTS);
    remove(balance, &[PARTS]);
    if !parts.is_empty() {
        balance[PARTS] = listed(&parts);
    }
    set_unverified(balance, &known);
    if let Some(settled) = settled_at {
        balance[SETTLED_AT] = json!(settled);
    }
    if balance[LINK].is_null() && previous[LINK].is_object() {
        balance[LINK] = match previous[LINK]["expires_at"].as_i64() {
            Some(end) if end > at => json!({"expires_at": end}),
            _ => json!({}),
        };
    }
}

fn split(row: &mut Value, now: i64) {
    let (mut expired, part_overflow) = amounts(&row[PARTS]);
    if row["credit_source"] == crate::admin_api::ADMIN_CREDIT_SOURCE
        && let Some(observed) = row["captured_at"].as_i64()
        && let Some(available) = row["available"].as_f64()
    {
        let lapsed: f64 = expired
            .iter()
            .filter(|(at, _)| **at > observed && **at <= now)
            .map(|(_, amount)| amount)
            .sum();
        if lapsed > 0.0 {
            row["available"] = json!((available - lapsed).max(0.0));
        }
    }
    let mut open = expired.split_off(&now.saturating_add(1));
    let overflow_open: Dates = part_overflow
        .into_iter()
        .filter(|date| *date > now)
        .collect();
    if open.len() > MAX_CREDIT_PARTS || !overflow_open.is_empty() {
        let known: Dates = if is_verified(row) {
            let mut known: Dates = open.keys().take(MAX_CREDIT_PARTS).copied().collect();
            known.extend(overflow_open);
            known
        } else {
            let mut known = dates(row);
            known.extend(open.keys().take(MAX_CREDIT_PARTS).copied());
            known.extend(overflow_open);
            known
        };
        set_unverified(row, &known);
        open.clear();
    }
    if is_verified(row) {
        if row[PARTS].is_array() {
            let whole = expired
                .first_key_value()
                .filter(|(_, amount)| {
                    expired.len() == 1 && open.is_empty() && **amount >= total(row) - ROUNDING
                })
                .map(|(date, amount)| (*date, *amount))
                .filter(|_| total(row) > 0.0);
            if let Some((date, _)) = whole {
                expired.clear();
                row["expires_at"] = json!(date);
            } else {
                set_date(row, open.keys().next().copied());
            }
        }
    } else {
        let known = dates(row);
        set_date(row, known.first().copied());
        if known.first().is_some_and(|date| *date <= now)
            && let Some(next) = known.range(now.saturating_add(1)..).next()
        {
            row["next_expires_at"] = json!(next);
        }
    }
    let (historical, _) = amounts(&row[EXPIRED]);
    let mut expired_overflow = Dates::new();
    for (date, amount) in historical {
        add_part(&mut expired, &mut expired_overflow, date, amount);
    }
    cap_expired(&mut expired, MAX_CREDIT_PARTS);
    remove(row, &[PARTS, KNOWN_DATES, SETTLED_AT]);
    if !open.is_empty() {
        row[PARTS] = listed(&open);
    }
    if !expired.is_empty() {
        row[EXPIRED] = listed(&expired);
    }
}

pub(crate) fn due<At>(
    amount: f64,
    approx: Option<(f64, Currency)>,
    parts: &[(At, f64)],
) -> (f64, Option<(f64, Currency)>) {
    let approx =
        approx.filter(|(value, _)| amount.is_finite() && amount > 0.0 && value.is_finite());
    match parts.first() {
        Some((_, part)) => {
            let approx = approx.and_then(|(value, currency)| {
                let result = value * (*part / amount);
                result.is_finite().then_some((result, currency))
            });
            (*part, approx)
        }
        None => (amount, approx),
    }
}

fn wallet_organization<'a>(snapshot: &'a Value, key: &'a str) -> Option<&'a str> {
    let org = if key == "prepaidCredits" {
        snapshot["prepaidPrimary"].as_str()
    } else {
        key.strip_prefix("prepaidCredits/")
    }?;
    Uuid::parse_str(org).ok().map(|_| org)
}

pub(crate) fn wallet_identity<'a>(snapshot: &'a Value, key: &'a str) -> (Option<&'a str>, &'a str) {
    identity_of(key, wallet_organization(snapshot, key))
}

pub(crate) fn wallet_at(
    snapshot: &Value,
    provider: UsageProvider,
    key: &str,
    now: i64,
) -> Option<Value> {
    if !is_wallet(provider, key) {
        return None;
    }
    let resource = snapshot["resources"].get(key)?;
    if !resource.is_object() {
        return None;
    }
    let mut row = resource.clone();
    if is_prepaid_key(key) {
        if let Some(wallet) = wallet_organization(snapshot, key) {
            row["credit_wallet"] = json!(wallet);
        }
        if let Some(at) = prepaid_fetched_at(resource, snapshot)
            && row["fetched_at"].is_null()
        {
            row["fetched_at"] = json!(at);
        }
    }
    split(&mut row, now);
    Some(row)
}

pub(crate) fn wallets_at(snapshot: &Value, provider: UsageProvider, now: i64) -> Cow<'_, Value> {
    let mut projected = Cow::Borrowed(snapshot);
    let keys: Vec<String> = snapshot["resources"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, _)| key.clone())
        .collect();
    for key in keys {
        if let Some(row) = wallet_at(snapshot, provider, &key, now) {
            projected.to_mut()["resources"][key] = row;
        }
    }
    projected
}

pub(crate) fn copy_loss_fields(source: &Value, target: &mut Value, fields: &[&str]) {
    for field in fields {
        if let Some(value) = source.get(*field).filter(|value| match value {
            Value::String(value) => value.len() <= MAX_LABEL_BYTES,
            Value::Number(_) => true,
            _ => false,
        }) {
            target[*field] = value.clone();
        }
    }
    if let Some(label) = source.get("label").and_then(Value::as_str) {
        target["label"] = json!(truncate_label(label));
    }
}

fn loss_template(resource: &Value) -> Value {
    let mut template = json!({});
    copy_loss_fields(
        resource,
        &mut template,
        &[
            "kind",
            "unit",
            "currency",
            "exponent",
            "fetched_at",
            "captured_at",
            "last_observed_at",
            "credit_wallet",
        ],
    );
    template
}

pub(crate) fn losses(resource: &Value) -> Vec<Cow<'_, Value>> {
    let mut rows = vec![Cow::Borrowed(resource)];
    let Some(parts) = resource[EXPIRED]
        .as_array()
        .filter(|parts| !parts.is_empty())
    else {
        return rows;
    };
    let template = loss_template(resource);
    for (at, amount) in parts
        .iter()
        .take(MAX_CREDIT_PARTS)
        .filter_map(|part| Some((part["expires_at"].as_i64()?, part["available"].as_f64()?)))
    {
        let mut loss = template.clone();
        loss["available"] = json!(amount);
        loss["expires_at"] = json!(at);
        rows.push(Cow::Owned(loss));
    }
    rows
}

pub(crate) fn canonical_uuid(raw: &str) -> Option<String> {
    Uuid::parse_str(raw.trim())
        .ok()
        .map(|id| id.hyphenated().to_string())
}

pub(crate) fn claude_primary_org(
    identity: Option<&str>,
    snapshot: Option<&Value>,
) -> Option<String> {
    identity
        .and_then(|value| value.split_once('/').map(|(_, org)| org))
        .and_then(canonical_uuid)
        .or_else(|| {
            snapshot
                .and_then(|body| body["prepaidPrimary"].as_str())
                .and_then(canonical_uuid)
        })
        .or_else(|| {
            snapshot
                .and_then(|body| body["profileOrg"].as_str())
                .and_then(canonical_uuid)
        })
}

pub(crate) struct LinkedPlatformCredit {
    pub(crate) remaining_usd: f64,
    pub(crate) expires_at: Option<i64>,
    pub(crate) fetched_at: Option<i64>,
    pub(crate) credit_source: Option<String>,
}

pub(crate) fn active_platform_credit(
    snapshot: &Value,
    fetched_at: Option<i64>,
    now: i64,
) -> Option<LinkedPlatformCredit> {
    let projected = wallets_at(snapshot, UsageProvider::AnthropicPlatform, now);
    let resource = projected["resources"].get("platformCredits")?;
    if !resource.is_object() {
        return None;
    }
    let unit = resource["currency"]
        .as_str()
        .or_else(|| resource["unit"].as_str())?;
    if !unit.eq_ignore_ascii_case("usd") {
        return None;
    }
    let raw_available = resource["available"].as_f64()?;
    if !raw_available.is_finite() || raw_available < 0.0 {
        return None;
    }
    let exponent = resource["exponent"]
        .as_u64()
        .filter(|n| *n <= 9)
        .unwrap_or(2);
    let scale = 10_f64.powi(i32::try_from(exponent).unwrap_or(2));
    let remaining_usd = raw_available / scale;
    let expires_at = resource["expires_at"]
        .as_i64()
        .or_else(|| resource["expiresAt"].as_i64())
        .filter(|at| *at > now);
    if raw_available > 0.0
        && resource["amount_at_risk_verified"] != false
        && expires_at.is_none()
        && resource["expires_at"].as_i64().is_some_and(|at| at <= now)
    {
        return None;
    }
    let credit_source = resource["credit_source"]
        .as_str()
        .filter(|source| matches!(*source, "profile" | crate::admin_api::ADMIN_CREDIT_SOURCE))
        .map(str::to_owned);
    Some(LinkedPlatformCredit {
        remaining_usd,
        expires_at,
        fetched_at: resource["admin_synced_at"]
            .as_i64()
            .or_else(|| resource["captured_at"].as_i64())
            .or(fetched_at),
        credit_source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_drops_non_finite_or_non_positive_approximations() {
        let eur = Currency::new("EUR").unwrap_or(Currency::USD);
        assert_eq!(eur.as_str(), "EUR");
        assert_eq!(
            due(1e306, Some((1e306, eur)), &[(0_i64, 1e306)]),
            (1e306, Some((1e306, eur)))
        );
        assert_eq!(
            due(0.0, Some((10.0, Currency::USD)), &[(0_i64, 5.0)]),
            (5.0, None)
        );
        assert_eq!(
            due::<i64>(0.0, Some((10.0, Currency::USD)), &[]),
            (0.0, None)
        );
        assert_eq!(
            due::<i64>(10.0, Some((f64::INFINITY, Currency::USD)), &[]),
            (10.0, None)
        );
    }
}
