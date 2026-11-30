// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{
    Account, AccountName, Agent, AgentInstance, AgentInstances, ChatgptAccountId, ConfigEdit,
    CredentialSource, HostPath, Provider, ProviderName, lookup_tuple, tuple_profile_asset,
};
use jackin_openshell::{Gateway, GatewayError, ProviderProfile};
use jackin_session::{
    AccountError, LaunchError, LaunchEvent, LaunchOutcome, LaunchStep, StepResult,
};
use jackin_testkit::{ACCOUNT_ID, Fault, FixtureError, Rig, RoleFixture, Trigger};
use tokio_util::sync::CancellationToken;

use super::support::{TestResult, builder, failure, guard, launch_rig, ready};

#[tokio::test]
async fn the_provider_is_synced_once_and_a_missing_key_stops_before_the_sandbox() -> TestResult {
    guard(async {
        let rig = launch_rig().await?;
        ready(rig.launch_observed(1).await?)?;

        let tuple = lookup_tuple(Agent::Codex, Provider::Zai)?;
        let canonical = ProviderProfile::parse(tuple_profile_asset(tuple))?;
        let drifted = ProviderProfile {
            yaml: T18_DRIFTED_PROFILE,
            ..canonical.clone()
        };
        assert_eq!(
            rig.gateway().ensure_profile(&drifted).await?,
            jackin_openshell::ProfileSync::Updated
        );
        let provider = ProviderName::parse("jackin-work-codex")?;
        let provider_record = rig
            .gateway()
            .provider(&provider)
            .ok_or("no provider record")?;
        let first = rig
            .gateway()
            .sandboxes()
            .into_iter()
            .next()
            .ok_or("no first sandbox")?;
        assert!(first.providers().contains(&provider));

        tokio::fs::remove_file(rig.home.as_path().join("zai.txt")).await?;

        rig.gateway().inject(Fault::FailAt {
            trigger: Trigger::Op(jackin_openshell::GatewayOp::Profile),
            error: GatewayError::FailedPrecondition {
                message: "profile is attached".to_owned(),
            },
        });
        let failed = failure(rig.launch_observed(2).await?)?;
        assert_eq!(failed.step, LaunchStep::Provider);
        assert!(matches!(
            &*failed.error,
            LaunchError::ProviderUnavailable {
                source,
                ..
            } if matches!(**source, AccountError::Gateway(GatewayError::FailedPrecondition { .. }))
        ));
        assert_eq!(rig.gateway().profile(&canonical.id), Some(drifted.clone()));
        assert_eq!(
            rig.gateway().provider(&provider),
            Some(provider_record.clone())
        );
        assert_eq!(rig.gateway().sandboxes().len(), 1);
        assert!(first.providers().contains(&provider));

        ready(rig.launch_observed(2).await?)?;
        assert_eq!(rig.gateway().providers(), std::slice::from_ref(&provider));
        assert_eq!(rig.gateway().profile(&canonical.id), Some(canonical));
        assert_eq!(rig.gateway().provider(&provider), Some(provider_record));
        assert_eq!(rig.gateway().sandboxes().len(), 2);
        let second = rig
            .gateway()
            .sandboxes()
            .into_iter()
            .find(|sandbox| sandbox.name() != first.name())
            .ok_or("no retried sandbox")?;
        assert!(second.providers().contains(&provider));

        let rig = builder().await?.login(false).build().await?;
        let failed = failure(rig.launch_observed(1).await?)?;
        assert_eq!(failed.step, LaunchStep::Provider);
        assert_eq!(failed.sandbox, None);
        assert!(
            matches!(
                &*failed.error,
                LaunchError::ProviderUnavailable { account, source }
                    if account.as_str() == "work"
                        && matches!(**source, AccountError::MissingCredential { .. })
            ),
            "{:?}",
            failed.error
        );
        assert!(rig.gateway().sandboxes().is_empty());
        assert!(rig.gateway().providers().is_empty());
        assert_eq!(rig.stages().len(), 3);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cancellation_during_provider_state_read_leaves_no_new_sandbox() -> TestResult {
    guard(async {
        let rig = launch_rig().await?;
        ready(rig.launch_observed(1).await?)?;
        let provider = ProviderName::parse("jackin-work-codex")?;
        let record = rig.gateway().provider(&provider).ok_or("no provider record")?;
        let tap = super::tap::Tap::new(&rig);
        let session = tap.session(&rig, super::support::limits(30, 20));
        let gate = tap.gate_provider_state();
        let cancel = CancellationToken::new();
        let launch = rig.run_on(&session, rig.request(2)?, cancel.clone());
        tokio::pin!(launch);
        tokio::select! {
            () = gate.entered.notified() => cancel.cancel(),
            result = &mut launch => return Err(format!("launch completed before provider-state gate: {result:?}").into()),
        }
        let outcome = launch.await?;
        assert!(matches!(outcome.result, Ok(LaunchOutcome::Cancelled(_))));
        assert_eq!(rig.gateway().sandboxes().len(), 1);
        assert_eq!(rig.gateway().provider(&provider), Some(record));
        Ok(())
    })
    .await
}

const T18_DRIFTED_PROFILE: &str = concat!(
    include_str!("../../../jackin-core/src/assets/t18-codex-zai.yaml"),
    "\nsynthetic_test_key: true\n"
);

const T01_DRIFTED_PROFILE: &str = concat!(
    include_str!("../../../jackin-core/src/assets/codex-provider.yaml"),
    "\nsynthetic_test_key: true\n"
);

#[tokio::test]
async fn oauth_profiles_converge_without_republishing_present_providers() -> TestResult {
    guard(async {
        let (rig, grok_path) = oauth_launch_rig().await?;
        let instances = AgentInstances::new(vec![
            AgentInstance::new(
                Agent::Codex,
                Provider::Codex,
                AccountName::parse("chatgpt")?,
                "gpt-6.1-sol".to_owned(),
            ),
            AgentInstance::new(
                Agent::GrokBuild,
                Provider::Grok,
                AccountName::parse("grok")?,
                "grok-4.7".to_owned(),
            ),
        ])?;
        let request = rig
            .request(1)?
            .model(Some("gpt-6.1-sol".to_owned()))
            .instances(instances.clone());
        ready(rig.run(request, CancellationToken::new()).await?)?;

        let (codex_profile, grok_profile) = drift_chatgpt_profile(&rig).await?;

        let codex_provider =
            ProviderName::for_account(&AccountName::parse("chatgpt")?, Agent::Codex);
        let grok_provider =
            ProviderName::for_account(&AccountName::parse("grok")?, Agent::GrokBuild);
        let codex_record = rig
            .gateway()
            .provider(&codex_provider)
            .ok_or("no Codex provider")?;
        let grok_record = rig
            .gateway()
            .provider(&grok_provider)
            .ok_or("no Grok provider")?;
        let first = rig
            .gateway()
            .sandboxes()
            .into_iter()
            .next()
            .ok_or("no first sandbox")?;
        let bindings = first.providers();
        assert!(bindings.contains(&codex_provider));
        assert!(bindings.contains(&grok_provider));
        let codex_auth_path = rig.home.as_path().join("auth.json");
        tokio::fs::remove_file(grok_path.as_path()).await?;
        tokio::fs::remove_file(&codex_auth_path).await?;
        assert!(!tokio::fs::try_exists(grok_path.as_path()).await?);
        assert!(!tokio::fs::try_exists(&codex_auth_path).await?);

        let outcome = rig
            .run(
                rig.request(2)?
                    .model(Some("gpt-6.1-sol".to_owned()))
                    .instances(instances.clone()),
                CancellationToken::new(),
            )
            .await?;
        assert!(outcome.events.contains(&LaunchEvent::StepFinished {
            step: LaunchStep::Provider,
            result: StepResult::Done,
        }));
        ready(outcome)?;

        assert_eq!(
            rig.gateway().profile(&codex_profile.id),
            Some(codex_profile.clone())
        );
        assert_eq!(
            rig.gateway().profile(&grok_profile.id),
            Some(grok_profile.clone())
        );
        assert_eq!(
            rig.gateway().provider(&codex_provider),
            Some(codex_record.clone())
        );
        assert_eq!(
            rig.gateway().provider(&grok_provider),
            Some(grok_record.clone())
        );
        assert_eq!(first.providers(), bindings);
        let second = rig
            .gateway()
            .sandboxes()
            .into_iter()
            .find(|sandbox| sandbox.name() != first.name())
            .ok_or("no reused-provider sandbox")?;
        assert_eq!(second.providers(), bindings);
        assert!(!tokio::fs::try_exists(grok_path.as_path()).await?);
        for handle in rig.gateway().sandboxes() {
            let files = handle.files();
            for secret in ["FAKE-GROK-OAUTH-ACCESS", "FAKE-GROK-OAUTH-REFRESH"] {
                assert!(
                    files
                        .values()
                        .all(|bytes| !String::from_utf8_lossy(bytes).contains(secret))
                );
                assert!(
                    handle
                        .environment()
                        .values()
                        .all(|value| !value.contains(secret))
                );
            }
        }

        let retry = rig
            .run(
                rig.request(2)?
                    .model(Some("gpt-6.1-sol".to_owned()))
                    .instances(instances),
                CancellationToken::new(),
            )
            .await?;
        assert!(retry.events.contains(&LaunchEvent::StepFinished {
            step: LaunchStep::Provider,
            result: StepResult::Skipped(jackin_session::SkipReason::ProviderPresent),
        }));
        ready(retry)?;
        assert_eq!(
            rig.gateway().providers(),
            [codex_provider.clone(), grok_provider.clone()]
        );
        assert_eq!(
            rig.gateway().profiles(),
            [codex_profile.id.clone(), grok_profile.id.clone()]
        );
        assert_eq!(
            rig.gateway().profile(&codex_profile.id),
            Some(codex_profile)
        );
        assert_eq!(rig.gateway().profile(&grok_profile.id), Some(grok_profile));
        assert_eq!(rig.gateway().provider(&codex_provider), Some(codex_record));
        assert_eq!(rig.gateway().provider(&grok_provider), Some(grok_record));
        assert_eq!(rig.gateway().sandboxes().len(), 2);
        for handle in rig.gateway().sandboxes() {
            assert_eq!(handle.providers(), bindings);
        }
        assert!(!tokio::fs::try_exists(grok_path.as_path()).await?);
        assert!(!tokio::fs::try_exists(&codex_auth_path).await?);
        Ok(())
    })
    .await
}

async fn oauth_launch_rig() -> Result<(Rig, HostPath), FixtureError> {
    let role = RoleFixture::new("sentinel")?.manifest_text(
            "schema = 1\n\n[role]\nname = \"sentinel\"\ndockerfile = \"Dockerfile\"\npolicy = \"policy.yaml\"\n\n[agents.codex]\ninstructions = \"instructions/codex.md\"\n\n[agents.grok]\ninstructions = \"instructions/grok.md\"\n\n[docker]\nenabled = false\n".to_owned(),
        );
    let mut rig = builder().await?.role(role).build().await?;
    let chatgpt = Account::new(
        AccountName::parse("chatgpt")?,
        Provider::Codex,
        CredentialSource::CodexLogin {
            home: rig.home.clone(),
            chatgpt_account_id: ChatgptAccountId::parse(ACCOUNT_ID)?,
        },
    )?;
    let grok_path = HostPath::parse(&rig.home.as_path().join("grok/auth.json"))?;
    tokio::fs::create_dir_all(grok_path.as_path().parent().ok_or("no Grok auth parent")?).await?;
    tokio::fs::write(
            grok_path.as_path(),
            r#"{"https://auth.x.ai::issuer":{"key":"FAKE-GROK-OAUTH-ACCESS","refresh_token":"FAKE-GROK-OAUTH-REFRESH","oidc_client_id":"grok-client","oidc_issuer":"https://auth.x.ai","auth_mode":"oidc"}}"#,
        )
        .await?;
    let grok = Account::new(
        AccountName::parse("grok")?,
        Provider::Grok,
        CredentialSource::HostLogin {
            path: grok_path.clone(),
        },
    )?;
    rig.world
        .config
        .edit(
            vec![
                ConfigEdit::AddAccount(chatgpt),
                ConfigEdit::AddAccount(grok),
            ],
            &CancellationToken::new(),
        )
        .await?;
    rig.config = rig.world.config.load().await?;
    Ok((rig, grok_path))
}

async fn drift_chatgpt_profile(
    rig: &Rig,
) -> Result<(ProviderProfile, ProviderProfile), FixtureError> {
    let codex_profile =
        ProviderProfile::parse(&Agent::Codex.spec().codex.openshell.chatgpt_profile)?;
    for field in ["client_id", "refresh_token", "account_id", "id_token"] {
        assert!(codex_profile.yaml.contains(&format!("name: {field}")));
    }
    let grok_tuple = lookup_tuple(Agent::GrokBuild, Provider::Grok)?;
    let grok_profile = ProviderProfile::parse(tuple_profile_asset(grok_tuple))?;
    assert_eq!(
        rig.gateway().profile(&codex_profile.id),
        Some(codex_profile.clone())
    );
    assert_eq!(
        rig.gateway().profile(&grok_profile.id),
        Some(grok_profile.clone())
    );
    let drifted_codex_profile = ProviderProfile {
        yaml: T01_DRIFTED_PROFILE,
        ..codex_profile.clone()
    };
    assert_eq!(
        rig.gateway().ensure_profile(&drifted_codex_profile).await?,
        jackin_openshell::ProfileSync::Updated
    );
    Ok((codex_profile, grok_profile))
}

#[tokio::test]
async fn a_wrong_provider_secondary_refuses_the_public_launch_path_without_effects() -> TestResult {
    guard(async {
        let role = RoleFixture::new("sentinel")?.manifest_text(
            "schema = 1\n\n[role]\nname = \"sentinel\"\ndockerfile = \"Dockerfile\"\npolicy = \"policy.yaml\"\n\n[agents.codex]\ninstructions = \"instructions/codex.md\"\n\n[agents.claude]\ninstructions = \"instructions/claude.md\"\n\n[docker]\nenabled = false\n".to_owned(),
        );
        let mut rig = Rig::builder().role(role).build().await?;
        rig.world
            .config
            .edit(vec![
                ConfigEdit::AddAccount(Account::new(
                    AccountName::parse("zai-lead")?,
                    Provider::Zai,
                    CredentialSource::Env {
                        var: jackin_core::EnvName::parse("ZAI_TEST_PLACEHOLDER")?,
                    },
                )?),
                ConfigEdit::AddAccount(Account::new(
                    AccountName::parse("not-zai")?,
                    Provider::Kimi,
                    CredentialSource::Env {
                        var: jackin_core::EnvName::parse("KIMI_TEST_PLACEHOLDER")?,
                    },
                )?),
            ], &CancellationToken::new())
            .await?;
        rig.config = rig.world.config.load().await?;
        let instances = AgentInstances::new(vec![
            AgentInstance::new(
                Agent::ClaudeCode,
                Provider::Zai,
                AccountName::parse("zai-lead")?,
                "glm-5.3".to_owned(),
            ),
            AgentInstance::new(
                Agent::Codex,
                Provider::Zai,
                AccountName::parse("not-zai")?,
                "glm-5.3".to_owned(),
            ),
        ])?;
        let error = rig
            .run(
                rig.request(1)?.instances(instances),
                CancellationToken::new(),
            )
            .await
            .err()
            .ok_or("expected launch planning to refuse the secondary provider")?;
        let plan_error = error
            .downcast_ref::<jackin_session::PlanError>()
            .ok_or("expected a public PlanError")?;
        assert!(
            matches!(
                plan_error,
                jackin_session::PlanError::Selection(
                    jackin_core::SelectionError::FlagProviderMismatch {
                        account,
                        expected: Provider::Zai,
                    }
                ) if account.as_str() == "not-zai"
            ),
            "{plan_error}"
        );
        assert!(rig.world.engine.builds().is_empty());
        assert!(rig.gateway().providers().is_empty());
        assert!(rig.gateway().sandboxes().is_empty());
        Ok(())
    })
    .await
}
