// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{
    AccountName, Agent, AgentInstance, AgentInstances, FileMode, ModelName, Provider, SandboxPath,
    lookup_tuple, tuple_profile_asset,
};
use jackin_openshell::ProviderProfile;
use jackin_session::{HeadState, MultiLayout, PlanError, plan_multi, render_codex_config};
use jackin_testkit::RoleFixture;

use super::support::{Spec, TestResult, guard, login_account};

const HOME_CONFIG: &str = "/sandbox/.jackin/homes/codex/.codex/config.toml";

type Case = (
    Provider,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
);

fn cases() -> Vec<Case> {
    vec![
        (
            Provider::Kimi,
            "kimi",
            "Kimi",
            "https://api.kimi.ai/coding/v1",
            "KIMI_API_KEY",
            "kimi-for-coding",
            None,
        ),
        (
            Provider::Zai,
            "zai",
            "Z.AI",
            "https://api.z.ai/api/v1",
            "ZAI_API_KEY",
            "glm-5.3",
            None,
        ),
        (
            Provider::Minimax,
            "minimax",
            "MiniMax",
            "https://api.minimax.io/v1",
            "MINIMAX_CODE_API_KEY",
            "MiniMax-M3",
            None,
        ),
        (
            Provider::Mimo,
            "mimo",
            "MiMo",
            "https://token-plan-sgp.xiaomimimo.com/v1",
            "XIAOMI_TOKEN_PLAN_SGP_API_KEY",
            "mimo-v2.6-pro",
            Some("disabled"),
        ),
    ]
}

fn mirror_instances(
    codex_provider: Provider,
    model: &str,
) -> Result<AgentInstances, Box<dyn std::error::Error>> {
    Ok(AgentInstances::new(vec![
        AgentInstance::new(
            Agent::ClaudeCode,
            Provider::Zai,
            AccountName::parse("work")?,
            "glm-5.3".to_owned(),
        ),
        AgentInstance::new(
            Agent::Codex,
            codex_provider,
            AccountName::parse("work")?,
            model.to_owned(),
        ),
    ])?)
}

fn home_config(
    codex_provider: Provider,
    model: &str,
) -> Result<(MultiLayout, Vec<jackin_session::PlannedFile>), Box<dyn std::error::Error>> {
    let instances = mirror_instances(codex_provider, model)?;
    let layout = plan_multi(&instances, Some("do it"), HeadState::Born)?;
    let mut files = Vec::new();
    for (index, (instance, exec)) in instances.iter().zip(&layout.exec).enumerate() {
        let home = if index == 0 {
            SandboxPath::from_static("/sandbox")
        } else {
            exec.home.clone()
        };
        files.extend(jackin_session::plan_static_files(
            instance,
            &home,
            &exec.workdir,
            None,
        )?);
    }
    Ok((layout, files))
}

#[test]
fn codex_non_lead_gets_its_exact_home_config_and_the_lead_claude_gets_none()
-> Result<(), Box<dyn std::error::Error>> {
    for (provider, id, name, base_url, env_key, model, web_search) in cases() {
        let (layout, files) = home_config(provider, model)?;
        let file = files
            .iter()
            .find(|file| file.path.as_str() == HOME_CONFIG)
            .ok_or("no codex home config")?;
        assert_eq!(file.mode, FileMode(0o600), "{id}");
        assert!(file.text.ends_with('\n'), "{id}");
        let web_search = web_search
            .map(|value| format!("web_search = \"{value}\"\n"))
            .unwrap_or_default();
        let expected: toml::Table = toml::from_str(&format!(
            "model = \"{model}\"\nmodel_provider = \"{id}\"\n{web_search}\n[model_providers.{id}]\nname = \"{name}\"\nbase_url = \"{base_url}\"\nenv_key = \"{env_key}\"\nwire_api = \"responses\"\n\n[projects.\"/sandbox/work/codex/project\"]\ntrust_level = \"trusted\"\n"
        ))?;
        assert_eq!(toml::from_str::<toml::Table>(&file.text)?, expected, "{id}");
        assert_eq!(
            files
                .iter()
                .filter(|file| file.path.as_str().starts_with("/sandbox/.jackin/homes/"))
                .count(),
            1,
            "{id}"
        );
        assert!(
            !files
                .iter()
                .any(|file| file.path.as_str().contains("homes/claude")),
            "{id}"
        );
        let lead_worktree = &layout.worktrees[0];
        assert_eq!(lead_worktree.agent, Agent::ClaudeCode, "{id}");
        assert_eq!(lead_worktree.path.as_str(), "/sandbox/project", "{id}");
        let codex_worktree = &layout.worktrees[1];
        assert_eq!(
            codex_worktree.path.as_str(),
            "/sandbox/work/codex/project",
            "{id}"
        );
        assert_eq!(
            codex_worktree.branch.as_deref(),
            Some("agent/codex"),
            "{id}"
        );
    }
    Ok(())
}

