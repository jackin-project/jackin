// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::support::Harness;
use jackin::ExitClass;
use jackin_core::{Clock, SecretBytes};
use jackin_testkit::{TestResult, World, guard};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, CredentialVault, Email, EmailSource,
    FailureKind, UsageProvider,
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug)]
struct WriteOnly;

impl CredentialVault for WriteOnly {
    fn store(&self, _: Uuid, _: &SecretBytes) -> Result<(), ConnectionError> {
        Ok(())
    }
    fn load(&self, _: Uuid) -> Result<SecretBytes, ConnectionError> {
        Err(ConnectionError::MissingCredential)
    }
    fn delete(&self, _: Uuid) -> Result<(), ConnectionError> {
        Ok(())
    }
}

#[tokio::test]
async fn offline_snapshot_filters_accounts_and_preserves_absence_and_zero() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let empty = cli.run(&["usage", "--json"]).await?;
        assert_eq!(empty.exit, ExitClass::NoUsageSnapshot);
        assert_eq!(
            serde_json::from_str::<Value>(&empty.stdout)?["accounts"],
            json!([])
        );
        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let mut db =
            AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), Arc::new(WriteOnly))?;
        let secret = SecretBytes::new(vec![]);
        let now = world.clock.now().0;
        let id = db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Claude,
            None,
            "Work",
            &CandidateIdentity::OAuth(None),
            &secret,
            (now - 600, &json!({
                "nextGrantId":"private-receipt",
                "resources":{"session":{"kind":"consumption","unit":"percent","used":0,"limit":100}}
            })),
        )?;
        let pending = db.add(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Grok,
            None,
            "Personal",
            &CandidateIdentity::OAuth(None),
            &secret,
        )?;
        db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::OpenCode,
            None,
            "Hidden workspace",
            &CandidateIdentity::OAuth(None),
            &secret,
            (
                now,
                &json!({"notice":"Reconnect this workspace","resources":{}}),
            ),
        )?;
        drop(db);
        let overview = cli.run(&["usage"]).await?;
        overview.ok()?;
        assert!(!overview.stdout.contains('\u{1b}'));
        assert!(overview.stdout.contains("Claude  "));
        assert!(overview.stdout.contains("Work"));
        assert!(
            overview
                .stdout
                .contains("Session          ░░░░░░░░   0% used       -  not reported")
        );
        assert!(overview.stdout.contains("Personal"));
        assert!(overview.stdout.contains("Hidden workspace"));
        assert!(overview.stdout.contains("    ! Reconnect this workspace\n"));
        assert!(
            overview
                .stdout
                .contains("FAILING     OpenCode · no email · Hidden workspace")
        );
        assert_eq!(
            overview.stdout.matches("Reconnect this workspace").count(),
            2
        );
        assert!(overview.stderr.is_empty(), "{}", overview.stderr);
        let db =
            AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), Arc::new(WriteOnly))?;
        let mut settings = db.dashboard_settings()?;
        settings.conceal_names = true;
        db.set_dashboard_settings(&settings)?;
        drop(db);
        let concealed = cli.run(&["usage"]).await?;
        concealed.ok()?;
        assert!(!concealed.stdout.contains('\u{1b}'));
        assert!(concealed.stdout.contains("  Account 1"));
        assert!(concealed.stdout.lines().any(|line| {
            line.starts_with("  Account 2") && line.ends_with("waiting for first refresh")
        }));
        assert!(concealed.stdout.contains("  Account 3"));
        for output in [&concealed.stdout, &concealed.stderr] {
            assert!(
                !output.contains("Personal")
                    && !output.contains("Hidden workspace")
                    && !output.contains("Reconnect this workspace")
            );
        }
        let all = cli.run(&["usage", "--json"]).await?;
        all.ok()?;
        let snapshot: Value = serde_json::from_str(&all.stdout)?;
        assert_eq!(snapshot["schema"], 3);
        assert_eq!(snapshot["generated_at"], now);
        assert_eq!(
            snapshot["accounts"][1]["account"]["id"],
            pending.to_string()
        );
        assert!(snapshot["accounts"][1]["usage"].is_null());
        let selected = cli
            .run(&[
                "usage",
                "snapshot",
                "--provider",
                "claude",
                "--account",
                &id.to_string(),
                "--json",
            ])
            .await?;
        selected.ok()?;
        assert!(selected.stderr.is_empty());
        assert!(!selected.stdout.contains("private-receipt"));
        let selected: Value = serde_json::from_str(&selected.stdout)?;
        assert_eq!(selected["accounts"].as_array().map(Vec::len), Some(1));
        let row = &selected["accounts"][0];
        assert_eq!(row["account"]["id"], id.to_string());
        assert_eq!(row["stale"], true);
        assert_eq!(row["expires_at"], now);
        assert_eq!(row["usage"]["resources"]["session"]["used"], 0);
        for provider in ["gemini", "unknown"] {
            let result = cli
                .run(&["usage", "snapshot", "--provider", provider])
                .await?;
            assert_eq!(result.exit, ExitClass::Usage);
            assert!(result.stdout.is_empty());
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn provider_catalog_includes_disconnected_subscriptions_and_counts_each_account() -> TestResult
{
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join(jackin_usage::accounts::DATABASE_PATH);
        let empty = cli.run(&["usage", "providers", "--json"]).await?;
        empty.ok()?;
        let data: Value = serde_json::from_str(&empty.stdout)?;
        let providers = data["providers"].as_array().ok_or("providers")?;
        for id in [
            "claude",
            "codex",
            "muse",
            "grok",
            "kimi",
            "zai",
            "minimax",
            "mimo",
            "opencode",
            "antigravity",
        ] {
            let row = providers
                .iter()
                .find(|p| p["id"] == id)
                .ok_or("missing provider")?;
            assert_eq!(row["status"], "not_connected");
            assert_eq!(row["account_count"], 0);
        }
        let missing = cli.run(&["usage", "providers", "gemini"]).await?;
        assert_eq!(missing.exit, ExitClass::Usage);
        assert!(missing.stdout.is_empty());
        assert!(!path.exists());
        jackin_testkit::seed_usage_profile(&path, world.clock.now().0, true)?;
        let overview = cli.run(&["usage", "--json"]).await?;
        overview.ok()?;
        let data: Value = serde_json::from_str(&overview.stdout)?;
        for id in ["claude", "codex"] {
            let rows = data["providers"].as_array().ok_or("overview providers")?;
            let row = rows.iter().find(|p| p["id"] == id).ok_or("provider")?;
            assert_eq!(row["account_count"], 2);
            assert_eq!(row["status"], "connected");
            let text = cli.run(&["usage", "providers", id]).await?;
            text.ok()?;
            let row_text = text
                .stdout
                .lines()
                .find(|line| line.split_whitespace().any(|word| word == id))
                .ok_or("provider row")?;
            assert!(row_text.trim_end().ends_with(" 2"));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn control_bytes_in_a_failure_message_never_reach_the_text_report() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let mut db =
            AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), Arc::new(WriteOnly))?;
        let now = world.clock.now().0;
        let id = db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Claude,
            None,
            "Work",
            &CandidateIdentity::OAuth(None),
            &SecretBytes::new(vec![]),
            (now, &json!({"resources":{"session":{"kind":"consumption","unit":"percent","used":5,"limit":100}}})),
        )?;
        let version = db.version(id)?;
        db.record_failure(
            id,
            version,
            now,
            FailureKind::Service,
            None,
            "\u{1b}[31mdenied\u{1b}]0;owned\u{7} by upstream",
        )?;
        drop(db);
        for args in [&["usage"][..], &["usage", "snapshot"][..]] {
            let ran = cli.run(args).await?;
            ran.ok()?;
            assert!(!ran.stdout.contains('\u{1b}'), "{}", ran.stdout);
            assert!(!ran.stdout.contains('\u{7}'), "{}", ran.stdout);
            assert!(ran.stdout.contains("denied"), "{}", ran.stdout);
        }
        Ok(())
    })
    .await
}

