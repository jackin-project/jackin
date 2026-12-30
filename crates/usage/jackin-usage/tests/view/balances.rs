// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_testkit::assert_golden;
use jackin_usage::accounts::UsageProvider;
use jackin_usage::view::render::{self, Ctx, Tone};
use jackin_usage::view::{
    AccountQuota, Attention, Currency, Note, ProviderGroup, Report, Unit, ViewFilter, balance_rows,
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
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    with_platform(&mut view, vec![platform_account("acct-a", "org-AAAA")]);
    let narrow = text(&view, 80);
    assert!(narrow.contains("Balances ("), "{narrow}");
    assert!(!narrow.contains('┌'), "{narrow}");
    let wide = text(&view, 120);
    assert!(wide.contains("Balances ("), "{wide}");
    for header in [
        "Provider", "Account", "Wallet", "Balance", "In", "Date", "Updated",
    ] {
        assert!(wide.contains(header), "{wide}");
    }
    let attention = wide.find("Needs attention").ok_or("missing attention")?;
    let subscriptions = wide
        .find("\nSubscriptions (")
        .ok_or("missing subscriptions")?;
    let balances = wide.find("\nBalances (").ok_or("missing balances")?;
    assert!(
        attention < subscriptions && subscriptions < balances,
        "{wide}"
    );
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
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    with_platform(&mut view, vec![platform_account("acct-a", "org-AAAA")]);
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
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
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
    assert!(cells.contains(&"3d 0h"), "{wide}");
    Ok(())
}

#[test]
fn balance_rows_sort_by_expiry_soonest_first_and_no_expiry_last() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    view.groups.truncate(1);
    view.groups[0].accounts.truncate(1);
    for account in view.groups.iter_mut().flat_map(|group| &mut group.accounts) {
        account
            .notes
            .retain(|note| !matches!(note, Note::Balance { .. }));
    }
    let first = &mut view.groups[0].accounts[0];
    first.notes.push(Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
        key: "none".to_owned(),
        label: "No expiry wallet".to_owned(),
        amount: 1.0,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: None,
    });
    first.notes.push(Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
        key: "late".to_owned(),
        label: "Late wallet".to_owned(),
        amount: 2.0,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: Some(Timestamp(NOW.0 + 10 * 86_400)),
    });
    first.notes.push(Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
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
    assert_eq!(rows[0].in_text, "1d 0h");
    assert_eq!(rows[2].in_text, "-");
    assert_eq!(rows[2].date_text, "no expiry");
    Ok(())
}

fn platform_account(label: &str, org: &str) -> AccountQuota {
    AccountQuota {
        id: Uuid::nil(),
        email: None,
        email_source: None,
        concealed: false,
        label: label.to_owned(),
        identity: Some(org.to_owned()),
        plan: None,
        acquisition: AcquisitionMode::BrowserCapture,
        freshness: FreshnessState::NeverRead,
        outcome: LastOutcome::Ok,
        duplicates: Vec::new(),
        observed: Vec::new(),
        provider_resets: std::collections::BTreeMap::new(),
        saved_reset_granted_at: None,
        absent_windows: std::collections::BTreeMap::new(),
        last_windows: std::collections::BTreeMap::new(),
        meter_trees: Vec::new(),
        hidden_meters: Vec::new(),
        notes: vec![Note::Balance {
            amount_at_risk_verified: true,
            next_expires_at: None,
            credit_wallet: None,
            parts: Vec::new(),
            observed: None,
            key: "platformCredits".to_owned(),
            label: "API credit balance".to_owned(),
            amount: 200.0,
            unit: Unit::Money(Currency::USD),
            approx: None,
            expires_at: Some(Timestamp(NOW.0 + 86_400)),
        }],
        facts: Vec::new(),
        matched_profiles: Vec::new(),
        expected: None,
    }
}

fn with_platform(view: &mut jackin_usage::view::UsageView, accounts: Vec<AccountQuota>) {
    view.groups.push(ProviderGroup {
        provider: UsageProvider::OpenAiPlatform,
        name: "OpenAI API",
        accounts,
    });
}

