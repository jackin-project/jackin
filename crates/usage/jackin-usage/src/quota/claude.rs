// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-FileCopyrightText: 2026 Robin Ebers
// SPDX-License-Identifier: Apache-2.0 AND MIT

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::accounts::UsageProvider;
use jackin_usage_provider_claude::grant_usable;
use jackin_usage_provider_core::{ProviderError, json_epoch, json_integer, json_number};
use serde_json::{Value, json};

use super::{INVALID, Read, SESSION, WEEK, blank, consumption, percent};
use crate::view::observed::{Fact, confirm};

pub(crate) const HEADERS: [(&str, &str); 3] = [
    ("anthropic-beta", "oauth-2025-04-20"),
    ("Content-Type", "application/json"),
    ("User-Agent", "claude-cli/2.1.294 (external, cli)"),
];
pub(crate) const GRANTS: &str =
    "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";

pub(super) async fn read(ctx: &Read<'_>) -> Result<Value, ProviderError> {
    let body = ctx
        .get("https://api.anthropic.com/api/oauth/usage", &HEADERS)
        .await?;
    body.as_object().ok_or(INVALID)?;
    let mut out = blank();
    for (key, id, period) in [
        ("five_hour", "session", SESSION),
        ("seven_day", "weekly", WEEK),
        ("seven_day_sonnet", "sonnet", WEEK),
    ] {
        let window = &body[key];
        if let Some(used) = json_number(&window["utilization"]) {
            out["resources"][id] = percent(used, json_epoch(&window["resets_at"]), period);
        }
    }
    if let Some(fable) = body["limits"].as_array().into_iter().flatten().find(|w| {
        w["kind"] == "weekly_scoped"
            && w.pointer("/scope/model/display_name")
                .and_then(Value::as_str)
                == Some("Fable")
    }) && let Some(used) = json_number(&fable["percent"])
    {
        out["resources"]["fable"] = percent(used, json_epoch(&fable["resets_at"]), WEEK);
    }
    let extra = &body["extra_usage"];
    if extra["is_enabled"] == true {
        let unit = extra["currency"]
            .as_str()
            .unwrap_or("USD")
            .to_ascii_lowercase();
        let scale = 10_f64.powf(json_number(&extra["decimal_places"]).unwrap_or(2.0));
        if !scale.is_finite() || scale < 1.0 {
            return Err(INVALID);
        }
        let used = json_number(&extra["used_credits"]).unwrap_or(0.0).round() / scale;
        let cap = json_number(&extra["monthly_limit"])
            .filter(|n| *n > 0.0)
            .map(|n| n.round() / scale);
        out["resources"]["extraUsage"] = consumption(used, &unit, cap, None, None);
    }
    ctx.restore(&mut out, &["resets", "resetsReadAt", "nextGrantId"]);
    if ctx.due("resetsReadAt", 7200, 1800) {
        match ctx.get(GRANTS, &HEADERS).await {
            Ok(v) => {
                let block = &v["cedar_ember"];
                if let Some((rows, next)) = inventory(block) {
                    if lists_grants(block) {
                        out["resets"] = Value::Array(rows);
                        out["nextGrantId"] = next;
                        confirm(&mut out, Fact::SavedResets);
                    }
                } else if let Some(obj) = out.as_object_mut() {
                    obj.remove("resets");
                    obj.remove("nextGrantId");
                }
                out["resetsReadAt"] = json!(ctx.now);
            }
            Err(ProviderError::Network(_)) => {}
            Err(err @ ProviderError::RateLimited { .. }) => return Err(err),
            Err(_) => out["resetsReadAt"] = json!(ctx.now),
        }
    }
    if let Some(rows) = out["resets"].as_array_mut() {
        rows.retain(|r| r["expiresAt"].as_i64().is_none_or(|at| at > ctx.now));
        let count = rows
            .iter()
            .try_fold(0u64, |sum, r| sum.checked_add(r["remaining"].as_u64()?))
            .ok_or(INVALID)?;
        out["resources"]["rateLimitResets"] =
            json!({"kind":"balance","unit":"resets","available":count});
    }
    let ctx_org = ctx
        .org
        .filter(|value| !value.is_empty())
        .and_then(|value| uuid::Uuid::parse_str(value).ok());
    let mut resolved_org = ctx_org;
    if ctx.due("planReadAt", 86400, 3600) {
        match ctx
            .get("https://api.anthropic.com/api/oauth/profile", &HEADERS)
            .await
        {
            Ok(profile) => {
                if let Some(org) = profile_org(&profile) {
                    out["profileOrg"] = json!(org.to_string());
                    if resolved_org.is_none() {
                        resolved_org = Some(org);
                    }
                }
                if let Some(name) =
                    plan(&profile["organization"]).and_then(|p| super::normalize_plan_name(&p))
                {
                    out["plan"] = json!(name);
                    confirm(&mut out, Fact::Plan);
                }
                if let Some(email) = profile["account"]["email"]
                    .as_str()
                    .or_else(|| profile["email"].as_str())
                    .and_then(crate::accounts::Email::parse)
                {
                    out["accountEmail"] = json!(email.as_str());
                }
                out["planReadAt"] = json!(ctx.now);
            }
            Err(err @ ProviderError::RateLimited { .. }) => return Err(err),
            Err(_) => {
                ctx.restore(&mut out, &["plan", "profileOrg"]);
                if resolved_org.is_none() {
                    resolved_org = out["profileOrg"]
                        .as_str()
                        .and_then(|value| uuid::Uuid::parse_str(value).ok());
                }
                out["planReadAt"] = json!(ctx.now);
            }
        }
    } else {
        ctx.restore(&mut out, &["plan", "planReadAt", "profileOrg"]);
        if resolved_org.is_none() {
            resolved_org = out["profileOrg"]
                .as_str()
                .and_then(|value| uuid::Uuid::parse_str(value).ok());
        }
    }
    read_prepaid(ctx, &mut out, resolved_org).await?;
    if out["plan"]
        .as_str()
        .is_some_and(|s| s.starts_with("Enterprise"))
        && out["resources"]["extraUsage"].is_object()
    {
        out["resources"]["extraUsage"]["label"] = json!("Spend");
    }
    Ok(out)
}

