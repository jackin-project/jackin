// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage_provider_core::Decimal;
use serde_json::Value;
use time::{Date, OffsetDateTime, UtcOffset};
use unicode_width::UnicodeWidthStr;

use super::model::{
    AccountQuota, Currency, Fact, MatchedLocalProfile, ProviderGroup, Unit, UsedFraction,
};
use super::render::{Cell, Line, Span, Tone};
use crate::accounts::UsageProvider;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction};

pub const BAR_CELLS: usize = 8;

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const SCALES: [(f64, &str); 4] = [(1e3, "K"), (1e6, "M"), (1e9, "B"), (1e12, "T")];
const COMPACT_FROM: f64 = 100_000.0;
const NEARBY_DAYS: i64 = 7;
pub(super) const DAY: i64 = 86_400;
const BOUNDARY: f64 = 1e-9;
const SEPARATOR: &str = " · ";
const MIN_HANG: usize = 2;

pub fn percent(used: UsedFraction) -> String {
    let points = used.percent();
    if points <= BOUNDARY {
        "0%".to_owned()
    } else if points < 1.0 - BOUNDARY {
        "<1%".to_owned()
    } else if points > 99.0 + BOUNDARY && points < 100.0 - BOUNDARY {
        ">99%".to_owned()
    } else {
        format!("{}%", used.rounded())
    }
}

pub fn exact_percent(used: UsedFraction) -> String {
    let points = used.percent();
    if points < 0.005 {
        "exact <0.01%".to_owned()
    } else if points > 99.995 {
        "exact >99.99%".to_owned()
    } else {
        format!("exact {points:.2}%")
    }
}

pub fn bar_cells(used: UsedFraction) -> usize {
    let value = used.get();
    if value <= 0.0 {
        return 0;
    }
    if value >= 1.0 {
        return BAR_CELLS;
    }
    let nearest = (0..=8u8)
        .find(|cells| value * 8.0 < f64::from(*cells) + 0.5)
        .unwrap_or(8);
    usize::from(nearest).clamp(1, BAR_CELLS - 1)
}

pub fn bar(used: UsedFraction) -> (String, String) {
    let filled = bar_cells(used);
    ("█".repeat(filled), "░".repeat(BAR_CELLS - filled))
}

pub fn track() -> String {
    "╌".repeat(BAR_CELLS)
}

pub fn tone_for(used: UsedFraction, warn_at: UsedFraction, critical_at: UsedFraction) -> Tone {
    if used.at_least(critical_at) {
        Tone::Crit
    } else if used.at_least(warn_at) {
        Tone::Warn
    } else {
        Tone::Ok
    }
}

fn group(digits: &str) -> String {
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn tiny(value: f64) -> Option<String> {
    if value == 0.0 || value.abs() >= 0.005 {
        return None;
    }
    let fixed = format!("{:.6}", value.abs());
    let trimmed = fixed.trim_end_matches('0');
    let sign = if value < 0.0 { "-" } else { "" };
    Some(if trimmed == "0." {
        format!("{sign}<0.000001")
    } else {
        format!("{sign}{trimmed}")
    })
}

fn decimal(value: f64, keep_cents: bool) -> String {
    if let Some(text) = tiny(value) {
        return text;
    }
    let fixed = format!("{:.2}", value.abs());
    let (whole, cents) = fixed.split_once('.').unwrap_or((fixed.as_str(), "00"));
    let sign = if value < 0.0 && fixed != "0.00" {
        "-"
    } else {
        ""
    };
    let cents = if keep_cents {
        cents
    } else {
        cents.trim_end_matches('0')
    };
    if cents == "00" || cents.is_empty() {
        format!("{sign}{}", group(whole))
    } else {
        format!("{sign}{}.{cents}", group(whole))
    }
}

fn significant(scaled: f64) -> String {
    let rounded = (scaled * 100.0).round() / 100.0;
    let places = if rounded >= 100.0 {
        0
    } else if rounded >= 10.0 {
        1
    } else {
        2
    };
    let text = format!("{scaled:.places$}");
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

fn compact(value: f64) -> String {
    let magnitude = value.abs();
    let mut index = SCALES
        .iter()
        .rposition(|(scale, _)| magnitude >= *scale)
        .unwrap_or(0);
    let mut text = significant(magnitude / SCALES[index].0);
    while index + 1 < SCALES.len() && text.parse::<f64>().is_ok_and(|n| n >= 1000.0) {
        index += 1;
        text = significant(magnitude / SCALES[index].0);
    }
    let sign = if value < 0.0 { "-" } else { "" };
    format!("{sign}{text}{}", SCALES[index].1)
}

pub fn number(value: f64) -> String {
    if value.abs() < COMPACT_FROM {
        decimal(value, false)
    } else {
        compact(value)
    }
}

pub fn money(value: f64, currency: Currency) -> String {
    format!("{} {}", decimal(value, true), currency.as_str())
}

fn credits_minor(value: &Value) -> Option<i64> {
    let exact = match value {
        Value::String(text) => Decimal::parse_text(text).ok()?,
        Value::Number(number) => Decimal::parse_number(&number.to_string()).ok()?,
        _ => return None,
    };
    exact.rounded_i64(2)
}

pub fn credits_amount(value: &Value, currency: Option<&str>) -> Option<String> {
    let minor = credits_minor(value)?;
    let currency = currency.and_then(Currency::new).unwrap_or(Currency::USD);
    Some(format!(
        "{} {}",
        crate::credits::format_minor(minor),
        currency.as_str()
    ))
}

fn unit_word(unit: Unit) -> Option<&'static str> {
    match unit {
        Unit::Credits => Some("credits"),
        Unit::Tokens => Some("tokens"),
        Unit::Requests => Some("requests"),
        Unit::Searches => Some("searches"),
        Unit::Cents => Some("cents"),
        Unit::Monetary => Some("monetary units"),
        Unit::Money(_) => None,
    }
}

pub fn amount(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Money(currency) => money(value, currency),
        _ => format!("{} {}", number(value), unit_word(unit).unwrap_or_default()),
    }
}

