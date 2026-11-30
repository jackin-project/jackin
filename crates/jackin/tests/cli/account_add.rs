// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin::ExitClass;
use jackin_core::{
    AccountName, Agent, CredentialSource, ProfileId, Program, Provider, ProviderName, TupleState,
};
use jackin_openshell::GatewayOp;
use jackin_session::CLAUDE_KEYCHAIN_ARGS;
use jackin_testkit::{
    ACCESS, ACCOUNT_ID, Fault, ProcessReply, Rig, ScriptedProgram, TestResult, Trigger, World,
    guard,
};
use tokio_util::sync::CancellationToken;

use super::support::{FixedConnector, GATEWAY_CONFIG, Harness, failed};

const GATEWAY_ONLY: &str = "default_gateway = \"fake-gateway\"

[gateways.fake-gateway]
openshell_workspace = \"default\"
builder = \"jackin-builder\"
platform = \"linux/arm64\"
";

fn account(name: &str) -> Result<AccountName, Box<dyn std::error::Error>> {
    Ok(AccountName::parse(name)?)
}

fn provider(name: &str) -> Result<ProviderName, Box<dyn std::error::Error>> {
    Ok(ProviderName::for_account(&account(name)?, Agent::Codex))
}

async fn rigged() -> Result<(Rig, Harness, String), Box<dyn std::error::Error>> {
    let rig = Rig::new().await?;
    let mut harness = Harness::new(&rig.world);
    let parent = rig.home.as_path().parent().ok_or("no parent")?;
    harness.cwd = super::support::host_path(parent)?;
    harness.write_config(GATEWAY_ONLY)?;
    let relative = rig
        .home
        .as_path()
        .file_name()
        .ok_or("no name")?
        .to_string_lossy()
        .into_owned();
    Ok((rig, harness, relative))
}

