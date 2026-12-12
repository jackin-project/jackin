// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use super::owned_usage::{BOARD, activate, focus, select_reading};
use super::support::Lab;
use jackin_console::screens::Go;
use jackin_core::Clock;
use jackin_testkit::{ProfileAccount, TestResult, seed_usage_profile};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH};

async fn profile(
    openrouter: bool,
) -> Result<(Lab, Vec<ProfileAccount>), Box<dyn std::error::Error>> {
    let mut lab = Lab::open().await?;
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    let entries = seed_usage_profile(&path, lab.rig.world.clock.now().0, openrouter)?;
    let db =
        AccountRegistry::open_read_only_with_vault(&path, jackin_testkit::MemoryVault::shared())?
            .ok_or("missing fixture registry")?;
    let rows = db.list()?;
    assert!(entries.iter().zip(rows).all(|(e, stored)| {
        e.id == stored.id
            && e.stored_label == stored.label
            && e.email.as_deref()
                == stored
                    .email
                    .as_ref()
                    .map(jackin_usage::accounts::Email::as_str)
    }));
    lab.console.resize(80, 24);
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    Ok((lab, entries))
}

async fn rows(lab: &mut Lab) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    lab.step("home").await?;
    let mut seen = Vec::new();
    for _ in 0..128 {
        let shown = lab.console.screen();
        let lines: Vec<&str> = shown.lines().collect();
        let index = lines
            .iter()
            .position(|line| line.contains('▎'))
            .ok_or_else(|| format!("selected reading missing\n{shown}"))?;
        let mut row = lines[index].to_owned();
        if let Some(next) = lines.get(index + 1) {
            let trimmed = next.replace('│', " ").trim().to_owned();
            let has_value = ["used", "USD", "SGD", "credits"]
                .iter()
                .any(|word| next.contains(word));
            if !trimmed.is_empty() && !has_value && !next.contains('─') {
                row.push(' ');
                row.push_str(&trimmed);
            }
        }
        let row = row.as_str();
        if seen.last().is_some_and(|previous| previous == row) {
            return Ok(seen);
        }
        seen.push(row.to_owned());
        lab.step("down").await?;
    }
    Err("last reading never reached".into())
}

async fn inspect(lab: &mut Lab, position: usize) -> TestResult {
    lab.step("home").await?;
    for _ in 0..position {
        lab.console.keys("down")?;
    }
    lab.step("enter").await
}

async fn toggle_unification(lab: &mut Lab) -> TestResult {
    activate(lab, BOARD, "more").await?;
    activate(lab, BOARD, "settings").await?;
    for target in ["unify_claude", "unify_chatgpt"] {
        focus(lab, BOARD, target).await?;
        lab.step("space").await?;
    }
    activate(lab, BOARD, "save").await
}

fn position(
    rows: &[String],
    label: &str,
    value: &str,
) -> Result<usize, Box<dyn std::error::Error>> {
    rows.iter()
        .position(|line| line.contains(label) && line.contains(value))
        .ok_or_else(|| format!("missing {label} / {value}\n{}", rows.join("\n")).into())
}

async fn assert_reading_detail(lab: &mut Lab, title: &str, detail: &str) -> TestResult {
    let appears = |screen: &str| screen.contains(title) && screen.contains(detail);
    let mut screen = lab.console.screen_at(110, 60);
    if appears(&screen) {
        return Ok(());
    }
    for index in 0..14 {
        select_reading(lab, index).await?;
        screen = lab.console.screen_at(110, 60);
        if appears(&screen) {
            return Ok(());
        }
        activate(lab, BOARD, "save").await?;
    }
    Err(format!("missing {title} / {detail}\n{screen}").into())
}

#[tokio::test]
async fn eleven_simultaneous_accounts_have_distinct_readings_at_eighty_columns() -> TestResult {
    let (mut lab, profile) = profile(false).await?;
    assert_eq!(profile.len(), 11);
    let result = rows(&mut lab).await?;
    assert_eq!(result.len(), profile.len());
    for (account, metric, value) in [
        ("Claude Home", "Extra usage", "25% used"),
        ("Claude Team", "Extra usage", "70% used"),
        ("Codex Home", "Weekly", "42% used"),
        ("Codex Work", "Weekly", "88% used"),
        ("Muse Code", "Session", "19% used"),
        ("Kimi Global", "Session", "25% used"),
        ("Zai Global", "Web searches", "3% used"),
        ("MiniMax Global", "General weekly", "10% used"),
        ("MiMo Global", "Token Plan", "20% used"),
        ("OpenCode Work", "Session", "0% used"),
        ("Grok · no email", "Weekly", "15% used"),
        ("Codex Home", "Tokens", "today 71"),
        ("Codex Work", "Today", "Unavailable"),
    ] {
        inspect(&mut lab, position(&result, account, "")?).await?;
        let reading = lab.console.screen_at(110, 60);
        let found = reading
            .lines()
            .any(|line| line.contains(metric) && line.contains(value));
        assert!(
            found || reading.contains(&format!("{account} · {metric}")) && reading.contains(value),
            "{reading}"
        );
        lab.step("esc").await?;
    }
    assert!(!result.iter().any(|line| line.contains("OpenRouter")));
    for (row_label, account, metric, detail) in [
        (
            "MiniMax Global",
            "MiniMax Global",
            "General weekly",
            "10% used",
        ),
        ("Grok · no email", "no email", "Weekly", "85% left"),
    ] {
        let index = position(&result, row_label, "")?;
        inspect(&mut lab, index).await?;
        assert_reading_detail(&mut lab, &format!("{account} · {metric}"), detail).await?;
        lab.step("esc").await?;
    }
    Ok(())
}

#[tokio::test]
async fn unified_member_details_keep_each_identity_and_reverting_restores_all_twelve_accounts()
-> TestResult {
    let (mut lab, profile) = profile(true).await?;
    assert_eq!(profile.len(), 12);
    let separate = rows(&mut lab).await?;
    position(&separate, "OpenRouter", "Standard")?;
    toggle_unification(&mut lab).await?;
    let combined = rows(&mut lab).await?;
    let spend = position(&combined, "2 accounts · Spend", "152.34 eur")?;
    let weekly = position(&combined, "2 accounts · Weekly", "65%")?;
    for (index, members) in [
        (
            spend,
            [
                ("Claude Home", "12.34 of 50 EUR used"),
                ("Claude Team", "140 of 200 EUR used"),
            ],
        ),
        (weekly, [("Codex Home", "42%"), ("Codex Work", "88%")]),
    ] {
        inspect(&mut lab, index).await?;
        if index == spend {
            let pooled = lab.console.screen_at(110, 65);
            assert!(
                pooled.contains("Remaining · 97.66 eur") && pooled.contains("Limit · 250 eur"),
                "{pooled}"
            );
        }
        for (n, (name, value)) in members.into_iter().enumerate() {
            if n > 0 {
                focus(&mut lab, BOARD, "member_choice").await?;
                lab.step("enter down enter").await?;
            }
            activate(&mut lab, BOARD, "member").await?;
            let details = lab.console.screen_at(120, 65);
            assert!(
                details.contains(name) && details.contains(value),
                "{details}"
            );
            activate(&mut lab, BOARD, "save").await?;
        }
        activate(&mut lab, BOARD, "save").await?;
    }
    toggle_unification(&mut lab).await?;
    assert_eq!(rows(&mut lab).await?, separate);
    Ok(())
}