pub fn quantity(used: f64, limit: f64, unit: Unit) -> String {
    let left = (limit - used).max(0.0);
    match unit {
        Unit::Money(currency) => format!(
            "{} of {} used · {} left",
            number(used),
            money(limit, currency),
            money(left, currency)
        ),
        _ => format!(
            "{} of {} {} used · {} left",
            number(used),
            number(limit),
            unit_word(unit).unwrap_or_default(),
            number(left)
        ),
    }
}

pub fn rel(seconds: i64) -> String {
    let seconds = seconds.unsigned_abs();
    if seconds < 60 {
        return "<1m".to_owned();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours}h {}m", minutes % 60);
    }
    let days = hours / 24;
    if days >= 30 {
        format!("{days}d")
    } else {
        format!("{days}d {}h", hours % 24)
    }
}

fn local(at: Timestamp, utc_offset_secs: i32) -> Option<OffsetDateTime> {
    let utc = OffsetDateTime::from_unix_timestamp(at.0).ok()?;
    let offset = UtcOffset::from_whole_seconds(utc_offset_secs).ok()?;
    utc.checked_to_offset(offset)
}

fn day_name(at: OffsetDateTime) -> &'static str {
    DAYS.get(usize::from(at.weekday().number_days_from_monday()))
        .copied()
        .unwrap_or_default()
}

fn month_name(date: Date) -> &'static str {
    MONTHS
        .get(usize::from(u8::from(date.month())).saturating_sub(1))
        .copied()
        .unwrap_or_default()
}

fn hours_minutes(at: OffsetDateTime) -> String {
    format!("{:02}:{:02}", at.hour(), at.minute())
}

pub fn clock(at: Timestamp, now: Timestamp, utc_offset_secs: i32) -> String {
    let (Some(then), Some(today)) = (local(at, utc_offset_secs), local(now, utc_offset_secs))
    else {
        return at.rfc3339();
    };
    let days = (then.date() - today.date()).whole_days();
    let time = hours_minutes(then);
    if days == 0 {
        time
    } else if days.abs() < NEARBY_DAYS {
        format!("{} {time}", day_name(then))
    } else if then.year() == today.year() {
        format!("{} {} {time}", then.day(), month_name(then.date()))
    } else {
        format!("{} {} {}", then.day(), month_name(then.date()), then.year())
    }
}

pub fn date(at: Timestamp, now: Timestamp, utc_offset_secs: i32) -> String {
    let (Some(then), Some(today)) = (local(at, utc_offset_secs), local(now, utc_offset_secs))
    else {
        return at.rfc3339();
    };
    if then.year() == today.year() {
        format!("{} {}", then.day(), month_name(then.date()))
    } else {
        format!("{} {} {}", then.day(), month_name(then.date()), then.year())
    }
}

pub(super) fn deadline_date(at: Timestamp, now: Timestamp, utc_offset_secs: i32) -> String {
    let (Some(then), Some(today)) = (local(at, utc_offset_secs), local(now, utc_offset_secs))
    else {
        return at.rfc3339();
    };
    match (then.date() - today.date()).whole_days() {
        0 => format!("Today {}", hours_minutes(then)),
        days if (1..NEARBY_DAYS).contains(&days) && then.year() == today.year() => {
            format!("{} {}", day_name(then), hours_minutes(then))
        }
        _ => date(at, now, utc_offset_secs),
    }
}

