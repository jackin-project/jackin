// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{
    FileLock, FileMode, HostPath, OrganizationName, PollPlan, RegularFileProblem, RepoPath,
    Timestamp, hold_lock, lock_path, write_atomic_locked,
};
use jackin_usage::accounts::{AccountRegistry, FailureKind, SnapshotBundle};
use jackin_usage::export::{
    EXPORT_SCHEMA, ExpectedResetExport, RefreshSummaryExport, SpendPlanExport, SpendPriorityExport,
    UsageExportReport, UsagePlanExport, export_account,
};
use jackin_usage::view::report::ExpiredCredit;
use jackin_usage::view::{self, Ctx, Line, Report, Span, Tone, UsageView, ViewFilter, render};
use jackin_usage::{LastOutcome, SkipReason};
use serde::Serialize;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use super::{RefreshOutcome, database, failure, hinted, local, organization_filter, providers};
use crate::app::App;
use crate::error::CommandError;

pub(in crate::commands) async fn overview(
    app: &mut App,
    json: bool,
    org: Option<OrganizationName>,
) -> Result<(), CommandError> {
    let filter = organization_filter(app, org.as_ref()).await?;
    let filter = hinted(app, filter).await;
    if json {
        let db = AccountRegistry::open_read_only_with_vault(
            &database(app)?,
            Arc::clone(&app.deps.usage_vault),
        )
        .map_err(failure)?;
        return emit(app, db.as_ref(), &filter, Catalog::Include, None);
    }
    show(app, &filter, Report::Usage).await
}

#[derive(Clone, Copy)]
pub(super) enum Catalog {
    Include,
    Omit,
}

#[derive(Serialize)]
pub(super) struct Envelope<'a, T: Serialize> {
    #[serde(skip_serializing_if = "Option::is_none")]
    organization: Option<&'a str>,
    #[serde(flatten)]
    report: T,
}

impl<'a, T: Serialize> Envelope<'a, T> {
    pub(super) fn new(filter: &'a ViewFilter, report: T) -> Self {
        Envelope {
            organization: filter
                .organization
                .as_ref()
                .map(|scope| scope.name().as_str()),
            report,
        }
    }
}

