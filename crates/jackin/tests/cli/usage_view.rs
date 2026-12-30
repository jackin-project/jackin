// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin::ExitClass;
use jackin_core::Timestamp;
use jackin_testkit::{
    TestResult, USAGE_VIEW_NOW, USAGE_VIEW_OFFSET, World, guard, pin_usage_view_clock,
    seed_usage_view,
};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH};
use jackin_usage::view::render::{self, Ctx};
use jackin_usage::view::{Report, ViewFilter, build, report};
use serde_json::Value;
use uuid::Uuid;

use super::support::{Failure, Harness, ScriptedTerminal};

struct Fleet {
    _world: World,
    cli: Harness,
    ids: Vec<Uuid>,
}

pub(super) fn view_text(
    cli: &Harness,
    filter: &ViewFilter,
    kind: Report,
) -> Result<String, Failure> {
    let path = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join(DATABASE_PATH);
    let registry =
        AccountRegistry::open_read_only_with_vault(&path, jackin_testkit::MemoryVault::shared())?
            .ok_or("the usage registry is missing")?;
    let view = build(
        &registry,
        filter,
        Timestamp(USAGE_VIEW_NOW),
        USAGE_VIEW_OFFSET,
    )?;
    Ok(render::plain(&report(&view, &Ctx::new(render::WIDE), kind)))
}

