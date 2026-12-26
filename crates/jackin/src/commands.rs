// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

mod account;
mod agent;
mod attach;
mod build;
mod connections;
pub(crate) mod console;
mod doctor;
mod export;
mod gateway;
mod inspect;
mod load;
mod ls;
mod org;
mod power;
mod progress;
mod purge;
mod role;
mod shell;
pub(crate) mod usage;
mod usage_app;
mod workspace;

use crate::app::App;
use jackin_openshell::PowerAction;

use crate::cli::{Command, HintCommand, UsageArgs, UsageCommand, merge_org, reject_org};
use crate::error::CommandError;

pub(crate) async fn dispatch(app: &mut App, command: Command) -> Result<(), CommandError> {
    match command {
        Command::Gateway(command) => gateway::run(app, command).await,
        Command::Account(command) => account::run(app, command).await,
        Command::Doctor => doctor::run(app).await,
        Command::Build(args) => build::run(app, args).await,
        Command::Load(args) => load::run(app, *args).await,
        Command::Attach(args) => attach::run(app, args).await,
        Command::Agent(command) => agent::run(app, command).await,
        Command::Integrate(arg) => agent::integrate(app, arg).await,
        Command::Shell(arg) => shell::run(app, arg).await,
        Command::Export(arg) => export::run(app, arg).await,
        Command::Stop(arg) => power::run(app, arg, PowerAction::Stop).await,
        Command::Start(arg) => power::run(app, arg, PowerAction::Start).await,
        Command::Purge(args) => purge::run(app, args).await,
        Command::Ls(arg) => ls::run(app, &arg).await,
        Command::Usage(arg) => usage_command(app, arg).await,
        Command::Inspect(args) => inspect::run(app, args).await,
        Command::Role(command) => role::run(app, command).await,
        Command::Workspace(command) => workspace::run(app, command).await,
        Command::Org(command) => org::run(app, command).await,
    }
}

async fn usage_command(app: &mut App, arg: UsageArgs) -> Result<(), CommandError> {
    let UsageArgs { command, json, org } = arg;
    match command {
        Some(UsageCommand::Host(mut host)) => {
            reject_org(org.as_ref())?;
            host.json = host.json || json;
            usage::run(app, &host).await
        }
        Some(UsageCommand::Providers {
            provider,
            json: own,
            org: inner,
        }) => {
            connections::providers(
                app,
                provider.as_deref(),
                own || json,
                merge_org(org, inner)?,
            )
            .await
        }
        Some(UsageCommand::Hint(mut hint)) => {
            reject_org(org.as_ref())?;
            match &mut hint {
                HintCommand::Add(args) => args.json = args.json || json,
                HintCommand::Ls(args) => args.json = args.json || json,
                HintCommand::Rm(args) => args.json = args.json || json,
            }
            connections::hints(app, hint).await
        }
        Some(UsageCommand::Share { org: inner }) => {
            connections::usage(
                app,
                UsageCommand::Share {
                    org: merge_org(org, inner)?,
                },
            )
            .await
        }
        Some(UsageCommand::Details { filter, json: own }) => {
            let filter = filter.within(org)?;
            connections::usage(
                app,
                UsageCommand::Details {
                    filter,
                    json: own || json,
                },
            )
            .await
        }
        Some(UsageCommand::Refresh {
            filter,
            json: own,
            scheduled,
        }) => {
            let filter = filter.within(org)?;
            connections::usage(
                app,
                UsageCommand::Refresh {
                    filter,
                    json: own || json,
                    scheduled,
                },
            )
            .await
        }
        Some(UsageCommand::Snapshot { filter, json: own }) => {
            let filter = filter.within(org)?;
            connections::usage(
                app,
                UsageCommand::Snapshot {
                    filter,
                    json: own || json,
                },
            )
            .await
        }
        Some(UsageCommand::Plan { filter, json: own }) => {
            let filter = filter.within(org)?;
            connections::usage(
                app,
                UsageCommand::Plan {
                    filter,
                    json: own || json,
                },
            )
            .await
        }
        Some(UsageCommand::Local(mut local)) => {
            reject_org(org.as_ref())?;
            local.json = local.json || json;
            connections::usage(app, UsageCommand::Local(local)).await
        }
        Some(command) => {
            reject_org(org.as_ref())?;
            connections::usage(app, command).await
        }
        None => connections::overview(app, json, org).await,
    }
}