async fn read_prepaid(
    ctx: &Read<'_>,
    out: &mut Value,
    resolved_org: Option<uuid::Uuid>,
) -> Result<(), ProviderError> {
    ctx.restore(
        out,
        &[
            "prepaidReadAt",
            "prepaidPrimary",
            "prepaidOrgUrl",
            "prepaidCreditVariant",
            "prepaidCreditVariants",
            "prepaidNegativeAt",
            "prepaidNegativeOrgs",
        ],
    );
    if let Some(prior) = ctx.prior["resources"].as_object() {
        for (key, value) in prior {
            if is_prepaid_key(key) && value.is_object() {
                let mut saved = value.clone();
                if saved["fetched_at"].as_i64().is_none()
                    && let Some(at) = prepaid_fetched_at(value, ctx.prior)
                {
                    saved["fetched_at"] = json!(at);
                }
                out["resources"][key] = saved;
            }
        }
    }
    if !ctx.due("prepaidReadAt", 7200, 1800) {
        return Ok(());
    }
    if !ctx.due("prepaidNegativeAt", 21600, 21600) {
        out["prepaidReadAt"] = json!(ctx.now);
        return Ok(());
    }
    let platform_headers = [
        HEADERS[0],
        HEADERS[1],
        HEADERS[2],
        ("anthropic-client-platform", "web_console"),
    ];
    let list_candidates: [(&str, &[(&str, &str)]); 3] = [
        (
            "https://api.anthropic.com/api/oauth/organizations",
            &HEADERS,
        ),
        ("https://api.anthropic.com/api/organizations", &HEADERS),
        (
            "https://platform.claude.com/api/organizations",
            &platform_headers,
        ),
    ];
    let cached_org_url = out["prepaidOrgUrl"].as_str().map(str::to_owned);
    let mut ordered_candidates = Vec::with_capacity(list_candidates.len());
    if let Some(cached) = cached_org_url.as_deref()
        && let Some(found) = list_candidates.iter().find(|(url, _)| *url == cached)
    {
        ordered_candidates.push(*found);
    }
    for candidate in list_candidates {
        if cached_org_url.as_deref() != Some(candidate.0) {
            ordered_candidates.push(candidate);
        }
    }
    let mut listed = None;
    let mut network_failed = false;
    let mut saw_probe_miss = false;
    for (url, headers) in ordered_candidates {
        match ctx.get(url, headers).await {
            Ok(body) => {
                let rows = organizations(&body);
                if !rows.is_empty() {
                    out["prepaidOrgUrl"] = json!(url);
                    if let Some(obj) = out.as_object_mut() {
                        obj.remove("prepaidNegativeAt");
                    }
                    listed = Some(rows);
                    break;
                }
                saw_probe_miss = true;
            }
            Err(ProviderError::Network(_)) => network_failed = true,
            Err(ProviderError::Status(404)) => saw_probe_miss = true,
            Err(err @ ProviderError::RateLimited { .. }) => return Err(err),
            Err(_) => break,
        }
    }
    if let Some(rows) = listed {
        read_listed(ctx, out, resolved_org, &rows).await?;
    } else if network_failed {
        keep_prior_stamp(ctx, out);
    } else if let Some(org) = resolved_org {
        if let Some(obj) = out.as_object_mut() {
            obj.remove("prepaidOrgUrl");
        }
        read_listed(ctx, out, resolved_org, &[(org, String::new())]).await?;
    } else {
        if saw_probe_miss && let Some(obj) = out.as_object_mut() {
            obj.remove("prepaidOrgUrl");
            out["prepaidNegativeAt"] = json!(ctx.now);
        }
        out["prepaidReadAt"] = json!(ctx.now);
    }
    Ok(())
}

