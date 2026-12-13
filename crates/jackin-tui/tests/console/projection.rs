// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_console::domain::instance::{ID_PREFIX, InstanceStatus};
use std::collections::BTreeMap;

use jackin_core::{
    AccountName, AgentInstance, AgentInstances, AttemptId, ConfigEdit, DockerLabel, ImageId,
    Labels, LaunchId, Phase, PlannedLabels, PolicyLabel, RoleName, SandboxLabels, SandboxName,
    SandboxSummary, SupervisorReading, SupervisorState, TerminalText, WorkspaceName,
};
use jackin_openshell::{Gateway, GatewayError, GatewayOp, PowerAction};
use jackin_session::{Unexported, WorkState};
use jackin_testkit::{ConsoleRig, Fault, Rig, TestResult, World, guard, launch_id};
use jackin_tui::{Facts, Fleet, GatewayState, IdTable, ObservedSandbox, ProjectInput, project};
use tokio_util::sync::CancellationToken;

fn status_of(console: &mut ConsoleRig, id: u8) -> Option<InstanceStatus> {
    let run = launch_id(id).to_string();
    console
        .console()
        .app()
        .world
        .instances
        .iter()
        .filter_map(|entry| entry.as_available())
        .find(|i| i.run_id == run)
        .map(|i| i.status)
}

