// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::overview::{Envelope, context};
use super::{database, failure, local};
use crate::{app::App, error::CommandError};
use jackin_usage::accounts::AccountRegistry;
use jackin_usage::export::{EXPORT_SCHEMA, ExpectedResetExport, UsageExportReport};
use jackin_usage::view::{
    Depth, Line, Report, ViewFilter, build_from_bundle, card, expected_lines, local as local_view,
    report::{expired_balances, historical_credit_lines},
};
use std::sync::Arc;

pub(super) async fn show(
    app: &mut App,
    filter: &ViewFilter,
    json_output: bool,
) -> Result<(), CommandError> {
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
        let mut expected_resets = Vec::new();
        if let Some(db) = &db {
            let bundle = db.snapshot_bundle().map_err(failure)?;
            expected_resets =
                build_from_bundle(&bundle, filter, now, app.deps.host.clock.utc_offset_secs())
                    .expected_resets
                    .into_iter()
                    .map(ExpectedResetExport::from)
                    .collect();
            for (index, (row, fault)) in bundle.selected(filter) {
                accounts.push(jackin_usage::export::details_account(
                    row.clone(),
                    index,
                    &bundle.settings,
                    fault.as_ref(),
                    now,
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
                &mut accounts,
                &bundle.identities,
                &raw_snapshots,
                &link_accounts,
                now.0,
            );
        }
        super::overview::scope_balance_commands(filter, &mut accounts);
        matched = !accounts.is_empty();
        fetched = accounts.iter().any(|a| a.usage.is_some());
        if !matched && filter.narrows() {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        app.io.json(&Envelope::new(
            filter,
            UsageExportReport {
                schema: EXPORT_SCHEMA,
                generated_at: now.0,
                accounts,
                spend_priority: Vec::new(),
                spend_plan: Vec::new(),
                expected_resets,
                providers: None,
                summary: None,
            },
        ))?;
    } else if let Some(db) = &db {
        let bundle = db.snapshot_bundle().map_err(failure)?;
        let view = build_from_bundle(&bundle, filter, now, app.deps.host.clock.utc_offset_secs());
        matched = view.account_count() > 0;
        fetched = view
            .accounts()
            .any(|(_, account)| account.fetched_at().is_some());
        if !matched && filter.narrows() {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        let ctx = context(app);
        let conceal_names = bundle.settings.conceal_names;
        let losses = expired_balances(&view, &bundle, filter);
        let inventory = local::scan(app, Some(db), conceal_names, filter).await;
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
                lines.extend(historical_credit_lines(&view, &ctx, account, &losses));
                lines.extend(local_view::linked_profiles_footer_lines(
                    &inventory, account.id, &ctx,
                ));
            }
        }
        let expected = expected_lines(&view, ctx.columns());
        if !expected.is_empty() {
            lines.push(Line::blank());
            lines.extend(expected);
        }
        app.io.lines(&lines)?;
    } else if filter.narrows() {
        return Err(CommandError::Argument("no matching usage account".into()));
    }
    if matched && fetched {
        Ok(())
    } else {
        Err(CommandError::NoUsageSnapshot)
    }
}