fn keep_prior_stamp(ctx: &Read<'_>, out: &mut Value) {
    if let Some(prior_at) = ctx.prior.get("prepaidReadAt") {
        out["prepaidReadAt"] = prior_at.clone();
    } else if let Some(obj) = out.as_object_mut() {
        obj.remove("prepaidReadAt");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrepaidOutcome {
    Found,
    NotFound,
    NetworkFailed,
    OtherError,
}

async fn fetch_prepaid(
    ctx: &Read<'_>,
    out: &mut Value,
    key: &str,
    org: uuid::Uuid,
    primary: bool,
    label: &str,
) -> Result<PrepaidOutcome, ProviderError> {
    let org_key = org.to_string();
    if let Some(neg_at) = out["prepaidNegativeOrgs"][&org_key].as_i64()
        && ctx.now.saturating_sub(neg_at) < 21600
    {
        return Ok(PrepaidOutcome::NotFound);
    }
    let platform_headers = [
        HEADERS[0],
        HEADERS[1],
        HEADERS[2],
        ("anthropic-client-platform", "web_console"),
    ];
    let oauth_url =
        format!("https://api.anthropic.com/api/oauth/organizations/{org}/prepaid/credits");
    let platform_url =
        format!("https://platform.claude.com/api/organizations/{org}/prepaid/credits");
    let api_url = format!("https://api.anthropic.com/api/organizations/{org}/prepaid/credits");
    type PrepaidCandidate<'a> = (&'static str, &'a str, &'a [(&'static str, &'static str)]);
    let candidates: [PrepaidCandidate<'_>; 3] = [
        ("oauth", oauth_url.as_str(), &HEADERS),
        ("platform", platform_url.as_str(), &platform_headers),
        ("api", api_url.as_str(), &HEADERS),
    ];
    let cached_variant = out["prepaidCreditVariants"][&org_key]
        .as_str()
        .or_else(|| {
            primary
                .then(|| out["prepaidCreditVariant"].as_str())
                .flatten()
        })
        .map(str::to_owned);
    let mut ordered = Vec::with_capacity(candidates.len());
    if let Some(cached) = cached_variant.as_deref()
        && let Some(found) = candidates.iter().find(|(variant, _, _)| *variant == cached)
    {
        ordered.push(*found);
    }
    for candidate in candidates {
        if cached_variant.as_deref() != Some(candidate.0) {
            ordered.push(candidate);
        }
    }
    let mut network_failed = false;
    let mut all_404 = true;
    for (variant, url, headers) in ordered {
        match ctx.get(url, headers).await {
            Ok(body) => {
                if !out["prepaidCreditVariants"].is_object() {
                    out["prepaidCreditVariants"] = json!({});
                }
                out["prepaidCreditVariants"][&org_key] = json!(variant);
                if primary {
                    out["prepaidCreditVariant"] = json!(variant);
                }
                if let Some(neg) = out["prepaidNegativeOrgs"].as_object_mut() {
                    neg.remove(&org_key);
                }
                if let Some(obj) = out.as_object_mut() {
                    obj.remove("prepaidNegativeAt");
                }
                if let Some(mut resource) = prepaid(&body, label, ctx.now) {
                    resource["fetched_at"] = json!(ctx.now);
                    retain_prepaid_deadline(ctx.prior, key, &org_key, &mut resource);
                    out["resources"][key] = resource;
                } else if let Some(resources) = out["resources"].as_object_mut() {
                    resources.remove(key);
                }
                return Ok(PrepaidOutcome::Found);
            }
            Err(ProviderError::Network(_)) => {
                all_404 = false;
                network_failed = true;
            }
            Err(ProviderError::Status(404)) => {}
            Err(err @ ProviderError::RateLimited { .. }) => return Err(err),
            Err(_) => return Ok(PrepaidOutcome::OtherError),
        }
    }
    if !network_failed && all_404 {
        if let Some(variants) = out["prepaidCreditVariants"].as_object_mut() {
            variants.remove(&org_key);
        }
        if primary && let Some(obj) = out.as_object_mut() {
            obj.remove("prepaidCreditVariant");
        }
        if !out["prepaidNegativeOrgs"].is_object() {
            out["prepaidNegativeOrgs"] = json!({});
        }
        out["prepaidNegativeOrgs"][&org_key] = json!(ctx.now);
        return Ok(PrepaidOutcome::NotFound);
    }
    Ok(if network_failed {
        PrepaidOutcome::NetworkFailed
    } else {
        PrepaidOutcome::OtherError
    })
}

async fn read_listed(
    ctx: &Read<'_>,
    out: &mut Value,
    resolved_org: Option<uuid::Uuid>,
    rows: &[(uuid::Uuid, String)],
) -> Result<(), ProviderError> {
    let primary = resolved_org.unwrap_or(rows[0].0);
    let old_primary = ctx.prior["prepaidPrimary"]
        .as_str()
        .and_then(|value| uuid::Uuid::parse_str(value).ok());
    if let Some(old) = old_primary.filter(|old| *old != primary)
        && let Some(resources) = out["resources"].as_object_mut()
    {
        let bare = resources.remove("prepaidCredits");
        let cached = resources.remove(&format!("prepaidCredits/{primary}"));
        if let Some(bare) = bare {
            resources.insert(format!("prepaidCredits/{old}"), bare);
        }
        if let Some(cached) = cached {
            resources.insert("prepaidCredits".to_owned(), cached);
        }
    }
    out["prepaidPrimary"] = json!(primary.to_string());
    let mut orgs: Vec<(uuid::Uuid, String)> = vec![(primary, String::new())];
    for (id, name) in rows {
        if *id != primary {
            orgs.push((*id, name.clone()));
        }
    }
    let keys: Vec<String> = orgs
        .iter()
        .enumerate()
        .map(|(index, (id, _))| {
            if index == 0 {
                "prepaidCredits".to_owned()
            } else {
                format!("prepaidCredits/{id}")
            }
        })
        .collect();
    let mut network_failed = false;
    let mut any_found = false;
    let mut all_not_found = !orgs.is_empty();
    for (index, (org, name)) in orgs.iter().enumerate() {
        let label = if index == 0 {
            "Prepaid credits".to_owned()
        } else if name.is_empty() {
            format!("Prepaid · {org}")
        } else {
            format!("Prepaid · {name}")
        };
        match fetch_prepaid(ctx, out, &keys[index], *org, index == 0, &label).await? {
            PrepaidOutcome::Found => {
                any_found = true;
                all_not_found = false;
            }
            PrepaidOutcome::NotFound => {}
            PrepaidOutcome::NetworkFailed => {
                network_failed = true;
                all_not_found = false;
            }
            PrepaidOutcome::OtherError => {
                all_not_found = false;
            }
        }
    }
    if any_found {
        if let Some(obj) = out.as_object_mut() {
            obj.remove("prepaidNegativeAt");
        }
    } else if all_not_found {
        out["prepaidNegativeAt"] = json!(ctx.now);
    }
    if network_failed {
        keep_prior_stamp(ctx, out);
    } else {
        out["prepaidReadAt"] = json!(ctx.now);
    }
    Ok(())
}

fn organizations(body: &Value) -> Vec<(uuid::Uuid, String)> {
    let rows: Vec<&Value> = if let Some(rows) = body.as_array() {
        rows.iter().collect()
    } else {
        ["organizations", "data", "items"]
            .iter()
            .find_map(|key| body[*key].as_array())
            .map_or_default(|rows| rows.iter().collect())
    };
    let mut out: Vec<(uuid::Uuid, String)> = Vec::new();
    for row in rows {
        let Some(id) = row["uuid"]
            .as_str()
            .or_else(|| row["id"].as_str())
            .filter(|value| !value.is_empty())
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
        else {
            continue;
        };
        if out.iter().any(|(existing, _)| *existing == id) {
            continue;
        }
        let name = row["name"]
            .as_str()
            .or_else(|| row["display_name"].as_str())
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        out.push((id, name));
    }
    out
}

fn profile_org(profile: &Value) -> Option<uuid::Uuid> {
    profile["organization"]["uuid"]
        .as_str()
        .filter(|value| !value.is_empty())
        .and_then(|value| uuid::Uuid::parse_str(value).ok())
}

fn currency_exponent(currency: &str) -> Option<u32> {
    if currency.len() != 3 || !currency.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    Some(match currency.to_ascii_lowercase().as_str() {
        "bif" | "clp" | "djf" | "gnf" | "isk" | "jpy" | "kmf" | "krw" | "pyg" | "rwf" | "ugx"
        | "vnd" | "vuv" | "xaf" | "xof" | "xpf" => 0,
        "bhd" | "iqd" | "jod" | "kwd" | "lyd" | "omr" | "tnd" => 3,
        _ => 2,
    })
}

fn retain_prepaid_deadline(prior: &Value, key: &str, org: &str, resource: &mut Value) {
    if crate::snapshot::complete_grants(resource) {
        return;
    }
    if credit_wallet(prior, key).is_none_or(|wallet| wallet == org) {
        crate::snapshot::retain_deadline(&prior["resources"][key], resource);
    }
    if resource["expires_at"].is_number() {
        resource["amount_at_risk_verified"] = json!(false);
    }
    if let Some(fields) = resource.as_object_mut() {
        fields.remove("credit_parts");
    }
}

fn prepaid(body: &Value, label: &str, now: i64) -> Option<Value> {
    let container = if body["prepaid"].is_object() {
        &body["prepaid"]
    } else {
        body
    };
    let tranches: Vec<&Value> = ["tranches", "promo_tranches"]
        .iter()
        .flat_map(|key| container[*key].as_array().into_iter().flatten())
        .collect();
    let entries: Vec<&Value> = ["credits", "grants", "items", "balances"]
        .iter()
        .find_map(|key| container[*key].as_array())
        .map_or_default(|rows| rows.iter().collect());
    let amount_of = |value: &Value| {
        let inner = if value["amount"].is_object() {
            &value["amount"]
        } else {
            value
        };
        [
            "remaining_amount_minor_units",
            "remaining_minor",
            "balance_minor",
            "amount_minor",
            "total_minor",
        ]
        .iter()
        .find_map(|key| json_number(&inner[*key]))
        .or_else(|| {
            if value["amount"].is_number() {
                json_number(&value["amount"])
            } else {
                None
            }
        })
    };
    let currency = container["currency"]
        .as_str()
        .or_else(|| container["balance"]["currency"].as_str())
        .or_else(|| {
            tranches.iter().chain(entries.iter()).find_map(|entry| {
                entry["currency"]
                    .as_str()
                    .or_else(|| entry["amount"]["currency"].as_str())
            })
        })?
        .to_ascii_lowercase();
    let exponent = currency_exponent(&currency)?;
    let total = if container["amount"].is_number() || container["amount"].is_string() {
        json_number(&container["amount"])
    } else if !tranches.is_empty() {
        tranches.iter().try_fold(0.0_f64, |sum, entry| {
            Some(sum + json_number(&entry["remaining_amount_minor_units"])?)
        })
    } else {
        None
    }
    .or_else(|| amount_of(container))
    .or_else(|| amount_of(&container["balance"]))
    .or_else(|| {
        entries
            .iter()
            .try_fold(0.0_f64, |sum, entry| Some(sum + amount_of(entry)?))
            .filter(|_| !entries.is_empty())
    })?;
    if !total.is_finite() || total < 0.0 {
        return None;
    }
    let rows = if tranches.is_empty() {
        &entries
    } else {
        &tranches
    };
    let mut earliest = ["next_expires_at", "expires_at", "expiry_at", "expiresAt"]
        .iter()
        .find_map(|key| json_epoch(&container[*key]));
    let mut parts = BTreeMap::<(i64, bool), f64>::new();
    for row in rows {
        let same_currency = row["currency"]
            .as_str()
            .or_else(|| row["amount"]["currency"].as_str())
            .is_none_or(|unit| unit.eq_ignore_ascii_case(&currency));
        if !same_currency {
            continue;
        }
        let amount = if tranches.is_empty() {
            amount_of(row)
        } else {
            json_number(&row["remaining_amount_minor_units"])
        };
        let Some(at) = ["expires_at", "expiry_at", "expiresAt", "ends_at"]
            .iter()
            .find_map(|key| json_epoch(&row[*key]))
        else {
            continue;
        };
        if amount.is_none_or(|amount| amount > 0.0) && at > now {
            earliest = Some(
                earliest
                    .filter(|old| *old > now)
                    .map_or(at, |old| old.min(at)),
            );
        }
        if let Some(amount) = amount.filter(|amount| *amount > 0.0) {
            let subscription = row["program_id"] == "subscription_api_credit";
            *parts.entry((at, subscription)).or_default() += amount;
        }
    }
    let mut resource = json!({"kind":"balance","label":label,"unit":currency,"exponent":exponent,"available":total});
    if let Some(earliest) = earliest {
        resource["expires_at"] = json!(earliest);
    }
    if !rows.is_empty() {
        resource["credit_parts"] = json!(
            parts
                .into_iter()
                .map(|((at, subscription), amount)| {
                    json!({"available": amount, "expires_at": at, "subscription": subscription})
                })
                .collect::<Vec<_>>()
        );
    }
    if let Some(credit) = subscription_tranche(&tranches, &currency, now) {
        resource["subscription_api_credit"] = credit;
    }
    Some(resource)
}

fn subscription_tranche(tranches: &[&Value], currency: &str, now: i64) -> Option<Value> {
    let grants: Vec<_> = tranches
        .iter()
        .copied()
        .filter(|row| row["program_id"] == "subscription_api_credit")
        .collect();
    let mut current = grants
        .iter()
        .copied()
        .filter(|row| json_epoch(&row["expires_at"]).is_some_and(|at| at > now));
    let grant = match current.next() {
        Some(grant) if current.next().is_none() => grant,
        None if grants.len() == 1 => grants[0],
        _ => return None,
    };
    let mut credit = json!({});
    if currency == "usd"
        && grant["currency"]
            .as_str()
            .is_none_or(|unit| unit.eq_ignore_ascii_case("usd"))
        && let Some(amount) =
            json_integer(&grant["remaining_amount_minor_units"]).filter(|n| *n >= 0)
    {
        credit["remaining_minor"] = json!(amount);
    }
    if let Some(at) = json_epoch(&grant["expires_at"]) {
        credit["expires_at"] = json!(at);
    }
    let other = tranches
        .iter()
        .filter(|row| row["program_id"] != "subscription_api_credit")
        .filter(|row| json_number(&row["remaining_amount_minor_units"]).is_some_and(|n| n > 0.0))
        .filter_map(|row| json_epoch(&row["expires_at"]))
        .min();
    if let Some(at) = other {
        credit["other_expires_at"] = json!(at);
    }
    Some(credit)
}

fn is_prepaid_key(key: &str) -> bool {
    key == "prepaidCredits" || key.starts_with("prepaidCredits/")
}

fn prepaid_fetched_at(resource: &Value, snapshot: &Value) -> Option<i64> {
    resource["fetched_at"]
        .as_i64()
        .or_else(|| resource["captured_at"].as_i64())
        .or_else(|| snapshot["prepaidReadAt"].as_i64())
}

pub(crate) const BILLING_GUIDANCE: &str = "not known, look at claude.ai Settings > Billing";

#[derive(Debug, serde::Serialize)]
pub(crate) struct SubscriptionCredit<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) monthly_usd: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) linked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) remaining_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fetched_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) guidance: Option<&'static str>,
    #[serde(skip)]
    pub(crate) source: Option<&'a str>,
}

