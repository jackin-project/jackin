// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::owned_usage::BOARD;
use jackin_core::{CriticalWrite, SecretBytes};
use jackin_testkit::{
    ConsoleRig, MemoryVault, Rig, TestResult, USAGE_VIEW_NOW, guard, pin_usage_view_clock,
};
use jackin_usage::accounts::{AccountRegistry, CandidateIdentity, DATABASE_PATH, UsageProvider};
use serde_json::json;
use termrock::core::id::WidgetId;

async fn seed_profiles(home: &std::path::Path) -> TestResult {
    let claude_dir = home.join(".claude2");
    tokio::fs::create_dir_all(&claude_dir).await?;
    tokio::fs::write(
        claude_dir.join(".credentials.json"),
        br#"{"claudeAiOauth":{"accessToken":"CANARY-SECRET-CLAUDE-TOKEN"}}"#,
    )
    .await?;
    tokio::fs::write(
        claude_dir.join(".claude.json"),
        br#"{"oauthAccount":{"accountUuid":"acct-1","emailAddress":"work@example.com"}}"#,
    )
    .await?;
    tokio::fs::write(
        claude_dir.join("stats-cache.json"),
        br#"{"totalSessions":14,"totalMessages":200,"dailyActivity":[{"date":"2026-11-23","messageCount":25,"sessionCount":3}]}"#,
    )
    .await?;

    let codex_dir = home.join(".codex");
    tokio::fs::create_dir_all(&codex_dir).await?;
    tokio::fs::write(
        codex_dir.join("auth.json"),
        br#"{"tokens":{"access_token":"CANARY-SECRET-CODEX-TOKEN","account_id":"codex-acct-1"}}"#,
    )
    .await?;

    let omp_work = home.join(".omp/profiles/work");
    tokio::fs::create_dir_all(&omp_work).await?;
    tokio::fs::write(omp_work.join("config.yml"), b"model: claude-sonnet-4-5\n").await?;
    Ok(())
}

fn seed_accounts(path: &std::path::Path) -> TestResult {
    let mut db = AccountRegistry::with_vault(path, MemoryVault::shared())?;
    let email = jackin_usage::accounts::Email::parse("work@example.com").ok_or("email")?;
    let _claude_id = db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::Claude,
        Some((&email, jackin_usage::accounts::EmailSource::Provider)),
        "",
        &CandidateIdentity::OAuth(Some("work@example.com".to_owned())),
        &SecretBytes::new(vec![1]),
        (
            USAGE_VIEW_NOW,
            &json!({
                "resources": {
                    "weekly": {
                        "kind": "quota",
                        "label": "Weekly",
                        "remaining_fraction": 0.85,
                        "resets_at": USAGE_VIEW_NOW + 86_400
                    }
                }
            }),
        ),
    )?;
    let _openai_id = db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::OpenAiPlatform,
        None,
        "acct-a",
        &CandidateIdentity::BrowserSnapshot("org-acct-a".to_owned()),
        &SecretBytes::new(vec![1]),
        (
            USAGE_VIEW_NOW,
            &json!({
                "resources": {
                    "credits": {
                        "kind": "balance",
                        "label": "Prepaid credits",
                        "remaining": 2500,
                        "exponent": 2,
                        "currency": "USD",
                        "expires_at": USAGE_VIEW_NOW + 3 * 86_400
                    }
                }
            }),
        ),
    )?;
    let _gcp_id = db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::GoogleCloudBilling,
        None,
        "gcp-main",
        &CandidateIdentity::BrowserSnapshot("012345-ABCDEF-678901".to_owned()),
        &SecretBytes::new(vec![1]),
        (
            USAGE_VIEW_NOW,
            &json!({
                "resources": {
                    "spend": {
                        "kind": "spend",
                        "label": "Month spend",
                        "used": 1200,
                        "exponent": 2,
                        "currency": "USD"
                    }
                }
            }),
        ),
    )?;
    Ok(())
}

async fn focus_id(console: &mut ConsoleRig, id: WidgetId) -> TestResult {
    for _ in 0..32 {
        if console.console().app().shell.focus.current() == Some(id) {
            return Ok(());
        }
        console.keys("tab")?;
        console.settle().await?;
    }
    Err(format!("cannot focus {id:?}:\n{}", console.screen()).into())
}

async fn activate_id(console: &mut ConsoleRig, id: WidgetId) -> TestResult {
    focus_id(console, id).await?;
    console.keys("enter")?;
    console.settle().await
}

