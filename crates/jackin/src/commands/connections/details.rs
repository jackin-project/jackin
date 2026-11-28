// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::overview::context;
use super::{database, failure, providers};
use crate::{app::App, cli::UsageFilter, error::CommandError};
use jackin_usage::accounts::AccountRegistry;
use jackin_usage::view::{Report, ViewFilter, build, report};
use serde_json::json;
use std::sync::Arc;

pub(super) fn show(
    app: &mut App,
    filter: &UsageFilter,
    json_output: bool,
) -> Result<(), CommandError> {
    let provider = filter
        .provider
        .as_deref()
        .map(providers::connector)
        .transpose()?;
    let scope = ViewFilter {
        provider,
        account: filter.account,
    };
    let filtered = scope.provider.is_some() || scope.account.is_some();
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
            for (index, row) in db.scoped_snapshots(&scope).map_err(failure)? {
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
        matched = !accounts.is_empty();
        fetched = accounts.iter().any(|a| !a["usage"].is_null());
        if !matched && filtered {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        app.io
            .json(&json!({"schema":1,"generated_at":now.0,"accounts":accounts}))?;
    } else if let Some(db) = &db {
        let view =
            build(db, &scope, now, app.deps.host.clock.utc_offset_secs()).map_err(failure)?;
        matched = view.account_count() > 0;
        fetched = view
            .accounts()
            .any(|(_, account)| account.reading.fetched_at().is_some());
        if !matched && filtered {
            return Err(CommandError::Argument("no matching usage account".into()));
        }
        let lines = report(&view, &context(app), Report::Details);
        app.io.lines(&lines)?;
    } else if filtered {
        return Err(CommandError::Argument("no matching usage account".into()));
    }
    if matched && fetched {
        Ok(())
    } else {
        Err(CommandError::NoUsageSnapshot)
    }
}