pub(crate) fn subscription_credit(snapshot: &Value) -> Option<SubscriptionCredit<'_>> {
    let plan = snapshot["plan"].as_str()?.split_whitespace().next()?;
    let monthly_usd = match plan {
        "Max" => Some(100),
        "Ultra" => Some(200),
        "Team" => None,
        _ => return None,
    };
    let mut grants = snapshot["resources"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, resource)| {
            is_prepaid_key(key) && resource["subscription_api_credit"].is_object()
        });
    let grant = grants.next().filter(|_| grants.next().is_none());
    let source = grant.map(|(key, _)| key.as_str());
    let resource = grant.map(|(_, resource)| resource);
    let credit = resource.map(|r| &r["subscription_api_credit"]);
    let remaining_minor = credit
        .and_then(|c| c["remaining_minor"].as_i64())
        .filter(|n| *n >= 0);
    let expires_at = credit.and_then(|c| c["expires_at"].as_i64());
    let guidance = (remaining_minor.is_none() || expires_at.is_none()).then_some(BILLING_GUIDANCE);
    Some(SubscriptionCredit {
        monthly_usd,
        linked: source.map(|_| true),
        remaining_usd: remaining_minor.map(|n| n as f64 / 100.0),
        expires_at,
        fetched_at: resource.and_then(|r| prepaid_fetched_at(r, snapshot)),
        guidance,
        source,
    })
}

