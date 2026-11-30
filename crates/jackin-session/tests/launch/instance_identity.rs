// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use jackin_core::{
    Account, AccountName, Agent, AgentInstance, AgentInstances, ConfigEdit, CredentialSource,
    EnvName, FileMode, HostPath, Provider, SandboxPath, Sha256, sandbox_layout,
};
use jackin_openshell::{GatewayError, GatewayOp, TermSize, TerminalEvent};
use jackin_session::{
    AgentNamesError, AttachError, AttachRequest, IntegrateError, LaunchError, LaunchRequest,
    SecondaryAttachError, plan_launch,
};
use jackin_testkit::{
    Fault, Outcome, ProgramScript, Rig, SandboxHandle, Trigger, default_limits, launch_id,
};
use tokio_util::sync::CancellationToken;

use super::support::{
    LiveInstance, TestResult, failure, guard, identity_queries, launch_rig, multi_agent_rig, ready,
    stale_pid,
};
use super::tap::Tap;

fn members(lead: Agent) -> Result<AgentInstances, Box<dyn std::error::Error>> {
    let codex = AgentInstance::new(
        Agent::Codex,
        Provider::Zai,
        AccountName::parse("work")?,
        "glm-5.3".to_owned(),
    );
    let claude = AgentInstance::new(
        Agent::ClaudeCode,
        Provider::Zai,
        AccountName::parse("zai-work")?,
        "glm-5.3".to_owned(),
    );
    Ok(AgentInstances::new(if lead == Agent::ClaudeCode {
        vec![claude, codex]
    } else {
        vec![codex, claude]
    })?)
}

async fn configured() -> Result<Rig, Box<dyn std::error::Error>> {
    let rig = multi_agent_rig().await?;
    let key = HostPath::parse(&rig.home.as_path().join("zai.key"))?;
    rig.world
        .fs
        .write_new(&key, b"SYNTHETIC-ZAI-IDENTITY", FileMode(0o600))
        .await?;
    let account = Account::new(
        AccountName::parse("zai-work")?,
        Provider::Zai,
        CredentialSource::File { path: key },
    )?;
    rig.world
        .config
        .edit(
            vec![ConfigEdit::AddAccount(account)],
            &CancellationToken::new(),
        )
        .await?;
    let config = rig.world.config.load().await?;
    let codex = config
        .account(&AccountName::parse("work")?)
        .ok_or("Codex account")?;
    rig.world
        .session
        .sync_account(codex, Agent::Codex, &CancellationToken::new())
        .await?;
    Ok(rig)
}

async fn run(rig: &Rig, request: LaunchRequest) -> Result<Outcome, Box<dyn std::error::Error>> {
    let config = rig.world.config.load().await?;
    let plan = plan_launch(&config, &rig.loaded, request)?;
    Ok(rig
        .run_planned(&rig.world.session, plan, CancellationToken::new())
        .await)
}

async fn stop_when_idle(
    rig: &Rig,
    sandbox: &jackin_core::SandboxName,
) -> Result<(), IntegrateError> {
    loop {
        match rig
            .world
            .session
            .stop_instance(sandbox, Agent::Codex, &CancellationToken::new())
            .await
        {
            Err(IntegrateError::Busy { .. }) => tokio::time::sleep(Duration::from_millis(10)).await,
            other => return other,
        }
    }
}

fn size() -> Result<TermSize, Box<dyn std::error::Error>> {
    Ok(TermSize {
        cols: NonZeroU16::new(100).ok_or("columns")?,
        rows: NonZeroU16::new(30).ok_or("rows")?,
    })
}

async fn wait_main(handle: &SandboxHandle, expected: &[u8]) -> TestResult {
    for _ in 0..400 {
        if handle.main_input() == expected {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(handle.main_input(), expected);
    Ok(())
}

#[tokio::test]
async fn nonlexical_lead_attach_routes_main_and_secondary_terminal_contexts() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(31)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let shims = handle.root().join("bin");
        std::fs::create_dir_all(&shims)?;
        let codex = shims.join("codex");
        std::fs::write(&codex, b"#!/bin/sh\nexec cat\n")?;
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755))?;
        let mut owner = AttachRequest::owner(target.clone(), size()?);
        owner.agent = Some(Agent::ClaudeCode);
        let mut lead = rig
            .world
            .session
            .attach(owner, &CancellationToken::new())
            .await?;
        assert!(handle.shells().is_empty());
        lead.input(b"lead-identity-input".to_vec()).await?;
        wait_main(&handle, b"lead-identity-input").await?;
        rig.gateway().script_program(
            &SandboxPath::from_static("/usr/bin/pkill"),
            ProgramScript {
                exit_code: 1,
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let mut other = AttachRequest::owner(target.clone(), size()?);
        other.agent = Some(Agent::Codex);
        let mut secondary = rig
            .world
            .session
            .attach(other, &CancellationToken::new())
            .await?;
        let shells = handle.shells();
        assert_eq!(shells.len(), 1);
        assert_eq!(shells[0].workdir.as_str(), "/sandbox/work/codex/project");
        assert_eq!(
            shells[0]
                .env
                .get(&EnvName::parse("HOME")?)
                .map(String::as_str),
            Some("/sandbox/.jackin/homes/codex")
        );
        secondary
            .input(b"printf secondary-input\n".to_vec())
            .await?;
        assert_eq!(handle.main_input(), b"lead-identity-input");
        drop(secondary);
        lead.detach().await?;
        let mut absent = AttachRequest::owner(target, size()?);
        absent.agent = Some(Agent::GrokBuild);
        assert!(matches!(
            rig.world
                .session
                .attach(absent, &CancellationToken::new())
                .await,
            Err(AttachError::NotFound(_))
        ));
        assert_eq!(handle.shells().len(), 1);
        assert_eq!(handle.attachments(), 0);
        Ok(())
    })
    .await
}

