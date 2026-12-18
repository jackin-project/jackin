// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::sync::Arc;

use jackin_core::{
    ConfigEdit, ConfigError, OrganizationMember, OrganizationName, Organizations, plain,
};
use jackin_usage::accounts::{AccountRegistry, ConnectedAccount};
use serde::Serialize;
use uuid::Uuid;

use super::connections::{database, failure};
use crate::app::App;
use crate::cli::{JsonArg, OrgArg, OrgCommand, OrgMembersArgs, OrgRenameArgs};
use crate::error::CommandError;
use crate::views::VIEW_SCHEMA;

pub(crate) async fn run(app: &mut App, command: OrgCommand) -> Result<(), CommandError> {
    match command {
        OrgCommand::Create(arg) => edit(app, ConfigEdit::AddOrganization(arg.name)).await,
        OrgCommand::Rename(args) => rename(app, args).await,
        OrgCommand::Rm(arg) => remove(app, arg).await,
        OrgCommand::Ls(arg) => ls(app, &arg).await,
        OrgCommand::Assign(args) => assign(app, args).await,
        OrgCommand::Unassign(args) => unassign(app, args).await,
    }
}

async fn edit(app: &App, edit: ConfigEdit) -> Result<(), CommandError> {
    app.store.edit(vec![edit], &app.cancel).await?;
    Ok(())
}

async fn rename(app: &App, args: OrgRenameArgs) -> Result<(), CommandError> {
    edit(
        app,
        ConfigEdit::RenameOrganization {
            from: args.name,
            to: args.new_name,
        },
    )
    .await
}

async fn remove(app: &App, arg: OrgArg) -> Result<(), CommandError> {
    edit(app, ConfigEdit::RemoveOrganization(arg.name)).await
}

fn deduplicated(members: Vec<OrganizationMember>) -> Vec<OrganizationMember> {
    let mut unique = Vec::with_capacity(members.len());
    for member in members {
        if !unique.contains(&member) {
            unique.push(member);
        }
    }
    unique
}

async fn assign(app: &mut App, mut args: OrgMembersArgs) -> Result<(), CommandError> {
    args.accounts = deduplicated(args.accounts);
    let mut moved = Vec::new();
    let mut lease = app.store.begin_edit(&app.cancel).await?;
    let prepared = lease
        .prepare(
            vec![ConfigEdit::AssignOrganizationMembers {
                organization: args.name.clone(),
                members: args.accounts.clone(),
            }],
            &app.cancel,
            |live| {
                for member in &args.accounts {
                    if let Some(holder) = live.organizations().holder(member)
                        && *holder != args.name
                    {
                        moved.push(format!(
                            "moved {member} from organization {holder} to {}",
                            args.name
                        ));
                    }
                }
                Ok::<(), ConfigError>(())
            },
        )
        .await?;
    prepared.commit(&app.cancel).await?;
    for note in moved {
        app.io.note(&note);
    }
    for note in pinned_elsewhere(app, &args).await? {
        app.io.note(&note);
    }
    Ok(())
}

async fn pinned_elsewhere(app: &App, args: &OrgMembersArgs) -> Result<Vec<String>, CommandError> {
    let config = app.store.load().await?;
    let registry = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let Some(db) = registry else {
        return Ok(Vec::new());
    };
    let accounts = db.list().map_err(failure)?;
    let mut notes = Vec::new();
    for member in &args.accounts {
        for account in accounts.iter().filter(|account| matches(member, account)) {
            let Some(owner) = config
                .organizations()
                .owner_of(account.id, account.email_str())
            else {
                continue;
            };
            if *owner != args.name {
                notes.push(format!(
                    "{member} does not move connection {}: it stays in organization {owner} because it is assigned there by account ID",
                    account.id
                ));
            }
        }
    }
    Ok(notes)
}

async fn unassign(app: &mut App, mut args: OrgMembersArgs) -> Result<(), CommandError> {
    args.accounts = deduplicated(args.accounts);
    let mut absent = Vec::new();
    let mut lease = app.store.begin_edit(&app.cancel).await?;
    let prepared = lease
        .prepare(
            vec![ConfigEdit::UnassignOrganizationMembers {
                organization: args.name.clone(),
                members: args.accounts.clone(),
            }],
            &app.cancel,
            |live| {
                for member in &args.accounts {
                    if live.organizations().holder(member) != Some(&args.name) {
                        absent.push(format!(
                            "{member} was not assigned to organization {}",
                            args.name
                        ));
                    }
                }
                Ok::<(), ConfigError>(())
            },
        )
        .await?;
    prepared.commit(&app.cancel).await?;
    for note in absent {
        app.io.note(&note);
    }
    Ok(())
}