pub(crate) fn credit_wallet<'a>(snapshot: &'a Value, key: &'a str) -> Option<&'a str> {
    let org = if key == "prepaidCredits" {
        snapshot["prepaidPrimary"].as_str()
    } else {
        key.strip_prefix("prepaidCredits/")
    }?;
    uuid::Uuid::parse_str(org).ok().map(|_| org)
}

pub(crate) fn expiring_credit_resources(
    snapshot: &Value,
    provider: UsageProvider,
) -> Cow<'_, Value> {
    let mut projected = Cow::Borrowed(snapshot);
    for (key, resource) in snapshot["resources"].as_object().into_iter().flatten() {
        let prepaid = provider == UsageProvider::Claude && is_prepaid_key(key);
        if !prepaid && !matches!(key.as_str(), "platformCredits" | "cloudCredits") {
            continue;
        }
        let mut row = resource.clone();
        if prepaid {
            if let Some(wallet) = credit_wallet(snapshot, key) {
                row["credit_wallet"] = json!(wallet);
            }
            if row["fetched_at"].is_null()
                && let Some(at) = prepaid_fetched_at(resource, snapshot)
            {
                row["fetched_at"] = json!(at);
            }
        }
        let observed = row["captured_at"]
            .as_i64()
            .or_else(|| row["fetched_at"].as_i64())
            .or_else(|| snapshot["captured_at"].as_i64());
        let mut dated = BTreeMap::<i64, f64>::new();
        let mut complete = resource["amount_at_risk_verified"] != false
            && (prepaid || snapshot["grants_verified"] != false);
        let mut expired = Vec::new();
        if let Some(parts) = resource["credit_parts"].as_array() {
            for part in parts {
                let Some(at) = part["expires_at"].as_i64() else {
                    complete = false;
                    continue;
                };
                let Some(amount) = json_number(&part["available"]).filter(|amount| *amount > 0.0)
                else {
                    complete = false;
                    continue;
                };
                *dated.entry(at).or_default() += amount;
            }
        } else if prepaid && resource["subscription_api_credit"].is_object() {
            let grant = &resource["subscription_api_credit"];
            if let (Some(at), Some(amount)) = (
                grant["expires_at"].as_i64(),
                grant["remaining_minor"].as_f64(),
            ) && amount > 0.0
                && resource["unit"] == "usd"
                && resource["exponent"] == 2
            {
                dated.insert(at, amount);
            }
        } else if resource["amount_at_risk_verified"] != false {
            if row != *resource {
                projected.to_mut()["resources"][key] = row;
            }
            continue;
        }
        let earliest = resource["expires_at"]
            .as_i64()
            .into_iter()
            .chain(resource["subscription_api_credit"]["expires_at"].as_i64())
            .chain(dated.keys().copied())
            .min();
        let mut parts = Vec::new();
        let mut sum = 0.0;
        for (at, amount) in dated {
            let part = json!({"expires_at":at,"available":amount});
            if observed.is_some_and(|stamp| at <= stamp) {
                expired.push(part);
            } else {
                sum += amount;
                parts.push(part);
            }
        }
        let verified =
            complete && !parts.is_empty() && json_number(&resource["available"]) == Some(sum);
        if let Some(fields) = row.as_object_mut() {
            fields.remove("credit_parts");
            fields.remove("credit_parts_observed_at");
        }
        if verified {
            row["expires_at"] = parts[0]["expires_at"].clone();
            row["credit_parts"] = json!(parts);
            if !expired.is_empty() {
                row["expired_parts"] = json!(expired);
            }
        } else if let Some(at) = earliest {
            row["expires_at"] = json!(at);
            row["amount_at_risk_verified"] = json!(false);
        }
        projected.to_mut()["resources"][key] = row;
    }
    projected
}