fn attach_variant(error: &AttachError) -> &'static str {
    match error {
        AttachError::Gateway(_) => "Gateway",
        AttachError::NotFound(_) => "NotFound",
        AttachError::NotManaged(_) => "NotManaged",
        AttachError::MainProcessEnded { .. } => "MainProcessEnded",
        AttachError::EnvFile { .. } => "EnvFile",
        AttachError::Secondary { failure, .. } => match failure {
            SecondaryAttachError::Busy => "Secondary::Busy",
            SecondaryAttachError::Fs(_) => "Secondary::Fs",
            SecondaryAttachError::Path(_) => "Secondary::Path",
            SecondaryAttachError::CancelledAfterStop => "Secondary::CancelledAfterStop",
            SecondaryAttachError::StopUnconfirmed(_) => "Secondary::StopUnconfirmed",
            SecondaryAttachError::RecordCleanup(_) => "Secondary::RecordCleanup",
            SecondaryAttachError::OpenUnconfirmed(_) => "Secondary::OpenUnconfirmed",
            SecondaryAttachError::RecordMissing(_) => "Secondary::RecordMissing",
            SecondaryAttachError::OpenFailedAfterStop(_) => "Secondary::OpenFailedAfterStop",
        },
    }
}

fn integrate_variant(error: &IntegrateError) -> &'static str {
    match error {
        IntegrateError::Gateway(_) => "Gateway",
        IntegrateError::NotManaged(_) => "NotManaged",
        IntegrateError::Conflict { .. } => "Conflict",
        IntegrateError::UnknownAgent { .. } => "UnknownAgent",
        IntegrateError::Busy { .. } => "Busy",
        IntegrateError::Fs(_) => "Fs",
        IntegrateError::Path(_) => "Path",
    }
}

