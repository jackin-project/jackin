// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::accounts::{AccountRegistry, FailureKind, UsageProvider};
use jackin_usage::export::{
    EXPORT_SCHEMA, RefreshSummaryExport, UsageExportReport, export_account,
};
use jackin_usage::view::{self, Ctx, Line, Report, Span, Tone, UsageView, ViewFilter, render};
use jackin_usage::{LastOutcome, RecoveryAction, SkipReason};
use std::sync::Arc;

use super::{RefreshOutcome, database, failure, local, providers, selected};
use crate::app::App;
use crate::cli::UsageFilter;
use crate::error::CommandError;

pub(in crate::commands) async fn overview(app: &mut App, json: bool) -> Result<(), CommandError> {
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    if json {
        let snapshots = db
            .as_ref()
            .map(AccountRegistry::snapshots)
            .transpose()
            .map_err(failure)?
            .unwrap_or_default();
        let now = app.deps.host.clock.now().0;
        let catalog = providers::catalog(snapshots.iter().map(|(account, _, _)| account.provider));
        let mut accounts = Vec::with_capacity(snapshots.len());
        if let Some(db) = db.as_ref() {
            for (account, at, payload) in &snapshots {
                let fault = db.failure(account.id).map_err(failure)?;
                let outcome = LastOutcome::from_stored(fault.as_ref(), payload.as_ref(), None);
                accounts.push(export_account(account, *at, payload.as_ref(), outcome, now));
            }
        }
        let report = UsageExportReport {
            schema: EXPORT_SCHEMA,
            generated_at: now,
            providers: Some(serde_json::to_value(catalog).map_err(failure)?),
            summary: None,
            accounts,
        };
        let has_usage = report.accounts.iter().any(|a| a.usage.is_some());
        app.io.json(&report)?;
        return if has_usage {
            Ok(())
        } else {
            Err(CommandError::NoUsageSnapshot)
        };
    }
    show(
        app,
        &UsageFilter {
            provider: None,
            account: None,
        },
        Report::Usage,
    )
    .await
}

pub(super) fn context(app: &App) -> Ctx {
    let width = app
        .terminal
        .as_ref()
        .map_or(render::WIDE, |terminal| terminal.size().cols.get());
    Ctx::new(width)
}

fn print(app: &mut App, view: &UsageView, kind: Report) -> Result<(), CommandError> {
    let lines = view::report(view, &context(app), kind);
    app.io.lines(&lines)
}

pub(super) fn note(app: &mut App, text: &str, atoms: &[String]) {
    let lines = view::text::wrap(
        Vec::new(),
        2,
        &view::text::split_atomic(text, Tone::Plain, atoms),
        context(app).columns(),
    );
    app.io.note(&render::plain(&lines));
}

fn introduce(app: &mut App) -> Result<(), CommandError> {
    for provider in providers::catalog(std::iter::empty()) {
        app.io.line(&provider.to_string())?;
    }
    note(
        app,
        "To connect your first provider, open Accounts in the console or run jackin account usage connect <provider>.",
        &["jackin account usage connect <provider>".to_owned()],
    );
    Err(CommandError::NoUsageSnapshot)
}

async fn show(app: &mut App, filter: &UsageFilter, kind: Report) -> Result<(), CommandError> {
    let provider = filter
        .provider
        .as_deref()
        .map(providers::connector)
        .transpose()?;
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let filtered = provider.is_some() || filter.account.is_some();
    let Some(db) = db else {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else {
            introduce(app)
        };
    };
    let view = view::build(
        &db,
        &ViewFilter {
            provider,
            account: filter.account,
        },
        app.deps.host.clock.now(),
        app.deps.host.clock.utc_offset_secs(),
    )
    .map_err(failure)?;
    if view.account_count() == 0 {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else {
            introduce(app)
        };
    }
    print(app, &view, kind)?;
    if kind == Report::Usage {
        let conceal_names = db.dashboard_settings().is_ok_and(|s| s.conceal_names);
        let inventory = local::scan(app, Some(&db), conceal_names).await;
        let rollup = view::local::overview_rollup_lines(&inventory, &context(app));
        if !rollup.is_empty() {
            app.io.lines(&[vec![Line::blank()], rollup].concat())?;
        }
    }
    let read = db
        .snapshots()
        .map_err(failure)?
        .iter()
        .any(|(account, _, payload)| payload.is_some() && selected(account, filter, provider));
    if read {
        Ok(())
    } else {
        Err(CommandError::NoUsageSnapshot)
    }
}

