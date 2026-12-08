// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_testkit::assert_golden;
use jackin_usage::accounts::UsageProvider;
use jackin_usage::view::render::{self, Ctx, Tone};
use jackin_usage::view::{
    AccountQuota, Currency, Note, ProviderGroup, Report, Unit, ViewFilter, balance_rows,
    balances_lines, report,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use unicode_width::UnicodeWidthStr;
use uuid::Uuid;

use super::{NOW, Result, Seeded};

fn text(view: &jackin_usage::view::UsageView, width: u16) -> String {
    render::plain(&report(view, &Ctx::new(width), Report::Usage))
}

fn table_lines(report: &str) -> impl Iterator<Item = &str> {
    report
        .lines()
        .skip_while(|line| !line.starts_with("Balances ("))
        .skip(1)
        .take_while(|line| !line.is_empty())
}

#[test]
fn balances_table_is_absent_at_80_and_present_aligned_at_120() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    let narrow = text(&view, 80);
    assert!(!narrow.contains("Balances ("), "{narrow}");
    assert!(!narrow.contains('┌'), "{narrow}");
    let wide = text(&view, 120);
    assert!(wide.contains("Balances ("), "{wide}");
    for header in ["Provider", "Account", "Wallet/Org", "Balance", "Expiry"] {
        assert!(wide.contains(header), "{wide}");
    }
    let attention = wide.find("Needs attention").ok_or("missing attention")?;
    let balances = wide.find("Balances (").ok_or("missing balances")?;
    let accounts = wide.find("\nAccounts (").ok_or("missing accounts")?;
    assert!(attention < balances && balances < accounts, "{wide}");
    let table: Vec<&str> = table_lines(&wide).collect();
    assert!(table.len() >= 4, "{wide}");
    let width = table[0].width();
    for line in &table {
        assert_eq!(line.width(), width, "{wide}");
        assert!(line.width() <= 120, "{wide}");
    }
    Ok(())
}

#[test]
fn balances_table_matches_the_golden_at_120_columns() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    assert_golden(
        "tests/golden/view/usage-balances-120.txt",
        &text(&view, 120),
        &seeded.ids(),
    )
}

#[test]
fn balances_table_does_not_truncate_balance_or_expiry_at_120() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups[0].accounts[0].notes.push(Note::Balance {
        key: "prepaid-org".to_owned(),
        label: "Prepaid · Acme".to_owned(),
        amount: 1234.5,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: Some(Timestamp(NOW.0 + 3 * 86_400)),
    });
    let wide = text(&view, 120);
    let row = table_lines(&wide)
        .find(|line| line.contains('│') && line.contains("1,234.50 USD"))
        .ok_or("missing prepaid row")?;
    let cells: Vec<&str> = row.split('│').map(str::trim).collect();
    assert!(cells.contains(&"1,234.50 USD"), "{wide}");
    assert!(cells.contains(&"27 Nov (in 3d 0h)"), "{wide}");
    Ok(())
}

#[test]
fn balance_rows_sort_by_expiry_soonest_first_and_no_expiry_last() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    for account in view.groups.iter_mut().flat_map(|group| &mut group.accounts) {
        account
            .notes
            .retain(|note| !matches!(note, Note::Balance { .. }));
    }
    let first = &mut view.groups[0].accounts[0];
    first.notes.push(Note::Balance {
        key: "none".to_owned(),
        label: "No expiry wallet".to_owned(),
        amount: 1.0,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: None,
    });
    first.notes.push(Note::Balance {
        key: "late".to_owned(),
        label: "Late wallet".to_owned(),
        amount: 2.0,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: Some(Timestamp(NOW.0 + 10 * 86_400)),
    });
    first.notes.push(Note::Balance {
        key: "soon".to_owned(),
        label: "Soon wallet".to_owned(),
        amount: 3.0,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: Some(Timestamp(NOW.0 + 86_400)),
    });
    let rows = balance_rows(&view);
    let wallets: Vec<&str> = rows.iter().map(|row| row.wallet.as_str()).collect();
    assert_eq!(wallets, ["Soon wallet", "Late wallet", "No expiry wallet"]);
    assert!(rows[0].expiry.contains("(in 1d 0h)"), "{rows:?}");
    assert_eq!(rows[2].expiry, "-");
    Ok(())
}