#[tokio::test]
async fn a_chatgpt_account_syncs_the_provider_first_and_a_claude_api_key_needs_agent_omp()
-> TestResult {
    guard(async {
        let (rig, mut harness, home) = rigged().await?;
        harness
            .run(&[
                "account",
                "add",
                "codex",
                "--name",
                "work",
                "--chatgpt-from",
                &home,
            ])
            .await?
            .ok()?;
        let config = harness.stored().await?;
        let stored = config.account(&account("work")?).ok_or("no account")?;
        let CredentialSource::CodexLogin {
            home: stored_home,
            chatgpt_account_id,
        } = stored.credential()
        else {
            return Err("not a codex login".into());
        };
        assert_eq!(stored_home, &rig.home);
        assert_eq!(chatgpt_account_id.as_str(), ACCOUNT_ID);
        assert!(rig.gateway().provider(&provider("work")?).is_some());
        assert_eq!(rig.gateway().profiles(), vec![ProfileId::parse("codex")?]);

        harness.connector = FixedConnector::empty();
        harness
            .env
            .push(("CLAUDE_KEY".to_owned(), "fake-value".to_owned()));
        let before = harness.config_bytes()?;
        let refused = harness
            .run(&[
                "account",
                "add",
                "claude",
                "--name",
                "c",
                "--credential",
                "env:CLAUDE_KEY",
            ])
            .await?;
        failed(&refused, ExitClass::Usage, &["--agent omp"])?;
        assert_eq!(harness.config_bytes()?, before);
        assert_eq!(rig.gateway().providers(), vec![provider("work")?]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_mismatched_or_unreadable_account_fails_and_changes_nothing() -> TestResult {
    guard(async {
        let (rig, harness, home) = rigged().await?;
        let before = harness.config_bytes()?;
        let cases: [(&[&str], &str); 2] = [
            (
                &[
                    "account",
                    "add",
                    "claude",
                    "--name",
                    "wrong",
                    "--chatgpt-from",
                    &home,
                ],
                "claude",
            ),
            (
                &[
                    "account",
                    "add",
                    "codex",
                    "--name",
                    "gone",
                    "--chatgpt-from",
                    "nowhere",
                ],
                "nowhere",
            ),
        ];
        for (args, named) in cases {
            failed(&harness.run(args).await?, ExitClass::Failure, &[named])?;
            assert_eq!(harness.config_bytes()?, before, "{args:?}");
            assert!(rig.gateway().providers().is_empty(), "{args:?}");
        }
        std::fs::write(rig.home.as_path().join("auth.json"), "not json at all")?;
        let broken = harness
            .run(&[
                "account",
                "add",
                "codex",
                "--name",
                "bad",
                "--chatgpt-from",
                &home,
            ])
            .await?;
        failed(&broken, ExitClass::Failure, &[&home])?;
        assert_eq!(harness.config_bytes()?, before);
        assert!(rig.gateway().providers().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_broken_login_at_a_hostile_path_prints_one_escaped_diagnostic_line() -> TestResult {
    guard(async {
        let (rig, harness, _) = rigged().await?;
        let home = rig.world.home().as_path().join("hostile\u{1b}[2J\nlogin");
        std::fs::create_dir(&home)?;
        std::fs::write(home.join("auth.json"), "not json")?;
        let home_arg = home.to_str().ok_or("host path is not utf-8")?;
        let before = harness.config_bytes()?;
        let ran = harness
            .run(&[
                "account",
                "add",
                "codex",
                "--name",
                "bad",
                "--chatgpt-from",
                home_arg,
            ])
            .await?;
        assert_eq!(ran.exit, ExitClass::Failure);
        assert!(
            ran.stderr.contains("hostile\\u{1b}[2J\\nlogin"),
            "{}",
            ran.stderr
        );
        assert_eq!(ran.stderr.lines().count(), 1, "{:?}", ran.stderr);
        assert!(
            !ran.stderr
                .trim_end_matches('\n')
                .contains(['\u{1b}', '\n', '\r']),
            "{:?}",
            ran.stderr
        );
        assert_eq!(harness.config_bytes()?, before);
        assert!(rig.gateway().providers().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_codex_api_key_account_requires_agent_omp_and_a_refusal_touches_nothing() -> TestResult {
    guard(async {
        let (rig, mut harness, _home) = rigged().await?;
        harness.connector = FixedConnector::empty();
        harness
            .env
            .push(("OPENAI_KEY".to_owned(), "fake-value".to_owned()));
        let before = harness.config_bytes()?;
        for (name, credential) in [("api", "env:OPENAI_KEY"), ("vault", "op://Dev/OpenAI/key")] {
            let refused = harness
                .run(&[
                    "account",
                    "add",
                    "codex",
                    "--name",
                    name,
                    "--credential",
                    credential,
                ])
                .await?;
            failed(&refused, ExitClass::Usage, &["--agent omp"])?;
            assert_eq!(harness.config_bytes()?, before, "{name}");
        }
        assert!(harness.stored().await?.accounts().next().is_none());
        assert!(rig.gateway().providers().is_empty());
        assert!(rig.gateway().profiles().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_native_codex_usage_only_account_is_saved_without_provider_or_op_access() -> TestResult {
    guard(async {
        let (rig, mut harness, _) = rigged().await?;
        harness.connector = FixedConnector::empty();
        rig.world.runner.scripted().expect(
            ScriptedProgram::Op,
            &[],
            ProcessReply::exited(1, b"", b"unexpected op invocation"),
        );
        harness
            .run(&[
                "account",
                "add",
                "codex",
                "--name",
                "vault",
                "--agent",
                "codex",
                "--credential",
                "op://Vault/Item/field",
            ])
            .await?
            .ok()?;
        let config = harness.stored().await?;
        let saved = config.account(&account("vault")?).ok_or("no account")?;
        assert!(matches!(
            saved.credential(),
            CredentialSource::OnePassword { reference, .. }
                if reference.as_str() == "op://Vault/Item/field"
        ));
        assert!(saved.is_usage_only());
        assert!(rig.gateway().providers().is_empty());
        assert!(rig.gateway().profiles().is_empty());
        assert!(
            !rig.world
                .runner
                .scripted()
                .seen()
                .iter()
                .any(|call| call.program == Program::Op)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_native_codex_account_requires_chatgpt_login_for_explicit_agent() -> TestResult {
    guard(async {
        let (rig, mut harness, _home) = rigged().await?;
        let credential = rig.home.as_path().join("codex.key");
        std::fs::write(&credential, "fake-value")?;
        let credential = credential.display().to_string();
        let file = format!("file:{credential}");
        harness.connector = FixedConnector::empty();
        harness
            .env
            .push(("OPENAI_KEY".to_owned(), "fake-value".to_owned()));
        let before = harness.config_bytes()?;
        let cases = [("api-ref", "env:OPENAI_KEY"), ("file-ref", file.as_str())];
        for (name, source) in cases {
            let refused = harness
                .run(&[
                    "account",
                    "add",
                    "codex",
                    "--name",
                    name,
                    "--agent",
                    "codex",
                    "--credential",
                    source,
                ])
                .await?;
            failed(&refused, ExitClass::Failure, &[name, "--chatgpt-from"])?;
            assert_eq!(harness.config_bytes()?, before, "{name}");
        }
        assert!(harness.stored().await?.accounts().next().is_none());
        assert!(rig.world.engine.builds().is_empty());
        assert!(rig.gateway().profiles().is_empty());
        assert!(rig.gateway().providers().is_empty());
        assert!(rig.gateway().sandboxes().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn adding_the_same_account_twice_fails_before_the_gateway_is_touched() -> TestResult {
    guard(async {
        let (rig, harness, home) = rigged().await?;
        let args = [
            "account",
            "add",
            "codex",
            "--name",
            "work",
            "--chatgpt-from",
            &home,
        ];
        harness.run(&args).await?.ok()?;
        let record = rig.gateway().provider(&provider("work")?);
        assert!(record.is_some());
        let before = harness.config_bytes()?;
        let auth = rig.home.as_path().join("auth.json");
        let rotated = std::fs::read_to_string(&auth)?.replace(ACCESS, "ACCESS-ROTATED-0001");
        assert!(rotated.contains("ACCESS-ROTATED-0001"));
        std::fs::write(&auth, rotated)?;
        failed(&harness.run(&args).await?, ExitClass::Failure, &["work"])?;
        assert_eq!(harness.config_bytes()?, before);
        assert_eq!(rig.gateway().provider(&provider("work")?), record);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_credential_source_must_exist_where_the_account_is_added_and_a_refusal_never_echoes_it()
-> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut harness = Harness::new(&world);
        harness.write_config(GATEWAY_CONFIG)?;
        let long = "A".repeat(129);
        harness.env.push((long.clone(), "fake-value".to_owned()));
        harness
            .env
            .push(("SET_VAR".to_owned(), "fake-value".to_owned()));
        let home = world.home().as_path();
        std::fs::write(home.join("present.key"), "fake-key")?;
        std::fs::create_dir(home.join("sk-FAKE-dir"))?;
        let long_env = format!("env:{long}");
        let refused: [(&str, &str); 4] = [
            ("env:sk_FAKE_1", "needs a variable that is set"),
            (&long_env, "expects env:NAME"),
            ("file:sk-FAKE-missing.key", "needs an existing regular file"),
            ("file:sk-FAKE-dir", "needs an existing regular file"),
        ];
        for (credential, expected) in refused {
            let before = harness.config_bytes()?;
            let ran = harness
                .run(&[
                    "account",
                    "add",
                    "codex",
                    "--name",
                    "x",
                    "--credential",
                    credential,
                ])
                .await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{credential}");
            assert!(
                ran.stderr.contains(expected),
                "{credential}: {}",
                ran.stderr
            );
            assert!(!ran.stderr.contains("sk_FAKE"), "{}", ran.stderr);
            assert!(!ran.stderr.contains("sk-FAKE"), "{}", ran.stderr);
            assert!(!ran.stderr.contains(&long), "{}", ran.stderr);
            assert_eq!(harness.config_bytes()?, before, "{credential}");
        }
        harness
            .run(&[
                "account",
                "add",
                "codex",
                "--name",
                "by-file",
                "--agent",
                "omp",
                "--credential",
                "file:present.key",
            ])
            .await?
            .ok()?;
        assert!(
            harness
                .stored()
                .await?
                .account(&account("by-file")?)
                .is_some()
        );
        let omp = ProviderName::for_account(&account("by-file")?, Agent::Omp);
        assert!(world.gateway.provider(&omp).is_none());
        assert!(world.gateway.providers().is_empty());

        harness
            .run(&[
                "account",
                "add",
                "claude",
                "--name",
                "by-file-claude",
                "--agent",
                "omp",
                "--credential",
                "file:present.key",
            ])
            .await?
            .ok()?;
        assert!(
            harness
                .stored()
                .await?
                .account(&account("by-file-claude")?)
                .is_some()
        );
        let claude_omp = ProviderName::for_account(&account("by-file-claude")?, Agent::Omp);
        let t21 = jackin_core::lookup_tuple(Agent::Omp, Provider::Claude)?;
        assert_eq!(t21.state, TupleState::Supported, "T21");
        let record = world
            .gateway
            .provider(&claude_omp)
            .ok_or("no omp provider for the claude key")?;
        assert_eq!(record.access_token, "fake-key");
        assert_eq!(record.profile.as_str(), "t21-omp-anthropic");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_credential_file_link_is_followed_and_an_oversized_file_or_a_link_to_a_pipe_is_refused()
-> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        harness.write_config(GATEWAY_CONFIG)?;
        let home = world.home().as_path();
        std::fs::write(home.join("real.key"), "fake-key")?;
        std::os::unix::fs::symlink(home.join("real.key"), home.join("linked.key"))?;
        std::fs::write(home.join("big.key"), vec![b'k'; (1 << 20) + 1])?;
        std::os::unix::fs::symlink(home.join("big.key"), home.join("big-linked.key"))?;
        assert!(
            std::process::Command::new("mkfifo")
                .arg(home.join("pipe.key"))
                .status()?
                .success()
        );
        std::os::unix::fs::symlink(home.join("pipe.key"), home.join("pipe-linked.key"))?;

        harness
            .run(&[
                "account",
                "add",
                "codex",
                "--name",
                "linked",
                "--agent",
                "omp",
                "--credential",
                "file:linked.key",
            ])
            .await?
            .ok()?;
        assert!(
            harness
                .stored()
                .await?
                .account(&account("linked")?)
                .is_some()
        );

        for credential in [
            "file:big.key",
            "file:big-linked.key",
            "file:pipe.key",
            "file:pipe-linked.key",
        ] {
            let before = harness.config_bytes()?;
            let ran = harness
                .run(&[
                    "account",
                    "add",
                    "codex",
                    "--name",
                    "refused",
                    "--credential",
                    credential,
                ])
                .await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{credential}");
            assert!(
                ran.stderr.contains("needs an existing regular file"),
                "{credential}: {}",
                ran.stderr
            );
            assert_eq!(harness.config_bytes()?, before, "{credential}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn native_kimi_discovery_never_falls_back_to_a_static_credential() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut harness = Harness::new(&world);
        harness.write_config(GATEWAY_CONFIG)?;
        let home = world.home().as_path().join(".kimi-code");
        std::fs::create_dir_all(home.join("credentials"))?;
        std::fs::write(
            home.join("config.toml"),
            "[providers.\"managed:kimi-code\"]\ntype = \"kimi\"\nbase_url = \"https://api.kimi.com/coding/v1\"\napi_key = \"\"\n\n[providers.\"managed:kimi-code\".oauth]\nstorage = \"file\"\nkey = \"oauth/kimi-code\"\n",
        )?;
        std::fs::write(
            home.join("credentials/kimi-code.json"),
            serde_json::json!({
                "access_token": "FAKE-KIMI-ACCESS",
                "refresh_token": "FAKE-KIMI-REFRESH",
                "expires_at": 1_800_000_000,
                "expires_in": 3600,
                "scope": "membership.read",
                "token_type": "Bearer"
            })
            .to_string(),
        )?;
        harness
            .run(&[
                "account",
                "add",
                "kimi",
                "--name",
                "native",
                "--from-host-login",
            ])
            .await?
            .ok()?;
        let stored = harness.stored().await?;
        let stored = stored.account(&account("native")?).ok_or("no account")?;
        assert!(matches!(stored.credential(), CredentialSource::HostLogin { .. }));
        let provider = ProviderName::for_account(&account("native")?, Agent::KimiCode);
        assert!(world.gateway.provider(&provider).is_none());

        std::fs::write(home.join("config.toml"), "not toml")?;
        let before = harness.config_bytes()?;
        let refused = harness
            .run(&[
                "account",
                "add",
                "kimi",
                "--name",
                "broken",
                "--from-host-login",
            ])
            .await?;
        assert_eq!(refused.exit, ExitClass::Usage);
        assert_eq!(harness.config_bytes()?, before);
        assert!(harness.stored().await?.account(&account("broken")?).is_none());

        harness
            .env
            .push(("KIMI_STATIC".to_owned(), "FAKE-STATIC".to_owned()));
        let refused = harness
            .run(&[
                "account",
                "add",
                "kimi",
                "--name",
                "static",
                "--credential",
                "env:KIMI_STATIC",
            ])
            .await?;
        assert_eq!(refused.exit, ExitClass::Failure);
        assert!(harness.stored().await?.account(&account("static")?).is_none());
        assert!(world.gateway.provider(&provider).is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn opencode_sqlite_leaf_links_are_refused_without_saving_the_account() -> TestResult {
    guard(async {
        let (rig, harness, _home) = rigged().await?;
        let folder = rig.home.as_path();
        let store = folder.join("real.db");
        std::fs::write(&store, b"SQLite format 3\0")?;
        let before = harness.config_bytes()?;
        for name in ["opencode.db", "alternate-login"] {
            let link = folder.join(name);
            std::os::unix::fs::symlink(&store, &link)?;
            let ran = harness
                .run(&[
                    "account",
                    "add",
                    "opencode",
                    "--name",
                    "linked-store",
                    "--credential",
                    &format!("file:{}", link.display()),
                ])
                .await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{name}: {}", ran.stderr);
            assert!(
                ran.stderr.contains("symbolic link"),
                "{name}: {}",
                ran.stderr
            );
            assert_eq!(harness.config_bytes()?, before, "{name}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn opencode_a_link_to_an_ordinary_json_login_remains_a_file_credential() -> TestResult {
    guard(async {
        let (rig, harness, _home) = rigged().await?;
        let file = rig.home.as_path().join("login.json");
        let link = rig.home.as_path().join("linked-login.json");
        std::fs::write(&file, "{}")?;
        std::os::unix::fs::symlink(&file, &link)?;
        harness
            .run(&[
                "account",
                "add",
                "opencode",
                "--name",
                "linked-login",
                "--credential",
                &format!("file:{}", link.display()),
            ])
            .await?
            .ok()?;
        let config = harness.stored().await?;
        let saved = config
            .account(&account("linked-login")?)
            .ok_or("no account")?;
        assert_eq!(saved.provider(), Provider::Opencode);
        assert_eq!(
            saved.credential(),
            &CredentialSource::File {
                path: jackin_core::HostPath::parse(&link)?
            }
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_large_opencode_store_is_accepted_as_a_credential_source() -> TestResult {
    guard(async {
        let (rig, harness, _home) = rigged().await?;
        let store = rig.home.as_path().join("opencode.db");
        let mut bytes = b"SQLite format 3\0".to_vec();
        bytes.resize(1_100_000, 0);
        std::fs::write(&store, bytes)?;
        harness
            .run(&[
                "account",
                "add",
                "opencode",
                "--name",
                "store",
                "--credential",
                &format!("file:{}", store.display()),
            ])
            .await?
            .ok()?;
        let config = harness.stored().await?;
        let stored = config.account(&account("store")?).ok_or("no account")?;
        assert!(matches!(stored.credential(), CredentialSource::File { .. }));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancelled_account_add_exits_cancelled_and_leaves_the_gateway_and_config_as_before()
-> TestResult {
    guard(async {
        let (rig, harness, home) = rigged().await?;
        let before = harness.config_bytes()?;
        let token = CancellationToken::new();
        rig.gateway().inject(Fault::CancelAt {
            trigger: Trigger::Op(GatewayOp::Profile),
            token: token.clone(),
        });
        let ran = harness
            .command(&[
                "account",
                "add",
                "codex",
                "--name",
                "work",
                "--chatgpt-from",
                &home,
            ])
            .cancel(token)
            .run()
            .await?;
        assert_eq!(ran.exit, ExitClass::Cancelled, "{}", ran.stderr);
        assert!(rig.gateway().providers().is_empty());
        assert_eq!(harness.config_bytes()?, before);

        harness
            .run(&[
                "account",
                "add",
                "codex",
                "--name",
                "work",
                "--chatgpt-from",
                &home,
            ])
            .await?
            .ok()?;
        assert!(rig.gateway().provider(&provider("work")?).is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_cancel_while_reading_the_host_keychain_exits_cancelled_and_adds_nothing() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        harness.write_config(GATEWAY_CONFIG)?;
        let before = harness.config_bytes()?;
        world.runner.scripted().expect(
            ScriptedProgram::Security,
            &CLAUDE_KEYCHAIN_ARGS,
            ProcessReply::until_cancelled(Vec::new()),
        );
        let token = CancellationToken::new();
        let running = harness
            .command(&[
                "account",
                "add",
                "claude",
                "--name",
                "native",
                "--from-host-login",
            ])
            .cancel(token.clone())
            .run();
        let canceller = async {
            while !world
                .runner
                .scripted()
                .seen()
                .iter()
                .any(|call| call.program == Program::Security)
            {
                tokio::task::yield_now().await;
            }
            token.cancel();
        };
        let (ran, ()) = tokio::join!(running, canceller);
        let ran = ran?;
        assert_eq!(ran.exit, ExitClass::Cancelled, "{}", ran.stderr);
        assert_eq!(harness.config_bytes()?, before);
        Ok(())
    })
    .await
}