pub(super) fn deadline_tone(seconds: i64) -> Tone {
    if seconds <= DAY {
        Tone::Crit
    } else if seconds <= 3 * DAY {
        Tone::Warn
    } else {
        deadline_date_tone(seconds)
    }
}

pub(super) fn deadline_date_tone(seconds: i64) -> Tone {
    if seconds > 14 * DAY {
        Tone::Dim
    } else {
        Tone::Plain
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeadlineKind {
    Meter,
    Balance,
    Reset { queued: bool },
    Attention,
}

pub(super) fn deadline_cells(
    at: Option<Timestamp>,
    now: Timestamp,
    utc_offset_secs: i32,
    kind: DeadlineKind,
) -> (Cell, Cell) {
    let Some(at) = at else {
        let date = match kind {
            DeadlineKind::Meter => "not reported",
            DeadlineKind::Balance | DeadlineKind::Reset { .. } => "no expiry",
            DeadlineKind::Attention => "-",
        };
        return (Cell::styled("-", Tone::Dim), Cell::styled(date, Tone::Dim));
    };
    if at <= now {
        let date = deadline_date(at, now, utc_offset_secs);
        return match kind {
            DeadlineKind::Balance => (
                Cell::styled("expired", Tone::Crit),
                Cell::styled(date, Tone::Crit),
            ),
            DeadlineKind::Attention => (
                Cell::styled("now", Tone::Crit),
                Cell::styled(date, Tone::Crit),
            ),
            DeadlineKind::Meter => (Cell::styled("-", Tone::Dim), Cell::styled(date, Tone::Dim)),
            DeadlineKind::Reset { .. } => (
                Cell::styled("expired", Tone::Dim),
                Cell::styled(date, Tone::Dim),
            ),
        };
    }
    let seconds = at.0.saturating_sub(now.0);
    let in_text = rel(seconds);
    let date_text = deadline_date(at, now, utc_offset_secs);
    let (in_tone, date_tone) = match kind {
        DeadlineKind::Reset { queued: true } => (Tone::Dim, Tone::Dim),
        DeadlineKind::Balance => {
            let tone = if seconds <= DAY {
                Tone::Crit
            } else if seconds <= 14 * DAY {
                Tone::Warn
            } else {
                Tone::Dim
            };
            (tone, tone)
        }
        DeadlineKind::Meter | DeadlineKind::Reset { queued: false } | DeadlineKind::Attention => {
            (deadline_tone(seconds), deadline_date_tone(seconds))
        }
    };
    (
        Cell::styled(in_text, in_tone),
        Cell::styled(date_text, date_tone),
    )
}

pub fn full_date(at: Timestamp, now: Timestamp, utc_offset_secs: i32, with_year: bool) -> String {
    let (Some(then), Some(today)) = (local(at, utc_offset_secs), local(now, utc_offset_secs))
    else {
        return at.rfc3339();
    };
    let year = if with_year || then.year() != today.year() {
        format!(" {}", then.year())
    } else {
        String::new()
    };
    format!(
        "{} {} {}{year} {}",
        day_name(then),
        then.day(),
        month_name(then.date()),
        hours_minutes(then)
    )
}

pub fn offset_label(utc_offset_secs: i32) -> String {
    if utc_offset_secs == 0 {
        return "UTC".to_owned();
    }
    let sign = if utc_offset_secs < 0 { '-' } else { '+' };
    let total = utc_offset_secs.unsigned_abs();
    let (hours, minutes) = (total / 3600, total % 3600 / 60);
    if minutes == 0 {
        format!("{sign}{hours:02}")
    } else {
        format!("{sign}{hours:02}:{minutes:02}")
    }
}

pub fn acquisition_verb(acquisition: AcquisitionMode) -> &'static str {
    match acquisition {
        AcquisitionMode::PolledApi => "fetched",
        AcquisitionMode::BrowserCapture => "captured",
        AcquisitionMode::PushStatusLine => "updated",
    }
}

pub fn short_identity(identity: &str) -> String {
    let trimmed = identity.trim();
    if trimmed.chars().count() > 12 {
        format!("{}…", trimmed.chars().take(12).collect::<String>())
    } else {
        trimmed.to_owned()
    }
}

fn region_display(region: &str) -> &str {
    match region.trim() {
        "cn" => "China",
        "global" => "Global",
        "sgp" => "Singapore",
        "ams" => "Amsterdam",
        "us" => "United States",
        "eu" => "Europe",
        other => other,
    }
}

fn account_region(account: &AccountQuota) -> Option<&str> {
    account.facts.iter().find_map(|fact| match fact {
        Fact::Region(region) if !region.trim().is_empty() => Some(region_display(region)),
        _ => None,
    })
}

pub fn account_identity_spans(group: &ProviderGroup, account: &AccountQuota) -> Vec<Span> {
    if account.concealed {
        let mut spans = vec![Span::strong(&account.label)];
        if account.is_duplicate() {
            spans.push(Span::dim(format!(" #{}", account.short())));
        }
        return spans;
    }
    let compact = compact_account_label(group.provider, group.name, &account.label);
    let trimmed = compact.trim();
    let nickname = (!trimmed.is_empty()
        && !group.provider.is_generic_placeholder_label(trimmed)
        && !account
            .email
            .as_deref()
            .is_some_and(|email| trimmed.eq_ignore_ascii_case(email)))
    .then(|| trimmed.to_owned());
    let mut spans = match (account.email.as_deref(), nickname) {
        (Some(email), Some(nickname)) => {
            vec![Span::strong(email), Span::dim(format!(" · {nickname}"))]
        }
        (Some(email), None) => vec![Span::strong(email)],
        (None, Some(nickname)) => vec![Span::dim(format!("no email · {nickname}"))],
        (None, None) if group.accounts.len() > 1 => {
            let unique_region = account_region(account).filter(|region| {
                group
                    .accounts
                    .iter()
                    .filter(|other| other.id != account.id)
                    .all(|other| account_region(other) != Some(*region))
            });
            let suffix =
                unique_region.map_or_else(|| format!("#{}", account.short()), str::to_owned);
            vec![Span::dim(format!("no email · {suffix}"))]
        }
        (None, None) => vec![Span::dim("no email")],
    };
    if account.is_duplicate() {
        spans.push(Span::dim(format!(" #{}", account.short())));
    }
    spans
}

pub fn account_identity_text(group: &ProviderGroup, account: &AccountQuota) -> String {
    account_identity_spans(group, account)
        .into_iter()
        .map(|span| span.text)
        .collect()
}

pub(super) fn format_matched_profiles(
    profiles: &[MatchedLocalProfile],
    max_width: usize,
) -> String {
    let Some(first) = profiles.first() else {
        return String::new();
    };
    if profiles.len() == 1 {
        if let Some(alias) = first.alias.as_deref().filter(|a| !a.is_empty()) {
            let with_alias = format!("↳ {} ({alias})", first.display_path);
            if width(&with_alias) <= max_width {
                return with_alias;
            }
        }
        return format!("↳ {}", first.display_path);
    }
    let joined = format!(
        "↳ {}",
        profiles
            .iter()
            .map(|p| p.display_path.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    if width(&joined) <= max_width {
        joined
    } else {
        format!("↳ {} +{}", first.display_path, profiles.len() - 1)
    }
}

pub fn compact_account_label(provider: UsageProvider, provider_name: &str, label: &str) -> String {
    let trimmed = label.trim();
    let mut prefixes: Vec<&str> = match provider {
        UsageProvider::AnthropicPlatform => {
            vec![
                "Anthropic Platform billing",
                "Anthropic Platform",
                "Anthropic API",
                "Anthropic",
            ]
        }
        UsageProvider::OpenAiPlatform => {
            vec!["OpenAI Platform billing", "OpenAI Platform", "OpenAI"]
        }
        UsageProvider::GoogleCloudBilling => vec!["Google Cloud Billing", "Google Cloud"],
        _ => Vec::new(),
    };
    if !provider_name.is_empty() && !prefixes.contains(&provider_name) {
        prefixes.push(provider_name);
    }
    prefixes.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));
    let lower = trimmed.to_ascii_lowercase();
    for prefix in prefixes {
        let prefix_lower = prefix.to_ascii_lowercase();
        if lower == prefix_lower {
            return label.to_owned();
        }
        if let Some(rest_lower) = lower.strip_prefix(&prefix_lower)
            && rest_lower.starts_with(char::is_whitespace)
        {
            let suffix = trimmed[prefix.len()..].trim();
            if suffix.is_empty()
                || matches!(
                    suffix.to_ascii_lowercase().as_str(),
                    "account" | "code" | "token plan" | "balance" | "billing"
                )
            {
                return label.to_owned();
            }
            return suffix.to_owned();
        }
    }
    label.to_owned()
}

pub fn freshness(
    acquisition: AcquisitionMode,
    freshness: FreshnessState,
    outcome: &LastOutcome,
    now: Timestamp,
    narrow: bool,
) -> Vec<Span> {
    let age = |at: Timestamp| rel(now.0.saturating_sub(at.0));
    let verb = acquisition_verb(acquisition);
    if matches!(outcome, LastOutcome::Failed { .. }) {
        return marked(
            "failed",
            Tone::Crit,
            verb,
            freshness.fetched_at().map(Timestamp).map(age),
            narrow,
        );
    }
    match freshness {
        FreshnessState::NeverRead => vec![Span::dim(if narrow {
            "waiting"
        } else {
            match acquisition {
                AcquisitionMode::PolledApi => "waiting for first refresh",
                AcquisitionMode::BrowserCapture => "waiting for browser capture",
                AcquisitionMode::PushStatusLine => "waiting for status-line hook",
            }
        })],
        FreshnessState::Fresh { fetched_at } => {
            let shown_age = age(Timestamp(fetched_at));
            let (tone, text) = match (acquisition, narrow) {
                (AcquisitionMode::PolledApi, true) => (Tone::Dim, format!("live {shown_age}")),
                (AcquisitionMode::PolledApi, false) => {
                    (Tone::Dim, format!("live · {verb} {shown_age} ago"))
                }
                (AcquisitionMode::BrowserCapture, true) => {
                    (Tone::Dim, format!("browser {shown_age}"))
                }
                (AcquisitionMode::BrowserCapture, false) => {
                    (Tone::Dim, format!("browser · {verb} {shown_age} ago"))
                }
                (AcquisitionMode::PushStatusLine, true) => (Tone::Dim, format!("hook {shown_age}")),
                (AcquisitionMode::PushStatusLine, false) => {
                    (Tone::Dim, format!("hook · {verb} {shown_age} ago"))
                }
            };
            vec![Span::new(text, tone)]
        }
        FreshnessState::Stale { fetched_at } | FreshnessState::PastReset { fetched_at, .. } => {
            let secs = now.0.saturating_sub(fetched_at);
            let is_reset = matches!(freshness, FreshnessState::PastReset { .. });
            let tone = if acquisition == AcquisitionMode::BrowserCapture || secs > 3600 {
                Tone::Warn
            } else {
                Tone::Dim
            };
            let (narrow_prefix, wide_prefix) = match (acquisition, is_reset) {
                (AcquisitionMode::BrowserCapture, _) => ("browser stale", "browser · stale"),
                (AcquisitionMode::PolledApi, true) => ("reset", "reset"),
                (AcquisitionMode::PolledApi, false) => ("stale", "stale"),
                (AcquisitionMode::PushStatusLine, true) => ("hook reset", "hook reset"),
                (AcquisitionMode::PushStatusLine, false) => ("hook stale", "hook stale"),
            };
            let shown_age = age(Timestamp(fetched_at));
            let text = if narrow {
                format!("{narrow_prefix} {shown_age}")
            } else {
                format!("{wide_prefix} · {verb} {shown_age} ago")
            };
            vec![Span::new(text, tone)]
        }
    }
}

fn marked(word: &str, tone: Tone, verb: &str, age: Option<String>, narrow: bool) -> Vec<Span> {
    match (age, narrow) {
        (None, _) => vec![Span::new(word, tone)],
        (Some(age), true) => vec![Span::new(word, tone), Span::dim(format!(" {age}"))],
        (Some(age), false) => vec![
            Span::new(word, tone),
            Span::plain(" · "),
            Span::dim(format!("{verb} {age} ago")),
        ],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdForm {
    Hyphenated,
    Simple,
}

fn id_text(id: uuid::Uuid, form: IdForm) -> String {
    match form {
        IdForm::Hyphenated => id.hyphenated().to_string(),
        IdForm::Simple => id.simple().to_string(),
    }
}

pub fn reconnect_command(id: uuid::Uuid, form: IdForm) -> String {
    format!("jackin account usage reconnect {}", id_text(id, form))
}

pub fn scoped_command(command: &str, organization: Option<&str>) -> String {
    match organization {
        Some(name) => format!("{command} --org {name}"),
        None => command.to_owned(),
    }
}

pub fn capture_command(id: uuid::Uuid, form: IdForm) -> String {
    format!("jackin usage capture {}", id_text(id, form))
}

pub const fn failure_prefix(account: &AccountQuota) -> &'static str {
    match account.acquisition {
        AcquisitionMode::BrowserCapture => "! capture failed",
        _ => "! refresh failed",
    }
}

pub fn failure_recovery_command(account: &AccountQuota, form: IdForm) -> Option<String> {
    match account.recovery_action() {
        Some(RecoveryAction::Recapture) => Some(capture_command(account.id, form)),
        Some(RecoveryAction::Reconnect) => Some(reconnect_command(account.id, form)),
        Some(_) if account.acquisition == AcquisitionMode::BrowserCapture => {
            Some(capture_command(account.id, form))
        }
        _ => None,
    }
}

pub fn remove_command(id: uuid::Uuid, form: IdForm) -> String {
    format!("jackin account usage rm {}", id_text(id, form))
}

pub fn set_email_command(id: uuid::Uuid, form: IdForm) -> String {
    format!(
        "jackin account usage set-email {} <email>",
        id_text(id, form)
    )
}

pub fn missing_email_subject(
    provider: UsageProvider,
    provider_name: &str,
    account: &AccountQuota,
) -> String {
    let compact = compact_account_label(provider, provider_name, &account.label);
    let nickname = compact.trim();
    if nickname.is_empty() || provider.is_generic_placeholder_label(nickname) {
        provider_name.to_owned()
    } else {
        format!("{provider_name} ({nickname})")
    }
}

pub fn missing_email_notice(
    provider: UsageProvider,
    provider_name: &str,
    account: &AccountQuota,
    form: IdForm,
) -> String {
    let subject = missing_email_subject(provider, provider_name, account);
    let command = set_email_command(account.id, form);
    format!("{subject} has no email · {command}")
}

pub fn status_line_note(at: Timestamp, now: Timestamp) -> String {
    format!(
        "updated by the Antigravity status-line hook · last update {} ago",
        rel(now.0.saturating_sub(at.0))
    )
}

pub fn capture_note(id: uuid::Uuid, at: Option<Timestamp>, now: Timestamp) -> String {
    let cmd = capture_command(id, IdForm::Hyphenated);
    match at {
        Some(at) => format!(
            "browser snapshot, captured {} ago · run: {cmd}",
            rel(now.0.saturating_sub(at.0))
        ),
        None => format!("browser snapshot · run: {cmd}"),
    }
}

pub fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

pub fn truncate(text: &str, columns: usize) -> String {
    if width(text) <= columns {
        return text.to_owned();
    }
    if columns == 0 {
        return String::new();
    }
    let end = fitting_prefix(text, columns - 1);
    let mut cut = text.get(..end).unwrap_or_default().to_owned();
    cut.push('…');
    cut
}

pub(super) fn fitting_prefix(text: &str, columns: usize) -> usize {
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let next = index + ch.len_utf8();
        if text.get(..next).is_none_or(|head| width(head) > columns) {
            break;
        }
        end = next;
    }
    end
}

pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn display_unit_end(value: &str) -> usize {
    let mut chars = value.char_indices();
    let Some((_, first)) = chars.next() else {
        return 0;
    };
    let mut in_zwj = first == '\u{200d}';
    let mut can_modify = !first.is_ascii();
    let mut ri_count = usize::from(('\u{1f1e6}'..='\u{1f1ff}').contains(&first));
    let mut encoded = [0_u8; 4];
    for (index, ch) in chars {
        if in_zwj {
            in_zwj = ch == '\u{200d}';
            can_modify = !ch.is_ascii();
            ri_count = 0;
            continue;
        }
        if ch == '\u{200d}' {
            in_zwj = true;
            ri_count = 0;
            continue;
        }
        if ('\u{1f1e6}'..='\u{1f1ff}').contains(&ch) && ri_count % 2 == 1 {
            ri_count += 1;
            can_modify = false;
            continue;
        }
        if ('\u{1f3fb}'..='\u{1f3ff}').contains(&ch) && can_modify {
            can_modify = false;
            ri_count = 0;
            continue;
        }
        let zero_or_tag = matches!(ch, '\u{fe0e}' | '\u{fe0f}' | '\u{20e3}')
            || ('\u{e0020}'..='\u{e007f}').contains(&ch)
            || width(ch.encode_utf8(&mut encoded)) == 0;
        if zero_or_tag {
            ri_count = 0;
            continue;
        }
        return index;
    }
    value.len()
}

pub fn pad(text: &str, columns: usize) -> String {
    format!("{text}{}", " ".repeat(columns.saturating_sub(width(text))))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    text: String,
    tone: Tone,
    atoms: Vec<String>,
}

impl Part {
    pub fn new(text: impl Into<String>, tone: Tone) -> Part {
        Part {
            text: text.into(),
            tone,
            atoms: Vec::new(),
        }
    }

    #[must_use]
    pub fn atom(mut self, atom: impl Into<String>) -> Part {
        self.atoms.push(atom.into());
        self
    }

    pub(super) fn atom_width(&self) -> usize {
        self.atoms.iter().map(|atom| width(atom)).max().unwrap_or(0)
    }
}

pub fn split_parts(text: &str, tone: Tone) -> Vec<Part> {
    split_atomic(text, tone, &[])
}

pub fn split_atomic(text: &str, tone: Tone, atoms: &[String]) -> Vec<Part> {
    text.split(SEPARATOR)
        .map(|part| {
            let mut found = Part::new(part, tone);
            found.atoms = atoms
                .iter()
                .filter(|atom| !atom.is_empty() && part.contains(atom.as_str()))
                .cloned()
                .collect();
            found
        })
        .collect()
}

struct Token<'a> {
    text: &'a str,
    atomic: bool,
    spaced: bool,
}

