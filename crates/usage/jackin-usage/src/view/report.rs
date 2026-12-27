// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

use jackin_core::{Sha256, Timestamp};

use super::card::{self, reset_phrase};
use super::model::{
    AccountQuota, Attention, Currency, Note, OfferState, ProviderGroup, Unit, UsageView, short_id,
};
use super::render::{Ctx, Depth, Line, Report, Span, Tone};
use super::text::{self, DeadlineKind, Part};
use super::{ViewFilter, accounts, balances, build::balance, expected, first, observed, priority};
use crate::accounts::{FailureKind, SnapshotBundle, credit_history, credit_identity};
use crate::fx;
use crate::quota::claude::expiring_credit_resources;
use crate::state::{AcquisitionMode, FreshnessState, LastOutcome};

const TAG_WIDTH: usize = 10;
const DETAIL_INDENT: usize = 12;
const BANNER: &str = "Saved readings only; no provider or credential access.";
const STALE_TAG: &str = "Stale";
const BROWSER_TAG: &str = "Browser";
const HOOK_TAG: &str = "Hook";
const TITLE_INDENT: usize = 2;
const REFRESH_COMMAND: &str = "jackin usage refresh";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttentionText {
    pub tag: &'static str,
    pub tone: Tone,
    pub subject: String,
    pub detail: String,
    pub command: Option<String>,
}

pub fn report(view: &UsageView, ctx: &Ctx, kind: Report) -> Vec<Line> {
    report_with_losses(view, ctx, kind, &[])
}

#[derive(Debug)]
pub struct ExpiredCredit {
    account: uuid::Uuid,
    ledger_key: String,
    amount: f64,
    unit: Unit,
    at: Timestamp,
    observed: Option<(Timestamp, AcquisitionMode)>,
    historical: bool,
}

impl ExpiredCredit {
    pub fn ledger_key(&self) -> &str {
        &self.ledger_key
    }
}

pub fn expired_balances(
    view: &UsageView,
    bundle: &SnapshotBundle,
    filter: &ViewFilter,
) -> Vec<ExpiredCredit> {
    let mut losses: BTreeMap<String, ExpiredCredit> = BTreeMap::new();
    let selected = balances::selected_rows(view, true);
    for (_, ((account, fetched_at, payload), _)) in bundle.selected(filter) {
        let Some(snapshot) = payload else {
            continue;
        };
        let projected = expiring_credit_resources(snapshot, account.provider);
        let current = projected["resources"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.as_str(), value, false));
        let prior = credit_history(snapshot).map(|(key, value)| (key, value, true));
        let fallback = || {
            bundle
                .identities
                .get(&account.id)
                .cloned()
                .or_else(|| {
                    let (_, quota) = view.account(account.id)?;
                    balances::duplicate_cluster(quota).map(|id| id.to_string())
                })
                .unwrap_or_else(|| account.id.to_string())
        };
        for (key, resource, historical) in
            prior
                .chain(current)
                .flat_map(|(key, resource, historical)| {
                    crate::quota::claude::loss_resources(resource)
                        .map(move |loss| (key, loss, historical))
                })
        {
            let resource = resource.as_ref();
            let source = resource["credit_source"].as_str().unwrap_or(key);
            let metric = resource["credit_metric"].as_str().unwrap_or(key);
            if account.preferences.hidden.contains(key)
                || account.preferences.hidden.contains(source)
                || account.preferences.hidden.contains(metric)
            {
                continue;
            }
            if !historical
                && !selected
                    .iter()
                    .any(|(name, row)| name == key && row.account_id == account.id)
            {
                continue;
            }
            let Some(Note::Balance {
                amount_at_risk_verified: true,
                amount,
                unit,
                expires_at: Some(at),
                observed,
                ..
            }) = balance(key, resource)
            else {
                continue;
            };
            if amount < 0.0 || !amount.is_finite() || at > view.now {
                continue;
            }
            let (wallet, kind) = credit_identity(key, resource);
            let wallet = wallet.map_or_else(&fallback, str::to_owned);
            let identity = format!(
                "{}:{}:{wallet}:{}:{kind}",
                account.provider.as_str(),
                wallet.len(),
                at.0
            );
            let ledger_key = Sha256::of(identity.as_bytes()).as_str().to_owned();
            let observed = observed.or_else(|| {
                let at = if historical {
                    resource["last_observed_at"].as_i64()
                } else {
                    *fetched_at
                }?;
                Some((Timestamp(at), account.acquisition))
            });
            if amount == 0.0 && observed.is_none_or(|(stamp, _)| stamp >= at) {
                continue;
            }
            let rank = (observed.map(|(at, _)| at.0), !historical);
            if losses
                .get(&ledger_key)
                .is_none_or(|old| rank > (old.observed.map(|(at, _)| at.0), !old.historical))
            {
                losses.insert(
                    ledger_key.clone(),
                    ExpiredCredit {
                        account: account.id,
                        ledger_key,
                        amount,
                        unit,
                        at,
                        observed,
                        historical,
                    },
                );
            }
        }
    }
    let mut losses: Vec<_> = losses
        .into_values()
        .filter(|loss| loss.amount > 0.0)
        .collect();
    losses.sort_by_key(|loss| (loss.at.0, loss.account));
    losses
}

