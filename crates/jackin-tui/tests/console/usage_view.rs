// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use super::owned_usage::{BOARD, activate};
use super::support::Lab;
use jackin_console::screens::Go;
use jackin_console::usage_connections::UsageBoard;
use jackin_core::Clock;
use jackin_testkit::{
    ConsoleRig, MemoryVault, ProfileAccount, Rig, SeedRow, TestResult, USAGE_VIEW_NOW,
    assert_golden, pin_usage_view_clock, seed_usage_rows, seed_usage_view,
};
use jackin_usage::accounts::{
    AccountPreferences, AccountRegistry, CredentialVault, DATABASE_PATH, FailureKind,
};
use jackin_usage::onboarding::OwnedLogin;
use termrock::core::id::WidgetId;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const ACCOUNT: &str = "accounts.usage_connection";
const GOLDEN: &str = "tests/console/golden";

async fn quiet_lab() -> Result<(Lab, CancellationToken), Box<dyn std::error::Error>> {
    let rig = Rig::new().await?;
    let code = rig.world.home().as_path().join("code");
    rig.world.seed_all(&rig.config).await?;
    let cancel = CancellationToken::new();
    let mut console = ConsoleRig::builder(&rig.world)
        .cancel(cancel.clone())
        .build()
        .await?;
    console.skip_intro();
    Ok((Lab { rig, console, code }, cancel))
}

async fn seeded_at(
    width: u16,
    height: u16,
) -> Result<(Lab, Vec<ProfileAccount>), Box<dyn std::error::Error>> {
    let (mut lab, cancel) = quiet_lab().await?;
    pin_usage_view_clock(&lab.rig.world.clock);
    lab.console.settle().await?;
    cancel.cancel();
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    let accounts = seed_usage_view(&path)?;
    lab.console.resize(width, height);
    Ok((lab, accounts))
}

async fn seeded() -> Result<(Lab, Vec<ProfileAccount>), Box<dyn std::error::Error>> {
    seeded_at(80, 24).await
}

fn ids(accounts: &[ProfileAccount]) -> Vec<Uuid> {
    accounts.iter().map(|account| account.id).collect()
}

async fn board(lab: &Lab, priority: bool) -> Result<UsageBoard, Box<dyn std::error::Error>> {
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    let fake = Arc::clone(&lab.rig.world.clock);
    let clock: Arc<dyn Clock> = fake;
    let endpoints = lab.rig.world.usage.get().await?.endpoints();
    let vault: Arc<dyn CredentialVault> = Arc::<MemoryVault>::clone(&lab.rig.world.vault);
    let service = OwnedLogin::new(path, endpoints, clock, vault);
    Ok(jackin_tui::read_usage_board(&service, priority)?)
}

fn dump(board: &UsageBoard) -> String {
    let mut text = format!("summary | {}\n", board.summary);
    for notice in &board.notices {
        text.push_str(&format!("notice | {notice}\n"));
    }
    for row in &board.rows {
        text.push_str(&format!(
            "{} | {} | {} | {} | {:?}\n",
            row.group,
            row.title,
            row.value,
            row.reset.as_deref().unwrap_or("-"),
            row.severity
        ));
    }
    text
}

#[tokio::test]
async fn all_usage_groups_main_limits_with_used_percent_reset_and_rolled_over_windows() -> TestResult
{
    let (mut lab, accounts) = seeded().await?;
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    let screen = lab.console.screen();
    assert!(!screen.contains("remaining"), "{screen}");
    assert!(screen.contains("9% used · 2d 15h"), "{screen}");
    assert!(
        screen.contains("Claude") && screen.contains("work@example.com"),
        "{screen}"
    );
    assert!(!screen.contains("Week…"), "{screen}");
    assert!(!screen.contains("was …"), "{screen}");
    assert!(!screen.contains("personal@e…"), "{screen}");
    let mut scrolled = screen.clone();
    for _ in 0..16 {
        lab.step("down").await?;
        scrolled.push_str(&lab.console.screen());
    }
    assert!(scrolled.contains("reset 1h 49m ago"), "{scrolled}");
    assert!(scrolled.contains("was 55%"), "{scrolled}");
    assert!(scrolled.contains("home@example.com"), "{scrolled}");
    assert!(scrolled.contains("personal@example.com"), "{scrolled}");
    assert_golden(&format!("{GOLDEN}/usage_all.txt"), &screen, &ids(&accounts))
}