pub(crate) fn loss_resources(resource: &Value) -> impl Iterator<Item = Cow<'_, Value>> {
    let parts = resource["credit_parts"].as_array();
    let mut base = resource.clone();
    if let Some(fields) = base.as_object_mut() {
        fields.remove("credit_parts");
        fields.remove("expired_parts");
    }
    let whole = parts.is_none().then_some(Cow::Borrowed(resource));
    whole.into_iter().chain(
        parts
            .into_iter()
            .flatten()
            .chain(resource["expired_parts"].as_array().into_iter().flatten())
            .map(move |part| {
                let mut loss = base.clone();
                loss["available"] = part["available"].clone();
                loss["expires_at"] = part["expires_at"].clone();
                Cow::Owned(loss)
            }),
    )
}

fn plan(org: &Value) -> Option<String> {
    let raw = org["organization_type"]
        .as_str()?
        .trim()
        .trim_start_matches("claude_");
    if raw.is_empty() {
        return None;
    }
    let base = super::title(raw, ' ');
    let tier = org["rate_limit_tier"].as_str().unwrap_or_default();
    if base == "Ultra" || (base == "Max" && (tier.contains("ultra") || tier.contains("20x"))) {
        return Some("Ultra".into());
    }
    if base != "Max"
        && let Some(multiplier) = tier
            .split(|c: char| !(c.is_ascii_digit() || c == 'x'))
            .find(|s| {
                s.strip_suffix('x')
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
    {
        return Some(format!("{base} {multiplier}"));
    }
    Some(base)
}

fn lists_grants(block: &Value) -> bool {
    match block["eligible"].as_bool() {
        Some(true) => block["grants"].is_array(),
        Some(false) => block["grants"].as_array().is_none_or(Vec::is_empty),
        None => false,
    }
}

pub(crate) fn inventory(block: &Value) -> Option<(Vec<Value>, Value)> {
    let obj = block.as_object()?;
    let mut rows = Vec::new();
    if block["eligible"] == true {
        for grant in obj
            .get("grants")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = grant["id"].as_str().filter(|s| !s.is_empty())?;
            let remaining = json_number(&grant["resets_left"])?.floor().max(0.0);
            if remaining < 1.0 {
                continue;
            }
            let clears: Vec<_> = grant["clears"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let kind = if grant["gives_back_weekly"] == true {
                "fable"
            } else {
                match grant["type"].as_str() {
                    Some(kind @ ("session" | "weekly" | "full")) => kind,
                    _ => match (
                        clears.contains(&"five_hour"),
                        clears.iter().any(|s| *s != "five_hour"),
                    ) {
                        (true, false) => "session",
                        (false, true) => "weekly",
                        _ => "full",
                    },
                }
            };
            let mut row = json!({"id":id,"kind":kind,"remaining":u64::try_from(remaining as i64).ok()?,"usable":grant_usable(grant),"clears":clears,"givesBackWeekly":grant["gives_back_weekly"]==true});
            if let Some(t) = json_epoch(&grant["ends_at"]) {
                row["expiresAt"] = json!(t);
            }
            rows.push(row);
        }
    }
    Some((
        rows,
        block["next_grant_id"]
            .as_str()
            .map_or(Value::Null, Value::from),
    ))
}
