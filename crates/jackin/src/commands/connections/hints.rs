// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;
use std::sync::Arc;

use jackin_core::{
    ConfigEdit, Hint, HintId, HintKind, HintNote, HintUrl, Hints, OrganizationMember, Provider,
    Timestamp,
};
use jackin_usage::accounts::{AccountRegistry, SnapshotBundle, UsageProvider};
use jackin_usage::catalog::providers;
use jackin_usage::export::ExpectedResetExport;
use jackin_usage::view::text::account_identity_spans;
use jackin_usage::view::{
    ExpectedReset, HintStatus, UsageView, ViewFilter, build_from_bundle, expected_summary,
    hint_provider_name, recorded_hints,
};
use serde::Serialize;
use uuid::Uuid;

use super::{database, failure, hint_time};
use crate::app::App;
use crate::cli::{HintAddArgs, HintCommand, HintRmArgs, JsonArg};
use crate::error::CommandError;
use crate::views::VIEW_SCHEMA;

const ID_LENGTH: usize = 8;

pub(in crate::commands) async fn run(
    app: &mut App,
    command: HintCommand,
) -> Result<(), CommandError> {
    match command {
        HintCommand::Add(args) => add(app, args).await,
        HintCommand::Ls(arg) => ls(app, &arg).await,
        HintCommand::Rm(args) => remove(app, args).await,
    }
}

fn hintable(id: &str) -> Option<(UsageProvider, Provider)> {
    let product = providers().find(|product| product.id == id)?;
    if product.provider.is_balance_only_provider() {
        return None;
    }
    let provider = Provider::ALL
        .into_iter()
        .find(|provider| provider.as_str() == id)?;
    Some((product.provider, provider))
}

fn provider_of(id: &str) -> Result<(UsageProvider, Provider), CommandError> {
    if let Some(found) = hintable(id) {
        return Ok(found);
    }
    let known = providers().find(|product| product.id == id);
    let wanted = id.to_ascii_lowercase();
    let near = providers()
        .filter(|product| hintable(product.id).is_some())
        .find(|product| {
            let name = product.name.to_ascii_lowercase();
            wanted.starts_with(&name) || name.starts_with(&wanted) || product.id == wanted
        });
    let suggestion = near.map_or_else(
        || "run jackin usage providers for the IDs".to_owned(),
        |product| format!("did you mean {} ({})?", product.id, product.name),
    );
    Err(CommandError::Argument(match known {
        Some(product) => format!(
            "{} is API credit without a quota window and takes no hints; {suggestion}",
            product.id
        ),
        None => format!("unknown usage provider {id}; {suggestion}"),
    }))
}

fn bundle(app: &App) -> Result<Option<SnapshotBundle>, CommandError> {
    AccountRegistry::open_read_only_with_vault(&database(app)?, Arc::clone(&app.deps.usage_vault))
        .map_err(failure)?
        .map(|db| db.snapshot_bundle())
        .transpose()
        .map_err(failure)
}

fn view(app: &App, bundle: &SnapshotBundle, hints: &Hints) -> UsageView {
    build_from_bundle(
        bundle,
        &ViewFilter {
            hints: hints.clone(),
            ..ViewFilter::default()
        },
        app.deps.host.clock.now(),
        app.deps.host.clock.utc_offset_secs(),
    )
}

fn chosen(
    bundle: &SnapshotBundle,
    provider: UsageProvider,
    members: &[OrganizationMember],
) -> Result<BTreeSet<Uuid>, CommandError> {
    let mut ids = BTreeSet::new();
    for member in members {
        let before = ids.len();
        let mut known = false;
        for ((account, _, _), _) in &bundle.entries {
            let named = match member {
                OrganizationMember::Email(email) => account.email_str() == Some(email.as_str()),
                OrganizationMember::Account(id) => *id == account.id,
            };
            if named && account.provider == provider {
                known = true;
                ids.insert(account.id);
            }
        }
        if !known && ids.len() == before {
            return Err(CommandError::Argument(format!(
                "{member} is not a connected {} account",
                provider.display_name()
            )));
        }
    }
    Ok(ids)
}

fn targets(
    bundle: &SnapshotBundle,
    view: &UsageView,
    provider: UsageProvider,
    members: &[OrganizationMember],
) -> Result<BTreeSet<Uuid>, CommandError> {
    let subscriptions: BTreeSet<Uuid> = view
        .accounts()
        .filter(|(group, account)| {
            group.provider == provider && account.is_subscription_account(provider)
        })
        .map(|(_, account)| account.id)
        .collect();
    let picked = if members.is_empty() {
        subscriptions
    } else {
        let named = chosen(bundle, provider, members)?;
        if let Some(id) = named.iter().find(|id| !subscriptions.contains(id)) {
            return Err(CommandError::Argument(format!(
                "account {id} holds API credit without a quota window and takes no hints"
            )));
        }
        named
    };
    if picked.is_empty() {
        return Err(CommandError::Argument(format!(
            "no {} subscription account is connected",
            provider.display_name()
        )));
    }
    Ok(picked)
}