fn platform_account(label: &str, org: &str) -> AccountQuota {
    AccountQuota {
        id: Uuid::nil(),
        label: label.to_owned(),
        identity: Some(org.to_owned()),
        plan: None,
        acquisition: AcquisitionMode::BrowserCapture,
        freshness: FreshnessState::NeverRead,
        outcome: LastOutcome::Ok,
        duplicates: Vec::new(),
        main: None,
        secondary: Vec::new(),
        hidden_meters: Vec::new(),
        notes: vec![Note::Balance {
            key: "platformCredits".to_owned(),
            label: "API credit balance".to_owned(),
            amount: 200.0,
            unit: Unit::Money(Currency::USD),
            approx: None,
            expires_at: Some(Timestamp(NOW.0 + 86_400)),
        }],
        facts: Vec::new(),
    }
}

fn with_platform(view: &mut jackin_usage::view::UsageView, accounts: Vec<AccountQuota>) {
    view.groups.push(ProviderGroup {
        provider: UsageProvider::OpenAiPlatform,
        name: "OpenAI Platform",
        accounts,
    });
}

#[test]
fn balance_rows_match_codex_by_domain_stem_then_local_part() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    for group in &mut view.groups {
        if group.provider == UsageProvider::ChatGpt {
            group.accounts[0].label = "user@acme.example".to_owned();
            group.accounts[1].label = "user@home.example".to_owned();
        }
    }
    with_platform(
        &mut view,
        vec![
            platform_account("OpenAI user", "org-AAAAAAAAAAAAAAAAAAAA"),
            platform_account("OpenAI home", "org-BBBBBBBBBBBBBBBBBBBB"),
        ],
    );
    let balances = balance_rows(&view);
    let user_wallet = balances
        .iter()
        .find(|row| row.account == "user")
        .map(|row| row.wallet.as_str())
        .ok_or("missing user platform balance row")?;
    let home_wallet = balances
        .iter()
        .find(|row| row.account == "home")
        .map(|row| row.wallet.as_str())
        .ok_or("missing home platform balance row")?;
    assert_eq!(user_wallet, "user@acme.example · org-AAAAAAAA…");
    assert_eq!(home_wallet, "user@home.example · org-BBBBBBBB…");
    let wide = text(&view, 160);
    assert!(!wide.contains("OpenAI Platform credits"), "{wide}");
    assert!(wide.contains("org-AAAAAAAA…"), "{wide}");
    Ok(())
}

#[test]
fn balance_rows_leave_ambiguous_codex_unlinked() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    for group in &mut view.groups {
        if group.provider == UsageProvider::ChatGpt {
            group.accounts[0].label = "user@one.example".to_owned();
            group.accounts[1].label = "user@two.example".to_owned();
        }
    }
    with_platform(
        &mut view,
        vec![platform_account("OpenAI user", "org-CCCCCCCCCCCCCCCCCCCC")],
    );
    let balances = balance_rows(&view);
    let wallet = balances
        .iter()
        .find(|row| row.account == "user")
        .map(|row| row.wallet.as_str())
        .ok_or("missing platform balance row")?;
    assert_eq!(wallet, "org-CCCCCCCC…");
    Ok(())
}

#[test]
fn balance_rows_leave_competing_platform_matches_unlinked() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    for group in &mut view.groups {
        if group.provider == UsageProvider::ChatGpt {
            group.accounts[0].label = "user@acme.example".to_owned();
            group.accounts.truncate(1);
        }
    }
    with_platform(
        &mut view,
        vec![
            platform_account("Personal user", "org-DDDDDDDDDDDDDDDDDDDD"),
            platform_account("Work user", "org-EEEEEEEEEEEEEEEEEEEE"),
        ],
    );
    let balances = balance_rows(&view);
    let personal = balances
        .iter()
        .find(|row| row.account == "Personal user")
        .map(|row| row.wallet.as_str())
        .ok_or("missing personal platform balance row")?;
    let work = balances
        .iter()
        .find(|row| row.account == "Work user")
        .map(|row| row.wallet.as_str())
        .ok_or("missing work platform balance row")?;
    assert_eq!(personal, "org-DDDDDDDD…");
    assert_eq!(work, "org-EEEEEEEE…");
    Ok(())
}

