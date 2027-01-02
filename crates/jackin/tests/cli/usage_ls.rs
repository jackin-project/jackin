// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use super::support::{Failure, Harness};
use jackin::ExitClass;
use jackin_testkit::{
    TestResult, World, assert_golden, guard, pin_usage_view_clock, seed_usage_view,
};
use jackin_usage::accounts::DATABASE_PATH;
use serde_json::Value;
use uuid::Uuid;

const LEGACY_KEYS: [&str; 5] = ["id", "provider", "label", "position", "preferences"];

fn seeded(world: &World, harness: &Harness) -> Result<Vec<Uuid>, Failure> {
    pin_usage_view_clock(&world.clock);
    let path = harness
        .config_path
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    Ok(seed_usage_view(&path)?
        .into_iter()
        .map(|account| account.id)
        .collect())
}

#[tokio::test]
async fn ls_prints_the_connection_table_without_escapes_or_stderr_noise() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        let ids = seeded(&world, &harness)?;
        let ran = harness.run(&["account", "usage", "ls"]).await?;
        ran.ok()?;
        assert!(!ran.stdout.contains('\u{1b}'));
        assert!(ran.stderr.is_empty(), "{}", ran.stderr);
        assert_golden("tests/cli/golden/ls.txt", &ran.stdout, &ids)
    })
    .await
}

#[tokio::test]
async fn ls_wide_adds_fetch_time_ids_and_the_last_error() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        let ids = seeded(&world, &harness)?;
        let ran = harness.run(&["account", "usage", "ls", "--wide"]).await?;
        ran.ok()?;
        assert!(!ran.stdout.contains('\u{1b}'));
        assert!(ran.stdout.lines().all(|line| !line.ends_with(' ')));
        for id in &ids {
            assert!(
                ran.stdout.contains(&id.hyphenated().to_string()),
                "missing id {id}"
            );
        }
        assert!(ran.stdout.contains("HTTP 403 SERVICE_DISABLED"));
        assert_golden("tests/cli/golden/ls-wide.txt", &ran.stdout, &ids)
    })
    .await
}

