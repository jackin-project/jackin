// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::sync::Arc;

use jackin::ExitClass;
use jackin_core::{CriticalWrite, Secret};
use jackin_testkit::{MemoryVault, TestResult, UsageServer, World, guard};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, Email, EmailSource, UsageProvider,
};
use jackin_usage::connected::KeyConnection;
use jackin_usage::dashboard::DashboardSettings;
use serde_json::{Value, json};
use uuid::Uuid;

use super::support::{Failure, Harness, Ran};

pub(super) const ALPHA: &str = "alpha-one@example-a.com";
pub(super) const BETA: &str = "beta-one@example-b.ai";
pub(super) const LONER: &str = "loner@example-c.org";

pub(super) struct Fleet {
    pub(super) world: World,
    pub(super) cli: Harness,
    pub(super) vault: Arc<MemoryVault>,
    pub(super) ids: BTreeMap<&'static str, Uuid>,
}

pub(super) fn key_of(email: &str) -> String {
    format!(
        "KEY-{}",
        email.split('@').next().unwrap_or(email).to_uppercase()
    )
}

impl Fleet {
    pub(super) fn new(server: Option<&UsageServer>) -> Result<Fleet, Failure> {
        let world = World::builder().build()?;
        let mut cli = Harness::new(&world);
        if let Some(server) = server {
            cli.usage_endpoints = server.endpoints();
        }
        let vault = Arc::new(MemoryVault::default());
        let shared = Arc::clone(&vault);
        let shared: Arc<dyn jackin_usage::accounts::CredentialVault> = shared;
        cli.usage_vault = shared;
        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let shared = Arc::clone(&vault);
        let stored: Arc<dyn jackin_usage::accounts::CredentialVault> = shared;
        let mut db = AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), stored)?;
        let mut ids = BTreeMap::new();
        for (name, email) in [("alpha", ALPHA), ("beta", BETA), ("loner", LONER)] {
            let secret = Secret::new(key_of(email));
            let parsed = Email::parse(email).ok_or("email")?;
            let id = db.add(
                &CriticalWrite::begin(),
                UsageProvider::OpenRouter,
                Some((&parsed, EmailSource::User)),
                "",
                &CandidateIdentity::api_key(&secret),
                &KeyConnection::OpenRouter.encode(&secret)?,
            )?;
            let version = db.version(id)?;
            db.put_snapshot(
                id,
                version,
                jackin_core::Clock::now(world.clock.as_ref()).0 - 86_400,
                &json!({"plan": "Seeded", "resources": {"session": {
                    "kind": "consumption", "unit": "percent", "limit": 100.0,
                    "used": 10.0, "window_seconds": 18_000
                }}}),
            )?;
            ids.insert(name, id);
        }
        drop(db);
        Ok(Fleet {
            world,
            cli,
            vault,
            ids,
        })
    }

    pub(super) async fn run_ok(&self, args: &[&str]) -> Result<Ran, Failure> {
        let ran = self.cli.run(args).await?;
        ran.ok()?;
        Ok(ran)
    }

    pub(super) async fn organize(&self) -> Result<(), Failure> {
        for args in [
            &["org", "create", "alpha"][..],
            &["org", "create", "beta"],
            &["org", "assign", "alpha", ALPHA],
            &["org", "assign", "beta", BETA],
        ] {
            self.run_ok(args).await?;
        }
        Ok(())
    }

    pub(super) fn conceal(&self) -> Result<(), Failure> {
        let root = self
            .cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let shared = Arc::clone(&self.vault);
        let stored: Arc<dyn jackin_usage::accounts::CredentialVault> = shared;
        AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), stored)?
            .set_dashboard_settings(&DashboardSettings {
                conceal_names: true,
                ..DashboardSettings::default()
            })?;
        Ok(())
    }
}

fn line_set(text: &str) -> Vec<&str> {
    text.lines().collect()
}