#[tokio::test]
async fn accounts_page_lists_usage_accounts_in_provider_order() -> TestResult {
    let (mut lab, accounts) = seeded().await?;
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    assert_golden(
        &format!("{GOLDEN}/accounts.txt"),
        &lab.console.screen(),
        &ids(&accounts),
    )
}

#[tokio::test]
async fn a_duplicate_connection_is_flagged_with_its_short_id_and_its_failure() -> TestResult {
    let (mut lab, accounts) = seeded().await?;
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    focus_row(&mut lab)?;
    lab.step("end").await?;
    for _ in 0..4 {
        lab.step("up").await?;
        lab.step("m").await?;
        if lab.console.screen().contains("! also connected as #") {
            break;
        }
        lab.step("esc").await?;
    }
    let screen = lab.console.screen();
    assert!(screen.contains("! also connected as #"), "{screen}");
    assert!(
        screen.contains("! refresh failed: HTTP 403 SERVICE_DISABLED"),
        "{screen}"
    );
    assert_golden(
        &format!("{GOLDEN}/duplicate_detail.txt"),
        &screen,
        &ids(&accounts),
    )
}

#[tokio::test]
async fn the_mapped_board_rows_carry_normalized_quantities_and_no_remaining_wording() -> TestResult
{
    let (lab, accounts) = seeded().await?;
    let all = board(&lab, false).await?;
    for row in &all.rows {
        assert!(!row.value.contains('…'), "{}: {}", row.title, row.value);
        for text in [&row.value, &row.exact_value] {
            assert!(!text.contains("remaining"), "{}: {text}", row.title);
        }
    }
    let row = |provider: &str, title: &str| {
        all.rows
            .iter()
            .find(|row| row.group == provider && row.title.contains(title))
            .ok_or_else(|| format!("missing row {provider}: {title}"))
    };
    assert!(
        row("MiMo", "no email · Token Plan")?
            .exact_value
            .contains("82B credits")
    );
    assert_eq!(
        row("MiniMax", "no email · General weekly")?.exact_value,
        "34% used"
    );
    assert_eq!(
        row("Grok", "no email · Weekly")?.value,
        "reset 1h 49m ago · was 55%"
    );
    assert!(!all.providers.is_empty());
    assert!(
        all.providers
            .iter()
            .all(|provider| !provider.name.contains("Gemini Code Assist"))
    );
    assert!(!all.settings.flags.is_empty());
    assert!(
        all.settings
            .flags
            .iter()
            .all(|(name, _, _)| *name != "remaining")
    );
    assert_golden(
        &format!("{GOLDEN}/usage_rows.txt"),
        &dump(&all),
        &ids(&accounts),
    )
}

#[tokio::test]
async fn priority_keeps_its_sections_and_speaks_in_used_percentages() -> TestResult {
    let (lab, _) = seeded().await?;
    let priority = board(&lab, true).await?;
    assert!(!priority.rows.is_empty());
    let sections = [
        "Pinned",
        "Running Out",
        "Use It or Lose It",
        "Needs Attention",
        "Used Up",
    ];
    for row in &priority.rows {
        assert!(sections.contains(&row.group.as_str()), "{}", row.group);
        assert!(!row.value.contains("remaining"), "{}", row.value);
    }
    Ok(())
}

const DUPLICATE: usize = 13;