pub fn historical_credit_lines(
    view: &UsageView,
    ctx: &Ctx,
    account: &AccountQuota,
    losses: &[ExpiredCredit],
) -> Vec<Line> {
    losses
        .iter()
        .filter(|loss| loss.historical && loss.account == account.id)
        .flat_map(|loss| {
            text::wrap(
                Vec::new(),
                2,
                &[Part::new(loss_description(view, account, loss), Tone::Warn)],
                ctx.columns(),
            )
        })
        .collect()
}

fn loss_description(view: &UsageView, account: &AccountQuota, loss: &ExpiredCredit) -> String {
    let mut detail = balances::loss_text(loss.amount, loss.unit, loss.at, view);
    if loss.historical {
        detail.push_str(" · last known balance");
    }
    if let Some(age) = balances::stale_age(loss.observed, account, view.now) {
        detail.push_str(&format!(" · stale {}", text::rel(age)));
    }
    detail
}

fn loss_alert(view: &UsageView, loss: &ExpiredCredit) -> Option<CliAttentionRow> {
    let (group, account) = view.account(loss.account)?;
    let command = balances::stale_age(loss.observed, account, view.now).and_then(|_| {
        balances::renew_command(
            loss.observed.map_or(account.acquisition, |(_, mode)| mode),
            account.id,
            account.acquisition,
            view.organization.as_deref(),
        )
    });
    Some(CliAttentionRow {
        tag: "LOST",
        tone: Tone::Warn,
        provider: group.name,
        account: text::account_identity_text(group, account),
        detail: loss_description(view, account, loss),
        command,
        deadline_at: None,
    })
}

pub fn report_with_losses(
    view: &UsageView,
    ctx: &Ctx,
    kind: Report,
    losses: &[ExpiredCredit],
) -> Vec<Line> {
    let depth = if kind == Report::Details {
        Depth::Full
    } else {
        Depth::Summary
    };
    let mut lines = title(view, kind, ctx);
    if kind == Report::Snapshot {
        lines.extend(text::wrap(
            Vec::new(),
            0,
            &[Part::new(BANNER, Tone::Dim)],
            ctx.columns(),
        ));
    }
    let candidates = if kind == Report::Details {
        Vec::new()
    } else {
        priority::spend_priority_candidates(view)
    };
    if kind != Report::Details {
        let announcements = expected::announcement_lines(view, ctx.columns());
        if !announcements.is_empty() {
            lines.push(Line::blank());
            lines.extend(announcements);
        }
        let summary = first::dashboard_summary_lines(view, *ctx, &candidates);
        if !summary.is_empty() {
            lines.push(Line::blank());
            lines.extend(summary);
        }
    }
    let mut before = Vec::new();
    if kind != Report::Details {
        before.extend(render_attention(view, *ctx, losses));
    }
    before.extend(stale_lines(view, ctx));
    if !before.is_empty() {
        lines.push(Line::blank());
        lines.extend(before);
    }
    if kind != Report::Details {
        let spend = priority::dashboard_priority_lines(view, *ctx, &candidates);
        if !spend.is_empty() {
            lines.push(Line::blank());
            lines.extend(spend);
        }
        let observed = observed::observed_lines(view, ctx.columns());
        if !observed.is_empty() {
            lines.push(Line::blank());
            lines.extend(observed);
        }
    }
    if kind != Report::Details && ctx.width >= accounts::ACCOUNTS_TABLE_MIN_WIDTH {
        for section in [
            accounts::accounts_lines(view, ctx),
            balances::active_balance_lines(view, *ctx),
            missing_email_lines(view, *ctx),
        ] {
            if !section.is_empty() {
                lines.push(Line::blank());
                lines.extend(section);
            }
        }
        return lines;
    }
    if kind != Report::Details {
        lines.extend(subscription_card_lines(view, *ctx, depth));
        let bal_lines = balances::balances_card_lines(view, *ctx);
        if !bal_lines.is_empty() {
            lines.push(Line::blank());
            lines.extend(bal_lines);
        }
        let email_lines = missing_email_lines(view, *ctx);
        if !email_lines.is_empty() {
            lines.push(Line::blank());
            lines.extend(email_lines);
        }
        return lines;
    }
    for group in &view.groups {
        if group.accounts.is_empty() {
            continue;
        }
        lines.push(Line::blank());
        lines.push(card::heading(group.name, group.accounts.len(), ctx));
        for (position, account) in group.accounts.iter().enumerate() {
            if position > 0 {
                lines.push(Line::blank());
            }
            lines.extend(card::card(account, view, ctx, depth));
        }
    }
    lines
}

