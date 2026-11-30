// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::support::{Harness, failed};
use jackin::ExitClass;
use jackin_core::{Clock, Provider, Secret, SecretBytes, Timestamp};
use jackin_testkit::{
    Method, Route, TestResult, UsageServer, World, guard, set_usage_identity_blob,
    truncate_usage_snapshot,
};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, CredentialVault, FailureKind,
    UsageProvider,
};
use jackin_usage::connected::KeyConnection;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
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
async fn openrouter_snapshot_shows_retained_activity_and_fresh_spend() -> TestResult {
    guard(async {
        const PROVIDER: Provider = Provider::Openrouter;
        const KEYS: &str = "/api/v1/keys?include_disabled=true&include_expired=true&offset=0";
        const RECENT: &str = "/api/v1/activity?date=2025-12-31";
        const SNAPSHOT: &[&str] = &["usage", "snapshot", "--provider", "openrouter"];
        const SNAPSHOT_JSON: &[&str] = &["usage", "snapshot", "--provider", "openrouter", "--json"];
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let now = world.clock.now();
        let observed_at = Timestamp(now.0 - 600);
        let server = UsageServer::start().await?;
        let endpoints = server.endpoints();
        let method = KeyConnection::OpenRouter;
        let key = Secret::new("fixture-router".into());
        for (path, body) in [
            ("/api/v1/key", r#"{"data":{"is_management_key":true}}"#),
            ("/api/v1/credits", r#"{"data":{"total_credits":30,"total_usage":10}}"#),
            (KEYS, r#"{"data":[]}"#),
            (
                "/api/v1/activity",
                r#"{"data":[{"date":"2025-12-30","model":"fixture-activity-model","usage":1,"prompt_tokens":13,"completion_tokens":17}]}"#,
            ),
        ] {
            server.serve(PROVIDER, Method::Get, path, Route::json(200, body));
        }
        let first = method
            .read_with_policy(&endpoints, &key, observed_at, None, false)
            .await?;
        server.replace(
            PROVIDER,
            Method::Get,
            "/api/v1/credits",
            Route::json(200, r#"{"data":{"total_credits":30,"total_usage":12}}"#),
        );
        server.replace(
            PROVIDER,
            Method::Get,
            KEYS,
            Route::json(200, r#"{"data":[{"usage_daily":4.75,"usage_weekly":9,"usage_monthly":11}]}"#),
        );
        server.serve(
            PROVIDER,
            Method::Get,
            RECENT,
            Route::json(503, r#"{"error":"fixture-activity-failure"}"#),
        );
        let retained = method
            .read_with_policy(&endpoints, &key, now, Some(&first), false)
            .await?;
        let root = cli.config_path.as_path().parent().ok_or("config directory")?;
        let mut db =
            AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), Arc::new(WriteOnly))?;
        let id = db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::OpenRouter,
            "Router",
            &CandidateIdentity::api_key(&key),
            &method.encode(&key)?,
            (now.0, &retained),
        )?;

        let output = cli.run(SNAPSHOT_JSON).await?;
        output.ok()?;
        let snapshot: Value = serde_json::from_str(&output.stdout)?;
        let row = &snapshot["accounts"][0];
        assert_eq!(snapshot["schema"], 1);
        assert_eq!(row["stale"], false);
        assert_eq!(row["fetched_at"], now.0);
        assert!(row.get("failure").is_none(), "{row}");
        assert_eq!(row["usage"]["resources"]["balance"]["available"], "18");
        assert_eq!(
            row["usage"]["activity_freshness"],
            json!({"outcome":"failed","read_at":observed_at.0,"last_failed_at":now.0})
        );
        assert!(row["usage"].get("activity").is_none(), "{row}");
        for private in ["fixture-activity-model", "fixture-activity-failure"] {
            assert!(!output.stdout.contains(private), "{}", output.stdout);
        }

        let text = cli.run(SNAPSHOT).await?;
        text.ok()?;
        for expected in [
            "today 4.75 USD",
            "yesterday 30",
            "Activity refresh failed",
            "Activity as of 2025-12-31",
            &observed_at.rfc3339(),
            &now.rfc3339(),
        ] {
            assert!(text.stdout.contains(expected), "{expected}: {}", text.stdout);
        }

        server.replace(
            PROVIDER,
            Method::Get,
            RECENT,
            Route::json(
                200,
                r#"{"data":[{"date":"2025-12-31","model":"fixture-activity-model","usage":2,"prompt_tokens":23,"completion_tokens":27}]}"#,
            ),
        );
        world.clock.advance(Duration::from_secs(60));
        let recovered_at = world.clock.now();
        let recovered = method
            .read_with_policy(&endpoints, &key, recovered_at, Some(&retained), false)
            .await?;
        db.put_snapshot(id, db.version(id)?, recovered_at.0, &recovered)?;
        let output = cli.run(SNAPSHOT_JSON).await?;
        output.ok()?;
        let snapshot: Value = serde_json::from_str(&output.stdout)?;
        assert_eq!(
            snapshot["accounts"][0]["usage"]["activity_freshness"],
            json!({"outcome":"refreshed","read_at":recovered_at.0})
        );
        let text = cli.run(SNAPSHOT).await?;
        text.ok()?;
        assert!(text.stdout.contains("yesterday 50"), "{}", text.stdout);
        assert!(!text.stdout.contains("Activity refresh failed"), "{}", text.stdout);
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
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
            "Personal",
            &CandidateIdentity::OAuth(None),
            &secret,
        )?;
        db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::OpenCode,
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
        assert!(overview.stdout.contains(
            "Work · plan not reported                               stale · fetched 10m ago"
        ));
        assert!(
            overview
                .stdout
                .contains("Session          ░░░░░░░░   0% used  reset not reported")
        );
        assert!(overview.stdout.contains(
            "Personal · plan not reported                         waiting for first refresh"
        ));
        assert!(overview.stdout.contains(
            "Hidden workspace · plan not reported                  failed · fetched <1m ago"
        ));
        assert!(overview.stdout.contains("    ! Reconnect this workspace\n"));
        assert!(
            overview
                .stdout
                .contains("FAILING     OpenCode · Hidden workspace")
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
        assert!(concealed.stdout.contains("  Account 1 · plan not reported"));
        assert!(concealed.stdout.lines().any(|line| {
            line.starts_with("  Account 2 · plan not reported")
                && line.ends_with("waiting for first refresh")
        }));
        assert!(concealed.stdout.contains("  Account 3 · plan not reported"));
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
        assert_eq!(snapshot["schema"], 1);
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
async fn scoped_cached_usage_ignores_unselected_snapshots() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join(jackin_usage::accounts::DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, Arc::new(WriteOnly))?;
        let secret = SecretBytes::new(vec![]);
        let now = world.clock.now().0;
        let add = |db: &mut AccountRegistry, provider, label, used| {
            db.add_with_snapshot(
                &jackin_core::CriticalWrite::begin(),
                provider,
                label,
                &CandidateIdentity::OAuth(None),
                &secret,
                (
                    now,
                    &json!({"resources":{"session":{"kind":"consumption","unit":"percent","used":used,"limit":100}}}),
                ),
            )
        };
        let truncated = add(&mut db, UsageProvider::Claude, "First", 11)?;
        let gap = add(&mut db, UsageProvider::Claude, "Remove me", 12)?;
        let sibling = add(&mut db, UsageProvider::Claude, "Sibling", 27)?;
        let other = add(&mut db, UsageProvider::Grok, "Other", 46)?;
        db.remove(gap)?;
        let mut settings = db.dashboard_settings()?;
        settings.conceal_names = true;
        db.set_dashboard_settings(&settings)?;
        drop(db);
        truncate_usage_snapshot(&path, truncated)?;

        let truncated = truncated.to_string();
        let sibling = sibling.to_string();
        let other = other.to_string();
        for command in ["details", "snapshot"] {
            for (filter, id, concealed, label, used) in [
                (
                    &["--provider", "grok"][..],
                    other.as_str(),
                    "Account 3",
                    "Other",
                    46,
                ),
                (&["--account", &sibling], &sibling, "Account 2", "Sibling", 27),
                (
                    &["--provider", "claude", "--account", &sibling],
                    &sibling,
                    "Account 2",
                    "Sibling",
                    27,
                ),
            ] {
                let mut args = vec!["usage", command];
                args.extend_from_slice(filter);
                let text = cli.run(&args).await?;
                text.ok()?;
                assert!(text.stdout.contains("1 account · 1 provider"), "{}", text.stdout);
                assert!(text.stdout.contains(concealed), "{}", text.stdout);
                assert!(!text.stdout.contains(label), "{}", text.stdout);
                assert!(text.stdout.contains(&format!("{used}% used")), "{}", text.stdout);
                assert!(command != "details" || text.stdout.contains(id), "{}", text.stdout);

                args.push("--json");
                let json = cli.run(&args).await?;
                json.ok()?;
                let data = json.value()?;
                let rows = data["accounts"].as_array().ok_or("accounts")?;
                assert_eq!(rows.len(), 1);
                let row = &rows[0];
                assert_eq!(row["account"]["id"], id);
                assert_eq!(
                    row["account"]["label"],
                    if command == "details" { concealed } else { label }
                );
                assert_eq!(row["usage"]["resources"]["session"]["used"], used);
            }

            for format in [&[][..], &["--json"]] {
                let mut args = vec!["usage", command];
                args.extend_from_slice(format);
                failed(&cli.run(&args).await?, ExitClass::Failure, &[])?;
                let mut corrupt = args.clone();
                corrupt.extend_from_slice(&["--account", &truncated]);
                failed(&cli.run(&corrupt).await?, ExitClass::Failure, &[])?;
                args.extend_from_slice(&["--provider", "grok", "--account", &sibling]);
                failed(
                    &cli.run(&args).await?,
                    ExitClass::Usage,
                    &["no matching usage account"],
                )?;
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scoped_usage_details_ignore_unselected_identity_rows() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join(jackin_usage::accounts::DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, Arc::new(WriteOnly))?;
        let secret = SecretBytes::new(vec![]);
        let now = world.clock.now().0;
        let add = |db: &mut AccountRegistry, provider, label, identity: &str, used| {
            db.add_with_snapshot(
                &jackin_core::CriticalWrite::begin(),
                provider,
                label,
                &CandidateIdentity::OAuth(Some(identity.to_owned())),
                &secret,
                (
                    now,
                    &json!({"resources":{"session":{"kind":"consumption","unit":"percent","used":used,"limit":100}}}),
                ),
            )
        };
        let valid = add(&mut db, UsageProvider::Grok, "Selected account", "fixture-good", 27)?;
        let malformed = add(&mut db, UsageProvider::Claude, "Other account", "fixture-other", 46)?;
        drop(db);
        set_usage_identity_blob(&path, malformed)?;

        let by_provider = cli.run(&["usage", "details", "--provider", "grok"]).await?;
        let by_account = cli.run(&["usage", "details", "--account", &valid.to_string()]).await?;
        let rejected = cli.run(&["usage", "details", "--account", &malformed.to_string()]).await?;
        failed(&rejected, ExitClass::Failure, &[])?;

        assert_eq!([by_provider.exit, by_account.exit], [ExitClass::Ok; 2]);
        for report in [by_provider, by_account] {
            assert!(report.stdout.contains("1 account · 1 provider"));
            assert!(report.stdout.contains("Selected account"));
            assert!(report.stdout.contains("Session"));
            assert!(report.stdout.contains("27% used"));
            assert!(!report.stdout.contains("Other account"));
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
