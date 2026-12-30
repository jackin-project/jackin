// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::view::{
    Activity, Attention, Ctx, Currency, Line, Note, PositiveAmount, ProviderGroup, Report, Role,
    Span, TodayTokens, Tone, Unit, UsageView, Used, render, report,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use uuid::Uuid;

use super::priority::{account, at, meter, view};
use super::{NOW, Result};

const HOUR: i64 = 3_600;
const USD: Unit = Unit::Money(Currency::USD);

fn balance() -> Note {
    Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
        key: "prepaid".to_owned(),
        label: "Prepaid".to_owned(),
        amount: 50.0,
        unit: USD,
        approx: None,
        expires_at: Some(at(2 * HOUR)),
    }
}

fn section(lines: &[Line]) -> Result<&[Line]> {
    let start = lines
        .iter()
        .position(|line| line.text().starts_with("Subscriptions ("))
        .ok_or("Subscriptions section")?;
    let end = lines[start..]
        .iter()
        .position(|line| line.0.is_empty())
        .map_or(lines.len(), |offset| start + offset);
    Ok(&lines[start..end])
}

fn cells(line: &str) -> Result<Vec<&str>> {
    Ok(line
        .strip_prefix("│ ")
        .and_then(|row| row.strip_suffix(" │"))
        .ok_or("table row")?
        .split(" │ ")
        .map(str::trim)
        .collect())
}

fn tree_view() -> Result<UsageView> {
    let mut rolled = meter("Rolled", Role::Scoped, 0.55, Some(at(-HOUR)));
    rolled.rolled_over = true;
    let searches = jackin_usage::view::Meter {
        used: Used::Amount {
            used: 5.0,
            limit: PositiveAmount::new(40.0).ok_or("positive limit")?,
            unit: Unit::Searches,
        },
        ..meter("Searches", Role::Scoped, 0.0, None)
    };
    let mut work = account(
        1,
        "Claude primary",
        vec![balance()],
        vec![
            meter("Weekly", Role::Overall, 0.875, Some(at(4 * HOUR))),
            searches,
            rolled,
        ],
    );
    work.plan = Some("Team with extended quota".to_owned());
    let second = account(
        2,
        "another account in this provider group",
        Vec::new(),
        vec![meter(
            "Very long meter name for weekly usage",
            Role::Overall,
            0.21,
            Some(at(280 * HOUR)),
        )],
    );
    let mut cloud = account(3, "Google Cloud billing-only", vec![balance()], Vec::new());
    cloud.identity = Some("billing-A1234".to_owned());
    cloud.freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - HOUR,
    };
    let hidden = account(
        4,
        "Google Cloud hidden-account",
        vec![balance()],
        Vec::new(),
    );
    let mut view = view(vec![work, second]);
    view.groups.push(ProviderGroup {
        provider: UsageProvider::GoogleCloudBilling,
        name: "Google Cloud",
        accounts: vec![hidden, cloud],
    });
    Ok(view)
}

