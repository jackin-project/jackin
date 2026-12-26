// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jackin::ExitClass;
use jackin_core::{Clock, CriticalWrite, SecretBytes};
use jackin_testkit::{MemoryVault, TestResult, World, guard};
use jackin_usage::accounts::{
    AccountPreferences, AccountRegistry, CandidateIdentity, CredentialVault, DATABASE_PATH, Email,
    EmailSource, UsageProvider,
};
use jackin_usage::dashboard::DashboardSettings;
use serde_json::{Value, json};
use uuid::Uuid;

use super::support::{Failure, Harness, Ran};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;
const ANNOUNCED: i64 = 1_797_658_860;
const T: i64 = 1_797_724_800;
const TUESDAY: i64 = 1_797_930_000;
const NOTE: &str = "Reset landing tomorrow by 4pm";
const URL: &str = "https://status.example.com/posts/1";

pub(super) struct Desk {
    pub(super) world: World,
    pub(super) cli: Harness,
    vault: Arc<dyn CredentialVault>,
    database: PathBuf,
}

pub(super) fn weekly(used: f64, resets_at: i64) -> Value {
    json!({"plan": "Pro", "resources": {"weekly": {"kind": "consumption", "unit": "percent",
        "limit": 100.0, "used": used, "resets_at": resets_at, "window_seconds": 7 * DAY}}})
}

impl Desk {
    pub(super) fn at(now: i64) -> Result<Desk, Failure> {
        let world = World::builder().build()?;
        world
            .clock
            .advance(Duration::from_secs((now - world.clock.now().0).try_into()?));
        let vault: Arc<dyn CredentialVault> = Arc::new(MemoryVault::default());
        let mut cli = Harness::new(&world);
        cli.usage_vault = Arc::clone(&vault);
        let database = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join(DATABASE_PATH);
        Ok(Desk {
            world,
            cli,
            vault,
            database,
        })
    }

    fn announced() -> Result<Desk, Failure> {
        let desk = Desk::at(ANNOUNCED)?;
        for (email, used) in [("one", 1.0), ("two", 3.0), ("three", 42.0)] {
            desk.connect(UsageProvider::ChatGpt, email, &weekly(used, TUESDAY))?;
        }
        desk.connect(
            UsageProvider::Claude,
            "claude",
            &weekly(30.0, ANNOUNCED + 4 * DAY),
        )?;
        Ok(desk)
    }

    pub(super) fn db(&self) -> Result<AccountRegistry, Failure> {
        Ok(AccountRegistry::with_vault(
            &self.database,
            Arc::clone(&self.vault),
        )?)
    }

    pub(super) fn connect(
        &self,
        provider: UsageProvider,
        name: &str,
        reading: &Value,
    ) -> Result<Uuid, Failure> {
        let email = Email::parse(&format!("{name}@example.com")).ok_or("email")?;
        Ok(self.db()?.add_with_snapshot(
            &CriticalWrite::begin(),
            provider,
            Some((&email, EmailSource::User)),
            "",
            &CandidateIdentity::OAuth(Some(name.to_owned())),
            &SecretBytes::new(vec![1]),
            (self.world.clock.now().0, reading),
        )?)
    }

    pub(super) async fn run(&self, args: &[&str]) -> Result<Ran, Failure> {
        let ran = self.cli.run(args).await?;
        ran.ok().map_err(|error| format!("{args:?}: {error}"))?;
        Ok(ran)
    }

    async fn hint(&self, args: &[&str]) -> Result<Ran, Failure> {
        let mut all = vec!["usage", "hint", "add"];
        all.extend(args);
        self.cli.run(&all).await
    }