fn new_id() -> Result<HintId, CommandError> {
    let digits: String = Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(ID_LENGTH)
        .collect();
    digits.parse().map_err(failure)
}

async fn add(app: &mut App, args: HintAddArgs) -> Result<(), CommandError> {
    let now = app.deps.host.clock.now();
    let (usage_provider, provider) = provider_of(&args.provider)?;
    let (time, zone) = hint_time::parse(&args.when, args.tz.as_deref(), now)?;
    let refused = |what: &str, error: &dyn std::fmt::Display| {
        CommandError::Argument(format!("invalid --{what}: {error}"))
    };
    let note = args
        .note
        .as_deref()
        .map(HintNote::parse)
        .transpose()
        .map_err(|error| refused("note", &error))?;
    let url = args
        .url
        .as_deref()
        .map(HintUrl::parse)
        .transpose()
        .map_err(|error| refused("url", &error))?;
    let bundle = bundle(app)?.unwrap_or_default();
    let current = view(app, &bundle, &Hints::default());
    let accounts = targets(&bundle, &current, usage_provider, &args.accounts)?;
    let without_plan: Vec<String> = current
        .accounts()
        .filter(|(_, account)| accounts.contains(&account.id) && account.plan.is_none())
        .map(|(group, account)| {
            account_identity_spans(group, account)
                .iter()
                .map(|span| span.text.as_str())
                .collect()
        })
        .collect();
    let id = new_id()?;
    let hint = Hint {
        provider,
        accounts,
        time,
        zone,
        kind: args.kind.map_or(HintKind::Unknown, HintKind::from),
        note,
        url,
        created_at: now,
    };
    let config = app
        .store
        .edit(
            vec![ConfigEdit::AddHint {
                id: id.clone(),
                hint: Box::new(hint),
            }],
            &app.cancel,
        )
        .await?;
    let shown = recorded_hints(
        &view(app, &bundle, config.hints()),
        config.hints(),
        bundle.settings.conceal_names,
    )
    .into_iter()
    .find(|reset| reset.id == id)
    .ok_or_else(|| failure("the recorded hint is missing"))?;
    if args.json {
        return app.io.json(&ExpectedResetExport::from(shown));
    }
    app.io.line(&format!("Recorded hint {id}"))?;
    describe(app, &shown, now)?;
    if !without_plan.is_empty() {
        app.io.line(&format!(
            "  No plan is known for {}: without it a later reading cannot confirm the reset, and you remove the hint yourself",
            without_plan.join(", ")
        ))?;
    }
    Ok(())
}

fn describe(app: &mut App, reset: &ExpectedReset, now: Timestamp) -> Result<(), CommandError> {
    let offset = app.deps.host.clock.utc_offset_secs();
    let accounts = if reset.accounts.is_empty() {
        "no connected account".to_owned()
    } else {
        reset.accounts.join(", ")
    };
    let zone = reset
        .zone
        .as_ref()
        .map_or_else(String::new, |zone| format!(" · given in {zone}"));
    let landed = if reset.status == HintStatus::Landed {
        " · landed"
    } else {
        ""
    };
    app.io.line(&format!(
        "{}  {} · {accounts}",
        reset.id,
        hint_provider_name(reset.provider)
    ))?;
    app.io.line(&format!(
        "  {}{zone}{landed}",
        expected_summary(reset.time, reset.kind, now, offset)
    ))?;
    for text in reset.note.iter().chain(&reset.url) {
        app.io.line(&format!("  {text}"))?;
    }
    Ok(())
}

#[derive(Serialize)]
struct HintLs {
    schema: u32,
    hints: Vec<ExpectedResetExport>,
}

async fn ls(app: &mut App, arg: &JsonArg) -> Result<(), CommandError> {
    let config = app.store.load().await?;
    let bundle = bundle(app)?.unwrap_or_default();
    let now = app.deps.host.clock.now();
    let recorded = recorded_hints(
        &view(app, &bundle, config.hints()),
        config.hints(),
        bundle.settings.conceal_names,
    );
    if arg.json {
        return app.io.json(&HintLs {
            schema: VIEW_SCHEMA,
            hints: recorded
                .into_iter()
                .map(ExpectedResetExport::from)
                .collect(),
        });
    }
    if recorded.is_empty() {
        app.io.note("no reset hints are recorded");
    }
    for reset in &recorded {
        describe(app, reset, now)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct HintRm {
    schema: u32,
    removed: String,
}

async fn remove(app: &mut App, args: HintRmArgs) -> Result<(), CommandError> {
    app.store
        .edit(vec![ConfigEdit::RemoveHint(args.id.clone())], &app.cancel)
        .await?;
    if args.json {
        return app.io.json(&HintRm {
            schema: VIEW_SCHEMA,
            removed: args.id.to_string(),
        });
    }
    app.io.line(&format!("Removed hint {}", args.id))
}