fn glued_len(after: &str, atoms: &[String]) -> usize {
    let word = after.find(char::is_whitespace).unwrap_or(after.len());
    let word_text = after.get(..word).unwrap_or(after);
    atoms
        .iter()
        .filter(|atom| !atom.is_empty())
        .filter_map(|atom| word_text.find(atom.as_str()))
        .min()
        .unwrap_or(word)
}

fn opening_len(before: &str) -> usize {
    before
        .chars()
        .rev()
        .take_while(|ch| !ch.is_whitespace() && !ch.is_alphanumeric())
        .map(char::len_utf8)
        .sum()
}

fn tokens<'a>(text: &'a str, atoms: &[String]) -> Vec<Token<'a>> {
    let mut out = Vec::new();
    let mut rest = text;
    let mut spaced = false;
    while !rest.is_empty() {
        let next = atoms
            .iter()
            .filter(|atom| !atom.is_empty())
            .filter_map(|atom| rest.find(atom.as_str()).map(|at| (at, atom.len())))
            .min_by_key(|(at, len)| (*at, std::cmp::Reverse(*len)));
        let (prose, atom, after) = match next {
            Some((at, len)) => {
                let (before, tail) = rest.split_at_checked(at).unwrap_or((rest, ""));
                let glued = tail.get(len..).map_or(0, |after| glued_len(after, atoms));
                let start = at - opening_len(before);
                let (head, group) = rest.split_at_checked(start).unwrap_or((rest, ""));
                let (atom, after) = group
                    .split_at_checked(at - start + len + glued)
                    .unwrap_or((group, ""));
                (head, Some(atom), after)
            }
            None => (rest, None, ""),
        };
        spaced |= prose.starts_with(char::is_whitespace);
        for word in prose.split_whitespace() {
            out.push(Token {
                text: word,
                atomic: false,
                spaced,
            });
            spaced = true;
        }
        if !prose.is_empty() {
            spaced = prose.ends_with(char::is_whitespace);
        }
        if let Some(atom) = atom {
            out.push(Token {
                text: atom,
                atomic: true,
                spaced,
            });
            spaced = false;
        }
        rest = after;
    }
    out
}