fn subscription_card_lines(view: &UsageView, ctx: Ctx, depth: Depth) -> Vec<Line> {
    let sub_groups: Vec<_> = view
        .groups
        .iter()
        .filter_map(|group| {
            let visible: Vec<&AccountQuota> = group
                .accounts
                .iter()
                .filter(|account| account.is_subscription_account(group.provider))
                .collect();
            (!visible.is_empty()).then_some((group, visible))
        })
        .collect();
    if sub_groups.is_empty() {
        return Vec::new();
    }
    let sub_count: usize = sub_groups.iter().map(|(_, accs)| accs.len()).sum();
    let mut lines = vec![
        Line::blank(),
        Line::of(vec![Span::strong(format!("Subscriptions ({sub_count})"))]),
    ];
    for (group, visible) in sub_groups {
        lines.push(Line::blank());
        lines.push(card::heading(group.name, visible.len(), &ctx));
        for (position, account) in visible.iter().enumerate() {
            if position > 0 {
                lines.push(Line::blank());
            }
            lines.extend(card::card(account, view, &ctx, depth));
        }
    }
    lines
}

pub fn title(view: &UsageView, kind: Report, ctx: &Ctx) -> Vec<Line> {
    let word = match kind {
        Report::Usage => "Usage",
        Report::Snapshot => "Usage snapshot",
        Report::Details => "Usage details",
    };
    let offset = text::offset_label(view.utc_offset_secs);
    let stamps = [
        text::full_date(view.now, view.now, view.utc_offset_secs, true),
        format!(
            "{} {}",
            text::date(view.now, view.now, view.utc_offset_secs),
            text::clock(view.now, view.now, view.utc_offset_secs)
        ),
    ];
    let mut lines = Vec::new();
    for stamp in stamps {
        let mut parts = vec![
            Part::new(word, Tone::Strong),
            Part::new(format!("{stamp} ({offset})"), Tone::Plain),
        ];
        if let Some(organization) = &view.organization {
            parts.push(Part::new(
                format!("organization {organization}"),
                Tone::Plain,
            ));
        }
        parts.push(Part::new(
            text::plural(view.account_count(), "account"),
            Tone::Plain,
        ));
        parts.push(Part::new(
            text::plural(view.groups.len(), "provider"),
            Tone::Plain,
        ));
        lines = text::wrap(Vec::new(), TITLE_INDENT, &parts, ctx.columns());
        if lines.len() == 1 {
            break;
        }
    }
    lines
}

fn age_range_banner(
    tag: &str,
    tone: Tone,
    ages: &[i64],
    total: usize,
    verb: &str,
    command: Option<&str>,
    ctx: Ctx,
) -> Vec<Line> {
    let (Some(youngest), Some(oldest)) = (ages.first(), ages.last()) else {
        return Vec::new();
    };
    let who = if ages.len() < total {
        format!("{} of {total} readings", ages.len())
    } else if total == 1 {
        "the reading".to_owned()
    } else {
        format!("all {total} readings")
    };
    let (near, far) = (text::rel(*youngest), text::rel(*oldest));
    let range = if near == far {
        near
    } else {
        format!("{near} to {far}")
    };
    let mut parts = vec![Part::new(format!("{who}, {verb} {range} ago"), Tone::Plain)];
    if let Some(cmd) = command {
        parts.push(Part::new(cmd, Tone::Plain).atom(cmd));
    }
    text::wrap(
        vec![Span::new(tag, tone), Span::plain("  ")],
        text::width(tag) + 2,
        &parts,
        ctx.columns(),
    )
}

