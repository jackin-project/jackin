// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::support::{Failure, Harness, Ran, failed};
use jackin::ExitClass;
use jackin_testkit::{
    SeedRow, TestResult, World, assert_golden, guard, pin_usage_view_clock, seed_usage_rows,
    seed_usage_view, set_usage_identity_blob, truncate_usage_preferences,
};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, UsageProvider};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

const GEMINI_APP_REASON: &str = "chat limits are not tracked; there is no usage source";

fn seeded() -> Result<(World, Harness, Vec<Uuid>), Box<dyn std::error::Error>> {
    let world = World::builder().build()?;
    pin_usage_view_clock(&world.clock);
    let cli = Harness::new(&world);
    let path = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join(DATABASE_PATH);
    let ids = seed_usage_view(&path)?.iter().map(|a| a.id).collect();
    Ok((world, cli, ids))
}

#[tokio::test]
async fn the_providers_table_names_every_provider_and_flags_the_duplicate_connection() -> TestResult
{
    guard(async {
        let (_world, cli, ids) = seeded()?;
        let ran = cli.run(&["usage", "providers"]).await?;
        ran.ok()?;
        assert!(!ran.stdout.contains('\x1b'));
        assert!(ran.stderr.is_empty());
        assert_golden("tests/cli/golden/providers.txt", &ran.stdout, &ids)
    })
    .await
}

#[tokio::test]
async fn an_empty_registry_lists_every_provider_as_not_connected() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let ran = cli.run(&["usage", "providers"]).await?;
        ran.ok()?;
        assert!(!ran.stdout.contains('\x1b'));
        assert_golden("tests/cli/golden/providers-empty.txt", &ran.stdout, &[])
    })
    .await
}