struct Flow<'a> {
    lines: Vec<Line>,
    spans: Vec<Span>,
    used: usize,
    indent: usize,
    columns: usize,
    started: bool,
    hanging: Option<&'a str>,
}

impl Flow<'_> {
    fn push(&mut self, text: String, tone: Tone) {
        self.used += width(&text);
        match self.spans.last_mut() {
            Some(last) if self.started && last.tone == tone => last.text.push_str(&text),
            _ => self.spans.push(Span::new(text, tone)),
        }
        self.started = true;
    }

    fn turn(&mut self) {
        self.lines.push(Line::of(std::mem::take(&mut self.spans)));
        self.spans = vec![
            self.hanging
                .map_or_else(|| Span::plain(" ".repeat(self.indent)), Span::dim),
        ];
        self.used = self.indent;
        self.started = false;
    }

    fn dedent(&mut self, width: usize) {
        let room = self.columns.saturating_sub(width);
        if self.hanging.is_none() && self.used + width > self.columns && room >= MIN_HANG {
            self.spans = vec![Span::plain(" ".repeat(room))];
            self.used = room;
        }
    }

    fn blank(&self) -> bool {
        if self.hanging.is_some() {
            !self.started
        } else {
            self.spans.iter().all(|span| span.text.trim().is_empty())
        }
    }

    fn relocate(&mut self, width: usize) {
        let hang = if self.indent + width <= self.columns || width > self.columns {
            self.indent
        } else {
            0
        };
        if self.hanging.is_none() || hang != self.indent {
            self.spans = vec![Span::plain(" ".repeat(hang))];
        }
        self.used = hang;
        self.started = false;
    }

    fn split_word<'a>(&mut self, mut word: &'a str, tone: Tone, mut room: usize) -> &'a str {
        let mut remaining = width(word);
        while !word.is_empty() && remaining > room {
            let split = fitting_prefix(word, room);
            if split > 0 {
                let (piece, rest) = word.split_at(split);
                let piece_width = width(piece);
                self.push(piece.to_owned(), tone);
                remaining = remaining.saturating_sub(piece_width);
                word = rest;
                self.turn();
                room = self.columns.saturating_sub(self.indent);
            } else {
                let next_room = self.columns.saturating_sub(self.indent);
                if self.blank() || next_room <= room {
                    break;
                }
                self.turn();
                room = next_room;
            }
        }
        word
    }

    fn put_overflow_token(
        &mut self,
        token: Token<'_>,
        tone: Tone,
        chunk: &mut String,
        empty: &mut bool,
    ) {
        if token.atomic {
            if !*empty || !self.blank() {
                self.push(std::mem::take(chunk), tone);
                self.turn();
            }
            chunk.clear();
            self.relocate(width(token.text));
            chunk.push_str(token.text);
            *empty = false;
            return;
        }
        if !*empty {
            self.push(std::mem::take(chunk), tone);
            self.turn();
        }
        let room = self.columns.saturating_sub(self.used + width(chunk));
        if room == 0 && !self.blank() {
            if !chunk.is_empty() {
                self.push(std::mem::take(chunk), tone);
            }
            self.turn();
        }
        let room = self.columns.saturating_sub(self.used + width(chunk));
        if self.hanging.is_some() && self.columns.saturating_sub(self.indent) >= 2 {
            if !chunk.is_empty() {
                self.push(std::mem::take(chunk), tone);
            }
            chunk.push_str(self.split_word(token.text, tone, room));
        } else {
            chunk.push_str(&truncate(token.text, room));
        }
        *empty = false;
    }

    fn put(&mut self, part: &Part) {
        let (text, tone) = (part.text.as_str(), part.tone);
        if self.used + width(text) <= self.columns {
            self.push(text.to_owned(), tone);
            return;
        }
        if self.hanging.is_none()
            && let Some((head, tail)) = text.split_once(": ")
        {
            let head = format!("{head}:");
            if self.used + width(&head) <= self.columns && self.indent + width(tail) <= self.columns
            {
                self.push(head, tone);
                self.turn();
                self.push(tail.to_owned(), tone);
                return;
            }
        }
        let lead_end = text.len() - text.trim_start().len();
        let lead = &text[..lead_end];
        let parsed = tokens(text, &part.atoms);
        let first_width = parsed.first().map_or(0, |token| width(token.text));
        let mut chunk = if !lead.is_empty() && self.used + width(lead) + first_width <= self.columns
        {
            lead.to_owned()
        } else {
            String::new()
        };
        let mut empty = true;
        for token in parsed {
            let gap = usize::from(!empty && token.spaced);
            let reach = self.used + width(&chunk) + gap + width(token.text);
            if reach <= self.columns {
                chunk.push_str(&" ".repeat(gap));
                chunk.push_str(token.text);
                empty = false;
            } else {
                self.put_overflow_token(token, tone, &mut chunk, &mut empty);
            }
        }
        if !chunk.is_empty() {
            self.push(chunk, tone);
        }
    }
}

