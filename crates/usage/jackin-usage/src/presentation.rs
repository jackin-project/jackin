// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use crate::accounts::{ConnectedAccount, ConnectionError, StoredSnapshot};
use crate::dashboard::{DashboardRow, DashboardSettings};
use crate::onboarding::OwnedLogin;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction};
use crate::view::{
    self, AccountQuota, Attention, Ctx, Depth, Line, Meter, Note, OfferState, UsageView, Used,
    ViewFilter, card, detail as extras, short_id, text,
};
use jackin_core::plain;
use serde_json::Value;

pub const RESETS: &str = "resets";

const CARD_WIDTH: u16 = 80;

#[derive(Debug)]
pub struct AccountDetails {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub summary: Vec<String>,
    pub details: Vec<String>,
    pub resets: Vec<ResetItem>,
    pub hub: Option<String>,
    pub region: Option<String>,
    pub device_login: bool,
}

#[derive(Debug)]
pub struct ResetItem {
    pub index: usize,
    pub identity: String,
    pub description: String,
    pub usable: bool,
}

fn account_metadata(
    account: &ConnectedAccount,
    payload: Option<&Value>,
    now: jackin_core::Timestamp,
) -> (Vec<ResetItem>, Option<String>, bool) {
    let mut inventory = Vec::new();
    let region = payload
        .and_then(|data| data.get("region"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let device_login = payload
        .and_then(|data| data.get("authMethod"))
        .and_then(Value::as_str)
        == Some("device");
    if let Some(rows) = payload.and_then(|data| data["resets"].as_array()) {
        let data = payload.unwrap_or(&Value::Null);
        for (index, row) in rows.iter().enumerate() {
            let eligible = crate::resets::ResetSelection::from_snapshot(
                account.id,
                account.provider,
                data,
                index,
                now,
            );
            let title = eligible.as_ref().map_or_else(
                |error| {
                    let kind = row["kind"].as_str().unwrap_or("Reset");
                    let expiry = row["expiresAt"]
                        .as_i64()
                        .map(jackin_core::Timestamp)
                        .map_or_else(|| "unknown".into(), jackin_core::Timestamp::rfc3339);
                    format!("{kind} · expiry {expiry} · {error}")
                },
                crate::resets::ResetSelection::description,
            );
            inventory.push(ResetItem {
                index,
                identity: row.to_string(),
                description: plain(title),
                usable: eligible.is_ok(),
            });
        }
    }
    (inventory, region, device_login)
}

pub(crate) fn export_detail_lines(
    (account, fetched, payload): StoredSnapshot,
    now: jackin_core::Timestamp,
    settings: &DashboardSettings,
) -> (String, Vec<String>) {
    let mut lines = Vec::new();
    if let Some(epoch) = fetched {
        lines.push(format!(
            "Updated {}",
            jackin_core::Timestamp(epoch).rfc3339()
        ));
    }
    if let Some(data) = payload {
        let region = data.get("region").and_then(Value::as_str);
        match account.provider {
            crate::accounts::UsageProvider::Kimi
            | crate::accounts::UsageProvider::MiniMax
            | crate::accounts::UsageProvider::Mimo => {
                if let Some(region) = region {
                    let name = match region {
                        "cn" => "China",
                        "global" => "Global",
                        "sgp" => "Singapore",
                        "ams" => "Amsterdam",
                        other => other,
                    };
                    lines.push(format!("Region · {name}"));
                }
                for (field, label) in [
                    ("auto_renew", "Automatic renewal"),
                    ("claw_enabled", "MiMo Claw"),
                    ("is_available", "Balance available"),
                    ("balanceAlertsEnabled", "Balance alerts"),
                ] {
                    if let Some(enabled) = data[field].as_bool() {
                        lines.push(format!("{label} · {}", if enabled { "On" } else { "Off" }));
                    }
                }
            }
            crate::accounts::UsageProvider::OpenRouter => {
                if let Some(kind) = data["key_type"].as_str() {
                    lines.push(format!("Key type · {kind}"));
                    if kind == "standard" {
                        lines.push(
                            "Workspace balance and activity history require a management key."
                                .into(),
                        );
                    }
                }
            }
            _ => {}
        }
        if let Some(plan) = data.get("plan").and_then(Value::as_str) {
            lines.push(format!("Plan · {plan}"));
        }
        let measurements =
            crate::dashboard::account_detail_lines(account.provider, &data, settings, now.0);
        if let Some(notice) = data["notice"].as_str() {
            lines.push(notice.to_owned());
        } else if measurements.is_empty() {
            lines.push("No limits reported.".into());
        }
        lines.extend(measurements);
    } else {
        lines.push("Waiting for first usage refresh.".into());
    }
    (account.label, lines.into_iter().map(plain).collect())
}

pub fn entries(service: &OwnedLogin) -> Result<Vec<AccountDetails>, ConnectionError> {
    let Some(db) = service.open_read_only_registry()? else {
        return Ok(Vec::new());
    };
    let now = service.now();
    let view = view::build(&db, &ViewFilter::default(), now, service.utc_offset_secs())?;
    let mut stored = db.snapshots()?;
    let mut entries = Vec::new();
    for (group, quota) in view.accounts() {
        let Some(position) = stored
            .iter()
            .position(|(account, _, _)| account.id == quota.id)
        else {
            continue;
        };
        let (account, _, payload) = stored.remove(position);
        let (resets, region, device_login) = account_metadata(&account, payload.as_ref(), now);
        entries.push(AccountDetails {
            resets,
            hub: db.hub_link(quota.id)?.map(|mirror| mirror.hub.to_string()),
            region,
            device_login,
            id: account.id.to_string(),
            label: usage_label(group.name, quota),
            provider: group.provider.to_string(),
            summary: summary(&view, quota),
            details: plain_lines(&card(quota, &view, &Ctx::new(CARD_WIDTH), Depth::Full)),
        });
    }
    Ok(entries)
}

pub fn entry_label(account: &AccountQuota) -> String {
    if account.is_duplicate() {
        format!("{} #{}", account.label, account.short())
    } else {
        account.label.clone()
    }
}

pub fn board_value(value: String) -> String {
    let parts: Vec<&str> = value.split(" · ").collect();
    let mut start = 0;
    while start < parts.len() {
        match parts[start] {
            "stale" | "dup" => start += 1,
            "failed" if parts.get(start + 1) == Some(&"dup") => start += 1,
            _ => break,
        }
    }
    parts[start..].join(" · ")
}

pub fn board_account_label(provider_name: &str, label: String) -> String {
    let prefix = format!("{} ", short_provider(provider_name));
    match label.strip_prefix(&prefix) {
        Some(rest) if rest.starts_with('#') => rest.to_owned(),
        _ => label,
    }
}

pub fn short_provider(name: &str) -> &str {
    name.split_once(" (").map_or(name, |(short, _)| short)
}

fn names_provider(label: &str, provider: &str) -> bool {
    label
        .to_lowercase()
        .starts_with(&short_provider(provider).to_lowercase())
}

pub fn usage_label(provider: &str, account: &AccountQuota) -> String {
    let provider = short_provider(provider);
    if account.is_duplicate() {
        format!("{provider} #{} · {}", account.short(), account.label)
    } else if names_provider(&account.label, provider) {
        account.label.clone()
    } else {
        format!("{provider} · {}", account.label)
    }
}

pub fn bare_label(name: String, account: &ConnectedAccount) -> String {
    let provider = crate::catalog::providers()
        .find(|product| product.id == account.provider.as_str())
        .map_or("", |product| short_provider(product.name));
    let tagged = format!("{provider} #{} · ", short_id(account.id));
    let plain = format!("{provider} · ");
    let own_plain = (!names_provider(&account.label, provider)).then_some(plain.as_str());
    [Some(tagged.as_str()), own_plain]
        .into_iter()
        .flatten()
        .find_map(|prefix| name.strip_prefix(prefix))
        .map_or_else(|| name.clone(), str::to_owned)
}

fn plain_lines(lines: &[Line]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.text().trim_end().to_owned())
        .collect()
}

fn freshness_text(account: &AccountQuota, view: &UsageView) -> String {
    text::freshness(
        account.acquisition,
        account.freshness,
        &account.outcome,
        view.now,
        false,
    )
    .into_iter()
    .map(|span| span.text)
    .collect()
}

fn main_line(view: &UsageView, meter: &Meter) -> String {
    let shown = text::percent(meter.fraction());
    let reset = card::reset_phrase(meter.resets_at, view, true);
    if meter.rolled_over {
        format!("{} {reset} · was {shown}", meter.name)
    } else {
        format!("{} {shown} used · {reset}", meter.name)
    }
}

pub fn summary(view: &UsageView, account: &AccountQuota) -> Vec<String> {
    let freshness = freshness_text(account, view);
    let mut lines = vec![match &account.plan {
        Some(plan) => format!("{plan} · {freshness}"),
        None => freshness,
    }];
    lines.extend(account.main.iter().map(|meter| main_line(view, meter)));
    if let LastOutcome::Failed {
        message, retry_at, ..
    } = &account.outcome
    {
        lines.push(if retry_at.is_some() {
            format!("! refresh failed: {message}")
        } else {
            format!("! {message}")
        });
        if retry_at.is_some() {
            match account.recovery_action() {
                Some(RecoveryAction::Recapture) => {
                    lines.push(text::capture_command(account.id, text::IdForm::Simple));
                }
                Some(RecoveryAction::Reconnect) => {
                    lines.push(text::reconnect_command(account.id, text::IdForm::Simple));
                }
                _ => {}
            }
        }
    } else {
        match (account.acquisition, account.freshness) {
            (
                AcquisitionMode::PushStatusLine,
                FreshnessState::Stale { fetched_at } | FreshnessState::PastReset { fetched_at, .. },
            ) => {
                lines.push(text::status_line_note(
                    jackin_core::Timestamp(fetched_at),
                    view.now,
                ));
            }
            (AcquisitionMode::ManualBrowserCapture, FreshnessState::NeverRead) => {
                lines.push(text::capture_note(account.id, None, view.now));
            }
            (
                AcquisitionMode::ManualBrowserCapture,
                FreshnessState::Stale { fetched_at } | FreshnessState::PastReset { fetched_at, .. },
            ) => {
                lines.push(text::capture_note(
                    account.id,
                    Some(jackin_core::Timestamp(fetched_at)),
                    view.now,
                ));
            }
            _ => {}
        }
    }
    lines.extend(
        account
            .duplicates
            .iter()
            .map(|other| format!("! also connected as #{}", short_id(*other))),
    );
    lines
}

pub fn board_summary(view: &UsageView) -> String {
    let total = view.account_count();
    let stale = view.stale_ages().len();
    let count = if total == 1 {
        "1 account".to_owned()
    } else {
        format!("{total} accounts")
    };
    match stale {
        0 => count,
        stale if stale == total => format!("{count} · all stale"),
        stale => format!("{count} · {stale} of {total} stale"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Normal,
    Warning,
    Critical,
    Muted,
}

#[derive(Clone, Debug)]
pub struct ReadingText {
    pub value: String,
    pub exact: String,
    pub reset: Option<String>,
    pub inspector: Vec<String>,
    pub details: Vec<String>,
    pub level: Level,
    pub bar: Option<u8>,
}

fn window_label(seconds: u32) -> String {
    match seconds {
        s if s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => text::rel(i64::from(s)),
    }
}

fn inspector(view: &UsageView, account: &AccountQuota, window: Option<u32>) -> Vec<String> {
    let mut lines: Vec<String> = account
        .plan
        .iter()
        .map(|plan| caption("Plan", plan))
        .collect();
    lines.push(freshness_text(account, view));
    lines.extend(window.map(|seconds| format!("{} window", window_label(seconds))));
    lines
}

fn marks(account: &AccountQuota) -> Option<String> {
    let state = if matches!(account.outcome, LastOutcome::Failed { .. }) {
        Some("failed")
    } else if matches!(
        account.freshness,
        FreshnessState::Stale { .. } | FreshnessState::PastReset { .. }
    ) {
        Some("stale")
    } else {
        None
    };
    let duplicate = account.is_duplicate().then_some("dup");
    let marks: Vec<&str> = state.into_iter().chain(duplicate).collect();
    (!marks.is_empty()).then(|| marks.join(" · "))
}

fn marked(account: &AccountQuota, value: &str) -> String {
    match marks(account) {
        Some(marks) => format!("{marks} · {value}"),
        None => value.to_owned(),
    }
}

pub fn meter_reading(view: &UsageView, account: &AccountQuota, meter: &Meter) -> ReadingText {
    let fraction = meter.fraction();
    let shown = text::percent(fraction);
    let reset = |at: jackin_core::Timestamp| text::rel(at.0 - view.now.0);
    let value = match meter.resets_at {
        Some(at) if meter.rolled_over => format!("reset {} ago · was {shown}", reset(at)),
        Some(at) if at > view.now => format!("{shown} used · {}", reset(at)),
        _ => format!("{shown} used"),
    };
    let mut exact = vec![if meter.rolled_over {
        format!("was {shown} at fetch")
    } else {
        format!("{shown} used")
    }];
    if let Used::Amount { used, limit, unit } = &meter.used {
        exact.push(text::quantity(*used, limit.get(), *unit));
    }
    if !meter.rolled_over && shown.starts_with(['<', '>']) {
        exact.push(text::exact_percent(fraction));
    }
    let level = if meter.rolled_over {
        Level::Muted
    } else if fraction.at_least(view.critical_at) {
        Level::Critical
    } else if fraction.at_least(view.warn_at) {
        Level::Warning
    } else {
        Level::Normal
    };
    ReadingText {
        value: marked(account, &value),
        exact: exact.join(" · "),
        reset: Some(card::reset_phrase(meter.resets_at, view, true)),
        inspector: inspector(view, account, meter.window_secs),
        details: plain_lines(&extras::meter_lines(
            account,
            meter,
            view,
            &Ctx::new(CARD_WIDTH),
        )),
        level,
        bar: (!meter.rolled_over).then(|| fraction.rounded()),
    }
}

pub fn note_key(note: &Note) -> &str {
    match note {
        Note::RemainingQuota { key, .. }
        | Note::Balance { key, .. }
        | Note::Daily { key, .. }
        | Note::Offer { key, .. } => key,
        Note::Resets(_) => "rateLimitResets",
        Note::Tokens { .. } => "history",
        Note::Spend { .. } => "spend",
    }
}

pub fn covered_keys(account: &AccountQuota) -> Vec<&str> {
    let mut keys: Vec<&str> = account.meters().map(|meter| meter.key.as_str()).collect();
    for note in &account.notes {
        match note {
            Note::RemainingQuota { .. } => {}
            Note::Balance { .. } | Note::Resets(_) | Note::Daily { .. } | Note::Offer { .. } => {
                keys.push(note_key(note));
            }
            Note::Tokens { .. } => keys.extend(["today", "yesterday", "last30", "prior30"]),
            Note::Spend { .. } => keys.extend(["today", "week", "month"]),
        }
    }
    keys
}

pub fn attention_notices(view: &UsageView) -> Vec<String> {
    view::report::attention_entries(view)
        .map(|item| format!("{} · {} · {}", item.tag, item.subject, item.detail))
        .collect()
}

pub fn attention_summary(view: &UsageView) -> Option<String> {
    let count = view::report::attention_entries(view).count();
    (count > 0).then(|| view::report::attention_heading(count))
}

#[derive(Clone, Debug)]
pub struct AttentionRow {
    pub key: String,
    pub provider: crate::accounts::UsageProvider,
    pub accounts: Vec<uuid::Uuid>,
    pub title: String,
    pub label: String,
    pub reading: ReadingText,
}

pub fn attention_rows(view: &UsageView) -> Vec<AttentionRow> {
    view.attention
        .iter()
        .filter_map(|item| attention_row(view, item))
        .collect()
}

fn enrich_attention_reading(
    view: &UsageView,
    quota: &AccountQuota,
    item: &Attention,
    detail: &str,
    reading: &mut ReadingText,
) {
    let expiry_in = |at: jackin_core::Timestamp| {
        let days = at.0.saturating_sub(view.now.0) / 86_400;
        if days >= 1 {
            format!("in {days}d")
        } else {
            "in <1d".to_owned()
        }
    };
    match item {
        Attention::ExpiringBalance { key, .. } => {
            if let Some((label, amount, unit, at)) =
                quota.notes.iter().find_map(|note| match note {
                    Note::Balance {
                        key: known,
                        label,
                        amount,
                        unit,
                        expires_at: Some(at),
                        ..
                    } if known == key => Some((label.clone(), *amount, *unit, *at)),
                    _ => None,
                })
            {
                let amount_text = text::amount(amount, unit);
                let date_text = text::date(at, view.now, view.utc_offset_secs);
                let relative = expiry_in(at);
                reading.value = format!("{amount_text} · expires {date_text} ({relative})");
                let mut inspector = reading.inspector.clone();
                inspector.push(format!("{label} · {amount_text}"));
                inspector.push(format!("expires {date_text} ({relative})"));
                reading.inspector = inspector;
                reading.details = vec![
                    detail.to_owned(),
                    format!("{label} · {amount_text}"),
                    format!(
                        "expires {} ({relative})",
                        text::full_date(at, view.now, view.utc_offset_secs, true)
                    ),
                ];
            }
        }
        Attention::Claimable { meter, .. } => {
            if let Some((label, amount, unit, expires_at)) =
                quota.notes.iter().find_map(|note| match note {
                    Note::Offer {
                        key,
                        label,
                        state: OfferState::Eligible,
                        amount,
                        unit,
                        expires_at,
                        ..
                    } if key == meter => Some((label.clone(), *amount, *unit, *expires_at)),
                    _ => None,
                })
            {
                let amount_text = amount.map(|value| match unit {
                    Some(unit) => text::amount(value, unit),
                    None => text::number(value),
                });
                let mut value_parts = vec!["claimable".to_owned()];
                value_parts.extend(amount_text.clone());
                value_parts.extend(expires_at.map(|at| {
                    format!("expires {}", text::date(at, view.now, view.utc_offset_secs))
                }));
                reading.value = value_parts.join(" · ");
                let claim_line = match &amount_text {
                    Some(amount) => format!("{label} · {amount} · claimable"),
                    None => format!("{label} · claimable"),
                };
                let mut inspector = reading.inspector.clone();
                inspector.push(claim_line.clone());
                inspector.extend(expires_at.map(|at| {
                    format!(
                        "expires {} ({})",
                        text::date(at, view.now, view.utc_offset_secs),
                        expiry_in(at)
                    )
                }));
                reading.inspector = inspector;
                let mut details = vec![detail.to_owned(), claim_line];
                details.extend(expires_at.map(|at| {
                    format!(
                        "expires {}",
                        text::full_date(at, view.now, view.utc_offset_secs, true)
                    )
                }));
                reading.details = details;
            }
        }
        Attention::Failing { .. } => {
            reading.value = match &quota.outcome {
                LastOutcome::Failed {
                    failed_at: Some(at),
                    ..
                } => format!("failed {} ago", text::rel(view.now.0.saturating_sub(*at))),
                _ => "failed".to_owned(),
            };
            let mut inspector = vec![reading.value.clone()];
            inspector.extend(reading.inspector.iter().cloned());
            reading.inspector = inspector;
        }
        Attention::NearLimit { .. } | Attention::Duplicate { .. } => {}
    }
}

fn attention_row(view: &UsageView, item: &Attention) -> Option<AttentionRow> {
    let text = view::report::attention_text(view, item)?;
    let (kind, accounts, level) = match item {
        Attention::Failing { account } => ("failing", vec![*account], Level::Critical),
        Attention::NearLimit { accounts, .. } => ("near-limit", accounts.clone(), Level::Critical),
        Attention::Duplicate { accounts, .. } => ("duplicate", accounts.clone(), Level::Warning),
        Attention::ExpiringBalance { account, .. } => ("expiring", vec![*account], Level::Warning),
        Attention::Claimable { accounts, .. } => ("claimable", accounts.clone(), Level::Warning),
    };
    let first = *accounts.first()?;
    let (group, quota) = view.account(first)?;
    let subject = text.subject.clone();
    let near = match item {
        Attention::NearLimit { meter, .. } => quota.meters().find(|found| &found.name == meter),
        Attention::Failing { .. }
        | Attention::Duplicate { .. }
        | Attention::ExpiringBalance { .. }
        | Attention::Claimable { .. } => None,
    };
    let mut reading = match near {
        Some(meter) => meter_reading(view, quota, meter),
        None => ReadingText {
            value: String::new(),
            exact: String::new(),
            reset: None,
            inspector: inspector(view, quota, None),
            details: Vec::new(),
            level,
            bar: None,
        },
    };
    reading.level = level;
    reading.exact = text.detail.clone();
    enrich_attention_reading(view, quota, item, &text.detail, &mut reading);
    reading.details = match item {
        Attention::Failing { .. } => summary(view, quota),
        Attention::NearLimit { .. } => vec![text.detail.clone()],
        Attention::ExpiringBalance { .. } | Attention::Claimable { .. } => {
            std::mem::take(&mut reading.details)
        }
        Attention::Duplicate { accounts, .. } => {
            let mut lines = vec![format!(
                "Connected {} times: {}",
                accounts.len(),
                accounts
                    .iter()
                    .copied()
                    .map(|id| format!("#{}", short_id(id)))
                    .collect::<Vec<_>>()
                    .join(" ")
            )];
            lines.push(text.detail.clone());
            lines
        }
    };
    if let Attention::Duplicate { accounts, .. } = item {
        reading.value = format!("duplicate · {} connections", accounts.len());
    } else if near.is_none() && reading.value.is_empty() {
        reading.value = text.detail.clone();
    }
    let key = match item {
        Attention::NearLimit { meter, .. } => format!("{kind}:{}:{meter}", first.hyphenated()),
        Attention::Claimable { meter, .. } => format!("{kind}:{}:{meter}", first.hyphenated()),
        Attention::ExpiringBalance { key, .. } => {
            format!("{kind}:{}:{key}", first.hyphenated())
        }
        Attention::Failing { .. } | Attention::Duplicate { .. } => {
            format!("{kind}:{}", first.hyphenated())
        }
    };
    Some(AttentionRow {
        key,
        provider: group.provider,
        accounts,
        title: format!("{} · {subject}", text.tag),
        label: match (item, near) {
            (_, Some(meter)) => meter.name.clone(),
            (Attention::Duplicate { .. }, None) => "Connections".to_owned(),
            (Attention::ExpiringBalance { key, .. }, None) => quota
                .notes
                .iter()
                .find_map(|note| match note {
                    Note::Balance {
                        key: known, label, ..
                    } if known == key => Some(label.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "Balance".to_owned()),
            (Attention::Claimable { meter, .. }, None) => quota
                .notes
                .iter()
                .find_map(|note| match note {
                    Note::Offer { key, label, .. } if key == meter => Some(label.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "Offer".to_owned()),
            (_, None) => "Refresh".to_owned(),
        },
        reading,
    })
}

pub fn note_reading(
    view: &UsageView,
    account: &AccountQuota,
    note: &Note,
) -> (String, ReadingText) {
    let (name, parts) = card::note_parts(note, view);
    let full = parts.join(" · ");
    let reading = ReadingText {
        value: full.clone(),
        exact: full,
        reset: None,
        inspector: inspector(view, account, None),
        details: plain_lines(&extras::note_lines(
            account,
            note,
            view,
            &Ctx::new(CARD_WIDTH),
        )),
        level: Level::Normal,
        bar: None,
    };
    (name, reading)
}

macro_rules! flags {
    ($($field:ident => $label:literal),+ $(,)?) => {
        pub fn flags(settings:&DashboardSettings)->Vec<(&'static str,&'static str,bool)> {
            vec![$((stringify!($field),$label,settings.$field)),+]
        }
        pub fn set_flag(settings:&mut DashboardSettings,name:&str,value:bool){
            match name {$(stringify!($field)=>settings.$field=value,)+_=>{}}
        }
    };
}
flags! {
    default_all=>"Open All Usage by default", exact_resets=>"Show exact reset times", pace_marks=>"Show pace marks",
    burning_fast=>"Flag Burning Fast",use_it_or_lose_it=>"Flag Use It or Lose It",conceal_names=>"Conceal account names",
    unify_claude=>"Combine Claude accounts",unify_chatgpt=>"Combine ChatGPT accounts",
    notify_warning=>"Alert at warning",notify_critical=>"Alert at critical",notify_burning=>"Alert on Burning Fast",notify_unused=>"Alert on unused quota",
}

pub fn metric_value(row: &DashboardRow, remaining: bool) -> String {
    metric_caption(row, remaining, &row.compact_value(remaining))
}

pub fn exact_metric_value(row: &DashboardRow, remaining: bool) -> String {
    metric_caption(row, remaining, &row.value)
}

fn metric_caption(row: &DashboardRow, remaining: bool, value: &str) -> String {
    if row.display_fraction(remaining).is_some() {
        format!(
            "{} {}",
            plain(value),
            if remaining { "remaining" } else { "used" }
        )
    } else {
        plain(value)
    }
}

pub fn reset_caption(reset: &str, exact: bool) -> String {
    match reset {
        "Imminent" => "reset due".into(),
        "Unknown" => "reset time unknown".into(),
        _ if exact => format!("resets at {}", plain(reset)),
        _ => format!("resets in {}", plain(reset)),
    }
}

pub fn metric_details(row: &DashboardRow, remaining: bool) -> Vec<String> {
    let mut details = row.supplemental_quantities(remaining);
    details.extend(
        row.details
            .iter()
            .filter(|item| **item != row.value)
            .map(plain),
    );
    if let Some(plan) = &row.plan {
        details.push(format!("Plan · {}", plain(plan)));
    }
    if let Some(pace) = row.pace_mark {
        details.push(format!("Pace · {:.0}%", pace * 100.0));
    }
    if row.stale {
        details.push("Last known usage · stale".into());
    }
    details
}

pub fn metric_inspector(row: &DashboardRow) -> Vec<String> {
    let mut details = Vec::new();
    if let Some(limit) = row.inspector_limit() {
        details.push(caption("Limit", limit));
    }
    if let Some(plan) = &row.plan {
        details.push(caption("Plan", plan));
    }
    if row.stale {
        details.push("Last known usage · stale".into());
    }
    details
}
pub const ALL_CLEAR: &str = "All clear";

pub fn caption(first: impl AsRef<str>, second: impl AsRef<str>) -> String {
    join_captions(&[first.as_ref(), second.as_ref()])
}

pub fn join_captions(parts: &[impl std::borrow::Borrow<str>]) -> String {
    plain(parts.join(" · "))
}

pub fn waiting(label: &str) -> String {
    caption(label, "Waiting for usage")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllUsageRow {
    pub provider: String,
    pub account_label: String,
    pub reading: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllUsageGroup {
    pub provider: String,
    pub rows: Vec<AllUsageRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AllUsageTable {
    pub groups: Vec<AllUsageGroup>,
}

pub fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

pub fn pad_display(text: &str, width: usize) -> String {
    let missing = width.saturating_sub(display_width(text));
    format!("{text}{}", " ".repeat(missing))
}

fn wrapped(text: &str, width: usize) -> Vec<String> {
    if width == 0 || display_width(text) <= width {
        return vec![text.to_owned()];
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > width && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        line.push(ch);
        used += w;
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

impl AllUsageTable {
    pub fn new(rows: impl IntoIterator<Item = AllUsageRow>) -> Self {
        let mut groups: Vec<AllUsageGroup> = Vec::new();
        for row in rows {
            match groups
                .iter_mut()
                .find(|group| group.provider == row.provider)
            {
                Some(group) => group.rows.push(row),
                None => groups.push(AllUsageGroup {
                    provider: row.provider.clone(),
                    rows: vec![row],
                }),
            }
        }
        Self { groups }
    }

    pub fn account_width(&self) -> usize {
        self.groups
            .iter()
            .flat_map(|group| &group.rows)
            .map(|row| display_width(&row.account_label))
            .max()
            .unwrap_or(0)
            .max(display_width("Account"))
    }

    pub fn reading_width(&self) -> usize {
        self.groups
            .iter()
            .flat_map(|group| &group.rows)
            .map(|row| display_width(&row.reading))
            .max()
            .unwrap_or(0)
            .max(display_width("Reading"))
    }

    pub fn render(&self, width: usize) -> Vec<String> {
        let reading_w = self.reading_width();
        let value_w = self
            .groups
            .iter()
            .flat_map(|group| &group.rows)
            .map(|row| display_width(&row.value))
            .max()
            .unwrap_or(0)
            .max(display_width("Value"));
        let account_w = if width == 0 {
            self.account_width()
        } else {
            self.account_width()
                .min(width.saturating_sub(reading_w + value_w + 6).max(1))
        };
        let mut lines = Vec::new();
        for group in &self.groups {
            lines.push(group.provider.clone());
            lines.push(format!(
                "  {}  {}  Value",
                pad_display("Account", account_w),
                pad_display("Reading", reading_w)
            ));
            for row in &group.rows {
                render_row(&mut lines, row, account_w, reading_w);
            }
        }
        lines
    }
}

fn render_row(lines: &mut Vec<String>, row: &AllUsageRow, account_w: usize, reading_w: usize) {
    let chunks = wrapped(&row.account_label, account_w);
    for (index, chunk) in chunks.iter().enumerate() {
        if index == 0 {
            lines.push(format!(
                "  {}  {}  {}",
                pad_display(chunk, account_w),
                pad_display(&row.reading, reading_w),
                row.value
            ));
        } else {
            lines.push(format!("  {}", pad_display(chunk, account_w)));
        }
    }
}
