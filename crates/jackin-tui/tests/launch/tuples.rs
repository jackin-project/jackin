// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use jackin_console::domain::agent::{Agent as ConsoleAgent, Provider as ConsoleProvider};
use jackin_console::domain::launch::RefusalReason;
use jackin_console::domain::tuple::InstanceChoice;
use jackin_console::launch::{LaunchEvent, LaunchTarget};
use jackin_core::{Account, AccountName, Agent, ConfigEdit, CredentialSource, HostPath, Provider};
use jackin_testkit::{ConsoleRig, Rig, RoleFixture, TestResult, guard};

use super::support::{console, labels, only};
use tokio_util::sync::CancellationToken;

const ROLE: &str = "schema = 1\n\n[role]\nname = \"sentinel\"\ndockerfile = \"Dockerfile\"\npolicy = \"policy.yaml\"\n\n[agents.codex]\ninstructions = \"instructions/codex.md\"\n\n[agents.claude]\ninstructions = \"instructions/claude.md\"\n\n[agents.omp]\ninstructions = \"instructions/omp.md\"\n\n[docker]\nenabled = false\n";

fn role() -> Result<RoleFixture, Box<dyn std::error::Error>> {
    Ok(RoleFixture::new("sentinel")?.manifest_text(ROLE.to_owned()))
}

