// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin::ExitClass;
use jackin_core::{FileMode, HostPath};
use jackin_testkit::{TestResult, World, guard, pin_usage_view_clock};
use serde_json::Value;

#[tokio::test]
async fn usage_local_lists_profiles_and_json_never_leaks_secrets() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        pin_usage_view_clock(&world.clock);

        let claude_dir = world.home().as_path().join(".claude");
        world
            .fs
            .create_dir_all(&HostPath::parse(&claude_dir)?)
            .await?;
        world
            .fs
            .write_new(
                &HostPath::parse(&claude_dir.join("stats-cache.json"))?,
                br#"{"totalSessions": 7, "dailyModelTokens": [{"date": "2026-11-20", "tokensByModel": {"claude-sonnet-4-5": 120000}}]}"#,
                FileMode(0o600),
            )
            .await?;
        world
            .fs
            .write_new(
                &HostPath::parse(&claude_dir.join("settings.json"))?,
                br#"{"env": {"ANTHROPIC_AUTH_TOKEN": "CANARY_CLI_SECRET"}}"#,
                FileMode(0o600),
            )
            .await?;

        let harness = super::support::Harness::new(&world);
        let ran = harness.run(&["usage", "local"]).await?;
        ran.ok()?;
        assert!(ran.stdout.contains("Claude Code"), "{}", ran.stdout);
        assert!(ran.stdout.contains("~/.claude"), "{}", ran.stdout);
        assert!(!ran.stdout.contains("CANARY_CLI_SECRET"));

        let json_ran = harness
            .run(&["usage", "local", "--tool", "claude-code", "--json"])
            .await?;
        json_ran.ok()?;
        assert!(!json_ran.stdout.contains("CANARY_CLI_SECRET"));
        let val: Value = json_ran.value()?;
        let profiles = val["profiles"].as_array().ok_or("profiles array")?;
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["tool"], "claude-code");
        assert_eq!(profiles[0]["display_path"], "~/.claude");

        let bad = harness.run(&["usage", "local", "--tool", "unknown-tool"]).await?;
        assert_ne!(bad.exit, ExitClass::Ok);
        Ok(())
    })
    .await
}