#[tokio::test]
async fn ls_json_keeps_the_existing_keys_and_adds_the_readable_fields() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        let ids = seeded(&world, &harness)?;
        let ran = harness.run(&["account", "usage", "ls", "--json"]).await?;
        ran.ok()?;
        let rows = ran.value()?;
        let rows = rows.as_array().ok_or("rows")?;
        assert_eq!(rows.len(), ids.len());
        for row in rows {
            for key in LEGACY_KEYS {
                assert!(row.get(key).is_some(), "missing {key}: {row}");
            }
            for key in [
                "provider_name",
                "plan",
                "fetched_at",
                "status",
                "last_error",
                "duplicate_of",
            ] {
                assert!(row.get(key).is_some(), "missing {key}: {row}");
            }
        }
        let failing = rows
            .iter()
            .find(|row| row["status"] == "failing")
            .ok_or("failing row")?;
        assert_eq!(failing["last_error"], "HTTP 403 SERVICE_DISABLED");
        assert_eq!(failing["provider_name"], "Google AI");
        let twin = rows
            .iter()
            .find(|row| row["provider"] == "antigravity" && row["id"] != failing["id"])
            .ok_or("twin row")?;
        assert_eq!(failing["duplicate_of"], serde_json::json!([twin["id"]]));
        assert_eq!(twin["duplicate_of"], serde_json::json!([failing["id"]]));
        assert_eq!(twin["status"], "stale");
        assert_eq!(twin["last_error"], Value::Null);
        let claude = rows
            .iter()
            .find(|row| row["provider"] == "claude")
            .ok_or("claude row")?;
        assert_eq!(claude["plan"], "Ultra");
        assert_eq!(claude["duplicate_of"], serde_json::json!([]));
        assert!(claude["fetched_at"].is_i64());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ls_with_no_connections_says_so_and_json_stays_an_empty_array() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        let text = harness.run(&["account", "usage", "ls"]).await?;
        text.ok()?;
        assert_eq!(
            text.stdout,
            "No usage accounts connected.\nConnect one: jackin account usage connect <provider>\n"
        );
        let json = harness.run(&["account", "usage", "ls", "--json"]).await?;
        json.ok()?;
        assert_eq!(json.value()?, Value::Array(Vec::new()));
        assert_eq!(text.exit, ExitClass::Ok);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ls_shows_browser_capture_flag_and_refresh_guidance() -> TestResult {
    use jackin_core::Clock;
    use jackin_usage::accounts::{AccountRegistry, FailureKind, UsageProvider};

    guard(async {
        let world = World::builder().build()?;
        let now = world.clock.now().0;
        let harness = Harness::new(&world);
        let path = harness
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
            "org-ls-test",
        )?;

        let waiting = harness.run(&["account", "usage", "ls"]).await?;
        waiting.ok()?;
        assert!(
            waiting.stdout.contains("browser-capture"),
            "{}",
            waiting.stdout
        );
        assert!(
            waiting.stdout.contains(
                "browser-capture accounts refresh while the browser extension is connected"
            ),
            "{}",
            waiting.stdout
        );

        let json = harness.run(&["account", "usage", "ls", "--json"]).await?;
        json.ok()?;
        let rows = json.value()?;
        assert_eq!(rows[0]["acquisition"], "browser_capture");
        assert_eq!(rows[0]["status"], "waiting");

        let version = db.version(id)?;
        db.put_snapshot(
            id,
            version,
            now - 60,
            &serde_json::json!({
                "resources": {
                    "credits": {"kind":"balance","unit":"usd","available":10.0}
                }
            }),
        )?;
        let fresh = harness.run(&["account", "usage", "ls"]).await?;
        fresh.ok()?;
        assert!(
            !fresh.stdout.contains(
                "browser-capture accounts refresh while the browser extension is connected"
            ),
            "{}",
            fresh.stdout
        );

        db.record_failure(
            id,
            version,
            now,
            FailureKind::Parse,
            Some(60),
            "invalid currency",
        )?;
        let wide = harness.run(&["account", "usage", "ls", "--wide"]).await?;
        wide.ok()?;
        let expected_cmd = format!("jackin usage capture {id}");
        assert!(wide.stdout.contains("needs capture:"), "{}", wide.stdout);
        assert!(wide.stdout.contains(&expected_cmd), "{}", wide.stdout);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ls_refresh_guidance_names_the_path_each_waiting_account_uses() -> TestResult {
    use jackin_core::{Clock, CriticalWrite, Secret};
    use jackin_usage::accounts::{AccountRegistry, UsageProvider};
    use jackin_usage::profile_capture::ensure_private_profile_dir;

    guard(async {
        let world = World::builder().build()?;
        let now = world.clock.now().0;
        let harness = Harness::new(&world);
        let path = harness
            .config_path
            .as_path()
            .parent()
            .ok_or("config dir")?
            .join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, Arc::clone(&harness.usage_vault))?;
        let anthropic = db.add_browser_snapshot_account(
            UsageProvider::AnthropicPlatform,
            None,
            "Console",
            "5f0c8a52-6f0e-4a6e-9d43-1f2b7d0a9c11",
        )?;
        let guidance = async || -> Result<String, Failure> {
            let ran = harness.run(&["account", "usage", "ls"]).await?;
            ran.ok()?;
            Ok(ran.stdout.split_whitespace().collect::<Vec<_>>().join(" "))
        };

        let signed_out = guidance().await?;
        assert!(
            signed_out.contains("through the isolated browser profile; capture with"),
            "{signed_out}"
        );
        assert!(
            signed_out.contains("sign in to the profile first with jackin usage login <id>"),
            "{signed_out}"
        );
        assert!(!signed_out.contains("extension"), "{signed_out}");

        let openai = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "Platform",
            "org-ls-route",
        )?;
        let mixed = guidance().await?;
        assert!(
            mixed.contains(
                "through the isolated browser profile or the connected browser extension"
            ),
            "{mixed}"
        );

        let profile = ensure_private_profile_dir(&path, openai)?;
        std::fs::write(profile.join("jackin-login-verified"), b"")?;
        let verified = guidance().await?;
        assert!(
            verified.contains("through the isolated browser profile; capture with"),
            "{verified}"
        );
        assert!(!verified.contains("extension"), "{verified}");

        db.set_admin_key(
            &CriticalWrite::begin(),
            anthropic,
            &Secret::new("sk-ant-admin01-test".into()),
        )?;
        let version = db.version(anthropic)?;
        db.put_snapshot(
            anthropic,
            version,
            now - 7 * 24 * 60 * 60,
            &serde_json::json!({
                "resources": {
                    "platformCredits": {"baseline_available_minor": 1000.0}
                }
            }),
        )?;
        let admin = guidance().await?;
        assert!(
            admin.contains("through the Admin API or the isolated browser profile"),
            "{admin}"
        );
        Ok(())
    })
    .await
}