#[test]
fn balances_table_threshold_is_120_columns() -> Result<()> {
    let seeded = Seeded::new()?;
    let view = seeded.view(&ViewFilter::default(), NOW)?;
    assert!(!text(&view, 119).contains("Balances ("));
    assert!(text(&view, 120).contains("Balances ("));
    Ok(())
}

#[test]
fn balance_and_expiry_cells_use_their_own_urgency_tones() -> Result<()> {
    let day = 86_400;
    let mut view = Seeded::new()?.view(&ViewFilter::default(), NOW)?;
    view.groups.clear();
    let mut account = platform_account("wallet", "org-wallet");
    let cases = [
        (10.0, Some(-1), Tone::Strong, Tone::Crit),
        (20.0, Some(day), Tone::Strong, Tone::Crit),
        (30.0, Some(14 * day), Tone::Strong, Tone::Warn),
        (40.0, Some(14 * day + 1), Tone::Plain, Tone::Plain),
        (0.0, None, Tone::Dim, Tone::Dim),
    ];
    account.notes = cases
        .iter()
        .map(|&(amount, expires, _, _)| Note::Balance {
            key: format!("balance-{amount}"),
            label: format!("Wallet {amount}"),
            amount,
            unit: Unit::Money(Currency::USD),
            approx: None,
            expires_at: expires.map(|seconds| Timestamp(NOW.0 + seconds)),
        })
        .collect();
    with_platform(&mut view, vec![account]);
    let lines = balances_lines(&view, &Ctx::new(120));
    let body = &lines[4..lines.len() - 1];
    assert_eq!(body.len(), cases.len());
    for (line, (amount, _, balance, expiry)) in body.iter().zip(cases) {
        assert_eq!(line.0[10].text.trim(), format!("{amount} USD"));
        assert_eq!(line.0[10].tone, balance, "{line:?}");
        assert_eq!(line.0[13].tone, expiry, "{line:?}");
    }
    assert_eq!(body[4].0[13].text.trim(), "-");
    Ok(())
}

#[test]
fn balance_only_accounts_are_omitted_from_the_accounts_table_when_balances_are_shown() -> Result<()>
{
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    let mut fresh_balance = platform_account("OpenAI acct-a", "org-AAAAAAAAAAAAAAAAAAAA");
    fresh_balance.id = Uuid::from_u128(1);
    fresh_balance.acquisition = AcquisitionMode::PolledApi;
    fresh_balance.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 60,
    };
    let mut stale_balance = platform_account("OpenAI acct-stale", "org-CCCCCCCCCCCCCCCCCCCC");
    stale_balance.id = Uuid::from_u128(3);
    stale_balance.acquisition = AcquisitionMode::PolledApi;
    stale_balance.freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - 50_000,
    };
    let mut with_offer = platform_account("Google Cloud acct-b", "billing-bbbb");
    with_offer.id = Uuid::from_u128(2);
    with_offer.acquisition = AcquisitionMode::PolledApi;
    with_offer.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 60,
    };
    with_offer.notes.push(Note::Offer {
        key: "trial".to_owned(),
        label: "Free trial upgrade".to_owned(),
        state: jackin_usage::view::OfferState::Eligible,
        amount: None,
        unit: None,
        expires_at: None,
        detail: Some("Upgrade to a full account".to_owned()),
    });
    with_platform(&mut view, vec![fresh_balance, stale_balance]);
    view.groups.push(ProviderGroup {
        provider: UsageProvider::GoogleCloudBilling,
        name: "Google Cloud",
        accounts: vec![with_offer],
    });
    let summary_120 = text(&view, 120);
    assert!(summary_120.contains("Balances ("), "{summary_120}");
    let (_, accounts) = summary_120
        .split_once("\nAccounts (")
        .ok_or("missing accounts")?;
    assert!(
        !accounts.contains("acct-a "),
        "fresh balance-only account should be omitted at 120 cols:\n{summary_120}"
    );
    assert!(
        accounts.contains("acct-stale"),
        "stale balance-only account should remain visible at 120 cols:\n{summary_120}"
    );
    assert!(accounts.contains("Free trial"), "{summary_120}");
    let summary_80 = text(&view, 80);
    assert!(!summary_80.contains("Balances ("), "{summary_80}");
    assert!(summary_80.contains("OpenAI Platform"), "{summary_80}");
    assert!(summary_80.contains("acct-a"), "{summary_80}");
    let details_120 = render::plain(&report(&view, &Ctx::new(120), Report::Details));
    assert!(details_120.contains("OpenAI Platform"), "{details_120}");
    assert!(details_120.contains("acct-a"), "{details_120}");
    Ok(())
}