fn seed_conceal_fixture(
    db_path: &std::path::Path,
    now: i64,
) -> Result<Uuid, super::support::Failure> {
    let mut db = AccountRegistry::with_vault(db_path, Arc::new(WriteOnly))?;
    let hidden_email: Email = "hidden@example.com".parse()?;
    let claude_id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        Some((&hidden_email, EmailSource::Provider)),
        "Secret Nick",
        &CandidateIdentity::OAuth(None),
        &SecretBytes::new(vec![]),
        (
            now,
            &json!({
                "plan": "Max",
                "resources": {
                    "weekly": {"kind": "consumption", "unit": "percent", "used": 80, "limit": 100, "resetsAt": now + 3600}
                }
            }),
        ),
    )?;
    let version = db.version(claude_id)?;
    db.record_failure(
        claude_id,
        version,
        now,
        FailureKind::Service,
        None,
        "SECRET_CANARY_FAILURE for hidden@example.com",
    )?;
    let router_id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::OpenRouter,
        None,
        "",
        &CandidateIdentity::api_key(&jackin_core::Secret::new("or-secret".into())),
        &SecretBytes::new(vec![]),
        (
            now,
            &json!({
                "plan": "Pay-as-you-go",
                "resources": {
                    "budget": {"kind": "consumption", "unit": "usd", "used": 1.25, "limit": 10.0}
                },
                "period_spend": {
                    "today": {"spend": "1.25", "byokSpend": "0"}
                }
            }),
        ),
    )?;
    let codex_email: Email = "spend.codex@example.com".parse()?;
    db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        Some((&codex_email, EmailSource::Provider)),
        "Spend Nick",
        &CandidateIdentity::OAuth(Some("org-spend".into())),
        &SecretBytes::new(vec![]),
        (
            now,
            &json!({
                "plan": "Plus",
                "resources": {
                    "weekly": {"kind": "consumption", "unit": "percent", "used": 20, "limit": 100, "resetsAt": now + 3600}
                }
            }),
        ),
    )?;
    let mut settings = db.dashboard_settings()?;
    settings.conceal_names = false;
    db.set_dashboard_settings(&settings)?;
    Ok(router_id)
}

