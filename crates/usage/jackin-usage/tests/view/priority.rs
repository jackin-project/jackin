// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::accounts::{
    AccountPreferences, ConnectedAccount, FailureKind, SnapshotBundle, UsageProvider,
};
use jackin_usage::view::render;
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, Note, PositiveAmount, ProviderGroup, Report, ResetCredit,
    ResetStatus, Role, SPEND_PRIORITY_MIN_WIDTH, Span, SpendKind, Unit, UsageView, Used,
    UsedFraction, ViewFilter, build_from_bundle, report, spend_priority_lines, spend_priority_rows,
    text,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use serde_json::json;
use uuid::Uuid;

use super::{NOW, OFFSET, Result, Seeded};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;
const USD: Unit = Unit::Money(Currency::USD);

fn at(seconds: i64) -> Timestamp {
    Timestamp(NOW.0 + seconds)
}

fn balance(label: &str, amount: f64, unit: Unit, expires_at: Option<Timestamp>) -> Note {
    Note::Balance {
        key: label.to_owned(),
        label: label.to_owned(),
        amount,
        unit,
        approx: None,
        expires_at,
    }
}

fn meter(name: &str, role: Role, used: f64, resets_at: Option<Timestamp>) -> Meter {
    Meter {
        key: name.to_owned(),
        name: name.to_owned(),
        role,
        window_secs: None,
        resets_at,
        used: Used::Fraction(UsedFraction::new(used)),
        rolled_over: false,
    }
}

fn account(id: u128, label: &str, notes: Vec<Note>, meters: Vec<Meter>) -> AccountQuota {
    let mut meters = meters.into_iter();
    AccountQuota {
        id: Uuid::from_u128(id),
        label: label.to_owned(),
        identity: None,
        plan: None,
        acquisition: AcquisitionMode::PolledApi,
        freshness: FreshnessState::Fresh {
            fetched_at: NOW.0 - 60,
        },
        outcome: LastOutcome::Ok,
        duplicates: Vec::new(),
        main: meters.next(),
        secondary: meters.collect(),
        hidden_meters: Vec::new(),
        notes,
        facts: Vec::new(),
    }
}

fn view(accounts: Vec<AccountQuota>) -> UsageView {
    UsageView {
        now: NOW,
        utc_offset_secs: OFFSET,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups: vec![ProviderGroup {
            provider: UsageProvider::Claude,
            name: "Claude",
            accounts,
        }],
        attention: Vec::new(),
    }
}

#[test]
fn spend_priority_sorts_positive_balances_by_expiry_then_normalized_amount() {
    let view = view(vec![account(
        1,
        "work",
        vec![
            balance("Later", 1_000.0, USD, Some(at(5 * DAY))),
            balance("Cents", 4_000.0, Unit::Cents, Some(at(3 * DAY))),
            balance("Prepaid", 100.0, USD, Some(at(3 * DAY))),
            balance("Expired", 800.0, USD, Some(NOW)),
            balance("Zero", 0.0, USD, Some(at(DAY))),
            balance("Negative", -1.0, USD, Some(at(DAY))),
            balance("Undated", 5.0, USD, None),
        ],
        Vec::new(),
    )]);

    let rows = spend_priority_rows(&view);
    let found: Vec<_> = rows
        .iter()
        .map(|row| (row.kind, row.spendable.as_str(), row.deadline_at))
        .collect();
    assert_eq!(
        found,
        [
            (SpendKind::ExpiringBalance, "Prepaid · 100 USD", at(3 * DAY)),
            (
                SpendKind::ExpiringBalance,
                "Cents · 4,000 cents",
                at(3 * DAY)
            ),
            (SpendKind::ExpiringBalance, "Later · 1,000 USD", at(5 * DAY)),
        ],
    );
    assert_eq!(rows[0].deadline, "27 Nov (in 3d 0h)");
}