#[tokio::test]
async fn unified_screen_hides_sentinel_and_renders_clean_provider_labels_and_local_profiles()
-> TestResult {
    guard(async {
        let rig = Rig::new().await?;
        rig.world.seed_all(&rig.config).await?;
        let home = rig.world.home().as_path().to_path_buf();
        seed_profiles(&home).await?;

        let mut console = ConsoleRig::builder(&rig.world).build().await?;
        console.skip_intro();
        pin_usage_view_clock(&rig.world.clock);
        console.settle().await?;

        let path = console
            .config()
            .path()
            .as_path()
            .parent()
            .ok_or("config dir")?
            .join(DATABASE_PATH);
        seed_accounts(&path)?;

        console.resize(160, 40);
        console.keys("u")?;
        console.settle().await?;
        let priority_screen = console.screen();
        assert!(
            priority_screen.contains("Accounts & Usage › Priority"),
            "{priority_screen}"
        );
        assert!(
            priority_screen.contains("EXPIRING")
                && priority_screen.contains("OpenAI API")
                && priority_screen.contains("acct-a"),
            "{priority_screen}"
        );
        assert!(
            !priority_screen.contains("OpenAI API · OpenAI"),
            "{priority_screen}"
        );
        assert!(
            !priority_screen.contains("openai-platform"),
            "{priority_screen}"
        );
        assert!(
            !priority_screen.contains("google-cloud-billing"),
            "{priority_screen}"
        );
        assert!(
            !priority_screen.contains("CANARY-SECRET"),
            "{priority_screen}"
        );

        console.keys("2")?;
        console.settle().await?;
        let all_screen = console.screen();
        assert!(
            all_screen.contains("Accounts & Usage › All Accounts"),
            "{all_screen}"
        );
        assert!(
            all_screen.contains("Local profiles: ~/.claude2"),
            "{all_screen}"
        );

        console.keys("3")?;
        console.settle().await?;
        let local_screen = console.screen();
        assert!(
            local_screen.contains("Accounts & Usage › Local Profiles"),
            "{local_screen}"
        );
        assert!(local_screen.contains("Claude Code"), "{local_screen}");
        assert!(local_screen.contains("~/.claude2"), "{local_screen}");
        assert!(local_screen.contains("Codex"), "{local_screen}");
        assert!(local_screen.contains("~/.codex"), "{local_screen}");
        assert!(local_screen.contains("OMP"), "{local_screen}");
        assert!(
            local_screen.contains("~/.omp/profiles/work"),
            "{local_screen}"
        );
        assert!(local_screen.contains("14 sessions"), "{local_screen}");
        assert!(
            local_screen.contains("Claude · work@example.com"),
            "{local_screen}"
        );
        assert!(!local_screen.contains("CANARY-SECRET"), "{local_screen}");

        console.keys("4")?;
        console.settle().await?;
        let exec_screen = console.screen();
        assert!(
            exec_screen.contains("Accounts & Usage › Execution"),
            "{exec_screen}"
        );
        assert!(!exec_screen.contains("Unsupported"), "{exec_screen}");
        assert!(!exec_screen.contains("sentinel"), "{exec_screen}");

        console.keys("esc c 4")?;
        console.settle().await?;
        let c_exec_screen = console.screen();
        assert!(
            c_exec_screen.contains("Accounts & Usage › Execution"),
            "{c_exec_screen}"
        );
        assert!(!c_exec_screen.contains("Unsupported"), "{c_exec_screen}");

        console.keys("2")?;
        console.settle().await?;
        activate_id(&mut console, WidgetId::of(BOARD).sub("more")).await?;
        activate_id(&mut console, WidgetId::of(BOARD).sub("settings")).await?;
        focus_id(&mut console, WidgetId::of(BOARD).sub("conceal_names")).await?;
        console.keys("space")?;
        console.settle().await?;
        activate_id(&mut console, WidgetId::of(BOARD).sub("save")).await?;

        let concealed_all = console.screen();
        assert!(!concealed_all.contains("~/.claude2"), "{concealed_all}");
        assert!(
            !concealed_all.contains("work@example.com"),
            "{concealed_all}"
        );

        console.keys("3")?;
        console.settle().await?;
        let concealed_local = console.screen();
        assert!(concealed_local.contains("profile-"), "{concealed_local}");
        assert!(!concealed_local.contains("~/.claude2"), "{concealed_local}");
        assert!(!concealed_local.contains("~/.codex"), "{concealed_local}");
        assert!(
            !concealed_local.contains("~/.omp/profiles/work"),
            "{concealed_local}"
        );
        assert!(
            !concealed_local.contains("work@example.com"),
            "{concealed_local}"
        );
        Ok(())
    })
    .await
}