#[test]
fn balances_table_renders_tracking_and_updated_columns_at_120_cols() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups.clear();

    let mut live = platform_account("acct-live", "org-1111111111111111");
    live.id = Uuid::from_u128(10);
    live.acquisition = AcquisitionMode::PolledApi;
    live.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 300,
    };

    let mut web = platform_account("acct-web", "org-2222222222222222");
    web.id = Uuid::from_u128(11);
    web.acquisition = AcquisitionMode::BrowserCapture;
    web.freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - 7_200,
    };
    if let Some(Note::Balance { expires_at, .. }) = web.notes.first_mut() {
        *expires_at = Some(Timestamp(NOW.0 + 2 * 86_400));
    }

    let mut manual = platform_account("acct-manual", "org-3333333333333333");
    manual.id = Uuid::from_u128(12);
    manual.acquisition = AcquisitionMode::BrowserCapture;
    manual.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 3_600,
    };
    manual.outcome = LastOutcome::Failed {
        kind: jackin_usage::accounts::FailureKind::Authentication,
        message: "sign-in required".to_owned(),
        failed_at: Some(NOW.0 - 1_800),
        retry_at: None,
    };
    if let Some(Note::Balance { expires_at, .. }) = manual.notes.first_mut() {
        *expires_at = Some(Timestamp(NOW.0 + 3 * 86_400));
    }

    let mut hook = platform_account("acct-hook", "org-4444444444444444");
    hook.id = Uuid::from_u128(13);
    hook.acquisition = AcquisitionMode::PushStatusLine;
    hook.freshness = FreshnessState::NeverRead;
    if let Some(Note::Balance { expires_at, .. }) = hook.notes.first_mut() {
        *expires_at = Some(Timestamp(NOW.0 + 4 * 86_400));
    }

    with_platform(&mut view, vec![live, web, manual, hook]);
    let rows = balance_rows(&view);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].tracking, "live");
    assert_eq!(rows[0].updated, "5m ago");
    assert_eq!(rows[1].tracking, "browser");
    assert_eq!(rows[1].updated, "stale 2h 0m");
    assert_eq!(rows[2].tracking, "browser");
    assert_eq!(rows[2].updated, "failed 1h 0m");
    assert_eq!(rows[3].tracking, "hook");
    assert_eq!(rows[3].updated, "never");

    let rendered = text(&view, 120);
    for header in ["Tracking", "Updated"] {
        assert!(rendered.contains(header), "{rendered}");
    }
    for expected in [
        "browser",
        "hook",
        "5m ago",
        "stale 2h 0m",
        "failed 1h 0m",
        "never",
    ] {
        assert!(rendered.contains(expected), "{rendered}");
    }
    Ok(())
}