#[test]
fn spend_priority_orders_resets_and_quota_and_excludes_unusable_readings() {
    let credit = |kind: &str, status, remaining, expires_at, index| ResetCredit {
        kind: kind.to_owned(),
        status,
        expires_at,
        remaining,
        index,
    };
    let mut rolled = meter("Rolled", Role::Overall, 0.1, Some(at(HOUR)));
    rolled.rolled_over = true;
    let mut failed = account(
        4,
        "failed",
        vec![balance("Unavailable", 50.0, USD, Some(at(HOUR)))],
        vec![meter("Unavailable", Role::Overall, 0.0, Some(at(HOUR)))],
    );
    failed.outcome = LastOutcome::Failed {
        kind: FailureKind::Authentication,
        message: "Sign in again".to_owned(),
        retry_at: None,
        failed_at: Some(NOW.0),
    };
    let view = view(vec![
        account(
            1,
            "mixed",
            vec![
                balance("Credits", 100.0, USD, Some(at(4 * HOUR))),
                Note::Resets(vec![
                    credit("full", ResetStatus::Ready, 3, at(6 * HOUR), 0),
                    credit("full", ResetStatus::Ready, 2, at(4 * HOUR), 1),
                    credit("full", ResetStatus::Queued, 10, at(HOUR), 2),
                    credit("full", ResetStatus::Ready, 0, at(HOUR), 3),
                    credit("full", ResetStatus::Ready, 10, NOW, 4),
                    credit("scoped", ResetStatus::Ready, 1, at(5 * HOUR), 5),
                    credit("full", ResetStatus::Unavailable, 10, at(HOUR), 6),
                ]),
            ],
            vec![
                meter("Smaller pool", Role::Overall, 0.8, Some(at(4 * HOUR))),
                meter("Scoped", Role::Scoped, 0.1, Some(at(4 * HOUR))),
                meter("Weekly", Role::Overall, 0.5, Some(at(4 * HOUR))),
                meter("Later", Role::Overall, 0.0, Some(at(8 * HOUR))),
            ],
        ),
        account(
            2,
            "boundary",
            Vec::new(),
            vec![
                meter("Overall", Role::Overall, 0.5, Some(at(9 * HOUR))),
                meter("Ending soon", Role::Scoped, 0.9, Some(at(4 * HOUR))),
            ],
        ),
        account(
            3,
            "unusable",
            Vec::new(),
            vec![
                rolled,
                meter("Spent", Role::Overall, 0.900_001, Some(at(HOUR))),
                meter("Reset now", Role::Overall, 0.0, Some(NOW)),
                meter("Unknown", Role::Overall, 0.0, None),
            ],
        ),
        failed,
    ]);

    let rows = spend_priority_rows(&view);
    let found: Vec<_> = rows
        .iter()
        .map(|row| (row.deadline_at, row.kind, row.account.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (at(4 * HOUR), SpendKind::ExpiringBalance, "mixed"),
            (at(4 * HOUR), SpendKind::ResetCredit, "mixed"),
            (at(4 * HOUR), SpendKind::QuotaWindow, "mixed"),
            (at(4 * HOUR), SpendKind::QuotaWindow, "boundary"),
            (at(5 * HOUR), SpendKind::ResetCredit, "mixed"),
            (at(6 * HOUR), SpendKind::ResetCredit, "mixed"),
        ],
    );
    assert_eq!(rows[1].spendable, "2 ready full resets");
    assert_eq!(rows[4].spendable, "1 ready scoped reset");
    assert_eq!(rows[5].spendable, "3 ready full resets");
    assert_eq!(rows[2].spendable, "Weekly · 50% left");
    assert_eq!(rows[2].deadline, "in 4h 0m · Wed 02:37");
    assert_eq!(rows[3].spendable, "Ending soon · 10% left");
}

#[test]
fn spend_priority_excludes_infinity_and_prefers_usd_over_unrelated_units() {
    let jpy = Unit::Money(Currency::new("JPY").expect("JPY"));
    let view = view(vec![account(
        1,
        "treasury",
        vec![
            balance("Infinite", f64::INFINITY, USD, Some(at(DAY))),
            balance("Yen", 120.0, jpy, Some(at(DAY))),
            balance("Dollars", 100.0, USD, Some(at(DAY))),
            balance("Credits", 1_000.0, Unit::Credits, Some(at(DAY))),
        ],
        Vec::new(),
    )]);

    let spendable: Vec<_> = spend_priority_rows(&view)
        .into_iter()
        .map(|row| row.spendable)
        .collect();
    assert_eq!(
        spendable,
        [
            "Dollars · 100 USD",
            "Credits · 1,000 credits",
            "Yen · 120 JPY",
        ],
    );
}