pub fn wrap(prefix: Vec<Span>, indent: usize, parts: &[Part], columns: usize) -> Vec<Line> {
    wrap_parts(prefix, indent, None, parts, columns)
}

pub(super) fn wrap_hanging(
    prefix: Vec<Span>,
    hanging: &str,
    parts: &[Part],
    columns: usize,
) -> Vec<Line> {
    wrap_parts(prefix, width(hanging), Some(hanging), parts, columns)
}

fn wrap_parts(
    prefix: Vec<Span>,
    indent: usize,
    hanging: Option<&str>,
    parts: &[Part],
    columns: usize,
) -> Vec<Line> {
    let used = prefix.iter().map(Span::width).sum();
    let mut flow = Flow {
        lines: Vec::new(),
        spans: prefix,
        used,
        indent,
        columns,
        started: false,
        hanging,
    };
    for (position, part) in parts.iter().enumerate() {
        let size = width(&part.text);
        if position == 0 {
            flow.put(part);
        } else if flow.used + width(SEPARATOR) + size <= columns {
            flow.push(format!("{SEPARATOR}{}", part.text), part.tone);
        } else {
            flow.turn();
            flow.dedent(size);
            flow.put(part);
        }
    }
    flow.lines.push(Line::of(flow.spans));
    flow.lines
}