#[tokio::test]
async fn conceal_names_hides_emails_sources_and_missing_email_hints_across_all_outputs()
-> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let db_path = root.join("usage/accounts.sqlite3");
        let router_id = seed_conceal_fixture(&db_path, world.clock.now().0)?;

        for args in [
            &["usage"][..],
            &["usage", "--json"][..],
            &["usage", "snapshot", "--json"][..],
            &["usage", "details", "--json"][..],
            &["account", "usage", "ls"][..],
            &["account", "usage", "ls", "--json"][..],
        ] {
            let ran = cli.run(args).await?;
            ran.ok()?;
            assert!(
                ran.stdout.contains("hidden@example.com"),
                "{args:?}: {}",
                ran.stdout
            );
        }
        let open_ls = cli.run(&["account", "usage", "ls"]).await?;
        open_ls.ok()?;
        assert!(
            open_ls.stdout.contains("has no email"),
            "{}",
            open_ls.stdout
        );
        assert!(open_ls.stdout.contains("Secret Nick"), "{}", open_ls.stdout);
        let open_details = cli.run(&["usage", "details", "--json"]).await?;
        open_details.ok()?;
        assert!(
            open_details.stdout.contains("SECRET_CANARY_FAILURE"),
            "{}",
            open_details.stdout
        );

        let db = AccountRegistry::with_vault(&db_path, Arc::new(WriteOnly))?;
        let mut settings = db.dashboard_settings()?;
        settings.conceal_names = true;
        db.set_dashboard_settings(&settings)?;
        drop(db);

        for args in [
            &["usage"][..],
            &["usage", "--json"][..],
            &["usage", "snapshot", "--json"][..],
            &["usage", "details", "--json"][..],
            &["account", "usage", "ls"][..],
            &["account", "usage", "ls", "--json"][..],
        ] {
            let ran = cli.run(args).await?;
            ran.ok()?;
            for forbidden in [
                "hidden@example.com",
                "Secret Nick",
                "spend.codex@example.com",
                "Spend Nick",
                "SECRET_CANARY_FAILURE",
                "has no email",
                "set-email",
                "no email",
            ] {
                assert!(
                    !ran.stdout.contains(forbidden),
                    "{args:?} leaked {forbidden:?}: {}",
                    ran.stdout
                );
            }
        }

        let usage_json: Value = serde_json::from_str(&cli.run(&["usage", "--json"]).await?.stdout)?;
        for row in usage_json["accounts"].as_array().ok_or("usage accounts")? {
            assert!(row["account"]["email"].is_null(), "{row}");
            assert!(row["account"]["email_source"].is_null(), "{row}");
        }
        let spend_priority = usage_json["spend_priority"]
            .as_array()
            .ok_or("spend_priority array")?;
        assert!(!spend_priority.is_empty(), "{usage_json}");
        for item in spend_priority {
            let account = item["account"].as_str().unwrap_or_default();
            assert!(account.starts_with("Account "), "{item}");
        }
        let spend_plan = usage_json["spend_plan"]
            .as_array()
            .ok_or("spend_plan array")?;
        assert!(!spend_plan.is_empty(), "{usage_json}");
        for item in spend_plan {
            let account = item["account"].as_str().unwrap_or_default();
            assert!(account.starts_with("Account "), "{item}");
        }

        let snap_json: Value =
            serde_json::from_str(&cli.run(&["usage", "snapshot", "--json"]).await?.stdout)?;
        for row in snap_json["accounts"]
            .as_array()
            .ok_or("snapshot accounts")?
        {
            assert!(row["account"]["email"].is_null(), "{row}");
            assert!(row["account"]["email_source"].is_null(), "{row}");
        }

        let details_json: Value =
            serde_json::from_str(&cli.run(&["usage", "details", "--json"]).await?.stdout)?;
        for row in details_json["accounts"]
            .as_array()
            .ok_or("details accounts")?
        {
            assert!(row["account"]["email"].is_null(), "{row}");
            assert!(row["account"]["email_source"].is_null(), "{row}");
        }
        assert!(
            details_json["accounts"][0]["outcome"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("Current usage unavailable.")),
            "{details_json}"
        );
        assert!(
            !details_json["accounts"][1]["account"]["id"]
                .as_str()
                .unwrap_or("")
                .is_empty(),
            "{router_id}"
        );

        let ls_json: Value =
            serde_json::from_str(&cli.run(&["account", "usage", "ls", "--json"]).await?.stdout)?;
        for row in ls_json.as_array().ok_or("ls accounts")? {
            assert!(row["email"].is_null(), "{row}");
            assert!(row["email_source"].is_null(), "{row}");
            assert!(
                row["label"]
                    .as_str()
                    .unwrap_or_default()
                    .starts_with("Account "),
                "{row}"
            );
        }
        Ok(())
    })
    .await
}