#[test]
fn balances_table_threshold_is_120_columns() -> Result<()> {
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    with_platform(&mut view, vec![platform_account("acct-a", "org-AAAA")]);
    assert!(!table_lines(&text(&view, 119)).any(|line| line.starts_with('┌')));
    assert!(table_lines(&text(&view, 120)).any(|line| line.starts_with('┌')));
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
        (40.0, Some(14 * day + 1), Tone::Plain, Tone::Dim),
        (0.0, None, Tone::Dim, Tone::Dim),
    ];
    account.notes = cases
        .iter()
        .map(|&(amount, expires, _, _)| Note::Balance {
            amount_at_risk_verified: true,
            next_expires_at: None,
            credit_wallet: None,
            parts: Vec::new(),
            observed: None,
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
    assert_eq!(body[4].0[16].text.trim(), "no expiry");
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
    let (_, after_subs) = summary_120
        .split_once("\nSubscriptions (")
        .ok_or("missing subscriptions")?;
    let (subs, bals) = after_subs
        .split_once("\nBalances (")
        .ok_or("missing balances")?;
    assert!(
        !subs.contains("acct-a") && !subs.contains("acct-stale"),
        "balance-only accounts belong in Balances, not Subscriptions:\n{summary_120}"
    );
    assert!(
        bals.contains("acct-a") && bals.contains("acct-stale"),
        "both fresh and stale balance-only accounts should be in Balances:\n{summary_120}"
    );
    let summary_80 = text(&view, 80);
    assert!(summary_80.contains("Balances ("), "{summary_80}");
    assert!(summary_80.contains("OpenAI API"), "{summary_80}");
    assert!(summary_80.contains("acct-a"), "{summary_80}");
    let details_120 = render::plain(&report(&view, &Ctx::new(120), Report::Details));
    assert!(details_120.contains("OpenAI API"), "{details_120}");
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
    assert_eq!(rows[0].updated, "5m ago");
    assert_eq!(rows[1].updated, "browser stale");
    assert_eq!(rows[2].updated, "failed 1h 0m");
    assert_eq!(rows[3].updated, "waiting");

    let rendered = text(&view, 120);
    assert!(rendered.contains("Updated"), "{rendered}");
    for expected in ["browser stale", "5m ago", "failed 1h 0m", "waiting"] {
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
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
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
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: None,
        parts: Vec::new(),
        observed: None,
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

#[test]
fn duplicate_claude_wallet_identities_across_keys_collapse_to_one_row() -> Result<()> {
    use super::priority::provider_view;
    use jackin_usage::view::spend_priority_rows;

    let org = "11111111-1111-4111-8111-111111111111";
    let account_id = Uuid::from_u128(404);
    let observed = Timestamp(NOW.0 - 2 * 86_400);
    let wallet = |key: &str, label: &str, amount: f64| Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: Some(org.to_owned()),
        parts: Vec::new(),
        observed: Some((observed, AcquisitionMode::BrowserCapture)),
        key: key.to_owned(),
        label: label.to_owned(),
        amount,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: Some(Timestamp(NOW.0 + 4 * 86_400)),
    };
    let mut account = platform_account("claude", "org-claude");
    account.id = account_id;
    account.notes = vec![
        wallet("prepaidCredits", "Prepaid credits", 10.0),
        wallet(&format!("prepaidCredits/{org}"), "Prepaid · 11111111", 12.0),
    ];
    let mut view = provider_view(UsageProvider::Claude, vec![account]);
    let rows = balance_rows(&view);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].account_id, account_id);
    assert_eq!(rows[0].wallet, "Prepaid credits");
    let spend = spend_priority_rows(&view);
    assert_eq!(spend.len(), 1, "{spend:?}");
    let stale = render::plain(&report(&view, &Ctx::new(120), Report::Usage));
    assert_eq!(stale.matches("STALE").count(), 1, "{stale}");
    assert!(!stale.contains("Prepaid · 11111111"), "{stale}");

    view.attention = vec![
        Attention::ExpiringBalance {
            account: account_id,
            key: "prepaidCredits".to_owned(),
        },
        Attention::ExpiringBalance {
            account: account_id,
            key: format!("prepaidCredits/{org}"),
        },
    ];
    let expiring = render::plain(&report(&view, &Ctx::new(120), Report::Usage));
    assert_eq!(expiring.matches("EXPIRING").count(), 1, "{expiring}");
    assert!(!expiring.contains("Prepaid · 11111111"), "{expiring}");
    Ok(())
}