pub(super) async fn snapshot(
    app: &mut App,
    filter: &UsageFilter,
    json: bool,
) -> Result<(), CommandError> {
    if !json {
        return show(app, filter, Report::Snapshot).await;
    }
    let provider = filter
        .provider
        .as_deref()
        .map(providers::connector)
        .transpose()?;
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    emit(app, db.as_ref(), filter, provider, None)
}

pub(super) fn emit(
    app: &mut App,
    db: Option<&AccountRegistry>,
    filter: &UsageFilter,
    provider: Option<UsageProvider>,
    refresh: Option<&RefreshOutcome>,
) -> Result<(), CommandError> {
    let now = app.deps.host.clock.now().0;
    let mut rows = Vec::new();
    if let Some(db) = db {
        for (account, fetched_at, payload) in db.snapshots().map_err(failure)? {
            if selected(&account, filter, provider) {
                let outcome =
                    if let Some(reason) = refresh.and_then(|r| r.skipped_reason(account.id)) {
                        LastOutcome::RefreshSkipped { reason }
                    } else if let Some(fault) = db.failure(account.id).map_err(failure)? {
                        LastOutcome::from_stored(Some(&fault), payload.as_ref(), None)
                    } else if let Some(message) = refresh.and_then(|r| r.message(account.id)) {
                        LastOutcome::Failed {
                            kind: FailureKind::Service,
                            message: message.to_owned(),
                            retry_at: None,
                            failed_at: Some(now),
                        }
                    } else {
                        LastOutcome::from_stored(None, payload.as_ref(), None)
                    };
                rows.push(export_account(
                    &account,
                    fetched_at,
                    payload.as_ref(),
                    outcome,
                    now,
                ));
            }
        }
    }
    if rows.is_empty() && (provider.is_some() || filter.account.is_some()) {
        return Err(CommandError::Argument("no matching usage account".into()));
    }
    let summary = refresh.map(|r| {
        let failed = r.messages.len();
        let skipped = r.skipped.len();
        RefreshSummaryExport {
            total: r.total,
            refreshed: r.total.saturating_sub(failed + skipped),
            skipped,
            failed,
            hubs_failed: r.hubs_failed,
        }
    });
    let report = UsageExportReport {
        schema: EXPORT_SCHEMA,
        generated_at: now,
        accounts: rows,
        providers: None,
        summary,
    };
    let has_usage = report.accounts.iter().any(|a| a.usage.is_some());
    app.io.json(&report)?;
    if let Some(error) = refresh.and_then(|r| r.first_error.as_ref()) {
        return Err(failure(error.to_string()));
    }
    if refresh.is_some() {
        return if report.accounts.is_empty() {
            Err(CommandError::NoUsageSnapshot)
        } else {
            Ok(())
        };
    }
    if !has_usage {
        return Err(CommandError::NoUsageSnapshot);
    }
    Ok(())
}

