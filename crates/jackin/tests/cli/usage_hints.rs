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
    EmailSource, FailureKind, UsageProvider,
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
async fn the_spend_first_summary_groups_active_hints_and_releases_the_reserve() -> TestResult {
    guard(async {
        let mut desk = Desk::at(ANNOUNCED)?;
        let reading = |used| {
            let mut value = weekly(used, TUESDAY);
            value["confirmed"] = json!({"plan": true, "saved_resets": true});
            value["resources"]["rateLimitResets"] =
                json!({"kind": "balance", "unit": "resets", "available": 0});
            value
        };
        let one = desk.connect(UsageProvider::ChatGpt, "one", &reading(31.0))?;
        let two = desk.connect(UsageProvider::ChatGpt, "two", &reading(70.0))?;
        let three = desk.connect(UsageProvider::ChatGpt, "three", &reading(22.0))?;
        desk.world.clock.advance(Duration::from_secs(60));
        desk.hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
            .await?
            .ok()?;

        let report = desk.run(&["usage", "--json"]).await?.value()?;
        assert_eq!(report["schema"], 4);
        let first = &report["spend_first"][0];
        assert_eq!(first["kind"], "use_announced_allowance", "{report}");
        assert_eq!(first["account_ids"], json!([one, three]));
        assert_eq!(first["until"], T);
        assert_eq!(first["target_used_percent"], 70);
        assert_eq!(report["spend_first"][1]["kind"], "hold_reserve");
        assert_eq!(report["spend_first"][1]["account_ids"], json!([two]));
        assert_eq!(report["spend_first"][1]["target_used_percent"], 70);

        desk.cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
        for columns in [100, 160] {
            let terminal = super::support::ScriptedTerminal::new(Vec::new())?
                .0
                .sized(columns)?;
            let ran = desk
                .cli
                .command(&["usage"])
                .terminal(terminal)
                .run()
                .await?;
            ran.ok()?;
            let (summary, _) = ran.stdout.split_once("Spend first (").ok_or("table")?;
            assert!(
                summary.contains("Now:") && summary.contains("one@example.com"),
                "{summary}"
            );
            assert!(
                summary.contains("Hold:") && summary.contains("two@example.com"),
                "{summary}"
            );
            assert!(summary.contains("30% reserve"), "{summary}");
            assert!(
                summary
                    .lines()
                    .all(|line| jackin_usage::view::text::width(line) <= usize::from(columns)),
                "{summary}"
            );
        }

        desk.world
            .clock
            .advance(Duration::from_secs(2 * HOUR.unsigned_abs()));
        let db = desk.db()?;
        db.put_snapshot(
            one,
            db.version(one)?,
            desk.world.clock.now().0,
            &reading(4.0),
        )?;
        db.put_snapshot(
            three,
            db.version(three)?,
            desk.world.clock.now().0,
            &reading(22.0),
        )?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        assert!(
            actions
                .iter()
                .any(|action| action["kind"] == "use_refilled_allowance"
                    && action["account_ids"] == json!([one])
                    && action["target_used_percent"] == 100),
            "{actions:?}"
        );
        let provider = actions
            .iter()
            .position(|action| {
                action["account_ids"] == json!([one])
                    && action["source"] == "observed_provider_refill"
            })
            .ok_or("provider refill action")?;
        let announced = actions
            .iter()
            .position(|action| {
                action["account_ids"] == json!([three])
                    && action["source"] == "announced_reset"
                    && action["kind"] == "use_announced_allowance"
            })
            .ok_or("announced refill action")?;
        assert!(provider < announced, "{actions:?}");
        assert!(
            actions
                .iter()
                .any(|action| action["kind"] == "verify_reading"
                    && action["account_ids"]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&json!(two)))),
            "{actions:?}"
        );

        desk.world.clock.advance(Duration::from_secs(
            (T + 1 - desk.world.clock.now().0).try_into()?,
        ));
        for (id, used) in [(two, 70.0), (three, 22.0)] {
            db.put_snapshot(
                id,
                db.version(id)?,
                desk.world.clock.now().0,
                &reading(used),
            )?;
        }
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        assert_eq!(report["expected_resets"][0]["status"], "unconfirmed");
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        assert!(
            actions.iter().any(|action| action["kind"] == "hold_reserve"
                && action["until"].is_null()
                && action["target_used_percent"] == 70
                && action["account_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.contains(&json!(two)))),
            "{actions:?}"
        );
        let hint = report["expected_resets"][0]["id"]
            .as_str()
            .ok_or("hint ID")?;
        assert!(
            actions
                .iter()
                .any(|action| action["kind"] == "use_announced_allowance"
                    && action["account_ids"] == json!([three])
                    && action["until"].is_null()
                    && action["target_used_percent"] == 70),
            "{actions:?}"
        );
        let plan = report["spend_plan"]
            .as_array()
            .ok_or("spend plans")?
            .iter()
            .find(|plan| plan["account_id"] == json!(three))
            .ok_or("open plan")?;
        let burn = &plan["phases"][0];
        assert_eq!(burn["kind"], "burn", "{plan}");
        assert_eq!(burn["ends_at"], TUESDAY, "{plan}");
        let hours = f64::from(i32::try_from(TUESDAY - desk.world.clock.now().0)?) / 3600.0;
        assert!(
            (burn["target_pct_per_hour"].as_f64().ok_or("burn rate")? - 48.0 / hours).abs() < 0.01,
            "{plan}"
        );
        let mut paid = reading(97.0);
        paid["resources"]["credits"] =
            json!({"kind": "balance", "unit": "credits", "available": 200});
        let paid_id = desk.connect(UsageProvider::ChatGpt, "paid", &paid)?;
        desk.run(&["usage", "hint", "rm", hint]).await?.ok()?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        assert!(
            actions
                .iter()
                .any(|action| action["kind"] == "paid_fallback"
                    && action["account_ids"] == json!([paid_id])),
            "{actions:?}"
        );
        assert!(
            actions
                .iter()
                .all(|action| action["source"] != "announced_reset"
                    && action["target_used_percent"] != 70),
            "{actions:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_spend_first_summary_names_both_expiring_claims_and_paid_fallback() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let first_end = ANNOUNCED + HOUR;
        let second_end = first_end + 26 * 60;
        for (name, at, credits) in [("first", first_end, 200), ("second", second_end, 0)] {
            let mut reading = weekly(97.0, TUESDAY);
            reading["resets"] =
                json!([{"kind": "full", "usable": true, "remaining": 1, "expiresAt": at}]);
            reading["resources"]["credits"] =
                json!({"kind": "balance", "unit": "credits", "available": credits});
            desk.connect(UsageProvider::ChatGpt, name, &reading)?;
        }
        let earlier = ANNOUNCED + 14 * HOUR;
        let mut reading = weekly(60.0, TUESDAY);
        reading["resets"] =
            json!([{"kind": "weekly", "id": "grant-a", "usable": true, "remaining": 1, "expiresAt": earlier}]);
        let earlier_id = desk.connect(UsageProvider::Claude, "earlier", &reading)?;
        assert!(earlier < T);
        desk.hint(&["claude", "--by", "2026-12-19T16:00:00-08:00"])
            .await?
            .ok()?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        let claims: Vec<_> = actions
            .iter()
            .filter(|action| action["kind"] == "claim_reset")
            .collect();
        assert_eq!(claims.len(), 3, "{actions:?}");
        for (account, at) in [
            ("first@example.com", first_end),
            ("second@example.com", second_end),
        ] {
            let action = claims
                .iter()
                .find(|action| action["accounts"] == json!([account]))
                .ok_or("saved claim for account")?;
            assert_eq!(action["accounts"], json!([account]));
            assert_eq!(action["until"], at);
            assert_eq!(action["target_used_percent"], 100);
            assert_eq!(action["used_percent"], 97.0);
        }
        let sure_first = claims
            .iter()
            .find(|action| action["account_ids"] == json!([earlier_id]))
            .ok_or("saved claim for earlier account")?;
        assert_eq!(sure_first["until"], earlier);
        assert_eq!(sure_first["target_used_percent"], 100);
        let keys = claims
            .iter()
            .map(|action| -> Result<_, Failure> {
                Ok((
                    action["start_by"].as_i64().ok_or("claim start")?,
                    action["until"].as_i64().ok_or("claim expiry")?,
                ))
            })
            .collect::<Result<Vec<_>, _>>()?;
        assert!(keys.windows(2).all(|pair| pair[0] <= pair[1]), "{keys:?}");
        assert!(
            keys.windows(2).any(|pair| pair[0].1 > pair[1].1),
            "{keys:?}"
        );
        let plan = report["spend_plan"]
            .as_array()
            .ok_or("plans")?
            .iter()
            .find(|plan| plan["account_id"] == json!(earlier_id))
            .ok_or("earlier plan")?;
        let phases = plan["phases"].as_array().ok_or("phases")?;
        assert_eq!(phases[0]["kind"], "burn", "{plan}");
        let required = phases[0]["target_pct_per_hour"]
            .as_f64()
            .ok_or("required pace")?;
        assert!((required - 40.0 / 14.0).abs() < 0.01, "{plan}");
        assert!(
            phases.iter().any(|phase| phase["kind"] == "redeem_reset"
                && phase["ends_at"] == earlier
                && !phase["reset_credits"].is_null()),
            "{plan}"
        );
        let paid: Vec<_> = actions
            .iter()
            .filter(|action| action["kind"] == "paid_fallback")
            .collect();
        assert_eq!(paid.len(), 1, "{actions:?}");
        assert_eq!(paid[0]["accounts"], json!(["first@example.com"]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_selectable_grants_can_enter_the_plan() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let expiry = ANNOUNCED + HOUR;
        let mut legacy = weekly(100.0, TUESDAY);
        legacy["resources"]["rateLimitResets"] = json!({
            "kind": "balance", "unit": "resets", "available": 1, "expires_at": [expiry]
        });
        let unverified = desk.connect(UsageProvider::ChatGpt, "legacy", &legacy)?;
        let mut rejected = vec![unverified];
        for (name, provider, grant) in [
            ("missing-kind", UsageProvider::ChatGpt, json!({})),
            ("spark", UsageProvider::ChatGpt, json!({"kind": "spark"})),
            (
                "opus",
                UsageProvider::Claude,
                json!({"kind": "opus", "id": "grant-a"}),
            ),
            (
                "missing-id",
                UsageProvider::Claude,
                json!({"kind": "weekly"}),
            ),
        ] {
            let mut reading = weekly(100.0, TUESDAY);
            reading["resets"] = json!([grant]);
            reading["resets"][0]["usable"] = json!(true);
            reading["resets"][0]["remaining"] = json!(1);
            reading["resets"][0]["expiresAt"] = json!(expiry);
            rejected.push(desk.connect(provider, name, &reading)?);
        }
        let mut control = weekly(100.0, TUESDAY);
        control["resets"] = json!([{
            "kind": "weekly", "id": "grant-a", "usable": true, "remaining": 1, "expiresAt": expiry
        }]);
        let valid = desk.connect(UsageProvider::Claude, "valid", &control)?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("summary")?;
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        for id in rejected {
            let related: Vec<_> = actions
                .iter()
                .filter(|action| action["account_ids"] == json!([id]))
                .collect();
            assert_eq!(related.len(), 1, "{related:?}");
            assert_eq!(related[0]["kind"], "verify_reset_scope", "{related:?}");
            assert_eq!(related[0]["until"], expiry);
            let phases: Vec<_> = plans
                .iter()
                .filter(|plan| plan["account_id"] == json!(id))
                .flat_map(|plan| plan["phases"].as_array().into_iter().flatten())
                .collect();
            assert!(
                phases.iter().any(|phase| phase["ends_at"] == expiry),
                "{phases:?}"
            );
            assert!(
                phases.iter().all(|phase| phase["kind"] == "hold"
                    && phase["reset_credits"].is_null()
                    && phase["target_pct_per_hour"].is_null()),
                "{phases:?}"
            );
        }
        assert!(
            actions
                .iter()
                .any(|action| action["account_ids"] == json!([valid])
                    && action["kind"] == "claim_reset"
                    && action["until"] == expiry),
            "{actions:?}"
        );
        assert!(
            plans.iter().any(|plan| plan["account_id"] == json!(valid)
                && plan["phases"][0]["kind"] == "redeem_reset"
                && plan["phases"][0]["reset_credits"][0]["count"] == 1),
            "{plans:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_summary_follows_the_leading_balance_on_its_route() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let expiry = ANNOUNCED + 2 * HOUR;
        let reading = |until| {
            let mut value = weekly(20.0, TUESDAY);
            value["resources"]["booster"] = json!({
                "kind": "balance", "unit": "credits", "available": 25, "expires_at": until
            });
            value
        };
        let stale = desk.connect(UsageProvider::ChatGpt, "stale", &reading(expiry))?;
        desk.world
            .clock
            .advance(Duration::from_secs(HOUR.unsigned_abs()));
        let due = desk.connect(UsageProvider::ChatGpt, "due", &reading(expiry))?;
        let conflict_expiry = ANNOUNCED + 26 * HOUR;
        let conflict = desk.connect(
            UsageProvider::ChatGpt,
            "conflict",
            &reading(conflict_expiry),
        )?;
        let later = desk.connect(UsageProvider::ChatGpt, "later", &reading(T + 3 * DAY))?;
        desk.hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
            .await?
            .ok()?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("summary")?;
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        let plan = |id| {
            plans
                .iter()
                .find(|plan| plan["account_id"] == json!(id))
                .ok_or("plan")
        };
        let first = &actions[0];
        assert_eq!(first["kind"], "use_balance", "{actions:?}");
        assert_eq!(first["account_ids"], json!([due]));
        assert_eq!(first["route"], "running_client");
        assert_eq!(first["route"], plan(due)?["route"]);
        assert_eq!(first["until"], expiry);
        assert_eq!(first["until"], plan(due)?["phases"][0]["ends_at"]);
        assert_eq!(plan(due)?["phases"][0]["kind"], "spend_balance");
        assert_eq!(first["start_by"], plan(due)?["start_by"]);
        let conflict_action = actions
            .iter()
            .find(|action| action["account_ids"] == json!([conflict]))
            .ok_or("conflicting balance action")?;
        let conflict_plan = plan(conflict)?;
        assert_eq!(conflict_action["kind"], "use_balance", "{actions:?}");
        assert_eq!(conflict_action["route"], "running_client");
        assert_eq!(conflict_action["route"], conflict_plan["route"]);
        assert_eq!(conflict_action["until"], conflict_expiry);
        assert_eq!(
            conflict_action["until"],
            conflict_plan["phases"][0]["ends_at"]
        );
        assert_eq!(conflict_action["start_by"], ANNOUNCED + 2 * HOUR);
        assert_eq!(conflict_action["start_by"], conflict_plan["start_by"]);
        assert_eq!(conflict_plan["phases"][0]["kind"], "spend_balance");
        assert_eq!(conflict_plan["phases"][1]["kind"], "hold");
        assert_eq!(conflict_plan["phases"][1]["ends_at"], T);
        assert!(conflict_plan["phases"][1]["target_pct_per_hour"].is_null());
        assert!(
            actions.iter().all(|action| !action["account_ids"]
                .as_array()
                .is_some_and(|ids| ids.contains(&json!(conflict)))
                || action["kind"] != "use_announced_allowance"),
            "{actions:?}"
        );
        assert_eq!(plan(later)?["phases"][0]["kind"], "burn");
        assert!(
            actions
                .iter()
                .any(|action| action["kind"] == "use_announced_allowance"
                    && action["account_ids"] == json!([later])),
            "{actions:?}"
        );
        assert!(
            actions
                .iter()
                .all(|action| action["account_ids"] != json!([later])
                    || action["kind"] != "use_balance"),
            "{actions:?}"
        );
        assert!(
            actions
                .iter()
                .any(|action| action["account_ids"] == json!([stale])
                    && action["kind"] == "verify_reading"
                    && action["until"] == expiry),
            "{actions:?}"
        );
        assert!(
            actions
                .iter()
                .all(|action| action["account_ids"] != json!([stale])
                    || action["kind"] == "verify_reading"),
            "{actions:?}"
        );
        let output = desk.run(&["usage"]).await?.stdout;
        assert!(
            output
                .lines()
                .any(|line| line.contains("Now:") && line.contains("due@example.com")),
            "{output}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_refresh_holds_an_expiring_balance_even_with_a_fresh_capture() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let expiry = ANNOUNCED + HOUR;
        let mut reading = weekly(20.0, TUESDAY);
        reading["resources"]["booster"] = json!({
            "kind": "balance", "unit": "credits", "available": 25, "expires_at": expiry
        });
        let id = desk.connect(UsageProvider::ChatGpt, "failed", &reading)?;
        let mut db = desk.db()?;
        let version = db.version(id)?;
        db.record_failure(
            id,
            version,
            ANNOUNCED,
            FailureKind::Parse,
            None,
            "bad payload",
        )?;

        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let account = &report["accounts"][0];
        assert_eq!(account["account"]["id"], json!(id));
        assert_eq!(account["fetched_at"], ANNOUNCED);
        assert_eq!(account["freshness"], "fresh");
        assert_eq!(account["outcome"]["state"], "failed");
        let actions = report["spend_first"].as_array().ok_or("summary")?;
        let [action] = actions.as_slice() else {
            return Err(format!("expected one action: {actions:?}").into());
        };
        assert_eq!(action["kind"], "verify_reading", "{action}");
        assert_eq!(action["account_ids"], json!([id]));
        assert_eq!(action["until"], expiry);
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        let plan = plans
            .iter()
            .find(|plan| plan["account_id"] == json!(id))
            .ok_or("plan")?;
        let phases = plan["phases"].as_array().ok_or("phases")?;
        let [phase] = phases.as_slice() else {
            return Err(format!("expected one phase: {phases:?}").into());
        };
        assert_eq!(phase["kind"], "hold", "{phase}");
        assert_eq!(phase["ends_at"], expiry);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_selectable_reset_without_a_proven_cap_is_not_actionable() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let expiry = ANNOUNCED + 3 * HOUR;
        let reading = |at| {
            json!({
                "plan": "Pro", "resources": {},
                "resets": [{"kind": "full", "usable": true, "remaining": 1, "expiresAt": at}]
            })
        };
        let unknown = desk.connect(UsageProvider::ChatGpt, "unknown", &reading(expiry))?;
        let mut below_cap = reading(expiry);
        below_cap["resources"]["weekly"] = json!({
            "kind": "consumption", "unit": "percent", "limit": 100, "used": 90,
            "window_seconds": 7 * DAY
        });
        let below_cap = desk.connect(UsageProvider::ChatGpt, "below-cap", &below_cap)?;
        let expired = desk.connect(UsageProvider::ChatGpt, "expired", &reading(ANNOUNCED - 1))?;
        let absent = desk.connect(
            UsageProvider::ChatGpt,
            "absent",
            &json!({"plan": "Pro", "resources": {}}),
        )?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        let actions = report["spend_first"].as_array().ok_or("summary")?;
        for id in [unknown, below_cap] {
            let plan = plans
                .iter()
                .find(|plan| plan["account_id"] == json!(id))
                .ok_or("plan")?;
            let phases = plan["phases"].as_array().ok_or("phases")?;
            let [phase] = phases.as_slice() else {
                return Err(format!("expected one phase: {plan}").into());
            };
            assert_eq!(phase["kind"], "hold", "{phase}");
            assert_eq!(phase["ends_at"], expiry);
            assert!(phase["reset_credits"].is_null(), "{phase}");
            assert!(phase["target_pct_per_hour"].is_null(), "{phase}");
            let related: Vec<_> = actions
                .iter()
                .filter(|action| action["account_ids"] == json!([id]))
                .collect();
            assert_eq!(related.len(), 1, "{related:?}");
            assert_eq!(related[0]["kind"], "verify_reset_scope", "{related:?}");
            assert_eq!(related[0]["reset_scope"], "full");
            assert_eq!(related[0]["until"], expiry);
        }
        for id in [expired, absent] {
            assert!(plans.iter().all(|plan| plan["account_id"] != json!(id)));
            assert!(
                actions
                    .iter()
                    .all(|action| action["account_ids"] != json!([id]))
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_claim_after_provider_rollover_waits_for_earlier_plan_steps() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let rollover = ANNOUNCED + 3 * DAY;
        let mut ids = Vec::new();
        for (name, expiry) in [("waiting", rollover + DAY), ("ready", rollover - DAY)] {
            let mut reading = weekly(100.0, rollover);
            reading["resets"] =
                json!([{"kind": "weekly", "id": "grant-a", "usable": true, "remaining": 1, "expiresAt": expiry}]);
            ids.push((desk.connect(UsageProvider::Claude, name, &reading)?, expiry));
        }
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        let actions = report["spend_first"].as_array().ok_or("summary")?;
        for (id, expiry) in ids {
            let plan = plans
                .iter()
                .find(|plan| plan["account_id"] == json!(id))
                .ok_or("plan")?;
            let phases = plan["phases"].as_array().ok_or("phases")?;
            let claim = phases
                .iter()
                .find(|phase| phase["kind"] == "redeem_reset")
                .ok_or("claim phase")?;
            assert_eq!(claim["ends_at"], expiry, "{plan}");
            let action = actions
                .iter()
                .find(|action| {
                    action["kind"] == "claim_reset" && action["account_ids"] == json!([id])
                })
                .ok_or("claim in summary")?;
            assert_eq!(action["reset_scope"], "weekly", "{action}");
            assert_eq!(action["until"], claim["ends_at"], "{action}");
            if expiry > rollover {
                assert_eq!(phases[0]["kind"], "burn", "{plan}");
                assert_eq!(phases[0]["starts_at"], rollover, "{plan}");
                assert_eq!(action["available_at"], rollover, "{action}");
                assert_eq!(action["claim_after_prior_steps"], true, "{action}");
                assert!(action["target_used_percent"].is_null(), "{action}");
            } else {
                assert_eq!(phases[0]["kind"], "redeem_reset", "{plan}");
                assert!(action["available_at"].is_null(), "{action}");
                assert!(action["claim_after_prior_steps"].is_null(), "{action}");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn partial_session_capacity_limits_ordinary_and_announced_burns() -> TestResult {
    guard(async {
        let desk = Desk::at(T - 2 * HOUR)?;
        let reading = |limit, used| {
            json!({"plan": "Pro", "resources": {
                "weekly": {"kind": "consumption", "unit": "requests", "limit": 100, "used": 60,
                    "resets_at": T + HOUR, "window_seconds": 7 * DAY},
                "session": {"kind": "consumption", "unit": "requests", "limit": limit, "used": used,
                    "resets_at": T + 2 * HOUR, "window_seconds": 5 * HOUR}
            }})
        };
        let limited = desk.connect(UsageProvider::ChatGpt, "limited", &reading(10, 9))?;
        let open = desk.connect(UsageProvider::ChatGpt, "open", &reading(100, 10))?;
        for (kind, target) in [("use_allowance", 100), ("use_announced_allowance", 70)] {
            if target == 70 {
                desk.hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
                    .await?
                    .ok()?;
            }
            let report = desk.run(&["usage", "--json"]).await?.value()?;
            let actions = report["spend_first"].as_array().ok_or("actions")?;
            let control = actions
                .iter()
                .find(|action| action["kind"] == kind && action["account_ids"] == json!([open]))
                .ok_or("nonbinding control")?;
            assert_eq!(control["target_used_percent"], target, "{actions:?}");
            let limited_target = actions
                .iter()
                .find(|action| action["kind"] == kind && action["account_ids"] == json!([limited]))
                .and_then(|action| action["target_used_percent"].as_u64());
            assert!(
                limited_target.is_none_or(|target| target <= 61),
                "{actions:?}"
            );
            let plans = report["spend_plan"].as_array().ok_or("plans")?;
            let amounts = |id| -> Result<Vec<f64>, Failure> {
                plans
                    .iter()
                    .filter(|plan| plan["account_id"] == json!(id))
                    .flat_map(|plan| plan["phases"].as_array().into_iter().flatten())
                    .filter(|phase| phase["kind"] == "burn")
                    .map(|phase| {
                        let start = phase["starts_at"].as_i64().ok_or("phase start")?;
                        let end = phase["ends_at"].as_i64().ok_or("phase end")?;
                        let hours = f64::from(i32::try_from(end - start)?) / 3600.0;
                        let rate = phase["target_pct_per_hour"].as_f64().ok_or("phase rate")?;
                        Ok(rate * hours)
                    })
                    .collect()
            };
            let allowed: f64 = amounts(limited)?.iter().sum();
            let expected: f64 = amounts(open)?.iter().sum();
            assert!(allowed <= 1.02, "{plans:?}");
            assert!(
                (expected - f64::from(target - 60)).abs() <= 0.02,
                "{plans:?}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_shared_allowance_estimate_does_not_hide_an_expiring_running_balance() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let expiry = ANNOUNCED + HOUR;
        let reading = weekly(80.0, TUESDAY);
        let mut estimate = reading;
        estimate["resources"]["sparkWeekly"] = json!({
            "kind": "consumption", "unit": "percent", "limit": 100, "used": 30,
            "resets_at": TUESDAY - HOUR, "window_seconds": 7 * DAY
        });
        let mut mixed = estimate.clone();
        mixed["resources"]["booster"] =
            json!({"kind": "balance", "unit": "credits", "available": 25, "expires_at": expiry});
        let mixed = desk.connect(UsageProvider::ChatGpt, "mixed", &mixed)?;
        let estimate = desk.connect(UsageProvider::ChatGpt, "estimate", &estimate)?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let rows = report["spend_priority"].as_array().ok_or("ranked rows")?;
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        for id in [mixed, estimate] {
            let row = rows
                .iter()
                .find(|row| row["account_id"] == json!(id))
                .ok_or("row")?;
            let plan = plans
                .iter()
                .find(|plan| plan["account_id"] == json!(id))
                .ok_or("plan")?;
            let phases = plan["phases"].as_array().ok_or("phases")?;
            assert!(phases.iter().any(|phase| phase["kind"] == "hold"), "{plan}");
            assert!(
                phases.iter().all(|phase| {
                    phase["kind"] != "burn" && phase["target_pct_per_hour"].is_null()
                }),
                "{plan}"
            );
            if id == mixed {
                assert!(row["rank"].as_u64().is_some_and(|rank| rank > 0), "{row}");
                assert_eq!(row["route"], "running_client", "{row}");
                assert_eq!(phases[0]["kind"], "spend_balance", "{plan}");
                assert_eq!(phases[0]["ends_at"], expiry, "{plan}");
            } else {
                assert_eq!(row["rank"], 0, "{row}");
                assert_eq!(phases[0]["kind"], "hold", "{plan}");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_now_action_leads_an_independent_future_start() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let announced = desk.connect(UsageProvider::ChatGpt, "announced", &weekly(1.0, TUESDAY))?;
        let future = desk.connect(
            UsageProvider::Claude,
            "future",
            &weekly(40.0, ANNOUNCED + 2 * DAY),
        )?;
        desk.hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
            .await?
            .ok()?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("actions")?;
        assert_eq!(actions[0]["account_ids"], json!([announced]), "{actions:?}");
        assert_eq!(actions[0]["start_by"], ANNOUNCED);
        assert_eq!(actions[1]["account_ids"], json!([future]), "{actions:?}");
        assert!(
            actions[1]["start_by"]
                .as_i64()
                .is_some_and(|start| start > ANNOUNCED)
        );
        assert!(
            actions
                .iter()
                .all(|action| action["pace"] == "not_measured"),
            "{actions:?}"
        );
        let output = desk.run(&["usage"]).await?.stdout;
        let now = output.find("Now:").ok_or("now action")?;
        let start_by = output.find("Start by ").ok_or("future action")?;
        assert!(now < start_by, "{output}");
        assert!(output.contains("Slow down: unknown"), "{output}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_reserved_reset_cannot_clear_a_capped_session() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let mut reading = weekly(20.0, TUESDAY);
        reading["resources"]["weekly"]["unit"] = json!("requests");
        reading["resets"] =
            json!([{"kind": "full", "usable": true, "remaining": 1, "expiresAt": T + 2 * HOUR}]);
        let mut ids = Vec::new();
        for (name, until) in [("blocked", T + HOUR), ("later", T - HOUR)] {
            reading["resources"]["session"] = json!({
                "kind": "consumption", "unit": "requests", "limit": 100.0, "used": 100.0,
                "resets_at": until, "window_seconds": 18_000
            });
            ids.push(desk.connect(UsageProvider::ChatGpt, name, &reading)?);
        }
        desk.hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
            .await?
            .ok()?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array();
        let plans = report["spend_plan"].as_array().ok_or("spend plans")?;
        for &id in &ids {
            let use_allowance = actions.into_iter().flatten().find(|action| {
                action["kind"] == "use_announced_allowance"
                    && action["account_ids"]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&json!(id)))
            });
            if id == ids[0] {
                assert!(use_allowance.is_none(), "{actions:?}");
            } else {
                let use_allowance = use_allowance.ok_or("allowance after session rollover")?;
                assert_eq!(use_allowance["available_at"], T - HOUR, "{use_allowance}");
                assert_eq!(
                    use_allowance["required_rate_from"],
                    T - HOUR,
                    "{use_allowance}"
                );
                assert_eq!(
                    use_allowance["required_pct_per_hour"], 50.0,
                    "{use_allowance}"
                );
                assert_eq!(
                    use_allowance["assumed_pct_per_hour"], 4.17,
                    "{use_allowance}"
                );
            }
            let plan = plans
                .iter()
                .find(|plan| plan["account_id"] == json!(id))
                .ok_or("plan")?;
            let phases = plan["phases"].as_array().ok_or("phases")?;
            assert!(
                phases
                    .iter()
                    .any(|phase| phase["kind"] == "hold" && phase["ends_at"] == T + 2 * HOUR),
                "{plan}"
            );
            assert!(
                phases.iter().all(|phase| phase["reset_credits"].is_null()),
                "{plan}"
            );
            let burns: Vec<_> = phases
                .iter()
                .filter(|phase| phase["kind"] == "burn")
                .collect();
            if id == ids[0] {
                assert!(burns.is_empty(), "{plan}");
            } else {
                assert_eq!(burns.len(), 1, "{plan}");
                assert_eq!(burns[0]["starts_at"], T - HOUR);
                assert_eq!(burns[0]["ends_at"], T);
                assert_eq!(burns[0]["target_pct_per_hour"], 50.0);
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_imminent_saved_reset_requires_a_fresh_reading() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let mut reading = weekly(97.0, TUESDAY);
        reading["resets"] =
            json!([{"kind": "full", "usable": true, "remaining": 1, "expiresAt": ANNOUNCED + 2 * HOUR}]);
        let stale = desk.connect(UsageProvider::ChatGpt, "stale", &reading)?;
        desk.world.clock.advance(Duration::from_secs(HOUR.unsigned_abs()));
        let fresh = desk.connect(UsageProvider::ChatGpt, "fresh", &reading)?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        let plans = report["spend_plan"].as_array().ok_or("spend plans")?;
        for (id, kind) in [(stale, "verify_reading"), (fresh, "claim_reset")] {
            assert!(actions.iter().any(|action| action["kind"] == kind
                && action["account_ids"] == json!([id])), "{actions:?}");
            let plan = plans.iter().find(|plan| plan["account_id"] == json!(id)).ok_or("plan")?;
            let phases = plan["phases"].as_array().ok_or("phases")?;
            assert!(!phases.is_empty(), "{plan}");
            if id == stale {
                assert!(phases.iter().all(|phase| phase["kind"] == "hold"
                    && phase["target_pct_per_hour"].is_null()
                    && phase["reset_credits"].is_null()), "{plan}");
            } else {
                assert_eq!(phases[0]["kind"], "burn", "{plan}");
                assert_eq!(phases[1]["kind"], "redeem_reset", "{plan}");
                assert!(!phases[1]["reset_credits"].is_null(), "{plan}");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ordinary_allowances_show_needed_pace_and_when_to_start() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let early = desk.connect(
            UsageProvider::ChatGpt,
            "early",
            &weekly(40.0, ANNOUNCED + 12 * HOUR),
        )?;
        let late = desk.connect(
            UsageProvider::ChatGpt,
            "late",
            &weekly(40.0, ANNOUNCED + 48 * HOUR),
        )?;
        let limited = desk.connect(
            UsageProvider::Claude,
            "limited",
            &json!({"plan": "Max", "resources": {
                "weekly": {"kind": "consumption", "unit": "requests", "limit": 100, "used": 80,
                    "resets_at": TUESDAY, "window_seconds": 7 * DAY},
                "opus": {"kind": "consumption", "unit": "requests", "limit": 100, "used": 20,
                    "resets_at": ANNOUNCED + 10 * HOUR, "window_seconds": 7 * DAY}
            }}),
        )?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("actions")?;
        for (id, hours, rate) in [(early, 12, 5.0), (late, 48, 1.25)] {
            let action = actions
                .iter()
                .find(|action| {
                    action["kind"] == "use_allowance" && action["account_ids"] == json!([id])
                })
                .ok_or("allowance action")?;
            assert_eq!(action["source"], "provider_window", "{action}");
            assert_eq!(action["until"], ANNOUNCED + hours * HOUR, "{action}");
            assert_eq!(action["required_pct_per_hour"], rate, "{action}");
            assert_eq!(action["required_rate_from"], ANNOUNCED, "{action}");
            assert_eq!(action["assumed_pct_per_hour"], 4.17, "{action}");
            assert_eq!(action["pace"], "not_measured", "{action}");
            let start_by = action["start_by"].as_i64().ok_or("start time")?;
            if id == early {
                assert_eq!(start_by, ANNOUNCED, "{action}");
            } else {
                assert!(start_by > ANNOUNCED, "{action}");
            }
        }
        let covered = actions
            .iter()
            .find(|action| action["account_ids"] == json!([limited]))
            .ok_or("covered model action")?;
        assert_eq!(covered["window"], "opus", "{covered}");
        assert_eq!(covered["target_used_percent"], 40, "{covered}");
        assert_eq!(covered["required_pct_per_hour"], 2.0, "{covered}");
        let terminal = desk.run(&["usage"]).await?;
        terminal.ok()?;
        let text = terminal
            .stdout
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("need 1.25%/h from now"), "{text}");
        assert!(text.contains("latest start assumes 4.17%/h"), "{text}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_scoped_claim_needs_enough_covering_requests_to_reach_the_cap() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let expiry = ANNOUNCED + HOUR;
        let mut ids = Vec::new();
        for (name, used, unit, fable_unit, fable_limit, fable_used) in [
            ("insufficient", 80, "requests", "requests", 1_000, 970),
            ("open", 60, "requests", "requests", 1_000, 970),
            ("incomparable", 60, "tokens", "requests", 1_000, 970),
            ("estimated", 60, "percent", "percent", 100, 97),
        ] {
            ids.push(desk.connect(
                UsageProvider::Claude,
                name,
                &json!({"plan": "Max", "resources": {
                "weekly": {"kind": "consumption", "unit": unit, "limit": 100, "used": used,
                    "resets_at": TUESDAY, "window_seconds": 7 * DAY},
                "fable": {"kind": "consumption", "unit": fable_unit, "limit": fable_limit, "used": fable_used,
                    "resets_at": TUESDAY - HOUR, "window_seconds": 7 * DAY}
            }, "resets": [{"kind": "fable", "id": "grant-a", "givesBackWeekly": true, "usable": true, "remaining": 1, "expiresAt": expiry}]}),
            )?);
        }
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("actions")?;
        let claims: Vec<_> = actions
            .iter()
            .filter(|action| action["kind"] == "claim_reset")
            .collect();
        assert_eq!(claims.len(), 1, "{actions:?}");
        assert_eq!(claims[0]["account_ids"], json!([ids[1]]));
        assert_eq!(claims[0]["until"], expiry);
        assert!(!actions.iter().any(|action| action["window"] == "fable"
            && action["account_ids"] == json!([ids[3]])
            && action["kind"] != "hold_reserve"), "{actions:?}");
        let ranked = report["spend_priority"].as_array().ok_or("ranked estimates")?;
        let estimated = ranked.iter().find(|row| row["account_id"] == json!(ids[3])).ok_or("estimated row")?;
        assert_eq!(estimated["run"], "estimate", "{estimated}");
        assert!(estimated["recommendation"].as_str().is_some_and(|text| text.contains("Estimate only")), "{estimated}");
        assert!(estimated["required_pct_per_hour"].is_null(), "{estimated}");
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        for (index, id) in ids.iter().enumerate() {
            let phases: Vec<_> = plans
                .iter()
                .filter(|plan| plan["account_id"] == json!(id))
                .flat_map(|plan| plan["phases"].as_array().into_iter().flatten())
                .filter(|phase| phase["ends_at"] == expiry)
                .collect();
            let claims: Vec<_> = phases
                .iter()
                .filter(|phase| phase["kind"] == "redeem_reset")
                .collect();
            if index == 1 {
                assert_eq!(claims.len(), 1, "{phases:?}");
                assert_eq!(claims[0]["reset_credits"][0]["count"], 1, "{claims:?}");
            } else {
                assert!(claims.is_empty(), "{phases:?}");
                assert!(
                    phases
                        .iter()
                        .any(|phase| phase["kind"] == "hold" && phase["reset_credits"].is_null()),
                    "{phases:?}"
                );
                if index == 3 {
                    assert!(phases.iter().all(|phase| phase["kind"] == "hold"
                        && phase["reset_credits"].is_null() && phase["target_pct_per_hour"].is_null()), "{phases:?}");
                }
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn one_allocated_grant_gives_one_claim_and_stale_grants_wait() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let grant = |ends| json!({"kind": "full", "usable": true, "remaining": 1, "expiresAt": ends});
        let reading = |ends| {
            let mut reading = weekly(100.0, TUESDAY);
            reading["resources"]["monthly"] = json!({"kind": "consumption", "unit": "percent", "limit": 100.0,
                "used": 100.0, "resets_at": TUESDAY + DAY, "window_seconds": 30 * DAY});
            reading["resets"] = json!([grant(ends)]);
            reading
        };
        let distant_expiry = ANNOUNCED + 5 * HOUR;
        let stale = desk.connect(UsageProvider::ChatGpt, "stale", &reading(distant_expiry))?;
        desk.world.clock.advance(Duration::from_secs(HOUR.unsigned_abs()));
        let expires = ANNOUNCED + 2 * HOUR;
        let fresh = desk.connect(UsageProvider::ChatGpt, "fresh", &reading(expires))?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("actions")?;
        let claims: Vec<_> = actions.iter().filter(|action| action["kind"] == "claim_reset").collect();
        assert_eq!(claims.len(), 1, "{actions:?}");
        assert_eq!(claims[0]["account_ids"], json!([fresh]));
        assert_eq!(claims[0]["until"], expires);
        assert!(actions.iter().any(|action| {
            action["kind"] == "verify_reading" && action["account_ids"] == json!([stale])
                && action["until"] == distant_expiry
        }), "{actions:?}");
        let plans = report["spend_plan"].as_array().ok_or("plans")?;
        let phases = |id| plans.iter().filter(move |plan| plan["account_id"] == json!(id))
            .flat_map(|plan| plan["phases"].as_array().into_iter().flatten());
        let redemptions: Vec<_> = phases(fresh).filter(|phase| phase["kind"] == "redeem_reset").collect();
        assert_eq!(redemptions.len(), 1, "{plans:?}");
        let credits = redemptions[0]["reset_credits"].as_array().ok_or("allocated grant")?;
        assert_eq!(credits.len(), 1, "{redemptions:?}");
        assert_eq!(credits[0]["count"], 1, "{redemptions:?}");
        let held: Vec<_> = phases(stale).collect();
        assert!(held.iter().any(|phase| phase["ends_at"] == distant_expiry), "{held:?}");
        assert!(held.iter().all(|phase| phase["kind"] == "hold" && phase["reset_credits"].is_null()), "{held:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_stale_or_held_hint_has_no_executable_phase() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let stale = desk.connect(UsageProvider::ChatGpt, "stale", &weekly(20.0, TUESDAY))?;
        desk.world
            .clock
            .advance(Duration::from_secs(HOUR.unsigned_abs()));
        let mut at_cap = weekly(70.0, TUESDAY);
        at_cap["resets"] =
            json!([{"kind": "full", "usable": true, "remaining": 1, "expiresAt": T + DAY}]);
        let held = desk.connect(UsageProvider::ChatGpt, "held", &at_cap)?;
        let open = desk.connect(UsageProvider::ChatGpt, "open", &weekly(35.0, TUESDAY))?;
        desk.hint(&["codex", "--by", "2026-12-19T16:00:00-08:00"])
            .await?
            .ok()?;

        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let plans = report["spend_plan"].as_array().ok_or("spend plans")?;
        let priority = report["spend_priority"]
            .as_array()
            .ok_or("spend priority")?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        for (id, kind) in [(stale, "verify_reading"), (held, "hold_reserve")] {
            let related: Vec<_> = actions
                .iter()
                .filter(|action| {
                    action["account_ids"]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&json!(id)))
                })
                .collect();
            assert_eq!(related.len(), 1, "{actions:?}");
            assert_eq!(related[0]["kind"], kind, "{actions:?}");
            assert_eq!(related[0]["account_ids"], json!([id]), "{actions:?}");
        }
        for (id, text) in [(stale, "fresh reading"), (held, "reserve")] {
            let plan = plans
                .iter()
                .find(|plan| plan["account_id"] == json!(id))
                .ok_or(text)?;
            assert!(
                plan["current_action"]
                    .as_str()
                    .is_some_and(|action| action.contains(text)),
                "{plan}"
            );
            let phases = plan["phases"].as_array().ok_or(text)?;
            assert!(!phases.is_empty(), "{plan}");
            assert!(
                phases.iter().all(|phase| phase["kind"] == "hold"
                    && phase["target_pct_per_hour"].is_null()
                    && phase["reset_credits"].is_null()),
                "{plan}"
            );
            let row = priority
                .iter()
                .find(|row| row["account_id"] == json!(id))
                .ok_or(text)?;
            assert_eq!(row["run"], "hold", "{row}");
            assert_eq!(row["rank"], 0, "{row}");
            assert_eq!(row["spare"], true, "{row}");
        }
        let plan = plans
            .iter()
            .find(|plan| plan["account_id"] == json!(open))
            .ok_or("open plan")?;
        let burn = &plan["phases"][0];
        assert_eq!(plan["rank"], 1, "{plan}");
        assert_eq!(burn["kind"], "burn", "{plan}");
        let rate = burn["target_pct_per_hour"].as_f64().ok_or("burn rate")?;
        let seconds_left = T - desk.world.clock.now().0;
        let hours_left = f64::from(i32::try_from(seconds_left)?) / 3600.0;
        assert!((rate - 35.0 / hours_left).abs() < 0.01, "{plan}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_reserve_covers_claude_models_but_leaves_independent_google_pools_open() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let window = |used, at| json!({"kind": "consumption", "unit": "requests", "limit": 100.0,
            "used": used, "resets_at": at, "window_seconds": 7 * DAY});
        let claude = desk.connect(
            UsageProvider::Claude,
            "claude",
            &json!({"plan": "Max", "resources": {
                "weekly": window(70.0, TUESDAY), "opus": window(20.0, TUESDAY)
            }, "resets": [{"kind": "opus", "id": "grant-a", "usable": true, "remaining": 1, "expiresAt": T + HOUR}]}),
        )?;
        let earlier = T - HOUR;
        let claude_with_room = desk.connect(UsageProvider::Claude, "with-room", &json!({"plan": "Max", "resources": {
            "weekly": window(20.0, TUESDAY), "opus": window(20.0, earlier)
        }}))?;
        let mut larger = window(200.0, earlier);
        larger["limit"] = json!(1_000.0);
        let unequal = desk.connect(UsageProvider::Claude, "unequal", &json!({"plan": "Max", "resources": {
            "weekly": window(60.0, TUESDAY), "opus": larger
        }}))?;
        let unknown = desk.connect(UsageProvider::Claude, "unknown", &json!({"plan": "Max", "resources": {
            "weekly": weekly(60.0, TUESDAY)["resources"]["weekly"],
            "opus": weekly(20.0, earlier)["resources"]["weekly"]
        }}))?;
        let scoped_claim_end = ANNOUNCED + HOUR;
        let with_scoped_claim = |weekly_used, weekly_end, fable_used, expires_at| {
            json!({"plan": "Max", "resources": {
                "weekly": window(weekly_used, weekly_end),
                "fable": window(fable_used, TUESDAY)
            }, "resets": [{"kind": "fable", "id": "grant-a", "givesBackWeekly": true, "usable": true, "remaining": 1, "expiresAt": expires_at}]})
        };
        let scoped_claim = desk.connect(
            UsageProvider::Claude,
            "scoped-claim",
            &with_scoped_claim(20.0, TUESDAY, 97.0, scoped_claim_end),
        )?;
        let late_claim_end = T + 10 * HOUR;
        let forecast_only = desk.connect(
            UsageProvider::Claude,
            "forecast-only",
            &with_scoped_claim(60.0, TUESDAY, 30.0, late_claim_end),
        )?;
        let confirmed_rollover = desk.connect(
            UsageProvider::Claude,
            "confirmed-rollover",
            &with_scoped_claim(60.0, ANNOUNCED + 11 * HOUR, 30.0, late_claim_end),
        )?;
        let monthly = desk.connect(
            UsageProvider::ChatGpt, "monthly", &json!({"plan": "Pro", "resources": {
                "weekly": window(70.0, TUESDAY),
                "monthly": {"kind": "consumption", "unit": "percent", "limit": 100.0,
                    "used": 20.0, "resets_at": earlier, "window_seconds": 30 * DAY}
            }}),
        )?;
        let google = desk.connect(
            UsageProvider::Antigravity,
            "google",
            &json!({"plan": "Pro", "resources": {
                "gemini-weekly": window(70.0, TUESDAY), "3p-weekly": window(20.0, TUESDAY)
            }}),
        )?;
        for provider in ["claude", "antigravity", "codex"] {
            desk.hint(&[provider, "--by", "2026-12-19T16:00:00-08:00"])
                .await?
                .ok()?;
        }
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        assert!(
            actions.iter().any(|action| action["kind"] == "hold_reserve"
                && action["window"] == "weekly"
                && action["account_ids"] == json!([claude])),
            "{actions:?}"
        );
        assert!(
            !actions
                .iter()
                .any(|action| action["kind"] == "use_announced_allowance"
                    && action["window"] == "opus" && action["account_ids"].as_array().is_some_and(|ids| ids.contains(&json!(claude)))),
            "{actions:?}"
        );
        assert!(
            actions.iter().any(|action| action["kind"] == "hold_reserve"
                && action["window"] == "gemini-weekly"
                && action["account_ids"] == json!([google])),
            "{actions:?}"
        );
        assert!(
            actions
                .iter()
                .any(|action| action["kind"] == "use_announced_allowance"
                    && action["window"] == "3p-weekly"
                    && action["account_ids"] == json!([google])),
            "{actions:?}"
        );

        let plans = report["spend_plan"].as_array().ok_or("spend plans")?;
        let phases = |account| {
            plans
                .iter()
                .filter(move |plan| plan["account_id"] == json!(account))
                .flat_map(|plan| plan["phases"].as_array().into_iter().flatten())
        };
        let claude_phases: Vec<_> = phases(claude).collect();
        assert!(
            claude_phases.iter().any(|phase| phase["ends_at"] == T + HOUR && phase["summary"].as_str().is_some_and(|summary| summary.contains("expires"))),
            "{plans:?}"
        );
        assert!(
            claude_phases.iter().all(|phase| phase["kind"] == "hold" && phase["reset_credits"].is_null()),
            "{plans:?}"
        );
        assert!(
            !actions.iter().any(|action| action["kind"] == "use_announced_allowance"
                && action["account_ids"] == json!([monthly])),
            "{actions:?}"
        );
        let monthly_phases: Vec<_> = phases(monthly).collect();
        assert!(!monthly_phases.is_empty(), "{plans:?}");
        assert!(
            monthly_phases.iter().all(|phase| phase["kind"] == "hold"),
            "{monthly_phases:?}"
        );
        let early_burn = phases(claude_with_room).find(|phase| phase["kind"] == "burn" && phase["ends_at"] == earlier).ok_or("earlier Opus burn")?;
        let hours = f64::from(i32::try_from(earlier - desk.world.clock.now().0)?) / 3600.0;
        assert!(early_burn["summary"].as_str().is_some_and(|summary| summary.contains("opus weekly up to 70%")), "{early_burn}");
        assert!((early_burn["target_pct_per_hour"].as_f64().ok_or("Opus burn rate")? - 50.0 / hours).abs() < 0.01, "{early_burn}");
        let unequal_action = actions.iter().find(|action| {
            action["kind"] == "use_allowance" && action["window"] == "opus"
                && action["account_ids"] == json!([unequal])
        }).ok_or("unequal limits action")?;
        assert_eq!(unequal_action["target_used_percent"], 21, "{unequal_action}");
        let actual_rate = unequal_action["required_pct_per_hour"].as_f64().ok_or("unequal limits rate")?;
        assert!((actual_rate - 1.0 / hours).abs() < 0.01, "{unequal_action}");
        assert!(actions.iter().any(|action| {
            action["window"] == "opus" && action["kind"] == "hold_reserve"
                && action["account_ids"] == json!([unknown])
        }), "{actions:?}");
        assert!(actions.iter().any(|action| {
            action["window"] == "weekly" && action["kind"] == "use_announced_allowance"
                && action["source"] == "announced_reset" && action["target_used_percent"] == 70
                && action["account_ids"].as_array().is_some_and(|ids| ids.contains(&json!(unknown)))
        }), "{actions:?}");
        let claim_for = |id, expiry| {
            actions.iter().any(|action| {
                action["kind"] == "claim_reset" && action["window"] == "fable"
                    && action["account_ids"] == json!([id]) && action["until"] == expiry
                    && action["target_used_percent"] == 100
            })
        };
        assert!(claim_for(scoped_claim, scoped_claim_end), "{actions:?}");
        assert!(!claim_for(confirmed_rollover, late_claim_end), "{actions:?}");
        assert!(!claim_for(forecast_only, late_claim_end), "{actions:?}");
        let scoped: Vec<_> = phases(scoped_claim).collect();
        assert_eq!(scoped[0]["kind"], "burn", "{scoped:?}");
        assert_eq!(scoped[0]["ends_at"], scoped_claim_end, "{scoped:?}");
        assert_eq!(scoped[0]["target_pct_per_hour"], 3.0, "{scoped:?}");
        assert_eq!(scoped[1]["kind"], "redeem_reset", "{scoped:?}");
        assert_eq!(scoped[1]["ends_at"], scoped_claim_end, "{scoped:?}");
        assert!(!scoped[1]["reset_credits"].is_null(), "{scoped:?}");
        assert!(
            scoped[1]["summary"].as_str().is_some_and(|summary| summary.contains("(~11h)")),
            "{scoped:?}"
        );
        assert!(
            !actions.iter().any(|action| {
                action["kind"] == "use_announced_allowance"
                    && action["account_ids"].as_array()
                        .is_some_and(|accounts| accounts.contains(&json!(scoped_claim)))
            }),
            "{actions:?}"
        );
        for id in [forecast_only, confirmed_rollover] {
            let related: Vec<_> = phases(id).collect();
            assert!(related.iter().any(|phase| {
                phase["kind"] == "hold" && phase["ends_at"] == late_claim_end
            }), "{related:?}");
            assert!(related.iter().all(|phase| {
                phase["kind"] != "redeem_reset" && phase["reset_credits"].is_null()
            }), "{related:?}");
        }
        let mut google_phases = phases(google);
        assert!(
            google_phases.any(|phase| phase["kind"] == "burn"
                && phase["summary"]
                    .as_str()
                    .is_some_and(|summary| summary.contains("claude weekly"))),
            "{plans:?}"
        );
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

#[tokio::test]
async fn a_part_used_session_must_fit_the_burn_before_a_saved_reset() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let expires = ANNOUNCED + HOUR;
        let mut ids = Vec::new();
        for (name, session_used) in [("insufficient", 99), ("adequate", 90)] {
            let mut reading = weekly(97.0, TUESDAY);
            reading["resources"]["weekly"]["unit"] = json!("requests");
            reading["resources"]["session"] = json!({
                "kind": "consumption", "unit": "requests", "limit": 100, "used": session_used,
                "resets_at": expires + HOUR, "window_seconds": 5 * HOUR
            });
            reading["resets"] =
                json!([{"kind": "full", "usable": true, "remaining": 1, "expiresAt": expires}]);
            ids.push(desk.connect(UsageProvider::ChatGpt, name, &reading)?);
        }
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        let plans = report["spend_plan"].as_array().ok_or("spend plans")?;
        for (index, id) in ids.into_iter().enumerate() {
            let claims: Vec<_> = plans
                .iter()
                .filter(|plan| plan["account_id"] == json!(id))
                .flat_map(|plan| plan["phases"].as_array().into_iter().flatten())
                .filter(|phase| phase["kind"] == "redeem_reset")
                .collect();
            let directs_cap = actions.iter().any(|action| {
                action["account_ids"] == json!([id])
                    && action["until"] == expires
                    && action["target_used_percent"] == 100
            });
            assert_eq!(directs_cap, index == 1, "{actions:?}");
            assert_eq!(claims.len(), index, "{claims:?}");
            if let [claim] = claims.as_slice() {
                assert_eq!(claim["ends_at"], expires, "{claim}");
                assert_eq!(claim["reset_credits"][0]["count"], 1, "{claim}");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn saved_reset_advice_matches_the_executable_schedule_at_each_expiry() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let mut ids = Vec::new();
        for (name, until) in [("too-soon", HOUR / 2), ("soon", HOUR), ("later", 3 * HOUR)] {
            let expires = ANNOUNCED + until;
            let mut reading = weekly(97.0, TUESDAY);
            reading["resets"] =
                json!([{"kind": "full", "usable": true, "remaining": 1, "expiresAt": expires}]);
            ids.push((
                desk.connect(UsageProvider::ChatGpt, name, &reading)?,
                expires,
            ));
        }
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        let plans = report["spend_plan"].as_array().ok_or("spend plans")?;
        for (index, (id, expires)) in ids.into_iter().enumerate() {
            let advisories: Vec<_> = actions
                .iter()
                .filter(|action| {
                    action["kind"] == "claim_reset" && action["account_ids"] == json!([id])
                })
                .collect();
            let claims: Vec<_> = plans
                .iter()
                .filter(|plan| plan["account_id"] == json!(id))
                .flat_map(|plan| plan["phases"].as_array().into_iter().flatten())
                .filter(|phase| phase["kind"] == "redeem_reset")
                .collect();
            let expected = usize::from(index != 0);
            assert_eq!(advisories.len(), expected, "{actions:?}");
            assert_eq!(claims.len(), expected, "{plans:?}");
            if let ([advice], [claim]) = (advisories.as_slice(), claims.as_slice()) {
                assert_eq!(advice["until"], expires, "{advice}");
                assert_eq!(claim["ends_at"], expires, "{claim}");
                assert_eq!(
                    claim["reset_credits"].as_array().map(Vec::len),
                    Some(1),
                    "{claim}"
                );
                assert_eq!(claim["reset_credits"][0]["count"], 1, "{claim}");
            }
            if index == 0 {
                assert!(
                    !actions.iter().any(|action| {
                        action["account_ids"] == json!([id])
                            && action["until"] == expires
                            && action["target_used_percent"] == 100
                    }),
                    "{actions:?}"
                );
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_stale_ordinary_week_is_a_hold_and_a_fresh_week_is_work() -> TestResult {
    guard(async {
        let desk = Desk::at(ANNOUNCED)?;
        let reading = weekly(20.0, TUESDAY);
        let stale = desk.connect(UsageProvider::ChatGpt, "stale", &reading)?;
        desk.world.clock.advance(Duration::from_secs(11 * 60));
        let fresh = desk.connect(UsageProvider::ChatGpt, "fresh", &reading)?;
        let report = desk.run(&["usage", "--json"]).await?.value()?;
        let actions = report["spend_first"].as_array().ok_or("spend actions")?;
        let plans = report["spend_plan"].as_array().ok_or("spend plans")?;
        for (id, kind) in [(stale, "verify_reading"), (fresh, "use_allowance")] {
            assert!(
                actions
                    .iter()
                    .any(|action| action["account_ids"] == json!([id]) && action["kind"] == kind),
                "{actions:?}"
            );
            let plan = plans
                .iter()
                .find(|plan| plan["account_id"] == json!(id))
                .ok_or("plan")?;
            let phases = plan["phases"].as_array().ok_or("phases")?;
            assert_eq!(phases.len(), 1, "{plan}");
            if id == stale {
                assert_eq!(plan["rank"], 0, "{plan}");
                assert_eq!(phases[0]["kind"], "hold", "{plan}");
                assert!(phases[0]["target_pct_per_hour"].is_null(), "{plan}");
            } else {
                assert_eq!(plan["rank"], 1, "{plan}");
                assert_eq!(phases[0]["kind"], "burn", "{plan}");
                assert!(
                    phases[0]["target_pct_per_hour"]
                        .as_f64()
                        .is_some_and(|rate| rate > 0.0),
                    "{plan}"
                );
            }
        }
        Ok(())
    })
    .await
}