pub fn stale_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    let refresh_command = text::scoped_command(REFRESH_COMMAND, view.organization.as_deref());
    let mut lines = age_range_banner(
        STALE_TAG,
        Tone::Warn,
        &view.refreshable_stale_ages(),
        view.refreshable_count(),
        "fetched",
        Some(&refresh_command),
        *ctx,
    );
    let browser_stale: Vec<_> = view
        .accounts()
        .filter(|(_, account)| {
            account.acquisition == AcquisitionMode::BrowserCapture
                && account.age(view.now).is_some_and(|age| age >= 86_400)
                && !matches!(
                    account.freshness,
                    FreshnessState::NeverRead | FreshnessState::Fresh { .. }
                )
        })
        .collect();
    if !browser_stale.is_empty() {
        let mut ages: Vec<_> = browser_stale
            .iter()
            .filter_map(|(_, account)| account.age(view.now))
            .collect();
        ages.sort_unstable();
        let youngest = text::rel(ages[0]);
        let oldest = text::rel(*ages.last().unwrap_or(&ages[0]));
        let range = if youngest == oldest {
            youngest
        } else {
            format!("{youngest} to {oldest}")
        };
        let who = text::plural(browser_stale.len(), "account");
        let command = if let [(_, account)] = browser_stale.as_slice() {
            text::capture_command(account.id, text::IdForm::Hyphenated)
        } else {
            "jackin usage capture <id>".to_owned()
        };

        let parts = vec![
            Part::new(format!("{who}, captured {range} ago"), Tone::Plain),
            Part::new(&command, Tone::Plain).atom(command),
        ];
        lines.extend(text::wrap(
            vec![Span::new(BROWSER_TAG, Tone::Warn), Span::plain("  ")],
            text::width(BROWSER_TAG) + 2,
            &parts,
            ctx.columns(),
        ));
    }
    let awaiting: Vec<_> = view
        .accounts()
        .filter(|(_, account)| {
            account.acquisition == AcquisitionMode::BrowserCapture
                && matches!(account.freshness, FreshnessState::NeverRead)
        })
        .collect();
    if !awaiting.is_empty() {
        let command = if let [(_, account)] = awaiting.as_slice() {
            text::capture_command(account.id, text::IdForm::Hyphenated)
        } else {
            "jackin usage capture <id>".to_owned()
        };
        let parts = vec![
            Part::new(
                format!(
                    "{} awaiting capture",
                    text::plural(awaiting.len(), "account")
                ),
                Tone::Plain,
            ),
            Part::new(command.clone(), Tone::Plain).atom(command),
        ];
        lines.extend(text::wrap(
            vec![Span::new(BROWSER_TAG, Tone::Warn), Span::plain("  ")],
            text::width(BROWSER_TAG) + 2,
            &parts,
            ctx.columns(),
        ));
    }
    let hook_total = view
        .accounts()
        .filter(|(_, account)| account.acquisition == AcquisitionMode::PushStatusLine)
        .count();
    lines.extend(age_range_banner(
        HOOK_TAG,
        Tone::Dim,
        &view.hook_stale_ages(),
        hook_total,
        "updated",
        None,
        *ctx,
    ));
    lines
}

pub fn attention_entries(view: &UsageView) -> impl Iterator<Item = AttentionText> + '_ {
    view.attention
        .iter()
        .filter_map(|item| attention_text(view, item))
}

pub fn attention_heading(count: usize) -> String {
    format!("Needs attention ({count})")
}

struct CliAttentionRow {
    tag: &'static str,
    tone: Tone,
    provider: &'static str,
    account: String,
    detail: String,
    command: Option<String>,
    deadline_at: Option<Timestamp>,
}