#[derive(Serialize)]
struct OrgLs {
    schema: u32,
    organizations: Vec<OrgRow>,
    unassigned: Vec<UnassignedRow>,
}

#[derive(Serialize)]
struct OrgRow {
    name: OrganizationName,
    connections: usize,
    members: Vec<MemberRow>,
}

#[derive(Serialize)]
struct MemberRow {
    account: String,
    kind: &'static str,
    connections: usize,
}

#[derive(Serialize)]
struct UnassignedRow {
    id: Uuid,
    provider: &'static str,
    email: Option<String>,
    label: String,
}

fn matches(member: &OrganizationMember, account: &ConnectedAccount) -> bool {
    match member {
        OrganizationMember::Email(email) => account.email_str() == Some(email.as_str()),
        OrganizationMember::Account(id) => *id == account.id,
    }
}

fn kind(member: &OrganizationMember) -> &'static str {
    match member {
        OrganizationMember::Email(_) => "email",
        OrganizationMember::Account(_) => "account",
    }
}

impl OrgLs {
    fn of(
        organizations: &Organizations,
        accounts: &[ConnectedAccount],
        conceal_names: bool,
    ) -> OrgLs {
        let mut owned: BTreeMap<&OrganizationName, Vec<&ConnectedAccount>> = BTreeMap::new();
        let mut unassigned = Vec::new();
        let mut concealed_members = 0_usize;
        for (index, account) in accounts.iter().enumerate() {
            match organizations.owner_of(account.id, account.email_str()) {
                Some(owner) => owned.entry(owner).or_default().push(account),
                None => unassigned.push(UnassignedRow {
                    id: account.id,
                    provider: account.provider.as_str(),
                    email: account
                        .email_str()
                        .filter(|_| !conceal_names)
                        .map(str::to_owned),
                    label: if conceal_names {
                        jackin_usage::dashboard::concealed_label(index)
                    } else {
                        plain(&account.label)
                    },
                }),
            }
        }
        OrgLs {
            schema: VIEW_SCHEMA,
            organizations: organizations
                .names()
                .map(|name| {
                    let held = owned.get(name).map_or(&[][..], Vec::as_slice);
                    OrgRow {
                        name: name.clone(),
                        connections: held.len(),
                        members: organizations
                            .members(name)
                            .into_iter()
                            .flatten()
                            .map(|member| MemberRow {
                                account: match member {
                                    OrganizationMember::Email(_) if conceal_names => {
                                        concealed_members += 1;
                                        format!("Email {concealed_members}")
                                    }
                                    _ => member.to_string(),
                                },
                                kind: kind(member),
                                connections: held
                                    .iter()
                                    .filter(|account| matches(member, account))
                                    .count(),
                            })
                            .collect(),
                    }
                })
                .collect(),
            unassigned,
        }
    }
}

fn connections(count: usize) -> String {
    match count {
        1 => "1 connection".to_owned(),
        n => format!("{n} connections"),
    }
}

async fn ls(app: &mut App, arg: &JsonArg) -> Result<(), CommandError> {
    let config = app.store.load().await?;
    let registry = AccountRegistry::open_read_only_with_vault(
        &database(app)?,
        Arc::clone(&app.deps.usage_vault),
    )
    .map_err(failure)?;
    let (accounts, conceal_names) = match &registry {
        Some(db) => (
            db.list().map_err(failure)?,
            db.dashboard_settings().is_ok_and(|s| s.conceal_names),
        ),
        None => (Vec::new(), false),
    };
    let view = OrgLs::of(config.organizations(), &accounts, conceal_names);
    if arg.json {
        return app.io.json(&view);
    }
    for row in &view.organizations {
        app.io
            .line(&format!("{}\t{}", row.name, connections(row.connections)))?;
        for member in &row.members {
            app.io.line(&format!(
                "  {}\t{}",
                member.account,
                connections(member.connections)
            ))?;
        }
    }
    if !view.unassigned.is_empty() {
        app.io.line(&format!(
            "no organization\t{}",
            connections(view.unassigned.len())
        ))?;
        for row in &view.unassigned {
            app.io.line(&format!(
                "  {}\t{}\t{}\t{}",
                row.id,
                row.provider,
                row.email.as_deref().unwrap_or("no email"),
                row.label
            ))?;
        }
    }
    Ok(())
}