#[test]
fn accounts_groups_meters_and_spans_at_120_and_140_columns() -> Result<()> {
    let view = tree_view()?;
    for (width, expected) in [(120, 120), (140, 140), (200, 140)] {
        let lines = report(&view, &Ctx::new(width), Report::Usage);
        let account_lines = section(&lines)?;
        let table = &account_lines[1..];
        let shown = render::plain(table);
        assert_eq!(account_lines[0].0, [Span::strong("Subscriptions (2)")]);
        assert!(table[0].width() <= expected, "{shown}");
        assert!(
            table.iter().all(|line| line.width() == table[0].width()),
            "{shown}"
        );
        assert_eq!(
            cells(&table[1].text())?,
            [
                "Provider", "Account", "Meter", "Usage", "In", "Date", "Updated"
            ]
        );
        assert_eq!(
            shown.lines().filter(|line| line.starts_with('├')).count(),
            1,
            "{shown}"
        );

        let primary = &table[3];
        let primary_text = primary.text();
        let primary_cells = cells(&primary_text)?;
        assert_eq!(primary_cells[0], "Claude");
        if width == 120 {
            assert!(primary_cells[1].starts_with("no email · pr"), "{shown}");
        } else {
            assert!(
                primary_cells[1].starts_with("no email · primary"),
                "{shown}"
            );
        }
        assert_eq!(primary_cells[2..5], ["Weekly", "███████░  88%", "4h 0m"]);
        assert_eq!(primary_cells[6], "1m ago");
        assert!(primary.0.contains(&Span::new("███████", Tone::Warn)));
        assert!(primary.0.contains(&Span::dim("░")));
        assert!(primary.0.contains(&Span::new(" 88%", Tone::Warn)));

        let search = table
            .iter()
            .find(|line| line.0.contains(&Span::plain("Searches")))
            .expect("search meter");
        assert!(search.0.contains(&Span::dim("├─ ")), "{shown}");
        let search_text = search.text();
        let search_cells = cells(&search_text)?;
        assert_eq!(search_cells[4], "-");
        assert_eq!(search_cells[6], "");
        if width == 120 {
            assert!(search_cells[1].starts_with("Team"), "{shown}");
            assert!(search_cells[5].starts_with("not repor"), "{shown}");
        } else {
            assert_eq!(search_cells[5], "not reported");
        }
        assert!(
            shown.contains("│  └─ 5 of 40 searches used · 35 left"),
            "{shown}"
        );
        let rolled = shown
            .lines()
            .find(|line| line.contains("Rolled"))
            .expect("rolled meter");
        let rolled = cells(rolled)?;
        assert_eq!(rolled.len(), 6, "{shown}");
        assert_eq!(rolled[3], "╌╌╌╌╌╌╌╌    -");
        assert!(rolled[4].starts_with("1h 0m ago"), "{shown}");
        assert!(rolled[4].ends_with("was 55%"), "{shown}");
        if width == 120 {
            assert_eq!(rolled[4], "1h 0m ago · was 55%", "{shown}");
        }
        assert_eq!(rolled[5], "");
        let full_wide = render::plain(&lines);
        assert!(full_wide.contains("Balances (3)"), "{full_wide}");
        assert!(full_wide.contains("billing-only"), "{full_wide}");
        assert!(full_wide.contains("hidden-account"), "{full_wide}");
    }

    let mut rolled = meter("Weekly", Role::Overall, 0.55, Some(at(-HOUR)));
    rolled.rolled_over = true;
    let sparse = super::priority::view(vec![account(5, "rolled", Vec::new(), vec![rolled])]);
    let lines = report(&sparse, &Ctx::new(140), Report::Usage);
    let shown = render::plain(section(&lines)?);
    assert!(shown.contains("1h 0m ago · 21:37 · was 55%"), "{shown}");
    Ok(())
}

#[test]
fn accounts_wrap_failure_and_recovery_commands_without_truncation() -> Result<()> {
    let failed_id = 0x1234_0001_0000_4000_8000_0000_0000_0001;
    let browser_id = 0x1234_0002_0000_4000_8000_0000_0000_0002;
    let mut failed = account(failed_id, "refresh issue", Vec::new(), Vec::new());
    let message = "The service rejected the credentials. ".repeat(5);
    failed.outcome = LastOutcome::Failed {
        kind: FailureKind::Authentication,
        message: message
            .trim_end()
            .replacen("credentials. ", "credentials.\n", 1),
        failed_at: Some(NOW.0 - HOUR),
        retry_at: None,
    };
    let mut browser = account(
        browser_id,
        "browser issue with a long display label",
        vec![balance()],
        vec![meter("Weekly", Role::Overall, 0.2, Some(at(3 * HOUR)))],
    );
    browser.acquisition = AcquisitionMode::BrowserCapture;
    browser.freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - 48 * HOUR,
    };
    failed.duplicates = vec![browser.id];
    browser.duplicates = vec![failed.id];
    let duplicate = Attention::Duplicate {
        accounts: vec![browser.id, failed.id],
        remove: failed.id,
    };
    let mut view = view(vec![failed, browser]);
    view.attention.push(duplicate);
    let lines = report(&view, &Ctx::new(120), Report::Usage);
    let account_lines = section(&lines)?;
    let shown = render::plain(account_lines);
    let failure = shown
        .lines()
        .find(|line| line.contains("refresh failed"))
        .expect("failed account");
    let failure = cells(failure)?;
    assert!(failure[1].ends_with("#12340001"), "{shown}");
    assert_eq!(failure[2], "! refresh failed");
    assert_eq!(failure[4], "failed");
    let browser = shown
        .lines()
        .find(|line| line.contains("browser stale"))
        .expect("browser account");
    assert!(cells(browser)?[1].ends_with("#12340002"), "{shown}");
    for command in [
        format!(
            "jackin account usage reconnect {}",
            Uuid::from_u128(failed_id)
        ),
        format!("jackin usage capture {}", Uuid::from_u128(browser_id)),
        format!("jackin account usage rm {}", Uuid::from_u128(failed_id)),
    ] {
        assert!(shown.contains(&command), "{command} missing from:\n{shown}");
    }
    let message_lines: Vec<_> = shown
        .lines()
        .filter(|line| line.starts_with('│'))
        .map(cells)
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .filter(|cell| cell.contains("credentials") || cell.contains("The service"))
        .map(|cell| cell.trim_start_matches(['├', '└', '─', '│', ' ']))
        .collect();
    let escaped = message_lines.join(" ");
    assert!(escaped.contains("\\n"), "{shown}");
    let joined = escaped.replace("\\n", " ");
    assert!(joined.contains(message.trim_end()), "{shown}");
    assert!(
        account_lines[1..]
            .iter()
            .all(|line| line.width() == account_lines[1].width()),
        "{shown}"
    );
    Ok(())
}