fn cli_failure_row(view: &UsageView, id: uuid::Uuid) -> Option<CliAttentionRow> {
    let (group, account) = view.account(id)?;
    let LastOutcome::Failed {
        kind,
        message,
        retry_at,
        failed_at,
        ..
    } = &account.outcome
    else {
        return None;
    };
    let command = text::failure_recovery_command(account, text::IdForm::Hyphenated);
    let mut detail = message.clone();
    if command.is_some()
        && account.acquisition == AcquisitionMode::BrowserCapture
        && !message.to_ascii_lowercase().contains("browser capture")
    {
        detail.push_str(" · browser capture needed");
    }
    if let Some(at) = failed_at {
        let date = text::date(Timestamp(*at), view.now, view.utc_offset_secs);
        detail.push_str(&format!(" · since {date}"));
    }
    if let Some(at) = retry_at {
        let at = Timestamp(*at);
        let date = text::deadline_date(at, view.now, view.utc_offset_secs);
        match account.acquisition {
            AcquisitionMode::PolledApi if command.is_some() => {}
            AcquisitionMode::PolledApi if at > view.now => {
                let left = text::rel(at.0.saturating_sub(view.now.0));
                detail.push_str(&format!(" · next retry in {left} · {date}"));
            }
            AcquisitionMode::PolledApi => {
                detail.push_str(&format!(" · retry due since {date}"));
            }
            AcquisitionMode::BrowserCapture
                if *kind == FailureKind::RateLimited && at > view.now =>
            {
                detail.push_str(&format!(" · capture held until {date}"));
            }
            AcquisitionMode::BrowserCapture | AcquisitionMode::PushStatusLine => {}
        }
    }
    Some(CliAttentionRow {
        tag: "FAILING",
        tone: Tone::Crit,
        provider: group.name,
        account: text::account_identity_text(group, account),
        detail,
        command,
        deadline_at: None,
    })
}

fn cli_expiry_row(view: &UsageView, item: &Attention, id: uuid::Uuid) -> Option<CliAttentionRow> {
    let (group, account) = view.account(id)?;
    let entry = attention_text(view, item)?;
    Some(CliAttentionRow {
        tag: entry.tag,
        tone: entry.tone,
        provider: group.name,
        account: text::account_identity_text(group, account),
        detail: entry.detail,
        command: entry.command,
        deadline_at: None,
    })
}

fn balance_alerts(
    view: &UsageView,
    wallets: &[(String, balances::BalanceRow)],
) -> Vec<CliAttentionRow> {
    let mut rows = Vec::new();
    for (group, account) in view.accounts() {
        for note in &account.notes {
            let Note::Balance {
                key,
                label,
                amount,
                unit,
                expires_at,
                observed,
                ..
            } = note
            else {
                continue;
            };
            if !wallets
                .iter()
                .any(|(name, row)| name == key && row.account_id == account.id)
            {
                continue;
            }
            let age = balances::stale_age(*observed, account, view.now);
            if age.is_none()
                || expires_at.is_some_and(|at| at <= view.now)
                || view.attention.iter().any(|item| matches!(item, Attention::ExpiringBalance {account: id, key: name} if *id == account.id && name == key))
            {
                continue;
            }
            let detail = format!("{label} {}", text::amount(*amount, *unit));
            rows.push(CliAttentionRow {
                tag: "STALE",
                tone: Tone::Warn,
                provider: group.name,
                account: text::account_identity_text(group, account),
                detail: age.map_or_else(
                    || detail.clone(),
                    |age| format!("{detail} · stale {}", text::rel(age)),
                ),
                command: age.and_then(|_| {
                    balances::renew_command(
                        observed.map_or(account.acquisition, |(_, mode)| mode),
                        account.id,
                        account.acquisition,
                        view.organization.as_deref(),
                    )
                }),
                deadline_at: None,
            });
        }
    }
    rows
}