#[test]
fn codex_home_config_takes_the_explicit_model_and_refuses_an_unknown_one()
-> Result<(), Box<dyn std::error::Error>> {
    for (provider, id, _, _, _, model, _) in cases() {
        let (_, files) = home_config(provider, model)?;
        let file = files
            .iter()
            .find(|file| file.path.as_str() == HOME_CONFIG)
            .ok_or("no codex home config")?;
        let parsed: toml::Table = toml::from_str(&file.text)?;
        assert_eq!(parsed["model"].as_str(), Some(model), "{id}");

        let err = plan_multi(
            &mirror_instances(provider, "no-such-model")?,
            Some("do it"),
            HeadState::Born,
        )
        .err()
        .ok_or("expected an error")?;
        assert!(
            matches!(&err, PlanError::TupleNotSupported { reason, .. } if reason.contains("unknown model no-such-model")),
            "{id}: {err}"
        );
    }
    Ok(())
}

#[test]
fn t17_plans_and_renders_the_exact_kimi_provider_and_model() -> TestResult {
    let (layout, files) = home_config(Provider::Kimi, "kimi-for-coding")?;
    let file = files
        .iter()
        .find(|file| file.path.as_str() == HOME_CONFIG)
        .ok_or("no codex home config")?;
    let parsed: toml::Table = toml::from_str(&file.text)?;
    assert_eq!(parsed["model"].as_str(), Some("kimi-for-coding"));
    assert_eq!(parsed["model_provider"].as_str(), Some("kimi"));
    assert_eq!(layout.exec[1].provider, "kimi");
    assert_eq!(layout.exec[1].model, "kimi-for-coding");
    Ok(())
}

#[test]
fn t19_plans_and_renders_exact_uppercase_minimax_model() -> TestResult {
    let tuple = lookup_tuple(Agent::Codex, Provider::Minimax)?;
    assert_eq!(tuple.check_model("MiniMax-M3")?.id, "T19");
    let (layout, files) = home_config(Provider::Minimax, "MiniMax-M3")?;
    let file = files
        .iter()
        .find(|file| file.path.as_str() == HOME_CONFIG)
        .ok_or("no codex home config")?;
    let parsed: toml::Table = toml::from_str(&file.text)?;
    assert_eq!(parsed["model"].as_str(), Some("MiniMax-M3"));
    assert_eq!(parsed["model_provider"].as_str(), Some("minimax"));
    assert_eq!(layout.exec[1].provider, "minimax");
    assert_eq!(layout.exec[1].model, "MiniMax-M3");
    Ok(())
}

#[test]
fn t01_pure_rendering_stays_trust_only_with_no_model_provider() -> TestResult {
    let tuple = lookup_tuple(Agent::Codex, Provider::Codex)?;
    let workdir = SandboxPath::parse("/sandbox/project")?;
    let bare = render_codex_config(tuple, None, Some("gpt-6.1-sol"), &workdir)?;
    let expected: toml::Table =
        toml::from_str("[projects.\"/sandbox/project\"]\ntrust_level = \"trusted\"\n")?;
    assert_eq!(toml::from_str::<toml::Table>(&bare)?, expected);

    let model = ModelName::parse("gpt-6.1-sol")?;
    let modelled = render_codex_config(tuple, Some(&model), Some("gpt-6.1-sol"), &workdir)?;
    let expected: toml::Table = toml::from_str(
        "model = \"gpt-6.1-sol\"\n\n[projects.\"/sandbox/project\"]\ntrust_level = \"trusted\"\n",
    )?;
    assert_eq!(toml::from_str::<toml::Table>(&modelled)?, expected);
    Ok(())
}