async fn open_rename(
    lab: &mut Lab,
    target_short: Option<&str>,
    target_needle: Option<&str>,
) -> TestResult {
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    focus_row(lab)?;
    if let Some(short) = target_short {
        lab.step("end").await?;
        for _ in 0..4 {
            lab.step("up").await?;
            lab.step("m").await?;
            if lab.console.screen().contains(short) {
                return activate(lab, ACCOUNT, "rename").await;
            }
            lab.step("esc").await?;
        }
        return Err(format!("missing duplicate account {short}").into());
    }
    if let Some(needle) = target_needle {
        for _ in 0..20 {
            lab.step("m").await?;
            if lab.console.screen().contains(needle) {
                return activate(lab, ACCOUNT, "rename").await;
            }
            lab.step("esc").await?;
            lab.step("down").await?;
        }
        return Err(format!("missing account {needle}").into());
    }
    lab.step("m").await?;
    activate(lab, ACCOUNT, "rename").await
}

async fn rename_and_read_target(
    duplicate: bool,
    target_needle: Option<&str>,
    typed: Option<&str>,
    index: usize,
) -> Result<(String, String, String), Box<dyn std::error::Error>> {
    let (mut lab, accounts) = seeded().await?;
    let target = accounts.get(index).ok_or("account")?.id;
    let short: String = target.hyphenated().to_string().chars().take(8).collect();
    open_rename(&mut lab, duplicate.then_some(short.as_str()), target_needle).await?;
    let screen = lab.console.screen();
    if let Some(text) = typed {
        for _ in 0..80 {
            lab.console.keys("backspace")?;
        }
        lab.console.type_text(&text.replace("{short}", &short));
        lab.console.settle().await?;
    }
    activate(&mut lab, ACCOUNT, "save").await?;
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    let registry = AccountRegistry::open_read_only_with_vault(&path, MemoryVault::shared())?
        .ok_or("registry")?;
    let renamed = registry
        .list()?
        .into_iter()
        .find(|account| account.id == target)
        .ok_or("renamed account")?;
    Ok((screen, renamed.label, short))
}

async fn rename_and_read(
    duplicate: bool,
    typed: Option<&str>,
    index: usize,
) -> Result<(String, String, String), Box<dyn std::error::Error>> {
    rename_and_read_target(duplicate, None, typed, index).await
}

const DUPLICATE_ROW: bool = true;
const CLAUDE: usize = 1;
const ZAI: usize = 8;
const FIRST_ROW: bool = false;

fn input_line(screen: &str) -> Result<String, Box<dyn std::error::Error>> {
    let input = lines_with(screen, "▎ ");
    let [line] = input.as_slice() else {
        return Err(format!("one input line\n{screen}").into());
    };
    Ok(line
        .trim_matches(|c: char| c == '│' || c.is_whitespace())
        .trim_start_matches('▎')
        .trim()
        .to_owned())
}

#[tokio::test]
async fn the_rename_dialog_is_prefilled_with_the_display_label() -> TestResult {
    let (screen, _, _) = rename_and_read(FIRST_ROW, None, CLAUDE).await?;
    assert_eq!(input_line(&screen)?, "Claude · work@example.com");
    let (screen, _, short) = rename_and_read(DUPLICATE_ROW, None, DUPLICATE).await?;
    assert_eq!(
        input_line(&screen)?,
        format!("#{short} · personal@example.com")
    );
    Ok(())
}

#[tokio::test]
async fn an_unchanged_rename_keeps_the_stored_label() -> TestResult {
    let (_, label, _) = rename_and_read(FIRST_ROW, None, CLAUDE).await?;
    assert_eq!(label, "");
    Ok(())
}

#[tokio::test]
async fn an_unchanged_rename_on_an_unemailed_account_keeps_empty_label() -> TestResult {
    let (screen, label, _) =
        rename_and_read_target(FIRST_ROW, Some("Z.AI · no email"), None, ZAI).await?;
    assert_eq!(input_line(&screen)?, "Z.AI · no email");
    assert_eq!(label, "");
    Ok(())
}