fn cli_attention_rows(view: &UsageView, losses: &[ExpiredCredit]) -> Vec<CliAttentionRow> {
    let wallets = balances::selected_rows(view, true);
    let mut rows = Vec::new();
    for item in &view.attention {
        match item {
            Attention::Failing { account } => {
                rows.extend(cli_failure_row(view, *account));
            }
            Attention::Claimable { accounts, meter } => {
                let Some(first_id) = accounts.first() else {
                    continue;
                };
                let Some((group, account)) = view.account(*first_id) else {
                    continue;
                };
                let Some((label, amount, unit, expires_at, detail)) =
                    account.notes.iter().find_map(|note| match note {
                        Note::Offer {
                            key,
                            label,
                            state: OfferState::Eligible,
                            amount,
                            unit,
                            expires_at,
                            detail,
                        } if key == meter => {
                            Some((label.clone(), *amount, *unit, *expires_at, detail.clone()))
                        }
                        _ => None,
                    })
                else {
                    continue;
                };
                let amount_text = amount.map(|value| match unit {
                    Some(Unit::Money(currency)) if currency != Currency::USD => {
                        let base = text::money(value, currency);
                        match fx::to_usd(value, currency) {
                            Some(usd) => format!("{base} ≈ {}", text::money(usd, Currency::USD)),
                            None => base,
                        }
                    }
                    Some(unit) => text::amount(value, unit),
                    None => text::number(value),
                });
                let detail_text = match detail.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
                    Some(detail) => match amount_text {
                        Some(amount) if !detail.contains(amount.as_str()) => {
                            format!("{label} · {detail} ({amount})")
                        }
                        _ => format!("{label} · {detail}"),
                    },
                    None => match amount_text {
                        Some(amount) => format!("{label} · claim {amount}"),
                        None => format!("{label} · claimable"),
                    },
                };
                rows.push(CliAttentionRow {
                    tag: "CLAIMABLE",
                    tone: Tone::Warn,
                    provider: group.name,
                    account: text::account_identity_text(group, account),
                    detail: detail_text,
                    command: None,
                    deadline_at: expires_at,
                });
            }
            Attention::Duplicate { accounts, remove } => {
                let Some((group, remove_account)) = view
                    .account(*remove)
                    .or_else(|| accounts.first().and_then(|id| view.account(*id)))
                else {
                    continue;
                };
                let others: Vec<String> = accounts
                    .iter()
                    .filter(|id| **id != *remove)
                    .map(|id| format!("#{}", short_id(*id)))
                    .collect();
                let detail = if others.is_empty() {
                    "Duplicate connected account".to_owned()
                } else {
                    format!("Duplicate of {}", others.join(", "))
                };
                rows.push(CliAttentionRow {
                    tag: "DUPLICATE",
                    tone: Tone::Warn,
                    provider: group.name,
                    account: text::account_identity_text(group, remove_account),
                    detail,
                    command: Some(text::remove_command(*remove, text::IdForm::Hyphenated)),
                    deadline_at: None,
                });
            }
            Attention::ExpiringBalance { account, key } => {
                if wallets
                    .iter()
                    .any(|(name, row)| name == key && row.account_id == *account)
                {
                    rows.extend(cli_expiry_row(view, item, *account));
                }
            }
            Attention::NearLimit { .. } => {}
        }
    }
    rows.extend(balance_alerts(view, &wallets));
    rows.extend(losses.iter().filter_map(|loss| loss_alert(view, loss)));
    for (group, account) in view.accounts() {
        if matches!(account.outcome, LastOutcome::Ok)
            && account.acquisition == AcquisitionMode::BrowserCapture
            && matches!(account.freshness, FreshnessState::NeverRead)
        {
            rows.push(CliAttentionRow {
                tag: "CAPTURE",
                tone: Tone::Warn,
                provider: group.name,
                account: text::account_identity_text(group, account),
                detail: "Browser capture needed".to_owned(),
                command: Some(text::capture_command(account.id, text::IdForm::Hyphenated)),
                deadline_at: None,
            });
        }
    }
    rows.sort_by_key(|row| match row.tag {
        "FAILING" => 0,
        "CLAIMABLE" => 1,
        "DUPLICATE" => 2,
        _ => 3,
    });
    rows
}

pub fn attention_lines(view: &UsageView, ctx: &Ctx) -> Vec<Line> {
    render_attention(view, *ctx, &[])
}

fn render_attention(view: &UsageView, ctx: Ctx, losses: &[ExpiredCredit]) -> Vec<Line> {
    let entries = cli_attention_rows(view, losses);
    if entries.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::of(vec![Span::strong(attention_heading(
        entries.len(),
    ))])];
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            lines.push(Line::blank());
        }
        let prefix = vec![
            Span::new(text::pad(entry.tag, TAG_WIDTH), entry.tone),
            Span::plain("  "),
        ];
        let indent = " ".repeat(DETAIL_INDENT);
        lines.extend(text::wrap_hanging(
            prefix,
            &indent,
            &[
                Part::new(entry.provider, Tone::Plain),
                Part::new(&entry.account, Tone::Plain),
            ],
            ctx.columns(),
        ));
        let mut detail_parts = vec![Part::new(&entry.detail, Tone::Plain)];
        if let Some(at) = entry.deadline_at {
            let (in_cell, date_cell) = text::deadline_cells(
                Some(at),
                view.now,
                view.utc_offset_secs,
                DeadlineKind::Attention,
            );
            let in_text: String = in_cell.spans.iter().map(|s| s.text.as_str()).collect();
            let in_tone = in_cell.spans.first().map_or(Tone::Dim, |s| s.tone);
            let date_text: String = date_cell.spans.iter().map(|s| s.text.as_str()).collect();
            let summary = if at > view.now {
                format!("in {in_text} · {date_text}")
            } else {
                format!("{in_text} · {date_text}")
            };
            detail_parts.push(Part::new(summary, in_tone));
        }
        lines.extend(text::wrap_hanging(
            vec![Span::plain(&indent)],
            &indent,
            &detail_parts,
            ctx.columns(),
        ));
        if let Some(cmd) = &entry.command {
            let cmd_w = text::width(cmd);
            if 2 + cmd_w <= ctx.columns() {
                let indent = ctx.columns().saturating_sub(2 + cmd_w).min(DETAIL_INDENT);
                let lead = if indent > 0 {
                    vec![Span::plain(" ".repeat(indent)), Span::dim("↳ ")]
                } else {
                    vec![Span::dim("↳ ")]
                };
                lines.extend(text::wrap(
                    lead,
                    indent + 2,
                    &[Part::new(cmd, Tone::Plain).atom(cmd)],
                    ctx.columns(),
                ));
            } else {
                lines.extend(text::wrap(
                    Vec::new(),
                    0,
                    &[Part::new(cmd, Tone::Plain).atom(cmd)],
                    ctx.columns(),
                ));
            }
        }
    }
    lines
}