#[test]
fn t20_pure_rendering_disables_web_search() -> TestResult {
    let tuple = lookup_tuple(Agent::Codex, Provider::Mimo)?;
    let workdir = SandboxPath::parse("/sandbox/work/codex/project")?;
    let expected: toml::Table = toml::from_str(
        "model = \"mimo-v2.6-pro\"\nmodel_provider = \"mimo\"\nweb_search = \"disabled\"\n\n[model_providers.mimo]\nname = \"MiMo\"\nbase_url = \"https://token-plan-sgp.xiaomimimo.com/v1\"\nenv_key = \"XIAOMI_TOKEN_PLAN_SGP_API_KEY\"\nwire_api = \"responses\"\n\n[projects.\"/sandbox/work/codex/project\"]\ntrust_level = \"trusted\"\n",
    )?;
    for model in [None, Some("mimo-v2.6-pro")] {
        let text = render_codex_config(tuple, None, model, &workdir)?;
        assert_eq!(toml::from_str::<toml::Table>(&text)?, expected);
    }
    Ok(())
}

#[test]
fn t20_pure_rendering_requires_linked_catalog_for_flash() -> TestResult {
    let tuple = lookup_tuple(Agent::Codex, Provider::Mimo)?;
    let workdir = SandboxPath::parse("/sandbox/work/codex/project")?;
    let error = render_codex_config(tuple, None, Some("mimo-v2.6-flash"), &workdir)
        .expect_err("standalone Flash rendering must require a linked model catalog");
    assert!(matches!(
        error,
        PlanError::TupleNotSupported {
            agent: Agent::Codex,
            provider: Provider::Mimo,
            reason,
        } if reason == "model mimo-v2.6-flash requires a linked Codex model catalog"
    ));
    Ok(())
}