pub(super) fn scope_balance_commands(
    filter: &ViewFilter,
    accounts: &mut [jackin_usage::export::AccountExport],
) {
    let Some(scope) = &filter.organization else {
        return;
    };
    let refresh = view::text::scoped_command("jackin usage refresh", Some(scope.name().as_str()));
    for account in accounts {
        if let Some(usage) = &mut account.usage {
            let mut scope_command = |resource: &mut serde_json::Value| {
                if resource["renew_command"] == "jackin usage refresh" {
                    resource["renew_command"] = refresh.clone().into();
                }
            };
            if let Some(resources) = usage["resources"].as_object_mut() {
                resources.values_mut().for_each(&mut scope_command);
            }
            if let Some(balances) = usage
                .get_mut("credit_balances")
                .and_then(serde_json::Value::as_array_mut)
            {
                balances.iter_mut().for_each(scope_command);
            }
            if let Some(expired) = usage
                .get_mut("expired_credits")
                .and_then(serde_json::Value::as_array_mut)
            {
                expired.iter_mut().for_each(scope_command);
            }
        }
        if let Some(lines) = &mut account.details {
            for line in lines {
                if let Some(prefix) = line.strip_suffix(" · jackin usage refresh") {
                    *line = format!("{prefix} · {refresh}");
                }
            }
        }
    }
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

const LOSS_LEDGER: &str = "reported-losses.json";
const MAX_LOSS_LEDGER_BYTES: usize = 1024 * 1024;
const LOSS_LEDGER_WARNING: &str =
    "Credit loss history could not be marked as reported. The loss may appear again.";

struct LossLedger {
    path: HostPath,
    lock: FileLock,
    reported: Vec<String>,
    known: BTreeSet<String>,
}

impl LossLedger {
    async fn read(app: &App) -> Result<Self, CommandError> {
        let database = database(app)?;
        let dir = database
            .parent()
            .ok_or_else(|| failure("usage database needs a directory"))?;
        let dir = HostPath::parse(dir)?;
        let path = HostPath::parse(&dir.as_path().join(LOSS_LEDGER))?;
        let fs = app.deps.host.fs.as_ref();
        let lock = hold_lock(
            fs,
            app.deps.host.clock.as_ref(),
            &lock_path(&path)?,
            PollPlan {
                interval: Duration::from_millis(20),
                timeout: Duration::from_secs(10),
            },
            &app.cancel,
        )
        .await
        .map_err(|error| match error {
            jackin_core::PollError::Cancelled => super::cancelled(),
            error => failure(error),
        })?;
        let reported: Vec<String> = match fs
            .read_regular(&dir, &RepoPath::parse(LOSS_LEDGER)?, MAX_LOSS_LEDGER_BYTES)
            .await?
        {
            Ok(file) if file.bytes.len() <= MAX_LOSS_LEDGER_BYTES => {
                serde_json::from_slice(&file.bytes).map_err(CommandError::Json)?
            }
            Err(RegularFileProblem::Missing) => Vec::new(),
            _ => return Err(failure("invalid reported-losses file")),
        };
        let known = reported.iter().cloned().collect();
        Ok(Self {
            path,
            lock,
            reported,
            known,
        })
    }

    async fn write(mut self, app: &App) -> Result<(), CommandError> {
        let mut bytes = serde_json::to_vec(&self.reported).map_err(CommandError::Json)?;
        while bytes.len() > MAX_LOSS_LEDGER_BYTES && !self.reported.is_empty() {
            let remove = (self.reported.len() / 2).max(1);
            self.reported.drain(..remove);
            bytes = serde_json::to_vec(&self.reported).map_err(CommandError::Json)?;
        }
        if bytes.len() > MAX_LOSS_LEDGER_BYTES {
            return Err(failure("reported-losses file is too large"));
        }
        write_atomic_locked(
            app.deps.host.fs.as_ref(),
            &self.path,
            &bytes,
            FileMode(0o600),
            &self.lock,
        )
        .await?;
        Ok(())
    }
}

async fn print(
    app: &mut App,
    view: &UsageView,
    kind: Report,
    mut losses: Vec<ExpiredCredit>,
) -> Result<(), CommandError> {
    let ctx = context(app);
    if losses.is_empty() {
        return app.io.lines(&view::report(view, &ctx, kind));
    }
    let mut ledger = match LossLedger::read(app).await {
        Ok(ledger) => ledger,
        Err(CommandError::Cancelled(message)) => return Err(CommandError::Cancelled(message)),
        Err(_) => {
            app.io.note(LOSS_LEDGER_WARNING);
            return app
                .io
                .lines(&view::report::report_with_losses(view, &ctx, kind, &losses));
        }
    };
    losses.retain(|loss| {
        let key = loss.ledger_key().to_owned();
        if !ledger.known.insert(key.clone()) {
            return false;
        }
        ledger.reported.push(key);
        true
    });
    app.io
        .lines(&view::report::report_with_losses(view, &ctx, kind, &losses))?;
    if !losses.is_empty() {
        match ledger.write(app).await {
            Ok(()) => {}
            Err(error @ CommandError::Cancelled(_)) => return Err(error),
            Err(_) => app.io.note(LOSS_LEDGER_WARNING),
        }
    }
    Ok(())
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

async fn show(app: &mut App, filter: &ViewFilter, kind: Report) -> Result<(), CommandError> {
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let filtered = filter.narrows();
    let Some(db) = db else {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else {
            introduce(app)
        };
    };
    let bundle = db.snapshot_bundle().map_err(failure)?;
    let mut view = view::build_from_bundle(
        &bundle,
        filter,
        app.deps.host.clock.now(),
        app.deps.host.clock.utc_offset_secs(),
    );
    if view.account_count() == 0 {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else {
            introduce(app)
        };
    }
    let inventory = if kind == Report::Usage {
        let scanned = scan_local_for_report(app, &db, filter).await;
        view.attach_local_profiles(&scanned.profiles);
        Some(scanned)
    } else {
        None
    };
    let losses = view::report::expired_balances(&view, &bundle, filter);
    print(app, &view, kind, losses).await?;
    if let Some(inventory) = inventory.as_ref() {
        let rollup = view::local::overview_rollup_lines(inventory, &context(app));
        if !rollup.is_empty() {
            app.io.lines(&[vec![Line::blank()], rollup].concat())?;
        }
    }
    let read = bundle
        .selected(filter)
        .any(|(_, ((_, _, payload), _))| payload.is_some());
    if read {
        Ok(())
    } else {
        Err(CommandError::NoUsageSnapshot)
    }
}

pub(super) async fn snapshot(
    app: &mut App,
    filter: &ViewFilter,
    json: bool,
) -> Result<(), CommandError> {
    if !json {
        return show(app, filter, Report::Snapshot).await;
    }
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    emit(app, db.as_ref(), filter, Catalog::Omit, None)
}

pub(super) fn emit(
    app: &mut App,
    db: Option<&AccountRegistry>,
    filter: &ViewFilter,
    catalog: Catalog,
    refresh: Option<&RefreshOutcome>,
) -> Result<(), CommandError> {
    let now = app.deps.host.clock.now();
    let bundle = db
        .map(AccountRegistry::snapshot_bundle)
        .transpose()
        .map_err(failure)?;
    let mut rows = Vec::new();
    let mut providers_seen = Vec::new();
    if let Some(bundle) = bundle.as_ref() {
        let conceal = bundle.settings.conceal_names;
        for (index, ((account, fetched_at, payload), fault)) in bundle.selected(filter) {
            providers_seen.push(account.provider);
            let outcome = if let Some(reason) = refresh.and_then(|r| r.skipped_reason(account.id)) {
                LastOutcome::RefreshSkipped { reason }
            } else if let Some(fault) = fault.as_ref() {
                LastOutcome::from_failure(
                    Some(fault),
                    conceal.then_some(jackin_usage::dashboard::CONCEALED_FAILURE),
                )
            } else if let Some(message) = refresh.and_then(|r| r.message(account.id)) {
                concealed_failed_outcome(conceal, message, now.0)
            } else {
                LastOutcome::Ok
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
        let raw_snapshots: std::collections::BTreeMap<
            uuid::Uuid,
            (Option<i64>, &serde_json::Value),
        > = bundle
            .entries
            .iter()
            .filter_map(|((account, fetched_at, payload), _)| {
                payload
                    .as_ref()
                    .map(|value| (account.id, (*fetched_at, value)))
            })
            .collect();
        let link_accounts: Vec<_> = bundle
            .authorized(filter)
            .map(|(_, ((account, _, _), _))| (account.id, account.provider))
            .collect();
        jackin_usage::export::apply_anthropic_credit_links(
            &mut rows,
            &bundle.identities,
            &raw_snapshots,
            &link_accounts,
            now.0,
        );
    }
    scope_balance_commands(filter, &mut rows);
    if rows.is_empty() && filter.narrows() {
        return Err(CommandError::Argument("no matching usage account".into()));
    }
    let providers = match catalog {
        Catalog::Include => Some(
            serde_json::to_value(providers::catalog(providers_seen.into_iter()))
                .map_err(failure)?,
        ),
        Catalog::Omit => None,
    };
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
    let SpendExport {
        spend_priority,
        spend_plan,
        expected_resets,
    } = export_spend(app, bundle.as_ref(), filter, now, refresh);
    let report = UsageExportReport {
        schema: EXPORT_SCHEMA,
        generated_at: now.0,
        accounts: rows,
        spend_priority,
        spend_plan,
        expected_resets,
        providers,
        summary,
    };
    let has_usage = report.accounts.iter().any(|a| a.usage.is_some());
    let empty = report.accounts.is_empty();
    app.io.json(&Envelope::new(filter, report))?;
    if let Some(error) = refresh.and_then(|r| r.first_error.as_ref()) {
        return Err(failure(error.to_string()));
    }
    if refresh.is_some() {
        return if empty {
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

pub(super) fn plan(app: &mut App, filter: &ViewFilter, json: bool) -> Result<(), CommandError> {
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let filtered = filter.narrows();
    let now = app.deps.host.clock.now();
    let Some(db) = db else {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else if json {
            empty_plan_json(app, filter, now)
        } else {
            introduce(app)
        };
    };
    let bundle = db.snapshot_bundle().map_err(failure)?;
    let mut matched = false;
    let mut has_snapshot = false;
    for (_, ((_, _, payload), _)) in bundle.selected(filter) {
        matched = true;
        if payload.is_some() {
            has_snapshot = true;
        }
    }
    if !matched {
        return if filtered {
            Err(CommandError::Argument("no matching usage account".into()))
        } else if json {
            empty_plan_json(app, filter, now)
        } else {
            introduce(app)
        };
    }
    if !has_snapshot {
        return if json {
            empty_plan_json(app, filter, now)
        } else {
            Err(CommandError::NoUsageSnapshot)
        };
    }
    let view = view::build_from_bundle(&bundle, filter, now, app.deps.host.clock.utc_offset_secs());
    if json {
        return app.io.json(&Envelope::new(
            filter,
            UsagePlanExport {
                schema: EXPORT_SCHEMA,
                generated_at: now.0,
                spend_plan: view::spend_plan(&view)
                    .into_iter()
                    .map(SpendPlanExport::from)
                    .collect(),
                expected_resets: view
                    .expected_resets
                    .into_iter()
                    .map(ExpectedResetExport::from)
                    .collect(),
            },
        ));
    }
    let lines = view::spend_plan_lines(&view, &context(app));
    if lines.is_empty() {
        app.io.line("No spendable windows or expiring balances.")
    } else {
        app.io.lines(&lines)
    }
}

fn empty_plan_json(app: &mut App, filter: &ViewFilter, now: Timestamp) -> Result<(), CommandError> {
    app.io.json(&Envelope::new(
        filter,
        UsagePlanExport {
            schema: EXPORT_SCHEMA,
            generated_at: now.0,
            spend_plan: Vec::new(),
            expected_resets: Vec::new(),
        },
    ))?;
    Err(CommandError::NoUsageSnapshot)
}

#[derive(Default)]
struct SpendExport {
    spend_priority: Vec<SpendPriorityExport>,
    spend_plan: Vec<SpendPlanExport>,
    expected_resets: Vec<ExpectedResetExport>,
}

fn export_spend(
    app: &App,
    bundle: Option<&SnapshotBundle>,
    filter: &ViewFilter,
    now: Timestamp,
    refresh: Option<&RefreshOutcome>,
) -> SpendExport {
    let Some(bundle) = bundle else {
        return SpendExport::default();
    };
    let mut view =
        view::build_from_bundle(bundle, filter, now, app.deps.host.clock.utc_offset_secs());
    if let Some(refresh) = refresh {
        for group in &mut view.groups {
            group.accounts.retain(|account| !refresh.failed(account.id));
        }
    }
    let spend_priority = view::spend_priority_rows(&view)
        .into_iter()
        .map(SpendPriorityExport::from)
        .collect();
    let spend_plan = view::spend_plan(&view)
        .into_iter()
        .map(SpendPlanExport::from)
        .collect();
    let expected_resets = view
        .expected_resets
        .into_iter()
        .map(ExpectedResetExport::from)
        .collect();
    SpendExport {
        spend_priority,
        spend_plan,
        expected_resets,
    }
}

pub(super) fn refreshed(
    app: &mut App,
    db: &AccountRegistry,
    filter: &ViewFilter,
    outcome: &RefreshOutcome,
) -> Result<(), CommandError> {
    let view = view::build(
        db,
        filter,
        app.deps.host.clock.now(),
        app.deps.host.clock.utc_offset_secs(),
    )
    .map_err(failure)?;
    if view.account_count() == 0 {
        return if filter.narrows() {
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
    lines.extend(view_commands(columns, view.organization.as_deref()));
    app.io.lines(&lines)
}

pub(super) async fn scan_local_for_report(
    app: &App,
    db: &AccountRegistry,
    filter: &ViewFilter,
) -> jackin_usage::local::LocalInventory {
    let conceal_names = db.dashboard_settings().is_ok_and(|s| s.conceal_names);
    local::scan(app, Some(db), conceal_names, filter).await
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

pub(super) fn view_commands(columns: usize, organization: Option<&str>) -> Vec<Line> {
    let commands = VIEW_COMMANDS.map(|command| view::text::scoped_command(command, organization));
    let text = format!("View usage: {}", commands.join(" · "));
    view::text::wrap(
        Vec::new(),
        0,
        &view::text::split_atomic(&text, Tone::Dim, &commands),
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
