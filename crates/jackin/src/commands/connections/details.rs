// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::overview::context;
use super::{database, failure, local, providers, selected};
use crate::{app::App, cli::UsageFilter, error::CommandError};
use jackin_usage::accounts::AccountRegistry;
use jackin_usage::export::{EXPORT_SCHEMA, UsageExportReport};
use jackin_usage::view::{Depth, Line, Report, ViewFilter, build, card, local as local_view};
use std::sync::Arc;

pub(super) async fn show(
    app: &mut App,
    filter: &UsageFilter,
    json_output: bool,
) -> Result<(), CommandError> {
    let provider = filter
        .provider
        .as_deref()
        .map(providers::connector)
        .transpose()?;
    let now = app.deps.host.clock.now();
    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let mut fetched = false;
    let mut matched = false;
    if json_output {
        let mut accounts = Vec::new();
        if let Some(db) = &db {
            let settings = db.dashboard_settings().map_err(failure)?;
            for (index, row) in db.snapshots().map_err(failure)?.into_iter().enumerate() {
                if selected(&row.0, filter, provider) {
                    let fault = db.failure(row.0.id).map_err(failure)?;
                    accounts.push(jackin_usage::export::details_account(
                        row,
                        index,
                        &settings,
                        fault.as_ref(),
                        now,
                    ));
                }
            }
        }
        matched = !accounts.is_empty();
        fetched = accounts.iter().any(|a| a.usage.is_some());
        if !matched && (provider.is_some() || filter.account.is_some()) {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        app.io.json(&UsageExportReport {
            schema: EXPORT_SCHEMA,
            generated_at: now.0,
            accounts,
            spend_priority: Vec::new(),
            spend_plan: Vec::new(),
            providers: None,
            summary: None,
        })?;
    } else if let Some(db) = &db {
        let view = build(
            db,
            &ViewFilter {
                provider,
                account: filter.account,
            },
            now,
            app.deps.host.clock.utc_offset_secs(),
        )
        .map_err(failure)?;
        matched = view.account_count() > 0;
        fetched = view
            .accounts()
            .any(|(_, account)| account.fetched_at().is_some());
        if !matched && (provider.is_some() || filter.account.is_some()) {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        let ctx = context(app);
        let conceal_names = db.dashboard_settings().is_ok_and(|s| s.conceal_names);
        let inventory = local::scan(app, Some(db), conceal_names).await;
        let mut lines = jackin_usage::view::report::title(&view, Report::Details, &ctx);
        let stale = jackin_usage::view::report::stale_lines(&view, &ctx);
        if !stale.is_empty() {
            lines.push(Line::blank());
            lines.extend(stale);
        }
        for group in &view.groups {
            lines.push(Line::blank());
            lines.push(card::heading(group.name, group.accounts.len(), &ctx));
            for (position, account) in group.accounts.iter().enumerate() {
                if position > 0 {
                    lines.push(Line::blank());
                }
                lines.extend(card(account, &view, &ctx, Depth::Full));
                lines.extend(local_view::linked_profiles_footer_lines(
                    &inventory, account.id, &ctx,
                ));
            }
        }
        app.io.lines(&lines)?;
    } else if provider.is_some() || filter.account.is_some() {
        return Err(CommandError::Argument("no matching usage account".into()));
    }
    if matched && fetched {
        Ok(())
    } else {
        Err(CommandError::NoUsageSnapshot)
    }
}