fn missing_email_lines(view: &UsageView, ctx: Ctx) -> Vec<Line> {
    let mut lines = Vec::new();
    for (group, quota) in view.accounts() {
        if !quota.has_missing_email() {
            continue;
        }
        let command = text::set_email_command(quota.id, text::IdForm::Hyphenated);
        let subject = text::missing_email_subject(group.provider, group.name, quota);
        lines.extend(text::wrap(
            Vec::new(),
            TITLE_INDENT,
            &[
                Part::new(format!("! {subject} has no email · {command}"), Tone::Warn)
                    .atom(quota.id.hyphenated().to_string()),
            ],
            ctx.columns(),
        ));
    }
    lines
}

fn subject(group: &ProviderGroup, account: &AccountQuota, shorts: &[String]) -> String {
    if shorts.is_empty() && !account.is_duplicate() {
        return format!(
            "{} · {}",
            group.name,
            text::account_identity_text(group, account)
        );
    }
    let base = if account.concealed {
        account.label.clone()
    } else {
        let compact = text::compact_account_label(group.provider, group.name, &account.label);
        let trimmed = compact.trim();
        let nickname = (!trimmed.is_empty()
            && !group.provider.is_generic_placeholder_label(trimmed))
        .then_some(trimmed);
        crate::accounts::format_account_display(account.email.as_deref(), nickname.unwrap_or(""))
    };
    let mut subject = format!("{} · {base}", group.name);
    for short in shorts {
        subject.push_str(" #");
        subject.push_str(short);
    }
    subject
}