async fn launch(
    console: &mut ConsoleRig,
    agent: ConsoleAgent,
    provider: ConsoleProvider,
) -> Result<Vec<LaunchEvent>, Box<dyn std::error::Error>> {
    let app = console.console().app();
    let world = &app.world;
    let workspace = world
        .workspaces
        .iter()
        .find(|found| found.name == "platform-backend")
        .map(|found| found.id)
        .ok_or("platform-backend workspace")?;
    let mut feed = world.backend.launch(
        world,
        &LaunchTarget {
            workspace: Some(workspace),
            role: "sentinel".to_owned(),
            instances: vec![InstanceChoice {
                agent,
                provider,
                account: None,
                model: String::new().into(),
            }],
            task: None,
        },
    );
    let mut events = Vec::new();
    for _ in 0..4000 {
        events.extend(feed.poll(world));
        if events.iter().any(|event| {
            matches!(
                event,
                LaunchEvent::Ready(_) | LaunchEvent::Failed(_) | LaunchEvent::Refused(_)
            )
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    Ok(events)
}

async fn add_zai_account(rig: &Rig) -> Result<(), Box<dyn std::error::Error>> {
    let path = HostPath::parse(&rig.home.as_path().join("zai.key"))?;
    tokio::fs::write(path.as_path(), "test-key").await?;
    rig.world
        .config
        .edit(
            vec![
                ConfigEdit::AddAccount(Account::new(
                    AccountName::parse("zai-work")?,
                    Provider::Zai,
                    CredentialSource::File { path },
                )?),
                ConfigEdit::SetDefaultAccount {
                    account: AccountName::parse("zai-work")?,
                },
            ],
            &CancellationToken::new(),
        )
        .await?;
    Ok(())
}

async fn launch_selection(
    rig: &Rig,
    instances: Vec<InstanceChoice>,
) -> Result<Vec<LaunchEvent>, Box<dyn std::error::Error>> {
    let mut console = console(rig).await?;
    let app = console.console().app();
    let world = &app.world;
    let workspace = world
        .workspaces
        .iter()
        .find(|found| found.name == "platform-backend")
        .map(|found| found.id)
        .ok_or("platform-backend workspace")?;
    let mut feed = world.backend.launch(
        world,
        &LaunchTarget {
            workspace: Some(workspace),
            role: "sentinel".to_owned(),
            instances,
            task: None,
        },
    );
    let mut events = Vec::new();
    let mut terminal = false;
    let mut quiet = 0;
    for _ in 0..4000 {
        let batch = feed.poll(world);
        let reached = batch.iter().any(|event| {
            matches!(
                event,
                LaunchEvent::Ready(_) | LaunchEvent::Failed(_) | LaunchEvent::Refused(_)
            )
        });
        let empty = batch.is_empty();
        events.extend(batch);
        if reached {
            terminal = true;
        }
        if terminal {
            if empty {
                quiet += 1;
                if quiet >= 20 {
                    break;
                }
            } else {
                quiet = 0;
            }
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    if !terminal {
        return Err("the launch never reached a terminal event".into());
    }
    Ok(events)
}

fn terminal(events: &[LaunchEvent]) -> (usize, usize, usize) {
    let ready = events
        .iter()
        .filter(|event| matches!(event, LaunchEvent::Ready(_)))
        .count();
    let failed = events
        .iter()
        .filter(|event| matches!(event, LaunchEvent::Failed(_)))
        .count();
    let refused = events
        .iter()
        .filter(|event| matches!(event, LaunchEvent::Refused(_)))
        .count();
    (ready, failed, refused)
}

fn only_failure(events: &[LaunchEvent]) -> &jackin_console::launch::FailedLaunch {
    let failures = events
        .iter()
        .filter_map(|event| match event {
            LaunchEvent::Failed(failed) => Some(failed.as_ref()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(failures.len(), 1, "{events:?}");
    failures[0]
}

fn choice(
    agent: ConsoleAgent,
    provider: ConsoleProvider,
    account: Option<&str>,
    model: &str,
) -> InstanceChoice {
    InstanceChoice {
        agent,
        provider,
        account: account.map(str::to_owned),
        model: model.into(),
    }
}

fn assert_no_effects(rig: &Rig) {
    assert!(rig.gateway().sandboxes().is_empty());
    assert!(rig.gateway().providers().is_empty());
    assert!(rig.world.engine.builds().is_empty());
}

#[tokio::test]
async fn a_multi_selection_with_distinct_credentials_launches_every_instance() -> TestResult {
    guard(async {
        let rig = Rig::builder().role(role()?).build().await?;
        let events = launch_selection(
            &rig,
            vec![
                choice(
                    ConsoleAgent::ClaudeCode,
                    ConsoleProvider::Zai,
                    Some("work"),
                    "glm-5.3",
                ),
                choice(
                    ConsoleAgent::Omp,
                    ConsoleProvider::Zai,
                    Some("work"),
                    "glm-5.3",
                ),
            ],
        )
        .await?;
        assert_eq!(terminal(&events), (1, 0, 0), "{events:?}");
        let found = labels(&only(&rig)?)?.planned.agents;
        let expected = jackin_core::AgentInstances::new(vec![
            jackin_core::AgentInstance::new(
                Agent::ClaudeCode,
                Provider::Zai,
                AccountName::parse("work")?,
                "glm-5.3".to_owned(),
            ),
            jackin_core::AgentInstance::new(
                Agent::Omp,
                Provider::Zai,
                AccountName::parse("work")?,
                "glm-5.3".to_owned(),
            ),
        ])?;
        assert_eq!(found, expected);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_shared_credential_multi_selection_fails_instead_of_launching_the_lead() -> TestResult {
    guard(async {
        let rig = Rig::builder().role(role()?).build().await?;
        let events = launch_selection(
            &rig,
            vec![
                choice(
                    ConsoleAgent::Omp,
                    ConsoleProvider::Zai,
                    Some("work"),
                    "glm-5.3",
                ),
                choice(
                    ConsoleAgent::Codex,
                    ConsoleProvider::Zai,
                    Some("work"),
                    "glm-5.3",
                ),
            ],
        )
        .await?;
        assert_eq!(terminal(&events), (0, 1, 0), "{events:?}");
        let failure = only_failure(&events);
        assert_eq!(failure.failure.stage, 3, "{events:?}");
        assert_eq!(
            failure.failure.summary,
            "credential environment variable ZAI_API_KEY is shared by tuples T09 and T18"
        );
        assert_no_effects(&rig);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_multi_selection_with_an_unset_account_fails_instead_of_launching_the_lead() -> TestResult
{
    guard(async {
        let rig = Rig::builder().role(role()?).build().await?;
        let events = launch_selection(
            &rig,
            vec![
                choice(
                    ConsoleAgent::Codex,
                    ConsoleProvider::Zai,
                    Some("work"),
                    "glm-5.3",
                ),
                choice(
                    ConsoleAgent::Omp,
                    ConsoleProvider::MiniMax,
                    None,
                    "minimax-m3",
                ),
            ],
        )
        .await?;
        assert_eq!(terminal(&events), (0, 1, 0), "{events:?}");
        let failure = only_failure(&events);
        assert_eq!(failure.failure.stage, 3, "{events:?}");
        assert_eq!(
            failure.failure.summary,
            "no account is selected for agent omp with provider minimax"
        );
        assert_no_effects(&rig);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unknown_tuple_has_the_same_failure_for_blank_and_explicit_models() -> TestResult {
    guard(async {
        for model in ["", "glm-5.3"] {
            let rig = Rig::builder().role(role()?).build().await?;
            add_zai_account(&rig).await?;
            let events = launch_selection(
                &rig,
                vec![choice(
                    ConsoleAgent::KimiCode,
                    ConsoleProvider::Zai,
                    Some("zai-work"),
                    model,
                )],
            )
            .await?;
            assert_eq!(terminal(&events), (0, 1, 0), "{events:?}");
            let failure = only_failure(&events);
            assert_eq!(failure.failure.stage, 0, "{events:?}");
            assert_eq!(
                failure.failure.summary,
                "tuple kimi with provider zai is not supported: unknown tuple"
            );
            assert_no_effects(&rig);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn supported_non_codex_tuples_launch_with_blank_model_defaults() -> TestResult {
    guard(async {
        for agent in [
            ConsoleAgent::Omp,
            ConsoleAgent::ClaudeCode,
            ConsoleAgent::Codex,
        ] {
            let rig = Rig::builder().role(role()?).build().await?;
            let mut console = console(&rig).await?;
            add_zai_account(&rig).await?;
            let events = launch(&mut console, agent, ConsoleProvider::Zai).await?;
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, LaunchEvent::Ready(_))),
                "{agent:?}: {events:?}"
            );
            let handle = only(&rig)?;
            let instances: jackin_core::AgentInstances = serde_json::from_slice(
                &handle
                    .file(&jackin_core::SandboxPath::from_static(
                        "/sandbox/.jackin/agents.json",
                    ))
                    .ok_or("no agents.json")?,
            )?;
            let lead = instances.lead();
            let expected_agent = match agent {
                ConsoleAgent::Omp => Agent::Omp,
                ConsoleAgent::ClaudeCode => Agent::ClaudeCode,
                ConsoleAgent::Codex => Agent::Codex,
                _ => unreachable!(),
            };
            assert_eq!(lead.agent, expected_agent);
            assert_eq!(lead.provider, Provider::Zai);
            assert_eq!(lead.account.as_str(), "zai-work");
            assert_eq!(lead.model, "glm-5.3");
            assert_eq!(rig.gateway().sandboxes().len(), 1);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unavailable_and_blocked_tuples_retain_exact_reasons_without_effects() -> TestResult {
    guard(async {
        for (agent, provider, expected_agent, expected_provider, reason) in [
            (
                ConsoleAgent::KimiCode,
                ConsoleProvider::Moonshot,
                Agent::KimiCode,
                Provider::Kimi,
                "native refresh and final live proof pending",
            ),
            (
                ConsoleAgent::ClaudeCode,
                ConsoleProvider::Anthropic,
                Agent::ClaudeCode,
                Provider::Claude,
                "vendor clarification pending",
            ),
        ] {
            let rig = Rig::new().await?;
            let mut console = console(&rig).await?;
            let events = launch(&mut console, agent, provider).await?;
            let expected = format!(
                "tuple {} with provider {} is not supported: {reason}",
                expected_agent.as_str(),
                expected_provider.as_str()
            );
            let failure = events.iter().find_map(|event| match event {
                LaunchEvent::Failed(failed) => Some(failed),
                _ => None,
            });
            assert_eq!(
                failure.map(|failed| failed.failure.summary.as_str()),
                Some(expected.as_str()),
                "{events:?}"
            );
            assert!(!events.iter().any(|event| matches!(
                event,
                LaunchEvent::Refused(RefusalReason::AgentNotLaunchable { .. })
            )));
            assert!(rig.gateway().sandboxes().is_empty());
            assert!(rig.gateway().providers().is_empty());
            assert!(rig.world.engine.builds().is_empty());
        }
        Ok(())
    })
    .await
}