#[tokio::test]
async fn renaming_a_flagged_duplicate_keeps_the_stored_label_and_accepts_a_new_one() -> TestResult {
    let (_, label, _) = rename_and_read(DUPLICATE_ROW, None, DUPLICATE).await?;
    assert_eq!(label, "");
    let (_, label, _) =
        rename_and_read(DUPLICATE_ROW, Some("Google AI #{short} · x"), DUPLICATE).await?;
    assert_eq!(label, "x");
    Ok(())
}

#[tokio::test]
async fn another_providers_prefix_is_stored_verbatim() -> TestResult {
    let (_, label, _) = rename_and_read(FIRST_ROW, Some("Codex · foo"), CLAUDE).await?;
    assert_eq!(label, "Codex · foo");
    Ok(())
}

#[tokio::test]
async fn a_typed_short_id_suffix_is_stored_verbatim() -> TestResult {
    let (_, label, short) =
        rename_and_read(FIRST_ROW, Some("work@example.com #{short}"), CLAUDE).await?;
    assert_eq!(label, format!("work@example.com #{short}"));
    Ok(())
}

#[tokio::test]
async fn the_accounts_own_provider_prefix_is_dropped_on_save() -> TestResult {
    let (_, label, _) = rename_and_read(FIRST_ROW, Some("Claude · foo"), CLAUDE).await?;
    assert_eq!(label, "foo");
    Ok(())
}

#[tokio::test]
async fn a_typed_name_is_stored_trimmed() -> TestResult {
    let (_, label, _) = rename_and_read(FIRST_ROW, Some("  spaced  "), CLAUDE).await?;
    assert_eq!(label, "spaced");
    Ok(())
}

fn lines_with<'a>(screen: &'a str, needle: &str) -> Vec<&'a str> {
    screen
        .lines()
        .filter(|line| line.contains(needle))
        .collect()
}

fn focus_row(lab: &mut Lab) -> TestResult {
    let rows = WidgetId::of(BOARD).sub("row");
    for _ in 0..24 {
        if lab.console.console().app().shell.focus.current() == Some(rows) {
            return Ok(());
        }
        lab.console.keys("tab")?;
    }
    Err("cannot focus the readings".into())
}

async fn list_screen(
    width: u16,
    height: u16,
    go: Go,
) -> Result<(String, Vec<Uuid>), Box<dyn std::error::Error>> {
    let (mut lab, accounts) = seeded_at(width, height).await?;
    lab.console.console().app().go(go);
    lab.console.settle().await?;
    Ok((lab.console.screen(), ids(&accounts)))
}

#[tokio::test]
async fn accounts_list_names_the_provider_of_every_row_at_120x40() -> TestResult {
    let (screen, ids) = list_screen(120, 40, Go::AllUsage).await?;
    for row in [
        "Claude",
        "work@example.com",
        "work2@example.com",
        "OpenAI",
        "work@",
        "home@",
        "Muse",
        "Antigravity",
    ] {
        assert!(screen.contains(row), "{row}\n{screen}");
    }
    assert_golden(&format!("{GOLDEN}/accounts_120x40.txt"), &screen, &ids)
}

#[tokio::test]
async fn all_usage_marks_stale_and_duplicate_accounts_at_80x24() -> TestResult {
    let (mut lab, accounts) = seeded().await?;
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    let top = lab.console.screen();
    assert!(
        lines_with(&top, "work@example.com")
            .iter()
            .any(|line| line.contains("9% used")),
        "{top}"
    );
    focus_row(&mut lab)?;
    lab.console.keys("end")?;
    let bottom = lab.console.screen();
    let antigravity = lines_with(&bottom, "personal@example.com");
    assert_eq!(antigravity.len(), 2, "{bottom}");
    assert!(lines_with(&bottom, ">99% used").len() >= 2, "{bottom}");
    assert!(lines_with(&bottom, "Claude").len() >= 2, "{bottom}");
    let all = board(&lab, false).await?;
    assert_eq!(all.summary, "14 accounts · all stale");
    assert_golden(
        &format!("{GOLDEN}/usage_all_end_80x24.txt"),
        &bottom,
        &ids(&accounts),
    )
}

