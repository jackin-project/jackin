// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;
use std::sync::Arc;

use jackin_usage::accounts::AccountRegistry;
use jackin_usage::local::{LocalInventory, LocalTool, scan_local_profiles};
use jackin_usage::view::ViewFilter;
use jackin_usage::view::local::{LocalReportFilter, local_report};
use uuid::Uuid;

use super::overview::context;
use super::{database, failure, providers};
use crate::app::App;
use crate::cli::UsageLocalArgs;
use crate::error::CommandError;

pub(super) async fn scan(
    app: &App,
    db: Option<&AccountRegistry>,
    conceal_names: bool,
    filter: &ViewFilter,
) -> LocalInventory {
    let mut inventory = scan_local_profiles(
        app.deps.host.fs.as_ref(),
        &app.env,
        &app.deps.host.home,
        app.deps.host.clock.now(),
        app.deps.host.clock.utc_offset_secs(),
        db,
        conceal_names,
    )
    .await;
    if filter.organization.is_some() {
        let admitted: BTreeSet<Uuid> = db
            .and_then(|registry| registry.list().ok())
            .into_iter()
            .flatten()
            .filter(|account| filter.admits(account))
            .map(|account| account.id)
            .collect();
        inventory.profiles.retain(|profile| {
            profile
                .linked
                .as_ref()
                .is_some_and(|linked| admitted.contains(&linked.account_id))
        });
    }
    inventory
}

pub(super) async fn run(app: &mut App, args: &UsageLocalArgs) -> Result<(), CommandError> {
    let tool = args
        .tool
        .as_deref()
        .map(|raw| {
            LocalTool::parse(raw)
                .ok_or_else(|| CommandError::Argument(format!("unknown local tool `{raw}`")))
        })
        .transpose()?;
    let provider = args
        .provider
        .as_deref()
        .map(providers::connector)
        .transpose()?;

    let db = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let conceal_names = db
        .as_ref()
        .and_then(|reg| reg.dashboard_settings().ok())
        .is_some_and(|s| s.conceal_names);

    let mut inventory = scan(app, db.as_ref(), conceal_names, &ViewFilter::default()).await;
    if tool.is_some() || provider.is_some() {
        inventory.profiles.retain(|p| {
            tool.is_none_or(|t| p.tool == t)
                && provider.is_none_or(|prov| {
                    p.linked.as_ref().is_some_and(|l| l.provider == prov)
                        || p.routing.inferred_provider == Some(prov)
                })
        });
    }

    if args.json {
        return app.io.json(&inventory);
    }

    let lines = local_report(
        &inventory,
        &LocalReportFilter {
            tool,
            provider,
            all: args.all,
            utc_offset_secs: app.deps.host.clock.utc_offset_secs(),
        },
        &context(app),
    );
    app.io.lines(&lines)
}