#[tokio::test]
async fn plan_model_selection_allows_explicit_refuses_outside_and_defaults_without_one()
-> TestResult {
    guard(async {
        let mut spec = Spec::new(RoleFixture::new("sentinel")?);
        spec.accounts = login_account("work");
        let setup = spec.build().await?;

        let plan = setup.plan(
            setup
                .request(1)?
                .tuple(Agent::Codex, Provider::Codex)
                .model(Some("gpt-6.1-sol".to_owned())),
        )?;
        let lead = plan.instances().lead();
        assert_eq!(lead.agent, Agent::Codex);
        assert_eq!(lead.provider, Provider::Codex);
        assert_eq!(lead.model, "gpt-6.1-sol");

        let config = plan
            .files()
            .static_files
            .iter()
            .find(|file| file.path.as_str() == "/sandbox/.codex/config.toml")
            .ok_or("no native Codex config")?;
        let config: toml::Table = toml::from_str(&config.text)?;
        assert_eq!(
            config.get("model").and_then(toml::Value::as_str),
            Some("gpt-6.1-sol")
        );

        for model in ["no-such-model", "gpt-5.1-codex"] {
            let err = setup
                .plan(
                    setup
                        .request(2)?
                        .tuple(Agent::Codex, Provider::Codex)
                        .model(Some(model.to_owned())),
                )
                .err()
                .ok_or("expected an error")?;
            assert!(
                matches!(
                    &err,
                    PlanError::TupleNotSupported {
                        agent: Agent::Codex,
                        provider: Provider::Codex,
                        reason,
                    } if reason.contains(&format!("unknown model {model}"))
                ),
                "{model}: {err}"
            );
        }

        let plan = setup.plan(
            setup
                .request(3)?
                .tuple(Agent::Codex, Provider::Codex)
                .model(None),
        )?;
        assert_eq!(plan.instances().lead().model, "gpt-6.1-sol");
        let config = plan
            .files()
            .static_files
            .iter()
            .find(|file| file.path.as_str() == "/sandbox/.codex/config.toml")
            .ok_or("no native Codex config")?;
        let config: toml::Table = toml::from_str(&config.text)?;
        assert!(!config.contains_key("model"), "{config:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn t20_plans_flash_with_its_linked_codex_catalog_as_lead_and_secondary() -> TestResult {
    guard(async {
        let manifest = "schema = 1\n\n[role]\nname = \"sentinel\"\ndockerfile = \"Dockerfile\"\npolicy = \"policy.yaml\"\n\n[agents.codex]\ninstructions = \"instructions/codex.md\"\n\n[agents.claude]\ninstructions = \"instructions/claude.md\"\n\n[docker]\nenabled = false\n";
        let mut spec = Spec::new(RoleFixture::new("sentinel")?.manifest_text(manifest.to_owned()));
        spec.accounts = "[accounts.t20]\nprovider = \"mimo\"\ncredential = { source = \"file\", path = \"/tmp/credential\" }\n\n[accounts.t14]\nprovider = \"zai\"\ncredential = { source = \"file\", path = \"/tmp/credential\" }\n".to_owned();
        let setup = spec.build().await?;
        let flash = AgentInstance::new(
            Agent::Codex,
            Provider::Mimo,
            AccountName::parse("t20")?,
            "mimo-v2.6-flash".to_owned(),
        );
        let lead = setup.plan(
            setup
                .request(1)?
                .tuple(Agent::Codex, Provider::Mimo)
                .account(Some(AccountName::parse("t20")?))
                .model(Some("mimo-v2.6-flash".to_owned())),
        )?;
        assert_eq!(lead.instances().as_slice(), std::slice::from_ref(&flash));
        assert_catalog_linked_flash(
            lead.files().static_files.as_slice(),
            "/sandbox/.codex/config.toml",
            "/sandbox/.codex/model-catalog.json",
        )?;

        let instances = AgentInstances::new(vec![
            AgentInstance::new(
                Agent::ClaudeCode,
                Provider::Zai,
                AccountName::parse("t14")?,
                "glm-5.3".to_owned(),
            ),
            flash,
        ])?;
        let secondary = setup
            .plan(setup.request(2)?.model(None).instances(instances.clone()))?;
        assert_eq!(secondary.instances(), &instances);
        assert_catalog_linked_flash(
            secondary.files().static_files.as_slice(),
            HOME_CONFIG,
            "/sandbox/.jackin/homes/codex/.codex/model-catalog.json",
        )?;

        for (request_id, provider, account) in [(3, Provider::Mimo, "t20"), (4, Provider::Zai, "t14")] {
            let (_, id, name, base_url, env_key, model, web_search) = cases()
                .into_iter()
                .find(|case| case.0 == provider)
                .ok_or("no compatible Codex control")?;
            let account = AccountName::parse(account)?;
            let control = setup.plan(
                setup
                    .request(request_id)?
                    .tuple(Agent::Codex, provider)
                    .account(Some(account.clone()))
                    .model(None),
            )?;
            assert_eq!(
                control.instances().lead(),
                &AgentInstance::new(Agent::Codex, provider, account, model.to_owned())
            );
            let files = &control.files().static_files;
            let config = files
                .iter()
                .find(|file| file.path.as_str() == "/sandbox/.codex/config.toml")
                .ok_or("no compatible Codex config")?;
            let config: toml::Table = toml::from_str(&config.text)?;
            assert_eq!(config["model"].as_str(), Some(model), "{id}");
            assert_eq!(config["model_provider"].as_str(), Some(id), "{id}");
            assert_eq!(
                config.get("web_search").and_then(toml::Value::as_str),
                web_search,
                "{id}"
            );
            let settings = &config["model_providers"][id];
            assert_eq!(settings["name"].as_str(), Some(name), "{id}");
            assert_eq!(settings["base_url"].as_str(), Some(base_url), "{id}");
            assert_eq!(settings["env_key"].as_str(), Some(env_key), "{id}");
            assert_eq!(settings["wire_api"].as_str(), Some("responses"), "{id}");
            assert!(!config.contains_key("model_reasoning_effort"), "{id}");
            assert!(!config.contains_key("model_catalog_json"), "{id}");
            assert!(
                !files
                    .iter()
                    .any(|file| file.path.as_str().ends_with("/model-catalog.json")),
                "{id}"
            );
        }
        Ok(())
    })
    .await
}

fn assert_catalog_linked_flash(
    files: &[jackin_session::PlannedFile],
    config_path: &str,
    catalog_path: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let root = files
        .iter()
        .find(|file| file.path.as_str() == config_path)
        .ok_or("no Codex config")?;
    assert_eq!(root.mode, FileMode(0o600));
    let root: toml::Table = toml::from_str(&root.text)?;
    assert_eq!(
        root.get("model").and_then(toml::Value::as_str),
        Some("mimo-v2.6-flash")
    );
    assert_eq!(
        root.get("model_provider").and_then(toml::Value::as_str),
        Some("mimo")
    );
    assert_eq!(
        root.get("model_reasoning_effort")
            .and_then(toml::Value::as_str),
        Some("none")
    );
    assert_eq!(
        root.get("web_search").and_then(toml::Value::as_str),
        Some("disabled")
    );
    let provider = root
        .get("model_providers")
        .and_then(toml::Value::as_table)
        .and_then(|providers| providers.get("mimo"))
        .and_then(toml::Value::as_table)
        .ok_or("no MiMo provider config")?;
    assert_eq!(
        provider.get("name").and_then(toml::Value::as_str),
        Some("MiMo")
    );
    assert_eq!(
        provider.get("base_url").and_then(toml::Value::as_str),
        Some("https://token-plan-sgp.xiaomimimo.com/v1")
    );
    assert_eq!(
        provider.get("env_key").and_then(toml::Value::as_str),
        Some("XIAOMI_TOKEN_PLAN_SGP_API_KEY")
    );
    assert_eq!(
        provider.get("wire_api").and_then(toml::Value::as_str),
        Some("responses")
    );
    assert_eq!(
        root.get("model_catalog_json").and_then(toml::Value::as_str),
        Some(catalog_path)
    );
    let catalogs: Vec<_> = files
        .iter()
        .filter(|file| file.path.as_str().ends_with("/model-catalog.json"))
        .collect();
    let [catalog_file] = catalogs.as_slice() else {
        return Err("expected exactly one planned model catalog".into());
    };
    assert_eq!(catalog_file.path.as_str(), catalog_path);
    assert_eq!(catalog_file.mode, FileMode(0o600));
    let catalog: serde_json::Value = serde_json::from_str(&catalog_file.text)?;
    let models = catalog["models"].as_array().ok_or("no catalog models")?;
    assert_eq!(models.len(), 1);
    let model = &models[0];
    assert_eq!(model["slug"], "mimo-v2.6-flash");
    assert!(model["display_name"].as_str().is_some());
    assert_eq!(model["default_reasoning_level"], "low");
    let levels = model["supported_reasoning_levels"]
        .as_array()
        .ok_or("no supported reasoning levels")?;
    assert_eq!(levels.len(), 4);
    let efforts: Vec<_> = levels
        .iter()
        .map(|level| {
            level["effort"]
                .as_str()
                .ok_or("reasoning level has no effort")
        })
        .collect::<Result<_, _>>()?;
    assert_eq!(efforts, ["none", "low", "medium", "high"]);
    assert!(levels.iter().all(|level| level["description"].is_string()));
    assert_eq!(model["use_responses_lite"], true);
    assert_eq!(model["tool_mode"], "code_mode_only");
    assert_eq!(model["shell_type"], "shell_command");
    assert_eq!(model["visibility"], "list");
    assert_eq!(model["supported_in_api"], true);
    assert_eq!(model["priority"], 1);
    assert_eq!(model["support_verbosity"], false);
    assert_eq!(
        model["truncation_policy"],
        serde_json::json!({"mode": "tokens", "limit": 10000})
    );
    assert_eq!(model["experimental_supported_tools"], serde_json::json!([]));
    assert_eq!(model["model_messages"]["instructions_template"], "");
    assert!(model.get("model_messages").is_some());
    assert!(model.get("prompt").is_none());
    assert!(model.get("tools").is_none());
    assert!(model.get("content").is_none());
    if let Some(value) = model.get("supports_reasoning_summaries") {
        assert!(value.is_boolean());
    }
    if let Some(value) = model.get("default_reasoning_summary") {
        assert!(value.is_string());
    }
    Ok(())
}

#[test]
fn codex_base_url_host_matches_the_tuple_profile_endpoint_host()
-> Result<(), Box<dyn std::error::Error>> {
    for (provider, id, _, base_url, _, _, _) in cases() {
        let tuple = lookup_tuple(Agent::Codex, provider)?;
        assert_eq!(tuple.codex_base_url(), Some(base_url), "{id}");
        let host = base_url
            .strip_prefix("https://")
            .unwrap_or(base_url)
            .split('/')
            .next()
            .unwrap_or_default();
        let profile = ProviderProfile::parse(tuple_profile_asset(tuple))?;
        assert_eq!(profile.endpoints.len(), 1, "{id}");
        assert_eq!(profile.endpoints[0].host.as_str(), host, "{id}");
    }
    Ok(())
}