#[tokio::test]
async fn roster_maps_phase_and_exit_code() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        for id in [1, 2, 3, 4] {
            rig.launch(id).await?;
        }
        rig.handle(2).await?.exit_codex(3);
        rig.handle(3).await?.exit_codex(0);
        rig.world
            .session
            .power(
                &rig.sandbox_name(4)?,
                PowerAction::Stop,
                &CancellationToken::new(),
            )
            .await?;
        let mut console = ConsoleRig::seeded(&rig).await?;
        assert_eq!(status_of(&mut console, 1), Some(InstanceStatus::Running));
        assert_eq!(status_of(&mut console, 2), Some(InstanceStatus::Crashed));
        assert_eq!(
            status_of(&mut console, 3),
            Some(InstanceStatus::CleanExited)
        );
        assert_eq!(
            status_of(&mut console, 4),
            Some(InstanceStatus::RestoreAvailable)
        );
        let screen = console.screen();
        assert!(screen.contains("1 running"), "{screen}");
        console.keys("down")?;
        let screen = console.screen();
        for word in ["running", "crashed", "exited", "restore available"] {
            assert!(screen.contains(word), "{word} is not on:\n{screen}");
        }
        let first = console.console().app().world.instances[0].clone();
        let first = first.as_available().ok_or("available instance")?;
        assert_eq!(first.role.as_deref(), Some("sentinel"));
        assert!(
            first.id.short_label().starts_with(ID_PREFIX),
            "{}",
            first.id
        );
        assert_eq!(first.account.as_deref(), None);
        assert_eq!(first.workdir.as_deref(), Some("/sandbox/project"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_console_projection_never_shows_the_agents_digest_as_an_account() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        rig.launch(1).await?;
        let handle = rig.handle(1).await?;
        let labels = SandboxLabels::from_labels(&handle.labels())?;
        let digest = labels.planned.agents.agents_label();
        let mut console = ConsoleRig::seeded(&rig).await?;
        let world = &console.console().app().world;
        assert!(!world.instances.is_empty());
        for entry in &world.instances {
            let instance = entry.as_available().ok_or("available instance")?;
            assert_eq!(instance.account, None);
            assert!(instance.accounts.is_empty());
            assert!(instance.agents.is_empty());
        }
        let screen = console.screen();
        assert!(!screen.contains(digest.as_str()), "{screen}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn roster_hides_unmanaged_and_notes_unreadable() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        rig.launch(1).await?;
        let gateway = &rig.world.gateway;
        let ghost = SandboxName::parse("jackin-ghost-0000")?;
        let broken = SandboxName::parse("jackin-broken-0002")?;
        let blank = SandboxName::parse("jackin-blank-0003")?;
        gateway.insert_unmanaged(&ghost, Labels::from_pairs([])?, Phase::Ready)?;
        gateway.insert_unmanaged(
            &broken,
            Labels::from_pairs([
                ("jackin.dev/managed".to_owned(), "true".to_owned()),
                (
                    "jackin.dev/workspace".to_owned(),
                    "platform-backend".to_owned(),
                ),
                ("jackin.dev/role".to_owned(), "sentinel".to_owned()),
            ])?,
            Phase::Ready,
        )?;
        gateway.insert_unmanaged(
            &blank,
            Labels::from_pairs([("jackin.dev/managed".to_owned(), "true".to_owned())])?,
            Phase::Stopped,
        )?;
        let created = gateway
            .sandbox(&broken)
            .and_then(|handle| handle.created_at())
            .map(|created| created.0)
            .ok_or("broken creation time")?;
        gateway
            .sandbox(&blank)
            .ok_or("blank sandbox")?
            .forget_created_at();
        let mut console = ConsoleRig::seeded(&rig).await?;
        let world = &console.console().app().world;
        assert_eq!(world.instances.len(), 3);
        assert!(!world.instances.iter().any(|entry| {
            entry.id().gateway == gateway.name().to_string()
                && entry.id().sandbox_name == ghost.to_string()
        }));
        let workspace = world
            .workspaces
            .iter()
            .find(|workspace| workspace.name == "platform-backend")
            .map(|workspace| workspace.id)
            .ok_or("workspace id")?;
        let entry = world
            .instances
            .iter()
            .find(|entry| entry.id().sandbox_name == broken.to_string())
            .ok_or("broken row")?;
        let jackin_console::domain::instance::InstanceEntry::Unavailable(unavailable) = entry
        else {
            return Err("broken row was fabricated as available".into());
        };
        assert_eq!(unavailable.id.gateway, gateway.name().to_string());
        assert_eq!(unavailable.id.sandbox_name, broken.to_string());
        assert_eq!(unavailable.workspace, Some(workspace));
        assert_eq!(
            unavailable.workspace_name.as_deref(),
            Some("platform-backend")
        );
        assert_eq!(unavailable.role.as_deref(), Some("sentinel"));
        assert_eq!(
            unavailable.phase,
            jackin_console::domain::instance::SandboxPhase::Ready
        );
        assert_eq!(unavailable.created_secs, Some(created));
        assert!(unavailable.reason.contains("missing label"));
        let blank_entry = world
            .instances
            .iter()
            .find(|entry| entry.id().sandbox_name == blank.to_string())
            .ok_or("blank row")?;
        let jackin_console::domain::instance::InstanceEntry::Unavailable(blank) = blank_entry
        else {
            return Err("blank row was fabricated as available".into());
        };
        assert_eq!(blank.workspace, None);
        assert_eq!(blank.workspace_name, None);
        assert_eq!(blank.role, None);
        assert_eq!(blank.created_secs, None);
        assert_eq!(
            blank.phase,
            jackin_console::domain::instance::SandboxPhase::Stopped
        );
        assert!(
            console
                .status_line()
                .contains("2 sandboxes have labels jackin cannot read"),
            "{}",
            console.status_line()
        );
        rig.world
            .config
            .edit(
                vec![ConfigEdit::RemoveWorkspace(WorkspaceName::parse(
                    "platform-backend",
                )?)],
                &CancellationToken::new(),
            )
            .await?;
        let mut console = ConsoleRig::new(&rig.world).await?;
        let world = &console.console().app().world;
        let entry = world
            .instances
            .iter()
            .find(|entry| entry.id().sandbox_name == broken.to_string())
            .ok_or("broken row after workspace removal")?;
        let jackin_console::domain::instance::InstanceEntry::Unavailable(unavailable) = entry
        else {
            return Err("broken row became available".into());
        };
        assert_eq!(unavailable.workspace, None);
        assert_eq!(
            unavailable.workspace_name.as_deref(),
            Some("platform-backend")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn removed_workspace_label_lists_without_workspace() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        rig.launch(1).await?;
        rig.world.seed_all(&rig.config).await?;
        rig.world
            .config
            .edit(
                vec![ConfigEdit::RemoveWorkspace(WorkspaceName::parse(
                    "platform-backend",
                )?)],
                &CancellationToken::new(),
            )
            .await?;
        let mut console = ConsoleRig::new(&rig.world).await?;
        let world = &console.console().app().world;
        assert!(world.workspaces.is_empty());
        assert_eq!(world.instances.len(), 1);
        assert_eq!(world.instances[0].workspace_id(), None);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn list_failure_on_one_gateway() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        rig.launch(1).await?;
        rig.world.seed_all(&rig.config).await?;
        let lost = jackin_core::GatewayName::parse("lost")?;
        let entry = rig
            .config
            .gateways()
            .next()
            .map(|(_, entry)| entry.clone())
            .ok_or("the rig has no gateway")?;
        rig.world
            .config
            .edit(
                vec![ConfigEdit::AddGateway {
                    name: lost.clone(),
                    entry,
                }],
                &CancellationToken::new(),
            )
            .await?;
        let mut console = ConsoleRig::builder(&rig.world)
            .gateway(
                lost,
                GatewayState::Failed(GatewayError::Unreachable {
                    endpoint: "10.0.0.9:8080".to_owned(),
                    message: "connection refused".to_owned(),
                }),
            )
            .build()
            .await?;
        assert_eq!(status_of(&mut console, 1), Some(InstanceStatus::Running));
        let status = console.status_line();
        assert!(
            status.contains("Could not list sandboxes on lost"),
            "{status}"
        );
        let world = &console.console().app().world;
        assert_eq!(
            world.daemon_health,
            jackin_console::world::DaemonHealth::Stale
        );
        assert_eq!(world.arbiter.discovery, Ok(1));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn list_failure_on_every_gateway() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        rig.launch(1).await?;
        rig.world.seed_all(&rig.config).await?;
        rig.world.gateway.inject(Fault::FailNext {
            op: GatewayOp::Find,
            error: GatewayError::Unreachable {
                endpoint: "10.0.0.9:8080".to_owned(),
                message: "connection refused".to_owned(),
            },
        });
        let mut console = ConsoleRig::new(&rig.world).await?;
        assert_eq!(
            console.console().app().route(),
            jackin_console::app::Route::Manager
        );
        assert!(console.console().app().world.instances.is_empty());
        assert_eq!(
            console.console().app().world.arbiter.discovery,
            Err(jackin_console::arbiter::DiscoveryError::IndexUnreadable)
        );
        assert!(
            console
                .status_line()
                .contains("Could not confirm running instances"),
            "{}",
            console.status_line()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn list_failure_on_every_gateway_during_a_refresh_stales_discovery() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        let mut console = ConsoleRig::seeded(&rig).await?;
        console.skip_intro();
        let world = &console.console().app().world;
        assert_eq!(
            world.daemon_health,
            jackin_console::world::DaemonHealth::Healthy
        );
        assert_eq!(world.arbiter.discovery, Ok(0));
        rig.world.gateway.inject(Fault::FailNext {
            op: GatewayOp::Find,
            error: GatewayError::Unreachable {
                endpoint: "10.0.0.9:8080".to_owned(),
                message: "connection refused".to_owned(),
            },
        });
        console.elapse(5);
        console.tick(5);
        console.settle().await?;
        let world = &console.console().app().world;
        assert_eq!(
            world.daemon_health,
            jackin_console::world::DaemonHealth::Stale
        );
        assert_eq!(
            world.arbiter.discovery,
            Err(jackin_console::arbiter::DiscoveryError::IndexUnreadable)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn empty_config_and_fleet() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut console = ConsoleRig::new(&world).await?;
        console.skip_intro();
        let screen = console.screen();
        assert!(
            screen.contains("Create a workspace from this directory"),
            "{screen}"
        );
        let world = &console.console().app().world;
        assert!(world.workspaces.is_empty() && world.accounts.accounts.is_empty());
        assert_eq!(
            world.daemon_health,
            jackin_console::world::DaemonHealth::Healthy
        );
        assert!(world.instances.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_brings_in_a_new_sandbox() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        let mut console = ConsoleRig::seeded(&rig).await?;
        console.skip_intro();
        assert!(console.console().app().world.instances.is_empty());
        rig.launch(1).await?;
        for _ in 0..8 {
            console.elapse(1);
            console.tick(1);
        }
        console.settle().await?;
        assert_eq!(status_of(&mut console, 1), Some(InstanceStatus::Running));
        Ok(())
    })
    .await
}

fn left(unusable: &[&str]) -> WorkState {
    WorkState::Unexported(Unexported {
        uncommitted: 0,
        branches: Vec::new(),
        detached: None,
        worktrees: Vec::new(),
        unusable: unusable
            .iter()
            .map(|name| TerminalText::sanitize(name.as_bytes()))
            .collect(),
    })
}

#[tokio::test]
async fn work_that_cannot_be_exported_keeps_the_sandbox_marked_as_preserved() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        rig.launch(1).await?;
        let summary = rig
            .world
            .session
            .list(&CancellationToken::new())
            .await?
            .sandboxes
            .into_iter()
            .next()
            .ok_or("no sandbox")?;
        let config = rig.world.config.load().await?;
        let facts = Facts {
            version: "test".to_owned(),
            config_path: "config.toml".to_owned(),
            home: "/home/test".to_owned(),
            now_secs: 0,
        };
        let exited = SupervisorReading::Reported(SupervisorState::Exited {
            attempt: AttemptId::FIRST,
            code: 0,
        });
        let cases = [
            (
                Some(left(&["worktree at /sandbox/x"])),
                InstanceStatus::PreservedUnpushed,
            ),
            (Some(left(&[])), InstanceStatus::CleanExited),
            (Some(WorkState::Exported), InstanceStatus::CleanExited),
            (None, InstanceStatus::CleanExited),
        ];
        for (work, expected) in cases {
            let fleet = Fleet {
                sandboxes: vec![ObservedSandbox {
                    gateway: rig.world.gateway.name().clone(),
                    summary: summary.clone(),
                    supervisor: Some(exited.clone()),
                    work: work.clone(),
                    task: None,
                }],
                unreadable: Vec::new(),
                gateways: Vec::new(),
            };
            let snapshot = project(
                &ProjectInput {
                    config: &config,
                    fleet: &fleet,
                    facts: &facts,
                    roles: &BTreeMap::new(),
                    checks: &BTreeMap::new(),
                    origins: &BTreeMap::new(),
                },
                &mut IdTable::new(),
            );
            let statuses: Vec<_> = snapshot
                .instances
                .iter()
                .filter_map(|entry| entry.as_available().map(|instance| instance.status))
                .collect();
            assert_eq!(statuses, vec![expected], "{work:?}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn session_projection_labels_the_lead_agent() -> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        let config = rig.world.config.load().await?;
        let digits = "a".repeat(64);
        let labels = SandboxLabels {
            planned: PlannedLabels {
                workspace: WorkspaceName::parse("work")?,
                role: RoleName::parse("lead")?,
                agents: AgentInstances::new(vec![AgentInstance::new(
                    jackin_core::Agent::ClaudeCode,
                    jackin_core::Provider::Claude,
                    AccountName::parse("work")?,
                    "claude".to_owned(),
                )])?,
                policy: PolicyLabel::of("policy"),
                launch: LaunchId::generate()?,
            },
            image: ImageId::parse(&format!("sha256:{digits}"))?.label_value(),
            docker: DockerLabel::Off,
        };
        let summary = SandboxSummary {
            name: SandboxName::parse("jackin-test-0000")?,
            labels,
            phase: Phase::Ready,
            created_at: None,
        };
        let fleet = Fleet {
            sandboxes: vec![ObservedSandbox {
                gateway: rig.world.gateway.name().clone(),
                summary: summary.clone(),
                supervisor: Some(SupervisorReading::Reported(SupervisorState::Running {
                    attempt: AttemptId::FIRST,
                })),
                work: None,
                task: None,
            }],
            unreadable: Vec::new(),
            gateways: Vec::new(),
        };
        let facts = Facts {
            version: "test".to_owned(),
            config_path: "config.toml".to_owned(),
            home: "/home/test".to_owned(),
            now_secs: 0,
        };
        let snapshot = project(
            &ProjectInput {
                config: &config,
                fleet: &fleet,
                facts: &facts,
                roles: &BTreeMap::new(),
                checks: &BTreeMap::new(),
                origins: &BTreeMap::new(),
            },
            &mut IdTable::new(),
        );
        let instances: Vec<_> = snapshot
            .instances
            .iter()
            .filter_map(|entry| entry.as_available())
            .collect();
        assert_eq!(instances.len(), 1);
        assert_eq!(
            instances[0].agent,
            jackin_console::domain::agent::Agent::ClaudeCode
        );
        let sessions = instances[0]
            .sessions
            .as_ref()
            .map_err(|e| format!("{e:?}"))?;
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].label,
            jackin_console::domain::agent::Agent::ClaudeCode.label()
        );
        assert_ne!(sessions[0].label, "Codex");
        Ok(())
    })
    .await
}