#[tokio::test]
async fn all_usage_rows_carry_the_freshness_failure_and_duplicate_flags() -> TestResult {
    let (lab, accounts) = seeded().await?;
    let short = |index: usize| -> Result<String, Box<dyn std::error::Error>> {
        let id = accounts
            .get(index)
            .ok_or("account")?
            .id
            .hyphenated()
            .to_string();
        Ok(id.chars().take(8).collect())
    };
    let all = board(&lab, false).await?;
    let value = |title: &str| {
        all.rows
            .iter()
            .find(|row| row.title.contains(title))
            .map(|row| row.value.clone())
            .ok_or_else(|| format!("missing row {title}"))
    };
    assert_eq!(value("work@example.com · Weekly")?, "9% used · 2d 15h");
    assert_eq!(
        value(&format!("#{} · Claude Weekly", short(12)?))?,
        ">99% used · 1d 7h"
    );
    assert_eq!(
        value(&format!("#{} · Claude Weekly", short(13)?))?,
        ">99% used · 1d 7h"
    );
    let failed_title = format!("#{} · Claude Weekly", short(13)?);
    let failed = all
        .rows
        .iter()
        .find(|row| row.title.contains(&failed_title))
        .ok_or("failed row")?;
    assert!(matches!(failed.severity, termrock::theme::Tone::Danger));
    for row in &all.rows {
        assert!(!row.value.contains('…'), "{}: {}", row.title, row.value);
    }
    Ok(())
}

#[tokio::test]
async fn priority_lists_the_cli_attention_entries_at_80x24() -> TestResult {
    let (mut lab, accounts) = seeded().await?;
    lab.console.console().app().go(Go::Usage { select: None });
    lab.console.settle().await?;
    let screen = lab.console.screen();
    assert!(screen.contains("4 readings"), "{screen}");
    for tag in ["FAILING", "NEAR LIMIT", "DUPLICATE"] {
        assert!(screen.contains(tag), "{tag}\n{screen}");
    }
    assert!(!screen.contains("MiniMax"), "{screen}");
    assert_golden(
        &format!("{GOLDEN}/usage_priority_80x24.txt"),
        &screen,
        &ids(&accounts),
    )
}

#[tokio::test]
async fn priority_lists_the_cli_attention_entries_at_120x40() -> TestResult {
    let (mut lab, accounts) = seeded_at(120, 40).await?;
    lab.console.console().app().go(Go::Usage { select: None });
    lab.console.settle().await?;
    focus_row(&mut lab)?;
    lab.console.keys("down")?;
    let screen = lab.console.screen();
    for tag in ["FAILING", "NEAR LIMIT", "DUPLICATE"] {
        assert!(screen.contains(tag), "{tag}\n{screen}");
    }
    assert!(
        screen.contains("NEAR LIMIT · Muse · work@example.com"),
        "{screen}"
    );
    assert!(screen.contains("99% used · 5d 8h"), "{screen}");
    assert!(!screen.contains("MiniMax"), "{screen}");
    assert_golden(
        &format!("{GOLDEN}/usage_priority_120x40.txt"),
        &screen,
        &ids(&accounts),
    )
}

#[tokio::test]
async fn priority_rows_follow_the_attention_notices() -> TestResult {
    let (lab, accounts) = seeded().await?;
    let priority = board(&lab, true).await?;
    let tags = |texts: Vec<&str>| -> Vec<String> {
        texts
            .into_iter()
            .map(|text| text.split(" · ").next().unwrap_or_default().to_owned())
            .collect()
    };
    let notices: Vec<&str> = priority
        .notices
        .iter()
        .filter(|notice| !notice.contains("All clear"))
        .map(String::as_str)
        .collect();
    let rows: Vec<&str> = priority.rows.iter().map(|row| row.title.as_str()).collect();
    assert_eq!(tags(rows.clone()), tags(notices));
    assert!(
        priority
            .rows
            .iter()
            .all(|row| !row.title.contains("MiniMax")),
        "{rows:?}"
    );
    assert_golden(
        &format!("{GOLDEN}/usage_priority_rows.txt"),
        &dump(&priority),
        &ids(&accounts),
    )
}