#[tokio::test]
async fn one_provider_prints_its_row_without_the_gemini_info() -> TestResult {
    guard(async {
        let (_world, cli, ids) = seeded()?;
        let ran = cli.run(&["usage", "providers", "antigravity"]).await?;
        ran.ok()?;
        assert!(!ran.stdout.contains('\x1b'));
        assert!(!ran.stdout.contains("Gemini app"));
        assert_golden(
            "tests/cli/golden/providers-antigravity.txt",
            &ran.stdout,
            &ids,
        )?;
        let unknown = cli.run(&["usage", "providers", "gemini-app"]).await?;
        assert_eq!(unknown.exit, ExitClass::Usage);
        assert!(unknown.stdout.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn json_adds_the_info_array_and_keeps_the_provider_keys() -> TestResult {
    guard(async {
        let (_world, cli, _ids) = seeded()?;
        let ran = cli.run(&["usage", "providers", "--json"]).await?;
        ran.ok()?;
        let data: Value = serde_json::from_str(&ran.stdout)?;
        let mut keys: Vec<&str> = data
            .as_object()
            .ok_or("object")?
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["info", "providers", "schema"]);
        assert_eq!(data["schema"], 1);
        let providers = data["providers"].as_array().ok_or("providers")?;
        let listed: Vec<&str> = providers
            .iter()
            .map(|provider| provider["id"].as_str().ok_or("provider id"))
            .collect::<Result<_, _>>()?;
        assert_eq!(
            listed,
            [
                "claude",
                "codex",
                "muse",
                "grok",
                "kimi",
                "zai",
                "minimax",
                "mimo",
                "antigravity",
                "opencode",
                "openrouter"
            ]
        );
        assert!(!data.to_string().to_lowercase().contains("code assist"));
        let claude = providers
            .iter()
            .find(|p| p["id"] == "claude")
            .ok_or("claude")?;
        let mut row: Vec<&str> = claude
            .as_object()
            .ok_or("row")?
            .keys()
            .map(String::as_str)
            .collect();
        row.sort_unstable();
        assert_eq!(row, ["account_count", "id", "name", "status"]);
        assert_eq!(claude["account_count"], 2);
        assert_eq!(claude["status"], "connected");
        let info = data["info"].as_array().ok_or("info")?;
        assert_eq!(info.len(), 1);
        assert_eq!(info[0]["id"], "gemini-app");
        assert_eq!(info[0]["name"], "Gemini app (web)");
        assert_eq!(info[0]["tracked"], false);
        assert_eq!(info[0]["reason"], GEMINI_APP_REASON);
        Ok(())
    })
    .await
}

fn metadata_fixture(
    set: fn(&Path, Uuid) -> Result<(), Failure>,
) -> Result<(World, Harness), Failure> {
    let world = World::builder().build()?;
    let cli = Harness::new(&world);
    let path = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join(DATABASE_PATH);
    let rows = [
        (
            UsageProvider::Claude,
            "Claude first",
            "fixture-claude-first",
        ),
        (
            UsageProvider::Claude,
            "Claude second",
            "fixture-claude-second",
        ),
        (UsageProvider::Grok, "Grok", "fixture-grok"),
    ]
    .map(|(provider, label, identity)| SeedRow {
        provider,
        label,
        identity: Some(identity),
        fetched_at: 1_795_534_000,
        snapshot: json!({"resources":{}}),
        failure: None,
    });
    let accounts = seed_usage_rows(&path, rows.into())?;
    set(&path, accounts.first().ok_or("fixture account")?.id)?;
    Ok((world, cli))
}

fn check_grok_catalog(text: &Ran, json: &Ran) -> TestResult {
    assert!(text.stdout.contains("2 connected · 3 accounts"));
    assert!(
        text.stdout
            .lines()
            .any(|line| line.split_whitespace().eq(["Grok", "grok", "1"]))
    );
    assert!(!text.stdout.contains("Claude"));
    assert_eq!(
        json.value()?,
        json!({
            "schema": 1,
            "providers": [{"id":"grok","name":"Grok","status":"connected","account_count":1}],
            "info": []
        })
    );
    Ok(())
}

#[tokio::test]
async fn provider_catalog_decodes_only_identities_needed_for_text_notes() -> TestResult {
    guard(async {
        let (_world, cli) = metadata_fixture(set_usage_identity_blob)?;
        let text = cli.run(&["usage", "providers", "grok"]).await?;
        let json = cli.run(&["usage", "providers", "grok", "--json"]).await?;
        let aggregate = cli.run(&["usage", "providers", "--json"]).await?;
        let selected_bad = cli.run(&["usage", "providers", "claude"]).await?;
        let aggregate_text = cli.run(&["usage", "providers"]).await?;
        failed(&selected_bad, ExitClass::Failure, &[])?;
        failed(&aggregate_text, ExitClass::Failure, &[])?;
        assert_eq!([text.exit, json.exit, aggregate.exit], [ExitClass::Ok; 3]);
        check_grok_catalog(&text, &json)?;
        let data = aggregate.value()?;
        let rows = data["providers"].as_array().ok_or("providers")?;
        for (provider, count) in [("claude", 2), ("grok", 1)] {
            let row = rows
                .iter()
                .find(|row| row["id"] == provider)
                .ok_or("provider row")?;
            assert_eq!(row["account_count"], count);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn provider_catalog_does_not_decode_account_preferences() -> TestResult {
    guard(async {
        let (_world, cli) = metadata_fixture(truncate_usage_preferences)?;
        let text = cli.run(&["usage", "providers", "grok"]).await?;
        let json = cli.run(&["usage", "providers", "grok", "--json"]).await?;
        let affected = cli.run(&["usage", "providers", "claude", "--json"]).await?;
        assert_eq!([text.exit, json.exit, affected.exit], [ExitClass::Ok; 3]);
        check_grok_catalog(&text, &json)?;
        assert_eq!(affected.value()?["providers"][0]["account_count"], 2);
        Ok(())
    })
    .await
}

const DUPLICATE_NOTE: &str = "same account connected";

#[tokio::test]
async fn two_different_accounts_sharing_a_label_are_not_flagged_as_a_duplicate() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join(DATABASE_PATH);
        let rows = ["first", "second"]
            .map(|_| SeedRow {
                provider: UsageProvider::Claude,
                label: "Work",
                identity: None,
                fetched_at: 1_795_534_000,
                snapshot: json!({"resources":{}}),
                failure: None,
            })
            .into();
        seed_usage_rows(&path, rows)?;
        let ran = cli.run(&["usage", "providers"]).await?;
        ran.ok()?;
        assert!(ran.stdout.contains("Claude"));
        assert!(!ran.stdout.contains(DUPLICATE_NOTE), "{}", ran.stdout);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn one_identity_under_different_labels_is_still_flagged_as_a_duplicate() -> TestResult {
    guard(async {
        let (_world, cli, _ids) = seeded()?;
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join(DATABASE_PATH);
        let registry = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
        let antigravity: Vec<_> = registry
            .list()?
            .into_iter()
            .filter(|a| a.provider == UsageProvider::Antigravity)
            .collect();
        assert_eq!(antigravity.len(), 2);
        registry.rename(antigravity[0].id, "Personal laptop")?;
        registry.rename(antigravity[1].id, "Personal desktop")?;
        drop(registry);
        let ran = cli.run(&["usage", "providers", "antigravity"]).await?;
        ran.ok()?;
        assert!(
            ran.stdout.contains("same account connected twice"),
            "{}",
            ran.stdout
        );
        Ok(())
    })
    .await
}