fn seed_initial_set_email_accounts(
    db_path: &std::path::Path,
    vault: Arc<dyn jackin_usage::accounts::CredentialVault>,
    now: i64,
) -> Result<(Uuid, Uuid), Failure> {
    use jackin_core::{CriticalWrite, Secret, SecretBytes};
    use jackin_usage::accounts::{
        AccountRegistry, CandidateIdentity, Email, EmailSource, UsageProvider,
    };
    use jackin_usage::connected::KeyConnection;

    let snapshot = serde_json::json!({"resources":{"weekly":{"kind":"consumption","unit":"percent","used":10,"limit":100}}});
    let w = CriticalWrite::begin();
    let mut db = AccountRegistry::with_vault(db_path, vault)?;
    let zai_id = db.add_with_snapshot(
        &w,
        UsageProvider::Zai,
        None,
        "default",
        &CandidateIdentity::api_key(&Secret::new("k1".into())),
        &KeyConnection::Zai.encode(&Secret::new("k1".into()))?,
        (now, &snapshot),
    )?;
    let claude_email: Email = "claude@example.com".parse()?;
    let claude_id = db.add_with_snapshot(
        &w,
        UsageProvider::Claude,
        Some((&claude_email, EmailSource::Provider)),
        "claude@example.com",
        &CandidateIdentity::OAuth(Some("org-c".into())),
        &SecretBytes::new(b"{}".to_vec()),
        (now, &snapshot),
    )?;
    Ok((zai_id, claude_id))
}

#[tokio::test]
async fn set_email_cli_updates_user_account_rejects_provider_and_never_echoes_invalid_email()
-> TestResult {
    use jackin_core::Clock;

    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        let now = world.clock.now().0;
        let root = harness
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let db_path = root.join(DATABASE_PATH);
        let vault = Arc::clone(&harness.usage_vault);
        let (zai_id, claude_id) =
            seed_initial_set_email_accounts(&db_path, Arc::clone(&vault), now)?;

        let ls_before = harness.run(&["account", "usage", "ls"]).await?;
        ls_before.ok()?;
        assert!(
            ls_before.stdout.contains("no email"),
            "{}",
            ls_before.stdout
        );
        assert!(
            ls_before
                .stdout
                .contains("1 account has no email: jackin account usage set-email <id> <email>"),
            "{}",
            ls_before.stdout
        );
        let ls_wide = harness.run(&["account", "usage", "ls", "--wide"]).await?;
        ls_wide.ok()?;
        assert!(
            ls_wide.stdout.contains(&format!(
                "! Z.AI has no email:\n  jackin account usage set-email {zai_id} <email>"
            )),
            "{}",
            ls_wide.stdout
        );

        let zai_arg = zai_id.to_string();
        let set_zai = harness
            .run(&[
                "account",
                "usage",
                "set-email",
                &zai_arg,
                "ALICE@EXAMPLE.COM",
            ])
            .await?;
        set_zai.ok()?;

        let ls_after = harness.run(&["account", "usage", "ls"]).await?;
        ls_after.ok()?;
        assert!(
            !ls_after.stdout.contains("has no email"),
            "{}",
            ls_after.stdout
        );

        let ls_json = harness.run(&["account", "usage", "ls", "--json"]).await?;
        ls_json.ok()?;
        let ls_doc: Value = serde_json::from_str(&ls_json.stdout)?;
        let zai_ls = ls_doc
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == zai_arg))
            .ok_or("missing zai in ls json")?;
        assert_eq!(zai_ls["email"], "alice@example.com");
        assert_eq!(zai_ls["email_source"], "user");
        assert_eq!(zai_ls["label"], "");

        let usage_json = harness.run(&["usage", "--json"]).await?;
        usage_json.ok()?;
        let usage_doc: Value = serde_json::from_str(&usage_json.stdout)?;
        let zai_usage = usage_doc["accounts"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["account"]["id"] == zai_arg))
            .ok_or("missing zai in usage json")?;
        assert_eq!(zai_usage["account"]["email"], "alice@example.com");
        assert_eq!(zai_usage["account"]["email_source"], "user");

        verify_set_email_rejections_and_labels(&harness, &db_path, vault, zai_id, claude_id).await
    })
    .await
}