#[test]
fn duplicate_claude_connections_with_distinct_orgs_keep_separate_wallets() -> Result<()> {
    use super::priority::provider_view;

    let org1 = "11111111-1111-4111-8111-111111111111";
    let org2 = "22222222-2222-4222-8222-222222222222";
    let observed = Timestamp(NOW.0 - 3_600);
    let wallet = |key: &str, org: &str, amount: f64| Note::Balance {
        amount_at_risk_verified: true,
        next_expires_at: None,
        credit_wallet: Some(org.to_owned()),
        parts: Vec::new(),
        observed: Some((observed, AcquisitionMode::BrowserCapture)),
        key: key.to_owned(),
        label: "Prepaid credits".to_owned(),
        amount,
        unit: Unit::Money(Currency::USD),
        approx: None,
        expires_at: Some(Timestamp(NOW.0 + 4 * 86_400)),
    };
    let id_a = Uuid::from_u128(410);
    let id_b = Uuid::from_u128(411);
    let mut a = platform_account("claude-a", "org-a");
    a.id = id_a;
    a.duplicates = vec![id_b];
    a.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 120,
    };
    a.notes = vec![wallet("prepaidCredits", org1, 10.0)];
    let mut b = platform_account("claude-b", "org-b");
    b.id = id_b;
    b.duplicates = vec![id_a];
    b.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 60,
    };
    b.notes = vec![
        wallet("prepaidCredits", org2, 20.0),
        wallet(&format!("prepaidCredits/{org2}"), org2, 25.0),
    ];

    let view = provider_view(UsageProvider::Claude, vec![a, b]);
    let rows = balance_rows(&view);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let a_row = rows
        .iter()
        .find(|row| row.account_id == id_a)
        .ok_or("missing first org row")?;
    let b_row = rows
        .iter()
        .find(|row| row.account_id == id_b)
        .ok_or("missing second org row")?;
    assert_eq!(a_row.balance, "10 USD");
    assert_eq!(b_row.balance, "20 USD");
    Ok(())
}

#[test]
fn duplicate_credit_wallets_use_the_latest_reading() {
    use super::priority::{at, balance_with_key, provider_view};
    use jackin_usage::presentation::covered_keys;
    use jackin_usage::view::spend_priority_rows;

    let first = at(86_400);
    let second = at(2 * 86_400);
    let wallet = |expiry: Timestamp, amount| {
        balance_with_key(
            "platformCredits",
            "API credit balance",
            amount,
            Unit::Money(Currency::USD),
            Some(expiry),
        )
    };
    let mut older = platform_account("older", "org-example");
    older.id = Uuid::from_u128(101);
    older.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 120,
    };
    older.notes = vec![
        wallet(first, 50.0),
        balance_with_key(
            "extraWallet",
            "Extra wallet",
            5.0,
            Unit::Money(Currency::USD),
            None,
        ),
    ];
    let mut latest = platform_account("latest", "org-example");
    latest.id = Uuid::from_u128(102);
    latest.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 60,
    };
    latest.notes = vec![wallet(second, 40.0)];
    older.duplicates = vec![latest.id];
    latest.duplicates = vec![older.id];

    assert_eq!(covered_keys(&latest), ["platformCredits"]);

    let view = provider_view(UsageProvider::OpenAiPlatform, vec![older, latest]);
    let rows = balance_rows(&view);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].expires_at, Some(second));
    assert_eq!(rows[0].account_id, Uuid::from_u128(102));
    assert_eq!(rows[1].expires_at, None);
    assert_eq!(rows[1].account_id, Uuid::from_u128(101));
    let spend = spend_priority_rows(&view);
    assert_eq!(spend.len(), 1, "{spend:?}");
    assert_eq!(spend[0].deadline_at, second);
    assert_eq!(spend[0].account_id, Uuid::from_u128(102));
}