#[tokio::test]
async fn a_second_secondary_attach_and_a_stop_are_refused_until_the_replacement_records_itself()
-> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(53)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        let stopped = live.record().await?;
        std::fs::write(&record, &stopped)?;
        for (program, code) in [("/usr/bin/kill", 0), ("/usr/bin/ps", 1)] {
            rig.gateway().script_program(
                &SandboxPath::from_static(program),
                ProgramScript {
                    exit_code: code,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                },
            );
        }
        let stop = Trigger::Program(SandboxPath::from_static("/bin/sh"));
        let exec = Trigger::Exec;
        for trigger in [stop.clone(), exec.clone()] {
            rig.gateway().inject(Fault::HoldAt { trigger });
        }
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);

        let first = {
            let session = rig.world.session.clone();
            let request = request.clone();
            tokio::spawn(async move { session.attach(request, &CancellationToken::new()).await })
        };
        assert!(rig.gateway().until_held(&stop).await);

        let refused = tokio::time::timeout(
            Duration::from_secs(20),
            rig.world
                .session
                .attach(request.clone(), &CancellationToken::new()),
        )
        .await
        .expect("the second attach did not answer");
        match &refused {
            Err(AttachError::Secondary {
                sandbox,
                agent,
                gateway,
                failure: SecondaryAttachError::Busy,
            }) => {
                assert_eq!(sandbox, &target.sandbox);
                assert_eq!(*agent, Agent::Codex);
                assert_eq!(gateway, rig.world.session.gateway_name());
            }
            other => panic!(
                "expected a busy secondary attach, saw {}",
                other.as_ref().err().map_or("Ok", attach_variant)
            ),
        }

        let stopped_while_attached = tokio::time::timeout(
            Duration::from_secs(20),
            rig.world.session.stop_instance(
                &target.sandbox,
                Agent::Codex,
                &CancellationToken::new(),
            ),
        )
        .await
        .expect("the stop did not answer");
        match &stopped_while_attached {
            Err(IntegrateError::Busy { sandbox, agent }) => {
                assert_eq!(sandbox, &target.sandbox);
                assert_eq!(*agent, Agent::Codex);
            }
            other => panic!(
                "expected a busy stop, saw {}",
                other.as_ref().err().map_or("Ok", integrate_variant)
            ),
        }
        assert!(handle.shells().is_empty());

        assert!(rig.gateway().release(&stop));
        assert!(rig.gateway().until_held(&exec).await);
        assert!(
            !record.exists(),
            "the replacement recorded itself too early"
        );
        let reads = rig.gateway().calls(GatewayOp::ReadFiles);
        let waited = tokio::time::timeout(Duration::from_secs(10), async {
            while rig.gateway().calls(GatewayOp::ReadFiles) == reads {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        assert!(
            waited.is_ok(),
            "the attach returned without waiting for the replacement record"
        );
        assert!(
            !first.is_finished(),
            "the attach returned before the replacement recorded its identity"
        );
        assert!(rig.gateway().release(&exec));

        let attached = first.await??;
        assert_eq!(handle.shells().len(), 1);
        let replacement = std::fs::read_to_string(&record)?;
        assert_ne!(replacement, stopped);
        assert!(!replacement.trim().is_empty());

        let reattached = rig
            .world
            .session
            .attach(request, &CancellationToken::new())
            .await?;
        assert_eq!(handle.shells().len(), 2);
        drop(attached);
        drop(reattached);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancelled_secondary_attach_settles_the_replacement_before_it_releases_the_instance()
-> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(54)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        std::fs::write(&record, live.record().await?)?;
        script_secondary_stop(&rig);
        let exec = Trigger::Exec;
        rig.gateway().inject(Fault::HoldAt {
            trigger: exec.clone(),
        });
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let cancel = CancellationToken::new();
        let mut first = {
            let session = rig.world.session.clone();
            let request = request.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { session.attach(request, &cancel).await })
        };
        assert!(rig.gateway().until_held(&exec).await);
        cancel.cancel();
        let stalling = tokio::time::timeout(Duration::from_secs(1), &mut first).await;
        assert!(
            stalling.is_err(),
            "the cancelled attach released the instance before the replacement settled"
        );
        assert!(
            !record.exists(),
            "the replacement recorded itself too early"
        );
        assert!(rig.gateway().release(&exec));

        let result = first.await?;
        match &result {
            Err(AttachError::Secondary {
                sandbox,
                agent: Agent::Codex,
                failure: SecondaryAttachError::CancelledAfterStop,
                ..
            }) => assert_eq!(sandbox, &target.sandbox),
            other => panic!(
                "expected a cancelled secondary attach, saw {}",
                other.as_ref().err().map_or("Ok", attach_variant)
            ),
        }
        assert!(record.exists(), "the settled replacement left no record");

        rig.world
            .session
            .stop_instance(&target.sandbox, Agent::Codex, &CancellationToken::new())
            .await?;
        assert!(!record.exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_record_wait_settles_the_replacement_before_it_releases_the_instance() -> TestResult
{
    guard(async {
        let rig = configured().await?;
        let request = rig.request(55)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        std::fs::write(&record, live.record().await?)?;
        script_secondary_stop(&rig);
        let exec = Trigger::Exec;
        rig.gateway().inject(Fault::HoldAt {
            trigger: exec.clone(),
        });
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let first = {
            let session = rig.world.session.clone();
            let request = request.clone();
            tokio::spawn(async move { session.attach(request, &CancellationToken::new()).await })
        };
        assert!(rig.gateway().until_held(&exec).await);
        rig.gateway().inject(Fault::FailNext {
            op: GatewayOp::ReadFiles,
            error: GatewayError::Protocol {
                message: "injected record read".to_owned(),
            },
        });

        let result = first.await?;
        match &result {
            Err(AttachError::Secondary {
                sandbox,
                agent: Agent::Codex,
                failure: SecondaryAttachError::RecordMissing(_),
                ..
            }) => assert_eq!(sandbox, &target.sandbox),
            other => panic!(
                "expected a missing instance record, saw {}",
                other.as_ref().err().map_or("Ok", attach_variant)
            ),
        }

        let while_gated = rig
            .world
            .session
            .stop_instance(&target.sandbox, Agent::Codex, &CancellationToken::new())
            .await;
        match &while_gated {
            Err(IntegrateError::Busy { sandbox, agent }) => {
                assert_eq!(sandbox, &target.sandbox);
                assert_eq!(*agent, Agent::Codex);
            }
            other => panic!(
                "expected the settlement to hold the instance, saw {}",
                other.as_ref().err().map_or("Ok", integrate_variant)
            ),
        }

        assert!(rig.gateway().release(&exec));
        let settled = tokio::time::timeout(
            Duration::from_secs(10),
            stop_when_idle(&rig, &target.sandbox),
        )
        .await
        .expect("the replacement settlement did not finish");
        settled?;
        assert!(
            !record.exists(),
            "the settled replacement left its record after the stop"
        );
        let reattached = rig
            .world
            .session
            .attach(request, &CancellationToken::new())
            .await?;
        assert_eq!(handle.shells().len(), 2);
        drop(reattached);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn terminal_output_does_not_starve_secondary_attach_record_polling() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let launch = rig.request(56)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, launch).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        let original = LiveInstance::spawn()?;
        let replacement = LiveInstance::spawn()?;
        std::fs::write(&record, original.record().await?)?;
        let replacement_record = replacement.record().await?;
        script_secondary_stop(&rig);

        let tap = Tap::new(&rig);
        let (terminal, release_exec) = tap.gate_next_exec();
        let session = tap.session(&rig, default_limits());
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let open_work = rig.world.clock.working();
        let attach = {
            let session = session.clone();
            tokio::spawn(async move { session.attach(request, &CancellationToken::new()).await })
        };
        let driver = terminal.await?;
        rig.gateway().inject(Fault::FailNext {
            op: GatewayOp::ReadFiles,
            error: GatewayError::Protocol {
                message: "injected record read".to_owned(),
            },
        });
        release_exec.notify_one();
        let result = attach.await?;
        drop(open_work);
        assert!(matches!(
            result,
            Err(AttachError::Secondary {
                sandbox,
                agent: Agent::Codex,
                failure: SecondaryAttachError::RecordMissing(cause),
                ..
            }) if sandbox == target.sandbox && matches!(
                cause.as_ref(),
                GatewayError::Protocol { message } if message == "injected record read"
            )
        ));
        assert!(!record.exists());
        let cancel = CancellationToken::new();
        let stop = || session.stop_instance(&target.sandbox, Agent::Codex, &cancel);
        assert!(matches!(
            stop().await,
            Err(IntegrateError::Busy {
                sandbox,
                agent: Agent::Codex,
            }) if sandbox == target.sandbox
        ));

        let events = &driver.events;
        let pulse = || async {
            events.send(TerminalEvent::Output(vec![b'x'])).await?;
            drop(events.reserve().await?);
            Ok::<(), jackin_testkit::FixtureError>(())
        };
        tokio::time::pause();
        pulse().await?;
        let poll = Trigger::Op(GatewayOp::ReadFiles);
        rig.gateway().inject(Fault::HoldAt {
            trigger: poll.clone(),
        });
        std::fs::write(&record, replacement_record)?;
        let pulses = async {
            for _ in 0..20 {
                pulse().await?;
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            Ok::<(), jackin_testkit::FixtureError>(())
        };
        let poll_reached = tokio::select! {
            biased;
            reached = rig.gateway().until_held(&poll) => reached,
            sent = pulses => {
                sent?;
                false
            }
        };
        tokio::time::resume();
        assert!(rig.gateway().release(&poll));
        if poll_reached {
            tokio::time::timeout(Duration::from_secs(20), events.closed()).await?;
        }
        assert!(
            !record.exists(),
            "terminal output prevented record settlement"
        );
        assert!(events.is_closed());
        stop().await?;
        Ok(())
    })
    .await
}

async fn align_non_agents_gateway_labels(
    rig: &Rig,
    handle: &SandboxHandle,
    request: LaunchRequest,
) -> TestResult {
    let before = (
        handle.files(),
        handle.labels(),
        handle.supervisor(),
        rig.gateway().providers(),
        rig.gateway().sandboxes().len(),
        handle.main_input(),
        handle.shells(),
        handle.attachments(),
    );
    let probe = failure(run(rig, request).await?)?;
    assert_eq!(
        before,
        (
            handle.files(),
            handle.labels(),
            handle.supervisor(),
            rig.gateway().providers(),
            rig.gateway().sandboxes().len(),
            handle.main_input(),
            handle.shells(),
            handle.attachments(),
        )
    );
    let LaunchError::StaleSandbox { differences, .. } = *probe.error else {
        return Err("fixture probe did not return typed stale differences".into());
    };
    for difference in differences {
        if difference.key.to_string() != jackin_core::AGENTS_LABEL {
            handle.add_label(&difference.key.to_string(), &difference.wanted.to_string())?;
        }
    }
    Ok(())
}

fn agents_label_refusal(outcome: Outcome, found: &str, wanted: &str) -> TestResult {
    let failure = failure(outcome)?;
    let LaunchError::StaleSandbox { differences, .. } = *failure.error else {
        return Err("expected an agents-label stale refusal".into());
    };
    assert!(
        differences
            .iter()
            .all(|difference| difference.key.to_string() == jackin_core::AGENTS_LABEL),
        "{differences:?}"
    );
    assert!(
        differences.iter().any(|difference| {
            difference.key.to_string() == jackin_core::AGENTS_LABEL
                && difference.found.to_string() == found
                && difference.wanted.to_string() == wanted
                && found != wanted
        }),
        "expected the actual agents-label hash mismatch: {differences:?}"
    );
    Ok(())
}

#[tokio::test]
async fn retry_keeps_the_current_lead_but_refuses_a_lead_only_change_without_mutation() -> TestResult
{
    guard(async {
        let rig = configured().await?;
        let request = rig.request(32)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request.clone()).await?)?;
        let same = ready(run(&rig, request).await?)?;
        assert_eq!(same.sandbox, target.sandbox);
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let changed = rig.request(32)?.instances(members(Agent::Codex)?);
        align_non_agents_gateway_labels(&rig, &handle, changed.clone()).await?;
        let before = (
            handle.files(),
            handle.labels(),
            handle.supervisor(),
            rig.gateway().providers(),
            rig.gateway().sandboxes().len(),
            handle.main_input(),
            handle.shells(),
            handle.attachments(),
        );
        agents_label_refusal(
            run(&rig, changed).await?,
            &members(Agent::ClaudeCode)?.agents_label(),
            &members(Agent::Codex)?.agents_label(),
        )?;
        assert_eq!(
            before,
            (
                handle.files(),
                handle.labels(),
                handle.supervisor(),
                rig.gateway().providers(),
                rig.gateway().sandboxes().len(),
                handle.main_input(),
                handle.shells(),
                handle.attachments(),
            )
        );
        Ok(())
    })
    .await
}

async fn legacy(rig: &Rig, id: u8) -> Result<SandboxHandle, Box<dyn std::error::Error>> {
    let target = ready(run(rig, rig.request(id)?.instances(members(Agent::ClaudeCode)?)).await?)?;
    let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
    let mut old = members(Agent::ClaudeCode)?.as_slice().to_vec();
    old.sort_by_key(AgentInstance::item);
    let hash = Sha256::of(
        old.iter()
            .map(AgentInstance::item)
            .collect::<Vec<_>>()
            .join(",")
            .as_bytes(),
    );
    handle.add_label(jackin_core::AGENTS_LABEL, &hash.as_str()[..32])?;
    std::fs::write(
        handle.root().join(".jackin/agents.json"),
        serde_json::to_vec(&old)?,
    )?;
    Ok(handle)
}

#[tokio::test]
async fn old_sorted_identity_that_matches_new_lead_order_is_refused_on_retry() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let handle = legacy(&rig, 33).await?;
        assert_eq!(
            handle.file(&SandboxPath::from_static("/sandbox/.jackin/agents.json")),
            Some(serde_json::to_vec(members(Agent::ClaudeCode)?.as_slice())?)
        );
        let changed = rig.request(33)?.instances(members(Agent::Codex)?);
        align_non_agents_gateway_labels(&rig, &handle, changed.clone()).await?;
        let old_hash = handle
            .labels()
            .iter()
            .find(|(key, _)| key.to_string() == jackin_core::AGENTS_LABEL)
            .map(|(_, value)| value.to_string())
            .ok_or("agents label")?;
        let before = (
            handle.files(),
            handle.labels(),
            handle.supervisor(),
            rig.gateway().providers(),
            rig.gateway().sandboxes().len(),
            handle.main_input(),
            handle.shells(),
            handle.attachments(),
        );
        agents_label_refusal(
            run(&rig, changed).await?,
            &old_hash,
            &members(Agent::Codex)?.agents_label(),
        )?;
        assert_eq!(
            before,
            (
                handle.files(),
                handle.labels(),
                handle.supervisor(),
                rig.gateway().providers(),
                rig.gateway().sandboxes().len(),
                handle.main_input(),
                handle.shells(),
                handle.attachments(),
            )
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn implicit_attach_refuses_ambiguous_old_identity_before_opening_a_terminal() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let handle = legacy(&rig, 34).await?;
        let before = (
            handle.files(),
            handle.labels(),
            handle.supervisor(),
            rig.gateway().providers(),
        );
        let request = AttachRequest::viewer(handle.name(), size()?);
        assert!(matches!(
            rig.world
                .session
                .attach(request, &CancellationToken::new())
                .await,
            Err(AttachError::Gateway(GatewayError::Protocol { .. }))
        ));
        assert_eq!(
            before,
            (
                handle.files(),
                handle.labels(),
                handle.supervisor(),
                rig.gateway().providers()
            )
        );
        assert_eq!(handle.attachments(), 0);
        assert!(handle.shells().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn explicit_attach_refuses_ambiguous_old_identity_before_opening_a_terminal() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let handle = legacy(&rig, 35).await?;
        let before = (
            handle.files(),
            handle.labels(),
            handle.supervisor(),
            rig.gateway().providers(),
        );
        for agent in [Agent::Codex, Agent::ClaudeCode] {
            let mut request = AttachRequest::viewer(handle.name(), size()?);
            request.agent = Some(agent);
            assert!(matches!(
                rig.world
                    .session
                    .attach(request, &CancellationToken::new())
                    .await,
                Err(AttachError::Gateway(GatewayError::Protocol { .. }))
            ));
        }
        assert_eq!(
            before,
            (
                handle.files(),
                handle.labels(),
                handle.supervisor(),
                rig.gateway().providers()
            )
        );
        assert_eq!(handle.attachments(), 0);
        assert!(handle.shells().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn integrate_refuses_ambiguous_old_identity_without_merging_a_branch() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let handle = legacy(&rig, 36).await?;
        let head = handle.git(&["rev-parse", "HEAD"]).await?;
        let before = (
            handle.files(),
            handle.labels(),
            handle.supervisor(),
            rig.gateway().providers(),
        );
        assert!(matches!(
            rig.world
                .session
                .integrate(&handle.name(), &CancellationToken::new())
                .await,
            Err(IntegrateError::Gateway(GatewayError::Protocol { .. }))
        ));
        assert_eq!(head, handle.git(&["rev-parse", "HEAD"]).await?);
        assert_eq!(
            before,
            (
                handle.files(),
                handle.labels(),
                handle.supervisor(),
                rig.gateway().providers()
            )
        );
        assert_eq!(handle.attachments(), 0);
        assert!(handle.shells().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn direct_instance_operations_refuse_missing_malformed_empty_and_duplicate_manifests()
-> TestResult {
    guard(async {
        let rig = configured().await?;
        let target = ready(
            run(
                &rig,
                rig.request(37)?.instances(members(Agent::ClaudeCode)?),
            )
            .await?,
        )?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let manifest = handle.root().join(".jackin/agents.json");
        let item = members(Agent::ClaudeCode)?.as_slice()[0].clone();
        let duplicate = serde_json::to_vec(&vec![item.clone(), item])?;
        for bytes in [
            None,
            Some(b"not json".to_vec()),
            Some(b"[]".to_vec()),
            Some(duplicate),
        ] {
            match bytes {
                Some(bytes) => std::fs::write(&manifest, bytes)?,
                None => std::fs::remove_file(&manifest)?,
            }
            let before = (
                handle.files(),
                handle.labels(),
                handle.supervisor(),
                rig.gateway().providers(),
            );
            assert!(matches!(
                rig.world
                    .session
                    .attach(
                        AttachRequest::viewer(handle.name(), size()?),
                        &CancellationToken::new()
                    )
                    .await,
                Err(AttachError::Gateway(GatewayError::Protocol { .. }))
            ));
            assert!(matches!(
                rig.world
                    .session
                    .integrate(&handle.name(), &CancellationToken::new())
                    .await,
                Err(IntegrateError::Gateway(GatewayError::Protocol { .. }))
            ));
            assert_eq!(
                before,
                (
                    handle.files(),
                    handle.labels(),
                    handle.supervisor(),
                    rig.gateway().providers()
                )
            );
            assert_eq!(handle.attachments(), 0);
            assert!(handle.shells().is_empty());
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn integrate_merges_the_secondary_branch_into_the_persisted_nonlexical_lead() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let target = ready(
            run(
                &rig,
                rig.request(38)?.instances(members(Agent::ClaudeCode)?),
            )
            .await?,
        )?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        handle.git(&["config", "user.name", "jackin-test"]).await?;
        handle
            .git(&["config", "user.email", "test@example.invalid"])
            .await?;
        let secondary = handle.root().join("work/codex/project");
        std::fs::write(
            secondary.join("secondary-result.txt"),
            b"secondary result\n",
        )?;
        handle
            .git(&["-C", "../work/codex/project", "add", "secondary-result.txt"])
            .await?;
        handle
            .git(&[
                "-C",
                "../work/codex/project",
                "commit",
                "-q",
                "-m",
                "test: add secondary result",
            ])
            .await?;
        let secondary_head = handle
            .git(&["-C", "../work/codex/project", "rev-parse", "HEAD"])
            .await?;
        let merged = rig
            .world
            .session
            .integrate(&target.sandbox, &CancellationToken::new())
            .await?;
        assert_eq!(merged, ["agent/codex"]);
        assert_eq!(handle.git(&["rev-parse", "HEAD"]).await?, secondary_head);
        assert_eq!(
            std::fs::read(handle.root().join("project/secondary-result.txt"))?,
            b"secondary result\n"
        );
        assert!(
            handle
                .git(&["branch", "--list", "agent/claude"])
                .await?
                .trim()
                .is_empty()
        );
        std::fs::write(secondary.join(" "), b"secondary conflict\n")?;
        handle
            .git(&["-C", "../work/codex/project", "add", "--", " "])
            .await?;
        handle
            .git(&[
                "-C",
                "../work/codex/project",
                "commit",
                "-qam",
                "test: secondary conflict",
            ])
            .await?;
        handle
            .commit_in_project(" ", b"lead conflict\n", "test: lead conflict")
            .await?;
        let lead_head = handle.git(&["rev-parse", "HEAD"]).await?;
        let result = rig
            .world
            .session
            .integrate(&target.sandbox, &CancellationToken::new())
            .await;
        assert!(
            matches!(&result, Err(IntegrateError::Conflict { branch }) if branch == "agent/codex"),
            "{result:?}"
        );
        assert_eq!(handle.git(&["rev-parse", "HEAD"]).await?, lead_head);
        assert!(
            !handle
                .git(&["diff", "--name-only", "-z", "--diff-filter=U"])
                .await?
                .is_empty()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn integrate_reports_a_missing_secondary_branch_as_a_git_failure() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let target = ready(
            run(
                &rig,
                rig.request(41)?.instances(members(Agent::ClaudeCode)?),
            )
            .await?,
        )?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        handle
            .git(&["update-ref", "-d", "refs/heads/agent/codex"])
            .await?;
        let head = handle.git(&["rev-parse", "HEAD"]).await?;
        let error = rig
            .world
            .session
            .integrate(&target.sandbox, &CancellationToken::new())
            .await
            .expect_err("a missing secondary branch must fail");
        assert!(
            matches!(
                &error,
                IntegrateError::Gateway(GatewayError::Protocol { message })
                    if message.starts_with("git merge agent/codex exited ")
                        && message
                            .rsplit_once(": ")
                            .is_some_and(|(_, output)| !output.trim().is_empty())
            ),
            "{error:?}"
        );
        assert_eq!(handle.git(&["rev-parse", "HEAD"]).await?, head);
        assert!(
            handle
                .git(&["diff", "--name-only", "--diff-filter=U"])
                .await?
                .trim()
                .is_empty()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn direct_instance_operations_refuse_delimiter_and_control_models_even_with_matching_hash()
-> TestResult {
    guard(async {
        let rig = configured().await?;
        let target = ready(
            run(
                &rig,
                rig.request(39)?.instances(members(Agent::ClaudeCode)?),
            )
            .await?,
        )?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        for model in ["gpt,codex:codex:work:bogus", "gpt\ncontrol"] {
            let mut items = members(Agent::ClaudeCode)?.as_slice().to_vec();
            items[1].model = model.to_owned();
            let invalid = AgentInstances::new(items)?;
            handle.add_label(jackin_core::AGENTS_LABEL, &invalid.agents_label())?;
            std::fs::write(
                handle.root().join(".jackin/agents.json"),
                serde_json::to_vec(invalid.as_slice())?,
            )?;
            let before = (
                handle.files(),
                handle.labels(),
                handle.supervisor(),
                rig.gateway().providers(),
            );
            assert!(matches!(
                rig.world
                    .session
                    .attach(
                        AttachRequest::viewer(handle.name(), size()?),
                        &CancellationToken::new()
                    )
                    .await,
                Err(AttachError::Gateway(GatewayError::Protocol { .. }))
            ));
            assert!(matches!(
                rig.world
                    .session
                    .integrate(&handle.name(), &CancellationToken::new())
                    .await,
                Err(IntegrateError::Gateway(GatewayError::Protocol { .. }))
            ));
            assert_eq!(
                before,
                (
                    handle.files(),
                    handle.labels(),
                    handle.supervisor(),
                    rig.gateway().providers()
                )
            );
            assert_eq!(handle.attachments(), 0);
            assert!(handle.shells().is_empty());
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn public_instance_reader_canonicalizes_secondaries_but_preserves_the_lead_identity()
-> TestResult {
    guard(async {
        let rig = launch_rig().await?;
        let target = ready(rig.launch_observed(40).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let mut items = members(Agent::ClaudeCode)?.as_slice().to_vec();
        let grok = jackin_core::lookup_tuple(Agent::GrokBuild, Provider::Grok)?;
        items.push(AgentInstance::new(
            grok.agent,
            grok.provider,
            AccountName::parse("work")?,
            grok.default_model.to_owned(),
        ));
        let identity = AgentInstances::new(items.clone())?;
        handle.add_label(jackin_core::AGENTS_LABEL, &identity.agents_label())?;
        let expected = vec![
            Agent::ClaudeCode.as_str().to_owned(),
            Agent::Codex.as_str().to_owned(),
            Agent::GrokBuild.as_str().to_owned(),
        ];
        let mut permuted = items.clone();
        permuted.swap(1, 2);
        let mut changed_lead = items;
        changed_lead.swap(0, 1);
        for (bytes, expected) in [
            (identity.agents_json().into_bytes(), Some(expected.clone())),
            (serde_json::to_vec(&permuted)?, Some(expected)),
            (serde_json::to_vec(&changed_lead)?, None),
        ] {
            std::fs::write(handle.root().join(".jackin/agents.json"), bytes)?;
            let before = (
                handle.files(),
                handle.labels(),
                rig.gateway().providers(),
                handle.supervisor(),
                handle.main_input(),
                handle.shells(),
                handle.attachments(),
            );
            let names = rig
                .world
                .session
                .sandbox_agent_names(&target.sandbox, &CancellationToken::new())
                .await;
            match expected {
                Some(expected) => assert_eq!(names?, expected),
                None => assert!(matches!(
                    names,
                    Err(AgentNamesError::Gateway(GatewayError::Protocol { .. }))
                )),
            }
            assert_eq!(
                before,
                (
                    handle.files(),
                    handle.labels(),
                    rig.gateway().providers(),
                    handle.supervisor(),
                    handle.main_input(),
                    handle.shells(),
                    handle.attachments(),
                )
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancelled_attach_stops_the_pre_attach_kill_at_once() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(42)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        std::fs::write(
            handle.root().join(".jackin/run/codex/instance.pid"),
            live.record().await?,
        )?;
        rig.gateway().script_program(
            &SandboxPath::from_static("/usr/bin/kill"),
            ProgramScript {
                exit_code: 0,
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        rig.gateway().script_program(
            &SandboxPath::from_static("/usr/bin/ps"),
            ProgramScript {
                exit_code: 1,
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let refused = rig.world.session.attach(request, &cancel).await;
        assert!(
            matches!(
                &refused,
                Err(AttachError::Gateway(GatewayError::Cancelled { .. }))
            ),
            "{}",
            refused.as_ref().err().map_or("Ok", attach_variant)
        );
        assert!(handle.shells().is_empty());
        assert!(
            handle
                .runs(&SandboxPath::from_static("/usr/bin/kill"))
                .is_empty()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secondary_attach_stops_the_detached_instance_and_carries_the_launch_env() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(36)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        let stopped = live.record().await?;
        std::fs::write(&record, &stopped)?;
        rig.gateway().script_program(
            &SandboxPath::from_static("/usr/bin/kill"),
            ProgramScript {
                exit_code: 0,
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        rig.gateway().script_program(
            &SandboxPath::from_static("/usr/bin/ps"),
            ProgramScript {
                exit_code: 1,
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        rig.world
            .session
            .attach(request, &CancellationToken::new())
            .await?;
        let pid = live.pid().to_string();
        let signalled = handle.runs(&SandboxPath::from_static("/usr/bin/kill"));
        assert_eq!(signalled.len(), 1, "{signalled:?}");
        assert_eq!(signalled[0].args, vec!["-TERM", &pid]);
        let probed = handle.runs(&SandboxPath::from_static("/usr/bin/ps"));
        assert_eq!(probed.len(), 1, "{probed:?}");
        assert_eq!(probed[0].args, vec!["-p", &pid]);
        assert_eq!(probed[0].exit_code, 1);
        let queries = identity_queries(&handle);
        assert_eq!(queries.len(), 1, "{queries:?}");
        assert!(queries[0].iter().any(|arg| arg == &pid), "{queries:?}");
        let replacement = std::fs::read_to_string(&record)?;
        assert_ne!(replacement, stopped);
        assert!(!replacement.trim().is_empty());
        let shells = handle.shells();
        assert_eq!(shells.len(), 1);
        assert_eq!(
            shells[0]
                .env
                .get(&EnvName::parse("GREETING")?)
                .map(String::as_str),
            Some("hello")
        );
        assert_eq!(
            shells[0]
                .env
                .get(&EnvName::parse("HOME")?)
                .map(String::as_str),
            Some("/sandbox/.jackin/homes/codex")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secondary_attach_refuses_when_the_detached_instance_cannot_be_stopped() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(37)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        std::fs::write(
            handle.root().join(".jackin/run/codex/instance.pid"),
            live.record().await?,
        )?;
        rig.gateway().script_program(
            &SandboxPath::from_static("/usr/bin/kill"),
            ProgramScript {
                exit_code: 2,
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let refused = rig
            .world
            .session
            .attach(request, &CancellationToken::new())
            .await;
        assert!(
            refused.is_err(),
            "{}",
            refused.as_ref().err().map_or("Ok", attach_variant)
        );
        assert!(handle.shells().is_empty());
        assert!(
            handle
                .root()
                .join(".jackin/run/codex/instance.pid")
                .exists()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secondary_attach_waits_for_the_detached_instance_to_exit_before_the_replacement()
-> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(38)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        std::fs::write(
            handle.root().join(".jackin/run/codex/instance.pid"),
            live.record().await?,
        )?;
        for (program, code) in [("/usr/bin/kill", 0), ("/usr/bin/ps", 0)] {
            rig.gateway().script_program(
                &SandboxPath::from_static(program),
                ProgramScript {
                    exit_code: code,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                },
            );
        }
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let refused = rig
            .world
            .session
            .attach(request, &CancellationToken::new())
            .await;
        assert!(
            refused.is_err(),
            "{}",
            refused.as_ref().err().map_or("Ok", attach_variant)
        );
        assert!(handle.shells().is_empty());
        let probed = handle.runs(&SandboxPath::from_static("/usr/bin/ps"));
        assert!(probed.len() > 1, "{probed:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secondary_attach_refuses_to_signal_a_stale_instance_identity() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(39)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let pid = stale_pid()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        let stale = format!("{pid} retired");
        std::fs::write(&record, &stale)?;
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        rig.world
            .session
            .attach(request, &CancellationToken::new())
            .await?;
        let signalled = handle.runs(&SandboxPath::from_static("/usr/bin/kill"));
        assert!(signalled.is_empty(), "{signalled:?}");
        let queries = identity_queries(&handle);
        assert_eq!(queries.len(), 1, "{queries:?}");
        assert!(
            queries[0].iter().any(|arg| arg == &pid.to_string()),
            "{queries:?}"
        );
        let replacement = std::fs::read_to_string(&record)?;
        assert_ne!(replacement, stale);
        assert!(!replacement.trim().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secondary_attach_refuses_to_signal_a_reused_instance_identity() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(40)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let mut taken = LiveInstance::spawn()?;
        let mut sibling = LiveInstance::spawn()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        let reused = format!("{} retired", taken.pid());
        std::fs::write(&record, &reused)?;
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        rig.world
            .session
            .attach(request, &CancellationToken::new())
            .await?;
        let signalled = handle.runs(&SandboxPath::from_static("/usr/bin/kill"));
        assert!(signalled.is_empty(), "{signalled:?}");
        assert!(
            taken.running(),
            "the process that took the pid was signalled"
        );
        assert!(sibling.running(), "a sibling process was signalled");
        let replacement = std::fs::read_to_string(&record)?;
        assert_ne!(replacement, reused);
        assert!(!replacement.trim().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secondary_attach_refuses_a_record_that_names_no_process() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let request = rig.request(41)?.instances(members(Agent::ClaudeCode)?);
        let target = ready(run(&rig, request).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        std::fs::write(handle.root().join(".jackin/run/codex/instance.pid"), b"0")?;
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let refused = rig
            .world
            .session
            .attach(request, &CancellationToken::new())
            .await;
        assert!(
            matches!(
                &refused,
                Err(AttachError::Gateway(GatewayError::Protocol { message }))
                    if message.contains("not a process")
            ),
            "{}",
            refused.as_ref().err().map_or("Ok", attach_variant)
        );
        let signalled = handle.runs(&SandboxPath::from_static("/usr/bin/kill"));
        assert!(signalled.is_empty(), "{signalled:?}");
        assert!(identity_queries(&handle).is_empty());
        assert!(
            handle
                .root()
                .join(".jackin/run/codex/instance.pid")
                .exists()
        );
        assert!(handle.shells().is_empty());
        Ok(())
    })
    .await
}

fn script_secondary_stop(rig: &Rig) {
    for (program, exit_code) in [("/usr/bin/kill", 0), ("/usr/bin/ps", 1)] {
        rig.gateway().script_program(
            &SandboxPath::from_static(program),
            ProgramScript {
                exit_code,
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
    }
}

#[tokio::test]
async fn secondary_attach_settles_a_sent_stop_when_cancelled_before_opening() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let target = ready(
            run(
                &rig,
                rig.request(51)?.instances(members(Agent::ClaudeCode)?),
            )
            .await?,
        )?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        std::fs::write(&record, live.record().await?)?;
        script_secondary_stop(&rig);
        let hold = Trigger::Program(SandboxPath::from_static("/usr/bin/ps"));
        rig.gateway().inject(Fault::HoldAt {
            trigger: hold.clone(),
        });
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);
        let cancel = CancellationToken::new();
        let driver = async {
            let reached =
                tokio::time::timeout(Duration::from_secs(10), rig.gateway().until_held(&hold))
                    .await;
            cancel.cancel();
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            rig.gateway().release(&hold);
            reached
        };
        let (result, reached) =
            tokio::join!(rig.world.session.attach(request.clone(), &cancel), driver);
        assert_eq!(reached, Ok(true));
        assert!(
            matches!(&result, Err(AttachError::Secondary {
                sandbox,
                agent: Agent::Codex,
                failure: SecondaryAttachError::CancelledAfterStop,
                ..
            }) if *sandbox == target.sandbox),
            "{}",
            result.as_ref().err().map_or("Ok", attach_variant)
        );
        assert!(!record.exists());
        assert!(handle.shells().is_empty());
        let attached = rig
            .world
            .session
            .attach(request, &CancellationToken::new())
            .await?;
        drop(attached);
        assert_eq!(handle.shells().len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn secondary_attach_checks_the_launch_environment_before_stopping() -> TestResult {
    guard(async {
        let rig = configured().await?;
        let target = ready(run(&rig, rig.request(52)?.instances(members(Agent::ClaudeCode)?)).await?)?;
        let handle = rig.gateway().sandbox(&target.sandbox).ok_or("sandbox")?;
        let live = LiveInstance::spawn()?;
        let record = handle.root().join(".jackin/run/codex/instance.pid");
        let identity = live.record().await?;
        std::fs::write(&record, &identity)?;
        script_secondary_stop(&rig);
        let path = sandbox_layout::env_file(&launch_id(52));
        let env = path.as_str().strip_prefix("/sandbox/").ok_or("env path")?;
        std::fs::remove_file(handle.root().join(env))?;
        let mut request = AttachRequest::owner(target.clone(), size()?);
        request.agent = Some(Agent::Codex);

        let result = rig.world.session.attach(request, &CancellationToken::new()).await;

        assert!(
            matches!(&result, Err(AttachError::EnvFile { sandbox, .. }) if *sandbox == target.sandbox),
            "{}",
            result.as_ref().err().map_or("Ok", attach_variant)
        );
        assert_eq!(std::fs::read_to_string(&record)?, identity);
        assert!(handle.shells().is_empty());
        Ok(())
    })
    .await
}