    fn config(&self) -> Result<Option<String>, Failure> {
        match std::fs::read_to_string(self.cli.config_path.as_path()) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

fn leaders(report: &Value) -> Vec<(String, i64, i64)> {
    report["spend_priority"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            (
                row["account"].as_str().unwrap_or_default().to_owned(),
                row["rank"].as_i64().unwrap_or_default(),
                row["deadline_at"].as_i64().unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_hint_given_in_the_announced_zone_puts_the_accounts_first() -> TestResult {
    guard(async {
        let desk = Desk::announced()?;
        let added = desk
            .hint(&[
                "codex",
                "--by",
                "2026-12-19 16:00",
                "--tz",
                "America/Los_Angeles",
            ])
            .await?;
        added.ok()?;
        assert!(
            added.stdout.contains("given in America/Los_Angeles"),
            "{}",
            added.stdout
        );
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let rows = leaders(&report);
        let first = |name: &str| (format!("{name}@example.com"), 1, T);
        assert_eq!(rows[..3], [first("one"), first("two"), first("three")]);
        assert_eq!(rows[3].0, "claude@example.com");
        assert!(rows[3].1 > 1, "{rows:?}");
        let mark = &report["spend_priority"][0]["expected_reset"];
        assert_eq!(mark["provider_resets_at"], TUESDAY);
        assert_eq!(mark["form"], "by");
        assert_eq!(mark["kind"], "unknown");
        assert!(report["spend_priority"][3].get("expected_reset").is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_recorded_hint_is_exported_with_all_its_facts() -> TestResult {
    guard(async {
        let desk = Desk::announced()?;
        let added = desk
            .hint(&[
                "codex",
                "--by",
                "2026-12-19 16:00",
                "--tz",
                "America/Los_Angeles",
                "--kind",
                "refill",
                "--note",
                NOTE,
                "--url",
                URL,
                "--json",
            ])
            .await?;
        added.ok()?;
        let hint = added.value()?;
        assert_eq!(hint["zone"], "America/Los_Angeles");
        assert_eq!(hint["note"], NOTE);
        assert_eq!(hint["url"], URL);
        assert_eq!(hint["created_at"], ANNOUNCED);
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let mark = &report["spend_priority"][0]["expected_reset"];
        assert_eq!(mark["kind"], "refill");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn times_are_exact_or_refused_without_a_trace() -> TestResult {
    guard(async {
        let zone = "America/New_York";
        for (args, at, until) in [
            (&["--at", "2026-12-19T16:00:00-08:00"][..], T, None),
            (&["--at", "2026-12-19 19:00", "--tz", zone], T, None),
            (
                &["--at", "2026-12-19T19:00:00-05:00", "--tz", zone],
                T,
                None,
            ),
            (
                &["--at", "2027-03-15 02:30", "--tz", zone],
                1_805_092_200,
                None,
            ),
            (
                &[
                    "--between",
                    "2026-12-18 00:00",
                    "2026-12-20 00:00",
                    "--tz",
                    "UTC",
                ],
                T - 2 * DAY,
                Some(T),
            ),
        ] {
            let desk = Desk::announced()?;
            let mut all = vec!["codex", "--json"];
            all.extend(args);
            let ran = desk.hint(&all).await?;
            ran.ok().map_err(|error| format!("{args:?}: {error}"))?;
            let hint = ran.value()?;
            assert_eq!(hint["at"], at, "{args:?}");
            assert_eq!(hint["form"], args[0].trim_start_matches("--"));
            assert_eq!(hint["kind"], "unknown");
            assert_eq!(hint.get("until").and_then(Value::as_i64), until, "{args:?}");
        }

        let desk = Desk::announced()?;
        for (form, kind) in [("--by", "refill"), ("--around", "credit")] {
            let hint = desk
                .hint(&[
                    "codex",
                    form,
                    "2026-12-20 00:00",
                    "--tz",
                    "UTC",
                    "--kind",
                    kind,
                    "--json",
                ])
                .await?
                .value()?;
            assert_eq!(hint["form"], form.trim_start_matches("--"));
            assert_eq!(hint["kind"], kind);
        }
        let config = desk.config()?;
        assert!(config.is_some());
        for (args, reason) in [
            (
                &["--at", "2027-03-14 02:30", "--tz", zone][..],
                "does not exist",
            ),
            (&["--at", "2027-11-07 01:30", "--tz", zone], "happens twice"),
            (
                &["--at", "2026-12-19T19:00:00-08:00", "--tz", zone],
                "is not the offset of",
            ),
            (
                &["--at", "2026-12-19 16:00", "--tz", "PST"],
                "unknown time zone",
            ),
            (&["--at", "2026-12-19", "--tz", zone], "no time of day"),
            (&["--at", "2026-12-19 16:00"], "has no time zone"),
            (&["--at", "2026-12-17T00:00:00Z"], "already passed"),
            (
                &[
                    "--between",
                    "2026-12-20 00:00",
                    "2026-12-20 00:00",
                    "--tz",
                    "UTC",
                ],
                "must be before",
            ),
        ] {
            let mut all = vec!["codex"];
            all.extend(args);
            let ran = desk.hint(&all).await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{args:?}");
            assert!(ran.stderr.contains(reason), "{args:?}: {}", ran.stderr);
            assert_eq!(desk.config()?, config, "{args:?}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_hint_covers_the_accounts_connected_when_it_was_added() -> TestResult {
    guard(async {
        let when = ["--by", "2026-12-20T00:00:00Z", "--json"];
        let desk = Desk::announced()?;
        let two = desk
            .db()?
            .list()?
            .into_iter()
            .find(|account| account.email_str() == Some("two@example.com"))
            .ok_or("account two")?
            .id
            .to_string();
        for (chosen, expected) in [
            (&[][..], &["one", "two", "three"][..]),
            (&["--account", "one@example.com"], &["one"]),
            (&["--account", &two], &["two"]),
        ] {
            let mut args = vec!["codex"];
            args.extend(when);
            args.extend(chosen);
            let ran = desk.hint(&args).await?;
            ran.ok()?;
            let expected: Vec<String> = expected
                .iter()
                .map(|name| format!("{name}@example.com"))
                .collect();
            assert_eq!(ran.value()?["accounts"], json!(expected), "{chosen:?}");
        }
        desk.connect(UsageProvider::ChatGpt, "later", &weekly(5.0, TUESDAY))?;
        let rows = leaders(&desk.run(&["usage", "--json"]).await?.value()?);
        let deadline = |name: &str| {
            rows.iter()
                .find(|row| row.0 == format!("{name}@example.com"))
                .map(|row| row.2)
        };
        assert_eq!(deadline("three"), Some(T));
        assert_eq!(deadline("later"), Some(TUESDAY));

        let config = desk.config()?;
        for (args, reason) in [
            (
                &["codex", "--account", "nobody@example.com"][..],
                "is not a connected",
            ),
            (
                &["codex", "--account", "claude@example.com"],
                "is not a connected",
            ),
            (&["openai"], "did you mean codex"),
            (&["openai-platform"], "did you mean codex"),
            (&["nothing"], "unknown usage provider nothing"),
            (&["grok"], "account is connected"),
        ] {
            let mut all = args.to_vec();
            all.extend(when);
            let ran = desk.hint(&all).await?;
            assert_eq!(ran.exit, ExitClass::Usage, "{args:?}");
            assert!(ran.stderr.contains(reason), "{args:?}: {}", ran.stderr);
        }
        assert_eq!(desk.config()?, config);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn removing_a_hint_brings_the_old_output_back() -> TestResult {
    guard(async {
        let desk = Desk::announced()?;
        let outputs = async || -> Result<Vec<String>, Failure> {
            let mut all = Vec::new();
            for args in [
                &["usage"][..],
                &["usage", "--json"],
                &["usage", "plan", "--json"],
                &["usage", "details", "--json"],
            ] {
                all.push(desk.run(args).await?.stdout);
            }
            Ok(all)
        };
        let before = outputs().await?;
        let added = desk
            .hint(&[
                "codex",
                "--by",
                "2026-12-20T00:00:00Z",
                "--note",
                NOTE,
                "--url",
                URL,
                "--json",
            ])
            .await?;
        added.ok()?;
        let added = added.value()?;
        let id = added["id"].as_str().ok_or("id")?;

        let with_hint = outputs().await?;
        assert!(with_hint[0].contains(NOTE) && with_hint[0].contains(URL));
        for text in &with_hint[1..] {
            let report: Value = serde_json::from_str(text)?;
            assert_eq!(report["expected_resets"], json!([added]));
        }
        let listed = desk
            .run(&["usage", "hint", "ls", "--json"])
            .await?
            .value()?;
        assert_eq!(listed, json!({"schema": 1, "hints": [added]}));
        let text = desk.run(&["usage", "hint", "ls"]).await?.stdout;
        for shown in [
            id,
            NOTE,
            URL,
            "one@example.com, two@example.com, three@example.com",
        ] {
            assert!(text.contains(shown), "{shown}\n{text}");
        }

        let removed = desk
            .run(&["usage", "hint", "rm", id, "--json"])
            .await?
            .value()?;
        assert_eq!(removed, json!({"schema": 1, "removed": id}));
        assert_eq!(outputs().await?, before);
        let listed = desk
            .run(&["usage", "hint", "ls", "--json"])
            .await?
            .value()?;
        assert_eq!(listed, json!({"schema": 1, "hints": []}));
        let again = desk.cli.run(&["usage", "hint", "rm", id]).await?;
        assert_ne!(again.exit, ExitClass::Ok);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_unreadable_hint_is_reported_and_the_usage_still_shown() -> TestResult {
    guard(async {
        let desk = Desk::announced()?;
        desk.run(&["org", "create", "alpha"]).await?;
        desk.run(&["org", "assign", "alpha", "one@example.com"])
            .await?;
        desk.run(&["usage", "--org", "alpha", "--json"]).await?;
        let config = desk.config()?.ok_or("no config")?;
        std::fs::write(
            desk.cli.config_path.as_path(),
            format!("{config}\n[hints.broken]\nprovider = \"codex\"\n"),
        )?;
        let shown = desk.run(&["usage", "--json"]).await?;
        assert!(
            shown.stderr.contains("reset hints are not applied"),
            "{}",
            shown.stderr
        );
        assert_eq!(shown.value()?["accounts"].as_array().map(Vec::len), Some(4));
        let scoped = desk.cli.run(&["usage", "--org", "alpha", "--json"]).await?;
        assert_ne!(scoped.exit, ExitClass::Ok);
        assert!(scoped.stderr.contains("broken"), "{}", scoped.stderr);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_account_without_a_plan_is_named_when_a_hint_is_added() -> TestResult {
    guard(async {
        let desk = Desk::announced()?;
        let mut unnamed = weekly(10.0, TUESDAY);
        unnamed["plan"] = Value::Null;
        desk.connect(UsageProvider::ChatGpt, "four", &unnamed)?;
        let by = ["codex", "--by", "2026-12-20T00:00:00Z"];
        let all = desk.hint(&by).await?;
        all.ok()?;
        let notice = all
            .stdout
            .lines()
            .find(|line| line.contains("No plan is known"))
            .ok_or("no notice")?;
        assert!(notice.contains("four@example.com"), "{notice}");
        assert!(!notice.contains("one@example.com"), "{notice}");
        let one = desk
            .hint(&[&by[..], &["--account", "one@example.com"]].concat())
            .await?;
        one.ok()?;
        assert!(!one.stdout.contains("No plan is known"), "{}", one.stdout);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn note_and_link_stay_private() -> TestResult {
    guard(async {
        let desk = Desk::announced()?;
        desk.hint(&[
            "codex",
            "--by",
            "2026-12-20T00:00:00Z",
            "--note",
            NOTE,
            "--url",
            URL,
        ])
        .await?
        .ok()?;
        let hidden = |text: &str| !text.contains(NOTE) && !text.contains(URL);
        let share = desk.run(&["usage", "share"]).await?.stdout;
        assert!(share.contains("codex"), "{share}");
        assert!(hidden(&share), "{share}");

        let commands = [
            &["usage"][..],
            &["usage", "--json"],
            &["usage", "details", "--json"],
            &["usage", "hint", "ls"],
            &["usage", "hint", "ls", "--json"],
        ];
        for args in commands {
            assert!(!hidden(&desk.run(args).await?.stdout), "{args:?}");
        }
        desk.db()?.set_dashboard_settings(&DashboardSettings {
            conceal_names: true,
            ..DashboardSettings::default()
        })?;
        for args in commands {
            let text = desk.run(args).await?.stdout;
            assert!(hidden(&text), "{args:?}: {text}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_account_with_a_hidden_week_still_takes_a_hint() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let mut reading = weekly(20.0, TUESDAY);
        reading["resources"]["credits"] =
            json!({"kind": "balance", "currency": "USD", "available": 5.0});
        let id = desk.connect(UsageProvider::ChatGpt, "one", &reading)?;
        let mut preferences = AccountPreferences::default();
        preferences.hidden.insert("weekly".to_owned());
        desk.db()?.set_preferences(id, &preferences)?;
        let added = desk
            .hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
            .await?;
        added.ok()?;

        let desk = Desk::at(ANNOUNCED)?;
        let credits = json!({"resources": {"credits":
            {"kind": "balance", "currency": "USD", "available": 5.0}}});
        desk.connect(UsageProvider::ChatGpt, "one", &credits)?;
        let refused = desk
            .hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
            .await?;
        assert_eq!(refused.exit, ExitClass::Usage);
        assert!(
            refused.stderr.contains("account is connected"),
            "{}",
            refused.stderr
        );
        Ok(())
    })
    .await
}