#[test]
fn openrouter_multi_meter_and_spend_only_accounts_render_completely_under_balances() -> Result<()> {
    use jackin_usage::view::{Meter, MeterTree, PositiveAmount, Role, Used, UsedFraction};

    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    let or_group = view
        .groups
        .iter_mut()
        .find(|group| group.provider == UsageProvider::OpenRouter)
        .ok_or("missing OpenRouter group")?;
    let mut multi = or_group.accounts[0].clone();
    multi.id = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_0201);
    multi.label = "multi-key".to_owned();
    multi.plan = Some("Pay-as-you-go".to_owned());
    multi.meter_trees = vec![
        MeterTree {
            root: Meter {
                key: "keyLimit".to_owned(),
                name: "Key limit".to_owned(),
                role: Role::Overall,
                window_secs: None,
                resets_at: None,
                used: Used::Amount {
                    used: 9.5,
                    limit: PositiveAmount::new(10.0).ok_or("positive limit")?,
                    unit: Unit::Money(Currency::USD),
                },
                rolled_over: false,
                expected: None,
            },
            children: Vec::new(),
        },
        MeterTree {
            root: Meter {
                key: "freeRequests".to_owned(),
                name: "Free requests".to_owned(),
                role: Role::Addon,
                window_secs: Some(86_400),
                resets_at: Some(Timestamp(NOW.0 + 36_000)),
                used: Used::Fraction(UsedFraction::new(0.25)),
                rolled_over: false,
                expected: None,
            },
            children: Vec::new(),
        },
    ];
    multi.notes = vec![Note::Spend {
        today: Some(12.34),
        week: Some(123.45),
        month: Some(1_234.56),
        byok: None,
        currency: Currency::USD,
    }];

    let mut spend_only = multi.clone();
    spend_only.id = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_0202);
    spend_only.label = "spend-only".to_owned();
    spend_only.meter_trees.clear();

    or_group.accounts = vec![multi, spend_only];
    let wide = text(&view, 120);
    let balances_section = wide
        .split("Balances (")
        .nth(1)
        .ok_or("missing Balances section")?;
    assert!(balances_section.contains("Key limit"), "{balances_section}");
    assert!(balances_section.contains("95% used"), "{balances_section}");
    assert!(
        balances_section.contains("9.5 of 10 USD used · 0.50 USD left"),
        "{balances_section}"
    );
    assert!(
        balances_section.contains("Free requests"),
        "{balances_section}"
    );
    assert!(balances_section.contains("25% used"), "{balances_section}");
    assert!(
        balances_section.contains("today 12.34 USD")
            && balances_section.contains("week 123.45 USD")
            && balances_section.contains("month 1,234.56 USD"),
        "{balances_section}"
    );
    assert_eq!(
        balances_section.matches("today 12.34 USD").count(),
        2,
        "expected one Spend line per account without duplication:\n{balances_section}"
    );

    let wide_lines = render::ansi(&report(&view, &Ctx::new(120), Report::Usage));
    assert!(
        wide_lines.lines().any(|line| line.contains("Key limit")
            && line.contains("\u{1b}[31m")
            && line.contains("95% used\u{1b}[0m")),
        "expected critical tone on 95% Key limit:\n{wide_lines}"
    );

    let narrow = text(&view, 80);
    assert!(narrow.contains("Key limit"), "{narrow}");
    assert!(narrow.contains("Free requests"), "{narrow}");
    assert!(narrow.contains("month 1,234.56 USD"), "{narrow}");
    Ok(())
}