fn assert_expiring_and_failing_rows(priority: &UsageBoard) -> TestResult {
    let row = priority
        .rows
        .iter()
        .find(|row| row.title.starts_with("EXPIRING"))
        .ok_or("expiring priority row")?;
    assert!(row.title.contains("work@example.com"), "{}", row.title);
    assert!(
        row.value.contains("25 USD · expires") && row.value.contains("(in 3d)"),
        "{}",
        row.value
    );
    assert!(!row.value.contains("fetched"), "{}", row.value);
    assert!(row.exact_value.contains("25 USD"), "{}", row.exact_value);
    assert!(
        !row.inspector
            .iter()
            .any(|line| line.contains("Prepaid credits")),
        "{:?}",
        row.inspector
    );
    assert!(
        row.details
            .iter()
            .any(|line| line.contains("Prepaid credits · 25 USD")),
        "{:?}",
        row.details
    );
    assert!(
        row.details
            .iter()
            .any(|line| line.contains("expires") && line.contains("(in 3d)")),
        "{:?}",
        row.details
    );
    assert!(
        row.inspector.iter().any(|line| line.contains("2d 0h")),
        "stale expiring inspector must keep freshness: {:?}",
        row.inspector
    );
    let failing = priority
        .rows
        .iter()
        .find(|row| row.title.starts_with("FAILING"))
        .ok_or("failing priority row")?;
    assert_eq!(failing.value, "failed 1h 0m ago", "{}", failing.value);
    assert!(!failing.value.contains("3d"), "{}", failing.value);
    assert!(
        row.details.iter().any(|line| line.contains("expires")),
        "{:?}",
        row.details
    );
    for failing in priority
        .rows
        .iter()
        .filter(|row| row.title.starts_with("FAILING"))
    {
        assert!(!failing.value.contains("fetched"), "{}", failing.value);
    }
    Ok(())
}

