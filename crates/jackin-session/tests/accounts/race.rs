// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;
use std::sync::Arc;

use jackin_core::{
    Account, AccountName, Clock, Config, ConfigEdit, ConfigError, ConfigStore, CredentialSource,
    FileSystem, FsError, GatewayName, HostPath, ProviderName,
};
use jackin_openshell::{GatewayError, GatewayOp};
use jackin_session::{
    AccountDesk, AccountEditError, GatewayRemoval, Gateways, Session, plan_account_edits,
    plan_gateway_removal,
};
use jackin_testkit::{FakeGateway, Fault, FsOp, MemFs, ScriptedConnector, Trigger, World};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::support::{Home, TestResult, codex_account, guard, login_json, registered};

const FIRST_REFRESH: &str = "REFRESH-FIRST-4b1d70";
const SECOND_REFRESH: &str = "REFRESH-SECOND-9e3a52";
const FIRST_ID: &str = "3f2b8c1e-5d4a-4e7b-9c6d-1a2b3c4d5e6f";
const SECOND_ID: &str = "7a1c9d20-8b3e-4f61-a5d2-0c9e8f7a6b5d";

fn work() -> Result<AccountName, Box<dyn std::error::Error>> {
    Ok(AccountName::parse("work")?)
}

fn provider() -> Result<ProviderName, jackin_core::IdError> {
    ProviderName::parse("jackin-work-codex")
}

async fn candidate(
    refresh: &str,
    account_id: &str,
) -> Result<(Home, Account), Box<dyn std::error::Error>> {
    let mut login = login_json();
    login["tokens"]["refresh_token"] = json!(refresh);
    login["tokens"]["account_id"] = json!(account_id);
    let home = Home::new(&login).await?;
    let account = codex_account(&home.path, account_id)?;
    Ok((home, account))
}

async fn add(
    session: Session,
    desk: AccountDesk,
    account: Account,
) -> Result<Config, AccountEditError> {
    let plan = plan_account_edits(
        &desk,
        vec![ConfigEdit::AddAccount(account)],
        &CancellationToken::new(),
    )
    .await?;
    plan.apply(&Gateways::single(session), &CancellationToken::new())
        .await
}

#[tokio::test]
async fn two_adds_of_one_name_leave_the_config_and_the_provider_on_the_winning_login() -> TestResult
{
    guard(async {
        let world = registered().await?;
        let (first_home, first) = candidate(FIRST_REFRESH, FIRST_ID).await?;
        let (_second_home, second) = candidate(SECOND_REFRESH, SECOND_ID).await?;
        let trigger = Trigger::Op(GatewayOp::Provider);
        world.gateway.inject(Fault::HoldAt {
            trigger: trigger.clone(),
        });
        world.gateway.inject(Fault::HoldAt {
            trigger: trigger.clone(),
        });

        let winner = tokio::spawn(add(world.session.clone(), world.desk(), first));
        assert!(
            world.gateway.until_held(&trigger).await,
            "the first add never reached the gateway"
        );
        let loser = tokio::spawn(add(world.session.clone(), world.desk(), second));
        while world.clock.sleepers() == 0 && !loser.is_finished() {
            tokio::task::yield_now().await;
        }

        assert!(world.gateway.release(&trigger));
        let winner = winner.await?;
        while !loser.is_finished() && world.gateway.held().is_empty() {
            tokio::task::yield_now().await;
        }
        world.gateway.release(&trigger);
        let loser = loser.await?;

        assert!(winner.is_ok(), "{winner:?}");
        assert!(
            matches!(
                loser,
                Err(AccountEditError::Config(ConfigError::DuplicateName {
                    kind: "account",
                    ..
                }))
            ),
            "{loser:?}"
        );
        let stored = world.config.load().await?;
        let account = stored
            .account(&work()?)
            .ok_or("the config lost the account")?;
        assert!(
            matches!(
                account.credential(),
                CredentialSource::CodexLogin { home, .. } if *home == first_home.path
            ),
            "the config names another login than the first add"
        );
        let record = world.gateway.provider(&provider()?).ok_or("no provider")?;
        assert_eq!(
            record.additional_credentials["CODEX_AUTH_ACCOUNT_ID"],
            FIRST_ID
        );
        assert_eq!(record.refresh_token, FIRST_REFRESH);
        Ok(())
    })
    .await
}