struct SeededNoticeCliIds {
    grok: Uuid,
    muse: Uuid,
    opencode: Uuid,
    blank: Uuid,
    zai: Uuid,
}

fn seed_notice_cli_accounts(
    db: &mut AccountRegistry,
    now: i64,
) -> Result<SeededNoticeCliIds, Box<dyn std::error::Error>> {
    let secret = SecretBytes::new(vec![]);
    let grok = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Grok,
        None,
        "Team Grok",
        &CandidateIdentity::OAuth(None),
        &secret,
        (
            now,
            &json!({
                "plan": "Team",
                "notice": "Grok team accounts have no personal quota.",
                "resources": {}
            }),
        ),
    )?;
    let muse = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Muse,
        None,
        "No Sub Muse",
        &CandidateIdentity::OAuth(None),
        &secret,
        (
            now,
            &json!({
                "notice": "No Muse Code subscription on this account.",
                "resources": {}
            }),
        ),
    )?;
    let opencode = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::OpenCode,
        None,
        "No Go OpenCode",
        &CandidateIdentity::OAuth(None),
        &secret,
        (
            now,
            &json!({
                "notice": "No OpenCode Go subscription on this account.",
                "resources": {}
            }),
        ),
    )?;
    let blank = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Grok,
        None,
        "Blank Notice",
        &CandidateIdentity::OAuth(None),
        &secret,
        (
            now,
            &json!({
                "notice": "   ",
                "resources": {}
            }),
        ),
    )?;
    let zai = db.add(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Zai,
        None,
        "Z.AI",
        &CandidateIdentity::api_key(&jackin_core::Secret::new("zai-secret".into())),
        &secret,
    )?;
    let zai_ver = db.version(zai)?;
    db.record_failure(
        zai,
        zai_ver,
        now,
        FailureKind::Limitation,
        None,
        "no active GLM Coding Plan",
    )?;
    Ok(SeededNoticeCliIds {
        grok,
        muse,
        opencode,
        blank,
        zai,
    })
}

fn find_exported_account(report: &Value, id: Uuid) -> Result<Value, String> {
    let accounts = report["accounts"]
        .as_array()
        .ok_or_else(|| "accounts".to_owned())?;
    accounts
        .iter()
        .find(|entry| entry["account"]["id"] == id.to_string())
        .cloned()
        .ok_or_else(|| format!("missing {id}"))
}