#[tokio::test]
async fn priority_expiring_balance_shows_amount_and_expiry_at_120x40() -> TestResult {
    let (mut lab, cancel) = quiet_lab().await?;
    pin_usage_view_clock(&lab.rig.world.clock);
    lab.console.settle().await?;
    cancel.cancel();
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    seed_usage_rows(
        &path,
        vec![
            SeedRow {
                provider: jackin_usage::accounts::UsageProvider::Claude,
                label: "work@example.com",
                identity: None,
                fetched_at: USAGE_VIEW_NOW - 2 * 86_400,
                snapshot: serde_json::json!({
                    "resources": {
                        "prepaidCredits": {
                            "kind": "balance",
                            "label": "Prepaid credits",
                            "available": 2500,
                            "exponent": 2,
                            "currency": "USD",
                            "expires_at": USAGE_VIEW_NOW + 3 * 86_400
                        }
                    }
                }),
                failure: None,
            },
            SeedRow {
                provider: jackin_usage::accounts::UsageProvider::ChatGpt,
                label: "home@example.com",
                identity: None,
                fetched_at: USAGE_VIEW_NOW - 2 * 86_400,
                snapshot: serde_json::json!({
                    "resources": {
                        "bonus": {
                            "kind": "offer",
                            "label": "Bonus credits",
                            "state": "eligible",
                            "value": 1000,
                            "exponent": 2,
                            "currency": "USD",
                            "expires_at": USAGE_VIEW_NOW + 5 * 86_400
                        }
                    }
                }),
                failure: None,
            },
            SeedRow {
                provider: jackin_usage::accounts::UsageProvider::Kimi,
                label: "stale@example.com",
                identity: None,
                fetched_at: USAGE_VIEW_NOW - 3 * 86_400,
                snapshot: serde_json::json!({ "resources": {} }),
                failure: Some((FailureKind::Service, "boom", USAGE_VIEW_NOW - 3_600)),
            },
        ],
    )?;
    let priority = board(&lab, true).await?;
    let offer = priority
        .rows
        .iter()
        .find(|row| row.title.starts_with("CLAIMABLE"))
        .ok_or("claimable priority row")?;
    assert!(offer.title.contains("home@example.com"), "{}", offer.title);
    assert!(
        offer.value.contains("claimable") && offer.value.contains("10 USD"),
        "{}",
        offer.value
    );
    assert!(!offer.value.contains("fetched"), "{}", offer.value);
    assert!(
        !offer
            .inspector
            .iter()
            .any(|line| line.contains("claimable")),
        "{:?}",
        offer.inspector
    );
    assert!(
        offer
            .details
            .iter()
            .any(|line| line.contains("Bonus credits · 10 USD · claimable")),
        "{:?}",
        offer.details
    );
    assert!(
        offer.inspector.iter().any(|line| line.contains("2d 0h")),
        "stale claimable inspector must keep freshness: {:?}",
        offer.inspector
    );
    assert_expiring_and_failing_rows(&priority)?;
    lab.console.resize(120, 40);
    lab.console.console().app().go(Go::Usage { select: None });
    lab.console.settle().await?;
    focus_row(&mut lab)?;
    for _ in 0..3 {
        if lab.console.screen().contains("(in 3d)") {
            break;
        }
        lab.step("down").await?;
    }
    let screen = lab.console.screen();
    assert!(screen.contains("25 USD"), "{screen}");
    assert!(screen.contains("expires"), "{screen}");
    assert!(screen.contains("(in 3d)"), "{screen}");
    Ok(())
}

#[tokio::test]
async fn amount_only_quota_resets_follow_board_settings() -> TestResult {
    let (lab, cancel) = quiet_lab().await?;
    pin_usage_view_clock(&lab.rig.world.clock);
    cancel.cancel();
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    let accounts = seed_usage_rows(
        &path,
        vec![SeedRow {
            provider: jackin_usage::accounts::UsageProvider::Antigravity,
            label: "work@example.com",
            identity: None,
            fetched_at: USAGE_VIEW_NOW,
            snapshot: serde_json::json!({
                "resources": {
                    "3p-weekly": {
                        "kind": "quota",
                        "label": "Claude Weekly",
                        "remaining": 7,
                        "resets_at": USAGE_VIEW_NOW + 86_400,
                        "unit": "count"
                    }
                }
            }),
            failure: None,
        }],
    )?;
    let id = accounts.first().ok_or("seeded account")?.id;
    let account = id.to_string();
    let registry = AccountRegistry::with_vault(&path, MemoryVault::shared())?;
    let mut settings = registry.dashboard_settings()?;
    let mut preferences = AccountPreferences::default();

    for (priority, exact, expected_reset) in [
        (false, false, "resets in 1d 0h"),
        (false, true, "resets at 2026-11-25 15:37 UTC"),
        (true, true, "resets at 2026-11-25 15:37 UTC"),
        (true, false, "resets in 1d 0h"),
    ] {
        if priority && preferences.pinned.insert("3p-weekly".to_owned()) {
            registry.set_preferences(id, &preferences)?;
        }
        settings.exact_resets = exact;
        registry.set_dashboard_settings(&settings)?;
        let usage = board(&lab, priority).await?;
        let mut rows = usage.rows.iter().filter(|row| {
            row.account.as_deref() == Some(account.as_str()) && row.metric == "3p-weekly"
        });
        let row = rows.next().ok_or("amount-only quota row")?;
        assert!(rows.next().is_none(), "duplicate amount-only quota row");
        assert_eq!(row.reset.as_deref(), Some(expected_reset));
        assert_eq!(row.exact_value, "7 count");
        assert!(!row.bounded && row.bar.is_none());
    }

    preferences.hidden.insert("3p-weekly".to_owned());
    registry.set_preferences(id, &preferences)?;
    let all = board(&lab, false).await?;
    assert!(
        all.providers
            .iter()
            .flat_map(|provider| &provider.accounts)
            .any(|entry| entry.id == account)
    );
    assert!(all.rows.iter().all(|row| row.metric != "3p-weekly"));
    Ok(())
}