fn fleet() -> Result<Fleet, Failure> {
    let world = World::builder().build()?;
    pin_usage_view_clock(&world.clock);
    let cli = Harness::new(&world);
    let path = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join(DATABASE_PATH);
    let ids = seed_usage_view(&path)?
        .iter()
        .map(|account| account.id)
        .collect();
    Ok(Fleet {
        _world: world,
        cli,
        ids,
    })
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for skipped in chars.by_ref() {
                if skipped == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[tokio::test]
async fn usage_prints_the_usage_report_with_no_escape_bytes_and_failures_on_the_cards() -> TestResult
{
    guard(async {
        let fleet = fleet()?;
        let ran = fleet.cli.run(&["usage"]).await?;
        ran.ok()?;
        assert!(!ran.stdout.contains('\u{1b}'));
        assert!(
            ran.stderr.is_empty(),
            "failures belong on the cards: {}",
            ran.stderr
        );
        assert!(ran.stdout.starts_with("Usage · "), "{}", ran.stdout);
        assert_eq!(
            ran.stdout,
            view_text(&fleet.cli, &ViewFilter::default(), Report::Usage)?
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn snapshot_prints_the_snapshot_report_under_a_saved_readings_banner() -> TestResult {
    guard(async {
        let fleet = fleet()?;
        let snapshot = fleet.cli.run(&["usage", "snapshot"]).await?;
        snapshot.ok()?;
        assert!(!snapshot.stdout.contains('\u{1b}'));
        assert!(snapshot.stderr.is_empty(), "{}", snapshot.stderr);
        assert!(snapshot.stdout.starts_with("Usage snapshot · "));
        assert_eq!(
            snapshot.stdout,
            view_text(&fleet.cli, &ViewFilter::default(), Report::Snapshot)?
        );
        let usage = fleet.cli.run(&["usage"]).await?;
        let below_snapshot: Vec<&str> = snapshot.stdout.lines().skip(2).collect();
        let below_usage: Vec<&str> = usage.stdout.lines().skip(1).collect();
        assert!(!below_usage.is_empty());
        assert_eq!(below_snapshot, below_usage);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn snapshot_json_keeps_its_schema_and_matches_the_top_level_flag() -> TestResult {
    guard(async {
        let fleet = fleet()?;
        let direct = fleet.cli.run(&["usage", "snapshot", "--json"]).await?;
        direct.ok()?;
        let top = fleet.cli.run(&["usage", "--json", "snapshot"]).await?;
        top.ok()?;
        assert_eq!(direct.stdout, top.stdout);
        assert!(!direct.stdout.contains('\u{1b}'));
        let report: Value = serde_json::from_str(&direct.stdout)?;
        assert_eq!(report["schema"], 4);
        assert_eq!(report["generated_at"], USAGE_VIEW_NOW);
        let accounts = report["accounts"].as_array().ok_or("accounts")?;
        assert_eq!(accounts.len(), 14);
        for key in ["account", "usage", "stale"] {
            assert!(accounts[0].get(key).is_some(), "{key}");
        }
        assert!(
            accounts
                .iter()
                .any(|row| row["outcome"]["state"] == "failed"
                    && row["outcome"]["message"] == "HTTP 403 SERVICE_DISABLED")
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_terminal_gets_color_while_keeping_the_plain_characters() -> TestResult {
    guard(async {
        let fleet = fleet()?;
        let plain = fleet.cli.run(&["usage"]).await?;
        let (terminal, _probe) = ScriptedTerminal::new(Vec::new())?;
        let terminal = terminal.sized(80)?;
        let colored = fleet
            .cli
            .command(&["usage"])
            .terminal(terminal)
            .run()
            .await?;
        colored.ok()?;
        assert!(colored.stdout.contains("\u{1b}[1mUsage\u{1b}[0m"));
        assert!(colored.stdout.contains("\u{1b}[31mFAILING"));
        assert_eq!(strip_ansi(&colored.stdout), plain.stdout);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn snapshot_filters_cards_and_counts_only_the_selected_accounts() -> TestResult {
    guard(async {
        let fleet = fleet()?;
        let claude = fleet
            .cli
            .run(&["usage", "snapshot", "--provider", "claude"])
            .await?;
        claude.ok()?;
        assert!(claude.stdout.contains("\nClaude  "));
        assert!(claude.stdout.contains("2 accounts · 1 provider"));
        assert!(!claude.stdout.contains("Muse"));
        assert!(claude.stdout.contains("Stale  all 2 readings"));
        let one = fleet
            .cli
            .run(&["usage", "snapshot", "--account", &fleet.ids[0].to_string()])
            .await?;
        one.ok()?;
        assert!(one.stdout.contains("1 account · 1 provider"));
        assert!(one.stdout.contains("Stale  the reading"));
        let none = fleet
            .cli
            .run(&["usage", "snapshot", "--account", &Uuid::nil().to_string()])
            .await?;
        assert_eq!(none.exit, ExitClass::Usage, "{}", none.stderr);
        assert!(none.stdout.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn usage_json_reports_failures_past_reset_and_never_read_exit_4() -> TestResult {
    use jackin_core::Clock;
    use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, FailureKind, UsageProvider};

    guard(async {
        let fleet = fleet()?;
        let overview = fleet.cli.run(&["usage", "--json"]).await?;
        overview.ok()?;
        let report: Value = serde_json::from_str(&overview.stdout)?;
        assert_eq!(report["schema"], 4);
        assert!(report["providers"].is_array());
        let accounts = report["accounts"].as_array().ok_or("accounts")?;
        assert!(accounts.iter().all(|row| row.get("failure").is_none()));
        assert!(accounts.iter().any(|row| {
            row["outcome"]["state"] == "failed"
                && row["outcome"]["message"] == "HTTP 403 SERVICE_DISABLED"
                && row["stale"] == true
        }));

        let world = World::builder().build()?;
        let now = world.clock.now().0;
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config dir")?
            .join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "Platform",
            "org-empty",
        )?;
        for args in [
            vec!["usage", "--json"],
            vec!["usage", "snapshot", "--json"],
            vec!["usage", "details", "--json"],
        ] {
            let ran = cli.run(&args).await?;
            assert_eq!(
                ran.exit,
                ExitClass::NoUsageSnapshot,
                "{args:?}: {}",
                ran.stderr
            );
            let parsed: Value = serde_json::from_str(&ran.stdout)?;
            assert_eq!(parsed["schema"], 4);
            assert_eq!(parsed["accounts"][0]["freshness"], "never_read");
            assert_eq!(parsed["accounts"][0]["outcome"]["state"], "ok");
        }

        let version = db.version(id)?;
        db.put_snapshot(
            id,
            version,
            now - 120,
            &serde_json::json!({
                "resources": {
                    "session": {
                        "kind": "quota",
                        "unit": "percent",
                        "used": 90.0,
                        "limit": 100.0,
                        "resetsAt": now - 15
                    }
                }
            }),
        )?;
        db.record_failure(
            id,
            version,
            now,
            FailureKind::Parse,
            Some(60),
            "bad payload",
        )?;
        let snap = cli.run(&["usage", "snapshot", "--json"]).await?;
        snap.ok()?;
        let snap_json: Value = serde_json::from_str(&snap.stdout)?;
        let row = &snap_json["accounts"][0];
        assert_eq!(row["freshness"], "past_reset");
        assert_eq!(row["oldest_reset_at"], now - 15);
        assert_eq!(row["usage"]["resources"]["session"]["rolled_over"], true);
        assert_eq!(row["outcome"]["state"], "failed");
        assert_eq!(row["outcome"]["recovery"], "recapture");
        Ok(())
    })
    .await
}

const HOUR: i64 = 3_600;

fn seed_spend_priority(cli: &Harness) -> Result<(Uuid, Uuid), Failure> {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    let path = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join(DATABASE_PATH);
    let mut db = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
    let budget = db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "budget",
        "org-budget",
    )?;
    let usage =
        db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, None, "work", "org-work")?;
    db.put_snapshot(
        budget,
        db.version(budget)?,
        USAGE_VIEW_NOW - 60,
        &json!({
            "resources": {
                "prepaid": {
                    "kind": "balance",
                    "label": "Prepaid",
                    "unit": "USD",
                    "available": 200.0,
                    "expiresAt": USAGE_VIEW_NOW + HOUR
                },
                "lateCredit": {
                    "kind": "balance",
                    "label": "Late credit",
                    "unit": "USD",
                    "available": 500.0,
                    "expiresAt": USAGE_VIEW_NOW + 31 * 24 * HOUR
                }
            },
            "resets": [{
                "kind": "full",
                "usable": true,
                "remaining": 2,
                "expiresAt": USAGE_VIEW_NOW + 6 * HOUR
            }, {
                "kind": "full",
                "usable": true,
                "remaining": 3,
                "expiresAt": USAGE_VIEW_NOW + 31 * 24 * HOUR
            }]
        }),
    )?;
    db.put_snapshot(
        usage,
        db.version(usage)?,
        USAGE_VIEW_NOW - 60,
        &json!({
            "resources": {
                "weekly": {
                    "kind": "quota",
                    "unit": "percent",
                    "used": 90.0,
                    "limit": 100.0,
                    "resetsAt": USAGE_VIEW_NOW + 3 * HOUR
                },
                "monthly": {
                    "kind": "quota",
                    "unit": "percent",
                    "used": 50.0,
                    "limit": 100.0,
                    "resetsAt": USAGE_VIEW_NOW + 31 * 24 * HOUR
                }
            }
        }),
    )?;
    Ok((budget, usage))
}

fn expected_seed_plan(budget: Uuid, usage: Uuid) -> Value {
    serde_json::json!([
        {
            "rank": 1,
            "account_id": budget,
            "provider": "OpenAI API",
            "account": "no email · budget",
            "route": "api_key",
            "start": "now",
            "start_by": USAGE_VIEW_NOW,
            "available_at": USAGE_VIEW_NOW,
            "current_action": "Now: Spend before Today 23:37",
            "phases": [{
                "kind": "spend_balance",
                "starts_at": USAGE_VIEW_NOW,
                "ends_at": USAGE_VIEW_NOW + HOUR,
                "summary": "Spend before Today 23:37"
            }]
        },
        {
            "rank": 1,
            "account_id": budget,
            "provider": "OpenAI API",
            "account": "no email · budget",
            "route": "running_client",
            "start": "now",
            "start_by": USAGE_VIEW_NOW,
            "available_at": USAGE_VIEW_NOW,
            "current_action": "Now: Claim by Wed 04:37, then burn (~2d 0h)",
            "phases": [{
                "kind": "redeem_reset",
                "starts_at": USAGE_VIEW_NOW,
                "ends_at": USAGE_VIEW_NOW + 6 * HOUR,
                "reset_credits": [{"number": 1, "count": 2}],
                "summary": "Claim by Wed 04:37, then burn (~2d 0h)"
            }]
        },
        {
            "rank": 1,
            "account_id": usage,
            "provider": "OpenAI API",
            "account": "no email · work",
            "route": "running_client",
            "start": "by",
            "start_by": USAGE_VIEW_NOW + 2_160,
            "available_at": USAGE_VIEW_NOW,
            "current_action": "Start by 23:13: Burn weekly; needs ~2h",
            "phases": [{
                "kind": "burn",
                "starts_at": USAGE_VIEW_NOW,
                "ends_at": USAGE_VIEW_NOW + 3 * HOUR,
                "target_pct_per_hour": 3.33,
                "summary": "Burn weekly; needs ~2h"
            }]
        }
    ])
}

#[tokio::test]
async fn usage_and_snapshot_json_export_spend_priority_and_omit_it_when_empty() -> TestResult {
    use std::time::Duration;

    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let (budget, usage) = seed_spend_priority(&cli)?;
        let expected = json!([
            {
                "rank": 1, "parallel_count": 3, "account_id": budget,
                "route": "api_key", "start": "now",
                "start_by": USAGE_VIEW_NOW, "available_at": USAGE_VIEW_NOW,
                "kind": "expiring_balance", "provider": "OpenAI API", "account": "no email · budget",
                "spendable": "200 USD · Prepaid", "deadline": "24 Nov (in 1h 0m)",
                "deadline_at": USAGE_VIEW_NOW + HOUR, "run": "parallel (3)",
                "recommendation": "Spend before Today 23:37"
            },
            {
                "rank": 1, "parallel_count": 3, "account_id": budget,
                "route": "running_client", "start": "now",
                "start_by": USAGE_VIEW_NOW, "available_at": USAGE_VIEW_NOW,
                "kind": "reset_credit", "provider": "OpenAI API", "account": "no email · budget",
                "spendable": "2 ready full resets", "deadline": "25 Nov (in 6h 0m)",
                "deadline_at": USAGE_VIEW_NOW + 6 * HOUR, "run": "parallel (3)",
                "recommendation": "Claim by Wed 04:37, then burn (~2d 0h)"
            },
            {
                "rank": 1, "parallel_count": 3, "account_id": usage,
                "route": "running_client", "start": "by",
                "start_by": USAGE_VIEW_NOW + 2_160, "available_at": USAGE_VIEW_NOW,
                "kind": "quota_window", "provider": "OpenAI API", "account": "no email · work",
                "spendable": "Weekly 90% used", "deadline": "in 3h 0m · Wed 01:37",
                "deadline_at": USAGE_VIEW_NOW + 3 * HOUR, "run": "parallel (3)",
                "recommendation": "Burn weekly; needs ~2h",
                "required_pct_per_hour": 3.33
            }
        ]);
        let plain = cli.run(&["usage"]).await?;
        plain.ok()?;
        assert!(plain.stdout.contains("Spend first (3)"));
        assert!(!plain.stdout.contains("Other clients"));
        let expected_plan = expected_seed_plan(budget, usage);
        let commands = [
            &["usage", "--json"][..],
            &["usage", "snapshot", "--json"][..],
        ];
        for args in commands {
            let ran = cli.run(args).await?;
            ran.ok()?;
            let parsed: Value = serde_json::from_str(&ran.stdout)?;
            assert_eq!(parsed["spend_priority"], expected, "{args:?}");
            assert_eq!(parsed["spend_plan"], expected_plan, "{args:?}");
        }

        let account = usage.to_string();
        let ran = cli
            .run(&["usage", "snapshot", "--json", "--account", &account])
            .await?;
        ran.ok()?;
        let parsed: Value = serde_json::from_str(&ran.stdout)?;
        let mut single = expected[2].clone();
        single["rank"] = json!(1);
        single["parallel_count"] = json!(1);
        single["run"] = json!("next");
        assert_eq!(parsed["spend_priority"], json!([single]));
        let mut single_plan = expected_plan[2].clone();
        single_plan["rank"] = json!(1);
        assert_eq!(parsed["spend_plan"], json!([single_plan]));

        let ran = cli
            .run(&["usage", "details", "--json", "--account", &account])
            .await?;
        ran.ok()?;
        let parsed: Value = serde_json::from_str(&ran.stdout)?;
        assert!(parsed.get("spend_priority").is_none());
        assert!(parsed.get("spend_plan").is_none());

        world.clock.advance(Duration::from_hours(7));
        for args in commands {
            let ran = cli.run(args).await?;
            ran.ok()?;
            let parsed: Value = serde_json::from_str(&ran.stdout)?;
            assert_eq!(parsed["accounts"].as_array().map(Vec::len), Some(2));
            assert!(parsed.get("spend_priority").is_none(), "{args:?}");
            assert!(parsed.get("spend_plan").is_none(), "{args:?}");
        }
        Ok(())
    })
    .await
}

fn db_path(cli: &Harness) -> Result<std::path::PathBuf, Failure> {
    Ok(cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join(DATABASE_PATH))
}

#[tokio::test]
async fn expired_credits_alert_once_per_deadline_and_remain_in_details() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let mut db =
            AccountRegistry::with_vault(&db_path(&cli)?, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "budget",
            "org-budget",
        )?;
        let save = |expiry| {
            db.put_snapshot(
                id,
                db.version(id)?,
                expiry - HOUR,
                &json!({
                    "resources": {
                        "prepaid": {
                            "kind": "balance",
                            "unit": "USD",
                            "available": 200.0,
                            "expiresAt": expiry
                        },
                        "empty": {
                            "kind": "balance",
                            "unit": "USD",
                            "available": 0.0,
                            "expiresAt": expiry
                        }
                    }
                }),
            )
        };
        save(USAGE_VIEW_NOW - 24 * HOUR)?;
        let details = cli.run(&["usage", "details"]).await?;
        details.ok()?;
        assert!(details.stdout.contains("lost: 200 USD on 23 Nov"));
        cli.run(&["usage", "--json"]).await?.ok()?;
        let closed = std::io::Cursor::new(Vec::<u8>::new().into_boxed_slice());
        let failed = cli
            .command(&["usage"])
            .run_with_writer(Box::new(closed))
            .await?;
        assert_eq!(failed.exit, ExitClass::Failure);
        let first = cli.run(&["usage"]).await?;
        first.ok()?;
        assert_eq!(first.stdout.matches("lost:").count(), 1, "{}", first.stdout);
        assert!(first.stdout.contains("lost: 200 USD on 23 Nov"));
        assert!(!first.stdout.contains("Spend first"));
        for args in [&["usage"][..], &["usage", "snapshot"]] {
            let later = cli.run(args).await?;
            later.ok()?;
            assert!(!later.stdout.contains("200 USD"), "{}", later.stdout);
        }
        let details = cli.run(&["usage", "details"]).await?;
        details.ok()?;
        assert!(details.stdout.contains("lost: 200 USD on 23 Nov"));

        save(USAGE_VIEW_NOW)?;
        let next = cli.run(&["usage"]).await?;
        next.ok()?;
        assert_eq!(next.stdout.matches("lost:").count(), 1, "{}", next.stdout);
        assert!(next.stdout.contains("lost: 200 USD on 24 Nov"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn expired_credit_survives_refresh_before_first_display() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let mut db = AccountRegistry::with_vault(&db_path(&cli)?, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, None, "budget", "org-budget")?;
        let version = db.version(id)?;
        let expiry = USAGE_VIEW_NOW - HOUR;
        let balance = |amount, expires_at| json!({"kind": "balance", "unit": "USD", "available": amount, "expiresAt": expires_at});
        let expired = balance(200, expiry);
        db.put_snapshot(id, version, expiry - 2 * HOUR, &json!({
            "resources": {"prepaid": expired, "spent": balance(35, expiry)},
        }))?;
        db.put_snapshot(id, version, expiry - HOUR, &json!({
            "resources": {"prepaid": expired, "spent": balance(0, expiry)},
        }))?;
        db.put_snapshot(id, version, USAGE_VIEW_NOW, &json!({
            "resources": {"prepaid": balance(60, USAGE_VIEW_NOW + HOUR)},
        }))?;

        let first = cli.run(&["usage"]).await?;
        first.ok()?;
        assert_eq!(first.stdout.matches("lost:").count(), 1, "{}", first.stdout);
        assert!(first.stdout.contains("lost: 200 USD"));
        assert!(first.stdout.contains("60 USD"));
        assert!(!first.stdout.contains("lost: 60 USD"));
        assert!(!first.stdout.contains("lost: 35 USD"));
        let snapshot = cli.run(&["usage", "snapshot"]).await?;
        snapshot.ok()?;
        assert!(!snapshot.stdout.contains("lost:"));
        let details = cli.run(&["usage", "details"]).await?;
        details.ok()?;
        assert!(details.stdout.contains("lost: 200 USD"));
        assert!(!details.stdout.contains("lost: 35 USD"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn zero_before_deadline_retires_credit_loss_across_wallets() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let mut db =
            AccountRegistry::with_vault(&db_path(&cli)?, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "budget",
            "org-budget",
        )?;
        let deadline = USAGE_VIEW_NOW - HOUR;
        let prior_at = deadline - 2 * HOUR;
        let zero_at = deadline - HOUR;
        let future = USAGE_VIEW_NOW + 30 * 24 * HOUR;
        let balance = |amount, expires, captured| {
            json!({
                "kind": "balance",
                "unit": "USD",
                "available": amount,
                "expiresAt": expires,
                "captured_at": captured
            })
        };
        db.put_snapshot(
            id,
            db.version(id)?,
            prior_at,
            &json!({"resources": {
                "platformCredits": balance(100, deadline, prior_at),
                "cloudCredits": balance(10, future, prior_at)
            }}),
        )?;
        db.put_snapshot(
            id,
            db.version(id)?,
            USAGE_VIEW_NOW,
            &json!({"resources": {
                "platformCredits": balance(0, deadline, zero_at),
                "cloudCredits": balance(10, future, USAGE_VIEW_NOW)
            }}),
        )?;

        let json_report = cli.run(&["usage", "--json"]).await?;
        json_report.ok()?;
        let parsed = json_report.value()?;
        assert!(
            parsed["accounts"][0]["usage"]
                .get("expired_credits")
                .is_none(),
            "{parsed}"
        );
        for args in [&["usage"][..], &["usage", "details"]] {
            let report = cli.run(args).await?;
            report.ok()?;
            assert!(!report.stdout.contains("lost:"), "{}", report.stdout);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn amount_field_credit_wallet_observation_records_loss() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    guard(async {
        for (kind, org) in [("amount", "org-amount"), ("balance", "org-balance")] {
            let world = World::builder().build()?;
            pin_usage_view_clock(&world.clock);
            let cli = Harness::new(&world);
            let mut db = AccountRegistry::with_vault(
                &db_path(&cli)?,
                jackin_testkit::MemoryVault::shared(),
            )?;
            let id = db.add_browser_snapshot_account(
                UsageProvider::OpenAiPlatform,
                None,
                "budget",
                org,
            )?;
            let expiry = USAGE_VIEW_NOW - 3 * HOUR;
            let prior_at = USAGE_VIEW_NOW - 2 * HOUR;
            db.put_snapshot(
                id,
                db.version(id)?,
                prior_at,
                &json!({"resources": {"platformCredits": {
                    "kind": kind,
                    "unit": "USD",
                    "amount": 100,
                    "expires_at": expiry
                }}}),
            )?;
            db.put_snapshot(
                id,
                db.version(id)?,
                USAGE_VIEW_NOW,
                &json!({"resources": {}}),
            )?;
            let report = cli.run(&["usage"]).await?;
            report.ok()?;
            assert!(
                report.stdout.contains("lost: 100 USD"),
                "{kind}: {}",
                report.stdout
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn historical_credit_loss_is_retired_by_a_pre_deadline_zero_observation() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let mut db =
            AccountRegistry::with_vault(&db_path(&cli)?, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "budget",
            "org-budget",
        )?;
        let deadline = USAGE_VIEW_NOW - HOUR;
        let prior_at = deadline - 2 * HOUR;
        let zero_at = deadline - HOUR;
        let future = USAGE_VIEW_NOW + 30 * 24 * HOUR;
        let balance = |amount, expires, captured| {
            json!({
                "kind": "balance",
                "unit": "USD",
                "available": amount,
                "expiresAt": expires,
                "captured_at": captured
            })
        };
        db.put_snapshot(
            id,
            db.version(id)?,
            prior_at,
            &json!({
                "expiredCreditHistory": [{
                    "key": "platformCredits",
                    "resource": {
                        "kind": "balance",
                        "unit": "USD",
                        "available": 100,
                        "expiresAt": deadline,
                        "captured_at": prior_at,
                        "last_observed_at": prior_at
                    }
                }],
                "resources": {
                    "platformCredits": balance(100, deadline, prior_at),
                    "cloudCredits": balance(10, future, prior_at)
                }
            }),
        )?;
        db.put_snapshot(
            id,
            db.version(id)?,
            USAGE_VIEW_NOW,
            &json!({"resources": {
                "platformCredits": balance(0, deadline, zero_at),
                "cloudCredits": balance(10, future, USAGE_VIEW_NOW)
            }}),
        )?;

        let json_report = cli.run(&["usage", "--json"]).await?;
        json_report.ok()?;
        let parsed = json_report.value()?;
        assert!(
            parsed["accounts"][0]["usage"]
                .get("expired_credits")
                .is_none(),
            "{parsed}"
        );
        for args in [&["usage"][..], &["usage", "details"]] {
            let report = cli.run(args).await?;
            report.ok()?;
            assert!(!report.stdout.contains("lost:"), "{}", report.stdout);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn corrupt_credit_loss_ledger_leaves_report_available() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let database = db_path(&cli)?;
        let mut db = AccountRegistry::with_vault(&database, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, None, "budget", "org-budget")?;
        db.put_snapshot(id, db.version(id)?, USAGE_VIEW_NOW - HOUR, &json!({
            "resources": {"prepaid": {"kind": "balance", "unit": "USD", "available": 200, "expiresAt": USAGE_VIEW_NOW}},
        }))?;
        let ledger = database.with_file_name("reported-losses.json");
        let damaged = "bad ledger contents";
        std::fs::write(&ledger, damaged)?;

        let report = cli.run(&["usage", "snapshot"]).await?;
        report.ok()?;
        assert!(report.stdout.contains("lost: 200 USD"));
        assert!(report.stderr.contains("Credit loss history could not be marked as reported"));
        assert!(!report.stderr.contains(damaged));
        assert_eq!(std::fs::read_to_string(&ledger)?, damaged);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn oversized_loss_ledger_is_pruned_and_keeps_the_new_loss_reported() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let database = db_path(&cli)?;
        let mut db = AccountRegistry::with_vault(&database, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "budget",
            "org-budget",
        )?;
        db.put_snapshot(
            id,
            db.version(id)?,
            USAGE_VIEW_NOW - HOUR,
            &json!({
                "resources": {"platformCredits": {
                    "kind": "balance", "unit": "USD", "available": 200,
                    "expiresAt": USAGE_VIEW_NOW
                }},
            }),
        )?;
        let ledger = database.with_file_name("reported-losses.json");
        let filler: Vec<String> = (0..15_650).map(|index| format!("{index:064}")).collect();
        let initial = serde_json::to_vec(&filler)?;
        assert!(initial.len() <= 1024 * 1024);
        std::fs::write(&ledger, &initial)?;

        let report = cli.run(&["usage", "snapshot"]).await?;
        report.ok()?;
        assert!(report.stdout.contains("lost: 200 USD"), "{}", report.stdout);
        assert!(
            !report
                .stderr
                .contains("Credit loss history could not be marked as reported"),
            "{}",
            report.stderr
        );
        let stored = std::fs::read(&ledger)?;
        assert!(stored.len() <= 1024 * 1024);
        let entries: Vec<String> = serde_json::from_slice(&stored)?;
        assert!(entries.len() < filler.len() + 1, "{}", entries.len());

        let again = cli.run(&["usage", "snapshot"]).await?;
        again.ok()?;
        assert!(!again.stdout.contains("lost:"), "{}", again.stdout);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cancelled_loss_ledger_lock_wait_exits_cancelled() -> TestResult {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let database = db_path(&cli)?;
        let mut db = AccountRegistry::with_vault(&database, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "budget",
            "org-budget",
        )?;
        db.put_snapshot(
            id,
            db.version(id)?,
            USAGE_VIEW_NOW - HOUR,
            &json!({
                "resources": {"platformCredits": {
                    "kind": "balance", "unit": "USD", "available": 200,
                    "expiresAt": USAGE_VIEW_NOW
                }},
            }),
        )?;
        let lock_path = database.with_file_name("reported-losses.json.lock");
        let lock_file = std::fs::File::create(&lock_path)?;
        std::fs::set_permissions(
            &lock_path,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )?;
        lock_file.lock()?;
        let already = world.clock.slept().len();
        let token = CancellationToken::new();
        let removal = cli
            .command(&["usage", "snapshot"])
            .cancel(token.clone())
            .run();
        let meanwhile = async {
            while world.clock.slept().len() <= already {
                tokio::task::yield_now().await;
            }
            token.cancel();
        };
        let (ran, ()) = tokio::join!(removal, meanwhile);
        let ran = ran?;
        drop(lock_file);
        assert_eq!(ran.exit, ExitClass::Cancelled, "{}", ran.stderr);
        assert!(ran.stdout.is_empty(), "{}", ran.stdout);
        assert!(ran.stderr.contains("cancelled"), "{}", ran.stderr);
        assert!(
            !ran.stderr
                .contains("Credit loss history could not be marked as reported"),
            "{}",
            ran.stderr
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn claude_credit_loss_identity_survives_primary_wallet_changes() -> TestResult {
    use jackin_core::{CriticalWrite, SecretBytes};
    use jackin_usage::accounts::{CandidateIdentity, UsageProvider};
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let mut db = AccountRegistry::with_vault(&db_path(&cli)?, jackin_testkit::MemoryVault::shared())?;
        let first_org = "00000000-0000-4000-8000-000000000001";
        let other_org = "00000000-0000-4000-8000-000000000002";
        let expiry = USAGE_VIEW_NOW - HOUR;
        let balance = |available| json!({"kind": "balance", "unit": "USD", "available": available, "expires_at": expiry});
        let id = db.add_with_snapshot(
            &CriticalWrite::begin(), UsageProvider::Claude, None, "credits",
            &CandidateIdentity::OAuth(Some("acct-credit-example".to_owned())),
            &SecretBytes::new(Vec::new()),
            (expiry, &json!({"prepaidPrimary": first_org, "resources": {"prepaidCredits": balance(20)}})),
        )?;
        let before = cli.run(&["usage"]).await?;
        before.ok()?;
        assert!(before.stdout.contains("lost: 20 USD"));
        db.put_snapshot(id, db.version(id)?, USAGE_VIEW_NOW, &json!({
            "prepaidPrimary": other_org,
            "resources": {"prepaidCredits": balance(75), (format!("prepaidCredits/{first_org}")): balance(20)},
        }))?;
        let after = cli.run(&["usage"]).await?;
        after.ok()?;
        assert_eq!(after.stdout.matches("lost:").count(), 1, "{}", after.stdout);
        assert!(after.stdout.contains("lost: 75 USD"));
        assert!(!after.stdout.contains("lost: 20 USD"));
        Ok(())
    })
    .await
}

fn seed_plan_fleet(cli: &Harness) -> Result<(Uuid, Uuid, Uuid), Failure> {
    use jackin_core::{CriticalWrite, SecretBytes};
    use jackin_usage::accounts::{CandidateIdentity, UsageProvider};
    use serde_json::json;

    let mut db =
        AccountRegistry::with_vault(&db_path(cli)?, jackin_testkit::MemoryVault::shared())?;
    let codex = db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "codex",
        &CandidateIdentity::OAuth(Some("acct-codex".to_owned())),
        &SecretBytes::new(Vec::new()),
        (
            USAGE_VIEW_NOW - 60,
            &json!({
                "resources": {
                    "weekly": {
                        "kind": "quota",
                        "unit": "percent",
                        "used": 100.0,
                        "limit": 100.0,
                        "resetsAt": USAGE_VIEW_NOW + 24 * HOUR,
                        "window_seconds": 604_800
                    }
                },
                "resets": [{
                    "kind": "full",
                    "usable": true,
                    "remaining": 1,
                    "expiresAt": USAGE_VIEW_NOW + 5 * 24 * HOUR
                }]
            }),
        ),
    )?;
    let claude = db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "claude-work",
        &CandidateIdentity::OAuth(Some("acct-claude".to_owned())),
        &SecretBytes::new(Vec::new()),
        (
            USAGE_VIEW_NOW - 60,
            &json!({
                "resources": {
                    "weekly": {
                        "kind": "quota",
                        "unit": "percent",
                        "used": 40.0,
                        "limit": 100.0,
                        "resetsAt": USAGE_VIEW_NOW + 12 * HOUR,
                        "window_seconds": 604_800
                    }
                }
            }),
        ),
    )?;
    let openai = db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "openai-prepaid",
        "org-p",
    )?;
    db.put_snapshot(
        openai,
        db.version(openai)?,
        USAGE_VIEW_NOW - 60,
        &json!({
            "resources": {
                "prepaid": {
                    "kind": "balance",
                    "label": "Prepaid",
                    "unit": "USD",
                    "available": 150.0,
                    "expiresAt": USAGE_VIEW_NOW + 2 * HOUR
                }
            }
        }),
    )?;
    Ok((codex, claude, openai))
}

async fn check_missing_and_unfetched_plan(cli: &Harness) -> Result<(), Failure> {
    use jackin_usage::accounts::UsageProvider;
    use serde_json::json;

    let path = db_path(cli)?;
    assert!(!path.exists());
    let missing = cli.run(&["usage", "plan"]).await?;
    assert_eq!(missing.exit, ExitClass::NoUsageSnapshot);
    assert!(!path.exists());

    let missing_json = cli.run(&["usage", "plan", "--json"]).await?;
    assert_eq!(missing_json.exit, ExitClass::NoUsageSnapshot);
    assert_eq!(missing_json.value()?["spend_plan"], json!([]));
    assert!(!path.exists());

    let missing_filtered = cli
        .run(&["usage", "plan", "--provider", "openai-platform"])
        .await?;
    super::support::failed(&missing_filtered, ExitClass::Usage, &["no matching"])?;
    assert!(!path.exists());

    let mut db = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
    db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "never-read",
        "org-none",
    )?;
    drop(db);

    let unfetched = cli.run(&["usage", "plan"]).await?;
    assert_eq!(unfetched.exit, ExitClass::NoUsageSnapshot);
    assert!(unfetched.stdout.is_empty());

    let unfetched_json = cli.run(&["usage", "plan", "--json"]).await?;
    assert_eq!(unfetched_json.exit, ExitClass::NoUsageSnapshot);
    assert_eq!(unfetched_json.value()?["spend_plan"], json!([]));
    Ok(())
}

#[tokio::test]
async fn usage_plan_renders_schedule_filters_and_handles_missing_and_expired_snapshots()
-> TestResult {
    use std::time::Duration;

    use serde_json::json;

    guard(async {
        let missing_world = World::builder().build()?;
        pin_usage_view_clock(&missing_world.clock);
        let missing_cli = Harness::new(&missing_world);
        check_missing_and_unfetched_plan(&missing_cli).await?;

        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let (codex, claude, _openai) = seed_plan_fleet(&cli)?;

        let plain = cli.run(&["usage", "plan"]).await?;
        plain.ok()?;
        assert!(!plain.stdout.contains('\u{1b}'));
        assert!(plain.stderr.is_empty());
        assert!(plain.stdout.contains("Spend when"));
        assert!(!plain.stdout.contains("Running clients"));
        assert!(!plain.stdout.contains("Other clients"));
        assert!(plain.stdout.contains("Now: "));
        assert!(plain.stdout.contains("Wait for reset, then burn weekly"));
        assert!(plain.stdout.contains("[API key]"));

        let plan_json = cli.run(&["usage", "plan", "--json"]).await?;
        plan_json.ok()?;
        let pre_json = cli.run(&["usage", "--json", "plan"]).await?;
        pre_json.ok()?;
        assert_eq!(plan_json.stdout, pre_json.stdout);
        let parsed = plan_json.value()?;
        assert_eq!(parsed["schema"], json!(jackin_usage::export::EXPORT_SCHEMA));
        assert_eq!(parsed["generated_at"], json!(USAGE_VIEW_NOW));
        let entries = parsed["spend_plan"].as_array().ok_or("spend_plan array")?;
        assert_eq!(entries.len(), 3);
        let codex_id = codex.to_string();
        let codex_entry = entries
            .iter()
            .find(|entry| entry["account_id"] == codex_id)
            .ok_or("missing codex plan")?;
        let phases = codex_entry["phases"].as_array().ok_or("codex phases")?;
        assert_eq!(
            phases
                .iter()
                .map(|phase| phase["kind"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["burn", "redeem_reset"]
        );
        assert_eq!(codex_entry["start"], json!("from"));
        assert_eq!(
            codex_entry["available_at"],
            json!(USAGE_VIEW_NOW + 24 * HOUR)
        );

        let overview_json = cli.run(&["usage", "--json"]).await?.value()?;
        assert_eq!(overview_json["spend_plan"], parsed["spend_plan"]);
        assert!(
            overview_json["spend_plan"]
                .as_array()
                .ok_or("overview spend_plan")?
                .iter()
                .flat_map(|entry| entry["phases"].as_array().into_iter().flatten())
                .any(|phase| phase["kind"] == "spend_balance")
        );

        let by_provider = cli
            .run(&["usage", "plan", "--provider", "openai-platform", "--json"])
            .await?;
        by_provider.ok()?;
        let provider_plans = by_provider.value()?;
        let provider_arr = provider_plans["spend_plan"]
            .as_array()
            .ok_or("provider spend_plan")?;
        assert_eq!(provider_arr.len(), 1);
        assert_eq!(
            provider_arr[0]["account"],
            json!("no email · openai-prepaid")
        );

        let by_provider_text = cli
            .run(&["usage", "plan", "--provider", "openai-platform"])
            .await?;
        by_provider_text.ok()?;
        assert!(by_provider_text.stdout.contains("openai-prepaid"));
        assert!(!by_provider_text.stdout.contains("Claude"));

        let by_account = cli
            .run(&["usage", "plan", "--account", &claude.to_string(), "--json"])
            .await?;
        by_account.ok()?;
        let account_arr = by_account.value()?["spend_plan"]
            .as_array()
            .cloned()
            .ok_or("account spend_plan")?;
        assert_eq!(account_arr.len(), 1);
        assert_eq!(account_arr[0]["account"], json!("no email · claude-work"));

        for args in [
            &["usage", "plan", "--provider", "bogus"][..],
            &["usage", "plan", "--provider", "kimi"][..],
            &[
                "usage",
                "plan",
                "--account",
                "00000000-0000-0000-0000-000000000000",
            ][..],
        ] {
            let bad = cli.run(args).await?;
            assert_eq!(bad.exit, ExitClass::Usage, "{args:?}");
            assert!(bad.stdout.is_empty(), "{args:?}: {}", bad.stdout);
        }

        world.clock.advance(Duration::from_hours(6 * 24));
        let expired_text = cli.run(&["usage", "plan"]).await?;
        expired_text.ok()?;
        assert_eq!(
            expired_text.stdout,
            "No spendable windows or expiring balances.\n"
        );
        let expired_json = cli.run(&["usage", "plan", "--json"]).await?;
        expired_json.ok()?;
        assert_eq!(expired_json.value()?["spend_plan"], json!([]));
        Ok(())
    })
    .await
}

fn serve_zai_support_routes(server: &jackin_testkit::UsageServer) {
    use jackin_core::Provider;
    use jackin_testkit::{Method, Route};

    for (route, body) in [
        ("/api/biz/subscription/list", r#"{"data":[]}"#),
        (
            "/api/biz/customer-package-reset/list?targetType=PERSONAL",
            r#"{"data":{}}"#,
        ),
        (
            "/api/biz/boosterPack/usage/remaining",
            r#"{"success":true,"data":{}}"#,
        ),
    ] {
        server.serve(Provider::Zai, Method::Get, route, Route::json(200, body));
    }
}

#[tokio::test]
async fn usage_refresh_json_populates_spend_plan_and_omits_failed_accounts() -> TestResult {
    use std::sync::Arc;
    use std::time::Duration;

    use jackin_core::{CriticalWrite, Provider, Secret};
    use jackin_testkit::{Method, Route, UsageServer};
    use jackin_usage::accounts::{CandidateIdentity, CredentialVault, UsageProvider};
    use jackin_usage::connected::KeyConnection;
    use serde_json::json;

    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let server = UsageServer::start().await?;
        let vault: Arc<dyn CredentialVault> = Arc::new(jackin_testkit::MemoryVault::default());
        let mut cli = Harness::new(&world);
        cli.usage_endpoints = server.endpoints();
        cli.usage_vault = Arc::clone(&vault);

        let mut db = AccountRegistry::with_vault(&db_path(&cli)?, vault)?;
        let zai_key = Secret::new("zai-secret".into());
        let zai = db.add(
            &CriticalWrite::begin(),
            UsageProvider::Zai,
            None,
            "zai-work",
            &CandidateIdentity::api_key(&zai_key),
            &KeyConnection::Zai.encode(&zai_key)?,
        )?;
        let openai = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "openai-skip",
            "org-skip",
        )?;
        db.put_snapshot(
            openai,
            db.version(openai)?,
            USAGE_VIEW_NOW - 60,
            &json!({
                "resources": {
                    "prepaid": {
                        "kind": "balance",
                        "label": "Prepaid",
                        "unit": "USD",
                        "available": 100.0,
                        "expiresAt": USAGE_VIEW_NOW + 4 * HOUR
                    }
                }
            }),
        )?;
        drop(db);

        let reset_ms = (USAGE_VIEW_NOW + 6 * HOUR) * 1_000;
        server.serve(
            Provider::Zai,
            Method::Get,
            "/api/monitor/usage/quota/limit",
            Route::json(
                200,
                &json!({
                    "success": true,
                    "code": 200,
                    "data": {
                        "limits": [{
                            "type": "TOKENS_LIMIT",
                            "unit": 6,
                            "number": 1,
                            "percentage": 12,
                            "nextResetTime": reset_ms
                        }]
                    }
                })
                .to_string(),
            )
            .requires_header("authorization", "Bearer zai-secret"),
        );
        serve_zai_support_routes(&server);

        let first = cli.run(&["usage", "refresh", "--json"]).await?;
        first.ok()?;
        let first_json = first.value()?;
        let first_ids: Vec<&str> = first_json["spend_plan"]
            .as_array()
            .ok_or("first spend_plan")?
            .iter()
            .filter_map(|entry| entry["account_id"].as_str())
            .collect();
        let zai_str = zai.to_string();
        let openai_str = openai.to_string();
        assert!(first_ids.contains(&zai_str.as_str()), "{first_json}");
        assert!(first_ids.contains(&openai_str.as_str()), "{first_json}");

        world.clock.advance(Duration::from_secs(3_600));
        server.replace(
            Provider::Zai,
            Method::Get,
            "/api/monitor/usage/quota/limit",
            Route::json(500, r#"{"error":"upstream failed"}"#),
        );

        let second = cli.run(&["usage", "refresh", "--json"]).await?;
        assert_eq!(second.exit, ExitClass::Failure);
        let second_json = second.value()?;
        let second_ids: Vec<&str> = second_json["spend_plan"]
            .as_array()
            .ok_or("second spend_plan")?
            .iter()
            .filter_map(|entry| entry["account_id"].as_str())
            .collect();
        assert!(!second_ids.contains(&zai_str.as_str()), "{second_json}");
        assert!(second_ids.contains(&openai_str.as_str()), "{second_json}");

        check_single_failing_zai(&zai_key).await
    })
    .await
}

async fn check_single_failing_zai(zai_key: &jackin_core::Secret) -> Result<(), Failure> {
    use std::sync::Arc;

    use jackin_core::{CriticalWrite, Provider};
    use jackin_testkit::{Method, Route, UsageServer};
    use jackin_usage::accounts::{CandidateIdentity, CredentialVault, UsageProvider};
    use jackin_usage::connected::KeyConnection;

    let only_world = World::builder().build()?;
    pin_usage_view_clock(&only_world.clock);
    let only_server = UsageServer::start().await?;
    let only_vault: Arc<dyn CredentialVault> = Arc::new(jackin_testkit::MemoryVault::default());
    let mut only_cli = Harness::new(&only_world);
    only_cli.usage_endpoints = only_server.endpoints();
    only_cli.usage_vault = Arc::clone(&only_vault);
    let mut only_db = AccountRegistry::with_vault(&db_path(&only_cli)?, only_vault)?;
    only_db.add(
        &CriticalWrite::begin(),
        UsageProvider::Zai,
        None,
        "zai-fail",
        &CandidateIdentity::api_key(zai_key),
        &KeyConnection::Zai.encode(zai_key)?,
    )?;
    drop(only_db);
    only_server.serve(
        Provider::Zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::json(500, r#"{"error":"upstream failed"}"#),
    );
    serve_zai_support_routes(&only_server);

    let single_fail = only_cli.run(&["usage", "refresh", "--json"]).await?;
    assert_eq!(single_fail.exit, ExitClass::Failure);
    let single_fail_json = single_fail.value()?;
    assert!(
        single_fail_json.get("spend_plan").is_none(),
        "{single_fail_json}"
    );
    Ok(())
}
