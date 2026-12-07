// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_testkit::assert_golden;
use jackin_usage::accounts::UsageProvider;
use jackin_usage::view::render::{self, Ctx};
use jackin_usage::view::{
    AccountQuota, Currency, Note, ProviderGroup, Report, Unit, ViewFilter, balance_rows, report,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use unicode_width::UnicodeWidthStr;
use uuid::Uuid;

use super::{NOW, Result, Seeded};

fn text(view: &jackin_usage::view::UsageView, width: u16) -> String {
    render::plain(&report(view, &Ctx::new(width), Report::Usage))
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
    let cards = wide.find("\nClaude").ok_or("missing cards")?;
    assert!(attention < balances && balances < cards, "{wide}");
    let table: Vec<&str> = wide
        .lines()
        .filter(|line| line.contains('│') || line.contains('┌') || line.contains('└'))
        .collect();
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
    let row = wide
        .lines()
        .find(|line| line.contains("Prepaid · Acme"))
        .ok_or("missing prepaid row")?;
    assert!(row.contains("1,234.50 USD"), "{wide}");
    assert!(row.contains("(in 3d 0h)"), "{wide}");
    assert!(!row.contains('…'), "{wide}");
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
        acquisition: AcquisitionMode::ManualBrowserCapture,
        freshness: FreshnessState::NeverRead,
        outcome: LastOutcome::Ok,
        duplicates: Vec::new(),
        main: None,
        secondary: Vec::new(),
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
fn balance_only_accounts_are_omitted_from_summary_cards_when_balances_table_is_shown() -> Result<()>
{
    let seeded = Seeded::new()?;
    let mut view = seeded.view(&ViewFilter::default(), NOW)?;
    let mut fresh_balance = platform_account("OpenAI acct-a", "org-AAAAAAAAAAAAAAAAAAAA");
    fresh_balance.id = Uuid::from_u128(1);
    fresh_balance.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 60,
    };
    let mut stale_balance = platform_account("OpenAI acct-stale", "org-CCCCCCCCCCCCCCCCCCCC");
    stale_balance.id = Uuid::from_u128(3);
    stale_balance.freshness = FreshnessState::Stale {
        fetched_at: NOW.0 - 50_000,
    };
    let mut with_offer = platform_account("Google Cloud acct-b", "billing-bbbb");
    with_offer.id = Uuid::from_u128(2);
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
    assert!(
        !summary_120.contains("  acct-a "),
        "fresh balance-only card should be omitted at 120 cols:\n{summary_120}"
    );
    assert!(
        summary_120.contains("  acct-stale "),
        "stale balance-only card should remain visible at 120 cols:\n{summary_120}"
    );
    assert!(summary_120.contains("Free trial upgrade"), "{summary_120}");
    let summary_80 = text(&view, 80);
    assert!(!summary_80.contains("Balances ("), "{summary_80}");
    assert!(summary_80.contains("OpenAI Platform"), "{summary_80}");
    assert!(summary_80.contains("acct-a"), "{summary_80}");
    let details_120 = render::plain(&report(&view, &Ctx::new(120), Report::Details));
    assert!(details_120.contains("OpenAI Platform"), "{details_120}");
    assert!(details_120.contains("acct-a"), "{details_120}");
    Ok(())
}