#[test]
fn spend_priority_includes_exact_90_percent_amount_meter_and_deduplicates_connections() {
    let id_a = Uuid::from_u128(10);
    let id_b = Uuid::from_u128(11);
    let mut dup_a = account(
        10,
        "shared",
        Vec::new(),
        vec![Meter {
            key: "budget".to_owned(),
            name: "Budget".to_owned(),
            role: Role::Overall,
            window_secs: None,
            resets_at: Some(at(4 * HOUR)),
            used: Used::Amount {
                used: 0.27,
                limit: PositiveAmount::new(0.30).expect("positive"),
                unit: USD,
            },
            rolled_over: false,
        }],
    );
    dup_a.duplicates = vec![id_b];
    let mut dup_b = account(
        11,
        "shared",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.2, Some(at(4 * HOUR)))],
    );
    dup_b.freshness = FreshnessState::Fresh {
        fetched_at: NOW.0 - 30,
    };
    dup_b.duplicates = vec![id_a];
    let id_c = Uuid::from_u128(12);
    let other = account(
        12,
        "distinct",
        vec![balance("Credits", 25.0, USD, Some(at(4 * HOUR)))],
        Vec::new(),
    );

    let rows = spend_priority_rows(&view(vec![dup_a, dup_b, other]));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].account_id, id_c);
    assert_eq!(rows[1].account_id, id_b);
    assert_eq!(rows[0].parallel_count, 2);
    assert_eq!(rows[0].run, "parallel (2)");
    assert_eq!(rows[1].parallel_count, 2);

    let over_limit = account(
        14,
        "over90",
        Vec::new(),
        vec![Meter {
            key: "budget".to_owned(),
            name: "Budget".to_owned(),
            role: Role::Overall,
            window_secs: None,
            resets_at: Some(at(4 * HOUR)),
            used: Used::Amount {
                used: 9_000_000_005.0,
                limit: PositiveAmount::new(10_000_000_000.0).expect("positive"),
                unit: USD,
            },
            rolled_over: false,
        }],
    );
    let single = view(vec![
        account(
            13,
            "exact90",
            Vec::new(),
            vec![Meter {
                key: "budget".to_owned(),
                name: "Budget".to_owned(),
                role: Role::Overall,
                window_secs: None,
                resets_at: Some(at(4 * HOUR)),
                used: Used::Amount {
                    used: 0.27,
                    limit: PositiveAmount::new(0.30).expect("positive"),
                    unit: USD,
                },
                rolled_over: false,
            }],
        ),
        over_limit,
    ]);
    let exact_rows = spend_priority_rows(&single);
    assert_eq!(exact_rows.len(), 1);
    assert_eq!(exact_rows[0].spendable, "Budget · 10% left");
    assert_eq!(exact_rows[0].run, "now");
}

#[test]
fn spend_priority_handles_extreme_timestamps_and_leading_spaces_at_narrow_width() {
    let mut view = view(vec![account(
        20,
        "boundary",
        vec![balance(
            "Extreme",
            10.0,
            USD,
            Some(Timestamp(253_402_300_799)),
        )],
        Vec::new(),
    )]);
    view.utc_offset_secs = 7 * 3600;

    let rows = spend_priority_rows(&view);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].deadline.contains("9999-12-31"),
        "{:?}",
        rows[0].deadline
    );

    assert_eq!(text::truncate("x", 0), "");
    let part = text::Part::new(
        format!("{}Budget", " ".repeat(34)),
        jackin_usage::view::Tone::Plain,
    );
    let wrapped = text::wrap(vec![Span::strong("  1  ")], 5, &[part], 40);
    assert!(wrapped.iter().all(|line| line.width() <= 40), "{wrapped:?}");
    let shown = render::plain(&wrapped);
    assert!(shown.contains("Budget"), "{shown}");
    assert!(!shown.contains('…'), "{shown}");
}

