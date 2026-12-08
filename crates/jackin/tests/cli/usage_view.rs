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
        assert_eq!(report["schema"], 3);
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
        assert_eq!(report["schema"], 3);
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
            assert_eq!(parsed["schema"], 3);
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
    let budget =
        db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "budget", "org-budget")?;
    let usage =
        db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "work", "org-work")?;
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
                    "expiresAt": USAGE_VIEW_NOW + 30 * 24 * HOUR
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
                "expiresAt": USAGE_VIEW_NOW + 30 * 24 * HOUR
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
                    "resetsAt": USAGE_VIEW_NOW + 30 * 24 * HOUR
                }
            }
        }),
    )?;
    Ok((budget, usage))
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
                "rank": 1, "parallel_count": 2, "account_id": budget,
                "kind": "expiring_balance", "provider": "OpenAI Platform", "account": "budget",
                "spendable": "200 USD · Prepaid", "deadline": "24 Nov (in 1h 0m)",
                "deadline_at": USAGE_VIEW_NOW + HOUR, "run": "parallel (2)",
                "recommendation": "1. Spend 200 USD before Today 23:37",
                "steps": [
                    {
                        "kind": "expiring_balance",
                        "spendable": "200 USD · Prepaid",
                        "deadline": "24 Nov (in 1h 0m)",
                        "deadline_at": USAGE_VIEW_NOW + HOUR,
                        "recommendation": "1. Spend 200 USD before Today 23:37"
                    },
                    {
                        "kind": "reset_credit",
                        "spendable": "2 ready full resets",
                        "deadline": "25 Nov (in 6h 0m)",
                        "deadline_at": USAGE_VIEW_NOW + 6 * HOUR,
                        "recommendation": "2. Claim & burn before expiry"
                    }
                ]
            },
            {
                "rank": 1, "parallel_count": 2, "account_id": usage,
                "kind": "quota_window", "provider": "OpenAI Platform", "account": "work",
                "spendable": "Weekly 90% used", "deadline": "in 3h 0m · Wed 01:37",
                "deadline_at": USAGE_VIEW_NOW + 3 * HOUR, "run": "parallel (2)",
                "recommendation": "Low slack; save for bursts"
            }
        ]);
        let commands = [
            &["usage", "--json"][..],
            &["usage", "snapshot", "--json"][..],
        ];
        for args in commands {
            let ran = cli.run(args).await?;
            ran.ok()?;
            let parsed: Value = serde_json::from_str(&ran.stdout)?;
            assert_eq!(parsed["spend_priority"], expected, "{args:?}");
        }

        let account = usage.to_string();
        let ran = cli
            .run(&["usage", "snapshot", "--json", "--account", &account])
            .await?;
        ran.ok()?;
        let parsed: Value = serde_json::from_str(&ran.stdout)?;
        let mut single = expected[1].clone();
        single["parallel_count"] = json!(1);
        single["run"] = json!("now");
        assert_eq!(parsed["spend_priority"], json!([single]));

        let ran = cli
            .run(&["usage", "details", "--json", "--account", &account])
            .await?;
        ran.ok()?;
        let parsed: Value = serde_json::from_str(&ran.stdout)?;
        assert!(parsed.get("spend_priority").is_none());

        world.clock.advance(Duration::from_hours(7));
        for args in commands {
            let ran = cli.run(args).await?;
            ran.ok()?;
            let parsed: Value = serde_json::from_str(&ran.stdout)?;
            assert_eq!(parsed["accounts"].as_array().map(Vec::len), Some(2));
            assert!(parsed.get("spend_priority").is_none(), "{args:?}");
        }
        Ok(())
    })
    .await
}