#[test]
fn openrouter_single_key_limit_subrows_do_not_truncate_at_wide_width() -> Result<()> {
    use jackin_usage::view::{Meter, MeterTree, PositiveAmount, Role, Used};

    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    let or_group = view
        .groups
        .iter_mut()
        .find(|group| group.provider == UsageProvider::OpenRouter)
        .ok_or("missing OpenRouter group")?;

    let mut single_key = or_group.accounts[0].clone();
    single_key.plan = Some("Pay-as-you-go".to_owned());
    single_key.meter_trees = vec![MeterTree {
        root: Meter {
            key: "keyLimit".to_owned(),
            name: "Key limit".to_owned(),
            role: Role::Overall,
            window_secs: None,
            resets_at: None,
            used: Used::Amount {
                used: 123.45,
                limit: PositiveAmount::new(500.0).ok_or("positive limit")?,
                unit: Unit::Money(Currency::USD),
            },
            rolled_over: false,
            expected: None,
        },
        children: Vec::new(),
    }];
    single_key.notes = vec![Note::Spend {
        today: Some(0.0),
        week: Some(2.0),
        month: Some(5.0),
        byok: None,
        currency: Currency::USD,
    }];
    or_group.accounts = vec![single_key];

    let wide = text(&view, 120);
    let balances_section = wide
        .split("Balances (")
        .nth(1)
        .ok_or("missing Balances section")?;
    assert!(
        balances_section.contains("123.45 of 500 USD used · 376.55 USD left"),
        "{balances_section}"
    );
    assert!(
        balances_section.contains("today 0 USD · week 2 USD · month 5 USD"),
        "{balances_section}"
    );
    assert!(
        !balances_section.contains('…'),
        "unexpected truncation in single-key Balances table:\n{balances_section}"
    );
    Ok(())
}