async fn failing_store(
    world: &World,
) -> Result<(Arc<MemFs>, ConfigStore), Box<dyn std::error::Error>> {
    let fs = Arc::new(MemFs::new());
    let port: Arc<dyn FileSystem> = Arc::<MemFs>::clone(&fs);
    let clock: Arc<dyn Clock> = Arc::<jackin_testkit::FakeClock>::clone(&world.clock);
    let path = HostPath::parse(Path::new("/config/jackin/config.toml"))?;
    let store = ConfigStore::new(port, clock, path);
    let gateway = Config::parse(super::support::GATEWAY)?;
    let edits = gateway
        .gateways()
        .map(|(name, entry)| ConfigEdit::AddGateway {
            name: name.clone(),
            entry: entry.clone(),
        })
        .collect();
    store.edit(edits, &CancellationToken::new()).await?;
    Ok((fs, store))
}

fn io_failure(store_path: &str) -> Result<FsError, Box<dyn std::error::Error>> {
    Ok(FsError::Io {
        path: HostPath::parse(Path::new(store_path))?,
        kind: std::io::ErrorKind::PermissionDenied,
        message: "the config write is refused".to_owned(),
    })
}

#[tokio::test]
async fn a_failed_config_write_removes_the_provider_that_this_add_created() -> TestResult {
    guard(async {
        let world = registered().await?;
        let (_home, account) = candidate(FIRST_REFRESH, FIRST_ID).await?;
        let (fs, store) = failing_store(&world).await?;
        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);

        let failed = add(
            world.session.clone(),
            world.desk_over(store.clone()),
            account,
        )
        .await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert!(store.load().await?.account(&work()?).is_none());
        assert!(
            world.gateway.providers().is_empty(),
            "the provider outlived the account that was never written"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_config_write_keeps_a_provider_that_existed_before_the_edit() -> TestResult {
    guard(async {
        let world = registered().await?;
        let (_home, account) = candidate(FIRST_REFRESH, FIRST_ID).await?;
        let (fs, store) = failing_store(&world).await?;
        let desk = world.desk_over(store.clone());
        add(world.session.clone(), desk.clone(), account.clone()).await?;
        assert_eq!(world.gateway.providers(), [provider()?]);

        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);
        let failed = plan_account_edits(
            &desk,
            vec![ConfigEdit::SetAccountCredential {
                account: work()?,
                credential: account.credential().clone(),
            }],
            &CancellationToken::new(),
        )
        .await?
        .apply(
            &Gateways::single(world.session.clone()),
            &CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert_eq!(store.load().await?.account(&work()?), Some(&account));
        assert_eq!(world.gateway.providers(), [provider()?]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_config_write_after_a_changed_credential_restores_the_old_material() -> TestResult
{
    guard(async {
        let world = registered().await?;
        let (_first_home, account) = candidate(FIRST_REFRESH, FIRST_ID).await?;
        let (_second_home, renewed) = candidate(SECOND_REFRESH, FIRST_ID).await?;
        let (fs, store) = failing_store(&world).await?;
        let desk = world.desk_over(store.clone());
        add(world.session.clone(), desk.clone(), account.clone()).await?;

        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);
        let failed = plan_account_edits(
            &desk,
            vec![ConfigEdit::SetAccountCredential {
                account: work()?,
                credential: renewed.credential().clone(),
            }],
            &CancellationToken::new(),
        )
        .await?
        .apply(
            &Gateways::single(world.session.clone()),
            &CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert_eq!(store.load().await?.account(&work()?), Some(&account));
        let record = world.gateway.provider(&provider()?).ok_or("no provider")?;
        assert_eq!(record.refresh_token, FIRST_REFRESH);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_config_write_after_a_gateway_rm_deleted_the_providers_restores_them() -> TestResult
{
    guard(async {
        let world = registered().await?;
        let (_home, work_account) = candidate(FIRST_REFRESH, FIRST_ID).await?;
        let other = Account::new(
            AccountName::parse("other")?,
            jackin_core::Provider::Codex,
            work_account.credential().clone(),
        )?;
        let (fs, store) = failing_store(&world).await?;
        let desk = world.desk_over(store.clone());
        add(world.session.clone(), desk.clone(), work_account).await?;
        add(world.session.clone(), desk.clone(), other).await?;
        let held = world.gateway.providers();
        assert_eq!(held.len(), 2);
        let name = GatewayName::parse("fake-gateway")?;
        let connector =
            ScriptedConnector::new().gateway(Arc::<FakeGateway>::clone(&world.gateway), Vec::new());
        let cancel = CancellationToken::new();
        let GatewayRemoval::Online(plan) = plan_gateway_removal(&desk, &name, &cancel).await?
        else {
            return Err("two login accounts need the gateway".into());
        };

        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);
        let failed = plan.apply(&connector, &cancel).await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert_eq!(world.gateway.providers(), held);
        assert!(store.load().await?.gateway(&name).is_some());
        Ok(())
    })
    .await
}

fn sync_failure() -> Result<FsError, Box<dyn std::error::Error>> {
    Ok(FsError::Io {
        path: HostPath::parse(Path::new("/config/jackin"))?,
        kind: std::io::ErrorKind::StorageFull,
        message: "the directory cannot be synced".to_owned(),
    })
}

fn unsynced(result: &Result<Config, AccountEditError>) -> bool {
    matches!(
        result,
        Err(AccountEditError::Config(ConfigError::Fs(
            FsError::Unsynced { .. }
        )))
    )
}

#[tokio::test]
async fn a_config_write_that_committed_before_its_directory_sync_failed_is_not_undone() -> TestResult
{
    guard(async {
        let world = registered().await?;
        let (_first_home, account) = candidate(FIRST_REFRESH, FIRST_ID).await?;
        let (_second_home, renewed) = candidate(SECOND_REFRESH, FIRST_ID).await?;
        let (fs, store) = failing_store(&world).await?;
        let desk = world.desk_over(store.clone());
        let sessions = Gateways::single(world.session.clone());
        add(world.session.clone(), desk.clone(), account.clone()).await?;

        fs.fail_at(FsOp::SyncDir, 1, sync_failure()?);
        let removed = plan_account_edits(
            &desk,
            vec![ConfigEdit::RemoveAccount(work()?)],
            &CancellationToken::new(),
        )
        .await?
        .apply(&sessions, &CancellationToken::new())
        .await;
        assert!(unsynced(&removed), "{removed:?}");
        assert!(store.load().await?.account(&work()?).is_none());
        assert!(
            world.gateway.providers().is_empty(),
            "the removed account's login came back on the gateway"
        );

        add(world.session.clone(), desk.clone(), account.clone()).await?;
        fs.fail_at(FsOp::SyncDir, 1, sync_failure()?);
        let renewal = plan_account_edits(
            &desk,
            vec![ConfigEdit::SetAccountCredential {
                account: work()?,
                credential: renewed.credential().clone(),
            }],
            &CancellationToken::new(),
        )
        .await?
        .apply(&sessions, &CancellationToken::new())
        .await;
        assert!(unsynced(&renewal), "{renewal:?}");
        assert_eq!(store.load().await?.account(&work()?), Some(&renewed));
        let record = world.gateway.provider(&provider()?).ok_or("no provider")?;
        assert_eq!(record.refresh_token, SECOND_REFRESH);

        let name = GatewayName::parse("fake-gateway")?;
        let connector =
            ScriptedConnector::new().gateway(Arc::<FakeGateway>::clone(&world.gateway), Vec::new());
        let cancel = CancellationToken::new();
        let GatewayRemoval::Online(plan) = plan_gateway_removal(&desk, &name, &cancel).await?
        else {
            return Err("a login account needs the gateway".into());
        };
        fs.fail_at(FsOp::SyncDir, 1, sync_failure()?);
        let dropped = plan.apply(&connector, &cancel).await;
        assert!(unsynced(&dropped), "{dropped:?}");
        assert!(store.load().await?.gateway(&name).is_none());
        assert!(
            world.gateway.providers().is_empty(),
            "the removed gateway's login came back"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_provider_delete_that_landed_and_then_failed_is_restored() -> TestResult {
    guard(async {
        let world = registered().await?;
        let (_home, account) = candidate(FIRST_REFRESH, FIRST_ID).await?;
        let (_fs, store) = failing_store(&world).await?;
        let desk = world.desk_over(store.clone());
        add(world.session.clone(), desk.clone(), account.clone()).await?;
        let late = || Fault::DeleteProviderFailsAfterWrite {
            error: GatewayError::FailedPrecondition {
                message: "the delete was cut off".to_owned(),
            },
        };

        world.gateway.inject(late());
        let failed = plan_account_edits(
            &desk,
            vec![ConfigEdit::RemoveAccount(work()?)],
            &CancellationToken::new(),
        )
        .await?
        .apply(
            &Gateways::single(world.session.clone()),
            &CancellationToken::new(),
        )
        .await;
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(store.load().await?.account(&work()?), Some(&account));
        let record = world.gateway.provider(&provider()?).ok_or("no provider")?;
        assert_eq!(record.refresh_token, FIRST_REFRESH);

        let name = GatewayName::parse("fake-gateway")?;
        let connector =
            ScriptedConnector::new().gateway(Arc::<FakeGateway>::clone(&world.gateway), Vec::new());
        let cancel = CancellationToken::new();
        let GatewayRemoval::Online(plan) = plan_gateway_removal(&desk, &name, &cancel).await?
        else {
            return Err("a login account needs the gateway".into());
        };
        world.gateway.inject(late());
        let failed = plan.apply(&connector, &cancel).await;
        assert!(failed.is_err(), "{failed:?}");
        assert!(store.load().await?.gateway(&name).is_some());
        let record = world.gateway.provider(&provider()?).ok_or("no provider")?;
        assert_eq!(record.refresh_token, FIRST_REFRESH);
        Ok(())
    })
    .await
}

async fn zai_account(world: &World, name: &str) -> Result<Account, Box<dyn std::error::Error>> {
    let path = HostPath::parse(&world.home().as_path().join(format!("{name}.key")))?;
    world
        .fs
        .write_new(&path, b"ZAI-FIXTURE-KEY", jackin_core::FileMode(0o600))
        .await?;
    Ok(Account::new(
        AccountName::parse(name)?,
        jackin_core::Provider::Zai,
        CredentialSource::File { path },
    )?)
}

fn zai_providers(account: &Account) -> [ProviderName; 2] {
    [jackin_core::Agent::Omp, jackin_core::Agent::Codex]
        .map(|agent| ProviderName::for_account(account.name(), agent))
}

async fn sync_zai_pair(world: &World, account: &Account) -> TestResult {
    for agent in [jackin_core::Agent::Omp, jackin_core::Agent::Codex] {
        world
            .session
            .sync_account(account, agent, &CancellationToken::new())
            .await?;
    }
    Ok(())
}

async fn zai_rollback_fixture() -> Result<
    (
        World,
        Account,
        Arc<MemFs>,
        ConfigStore,
        Vec<ProviderName>,
        Vec<jackin_testkit::ProviderRecord>,
    ),
    Box<dyn std::error::Error>,
> {
    let world = registered().await?;
    let account = zai_account(&world, "work").await?;
    world
        .config
        .edit(
            vec![ConfigEdit::AddAccount(account.clone())],
            &CancellationToken::new(),
        )
        .await?;
    sync_zai_pair(&world, &account).await?;
    let (fs, store) = failing_store(&world).await?;
    store
        .edit(
            vec![ConfigEdit::AddAccount(account.clone())],
            &CancellationToken::new(),
        )
        .await?;
    let names = zai_providers(&account).to_vec();
    let records = names
        .iter()
        .map(|name| {
            world
                .gateway
                .provider(name)
                .ok_or_else(|| "missing original provider".into())
        })
        .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
    Ok((world, account, fs, store, names, records))
}

fn assert_zai_restored(
    world: &World,
    account: &Account,
    names: &[ProviderName],
    records: &[jackin_testkit::ProviderRecord],
) -> TestResult {
    for (name, original) in names.iter().zip(records) {
        assert_eq!(world.gateway.provider(name).as_ref(), Some(original));
    }
    let absent = ProviderName::for_account(account.name(), jackin_core::Agent::ClaudeCode);
    assert!(world.gateway.provider(&absent).is_none());
    Ok(())
}

const PARTIAL_DELETE: &str = "the first provider delete landed before its response failed";

async fn fail_first_zai_delete(world: &World, account: &Account) -> TestResult {
    let CredentialSource::File { path } = account.credential() else {
        return Err("the fixture needs a key file".into());
    };
    world.fs.remove_file(path).await?;
    world
        .fs
        .write_new(
            path,
            b"ZAI-ROTATED-FIXTURE-KEY",
            jackin_core::FileMode(0o600),
        )
        .await?;
    world.gateway.inject(Fault::DeleteProviderFailsAfterWrite {
        error: GatewayError::FailedPrecondition {
            message: PARTIAL_DELETE.to_owned(),
        },
    });
    Ok(())
}

fn assert_partial_zai_delete_rolled_back(
    world: &World,
    account: &Account,
    names: &[ProviderName],
    records: &[jackin_testkit::ProviderRecord],
    failed: Result<Config, AccountEditError>,
) -> TestResult {
    assert!(
        matches!(
            &failed,
            Err(AccountEditError::OnGateway {
                source: GatewayError::FailedPrecondition { message },
                ..
            }) if message == PARTIAL_DELETE
        ),
        "{failed:?}"
    );
    let [omp, codex] = names else {
        return Err("the fixture needs Omp and Codex providers".into());
    };
    let [_, original_codex] = records else {
        return Err("the fixture needs Omp and Codex provider records".into());
    };
    assert!(world.gateway.provider(omp).is_some(), "{omp} was lost");
    assert_eq!(
        world.gateway.provider(codex).as_ref(),
        Some(original_codex),
        "{codex} was changed although its delete was never attempted"
    );
    let absent = ProviderName::for_account(account.name(), jackin_core::Agent::ClaudeCode);
    assert!(world.gateway.provider(&absent).is_none());
    Ok(())
}

#[tokio::test]
async fn a_partial_account_delete_preserves_the_unattempted_provider() -> TestResult {
    guard(async {
        let (world, account, _fs, store, names, records) = zai_rollback_fixture().await?;
        let before = store.load().await?;
        let desk = world.desk_over(store.clone());
        let cancel = CancellationToken::new();
        let plan =
            plan_account_edits(&desk, vec![ConfigEdit::RemoveAccount(work()?)], &cancel).await?;
        fail_first_zai_delete(&world, &account).await?;
        let failed = plan
            .apply(&Gateways::single(world.session.clone()), &cancel)
            .await;
        assert_eq!(store.load().await?, before);
        assert_partial_zai_delete_rolled_back(&world, &account, &names, &records, failed)
    })
    .await
}

#[tokio::test]
async fn a_partial_gateway_delete_preserves_the_unattempted_provider() -> TestResult {
    guard(async {
        let (world, account, _fs, store, names, records) = zai_rollback_fixture().await?;
        let before = store.load().await?;
        let name = GatewayName::parse("fake-gateway")?;
        let connector =
            ScriptedConnector::new().gateway(Arc::<FakeGateway>::clone(&world.gateway), Vec::new());
        let cancel = CancellationToken::new();
        let desk = world.desk_over(store.clone());
        let GatewayRemoval::Online(plan) = plan_gateway_removal(&desk, &name, &cancel).await?
        else {
            return Err("the Z.AI account needs the gateway".into());
        };
        fail_first_zai_delete(&world, &account).await?;
        let failed = plan.apply(&connector, &cancel).await;
        assert_eq!(store.load().await?, before);
        assert_partial_zai_delete_rolled_back(&world, &account, &names, &records, failed)
    })
    .await
}

#[tokio::test]
async fn a_failed_config_write_after_account_removal_restores_every_original_zai_provider()
-> TestResult {
    guard(async {
        let (world, account, fs, store, names, records) = zai_rollback_fixture().await?;
        let before = store.load().await?;
        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);
        let failed = plan_account_edits(
            &world.desk_over(store.clone()),
            vec![ConfigEdit::RemoveAccount(work()?)],
            &CancellationToken::new(),
        )
        .await?
        .apply(
            &Gateways::single(world.session.clone()),
            &CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert_eq!(store.load().await?, before);
        assert_zai_restored(&world, &account, &names, &records)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_config_write_after_gateway_removal_restores_every_original_zai_provider()
-> TestResult {
    guard(async {
        let (world, account, fs, store, names, records) = zai_rollback_fixture().await?;
        let before = store.load().await?;
        let name = GatewayName::parse("fake-gateway")?;
        let connector =
            ScriptedConnector::new().gateway(Arc::<FakeGateway>::clone(&world.gateway), Vec::new());
        let cancel = CancellationToken::new();
        let GatewayRemoval::Online(plan) =
            plan_gateway_removal(&world.desk_over(store.clone()), &name, &cancel).await?
        else {
            return Err("the Z.AI account needs the gateway".into());
        };
        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);
        let failed = plan.apply(&connector, &cancel).await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert_eq!(store.load().await?, before);
        assert_zai_restored(&world, &account, &names, &records)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn exact_undo_removes_only_the_codex_provider_created_by_the_failed_account_edit()
-> TestResult {
    guard(async {
        let world = registered().await?;
        let account = zai_account(&world, "work").await?;
        let other = Account::new(
            AccountName::parse("other")?,
            jackin_core::Provider::Zai,
            account.credential().clone(),
        )?;
        world
            .config
            .edit(
                vec![
                    ConfigEdit::AddAccount(account.clone()),
                    ConfigEdit::AddAccount(other.clone()),
                ],
                &CancellationToken::new(),
            )
            .await?;
        world
            .session
            .sync_account(&account, jackin_core::Agent::Omp, &CancellationToken::new())
            .await?;
        world
            .session
            .sync_account(&other, jackin_core::Agent::Omp, &CancellationToken::new())
            .await?;
        let omp = ProviderName::for_account(account.name(), jackin_core::Agent::Omp);
        let codex = ProviderName::for_account(account.name(), jackin_core::Agent::Codex);
        let other_provider = ProviderName::for_account(other.name(), jackin_core::Agent::Omp);
        let original_omp = world.gateway.provider(&omp);
        let original_other = world.gateway.provider(&other_provider);
        let (fs, store) = failing_store(&world).await?;
        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);
        let failed = jackin_session::plan_account_edits_for_agent(
            &world.desk_over(store.clone()),
            vec![ConfigEdit::AddAccount(account.clone())],
            jackin_core::Agent::Codex,
            &CancellationToken::new(),
        )
        .await?
        .apply(
            &Gateways::single(world.session.clone()),
            &CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert!(store.load().await?.account(account.name()).is_none());
        assert!(world.gateway.provider(&codex).is_none());
        assert_eq!(world.gateway.provider(&omp), original_omp);
        assert_eq!(world.gateway.provider(&other_provider), original_other);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_config_write_after_a_login_became_a_key_restores_the_login_provider_and_keeps_the_held_key_provider()
-> TestResult {
    guard(async {
        let world = registered().await?;
        let home = Home::new(&login_json()).await?;
        let account = codex_account(&home.path, super::support::ACCOUNT_ID)?;
        world
            .config
            .edit(
                vec![ConfigEdit::AddAccount(account.clone())],
                &CancellationToken::new(),
            )
            .await?;
        world
            .session
            .sync_account(
                &account,
                jackin_core::Agent::Codex,
                &CancellationToken::new(),
            )
            .await?;
        let held_key = Account::new(
            account.name().clone(),
            jackin_core::Provider::Codex,
            CredentialSource::File {
                path: HostPath::parse(&world.home().as_path().join("held.key"))?,
            },
        )?;
        world
            .fs
            .write_new(
                &HostPath::parse(&world.home().as_path().join("held.key"))?,
                b"HELD-KEY",
                jackin_core::FileMode(0o600),
            )
            .await?;
        let swap = |credential: CredentialSource| async {
            let cancel = CancellationToken::new();
            world
                .config
                .edit(
                    vec![ConfigEdit::SetAccountCredential {
                        account: account.name().clone(),
                        credential,
                    }],
                    &cancel,
                )
                .await
        };
        swap(held_key.credential().clone()).await?;
        world
            .session
            .sync_account(
                &held_key,
                jackin_core::Agent::Omp,
                &CancellationToken::new(),
            )
            .await?;
        swap(account.credential().clone()).await?;
        let login_name = ProviderName::for_account(account.name(), jackin_core::Agent::Codex);
        let key_name = ProviderName::for_account(account.name(), jackin_core::Agent::Omp);
        let login_record = world
            .gateway
            .provider(&login_name)
            .ok_or("no login provider")?;

        let (fs, store) = failing_store(&world).await?;
        store
            .edit(
                vec![ConfigEdit::AddAccount(account.clone())],
                &CancellationToken::new(),
            )
            .await?;
        let before = store.load().await?;
        fs.fail_at(FsOp::Rename, 1, io_failure("/config/jackin/config.toml")?);
        let failed = plan_account_edits(
            &world.desk_over(store.clone()),
            vec![ConfigEdit::SetAccountCredential {
                account: account.name().clone(),
                credential: held_key.credential().clone(),
            }],
            &CancellationToken::new(),
        )
        .await?
        .apply(
            &Gateways::single(world.session.clone()),
            &CancellationToken::new(),
        )
        .await;

        assert!(
            matches!(failed, Err(AccountEditError::Config(ConfigError::Fs(_)))),
            "{failed:?}"
        );
        assert_eq!(store.load().await?, before);
        assert_eq!(world.gateway.provider(&login_name), Some(login_record));
        assert!(world.gateway.provider(&key_name).is_some());
        Ok(())
    })
    .await
}
