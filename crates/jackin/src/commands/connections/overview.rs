// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::accounts::{AccountRegistry, FailureKind, SnapshotBundle, UsageProvider};
use jackin_usage::export::{
    EXPORT_SCHEMA, RefreshSummaryExport, SpendPlanExport, SpendPriorityExport, UsageExportReport,
    UsagePlanExport, export_account,
};
use jackin_usage::view::{self, Ctx, Line, Report, Span, Tone, UsageView, ViewFilter, render};
use jackin_usage::{LastOutcome, SkipReason};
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
        let bundle = db
            .as_ref()
            .map(AccountRegistry::snapshot_bundle)
            .transpose()
            .map_err(failure)?;
        let now = app.deps.host.clock.now();
        let catalog = bundle.as_ref().map_or_else(
            || providers::catalog(std::iter::empty()),
            |bundle| providers::catalog(bundle.entries.iter().map(|((a, _, _), _)| a.provider)),
        );
        let mut accounts = Vec::new();
        if let Some(bundle) = bundle.as_ref() {
            let conceal = bundle.settings.conceal_names;
            accounts.reserve(bundle.entries.len());
            for (index, ((account, at, payload), fault)) in bundle.entries.iter().enumerate() {
                let outcome = LastOutcome::from_stored(
                    fault.as_ref(),
                    payload.as_ref(),
                    conceal.then_some(jackin_usage::dashboard::CONCEALED_FAILURE),
                );
                accounts.push(exported_account(
                    account,
                    index,
                    conceal,
                    *at,
                    payload.as_ref(),
                    outcome,
                    now.0,
                ));
            }
        }
        let (spend_priority, spend_plan) =
            export_spend(app, bundle.as_ref(), &ViewFilter::default(), now, None);
        let report = UsageExportReport {
            schema: EXPORT_SCHEMA,
            generated_at: now.0,
            providers: Some(serde_json::to_value(catalog).map_err(failure)?),
            summary: None,
            accounts,
            spend_priority,
            spend_plan,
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

fn exported_account(
    account: &jackin_usage::accounts::ConnectedAccount,
    index: usize,
    conceal_names: bool,
    fetched_at: Option<i64>,
    payload: Option<&serde_json::Value>,
    outcome: LastOutcome,
    now: i64,
) -> jackin_usage::export::AccountExport {
    let mut exported = export_account(account, fetched_at, payload, outcome, now);
    if conceal_names {
        exported.account.email = None;
        exported.account.email_source = None;
        exported.account.label = jackin_usage::dashboard::concealed_label(index);
    }
    exported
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
    let columns = context(app).columns();
    wrapped_note(&mut app.io, text, atoms, columns);
}

pub(super) fn wrapped_note(
    io: &mut crate::output::Io,
    text: &str,
    atoms: &[String],
    columns: usize,
) {
    let lines = view::text::wrap(
        Vec::new(),
        2,
        &view::text::split_atomic(text, Tone::Plain, atoms),
        columns,
    );
    io.note(&render::plain(&lines));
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
    let mut view = view::build(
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
    let inventory = if kind == Report::Usage {
        let scanned = scan_local_for_report(app, &db).await;
        view.attach_local_profiles(&scanned.profiles);
        Some(scanned)
    } else {
        None
    };
    print(app, &view, kind)?;
    if let Some(inventory) = inventory.as_ref() {
        let rollup = view::local::overview_rollup_lines(inventory, &context(app));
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
    let now = app.deps.host.clock.now();
    let bundle = db
        .map(AccountRegistry::snapshot_bundle)
        .transpose()
        .map_err(failure)?;
    let mut rows = Vec::new();
    if let Some(bundle) = bundle.as_ref() {
        let conceal = bundle.settings.conceal_names;
        for (index, ((account, fetched_at, payload), fault)) in bundle.entries.iter().enumerate() {
            if selected(account, filter, provider) {
                let outcome =
                    if let Some(reason) = refresh.and_then(|r| r.skipped_reason(account.id)) {
                        LastOutcome::RefreshSkipped { reason }
                    } else if let Some(fault) = fault.as_ref() {
                        LastOutcome::from_stored(
                            Some(fault),
                            payload.as_ref(),
                            conceal.then_some(jackin_usage::dashboard::CONCEALED_FAILURE),
                        )
                    } else if let Some(message) = refresh.and_then(|r| r.message(account.id)) {
                        concealed_failed_outcome(conceal, message, now.0)
                    } else {
                        LastOutcome::from_stored(
                            None,
                            payload.as_ref(),
                            conceal.then_some(jackin_usage::dashboard::CONCEALED_FAILURE),
                        )
                    };
                rows.push(exported_account(
                    account,
                    index,
                    conceal,
                    *fetched_at,
                    payload.as_ref(),
                    outcome,
                    now.0,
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
    let (spend_priority, spend_plan) = export_spend(
        app,
        bundle.as_ref(),
        &ViewFilter {
            provider,
            account: filter.account,
        },
        now,
        refresh,
    );
    let report = UsageExportReport {
        schema: EXPORT_SCHEMA,
        generated_at: now.0,
        accounts: rows,
        spend_priority,
        spend_plan,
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

pub(super) fn plan(app: &mut App, filter: &UsageFilter, json: bool) -> Result<(), CommandError> {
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
    let now = app.deps.host.clock.now();
    let Some(db) = db else {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else if json {
            empty_plan_json(app, now)
        } else {
            introduce(app)
        };
    };
    let bundle = db.snapshot_bundle().map_err(failure)?;
    let mut matched = false;
    let mut has_snapshot = false;
    for ((account, _, payload), _) in &bundle.entries {
        if selected(account, filter, provider) {
            matched = true;
            if payload.is_some() {
                has_snapshot = true;
            }
        }
    }
    if !matched {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else if json {
            empty_plan_json(app, now)
        } else {
            introduce(app)
        };
    }
    if !has_snapshot {
        return if json {
            empty_plan_json(app, now)
        } else {
            Err(CommandError::NoUsageSnapshot)
        };
    }
    let view = view::build_from_bundle(
        &bundle,
        &ViewFilter {
            provider,
            account: filter.account,
        },
        now,
        app.deps.host.clock.utc_offset_secs(),
    );
    if json {
        return app.io.json(&UsagePlanExport {
            schema: EXPORT_SCHEMA,
            generated_at: now.0,
            spend_plan: view::spend_plan(&view)
                .into_iter()
                .map(SpendPlanExport::from)
                .collect(),
        });
    }
    let lines = view::spend_plan_lines(&view, &context(app));
    if lines.is_empty() {
        app.io.line("No spendable windows or expiring balances.")
    } else {
        app.io.lines(&lines)
    }
}

fn empty_plan_json(app: &mut App, now: Timestamp) -> Result<(), CommandError> {
    app.io.json(&UsagePlanExport {
        schema: EXPORT_SCHEMA,
        generated_at: now.0,
        spend_plan: Vec::new(),
    })?;
    Err(CommandError::NoUsageSnapshot)
}

fn export_spend(
    app: &App,
    bundle: Option<&SnapshotBundle>,
    filter: &ViewFilter,
    now: Timestamp,
    refresh: Option<&RefreshOutcome>,
) -> (Vec<SpendPriorityExport>, Vec<SpendPlanExport>) {
    let Some(bundle) = bundle else {
        return (Vec::new(), Vec::new());
    };
    let mut view =
        view::build_from_bundle(bundle, filter, now, app.deps.host.clock.utc_offset_secs());
    if let Some(refresh) = refresh {
        for group in &mut view.groups {
            group.accounts.retain(|account| !refresh.failed(account.id));
        }
    }
    let priority = view::spend_priority_rows(&view)
        .into_iter()
        .map(SpendPriorityExport::from)
        .collect();
    let plan = view::spend_plan(&view)
        .into_iter()
        .map(SpendPlanExport::from)
        .collect();
    (priority, plan)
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
    let rows: Vec<_> = view.accounts().collect();
    let provider_width = rows
        .iter()
        .map(|(group, _)| view::text::width(group.name))
        .max()
        .unwrap_or(0)
        .max(12);
    let account_width = rows
        .iter()
        .map(|(group, quota)| view::text::width(&account_label(group, quota)))
        .max()
        .unwrap_or(0)
        .min(28);
    for (group, quota) in rows {
        let label = account_label(group, quota);
        if let Some(reason) = outcome.skipped_reason(quota.id) {
            let text = skip_reason_text(reason, view.now, view.utc_offset_secs);
            lines.extend(refresh_entry(
                "  skipped ",
                Tone::Warn,
                group.name,
                &label,
                RefreshColumns {
                    provider_width,
                    account_width,
                },
                Some(&text),
                columns,
            ));
            if reason == SkipReason::BrowserSignInRequired {
                let command = view::text::capture_command(quota.id, view::text::IdForm::Hyphenated);
                lines.extend(recovery_row(quota.id, &command, columns));
            }
            continue;
        }
        match outcome.message(quota.id) {
            None => lines.extend(refresh_entry(
                "  ok      ",
                Tone::Ok,
                group.name,
                &label,
                RefreshColumns {
                    provider_width,
                    account_width,
                },
                None,
                columns,
            )),
            Some(message) => {
                lines.extend(refresh_entry(
                    "  failed  ",
                    Tone::Crit,
                    group.name,
                    &label,
                    RefreshColumns {
                        provider_width,
                        account_width,
                    },
                    Some(message),
                    columns,
                ));
                if let Some(command) =
                    view::text::failure_recovery_command(quota, view::text::IdForm::Hyphenated)
                {
                    lines.extend(recovery_row(quota.id, &command, columns));
                }
            }
        }
    }
    lines.push(Line::blank());
    lines.extend(view_commands(columns));
    app.io.lines(&lines)
}

pub(super) async fn scan_local_for_report(
    app: &App,
    db: &AccountRegistry,
) -> jackin_usage::local::LocalInventory {
    let conceal_names = db.dashboard_settings().is_ok_and(|s| s.conceal_names);
    local::scan(app, Some(db), conceal_names).await
}

pub(super) fn account_label(group: &view::ProviderGroup, quota: &view::AccountQuota) -> String {
    view::text::account_identity_text(group, quota)
}

pub(super) fn skip_reason_text(reason: SkipReason, now: Timestamp, utc_offset_secs: i32) -> String {
    match reason {
        SkipReason::PushFeedOnly => "updated by the Antigravity status-line hook".to_owned(),
        SkipReason::BrowserNotConnected => "browser extension is not connected".to_owned(),
        SkipReason::BrowserSignInRequired => "browser sign-in required".to_owned(),
        SkipReason::BrowserOnDemandOnly => {
            "browser capture runs only during a manual refresh".to_owned()
        }
        SkipReason::WithinPollCooldown => "within poll cooldown".to_owned(),
        SkipReason::RateLimitHold { retry_at } => format!(
            "rate-limited until {}",
            view::text::clock(Timestamp(retry_at), now, utc_offset_secs)
        ),
    }
}

pub(super) fn recovery_row(id: uuid::Uuid, command: &str, columns: usize) -> Vec<Line> {
    view::text::wrap(
        vec![Span::plain(" ".repeat(ENTRY_INDENT)), Span::dim("↳ ")],
        ENTRY_INDENT + 2,
        &[view::text::Part::new(command, Tone::Plain).atom(id.hyphenated().to_string())],
        columns,
    )
}

pub(super) fn view_commands(columns: usize) -> Vec<Line> {
    view::text::wrap(
        Vec::new(),
        0,
        &view::text::split_atomic(
            "View usage: jackin usage · jackin usage details · jackin usage refresh --json",
            Tone::Dim,
            &VIEW_COMMANDS.map(str::to_owned),
        ),
        columns,
    )
}

pub(super) const ENTRY_INDENT: usize = 10;
const VIEW_COMMANDS: [&str; 3] = [
    "jackin usage",
    "jackin usage details",
    "jackin usage refresh --json",
];

#[derive(Clone, Copy)]
pub(super) struct RefreshColumns {
    pub(super) provider_width: usize,
    pub(super) account_width: usize,
}

pub(super) fn refresh_entry(
    tag: &str,
    tone: Tone,
    provider: &str,
    account: &str,
    widths: RefreshColumns,
    detail: Option<&str>,
    columns: usize,
) -> Vec<Line> {
    let provider_w = view::text::width(provider);
    let account_w = view::text::width(account);
    let provider_pad = widths.provider_width.saturating_sub(provider_w) + 2;
    let aligned_account_end = ENTRY_INDENT + widths.provider_width.max(provider_w) + 2 + account_w;
    let aligned_indent = ENTRY_INDENT
        + widths.provider_width.max(provider_w)
        + 2
        + widths.account_width.max(account_w)
        + 2;
    let detail = detail.map(str::trim).filter(|s| !s.is_empty());

    if let Some(detail) = detail {
        if aligned_account_end + 2 <= columns && aligned_indent + 12 <= columns {
            let account_pad = widths.account_width.saturating_sub(account_w) + 2;
            let prefix = vec![
                Span::new(tag, tone),
                Span::plain(provider),
                Span::plain(" ".repeat(provider_pad)),
                Span::strong(account),
                Span::plain(" ".repeat(account_pad)),
            ];
            return view::text::wrap(
                prefix,
                aligned_indent,
                &[view::text::Part::new(detail, Tone::Plain)],
                columns,
            );
        }
        return view::text::wrap(
            vec![Span::new(tag, tone)],
            ENTRY_INDENT,
            &[
                view::text::Part::new(format!("{provider} · {account}"), Tone::Plain),
                view::text::Part::new(detail, Tone::Plain),
            ],
            columns,
        );
    }

    if aligned_account_end <= columns {
        return vec![Line::of(vec![
            Span::new(tag, tone),
            Span::plain(provider),
            Span::plain(" ".repeat(provider_pad)),
            Span::strong(account),
        ])];
    }
    view::text::wrap(
        vec![Span::new(tag, tone)],
        ENTRY_INDENT,
        &[view::text::Part::new(
            format!("{provider} · {account}"),
            Tone::Plain,
        )],
        columns,
    )
}

fn concealed_failed_outcome(conceal: bool, message: &str, now: i64) -> LastOutcome {
    let visible = if conceal {
        jackin_usage::dashboard::CONCEALED_FAILURE
    } else {
        message
    };
    LastOutcome::Failed {
        kind: FailureKind::Service,
        message: visible.to_owned(),
        retry_at: None,
        failed_at: Some(now),
    }
}