#[test]
fn accounts_uses_cards_below_120_and_for_details() -> Result<()> {
    let view = tree_view()?;
    for (width, kind) in [(119, Report::Usage), (140, Report::Details)] {
        let shown = render::plain(&report(&view, &Ctx::new(width), kind));
        assert!(!shown.contains("\nAccounts ("), "{shown}");
        assert!(shown.contains("\nClaude "), "{shown}");
        assert!(shown.contains("hidden-account"), "{shown}");
    }
    let snapshot = report(&view, &Ctx::new(120), Report::Snapshot);
    assert_eq!(
        section(&snapshot)?[0].0,
        [Span::strong("Subscriptions (2)")]
    );
    let all_balances =
        super::priority::view(vec![account(1, "balance", vec![balance()], Vec::new())]);
    let shown = render::plain(&report(&all_balances, &Ctx::new(120), Report::Usage));
    assert!(shown.contains("\nBalances (1)"), "{shown}");
    assert!(!shown.contains("\nSubscriptions ("), "{shown}");
    let activity = |tokens| Activity {
        tokens,
        turns: 0,
        cached_in: 0,
        input: 0,
        output: 0,
        observed: (0, 0),
        models: Vec::new(),
    };
    let single_note = super::priority::view(vec![account(
        1,
        "tokens-only",
        vec![Note::Tokens {
            today: TodayTokens::Unavailable,
            yesterday: Some(activity(420_000)),
            last30: Some(activity(96_700_000_000)),
        }],
        Vec::new(),
    )]);
    let shown = render::plain(&report(&single_note, &Ctx::new(140), Report::Usage));
    assert!(shown.contains("30 days 96.7B"), "{shown}");
    Ok(())
}

#[test]
fn attach_local_profiles_fx_conversion_and_display_names() -> Result<()> {
    assert_eq!(UsageProvider::ChatGpt.display_name(), "OpenAI");
    assert_eq!(UsageProvider::OpenAiPlatform.display_name(), "OpenAI API");
    assert_eq!(UsageProvider::Antigravity.display_name(), "Google AI");
    assert_eq!(UsageProvider::Zai.display_name(), "Z.AI");

    let sgd = Currency::new("SGD").ok_or("SGD")?;
    let xxx = Currency::new("XXX").ok_or("XXX")?;
    assert!((jackin_usage::fx::to_usd(404.26, sgd).ok_or("fx")? - 300.0).abs() < 0.05);
    assert!(jackin_usage::fx::to_usd(10.0, xxx).is_none());

    let mut view = tree_view()?;
    let target_id = view.groups[0].accounts[0].id;
    let profiles = vec![
        jackin_usage::local::LocalProfile {
            id: "p2".to_owned(),
            tool: jackin_usage::local::LocalTool::ClaudeCode,
            name: "work".to_owned(),
            display_path: "~/.claude-work".to_owned(),
            aliases: Vec::new(),
            origins: Vec::new(),
            active_in_env: false,
            routing: jackin_usage::local::LocalRouting::default(),
            metrics: jackin_usage::local::LocalMetrics::default(),
            linked: Some(jackin_usage::local::LinkedAccount {
                provider: UsageProvider::Claude,
                account_id: target_id,
                label: "primary".to_owned(),
                match_kind: jackin_usage::local::LinkMatchKind::AccountId,
            }),
        },
        jackin_usage::local::LocalProfile {
            id: "p1".to_owned(),
            tool: jackin_usage::local::LocalTool::ClaudeCode,
            name: "main".to_owned(),
            display_path: "~/.claude".to_owned(),
            aliases: vec!["main".to_owned()],
            origins: Vec::new(),
            active_in_env: true,
            routing: jackin_usage::local::LocalRouting::default(),
            metrics: jackin_usage::local::LocalMetrics::default(),
            linked: Some(jackin_usage::local::LinkedAccount {
                provider: UsageProvider::Claude,
                account_id: target_id,
                label: "primary".to_owned(),
                match_kind: jackin_usage::local::LinkMatchKind::AccountId,
            }),
        },
    ];
    view.attach_local_profiles(&profiles);
    let attached = &view.groups[0].accounts[0].matched_profiles;
    assert_eq!(attached.len(), 2);
    assert_eq!(attached[0].display_path, "~/.claude");
    assert_eq!(attached[1].display_path, "~/.claude-work");

    let wide = render::plain(&report(&view, &Ctx::new(140), Report::Usage));
    assert!(wide.contains("↳ ~/.claude"), "{wide}");
    Ok(())
}