pub(super) fn refreshed(
    app: &mut App,
    db: &AccountRegistry,
    filter: &UsageFilter,
    provider: Option<UsageProvider>,
    outcome: &RefreshOutcome,
) -> Result<(), CommandError> {
    let view = view::build(
        db,
        &ViewFilter {
            provider,
            account: filter.account,
        },
        app.deps.host.clock.now(),
        app.deps.host.clock.utc_offset_secs(),
    )
    .map_err(failure)?;
    if view.account_count() == 0 {
        return if provider.is_some() || filter.account.is_some() {
            Err(CommandError::Argument("no matching usage account".into()))
        } else {
            introduce(app)
        };
    }
    let failed = view
        .accounts()
        .filter(|(_, quota)| outcome.failed(quota.id))
        .count();
    let skipped = view
        .accounts()
        .filter(|(_, quota)| outcome.skipped(quota.id))
        .count();
    let total = view.account_count();
    let mut headline = format!("Refreshed {} of {total} accounts", total - failed - skipped);
    if skipped > 0 {
        headline.push_str(&format!(" · {skipped} skipped"));
    }
    if failed > 0 {
        headline.push_str(&format!(" · {failed} failed"));
    }
    let columns = context(app).columns();
    let mut lines = view::text::wrap(
        Vec::new(),
        0,
        &view::text::split_parts(&headline, Tone::Strong),
        columns,
    );
    for (group, quota) in view.accounts() {
        let compact = view::text::compact_account_label(group.provider, group.name, &quota.label);
        let name = format!("{} · {compact}", group.name);
        if let Some(reason) = outcome.skipped_reason(quota.id) {
            let text = match reason {
                SkipReason::PushFeedOnly => {
                    "updated by the Antigravity status-line hook".to_owned()
                }
                SkipReason::CaptureRequired => "browser sign-in required".to_owned(),
                SkipReason::WithinPollCooldown => "within poll cooldown".to_owned(),
                SkipReason::RateLimitHold { retry_at } => format!(
                    "rate-limited until {}",
                    view::text::clock(
                        jackin_core::Timestamp(retry_at),
                        view.now,
                        view.utc_offset_secs
                    )
                ),
            };
            let full = format!("{name}: {text}");
            lines.extend(view::text::wrap(
                vec![Span::new("  skipped ", Tone::Warn)],
                ENTRY_INDENT,
                &[view::text::Part::new(full, Tone::Plain)],
                columns,
            ));
            if reason == SkipReason::CaptureRequired {
                let command =
                    view::text::capture_login_command(quota.id, view::text::IdForm::Hyphenated);
                lines.extend(view::text::wrap(
                    vec![Span::plain(" ".repeat(ENTRY_INDENT))],
                    ENTRY_INDENT,
                    &[view::text::Part::new(format!("run: {command}"), Tone::Dim)
                        .atom(quota.id.hyphenated().to_string())],
                    columns,
                ));
            }
            continue;
        }
        match outcome.message(quota.id) {
            None => lines.extend(entry("  ok      ", Tone::Ok, &name, columns)),
            Some(message) => {
                lines.extend(entry(
                    "  failed  ",
                    Tone::Crit,
                    &format!("{name}: {message}"),
                    columns,
                ));
                let command = match quota.recovery_action() {
                    Some(RecoveryAction::Reconnect) => Some(view::text::reconnect_command(
                        quota.id,
                        view::text::IdForm::Hyphenated,
                    )),
                    Some(RecoveryAction::Recapture) => {
                        if matches!(
                            quota.outcome,
                            LastOutcome::Failed {
                                kind: FailureKind::Authentication,
                                ..
                            }
                        ) {
                            Some(view::text::capture_login_command(
                                quota.id,
                                view::text::IdForm::Hyphenated,
                            ))
                        } else {
                            Some(view::text::capture_command(
                                quota.id,
                                view::text::IdForm::Hyphenated,
                            ))
                        }
                    }
                    _ => None,
                };
                if let Some(command) = command {
                    lines.extend(view::text::wrap(
                        vec![Span::plain(" ".repeat(ENTRY_INDENT))],
                        ENTRY_INDENT,
                        &[view::text::Part::new(format!("run: {command}"), Tone::Dim)
                            .atom(quota.id.hyphenated().to_string())],
                        columns,
                    ));
                }
            }
        }
    }
    lines.push(Line::blank());
    lines.extend(view::text::wrap(
        Vec::new(),
        0,
        &view::text::split_atomic(
            "View usage: jackin usage · jackin usage details · jackin usage refresh --json",
            Tone::Dim,
            &VIEW_COMMANDS.map(str::to_owned),
        ),
        columns,
    ));
    app.io.lines(&lines)
}

const ENTRY_INDENT: usize = 10;
const VIEW_COMMANDS: [&str; 3] = [
    "jackin usage",
    "jackin usage details",
    "jackin usage refresh --json",
];

fn entry(tag: &str, tone: Tone, text: &str, columns: usize) -> Vec<Line> {
    view::text::wrap(
        vec![Span::new(tag, tone)],
        ENTRY_INDENT,
        &[view::text::Part::new(text, Tone::Plain)],
        columns,
    )
}