#[test]
fn spend_priority_excludes_quota_windows_blocked_by_exhausted_overall_limits() {
    let blocked = account(
        30,
        "blocked",
        Vec::new(),
        vec![
            meter("Session", Role::Overall, 0.5, Some(at(HOUR))),
            meter("Scoped", Role::Scoped, 0.1, Some(at(HOUR))),
            meter("Weekly", Role::Overall, 1.0, Some(at(2 * DAY))),
        ],
    );
    let session_hit_but_weekly_has_headroom = account(
        31,
        "weekly_open",
        Vec::new(),
        vec![
            meter("Session", Role::Overall, 1.0, Some(at(HOUR))),
            meter("Weekly", Role::Overall, 0.5, Some(at(2 * DAY))),
        ],
    );
    let addon_still_available = account(
        32,
        "addon_open",
        Vec::new(),
        vec![
            meter("Weekly", Role::Overall, 1.0, Some(at(2 * DAY))),
            meter("Extra usage", Role::Addon, 0.2, Some(at(DAY))),
        ],
    );
    let scoped_blocked = account(
        33,
        "spark_blocked",
        Vec::new(),
        vec![
            meter("spark", Role::Scoped, 0.5, Some(at(HOUR))),
            meter("sparkWeekly", Role::Scoped, 1.0, Some(at(2 * DAY))),
        ],
    );
    let unrelated_scope_open = account(
        34,
        "other_scope",
        Vec::new(),
        vec![
            meter("spark", Role::Scoped, 0.5, Some(at(HOUR))),
            meter("3p-weekly", Role::Scoped, 1.0, Some(at(2 * DAY))),
        ],
    );

    let rows = spend_priority_rows(&view(vec![
        blocked,
        session_hit_but_weekly_has_headroom,
        addon_still_available,
        scoped_blocked,
        unrelated_scope_open,
    ]));
    let summary: Vec<_> = rows
        .iter()
        .map(|row| (row.account.as_str(), row.spendable.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("other_scope", "spark · 50% left"),
            ("addon_open", "Extra usage · 80% left"),
            ("weekly_open", "Weekly · 50% left"),
        ],
    );
}

#[test]
fn spend_priority_blocks_hidden_and_paired_minimax_model_limits() {
    let mut hidden = std::collections::BTreeSet::new();
    hidden.insert("weekly".to_owned());
    let bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id: Uuid::from_u128(35),
                    provider: UsageProvider::ChatGpt,
                    label: "hidden_weekly".to_owned(),
                    position: 0,
                    preferences: AccountPreferences {
                        hidden,
                        ..AccountPreferences::default()
                    },
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({
                    "resources": {
                        "session": {
                            "kind": "consumption",
                            "unit": "percent",
                            "used": 50.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + HOUR,
                        },
                        "weekly": {
                            "kind": "consumption",
                            "unit": "percent",
                            "used": 100.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + 2 * DAY,
                        },
                    }
                })),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let built = build_from_bundle(&bundle, &ViewFilter::default(), NOW, OFFSET);
    assert!(spend_priority_rows(&built).is_empty(), "{built:?}");

    let minimax_bundle = SnapshotBundle {
        entries: vec![(
            (
                ConnectedAccount {
                    id: Uuid::from_u128(36),
                    provider: UsageProvider::MiniMax,
                    label: "minimax_model_pair".to_owned(),
                    position: 0,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({
                    "resources": {
                        "image-01/interval": {
                            "kind": "consumption",
                            "unit": "count",
                            "used": 50.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + HOUR,
                        },
                        "image-01/weekly": {
                            "kind": "consumption",
                            "unit": "count",
                            "used": 100.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + 2 * DAY,
                        },
                        "speech-01/interval": {
                            "kind": "consumption",
                            "unit": "count",
                            "used": 25.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + HOUR,
                        },
                    }
                })),
            ),
            None,
        )],
        ..SnapshotBundle::default()
    };
    let minimax_view = build_from_bundle(&minimax_bundle, &ViewFilter::default(), NOW, OFFSET);
    let minimax_rows = spend_priority_rows(&minimax_view);
    assert_eq!(minimax_rows.len(), 1, "{minimax_rows:?}");
    assert_eq!(minimax_rows[0].spendable, "speech-01/interval · 75% left");
}