#[tokio::test]
async fn org_commands_create_assign_move_unassign_rename_and_remove() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.run_ok(&["org", "create", "alpha"]).await?;
        fleet.run_ok(&["org", "create", "beta"]).await?;
        let first = fleet
            .run_ok(&["org", "assign", "alpha", "ALPHA-One@Example-A.com"])
            .await?;
        assert!(first.stderr.is_empty(), "{}", first.stderr);
        fleet.run_ok(&["org", "assign", "beta", BETA]).await?;
        let moved = fleet.run_ok(&["org", "assign", "alpha", BETA]).await?;
        assert!(
            moved
                .stderr
                .contains(&format!("moved {BETA} from organization beta to alpha")),
            "{}",
            moved.stderr
        );
        fleet.run_ok(&["org", "assign", "beta", BETA]).await?;
        let listing = fleet.run_ok(&["org", "ls"]).await?;
        let lines = line_set(&listing.stdout);
        assert_eq!(
            lines[..5],
            [
                "alpha\t1 connection",
                &format!("  {ALPHA}\t1 connection"),
                "beta\t1 connection",
                &format!("  {BETA}\t1 connection"),
                "no organization\t1 connection",
            ]
        );
        assert!(lines[5].contains(LONER) && lines[5].contains(&fleet.ids["loner"].to_string()));
        assert_eq!(lines.len(), 6);

        let json = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        assert_eq!(json["schema"], 1);
        assert_eq!(json["organizations"][0]["name"], "alpha");
        assert_eq!(json["organizations"][0]["connections"], 1);
        assert_eq!(
            json["organizations"][0]["members"],
            json!([{"account": ALPHA, "kind": "email", "connections": 1}])
        );
        assert_eq!(json["organizations"][1]["name"], "beta");
        assert_eq!(json["unassigned"].as_array().map(Vec::len), Some(1));
        assert_eq!(json["unassigned"][0]["id"], fleet.ids["loner"].to_string());
        assert_eq!(json["unassigned"][0]["email"], LONER);

        let id = fleet.ids["loner"].to_string();
        fleet.run_ok(&["org", "assign", "alpha", &id]).await?;
        let by_id = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        assert_eq!(by_id["organizations"][0]["connections"], 2);
        assert_eq!(by_id["unassigned"], json!([]));
        assert_eq!(by_id["organizations"][0]["members"][1]["kind"], "account");

        fleet
            .run_ok(&["org", "unassign", "alpha", &id, ALPHA])
            .await?;
        let absent = fleet.run_ok(&["org", "unassign", "alpha", ALPHA]).await?;
        assert!(
            absent
                .stderr
                .contains(&format!("{ALPHA} was not assigned to organization alpha")),
            "{}",
            absent.stderr
        );
        let after = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        assert_eq!(after["organizations"][0]["members"], json!([]));
        assert_eq!(after["unassigned"].as_array().map(Vec::len), Some(2));

        fleet.run_ok(&["org", "rename", "alpha", "gamma"]).await?;
        let renamed = fleet.run_ok(&["org", "ls"]).await?;
        assert!(
            renamed.stdout.starts_with("beta\t")
                || renamed.stdout.contains("\ngamma\t")
                || renamed.stdout.starts_with("gamma\t")
        );
        assert!(!renamed.stdout.contains("alpha\t"), "{}", renamed.stdout);
        fleet.run_ok(&["org", "rm", "gamma"]).await?;
        fleet.run_ok(&["org", "rm", "beta"]).await?;
        let gone = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        assert_eq!(gone["organizations"], json!([]));
        assert_eq!(gone["unassigned"].as_array().map(Vec::len), Some(3));
        let usage = fleet.run_ok(&["usage", "--json"]).await?.value()?;
        assert_eq!(usage["accounts"].as_array().map(Vec::len), Some(3));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn org_ls_hides_names_of_unassigned_accounts_when_names_are_concealed() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.conceal()?;
        let listing = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        let rows = listing["unassigned"].as_array().ok_or("unassigned")?;
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(row["email"], Value::Null);
            assert!(
                row["label"]
                    .as_str()
                    .is_some_and(|l| l.starts_with("Account ")),
                "{row}"
            );
        }
        let text = fleet.run_ok(&["org", "ls"]).await?;
        assert!(!text.stdout.contains('@'), "{}", text.stdout);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unknown_organizations_in_edits_fail_like_other_config_commands() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        let reference = fleet.cli.run(&["workspace", "rm", "ghost"]).await?;
        assert_eq!(reference.exit, ExitClass::Failure);
        for args in [
            &["org", "rm", "ghost"][..],
            &["org", "rename", "ghost", "fresh"],
            &["org", "assign", "ghost", ALPHA],
            &["org", "unassign", "ghost", ALPHA],
        ] {
            let ran = fleet.cli.run(args).await?;
            assert_eq!(ran.exit, reference.exit, "{args:?}: {}", ran.stderr);
            assert!(ran.stderr.contains("ghost"), "{}", ran.stderr);
        }
        fleet.run_ok(&["org", "create", "alpha"]).await?;
        let duplicate = fleet.cli.run(&["org", "create", "alpha"]).await?;
        assert_eq!(duplicate.exit, ExitClass::Failure);
        fleet.run_ok(&["org", "create", "beta"]).await?;
        let onto = fleet.cli.run(&["org", "rename", "alpha", "beta"]).await?;
        assert_eq!(onto.exit, ExitClass::Failure);
        for args in [
            &["org", "assign", "alpha", "not-an-account"][..],
            &["org", "create", "bad name"],
            &["org", "assign", "alpha"],
        ] {
            let ran = fleet.cli.run(args).await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{args:?}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn usage_and_org_ls_work_without_a_config_file() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        assert!(!fleet.cli.config_path.as_path().exists());
        let usage = fleet.run_ok(&["usage", "--json"]).await?.value()?;
        assert_eq!(usage["accounts"].as_array().map(Vec::len), Some(3));
        assert!(usage.get("organization").is_none());
        let listing = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        assert_eq!(listing["organizations"], json!([]));
        assert!(!fleet.cli.config_path.as_path().exists());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_bad_org_flag_exits_2_with_a_message_that_helps() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        let none = fleet.cli.run(&["usage", "--org", "alpha"]).await?;
        assert_eq!(none.exit, ExitClass::Usage);
        assert!(
            none.stderr.contains("unknown organization alpha"),
            "{}",
            none.stderr
        );
        assert!(none.stderr.contains("jackin org create"), "{}", none.stderr);
        fleet.organize().await?;
        fleet.run_ok(&["org", "create", "empty"]).await?;
        for args in [
            &["usage", "--org", "nope"][..],
            &["usage", "snapshot", "--org", "nope", "--json"],
            &["usage", "providers", "--org", "nope"],
            &["usage", "share", "--org", "nope"],
            &["usage", "refresh", "--org", "nope"],
        ] {
            let ran = fleet.cli.run(args).await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{args:?}");
            assert!(
                ran.stderr.contains("unknown organization nope")
                    && ran
                        .stderr
                        .contains("known organizations: alpha, beta, empty"),
                "{}",
                ran.stderr
            );
        }
        for args in [
            &["usage", "--org", "empty"][..],
            &["usage", "--org", "empty", "--json"],
            &["usage", "snapshot", "--org", "empty"],
            &["usage", "details", "--org", "empty", "--json"],
            &["usage", "plan", "--org", "empty"],
            &["usage", "providers", "--org", "empty"],
            &["usage", "share", "--org", "empty"],
            &["usage", "refresh", "--org", "empty"],
            &["usage", "refresh", "--org", "empty", "--json"],
            &[
                "usage",
                "--org",
                "alpha",
                "snapshot",
                "--account",
                &fleet.ids["beta"].to_string(),
            ],
        ] {
            let ran = fleet.cli.run(args).await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{args:?}: {}", ran.stderr);
            assert!(
                ran.stderr.contains("no matching usage account"),
                "{args:?}: {}",
                ran.stderr
            );
        }
        let conflict = fleet
            .cli
            .run(&["usage", "--org", "alpha", "snapshot", "--org", "beta"])
            .await?;
        assert_eq!(conflict.exit, ExitClass::Usage);
        assert!(conflict.stderr.contains("alpha") && conflict.stderr.contains("beta"));
        let same = fleet
            .cli
            .run(&["usage", "--org", "alpha", "snapshot", "--org", "alpha"])
            .await?;
        same.ok()?;
        for args in [
            &["usage", "--org", "alpha", "proxy"][..],
            &["usage", "--org", "alpha", "host"],
            &["usage", "--org", "alpha", "local"],
        ] {
            let ran = fleet.cli.run(args).await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{args:?}");
            assert!(
                ran.stderr.contains("--org does not apply"),
                "{}",
                ran.stderr
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn org_ls_conceals_member_emails_of_configured_organizations() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.organize().await?;
        fleet.conceal()?;
        let text = fleet.run_ok(&["org", "ls"]).await?;
        assert!(!text.stdout.contains('@'), "{}", text.stdout);
        assert!(
            text.stdout.contains("Email 1") && text.stdout.contains("Email 2"),
            "{}",
            text.stdout
        );
        let json = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        assert!(!json.to_string().contains('@'), "{json}");
        assert_eq!(json["organizations"][0]["members"][0]["kind"], "email");
        assert_eq!(json["organizations"][0]["members"][0]["connections"], 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn assigning_an_email_names_a_connection_that_stays_pinned_elsewhere() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.run_ok(&["org", "create", "alpha"]).await?;
        fleet.run_ok(&["org", "create", "beta"]).await?;
        let id = fleet.ids["alpha"].to_string();
        fleet.run_ok(&["org", "assign", "beta", &id]).await?;
        let ran = fleet.run_ok(&["org", "assign", "alpha", ALPHA]).await?;
        assert!(
            ran.stderr.contains(&id) && ran.stderr.contains("stays in organization beta"),
            "{}",
            ran.stderr
        );
        let listing = fleet.run_ok(&["org", "ls", "--json"]).await?.value()?;
        assert_eq!(listing["organizations"][0]["connections"], 0);
        assert_eq!(listing["organizations"][1]["connections"], 1);
        let quiet = fleet.run_ok(&["org", "assign", "alpha", BETA]).await?;
        assert!(!quiet.stderr.contains("stays in"), "{}", quiet.stderr);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn naming_a_member_twice_reports_its_move_once() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.run_ok(&["org", "create", "alpha"]).await?;
        fleet.run_ok(&["org", "create", "beta"]).await?;
        fleet.run_ok(&["org", "assign", "alpha", ALPHA]).await?;
        let ran = fleet
            .run_ok(&["org", "assign", "beta", ALPHA, &ALPHA.to_uppercase(), ALPHA])
            .await?;
        assert_eq!(ran.stderr.matches("moved").count(), 1, "{}", ran.stderr);
        let gone = fleet
            .run_ok(&["org", "unassign", "beta", BETA, BETA, &BETA.to_uppercase()])
            .await?;
        assert_eq!(
            gone.stderr.matches("was not assigned").count(),
            1,
            "{}",
            gone.stderr
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn account_usage_ls_takes_an_organization() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.organize().await?;
        let rows = fleet
            .run_ok(&["account", "usage", "ls", "--org", "alpha", "--json"])
            .await?
            .value()?;
        let emails: Vec<&str> = rows
            .as_array()
            .ok_or("rows")?
            .iter()
            .filter_map(|row| row["email"].as_str())
            .collect();
        assert_eq!(emails, [ALPHA]);
        let text = fleet
            .run_ok(&["account", "usage", "ls", "--org", "alpha"])
            .await?;
        assert!(
            text.stdout.contains(ALPHA)
                && !text.stdout.contains("beta")
                && !text.stdout.contains("loner"),
            "{}",
            text.stdout
        );
        let all = fleet
            .run_ok(&["account", "usage", "ls", "--json"])
            .await?
            .value()?;
        assert_eq!(all.as_array().map(Vec::len), Some(3));
        fleet.run_ok(&["org", "create", "empty"]).await?;
        let none = fleet
            .cli
            .run(&["account", "usage", "ls", "--org", "empty"])
            .await?;
        assert_eq!(none.exit, ExitClass::Usage);
        let unknown = fleet
            .cli
            .run(&["account", "usage", "ls", "--org", "nope"])
            .await?;
        assert_eq!(unknown.exit, ExitClass::Usage);
        assert!(
            unknown
                .stderr
                .contains("known organizations: alpha, beta, empty"),
            "{}",
            unknown.stderr
        );
        Ok(())
    })
    .await
}