pub fn attention_text(view: &UsageView, item: &Attention) -> Option<AttentionText> {
    match item {
        Attention::Failing { account } => {
            let (group, account) = view.account(*account)?;
            let LastOutcome::Failed {
                message, retry_at, ..
            } = &account.outcome
            else {
                return None;
            };
            let shorts: Vec<String> = account
                .is_duplicate()
                .then(|| account.short())
                .into_iter()
                .collect();
            let mut command = None;
            let detail = match (
                retry_at,
                text::failure_recovery_command(account, text::IdForm::Hyphenated),
            ) {
                (Some(_), Some(run)) => {
                    let detail = format!("{message} · run: {run}");
                    command = Some(run);
                    detail
                }
                (Some(at), None) if *at <= view.now.0 => format!(
                    "{message} · retry due since {}",
                    text::clock(Timestamp(*at), view.now, view.utc_offset_secs)
                ),
                (Some(at), None) => {
                    format!("{message} · next retry in {}", text::rel(*at - view.now.0))
                }
                (None, _) => message.clone(),
            };
            Some(AttentionText {
                tag: "FAILING",
                tone: Tone::Crit,
                subject: subject(group, account, &shorts),
                detail,
                command,
            })
        }
        Attention::NearLimit { accounts, meter } => {
            let (group, first) = view.account(*accounts.first()?)?;
            let found = first.meters().find(|candidate| &candidate.name == meter)?;
            let shorts: Vec<String> = if first.is_duplicate() || accounts.len() > 1 {
                accounts.iter().copied().map(short_id).collect()
            } else {
                Vec::new()
            };
            Some(AttentionText {
                tag: "NEAR LIMIT",
                tone: Tone::Crit,
                subject: subject(group, first, &shorts),
                detail: format!(
                    "{} {} used · {}",
                    found.name,
                    text::percent(found.fraction()),
                    reset_phrase(found.resets_at, view, true)
                ),
                command: None,
            })
        }
        Attention::ExpiringBalance { account, key } => {
            let (group, account) = view.account(*account)?;
            let note = account.notes.iter().find_map(|note| match note {
                Note::Balance {
                    key: known,
                    label,
                    amount,
                    unit,
                    expires_at: Some(at),
                    observed,
                    amount_at_risk_verified,
                    parts,
                    ..
                } if known == key => Some((
                    label.clone(),
                    parts.first().map_or(*amount, |(_, value)| *value),
                    *unit,
                    *at,
                    *observed,
                    *amount_at_risk_verified,
                )),
                _ => None,
            })?;
            let (label, amount, unit, at, observed, verified) = note;
            let risk = if verified {
                ""
            } else {
                " · amount at risk not verified"
            };
            let age = balances::stale_age(observed, account, view.now);
            let stale = age.map_or_else(String::new, |age| format!(" · stale {}", text::rel(age)));
            let shorts: Vec<String> = account
                .is_duplicate()
                .then(|| account.short())
                .into_iter()
                .collect();
            let days = at.0.saturating_sub(view.now.0) / 86_400;
            let relative = if at <= view.now {
                "passed, check balance".to_owned()
            } else if days >= 1 {
                format!("in {days}d")
            } else {
                "in <1d".to_owned()
            };
            Some(AttentionText {
                tag: "EXPIRING",
                tone: Tone::Warn,
                subject: subject(group, account, &shorts),
                detail: format!(
                    "{label} {}{stale}{risk} · {} {} ({relative})",
                    text::amount(amount, unit),
                    if at <= view.now {
                        "deadline"
                    } else {
                        "expires"
                    },
                    text::date(at, view.now, view.utc_offset_secs)
                ),
                command: age.and_then(|_| {
                    balances::renew_command(
                        observed.map_or(account.acquisition, |(_, mode)| mode),
                        account.id,
                        account.acquisition,
                        view.organization.as_deref(),
                    )
                }),
            })
        }
        Attention::Claimable { accounts, meter } => claimable_text(view, accounts, meter),
        Attention::Duplicate { accounts, remove } => {
            let (group, first) = view.account(*accounts.first()?)?;
            let shorts: Vec<String> = accounts.iter().copied().map(short_id).collect();
            let command = text::remove_command(*remove, text::IdForm::Hyphenated);
            Some(AttentionText {
                tag: "DUPLICATE",
                tone: Tone::Warn,
                subject: subject(group, first, &shorts),
                detail: command.clone(),
                command: Some(command),
            })
        }
    }
}

fn claimable_text(view: &UsageView, accounts: &[uuid::Uuid], meter: &str) -> Option<AttentionText> {
    let (group, account) = view.account(*accounts.first()?)?;
    let note = account.notes.iter().find_map(|note| match note {
        Note::Offer {
            key,
            label,
            state: OfferState::Eligible,
            amount,
            unit,
            expires_at,
            detail,
        } if key == meter => Some((label.clone(), *amount, *unit, *expires_at, detail.clone())),
        _ => None,
    })?;
    let (label, amount, unit, expires_at, detail) = note;
    let shorts: Vec<String> = if account.is_duplicate() {
        accounts.iter().copied().map(short_id).collect()
    } else {
        Vec::new()
    };
    let amount_text = amount.map(|value| match unit {
        Some(unit) => text::amount(value, unit),
        None => text::number(value),
    });
    let date = expires_at.map(|at| text::date(at, view.now, view.utc_offset_secs));
    let detail_text = match detail.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(detail) => {
            let mut parts = vec![label, detail.to_owned()];
            if let Some(amount) = &amount_text
                && !detail.contains(amount.as_str())
            {
                parts.push(amount.clone());
            }
            if let Some(date) = date {
                parts.push(format!("expires {date}"));
            }
            parts.join(" · ")
        }
        None => match (amount_text, date) {
            (Some(amount), Some(date)) => format!("{label} · claim {amount} before {date}"),
            (Some(amount), None) => format!("{label} · claim {amount}"),
            (None, Some(date)) => format!("{label} · claim before {date}"),
            (None, None) => format!("{label} · claimable"),
        },
    };
    Some(AttentionText {
        tag: "CLAIMABLE",
        tone: Tone::Warn,
        subject: subject(group, account, &shorts),
        detail: detail_text,
        command: None,
    })
}