#[test]
fn spend_priority_groups_from_the_leader_deadline_and_counts_distinct_accounts() {
    let expiring = |label, seconds| balance(label, 10.0, USD, Some(at(seconds)));
    let view = view(vec![
        account(
            1,
            "first",
            vec![expiring("First", HOUR), expiring("Same account", 3 * HOUR)],
            Vec::new(),
        ),
        account(
            2,
            "near leader",
            vec![expiring("Next", 3 * HOUR + 1)],
            Vec::new(),
        ),
        account(
            3,
            "near boundary",
            vec![expiring("Equal", 5 * HOUR + 1)],
            Vec::new(),
        ),
        account(
            4,
            "after near",
            vec![expiring("Outside", 5 * HOUR + 2)],
            Vec::new(),
        ),
        account(5, "day leader", vec![expiring("Day", DAY)], Vec::new()),
        account(
            6,
            "day boundary",
            vec![expiring("Two days", 2 * DAY)],
            Vec::new(),
        ),
        account(
            7,
            "after day",
            vec![expiring("Outside", 2 * DAY + 1)],
            Vec::new(),
        ),
    ]);

    let schedule: Vec<_> = spend_priority_rows(&view)
        .into_iter()
        .map(|row| (row.account, row.rank, row.parallel_count, row.run))
        .collect();
    let expected = [
        ("first", 1, 1, "now"),
        ("first", 1, 1, "now"),
        ("near leader", 2, 2, "parallel (2)"),
        ("near boundary", 2, 2, "parallel (2)"),
        ("after near", 3, 1, "next"),
        ("day leader", 4, 2, "parallel (2)"),
        ("day boundary", 4, 2, "parallel (2)"),
        ("after day", 5, 1, "next"),
    ];
    assert_eq!(
        schedule
            .iter()
            .map(|(account, rank, count, run)| (account.as_str(), *rank, *count, run.as_str()))
            .collect::<Vec<_>>(),
        expected,
    );
}

#[test]
fn spend_priority_draws_a_table_at_100_columns_and_wraps_below_it() {
    let label = "Development account with a long label and 日本語";
    let view = view(vec![account(
        1,
        label,
        vec![balance(
            "Prepaid development budget",
            200.0,
            USD,
            Some(at(DAY)),
        )],
        Vec::new(),
    )]);

    assert_eq!(SPEND_PRIORITY_MIN_WIDTH, 100);
    let ctx = Ctx::new(100);
    let wide = spend_priority_lines(&view, &ctx);
    assert_eq!(wide[0].0, [Span::strong("Spend first (1)")]);
    let table = &wide[1..];
    assert!(table.iter().all(|line| line.width() == table[0].width()));
    assert!(table[0].width() <= ctx.columns());
    let shown = render::plain(table);
    for text in [
        "┌",
        "┬",
        "┐",
        "├",
        "┼",
        "┤",
        "└",
        "┴",
        "┘",
        "Priority",
        "Provider",
        "Account",
        "Spendable",
        "Deadline",
        "Run",
    ] {
        assert!(shown.contains(text), "{text} missing from {shown}");
    }

    for width in [40, 80, 99] {
        let ctx = Ctx::new(width);
        let narrow = spend_priority_lines(&view, &ctx);
        assert_eq!(narrow[0].0, [Span::strong("Spend first (1)")]);
        assert!(narrow.len() > 2, "{narrow:?}");
        assert!(
            narrow.iter().all(|line| line.width() <= ctx.columns()),
            "{narrow:?}"
        );
        let shown = render::plain(&narrow);
        assert!(!shown.contains('┌'), "{shown}");
        let joined = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        for text in [label, "Prepaid development budget", "200 USD", "now"] {
            assert!(joined.contains(text), "{text} missing from {shown}");
        }
    }
}

#[test]
fn spend_priority_appears_between_staleness_and_balances_on_summary_reports() -> Result<()> {
    let empty = view(Vec::new());
    assert!(spend_priority_lines(&empty, &Ctx::new(80)).is_empty());

    let view = Seeded::new()?.view(&ViewFilter::default(), NOW)?;
    let ctx = Ctx::new(120);
    for kind in [Report::Usage, Report::Snapshot] {
        let shown = render::plain(&report(&view, &ctx, kind));
        let attention = shown.find("Needs attention").ok_or("attention header")?;
        let stale = shown.find("Stale ").ok_or("staleness notice")?;
        let priority = shown.find("Spend first (").ok_or("spend priority")?;
        let balances = shown.find("Balances (").ok_or("balances header")?;
        assert!(
            attention < stale && stale < priority && priority < balances,
            "{shown}"
        );
    }
    let details = render::plain(&report(&view, &ctx, Report::Details));
    assert!(!details.contains("Spend first ("));
    Ok(())
}