#[test]
fn balances_table_and_card_preserve_duplicate_short_id_across_approx_modes() -> Result<()> {
    use std::collections::BTreeMap;

    use jackin_usage::accounts::{
        AccountPreferences, ConnectedAccount, Email, EmailSource, SnapshotBundle,
    };
    use jackin_usage::view::build_from_bundle;
    use serde_json::json;

    let alpha_id = Uuid::from_u128(0x1111_0001_0000_4000_8000_0000_0000_0001);
    let beta_a_id = Uuid::from_u128(0x2222_0001_0000_4000_8000_0000_0000_0002);
    let beta_b_id = Uuid::from_u128(0x3333_0002_0000_4000_8000_0000_0000_0003);

    let alpha_email =
        Email::parse("alpha-very-long-balance-account-name@example.com").ok_or("alpha email")?;
    let beta_email =
        Email::parse("beta-very-long-balance-account-name@example.com").ok_or("beta email")?;

    let mut identities = BTreeMap::new();
    identities.insert(alpha_id, "org-alpha".to_owned());
    identities.insert(beta_a_id, "org-beta-dup".to_owned());
    identities.insert(beta_b_id, "org-beta-dup".to_owned());

    let make_bundle = |currency: &str, approx_usd: Option<f64>| {
        let mut resource = json!({
            "kind": "balance",
            "label": "PrepaidLongWalletNameForTableShrink",
            "available": 123.45,
            "unit": currency,
            "expiresAt": NOW.0 + 5 * 86_400,
        });
        if let Some(approx) = approx_usd {
            resource["approxUsd"] = json!(approx);
        }
        let snap = json!({ "resources": { "prepaid": resource } });
        let row = |id, email: &Email, label: &str, position| {
            (
                (
                    ConnectedAccount {
                        id,
                        provider: UsageProvider::OpenRouter,
                        email: Some(email.clone()),
                        email_source: Some(EmailSource::Provider),
                        label: label.to_owned(),
                        position,
                        preferences: AccountPreferences::default(),
                        acquisition: AcquisitionMode::PolledApi,
                    },
                    Some(NOW.0 - 60),
                    Some(snap.clone()),
                ),
                None,
            )
        };
        SnapshotBundle {
            identities: identities.clone(),
            entries: vec![
                row(alpha_id, &alpha_email, "Alpha", 0),
                row(beta_a_id, &beta_email, "Beta", 1),
                row(beta_b_id, &beta_email, "Beta", 2),
            ],
            ..SnapshotBundle::default()
        }
    };

    let beta_a_short = jackin_usage::view::short_id(beta_a_id);
    let beta_b_short = jackin_usage::view::short_id(beta_b_id);

    for (currency, approx) in [("usd", None), ("cny", Some(17.5))] {
        let bundle = make_bundle(currency, approx);
        let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, super::OFFSET);

        let table = render::plain(&balances_lines(&view, &Ctx::new(120)));
        assert!(
            table.contains('┌'),
            "expected Balances table for {currency}:\n{table}"
        );
        let alpha_row = table
            .lines()
            .find(|line| line.contains("alpha-very-long-balance"))
            .ok_or("missing alpha balance row")?;
        let alpha_account = alpha_row.split('│').nth(2).unwrap_or("").trim();
        assert!(
            !alpha_account.contains("… · Alpha"),
            "expected email ahead of nickname in Balances Account `{alpha_account}`:\n{table}"
        );
        let beta_row = table
            .lines()
            .find(|line| line.contains("beta-very-long-balance"))
            .ok_or("missing beta balance row")?;
        let beta_account = beta_row.split('│').nth(2).unwrap_or("").trim();
        assert!(
            beta_account.ends_with(&format!("#{beta_a_short}"))
                || beta_account.ends_with(&format!("#{beta_b_short}")),
            "expected duplicate short id preserved in Balances Account `{beta_account}`:\n{table}"
        );

        let narrow_report = render::plain(&report(&view, &Ctx::new(50), Report::Usage));
        let balances_section = narrow_report
            .split("Balances (")
            .nth(1)
            .ok_or("missing narrow Balances section")?;
        let alpha_card = balances_section
            .lines()
            .find(|line| line.contains("alpha-very-long-balance"))
            .ok_or("missing alpha card header")?;
        assert!(
            !alpha_card.contains("… · Alpha"),
            "expected email ahead of nickname in narrow card `{alpha_card}`:\n{balances_section}"
        );
        assert!(
            alpha_card.ends_with("1m ago"),
            "expected timestamp preserved on alpha card `{alpha_card}`:\n{balances_section}"
        );
        let beta_card = balances_section
            .lines()
            .find(|line| line.contains("beta-very-long-balance"))
            .ok_or("missing beta card header")?;
        assert!(
            beta_card.contains(&format!("#{beta_a_short}"))
                || beta_card.contains(&format!("#{beta_b_short}")),
            "expected duplicate short id preserved in narrow card `{beta_card}`:\n{balances_section}"
        );
        assert!(
            beta_card.ends_with("1m ago"),
            "expected timestamp preserved on beta card `{beta_card}`:\n{balances_section}"
        );
    }
    Ok(())
}

#[test]
fn snapshot_balance_resources_are_capped() -> Result<()> {
    use jackin_usage::accounts::{
        AccountPreferences, AcquisitionMode, ConnectedAccount, SnapshotBundle,
    };
    use jackin_usage::view::balances::MAX_BALANCE_RESOURCES;
    use jackin_usage::view::build_from_bundle;
    use serde_json::json;

    let resources: serde_json::Map<String, serde_json::Value> = (0..600)
        .map(|index| {
            (
                format!("wallet-{index}"),
                json!({
                    "kind": "balance",
                    "unit": "usd",
                    "currency": "USD",
                    "available": index,
                }),
            )
        })
        .collect();
    let snapshot = json!({"resources": resources});
    let account = ConnectedAccount {
        id: Uuid::from_u128(700),
        provider: UsageProvider::OpenAiPlatform,
        email: None,
        email_source: None,
        label: "Capped".to_owned(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    };
    let bundle = SnapshotBundle {
        entries: vec![((account, Some(NOW.0), Some(snapshot)), None)],
        ..SnapshotBundle::default()
    };
    let view = build_from_bundle(&bundle, &ViewFilter::default(), NOW, 0);
    let rows = balance_rows(&view);
    assert_eq!(rows.len(), MAX_BALANCE_RESOURCES);
    Ok(())
}