#[tokio::test]
async fn a_duplicate_only_registry_does_not_claim_all_clear() -> TestResult {
    let (lab, cancel) = quiet_lab().await?;
    pin_usage_view_clock(&lab.rig.world.clock);
    cancel.cancel();
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    let snapshot = serde_json::json!({
        "plan": "Google AI Ultra",
        "resources": {
            "3p-weekly": {
                "kind": "quota",
                "label": "Claude Weekly",
                "remaining_fraction": 0.9,
                "resets_at": USAGE_VIEW_NOW + 86_400,
                "unit": "percent",
                "window_seconds": 604_800
            }
        }
    });
    let seeds = ["subject-shared", "SUBJECT-Shared"]
        .into_iter()
        .map(|identity| SeedRow {
            provider: jackin_usage::accounts::UsageProvider::Antigravity,
            label: "work@example.com",
            identity: Some(identity),
            fetched_at: USAGE_VIEW_NOW,
            snapshot: snapshot.clone(),
            failure: None,
        })
        .collect();
    seed_usage_rows(&path, seeds)?;
    let priority = board(&lab, true).await?;
    assert!(
        priority
            .rows
            .iter()
            .any(|row| row.title.contains("work@example.com")),
        "{}",
        dump(&priority)
    );
    assert!(
        priority.notices.iter().any(|n| n.starts_with("DUPLICATE")),
        "{}",
        dump(&priority)
    );
    assert!(
        !priority.summary.contains("All clear") && !priority.summary.contains("Waiting"),
        "{}",
        dump(&priority)
    );
    assert_eq!(
        priority.summary,
        jackin_usage::view::report::attention_heading(1),
        "{}",
        dump(&priority)
    );
    assert!(
        priority
            .notices
            .iter()
            .all(|notice| !notice.contains("All clear")),
        "{}",
        dump(&priority)
    );
    Ok(())
}

#[tokio::test]
async fn a_reconnect_command_stays_on_one_line_at_80x24() -> TestResult {
    let (mut lab, cancel) = quiet_lab().await?;
    pin_usage_view_clock(&lab.rig.world.clock);
    lab.console.settle().await?;
    cancel.cancel();
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config dir")?
        .join(DATABASE_PATH);
    let source: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../jackin-testkit/tests/fixtures/usage_view.json"
    ))?;
    let antigravity = source
        .iter()
        .find(|row| row["provider"] == "antigravity")
        .ok_or("antigravity fixture")?;
    let accounts = seed_usage_rows(
        &path,
        vec![SeedRow {
            provider: jackin_usage::accounts::UsageProvider::Antigravity,
            label: "personal@example.com",
            identity: None,
            fetched_at: 1_795_428_364,
            snapshot: antigravity["snapshot"].clone(),
            failure: Some((
                FailureKind::Authentication,
                "the credential is missing; sign in again",
                1_795_447_430,
            )),
        }],
    )?;
    lab.console.resize(80, 24);
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    lab.step("m").await?;
    let simple = accounts.first().ok_or("account")?.id.simple().to_string();
    let command = format!("jackin account usage reconnect {simple}");
    let screen = lab.console.screen();
    assert!(
        screen.lines().any(|line| line.contains(&command)),
        "{screen}"
    );
    assert_golden(
        &format!("{GOLDEN}/reconnect_detail_80x24.txt"),
        &screen.replace(&simple, "a0000001000040008000000000000001"),
        &ids(&accounts),
    )
}