async fn verify_set_email_rejections_and_labels(
    harness: &Harness,
    db_path: &std::path::Path,
    vault: Arc<dyn jackin_usage::accounts::CredentialVault>,
    zai_id: Uuid,
    claude_id: Uuid,
) -> TestResult {
    use jackin_core::{CriticalWrite, Secret};
    use jackin_usage::accounts::{AccountRegistry, CandidateIdentity, UsageProvider};
    use jackin_usage::connected::KeyConnection;

    let w = CriticalWrite::begin();
    let (zai_custom_id, or_dup_id) = {
        let mut db = AccountRegistry::with_vault(db_path, vault)?;
        let zai_custom_id = db.add(
            &w,
            UsageProvider::Zai,
            None,
            "Custom",
            &CandidateIdentity::api_key(&Secret::new("k2".into())),
            &KeyConnection::Zai.encode(&Secret::new("k2".into()))?,
        )?;
        let or_dup_id = db.add(
            &w,
            UsageProvider::OpenRouter,
            None,
            "prod@example.com",
            &CandidateIdentity::api_key(&Secret::new("k3".into())),
            &KeyConnection::OpenRouter.encode(&Secret::new("k3".into()))?,
        )?;
        (zai_custom_id, or_dup_id)
    };
    harness
        .run(&[
            "account",
            "usage",
            "set-email",
            &zai_custom_id.to_string(),
            "work.zai@example.com",
        ])
        .await?
        .ok()?;
    harness
        .run(&[
            "account",
            "usage",
            "set-email",
            &or_dup_id.to_string(),
            "PROD@EXAMPLE.COM",
        ])
        .await?
        .ok()?;

    let provider_fail = harness
        .run(&[
            "account",
            "usage",
            "set-email",
            &claude_id.to_string(),
            "override@example.com",
        ])
        .await?;
    assert_ne!(provider_fail.exit, ExitClass::Ok);

    let unknown_id = Uuid::new_v4().to_string();
    let unknown_fail = harness
        .run(&[
            "account",
            "usage",
            "set-email",
            &unknown_id,
            "missing@example.com",
        ])
        .await?;
    assert_ne!(unknown_fail.exit, ExitClass::Ok);

    let zai_arg = zai_id.to_string();
    let invalid = harness
        .run(&[
            "account",
            "usage",
            "set-email",
            &zai_arg,
            "not-an-email-CANARY",
        ])
        .await?;
    assert_ne!(invalid.exit, ExitClass::Ok);
    assert!(!invalid.stdout.contains("CANARY"), "{}", invalid.stdout);
    assert!(!invalid.stderr.contains("CANARY"), "{}", invalid.stderr);

    let final_json = harness.run(&["account", "usage", "ls", "--json"]).await?;
    final_json.ok()?;
    let final_doc: Value = serde_json::from_str(&final_json.stdout)?;
    let rows = final_doc.as_array().ok_or("accounts array")?;
    let find_row = |id: Uuid| {
        let s = id.to_string();
        rows.iter().find(|row| row["id"] == s).ok_or("missing row")
    };
    assert_eq!(find_row(claude_id)?["email"], "claude@example.com");
    assert_eq!(find_row(claude_id)?["email_source"], "provider");
    assert_eq!(find_row(zai_id)?["email"], "alice@example.com");
    assert_eq!(find_row(zai_custom_id)?["email"], "work.zai@example.com");
    assert_eq!(find_row(zai_custom_id)?["label"], "Custom");
    assert_eq!(find_row(or_dup_id)?["email"], "prod@example.com");
    assert_eq!(find_row(or_dup_id)?["label"], "");
    Ok(())
}

#[tokio::test]
async fn ls_hints_keep_the_organization_they_were_printed_in() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let harness = Harness::new(&world);
        seeded(&world, &harness)?;
        let rows = harness.run(&["account", "usage", "ls", "--json"]).await?;
        rows.ok()?;
        let rows = rows.value()?;
        let duplicated = rows
            .as_array()
            .ok_or("rows")?
            .iter()
            .find(|row| row["status"] == "failing")
            .and_then(|row| row["email"].as_str())
            .ok_or("failing email")?
            .to_owned();
        harness.run(&["org", "create", "alpha"]).await?.ok()?;
        harness
            .run(&["org", "assign", "alpha", &duplicated])
            .await?
            .ok()?;
        let scoped = harness
            .run(&["account", "usage", "ls", "--org", "alpha"])
            .await?;
        scoped.ok()?;
        let flat = scoped
            .stdout
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let hints = flat.matches("jackin account usage ls --wide").count();
        assert!(hints > 0, "{}", scoped.stdout);
        assert_eq!(
            flat.matches("jackin account usage ls --wide --org alpha")
                .count(),
            hints,
            "{}",
            scoped.stdout
        );
        let everyone = harness.run(&["account", "usage", "ls"]).await?;
        everyone.ok()?;
        assert!(!everyone.stdout.contains("--org"), "{}", everyone.stdout);
        Ok(())
    })
    .await
}
