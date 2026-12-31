// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use crate::{
    Balance, Consumption, ExtraUsageCap, KeyType, Number, ProviderId, Quota, Reading, Resource,
    Status, UnixSeconds,
};

const STARTS_ON_FIRST_USE: &[(&str, &str)] = &[
    ("claude", "session"),
    ("antigravity", "gemini-5h"),
    ("antigravity", "3p-5h"),
    ("muse", "session"),
    ("opencode", "session"),
];

const PERCENT: f64 = 100.0;
const MAX_EXPONENT: usize = 18;
const MAX_EXACT_F64_INTEGER: f64 = 9_007_199_254_740_992.0;
const PREPAID_PREFIX: &str = "prepaidCredits/";

const KNOWN: &[(&str, &str)] = &[
    ("session", "Session"),
    ("weekly", "Weekly"),
    ("monthly", "Monthly"),
    ("sonnet", "Sonnet"),
    ("fable", "Fable"),
    ("spark", "Spark"),
    ("sparkWeekly", "Spark Weekly"),
    ("creditLimit", "Credit Limit"),
    ("general/interval", "General 5h"),
    ("general/weekly", "General weekly"),
    ("gemini-5h", "Gemini 5h"),
    ("gemini-weekly", "Gemini Weekly"),
    ("gemini-argon-wtu-weekly", "Argon Weekly"),
    ("3p-5h", "Other 5h"),
    ("3p-weekly", "Other Weekly"),
    ("tokenPlan", "Token Plan"),
    ("unlimited", "Unlimited refill"),
    ("window", "Unlimited refill"),
    ("freeRequests", "Free Requests"),
    ("webSearches", "Web Searches"),
    ("extraUsage", "Extra usage spent"),
    ("balance", "Balance"),
    ("keyLimit", "Key Limit"),
    ("budget", "Budget"),
    ("credits", "Credits"),
    ("prepaidCredits", "Prepaid credits"),
    ("platformCredits", "Platform credits"),
    ("cloudCredits", "Cloud credits"),
    ("freeTrial", "Free trial"),
    ("rateLimitResets", "Rate Limit Resets"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meter {
    pub used: f64,
    pub limit: f64,
    pub fraction_used: f64,
    pub stale: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoneyText {
    pub amount: String,
    pub currency: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraUsageCapText {
    pub label: &'static str,
    pub value: MoneyText,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyTypeText {
    pub label: &'static str,
    pub value: &'static str,
}

struct Shape<'a> {
    used: Option<&'a Number>,
    limit: Option<&'a Number>,
    utilization: Option<f64>,
    remaining_percent: Option<f64>,
    remaining_fraction: Option<f64>,
    boost_permille: Option<i64>,
    status: Option<&'a Status>,
    rolled_over: bool,
}

macro_rules! shape_of {
    ($($measure:ty),+) => {$(
        impl<'a> From<&'a $measure> for Shape<'a> {
            fn from(measure: &'a $measure) -> Self {
                Self {
                    used: measure.used.as_ref(),
                    limit: measure.limit.as_ref(),
                    utilization: measure.utilization,
                    remaining_percent: measure.remaining_percent,
                    remaining_fraction: measure.remaining_fraction,
                    boost_permille: measure.boost_permille,
                    status: measure.status.as_ref(),
                    rolled_over: measure.rolled_over,
                }
            }
        }
    )+};
}

shape_of!(Consumption, Quota);

fn percent_meter(used: f64) -> Meter {
    Meter {
        used,
        limit: PERCENT,
        fraction_used: (used / PERCENT).clamp(0.0, 1.0),
        stale: false,
    }
}

fn finite_percent_meter(used: f64) -> Option<Meter> {
    used.is_finite().then(|| percent_meter(used))
}

fn measured(shape: &Shape<'_>) -> Option<Meter> {
    if shape.boost_permille.is_some_and(|boost| boost != 1000)
        && let Some(meter) = shape
            .remaining_percent
            .and_then(|remaining| finite_percent_meter(PERCENT - remaining))
    {
        return Some(meter);
    }
    if let (Some(used), Some(limit)) = (shape.used, shape.limit)
        && used.value.is_finite()
        && limit.value.is_finite()
        && limit.value > 0.0
    {
        return Some(Meter {
            used: used.value,
            limit: limit.value,
            fraction_used: (used.value / limit.value).clamp(0.0, 1.0),
            stale: false,
        });
    }
    shape
        .utilization
        .and_then(|fraction| finite_percent_meter(fraction * PERCENT))
        .or_else(|| {
            shape
                .remaining_percent
                .and_then(|remaining| finite_percent_meter(PERCENT - remaining))
        })
        .or_else(|| {
            shape
                .remaining_fraction
                .and_then(|remaining| finite_percent_meter((1.0 - remaining) * PERCENT))
        })
}

fn shaped(shape: &Shape<'_>) -> Option<Meter> {
    match shape.status {
        Some(Status::Unlimited | Status::NotInPlan | Status::Unreported) => None,
        _ if shape.rolled_over => Some(Meter {
            used: 0.0,
            fraction_used: 0.0,
            stale: true,
            ..measured(shape).unwrap_or_else(|| percent_meter(0.0))
        }),
        Some(Status::Exhausted) => {
            let base = measured(shape).unwrap_or_else(|| percent_meter(0.0));
            Some(Meter {
                used: base.limit,
                limit: base.limit,
                fraction_used: 1.0,
                stale: false,
            })
        }
        _ => measured(shape),
    }
}

#[must_use]
pub fn meter(reading: &Reading) -> Option<Meter> {
    match reading {
        Reading::Consumption(measure) => shaped(&Shape::from(measure)),
        Reading::Quota(measure) => shaped(&Shape::from(measure)),
        Reading::Balance(_) | Reading::Amount(_) | Reading::Offer(_) | Reading::Unknown { .. } => {
            None
        }
    }
}

fn humanise(key: &str) -> String {
    let mut words = String::with_capacity(key.len() + 4);
    let mut previous: Option<char> = None;
    for c in key.chars() {
        if matches!(c, '/' | '-' | '_') {
            if !words.is_empty() && !words.ends_with(' ') {
                words.push(' ');
            }
        } else {
            if c.is_uppercase() && previous.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit())
            {
                words.push(' ');
            }
            words.extend(c.to_lowercase());
        }
        previous = Some(c);
    }
    let mut chars = words.trim().chars();
    chars
        .next()
        .map_or_default(|first| first.to_uppercase().chain(chars).collect())
}

fn is_org_prepaid(key: &str) -> bool {
    key.strip_prefix(PREPAID_PREFIX)
        .is_some_and(|id| !id.is_empty())
}

fn collision_base(key: &str) -> &str {
    key.rsplit_once('-')
        .filter(|(_, suffix)| {
            !suffix.starts_with(['+', '0']) && suffix.parse::<u32>().is_ok_and(|suffix| suffix >= 2)
        })
        .map_or(key, |(base, _)| base)
}

#[must_use]
pub fn title(_provider: &ProviderId, key: &str) -> String {
    let base = collision_base(key);
    if is_org_prepaid(base) {
        return "Prepaid credits (organization)".to_owned();
    }
    KNOWN
        .iter()
        .find(|(known, _)| *known == base)
        .map_or_else(|| humanise(base), |(_, title)| (*title).to_owned())
}

#[must_use]
pub fn resource_title(provider: &ProviderId, resource: &Resource) -> String {
    resource
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map_or_else(|| title(provider, &resource.key), str::to_owned)
}

#[must_use]
pub fn starts_on_first_use(provider: &ProviderId, key: &str) -> bool {
    STARTS_ON_FIRST_USE.contains(&(provider.as_str(), key))
}

#[must_use]
pub fn visible_reset(
    provider: &ProviderId,
    key: &str,
    reading: &Reading,
    now: UnixSeconds,
) -> Option<UnixSeconds> {
    let (resets_at, status) = match reading {
        Reading::Consumption(measure) => (measure.resets_at, measure.status.as_ref()),
        Reading::Quota(measure) => (measure.resets_at, measure.status.as_ref()),
        Reading::Balance(_) | Reading::Amount(_) | Reading::Offer(_) | Reading::Unknown { .. } => {
            (None, None)
        }
    };
    let resets_at = resets_at.filter(|at| at.get() > 0)?;
    if matches!(
        status,
        Some(Status::Unlimited | Status::NotInPlan | Status::Unreported)
    ) {
        return None;
    }
    let idle = provider.as_str() == "antigravity"
        && matches!(key, "gemini-5h" | "3p-5h")
        && resets_at > now
        && meter(reading).is_some_and(|m| !m.stale && m.used <= 0.0);
    (!idle).then_some(resets_at)
}

#[must_use]
pub fn is_fresh_session_window(
    provider: &ProviderId,
    key: &str,
    reading: &Reading,
    now: UnixSeconds,
) -> bool {
    starts_on_first_use(provider, key)
        && meter(reading).is_some_and(|m| !m.stale && m.used <= 0.0)
        && visible_reset(provider, key, reading, now).is_none()
}

#[must_use]
pub fn resource_order(_provider: &ProviderId, key: &str) -> (u16, String) {
    let base = collision_base(key);
    let family = if is_org_prepaid(base) {
        "prepaidCredits"
    } else {
        base
    };
    let rank = KNOWN
        .iter()
        .position(|(known, _)| *known == family)
        .and_then(|position| u16::try_from(position).ok())
        .unwrap_or(u16::MAX);
    (rank, key.to_owned())
}

fn minor_units(amount: &Number) -> Option<String> {
    let text = match &amount.exact {
        Some(exact) => {
            let trimmed = exact.trim();
            let whole = match trimmed.split_once('.') {
                Some((whole, fraction))
                    if !fraction.is_empty() && fraction.bytes().all(|b| b == b'0') =>
                {
                    whole
                }
                Some(_) => return None,
                None => trimmed,
            };
            whole.to_owned()
        }
        None if amount.value.is_finite()
            && amount.value.fract() == 0.0
            && amount.value.abs() < MAX_EXACT_F64_INTEGER =>
        {
            format!("{:.0}", amount.value)
        }
        None => return None,
    };
    let digits = text.strip_prefix(['-', '+']).unwrap_or(&text);
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(text)
}

fn currency_code(candidate: Option<&String>) -> Option<String> {
    candidate
        .map(String::as_str)
        .filter(|code| code.len() == 3 && code.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(str::to_ascii_uppercase)
}

#[must_use]
pub fn balance_text(balance: &Balance) -> Option<MoneyText> {
    let decimals = usize::try_from(balance.exponent?)
        .ok()
        .filter(|decimals| *decimals <= MAX_EXPONENT)?;
    let text = minor_units(balance.available.as_ref()?)?;
    let negative = text.starts_with('-');
    let digits = text.trim_start_matches(['-', '+']).trim_start_matches('0');
    let padded = format!("{digits:0>width$}", width = decimals + 1);
    let (whole, fraction) = padded.split_at(padded.len() - decimals);
    let sign = if negative && padded.bytes().any(|b| b != b'0') {
        "-"
    } else {
        ""
    };
    let amount = if decimals == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    };
    let currency = match &balance.currency {
        Some(code) => currency_code(Some(code)),
        None => currency_code(balance.unit.as_ref()),
    };
    Some(MoneyText { amount, currency })
}

#[must_use]
pub fn extra_usage_cap_text(cap: &ExtraUsageCap) -> Option<ExtraUsageCapText> {
    if !cap.limit.is_finite() || cap.limit < 0.0 {
        return None;
    }
    let currency = currency_code(Some(&cap.unit));
    let amount = if currency.is_some() {
        let cents = (cap.limit * 100.0).round();
        if !cents.is_finite() {
            return None;
        }
        if (cents % 100.0).abs() < 0.5 {
            let whole = (cents / 100.0).round();
            if whole == 0.0 {
                "0".to_owned()
            } else {
                format!("{whole:.0}")
            }
        } else {
            format!("{:.2}", cents / 100.0)
        }
    } else if (cap.limit - cap.limit.round()).abs() < 1e-9 {
        let whole = cap.limit.round();
        if whole == 0.0 {
            "0".to_owned()
        } else {
            format!("{whole:.0}")
        }
    } else {
        let formatted = format!("{:.2}", cap.limit);
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    };
    Some(ExtraUsageCapText {
        label: "Pay-as-you-go cap",
        value: MoneyText { amount, currency },
    })
}

#[must_use]
pub fn key_type_text(key_type: &KeyType) -> Option<KeyTypeText> {
    let value = match key_type {
        KeyType::Management => "Management",
        KeyType::Standard => "Standard",
        KeyType::Unknown(_) => return None,
    };
    Some(KeyTypeText {
        label: "Key type",
        value,
    })
}