#[test]
fn fresh_browser_balance_is_deduplicated_under_balances_and_live_omission_shows_partial_heading()
-> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups.clear();

    let browser_id = Uuid::from_u128(20);
    let mut browser = platform_account("OpenAI browser", "org-MMMMMMMMMMMMMMMM");
    browser.id = browser_id;
    browser.acquisition = AcquisitionMode::BrowserCapture;
    browser.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 3_600,
    };

    let mut live_one = platform_account("OpenAI live-1", "org-LLLLLLLLLLLLLLLL");
    live_one.id = Uuid::from_u128(21);
    live_one.acquisition = AcquisitionMode::PolledApi;
    live_one.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 120,
    };

    with_platform(&mut view, vec![browser.clone(), live_one.clone()]);
    let two_accounts = text(&view, 120);
    assert!(two_accounts.contains("2 accounts"), "{two_accounts}");
    assert!(
        two_accounts.contains("browser │ org-MMMMMMMM…"),
        "{two_accounts}"
    );
    assert_eq!(
        two_accounts.matches("org-MMMMMMMM").count(),
        1,
        "{two_accounts}"
    );
    assert!(!two_accounts.contains("Browser"), "{two_accounts}");
    assert!(!two_accounts.contains("Stale"), "{two_accounts}");
    assert!(
        !two_accounts.contains("jackin usage capture"),
        "{two_accounts}"
    );

    Ok(())
}

#[test]
fn balances_table_fits_120_columns_with_long_credits_next_year_expiry_web_and_failed() -> Result<()>
{
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups.clear();

    let mut row = platform_account(
        "ChatGPT / Codex long-account-name",
        "org-AAAAAAAAAAAAAAAAAAAA",
    );
    row.id = Uuid::from_u128(30);
    row.acquisition = AcquisitionMode::BrowserCapture;
    row.freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - 50_220,
    };
    row.outcome = LastOutcome::Failed {
        kind: jackin_usage::accounts::FailureKind::Network,
        message: "timeout".to_owned(),
        failed_at: Some(NOW.0 - 50_220),
        retry_at: None,
    };
    row.notes = vec![Note::Balance {
        key: "credits".to_owned(),
        label: "Credits".to_owned(),
        amount: 44_515.0,
        unit: Unit::Credits,
        approx: Some((1_780.60, Currency::USD)),
        expires_at: Some(Timestamp(NOW.0 + 52 * 86_400)),
    }];

    let mut reset_row = platform_account("acct-reset", "org-BBBBBBBBBBBBBBBBBBBB");
    reset_row.id = Uuid::from_u128(31);
    reset_row.acquisition = AcquisitionMode::PolledApi;
    reset_row.freshness = FreshnessState::PastReset {
        fetched_at: NOW.0 - 600,
        oldest_reset_at: NOW.0 - 60,
    };

    with_platform(&mut view, vec![row, reset_row]);
    let rendered = text(&view, 120);
    let table_lines: Vec<&str> = table_lines(&rendered).collect();
    assert!(table_lines.len() >= 4, "{rendered}");
    let width = table_lines[0].width();
    assert!(width <= 120, "table width {width} > 120:\n{rendered}");
    for line in &table_lines {
        assert_eq!(line.width(), width, "{rendered}");
    }
    assert!(rendered.contains("reset 10m"), "{rendered}");
    Ok(())
}

#[test]
fn balances_deduplicate_duplicate_connections() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups.clear();

    let id_a = Uuid::from_u128(101);
    let id_b = Uuid::from_u128(102);
    let mut a = platform_account("dup-a", "org-DDDDDDDDDDDDDDDD");
    a.id = id_a;
    a.duplicates = vec![id_b];
    a.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 60,
    };
    let mut b = platform_account("dup-b", "org-DDDDDDDDDDDDDDDD");
    b.id = id_b;
    b.duplicates = vec![id_a];
    b.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 120,
    };
    b.notes.push(Note::Balance {
        key: "extraWallet".to_owned(),
        label: "Extra wallet".to_owned(),
        amount: 50.0,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: Some(Timestamp(NOW.0 + 2 * 86_400)),
    });

    with_platform(&mut view, vec![a, b]);
    let rows = balance_rows(&view);
    assert_eq!(rows.len(), 2, "{rows:?}");
    Ok(())
}