#[tokio::test]
async fn notice_snapshots_export_ok_json_while_refresh_failures_stay_failed() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let mut db =
            AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), Arc::new(WriteOnly))?;
        let ids = seed_notice_cli_accounts(&mut db, world.clock.now().0)?;
        drop(db);

        for args in [
            &["usage", "--json"][..],
            &["usage", "snapshot", "--json"][..],
            &["usage", "details", "--json"][..],
        ] {
            let ran = cli.run(args).await?;
            ran.ok()?;
            let report: Value = serde_json::from_str(&ran.stdout)?;

            let grok = find_exported_account(&report, ids.grok)?;
            assert_eq!(grok["stale"], false, "{args:?}: {grok}");
            assert_eq!(grok["outcome"], json!({"state": "ok"}), "{args:?}: {grok}");
            assert_eq!(grok["usage"]["plan"], "Team", "{args:?}: {grok}");
            assert_eq!(
                grok["usage"]["notice"], "Grok team accounts have no personal quota.",
                "{args:?}: {grok}"
            );

            let muse = find_exported_account(&report, ids.muse)?;
            assert_eq!(muse["stale"], false, "{args:?}: {muse}");
            assert_eq!(muse["outcome"], json!({"state": "ok"}), "{args:?}: {muse}");
            assert_eq!(
                muse["usage"]["notice"], "No Muse Code subscription on this account.",
                "{args:?}: {muse}"
            );

            let opencode = find_exported_account(&report, ids.opencode)?;
            assert_eq!(opencode["stale"], false, "{args:?}: {opencode}");
            assert_eq!(
                opencode["outcome"],
                json!({"state": "ok"}),
                "{args:?}: {opencode}"
            );
            assert_eq!(
                opencode["usage"]["notice"], "No OpenCode Go subscription on this account.",
                "{args:?}: {opencode}"
            );

            let blank = find_exported_account(&report, ids.blank)?;
            assert_eq!(blank["stale"], false, "{args:?}: {blank}");
            assert_eq!(
                blank["outcome"],
                json!({"state": "ok"}),
                "{args:?}: {blank}"
            );
            assert!(blank["usage"].get("notice").is_none(), "{args:?}: {blank}");

            let zai = find_exported_account(&report, ids.zai)?;
            assert_eq!(zai["outcome"]["state"], "failed", "{args:?}: {zai}");
            assert_eq!(zai["outcome"]["kind"], "limitation", "{args:?}: {zai}");
            assert_eq!(
                zai["outcome"]["message"], "no active GLM Coding Plan",
                "{args:?}: {zai}"
            );
            assert_eq!(
                zai["outcome"]["recovery"], "retry_or_wait",
                "{args:?}: {zai}"
            );
        }

        let text = cli.run(&["usage"]).await?;
        text.ok()?;
        for expected in [
            "Grok team accounts have no personal quota.",
            "No Muse Code subscription on this account.",
            "No OpenCode Go subscription on this account.",
            "no active GLM Coding Plan",
            "FAILING     Z.AI",
        ] {
            assert!(text.stdout.contains(expected), "{}", text.stdout);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn notice_snapshots_honor_conceal_names_and_failure_precedence() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let db_path = root.join("usage/accounts.sqlite3");
        let mut db = AccountRegistry::with_vault(&db_path, Arc::new(WriteOnly))?;
        let now = world.clock.now().0;
        let ids = seed_notice_cli_accounts(&mut db, now)?;
        let grok_ver = db.version(ids.grok)?;
        db.record_failure(
            ids.grok,
            grok_ver,
            now,
            FailureKind::Network,
            None,
            "connection timed out",
        )?;
        let mut settings = db.dashboard_settings()?;
        settings.conceal_names = true;
        db.set_dashboard_settings(&settings)?;
        drop(db);

        for args in [
            &["usage", "--json"][..],
            &["usage", "snapshot", "--json"][..],
            &["usage", "details", "--json"][..],
        ] {
            let ran = cli.run(args).await?;
            ran.ok()?;
            assert!(
                !ran.stdout.contains("Team Grok") && !ran.stdout.contains("No Sub Muse"),
                "{args:?}: {}",
                ran.stdout
            );
            let report: Value = serde_json::from_str(&ran.stdout)?;
            let grok = find_exported_account(&report, ids.grok)?;
            assert_eq!(grok["stale"], true, "{args:?}: {grok}");
            assert_eq!(grok["outcome"]["state"], "failed", "{args:?}: {grok}");
            assert_eq!(
                grok["outcome"]["recovery"], "retry_or_wait",
                "{args:?}: {grok}"
            );
            assert_eq!(
                grok["usage"]["notice"], "Grok team accounts have no personal quota.",
                "{args:?}: {grok}"
            );

            let muse = find_exported_account(&report, ids.muse)?;
            assert_eq!(muse["stale"], false, "{args:?}: {muse}");
            assert_eq!(muse["outcome"], json!({"state": "ok"}), "{args:?}: {muse}");
            assert_eq!(
                muse["usage"]["notice"], "No Muse Code subscription on this account.",
                "{args:?}: {muse}"
            );
        }

        let text = cli.run(&["usage"]).await?;
        text.ok()?;
        assert!(
            !text.stdout.contains("Team Grok") && !text.stdout.contains("No Sub Muse"),
            "{}",
            text.stdout
        );
        assert!(
            text.stdout.contains("Current usage unavailable."),
            "{}",
            text.stdout
        );
        Ok(())
    })
    .await
}
