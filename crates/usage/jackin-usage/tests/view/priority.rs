// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::accounts::{
    AccountPreferences, ConnectedAccount, FailureKind, SnapshotBundle, UsageProvider,
};
use jackin_usage::export::SpendPriorityExport;
use jackin_usage::view::render;
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Fact, Line, Meter, Note, PositiveAmount, ProviderGroup, Report,
    ResetCredit, ResetStatus, Role, Span, SpendKind, SpendRoute, StartState, Tone, Unit, UsageView,
    Used, UsedFraction, ViewFilter, build_from_bundle, report, spend_priority_lines,
    spend_priority_rows, text,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use serde_json::json;
use uuid::Uuid;

use super::{NOW, OFFSET, Result, Seeded};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;
const USD: Unit = Unit::Money(Currency::USD);

pub(super) fn at(seconds: i64) -> Timestamp {
    Timestamp(NOW.0 + seconds)
}

pub(super) fn reset(kind: &str, expires_at: Timestamp, remaining: u64) -> Note {
    Note::Resets(vec![ResetCredit {
        kind: kind.to_owned(),
        status: ResetStatus::Ready,
        expires_at,
        remaining,
        index: 0,
    }])
}

pub(super) fn balance_with_key(
    key: &str,
    label: &str,
    amount: f64,
    unit: Unit,
    expires_at: Option<Timestamp>,
) -> Note {
    Note::Balance {
        key: key.to_owned(),
        label: label.to_owned(),
        amount,
        unit,
        approx: None,
        expires_at,
    }
}

pub(super) fn balance(label: &str, amount: f64, unit: Unit, expires_at: Option<Timestamp>) -> Note {
    balance_with_key(label, label, amount, unit, expires_at)
}

pub(super) fn provider_view(provider: UsageProvider, accounts: Vec<AccountQuota>) -> UsageView {
    UsageView {
        organization: None,
        now: NOW,
        utc_offset_secs: OFFSET,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups: vec![ProviderGroup {
            provider,
            name: provider.display_name(),
            accounts,
        }],
        attention: Vec::new(),
        expected_resets: Vec::new(),
    }
}

fn assert_close(actual: Option<f64>, expected: f64) {
    assert!(
        actual.is_some_and(|value| (value - expected).abs() < 1e-6),
        "expected {expected}, got {actual:?}"
    );
}

pub(super) fn meter(name: &str, role: Role, used: f64, resets_at: Option<Timestamp>) -> Meter {
    Meter {
        key: name.to_ascii_lowercase(),
        name: name.to_owned(),
        role,
        window_secs: None,
        resets_at,
        used: Used::Fraction(UsedFraction::new(used)),
        rolled_over: false,
        expected: None,
    }
}

pub(super) fn account_name(row: &jackin_usage::view::SpendPriorityRow) -> &str {
    row.account
        .strip_prefix("no email · ")
        .unwrap_or(&row.account)
}

pub(super) fn account(id: u128, label: &str, notes: Vec<Note>, meters: Vec<Meter>) -> AccountQuota {
    let mut meters = meters.into_iter();
    let meter_trees = meters
        .next()
        .map(|root| jackin_usage::view::MeterTree {
            root,
            children: meters.collect(),
        })
        .into_iter()
        .collect();
    AccountQuota {
        id: Uuid::from_u128(id),
        email: None,
        email_source: None,
        concealed: false,
        label: label.to_owned(),
        identity: None,
        plan: None,
        acquisition: AcquisitionMode::PolledApi,
        freshness: FreshnessState::Fresh {
            fetched_at: NOW.0 - 60,
        },
        outcome: LastOutcome::Ok,
        duplicates: Vec::new(),
        observed: Vec::new(),
        provider_resets: std::collections::BTreeMap::new(),
        saved_reset_granted_at: None,
        absent_windows: std::collections::BTreeMap::new(),
        last_windows: std::collections::BTreeMap::new(),
        meter_trees,
        hidden_meters: Vec::new(),
        notes,
        facts: Vec::new(),
        matched_profiles: Vec::new(),
        expected: None,
    }
}

pub(super) fn view(accounts: Vec<AccountQuota>) -> UsageView {
    UsageView {
        organization: None,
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
        expected_resets: Vec::new(),
    }
}

#[test]
fn spend_priority_sequences_positive_expiring_balances_on_one_account() {
    let budget = account(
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
            balance("payAsYouGo", 50.0, USD, Some(at(HOUR))),
        ],
        Vec::new(),
    );
    let view = view(vec![budget]);

    let rows = spend_priority_rows(&view);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, SpendKind::ExpiringBalance);
    assert_eq!(rows[0].deadline_at, at(3 * DAY));
    assert_eq!(rows[0].deadline, "27 Nov (in 3d 0h)");
    assert_eq!(rows[0].spendable, "100 USD · Prepaid");
    let lines = spend_priority_lines(&view, &Ctx::new(160));
    let cells = table_body(&lines);
    assert_eq!(
        cells
            .iter()
            .map(|cells| cells[4].as_str())
            .collect::<Vec<_>>(),
        [
            "100 USD · Prepaid",
            "├─ 4,000 cents · Cents",
            "└─ 1,000 USD · Later"
        ]
    );
    let shown = render::plain(&lines);
    for excluded in ["Expired", "Zero", "Negative", "Undated", "payAsYouGo"] {
        assert!(!shown.contains(excluded), "{shown}");
    }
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
        .map(|row| (row.deadline_at, row.kind, account_name(row)))
        .collect();
    assert_eq!(
        found,
        [
            (at(HOUR), SpendKind::ExpiringBalance, "failed"),
            (at(4 * HOUR), SpendKind::ResetCredit, "mixed"),
            (at(4 * HOUR), SpendKind::ExpiringBalance, "mixed"),
            (at(4 * HOUR), SpendKind::QuotaWindow, "boundary"),
        ],
    );
    assert_eq!(rows[0].route, SpendRoute::ApiKey);
    assert_eq!(rows[0].recommendation, "Spend before Today 23:37 (stale)");
    assert_eq!(rows[1].route, SpendRoute::RunningClient);
    assert_eq!(rows[1].spendable, "Weekly 50% used");
    assert_eq!(
        rows[1].recommendation,
        "1. Burn weekly until the claim; only ~4h of ~12h fits"
    );
    assert_eq!(rows[1].recommendation_tone, Tone::Crit);
    assert_eq!(rows[2].route, SpendRoute::ApiKey);
    assert_eq!(rows[3].spendable, "Ending soon 90% used");
}

#[test]
fn spend_priority_excludes_infinity_and_prefers_usd_over_unrelated_units() {
    let jpy = Unit::Money(Currency::new("JPY").expect("JPY"));
    let view = view(
        [
            ("Infinite", f64::INFINITY, USD),
            ("Yen", 120.0, jpy),
            ("Dollars", 100.0, USD),
            ("Credits", 1_000.0, Unit::Credits),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (label, amount, unit))| {
            account(
                index as u128,
                label,
                vec![balance(label, amount, unit, Some(at(DAY)))],
                Vec::new(),
            )
        })
        .collect(),
    );

    let spendable: Vec<_> = spend_priority_rows(&view)
        .into_iter()
        .map(|row| row.spendable)
        .collect();
    assert_eq!(
        spendable,
        ["100 USD · Dollars", "1,000 credits", "120 JPY · Yen",],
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
            expected: None,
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
    assert_eq!(rows[1].run, "parallel (2)");
    assert_eq!(rows[0].route, SpendRoute::ApiKey);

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
            expected: None,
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
                expected: None,
            }],
        ),
        over_limit,
    ]);
    let exact_rows = spend_priority_rows(&single);
    assert_eq!(exact_rows.len(), 1);
    assert_eq!(exact_rows[0].spendable, "Budget 90% used");
    assert_eq!(exact_rows[0].start, StartState::By);
    assert_eq!(exact_rows[0].run, "next");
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
    view.now = Timestamp(253_402_300_799 - HOUR);
    view.utc_offset_secs = 7 * 3600;

    let rows = spend_priority_rows(&view);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].deadline.contains("9999-12-31"),
        "{:?}",
        rows[0].deadline
    );

    assert_eq!(text::truncate("x", 0), "");
    let part = text::Part::new(format!("{}Budget", " ".repeat(34)), Tone::Plain);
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
            Meter {
                key: "spark".to_owned(),
                ..meter("Spark", Role::Scoped, 1.0, Some(at(2 * DAY)))
            },
            Meter {
                key: "sparkWeekly".to_owned(),
                ..meter("Spark weekly", Role::Scoped, 0.5, Some(at(DAY)))
            },
        ],
    );
    let unrelated_scope_open = account(
        34,
        "other_scope",
        Vec::new(),
        vec![
            Meter {
                key: "sparkWeekly".to_owned(),
                ..meter("Spark weekly", Role::Scoped, 0.5, Some(at(DAY)))
            },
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
        .map(|row| (account_name(row), row.spendable.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("other_scope", "Spark weekly 50% used"),
            ("weekly_open", "Weekly 50% used")
        ]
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
                    email: None,
                    email_source: None,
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
                    email: None,
                    email_source: None,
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
                        "speech-01/weekly": {
                            "kind": "consumption",
                            "unit": "count",
                            "used": 20.0,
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
    let minimax_view = build_from_bundle(&minimax_bundle, &ViewFilter::default(), NOW, OFFSET);
    let minimax_rows = spend_priority_rows(&minimax_view);
    assert_eq!(minimax_rows.len(), 1, "{minimax_rows:?}");
    assert_eq!(minimax_rows[0].spendable, "speech-01/weekly 20% used");
}

#[test]
fn spend_priority_groups_from_the_leader_start_and_counts_distinct_accounts() {
    let expiring = |label, start| balance(label, 10.0, USD, Some(at(start + DAY)));
    let view = view(vec![
        account(
            1,
            "first",
            vec![expiring("First", HOUR), expiring("Same account", 10 * DAY)],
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
        .map(|row| {
            (
                account_name(&row).to_owned(),
                row.rank,
                row.parallel_count,
                row.run,
            )
        })
        .collect();
    let expected = [
        ("first", 1, 1, "next"),
        ("near leader", 2, 2, "parallel (2)"),
        ("near boundary", 2, 2, "parallel (2)"),
        ("after near", 3, 1, "next"),
        ("day leader", 4, 1, "next"),
        ("day boundary", 5, 2, "parallel (2)"),
        ("after day", 5, 2, "parallel (2)"),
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
fn spend_priority_draws_a_table_when_the_plan_fits_whole_and_uses_two_lines_below_it() {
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

    let ctx = Ctx::new(140);
    let wide = spend_priority_lines(&view, &ctx);
    assert_eq!(wide[0].0, [Span::strong("Spend first (1)")]);
    assert!(wide[1].text().starts_with("Ordered by latest safe start"));
    assert!(wide[2].text().starts_with("Rows with the same #"));
    let table = &wide[3..];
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
        "#",
        "Start",
        "Provider",
        "Account",
        "Spendable",
        "In",
        "Date",
        "Plan",
        "[API key] Spend before Wed 22:37",
    ] {
        assert!(shown.contains(text), "{text} missing from {shown}");
    }

    for width in [40, 80, 99, 100] {
        let ctx = Ctx::new(width);
        let narrow = spend_priority_lines(&view, &ctx);
        assert_eq!(narrow[0].0, [Span::strong("Spend first (1)")]);
        assert!(
            narrow.iter().all(|line| line.width() <= ctx.columns()),
            "{narrow:?}"
        );
        let shown = render::plain(&narrow);
        assert!(!shown.contains('┌'), "{width}: {shown}");
        let body = narrow
            .iter()
            .position(|line| line.text().contains("200 USD"))
            .expect("row header");
        if width >= 80 {
            assert_eq!(narrow.len() - body, 2, "{narrow:?}");
            assert!(
                narrow[body + 1]
                    .text()
                    .starts_with("     now · in 1d 0h · Wed 22:37 · "),
                "{shown}"
            );
        } else {
            assert!(narrow.len() - body >= 3, "{narrow:?}");
            assert!(
                shown.contains("[API key] Spend before Wed 22:37"),
                "{shown}"
            );
        }
        assert!(!shown.contains("parallel ("), "{shown}");
    }
}

#[test]
fn spend_priority_appears_between_staleness_and_balances_on_summary_reports() -> Result<()> {
    let empty = view(Vec::new());
    assert!(spend_priority_lines(&empty, &Ctx::new(80)).is_empty());

    let mut view = Seeded::new()?.view(&ViewFilter::default(), NOW)?;
    view.groups[0].accounts[0].notes.push(Note::Balance {
        key: "prepaid".to_owned(),
        label: "Prepaid".to_owned(),
        amount: 25.0,
        unit: USD,
        approx: None,
        expires_at: Some(at(2 * DAY)),
    });
    let ctx = Ctx::new(120);
    for kind in [Report::Usage, Report::Snapshot] {
        let shown = render::plain(&report(&view, &ctx, kind));
        let attention = shown.find("Needs attention").ok_or("attention header")?;
        let stale = shown.find("Stale ").ok_or("staleness notice")?;
        let priority = shown.find("Spend first (").ok_or("spend priority")?;
        assert!(!shown.contains("Other clients ("), "{shown}");
        let balances = shown.find("Balances (").ok_or("balances header")?;
        assert!(
            attention < stale && stale < priority && priority < balances,
            "{shown}"
        );
    }
    let details = render::plain(&report(&view, &ctx, Report::Details));
    assert!(!details.contains("Spend first ("));
    assert!(!details.contains("Other clients ("));
    Ok(())
}

#[test]
fn spend_priority_excludes_short_windows_and_matches_resets_before_allowing_near_cap_quota() {
    let mut daily = meter("Daily", Role::Overall, 0.1, Some(at(3 * HOUR)));
    daily.window_secs = Some(86_400);
    let mut short = vec![daily];
    for key in [
        "session",
        "general/interval",
        "freeRequests",
        "3p-5h",
        "gemini-5h",
        "spark",
        "model/interval",
    ] {
        short.push(Meter {
            key: key.to_owned(),
            ..meter(key, Role::Overall, 0.1, Some(at(3 * HOUR)))
        });
    }
    let general = |used| Meter {
        key: "general/weekly".to_owned(),
        ..meter("General weekly", Role::Overall, used, Some(at(4 * HOUR)))
    };
    let view = view(vec![
        account(1, "short", Vec::new(), short),
        account(
            2,
            "matching",
            vec![reset("weekly", at(3 * HOUR), 2)],
            vec![general(0.92)],
        ),
        account(
            3,
            "unrelated",
            vec![reset("session", at(3 * HOUR), 1)],
            vec![general(0.92)],
        ),
        account(
            4,
            "nearly full",
            vec![reset("weekly", at(5 * HOUR), 1)],
            vec![general(0.99)],
        ),
        account(
            5,
            "at cap",
            vec![reset("weekly", at(30 * HOUR), 1)],
            vec![general(1.0)],
        ),
        account(6, "at cap no reset", Vec::new(), vec![general(1.0)]),
        account(
            7,
            "separate weekly",
            Vec::new(),
            vec![
                general(0.20),
                meter("Weekly", Role::Scoped, 0.1, Some(at(DAY))),
            ],
        ),
    ]);
    let rows = spend_priority_rows(&view);
    assert_eq!(rows.len(), 5);
    assert!(
        rows.iter()
            .all(|row| account_name(row) != "at cap no reset")
    );
    let row = |account| {
        rows.iter()
            .find(|row| account_name(row) == account)
            .expect("eligible account")
    };
    assert_eq!(row("matching").spendable, "Weekly 92% used");
    assert_eq!(
        row("matching").recommendation,
        "1. Burn weekly to the cap (~2h)"
    );
    assert_eq!(row("unrelated").spendable, "1 ready session reset");
    assert_eq!(row("nearly full").spendable, "Weekly 99% used");
    assert_eq!(row("at cap").spendable, "Weekly 100% used");
    assert_eq!(
        row("at cap").recommendation,
        "1. Wait for reset, then burn weekly (~24h)"
    );
    assert_eq!(row("at cap").steps[1].spendable, "1 ready weekly reset");
    assert_eq!(
        row("at cap").steps[1].recommendation,
        "2. Claim at cap before Thu 04:37, then burn again (~24h)"
    );
    assert_eq!(row("separate weekly").spendable, "General weekly 20% used");
}

#[test]
fn spend_priority_plan_follows_the_neon_decision_matrix() {
    let booster = |seconds| balance_with_key("booster", "Booster", 200.0, USD, Some(at(seconds)));
    let cases = [
        (
            UsageProvider::Claude,
            Some((0.18, 2 * DAY)),
            vec![reset("weekly", at(2 * DAY), 1)],
            "1. Burn weekly to the cap (~20h)",
            Tone::Warn,
        ),
        (
            UsageProvider::Kimi,
            Some((0.18, 4 * DAY)),
            vec![booster(5 * DAY)],
            "1. Burn weekly; needs ~20h",
            Tone::Plain,
        ),
        (
            UsageProvider::Kimi,
            Some((0.18, 4 * DAY)),
            vec![booster(3 * DAY)],
            "1. Spend before Fri 22:37",
            Tone::Warn,
        ),
        (
            UsageProvider::Kimi,
            Some((0.18, 4 * DAY)),
            vec![booster(DAY)],
            "1. Spend before Wed 22:37",
            Tone::Crit,
        ),
        (
            UsageProvider::Claude,
            Some((0.01, 2 * DAY)),
            vec![reset("weekly", at(5 * DAY), 2)],
            "1. Burn weekly; needs ~24h",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            Some((0.35, DAY)),
            vec![reset("weekly", at(4 * DAY), 2)],
            "1. Burn weekly; needs ~16h",
            Tone::Crit,
        ),
        (
            UsageProvider::Claude,
            Some((0.50, 2 * DAY)),
            vec![reset("weekly", at(5 * DAY), 2)],
            "1. Burn weekly; needs ~12h",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            Some((0.75, DAY)),
            Vec::new(),
            "Burn weekly; needs ~6h",
            Tone::Crit,
        ),
        (
            UsageProvider::Claude,
            Some((0.90, DAY)),
            Vec::new(),
            "Burn weekly; needs ~2h",
            Tone::Crit,
        ),
        (
            UsageProvider::Claude,
            Some((0.50, 36 * HOUR)),
            Vec::new(),
            "Burn weekly; needs ~12h",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            Some((0.85, 36 * HOUR)),
            Vec::new(),
            "Burn weekly; needs ~4h",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            Some((0.02, 4 * DAY)),
            Vec::new(),
            "Burn weekly; needs ~24h",
            Tone::Plain,
        ),
        (
            UsageProvider::Claude,
            Some((0.30, 2 * DAY)),
            Vec::new(),
            "Burn weekly; needs ~17h",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            Some((0.85, 2 * DAY)),
            Vec::new(),
            "Burn weekly; needs ~4h",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            Some((0.55, 4 * DAY)),
            Vec::new(),
            "Burn weekly; needs ~11h",
            Tone::Plain,
        ),
        (
            UsageProvider::Claude,
            Some((0.15, 18 * HOUR + 58 * 60)),
            Vec::new(),
            "Burn weekly now at full pace; needs ~20h, 19h left",
            Tone::Crit,
        ),
    ];
    for (provider, quota, notes, expected, tone) in cases {
        assert_plan(provider, quota, notes, expected, tone);
    }
}

#[test]
fn spend_priority_standalone_balance_and_reset_recommendations_follow_matrix() {
    let api_credit = |seconds| balance("API credit", 200.0, USD, Some(at(seconds)));
    let booster = |seconds| balance_with_key("booster", "Booster", 200.0, USD, Some(at(seconds)));
    let cases = [
        (
            UsageProvider::Claude,
            vec![api_credit(DAY)],
            "Spend before Wed 22:37",
            Tone::Crit,
        ),
        (
            UsageProvider::Kimi,
            vec![booster(3 * DAY)],
            "Spend before Fri 22:37",
            Tone::Warn,
        ),
        (
            UsageProvider::Kimi,
            vec![booster(7 * DAY)],
            "Spend before 1 Dec",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            vec![api_credit(3 * DAY)],
            "Spend before Fri 22:37",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            vec![api_credit(7 * DAY)],
            "Spend before 1 Dec",
            Tone::Warn,
        ),
        (
            UsageProvider::GoogleCloudBilling,
            vec![balance("Free trial", 200.0, USD, Some(at(3 * DAY)))],
            "Spend before Fri 22:37",
            Tone::Warn,
        ),
        (
            UsageProvider::GoogleCloudBilling,
            vec![balance("Free trial", 200.0, USD, Some(at(7 * DAY)))],
            "Spend before 1 Dec",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            vec![reset("weekly", at(DAY), 1)],
            "Used share unknown; look at it before you claim, by Wed 22:37",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            vec![reset("weekly", at(3 * DAY), 1)],
            "Used share unknown; look at it before you claim, by Fri 22:37",
            Tone::Warn,
        ),
        (
            UsageProvider::Claude,
            vec![reset("weekly", at(14 * DAY), 1)],
            "Used share unknown; look at it before you claim, by 8 Dec 22:37",
            Tone::Dim,
        ),
    ];
    for (provider, notes, expected, tone) in cases {
        assert_plan(provider, None, notes, expected, tone);
    }
}

fn assert_plan(
    provider: UsageProvider,
    quota: Option<(f64, i64)>,
    notes: Vec<Note>,
    plan: &str,
    tone: Tone,
) {
    let meters = quota.map(|(used, seconds)| Meter {
        window_secs: Some(if seconds <= 7 * DAY {
            604_800
        } else {
            2_592_000
        }),
        ..meter("Weekly", Role::Overall, used, Some(at(seconds)))
    });
    let rows = spend_priority_rows(&provider_view(
        provider,
        vec![account(1, "work", notes, meters.into_iter().collect())],
    ));
    assert_eq!(rows.len(), 1, "{plan}");
    assert_eq!(rows[0].recommendation, plan);
    assert_eq!(rows[0].recommendation_tone, tone, "{plan}");
}

#[test]
fn spend_priority_right_aligns_rank_and_relative_time_and_uses_local_dates() {
    let accounts = [
        HOUR,
        DAY + 4 * HOUR,
        DAY + 7 * HOUR,
        DAY + 10 * HOUR,
        DAY + 13 * HOUR,
        DAY + 16 * HOUR,
        DAY + 19 * HOUR,
        3 * DAY,
        7 * DAY,
        14 * DAY,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, expiry)| {
        account(
            index as u128,
            &format!("account {index}"),
            vec![balance("API credit", 100.0, USD, Some(at(expiry)))],
            Vec::new(),
        )
    })
    .collect();
    let view = view(accounts);
    let lines = spend_priority_lines(&view, &Ctx::new(160));
    let shown = render::plain(&lines);
    let rows: Vec<Vec<&str>> = shown
        .lines()
        .filter(|line| line.starts_with('│'))
        .map(|line| line.split('│').collect())
        .collect();
    assert_eq!(rows[0][1], "  # ");
    assert_eq!(rows[1][1], "  1 ");
    assert_eq!(rows[10][1], " 10 ");
    assert_eq!(rows[0][6], "     In ");
    assert_eq!(rows[1][6], "  1h 0m ");
    assert_eq!(rows[10][6], " 14d 0h ");
    for date in ["Today 23:37", "Fri 22:37", "1 Dec", "8 Dec"] {
        assert!(shown.contains(date), "{shown}");
    }
    let narrow = spend_priority_lines(&view, &Ctx::new(99));
    let first = narrow
        .iter()
        .position(|line| line.text().starts_with("   1  Claude"))
        .expect("first row");
    assert!(
        narrow[first]
            .text()
            .starts_with("   1  Claude · no email · account 0 · 100 USD")
    );
    assert_eq!(
        narrow[first + 1]
            .0
            .iter()
            .filter(|span| matches!(span.tone, Tone::Crit | Tone::Dim))
            .map(|span| (span.text.trim(), span.tone))
            .collect::<Vec<_>>(),
        [
            ("·", Tone::Dim),
            ("in 1h 0m", Tone::Crit),
            ("·", Tone::Dim),
            ("Today 23:37", Tone::Crit),
            ("[API key] Spend before Today 23:37", Tone::Crit)
        ],
    );
}

#[test]
fn spend_priority_reviews_balance_before_collision_and_sooner_scoped_and_narrow_plan() {
    let early_balance = account(
        1,
        "early_bal",
        vec![
            balance_with_key("booster", "Booster", 200.0, USD, Some(at(HOUR))),
            Note::Resets(vec![ResetCredit {
                kind: "weekly".to_owned(),
                status: ResetStatus::Ready,
                expires_at: at(5 * DAY),
                remaining: 1,
                index: 0,
            }]),
        ],
        vec![meter("Weekly", Role::Overall, 0.2, Some(at(4 * DAY)))],
    );
    let sooner_scoped = account(
        2,
        "sooner_scoped",
        Vec::new(),
        vec![
            meter("Fable weekly", Role::Scoped, 0.1, Some(at(2 * HOUR))),
            meter("Weekly", Role::Overall, 0.1, Some(at(6 * DAY))),
        ],
    );

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Kimi,
        vec![early_balance, sooner_scoped],
    ));
    assert_eq!(account_name(&rows[0]), "early_bal");
    assert_eq!(rows[0].deadline_at, at(HOUR));
    assert_eq!(rows[0].recommendation, "1. Spend before Today 23:37");
    assert_eq!(rows[0].recommendation_tone, Tone::Crit);
    assert_eq!(account_name(&rows[1]), "sooner_scoped");
    assert_eq!(rows[1].deadline_at, at(2 * HOUR));
    assert!(rows[1].spendable.starts_with("Fable weekly"), "{rows:?}");

    let sooner_reset_over_95 = account(
        4,
        "reset_first",
        vec![
            balance_with_key("booster", "Booster", 200.0, USD, Some(at(2 * HOUR))),
            Note::Resets(vec![ResetCredit {
                kind: "weekly".to_owned(),
                status: ResetStatus::Ready,
                expires_at: at(HOUR),
                remaining: 1,
                index: 0,
            }]),
        ],
        vec![meter("Weekly", Role::Overall, 0.96, Some(at(4 * DAY)))],
    );
    let reset_rows = spend_priority_rows(&provider_view(
        UsageProvider::ChatGpt,
        vec![sooner_reset_over_95],
    ));
    assert_eq!(reset_rows.len(), 1);
    assert_eq!(reset_rows[0].deadline_at, at(HOUR));
    assert_eq!(
        reset_rows[0].recommendation,
        "1. Burn weekly to the cap (~58m)"
    );
    assert_eq!(reset_rows[0].recommendation_tone, Tone::Crit);

    let unrelated_reset_before_collision = account(
        5,
        "session_reset_first",
        vec![
            balance_with_key("booster", "Booster", 200.0, USD, Some(at(2 * HOUR))),
            Note::Resets(vec![
                ResetCredit {
                    kind: "session".to_owned(),
                    status: ResetStatus::Ready,
                    expires_at: at(HOUR),
                    remaining: 1,
                    index: 0,
                },
                ResetCredit {
                    kind: "weekly".to_owned(),
                    status: ResetStatus::Ready,
                    expires_at: at(4 * DAY),
                    remaining: 1,
                    index: 1,
                },
            ]),
        ],
        vec![meter("Weekly", Role::Overall, 0.2, Some(at(4 * DAY)))],
    );
    let session_reset_rows = spend_priority_rows(&provider_view(
        UsageProvider::ChatGpt,
        vec![unrelated_reset_before_collision],
    ));
    assert_eq!(session_reset_rows.len(), 1);
    assert_eq!(session_reset_rows[0].deadline_at, at(2 * HOUR));
    assert_eq!(
        session_reset_rows[0].recommendation,
        "1. Spend before Wed 00:37"
    );
    assert!(
        session_reset_rows[0].steps.iter().any(|step| step
            .recommendation
            .ends_with("Spare reset; claim only at cap, before Today 23:37")),
        "{:#?}",
        session_reset_rows[0].steps
    );

    let narrow40 = render::plain(&spend_priority_lines(
        &view(vec![account(
            3,
            "narrow40",
            vec![balance("API credit", 200.0, USD, Some(at(HOUR)))],
            Vec::new(),
        )]),
        &Ctx::new(40),
    ));
    assert!(
        narrow40.contains("[API key] Spend before Today 23:37"),
        "{narrow40}"
    );
}

fn is_paced(cell: &str, plan: &str) -> bool {
    cell.strip_prefix(plan)
        .and_then(|pace| pace.strip_prefix(" · "))
        .and_then(|pace| pace.strip_suffix("%/h"))
        .is_some_and(|pace| pace.parse::<f64>().is_ok_and(|pace| pace > 0.0))
}

fn joined_body(lines: &[Line]) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for cells in table_body(lines) {
        match rows.last_mut() {
            Some(last) if cells[7].ends_with("%/h") && cells[..7].iter().all(String::is_empty) => {
                last[7] = format!("{} · {}", last[7], cells[7]);
            }
            _ => rows.push(cells),
        }
    }
    rows
}

fn table_body(lines: &[Line]) -> Vec<Vec<String>> {
    lines
        .iter()
        .filter_map(|line| {
            let row = line.text();
            let interior = row.strip_prefix('│')?.strip_suffix('│')?;
            Some(
                interior
                    .split('│')
                    .map(|cell| cell.trim().to_owned())
                    .collect::<Vec<_>>(),
            )
        })
        .skip(1)
        .collect()
}

#[test]
fn spend_priority_divides_stages_and_identifies_only_the_first_step() {
    let budget = |label, expiry| balance(label, 25.0, USD, Some(at(expiry)));
    let view = view(vec![
        account(
            1,
            "first",
            vec![budget("Soon", DAY + HOUR), budget("Later", 10 * DAY)],
            vec![],
        ),
        account(
            2,
            "parallel",
            vec![budget("Parallel", DAY + 2 * HOUR)],
            vec![],
        ),
        account(
            3,
            "next stage",
            vec![budget("Next", DAY + 4 * HOUR)],
            vec![],
        ),
    ]);
    let lines = spend_priority_lines(&view, &Ctx::new(160));
    let dividers: Vec<_> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.text().starts_with('├') && line.text().ends_with('┤'))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(dividers, [5, 9]);
    let rows = table_body(&lines);
    assert_eq!(
        rows.iter()
            .map(|row| (row[0].as_str(), row[2].as_str(), row[3].as_str()))
            .collect::<Vec<_>>(),
        [
            ("1", "Claude", "no email · first"),
            ("", "", ""),
            ("1", "Claude", "no email · parallel"),
            ("2", "Claude", "no email · next stage")
        ]
    );
    for (index, rank, name) in [
        (6, "1", "no email · first"),
        (8, "1", "no email · parallel"),
        (10, "2", "no email · next stage"),
    ] {
        for (value, tone) in [
            (rank, Tone::Strong),
            ("Claude", Tone::Plain),
            (name, Tone::Dim),
        ] {
            assert_span(&lines[index], value, tone);
        }
    }
    assert!(lines[7].0.contains(&Span::dim("└─ ")));
}

#[test]
fn spend_priority_burns_quota_before_an_earlier_colliding_reset() {
    for (reset_at, quota_at, cutoff, quota_date, tone, burn) in [
        (
            at(54 * HOUR + 23 * 60),
            at(63 * HOUR + 23 * 60),
            "Fri 05:00",
            "Fri 14:00",
            Tone::Warn,
            "1. Burn weekly to the cap (~10h)",
        ),
        (
            at(2 * HOUR),
            at(14 * HOUR),
            "Wed 00:37",
            "Wed 12:37",
            Tone::Crit,
            "1. Burn weekly until the claim; only ~2h of ~10h fits",
        ),
    ] {
        let mut view = view(vec![account(
            1,
            "Development account with a long name for weekly planning",
            vec![reset("weekly", reset_at, 1)],
            vec![meter("Weekly", Role::Overall, 0.59, Some(quota_at))],
        )]);
        view.groups[0].name = "Provider with a very long display name";
        let rows = spend_priority_rows(&view);
        let burn = burn.to_owned();
        let claim = format!("2. Claim by {cutoff}, then burn again (~24h)");
        assert_eq!(rows[0].deadline_at, reset_at);
        assert!(rows[0].deadline.ends_with(cutoff), "{rows:?}");
        assert_eq!(rows[0].spendable, "Weekly 59% used");
        assert_eq!(rows[0].recommendation, burn);
        assert_eq!(rows[0].recommendation_tone, tone);

        let wide = spend_priority_lines(&view, &Ctx::new(180));
        let cells = joined_body(&wide);
        assert_eq!(cells[0][6], quota_date);
        assert!(is_paced(&cells[0][7], &burn), "{cells:?}");
        assert_eq!(cells[1][4], "└─ 1 ready weekly reset");
        assert_eq!(cells[1][6], cutoff);
        assert_eq!(cells[1][7], claim);
        let claim_line = wide
            .iter()
            .find(|line| line.text().contains("1 ready weekly reset"))
            .expect("claim line");
        for value in [&cells[1][5], &cells[1][6], &cells[1][7]] {
            assert_span(claim_line, value, tone);
        }
        assert!(wide[7].0.contains(&Span::new("█████", Tone::Ok)));
        assert!(wide[7].0.contains(&Span::dim("░░░")));

        for columns in [150, 160] {
            let lines = spend_priority_lines(&view, &Ctx::new(columns));
            assert_width(&lines, columns);
            let cells = joined_body(&lines);
            assert_eq!(cells[0][4], "Weekly  █████░░░  59% used");
            assert_eq!(cells[0][6], quota_date);
            assert_eq!(cells[1][6], cutoff);
        }

        let narrow = spend_priority_lines(&view, &Ctx::new(99));
        assert!(narrow[4].text().ends_with("Weekly 59% used"));
        assert!(narrow[5].text().contains(quota_date));
        let subrow = narrow[6].text();
        assert!(
            subrow.starts_with("     └─ 1 ready weekly reset · in "),
            "{subrow}"
        );
        assert!(
            subrow.ends_with(&format!("· {cutoff} · {claim}")),
            "{subrow}"
        );
        for columns in [40, 60] {
            let lines = spend_priority_lines(&view, &Ctx::new(columns));
            assert_width(&lines, columns);
            assert_eq!(
                lines
                    .iter()
                    .filter(|line| line.text().starts_with("     └─ "))
                    .count(),
                1
            );
            let shown = render::plain(&lines);
            assert!(shown.contains(cutoff), "{shown}");
            let flat = shown.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(flat.contains(&claim), "{shown}");
        }

        view.groups[0].accounts.push(account(
            2,
            "due in the next stage",
            vec![balance(
                "Credit",
                25.0,
                USD,
                Some(Timestamp(reset_at.0 + 10 * DAY)),
            )],
            vec![],
        ));
        let rows = spend_priority_rows(&view);
        assert_eq!((rows[0].rank, rows[0].deadline_at), (1, reset_at));
        assert_eq!(
            (rows[1].rank, account_name(&rows[1])),
            (2, "due in the next stage")
        );
    }
}

#[test]
fn spend_priority_interleaves_later_collisions_with_balances() {
    let view = provider_view(
        UsageProvider::Kimi,
        vec![account(
            1,
            "weekly budget",
            vec![
                reset("weekly", at(DAY), 1),
                reset("weekly", at(3 * DAY), 2),
                balance_with_key("booster", "Booster", 25.0, USD, Some(at(2 * DAY))),
            ],
            vec![meter("Weekly", Role::Overall, 0.59, Some(at(3 * DAY)))],
        )],
    );
    let lines = spend_priority_lines(&view, &Ctx::new(160));
    let cells = table_body(&lines);
    assert_eq!(
        cells.iter().map(|row| row[4].as_str()).collect::<Vec<_>>(),
        [
            "Weekly  █████░░░  59% used",
            "├─ 1 ready weekly reset",
            "├─ 25 USD · Booster",
            "└─ 2 ready weekly resets",
        ]
    );
}

#[test]
fn spend_priority_sequences_quota_and_expiring_balances_by_deadline() {
    for (balance_at, quota_at, first, second, tone) in [
        (
            at(2 * DAY),
            at(DAY),
            "1. Burn weekly; needs ~10h · 1.8%/h",
            "2. Spend before Thu 22:37",
            Tone::Warn,
        ),
        (
            at(HOUR),
            at(2 * DAY),
            "1. Spend before Today 23:37",
            "2. Burn weekly; needs ~10h · 0.9%/h",
            Tone::Crit,
        ),
        (
            at(2 * DAY),
            at(2 * DAY),
            "1. Burn weekly; needs ~10h · 0.9%/h",
            "2. Spend before Thu 22:37",
            Tone::Warn,
        ),
    ] {
        let view = provider_view(
            UsageProvider::Kimi,
            vec![account(
                1,
                "weekly budget",
                vec![balance_with_key(
                    "booster",
                    "Booster balance",
                    25.0,
                    USD,
                    Some(balance_at),
                )],
                vec![meter("Weekly", Role::Overall, 0.59, Some(quota_at))],
            )],
        );
        let rows = spend_priority_rows(&view);
        assert_eq!(rows[0].deadline_at, balance_at.min(quota_at));
        let lines = spend_priority_lines(&view, &Ctx::new(160));
        let cells = table_body(&lines);
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0][7], first);
        assert_eq!(cells[1][7], second);
        let index = usize::from(quota_at <= balance_at);
        assert!(cells[index][4].ends_with("25 USD · Booster"));
        for value in [&cells[index][5], &cells[index][6], &cells[index][7]] {
            assert_span(&lines[7 + index], value, tone);
        }
    }
}

#[test]
fn spend_priority_keeps_non_colliding_reset_buffers_as_dim_later_steps() {
    let mut view = view(vec![account(
        1,
        "weekly buffer",
        vec![reset("reset", at(25 * DAY), 2)],
        vec![meter("Weekly", Role::Overall, 0.59, Some(at(15 * DAY)))],
    )]);
    view.now = at(12 * DAY);
    let lines = spend_priority_lines(&view, &Ctx::new(160));
    let cells = table_body(&lines);
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0][7], "1. Burn weekly; needs ~10h · 0.6%/h");
    assert_eq!(cells[1][4], "└─ 2 ready limit resets");
    assert_eq!(cells[1][6], "19 Dec");
    assert_eq!(
        cells[1][7],
        "2. Spare reset; claim only at cap, before 19 Dec"
    );
    for value in [
        "2 ready limit resets",
        "2. Spare reset; claim only at cap, before 19 Dec",
    ] {
        assert_span(&lines[8], value, Tone::Dim);
    }
}

#[test]
fn spend_priority_merges_ready_reset_groups_with_balances_without_quota() {
    let view = provider_view(
        UsageProvider::ChatGpt,
        vec![account(
            1,
            "mixed",
            vec![
                reset("weekly", at(2 * DAY), 1),
                reset("weekly", at(2 * DAY), 2),
                reset("reset", at(HOUR), 1),
                balance_with_key("credits", "Credit", 25.0, USD, Some(at(2 * DAY))),
            ],
            vec![],
        )],
    );
    let lines = spend_priority_lines(&view, &Ctx::new(160));
    let rows = table_body(&lines);
    let spendable: Vec<_> = rows
        .iter()
        .map(|row| row[4].as_str())
        .filter(|cell| !cell.is_empty())
        .collect();
    assert_eq!(
        spendable,
        [
            "25 USD · Credit",
            "├─ 1 ready limit reset",
            "└─ 3 ready weekly resets"
        ]
    );
    let steps = &spend_priority_rows(&view)[0].steps;
    assert_eq!(
        steps
            .iter()
            .map(|step| step.recommendation.as_str())
            .collect::<Vec<_>>(),
        [
            "1. Spend before Thu 22:37",
            "2. Used share unknown; look at it before you claim, by 23:37",
            "3. Used share unknown; look at it before you claim, by Thu 22:37",
        ]
    );
}

#[test]
fn spend_priority_filters_every_pool_to_the_open_closed_fourteen_day_horizon() {
    let mut accounts = Vec::new();
    for (index, (suffix, expiry)) in [
        ("now", NOW),
        ("inside", at(14 * DAY)),
        ("outside", at(14 * DAY + 1)),
    ]
    .into_iter()
    .enumerate()
    {
        let id = (index as u128) * 3;
        accounts.extend([
            account(
                id + 1,
                &format!("balance {suffix}"),
                vec![balance("Credit", 25.0, USD, Some(expiry))],
                vec![],
            ),
            account(
                id + 2,
                &format!("reset {suffix}"),
                vec![reset("weekly", expiry, 1)],
                vec![],
            ),
            account(
                id + 3,
                &format!("quota {suffix}"),
                vec![],
                vec![meter("Weekly", Role::Overall, 0.59, Some(expiry))],
            ),
        ]);
    }
    accounts.push(account(
        10,
        "no matching reset in horizon",
        vec![reset("weekly", at(14 * DAY + 1), 1)],
        vec![meter("Weekly", Role::Overall, 0.92, Some(at(14 * DAY)))],
    ));
    let rows = spend_priority_rows(&view(accounts));
    assert_eq!(
        rows.iter().map(account_name).collect::<Vec<_>>(),
        [
            "balance inside",
            "balance outside",
            "quota inside",
            "reset inside",
        ]
    );
    assert!(
        rows.iter()
            .all(|row| !row.recommendation.starts_with("1. "))
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.deadline_at == at(14 * DAY))
            .count(),
        3
    );
}

#[test]
fn spend_priority_collision_step_one_uses_earlier_of_quota_and_reset() {
    let view = view(vec![account(
        1,
        "early quota",
        vec![reset("weekly", at(28 * HOUR), 1)],
        vec![meter("Weekly", Role::Overall, 0.59, Some(at(4 * HOUR)))],
    )]);
    let lines = spend_priority_lines(&view, &Ctx::new(160));
    let rows = joined_body(&lines);
    assert_eq!(
        rows[0][7],
        "1. Burn weekly now at full pace; needs ~10h, 4h left · 10.3%/h"
    );
    assert_span(
        &lines[7],
        "1. Burn weekly now at full pace; needs ~10h, 4h left",
        Tone::Crit,
    );
    assert_span(&lines[8], "10.3%/h", Tone::Crit);
    assert_eq!(rows[1][7], "2. Claim by Thu 02:37, then burn again (~24h)");
    assert_span(&lines[9], &rows[1][7], Tone::Warn);
}

#[test]
fn spend_priority_keeps_unmatched_ready_resets_when_balances_exist() {
    let view = provider_view(
        UsageProvider::Kimi,
        vec![account(
            1,
            "mixed reset and balance",
            vec![
                reset("spark", at(HOUR), 1),
                balance_with_key("booster", "Booster", 25.0, USD, Some(at(2 * HOUR))),
            ],
            vec![meter("Weekly", Role::Overall, 0.59, Some(at(3 * DAY)))],
        )],
    );
    let rows = spend_priority_rows(&view);
    assert_eq!(rows[0].kind, SpendKind::ExpiringBalance);
    assert_eq!(rows[0].deadline_at, at(2 * HOUR));
    assert_eq!(
        rows[0]
            .steps
            .iter()
            .map(|step| step.spendable.as_str())
            .collect::<Vec<_>>(),
        ["25 USD · Booster", "Weekly 59% used", "1 ready spark reset"]
    );
}

#[test]
fn spend_priority_evaluates_antigravity_gemini_and_claude_pools_independently() {
    let mut acct = account(1, "dual@example.com", vec![], vec![]);
    let mut gemini_weekly = meter("Weekly", Role::Overall, 0.20, Some(at(3 * DAY)));
    gemini_weekly.key = "weekly".to_owned();
    let mut gemini_session = meter("Session", Role::Overall, 0.90, Some(at(HOUR)));
    gemini_session.key = "session".to_owned();
    let mut claude_weekly = meter("Claude Weekly", Role::Overall, 0.65, Some(at(2 * DAY)));
    claude_weekly.key = "claude-weekly".to_owned();
    let mut claude_session = meter("Claude Session", Role::Overall, 0.80, Some(at(2 * HOUR)));
    claude_session.key = "claude-session".to_owned();
    acct.meter_trees = vec![
        jackin_usage::view::MeterTree {
            root: gemini_weekly,
            children: vec![gemini_session],
        },
        jackin_usage::view::MeterTree {
            root: claude_weekly,
            children: vec![claude_session],
        },
    ];
    let mut v = view(vec![acct]);
    v.groups[0].provider = UsageProvider::Antigravity;
    v.groups[0].name = UsageProvider::Antigravity.display_name();

    let rows = spend_priority_rows(&v);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].deadline_at, at(2 * DAY));
    assert_eq!(rows[0].spendable, "Claude Weekly 65% used");
    assert_eq!(rows[1].deadline_at, at(3 * DAY));
    assert_eq!(rows[1].spendable, "Weekly 20% used");

    let wide = render::plain(&report(&v, &Ctx::new(140), Report::Usage));
    assert!(wide.contains("Claude Weekly"), "{wide}");
    assert!(wide.contains("└─ Claude Session"), "{wide}");
    assert!(wide.contains("└─ Session"), "{wide}");
}

fn assert_span(line: &Line, value: &str, tone: Tone) {
    assert!(
        line.0
            .iter()
            .any(|span| span.text.trim() == value && span.tone == tone),
        "missing {value:?} with {tone:?} in {line:?}"
    );
}

fn assert_width(lines: &[Line], columns: u16) {
    assert!(
        lines
            .iter()
            .all(|line| line.width() <= usize::from(columns)),
        "line exceeded {columns} columns in {lines:?}"
    );
}

fn route_classification_view() -> UsageView {
    let mut zai_no_key = account(
        1,
        "zai_sub",
        vec![balance_with_key(
            "promo",
            "Promo",
            10.0,
            USD,
            Some(at(5 * DAY)),
        )],
        Vec::new(),
    );
    zai_no_key.facts.clear();

    let mut zai_api_key = account(
        2,
        "zai_key",
        vec![balance_with_key(
            "promo",
            "Promo",
            10.0,
            USD,
            Some(at(5 * DAY)),
        )],
        Vec::new(),
    );
    zai_api_key.facts = vec![Fact::ApiKeyAuth];

    let mut kimi_booster = account(
        3,
        "kimi_booster",
        vec![balance_with_key(
            "kimi/booster",
            "Booster",
            15.0,
            USD,
            Some(at(2 * DAY)),
        )],
        Vec::new(),
    );
    kimi_booster.facts = vec![Fact::ApiKeyAuth];

    let chatgpt_prepaid = account(
        4,
        "chatgpt_mixed",
        vec![
            balance_with_key("prepaidCredits", "Credits", 50.0, USD, Some(at(2 * DAY))),
            balance_with_key(
                "prepaidCredits/org-2",
                "Org 2",
                75.0,
                USD,
                Some(at(4 * DAY)),
            ),
            balance_with_key("credits", "Credits", 20.0, USD, Some(at(5 * DAY))),
        ],
        vec![meter("Weekly", Role::Overall, 0.20, Some(at(6 * DAY)))],
    );

    let claude_mixed = account(
        5,
        "claude_mixed",
        vec![balance_with_key(
            "prepaidCredits",
            "Prepaid",
            100.0,
            USD,
            Some(at(DAY)),
        )],
        vec![meter("Weekly", Role::Overall, 0.10, Some(at(2 * DAY)))],
    );

    let mut ag_with_prepaid = account(
        6,
        "ag_mixed",
        vec![balance_with_key(
            "prepaid_credit",
            "Prepaid gift",
            30.0,
            USD,
            Some(at(3 * DAY)),
        )],
        vec![],
    );
    let mut gemini_weekly = meter("Weekly", Role::Overall, 0.20, Some(at(3 * DAY)));
    gemini_weekly.key = "weekly".to_owned();
    let mut claude_weekly = meter("Claude Weekly", Role::Overall, 0.50, Some(at(4 * DAY)));
    claude_weekly.key = "claude-weekly".to_owned();
    ag_with_prepaid.meter_trees = vec![
        jackin_usage::view::MeterTree {
            root: gemini_weekly,
            children: Vec::new(),
        },
        jackin_usage::view::MeterTree {
            root: claude_weekly,
            children: Vec::new(),
        },
    ];

    UsageView {
        organization: None,
        now: NOW,
        utc_offset_secs: OFFSET,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups: vec![
            ProviderGroup {
                provider: UsageProvider::Zai,
                name: "Z.AI",
                accounts: vec![zai_no_key, zai_api_key],
            },
            ProviderGroup {
                provider: UsageProvider::Kimi,
                name: "Kimi",
                accounts: vec![kimi_booster],
            },
            ProviderGroup {
                provider: UsageProvider::ChatGpt,
                name: "OpenAI",
                accounts: vec![chatgpt_prepaid],
            },
            ProviderGroup {
                provider: UsageProvider::Claude,
                name: "Claude",
                accounts: vec![claude_mixed],
            },
            ProviderGroup {
                provider: UsageProvider::Antigravity,
                name: "Google AI",
                accounts: vec![ag_with_prepaid],
            },
            ProviderGroup {
                provider: UsageProvider::OpenRouter,
                name: "OpenRouter",
                accounts: vec![account(
                    7,
                    "or_bal",
                    vec![balance("Credits", 40.0, USD, Some(at(6 * DAY)))],
                    Vec::new(),
                )],
            },
            ProviderGroup {
                provider: UsageProvider::GoogleCloudBilling,
                name: "Google Cloud",
                accounts: vec![account(
                    8,
                    "gcp_trial",
                    vec![balance("Prepaid trial", 300.0, USD, Some(at(6 * DAY)))],
                    Vec::new(),
                )],
            },
        ],
        attention: Vec::new(),
        expected_resets: Vec::new(),
    }
}

#[test]
fn spend_priority_classifies_routes_and_decouples_api_key_and_browser_balances() {
    let view = route_classification_view();

    let rows = spend_priority_rows(&view);
    let find = |acct: &str, route: SpendRoute| -> &jackin_usage::view::SpendPriorityRow {
        rows.iter()
            .find(|r| account_name(r) == acct && r.route == route)
            .expect("missing expected row")
    };

    assert_eq!(
        find("zai_sub", SpendRoute::RunningClient).recommendation,
        "Spend before Sun 22:37"
    );
    assert_eq!(
        find("zai_key", SpendRoute::ApiKey).recommendation,
        "Spend before Sun 22:37"
    );
    assert_eq!(
        find("kimi_booster", SpendRoute::RunningClient).recommendation,
        "Spend before Thu 22:37"
    );

    let cg_run = find("chatgpt_mixed", SpendRoute::RunningClient);
    assert_eq!(cg_run.steps.len(), 2);
    assert!(
        cg_run
            .steps
            .iter()
            .all(|s| !s.spendable.contains("Org 2") && !s.spendable.contains("50 USD"))
    );
    let cg_api = find("chatgpt_mixed", SpendRoute::ApiKey);
    assert_eq!(cg_api.steps.len(), 2);

    let cl_run = find("claude_mixed", SpendRoute::RunningClient);
    assert_eq!(cl_run.steps.len(), 1);
    assert_eq!(cl_run.spendable, "Weekly 10% used");
    let cl_api = find("claude_mixed", SpendRoute::ApiKey);
    assert_eq!(cl_api.steps.len(), 1);
    assert_eq!(cl_api.recommendation, "Spend before Wed 22:37");

    let ag_run = find("ag_mixed", SpendRoute::RunningClient);
    assert!(!ag_run.recommendation.starts_with("1. "));
    let ag_api = find("ag_mixed", SpendRoute::ApiKey);
    assert_eq!(ag_api.recommendation, "Spend before Fri 22:37");

    assert_eq!(
        find("or_bal", SpendRoute::ApiKey).recommendation,
        "Spend before Mon 22:37"
    );
    let gcp = find("gcp_trial", SpendRoute::Browser);
    assert_eq!(gcp.recommendation, "Spend before Mon 22:37");
}

#[test]
fn spend_priority_includes_capped_quota_with_matching_ready_reset_across_both_branches() {
    let branch1_near = account(
        1,
        "branch1_near",
        vec![reset("weekly", at(5 * DAY), 1)],
        vec![meter("Weekly", Role::Overall, 1.0, Some(at(2 * DAY)))],
    );
    let branch1_far = account(
        2,
        "branch1_far",
        vec![reset("weekly", at(10 * DAY), 1)],
        vec![meter("Weekly", Role::Overall, 1.0, Some(at(5 * DAY)))],
    );
    let branch2_urgent = account(
        3,
        "branch2_urgent",
        vec![reset("weekly", at(24 * HOUR), 1)],
        vec![meter("Weekly", Role::Overall, 1.0, Some(at(5 * DAY)))],
    );
    let branch2_equal = account(
        4,
        "branch2_equal",
        vec![reset("weekly", at(4 * DAY), 1)],
        vec![meter("Weekly", Role::Overall, 1.0, Some(at(4 * DAY)))],
    );
    let capped_no_reset = account(
        5,
        "capped_no_reset",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 1.0, Some(at(2 * DAY)))],
    );
    let blocked_scoped = account(
        6,
        "blocked_scoped",
        vec![reset("spark", at(2 * DAY), 1)],
        vec![
            meter("Weekly", Role::Overall, 1.0, Some(at(3 * DAY))),
            Meter {
                key: "sparkWeekly".to_owned(),
                ..meter("Spark weekly", Role::Scoped, 1.0, Some(at(DAY)))
            },
        ],
    );

    let rows = spend_priority_rows(&view(vec![
        branch1_near,
        branch1_far,
        branch2_urgent,
        branch2_equal,
        capped_no_reset,
        blocked_scoped,
    ]));
    assert!(rows.iter().all(|r| account_name(r) != "capped_no_reset"));
    assert_eq!(
        rows.iter()
            .find(|r| account_name(r) == "blocked_scoped")
            .map(|r| (r.kind, r.steps.len())),
        Some((SpendKind::ResetCredit, 1))
    );

    let by_name = |name: &str| {
        rows.iter()
            .find(|r| account_name(r) == name)
            .expect("missing capped row")
    };

    let b2u = by_name("branch2_urgent");
    assert_eq!(b2u.kind, SpendKind::ResetCredit);
    assert_eq!(b2u.deadline_at, at(24 * HOUR));
    assert_eq!(b2u.recommendation, "1. Claim, then burn weekly (~24h)");
    assert_eq!(b2u.recommendation_tone, Tone::Crit);
    assert_eq!(b2u.steps[1].spendable, "Weekly 100% used");
    assert_eq!(
        b2u.steps[1].recommendation,
        "2. Burn weekly again after rollover"
    );
    assert_close(b2u.required_pct_per_hour, 100.0 / 24.0);

    let b2eq = by_name("branch2_equal");
    assert_eq!(b2eq.kind, SpendKind::ResetCredit);
    assert_eq!(b2eq.recommendation, "1. Claim, then burn weekly (~24h)");
    assert_eq!(b2eq.recommendation_tone, Tone::Warn);
    assert_eq!(
        b2eq.steps[1].recommendation,
        "2. Burn weekly again after rollover"
    );
    assert_close(b2eq.required_pct_per_hour, 100.0 / 96.0);

    let b1n = by_name("branch1_near");
    assert_eq!(b1n.kind, SpendKind::QuotaWindow);
    assert_eq!(
        b1n.recommendation,
        "1. Wait for reset, then burn weekly (~24h)"
    );
    assert_eq!(b1n.recommendation_tone, Tone::Plain);
    assert_eq!(
        b1n.steps[1].recommendation,
        "2. Claim at cap before Sun 22:37, then burn again (~24h)"
    );
    assert_close(b1n.required_pct_per_hour, 100.0 / 72.0);

    let b1f = by_name("branch1_far");
    assert_eq!(
        b1f.recommendation,
        "1. Wait for reset, then burn weekly (~24h)"
    );
    assert_eq!(b1f.recommendation_tone, Tone::Plain);
    assert_close(b1f.required_pct_per_hour, 100.0 / 120.0);

    let mut ag_capped = account(
        7,
        "ag_capped",
        vec![reset("3p", at(12 * HOUR), 1)],
        Vec::new(),
    );
    let mut g_weekly = meter("Weekly", Role::Scoped, 0.20, Some(at(3 * DAY)));
    g_weekly.key = "gemini-weekly".to_owned();
    let mut c_weekly = meter("Claude Weekly", Role::Scoped, 1.0, Some(at(4 * DAY)));
    c_weekly.key = "3p-weekly".to_owned();
    ag_capped.meter_trees = vec![
        jackin_usage::view::MeterTree {
            root: g_weekly,
            children: Vec::new(),
        },
        jackin_usage::view::MeterTree {
            root: c_weekly,
            children: Vec::new(),
        },
    ];
    let ag_rows = spend_priority_rows(&provider_view(UsageProvider::Antigravity, vec![ag_capped]));
    assert_eq!(ag_rows.len(), 2);
    assert_eq!(ag_rows[0].spendable, "1 ready 3p reset");
    assert_eq!(
        ag_rows[0].recommendation,
        "1. Claim, then burn claude weekly (~24h)"
    );
    assert_eq!(ag_rows[0].steps[1].spendable, "Claude Weekly 100% used");
    assert_eq!(
        ag_rows[0].steps[1].recommendation,
        "2. Burn claude weekly again after rollover"
    );
    assert_close(ag_rows[0].required_pct_per_hour, 100.0 / 12.0);
    assert_eq!(ag_rows[1].spendable, "Weekly 20% used");
}

fn scored_accounts() -> Vec<AccountQuota> {
    let mut req_trigger = meter("Weekly", Role::Overall, 0.10, Some(at(70 * HOUR)));
    req_trigger.window_secs = Some(30 * 86_400);
    let urgent_req = account(1, "urgent_req", Vec::new(), vec![req_trigger]);

    let urgent_pace = account(
        2,
        "urgent_pace",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.01, Some(at(92 * HOUR)))],
    );
    let active_beyond_4d = account(
        3,
        "active_beyond_4d",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.01, Some(at(97 * HOUR)))],
    );
    let urgent_36h = account(
        4,
        "urgent_36h",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.90, Some(at(36 * HOUR)))],
    );
    let low_over_80 = account(
        5,
        "low_over_80",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.85, Some(at(40 * HOUR)))],
    );
    let low_same_day_as_active = account(
        14,
        "low_same_day_as_active",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.85, Some(at(6 * DAY)))],
    );
    let urgent_colliding = account(
        6,
        "urgent_colliding",
        vec![reset("weekly", at(20 * HOUR), 1)],
        vec![meter("Weekly", Role::Overall, 0.80, Some(at(30 * HOUR)))],
    );
    let active_colliding = account(
        7,
        "active_colliding",
        vec![reset("weekly", at(80 * HOUR), 1)],
        vec![meter("Weekly", Role::Overall, 0.85, Some(at(90 * HOUR)))],
    );
    let low_quota = account(
        8,
        "low_quota",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.50, Some(at(10 * DAY)))],
    );
    let low_balance = account(
        9,
        "low_balance",
        vec![balance_with_key(
            "booster",
            "Booster",
            50.0,
            USD,
            Some(at(10 * DAY)),
        )],
        Vec::new(),
    );
    let low_reset = account(
        10,
        "low_reset",
        vec![reset("weekly", at(10 * DAY), 1)],
        Vec::new(),
    );
    let active_bal = account(
        11,
        "active_bal",
        vec![balance_with_key(
            "booster",
            "Booster",
            50.0,
            USD,
            Some(at(6 * DAY)),
        )],
        Vec::new(),
    );
    let active_reset = account(
        12,
        "active_reset",
        vec![reset("weekly", at(3 * DAY), 1)],
        Vec::new(),
    );
    let other_api = account(
        13,
        "other_api",
        vec![balance_with_key(
            "prepaidCredits",
            "Prepaid",
            25.0,
            USD,
            Some(at(2 * HOUR)),
        )],
        Vec::new(),
    );

    vec![
        urgent_req,
        urgent_pace,
        active_beyond_4d,
        urgent_36h,
        low_over_80,
        low_same_day_as_active,
        urgent_colliding,
        active_colliding,
        low_quota,
        low_balance,
        low_reset,
        active_bal,
        active_reset,
        other_api,
    ]
}

#[test]
fn spend_priority_orders_by_latest_safe_start_across_scenarios() {
    let rows = spend_priority_rows(&provider_view(UsageProvider::Kimi, scored_accounts()));

    let by_name = |name: &str| {
        rows.iter()
            .find(|r| account_name(r) == name)
            .expect("missing scored row")
    };

    assert!(by_name("active_reset").required_pct_per_hour.is_none());

    let ordered: Vec<_> = rows
        .iter()
        .map(|row| (account_name(row), row.rank, row.parallel_count))
        .collect();
    assert_eq!(
        ordered,
        [
            ("other_api", 1, 2),
            ("urgent_req", 1, 2),
            ("urgent_colliding", 2, 1),
            ("urgent_36h", 3, 1),
            ("low_over_80", 4, 1),
            ("urgent_pace", 5, 1),
            ("active_reset", 6, 2),
            ("active_beyond_4d", 6, 2),
            ("active_colliding", 7, 1),
            ("active_bal", 8, 1),
            ("low_same_day_as_active", 9, 1),
            ("low_balance", 10, 1),
            ("low_quota", 11, 1),
            ("low_reset", 12, 1),
        ]
    );
    assert_eq!(by_name("other_api").run, "parallel (2)");
    assert_eq!(by_name("urgent_colliding").run, "next");
    for name in ["other_api", "urgent_req"] {
        assert_eq!(by_name(name).start, StartState::Now, "{name}");
        assert_eq!(by_name(name).available_at, NOW, "{name}");
        assert!(by_name(name).start_by <= NOW, "{name}");
    }
    for (name, hours) in [
        ("urgent_colliding", 15.2),
        ("urgent_36h", 33.6),
        ("urgent_pace", 68.24),
        ("active_bal", 120.0),
    ] {
        let row = by_name(name);
        assert_eq!(row.start, StartState::By, "{name}");
        let expected = (hours * HOUR as f64).round() as i64;
        assert!(
            (row.start_by.0 - NOW.0 - expected).abs() <= 60,
            "{name}: {} vs {expected}",
            row.start_by.0 - NOW.0
        );
    }
}

#[test]
fn spend_priority_export_rounds_pace_fields_and_renders_separate_sections() {
    let view = UsageView {
        organization: None,
        now: NOW,
        utc_offset_secs: OFFSET,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups: vec![
            ProviderGroup {
                provider: UsageProvider::ChatGpt,
                name: "OpenAI",
                accounts: vec![account(
                    1,
                    "sub_acct",
                    Vec::new(),
                    vec![meter("Weekly", Role::Overall, 0.90, Some(at(3 * HOUR)))],
                )],
            },
            ProviderGroup {
                provider: UsageProvider::GoogleCloudBilling,
                name: "Google Cloud",
                accounts: vec![account(
                    2,
                    "gcp_acct",
                    vec![balance("Trial", 300.0, USD, Some(at(2 * DAY)))],
                    Vec::new(),
                )],
            },
        ],
        attention: Vec::new(),
        expected_resets: Vec::new(),
    };

    let rows = spend_priority_rows(&view);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].run, "next");
    assert_eq!(rows[1].run, "next");
    assert_eq!(rows[0].rank, 1);
    assert_eq!(rows[1].rank, 2);

    let exports: Vec<SpendPriorityExport> =
        rows.into_iter().map(SpendPriorityExport::from).collect();
    assert_eq!(exports[0].route, SpendRoute::RunningClient);
    assert_close(exports[0].required_pct_per_hour, 3.33);

    assert_eq!(exports[1].route, SpendRoute::Browser);
    assert!(exports[1].required_pct_per_hour.is_none());
    let encoded = serde_json::to_value(&exports[1]).expect("json");
    assert!(encoded.get("required_pct_per_hour").is_none());

    let wide = render::plain(&spend_priority_lines(&view, &Ctx::new(140)));
    assert!(
        wide.contains(
            "takes 24h.\nRows with the same # can run in parallel; higher numbers come next.\n%/h is the pace that uses a window up by its deadline.\n┌"
        ),
        "{wide}"
    );
    assert!(!wide.contains("Other clients"), "{wide}");
    assert!(wide.contains("[Browser] Spend before Thu 22:37"), "{wide}");

    let narrow = render::plain(&spend_priority_lines(&view, &Ctx::new(80)));
    assert!(narrow.contains("\n  1  OpenAI"), "{narrow}");
    assert!(!narrow.contains("Other clients"), "{narrow}");
    assert!(narrow.contains("  2  Google Cloud"), "{narrow}");
    assert!(
        narrow.contains("[Browser] Spend before Thu 22:37"),
        "{narrow}"
    );

    let only_other = UsageView {
        groups: vec![view.groups[1].clone()],
        ..view
    };
    let only_other_text = render::plain(&spend_priority_lines(&only_other, &Ctx::new(120)));
    assert!(only_other_text.starts_with("Spend first (1)\n"));
    assert!(!only_other_text.contains("OpenAI"));
    assert!(!only_other_text.contains("Other clients"));
}

#[test]
fn spend_priority_allows_coterminous_and_reset_cleared_capped_quotas() {
    let meter_with_key = |key: &str, name: &str, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, Role::Overall, used, Some(at(resets_at)))
    };

    let coterminous_branch1 = account(
        1,
        "coterminous_b1",
        vec![reset("weekly", at(3 * DAY), 1)],
        vec![
            meter_with_key("session", "Session", 1.0, 6 * HOUR),
            meter_with_key("weekly", "Weekly", 1.0, 6 * HOUR),
        ],
    );

    let cleared_branch2 = account(
        2,
        "cleared_b2",
        vec![reset("full", at(12 * HOUR), 1)],
        vec![
            meter_with_key("session", "Session", 1.0, 5 * DAY),
            meter_with_key("weekly", "Weekly", 1.0, 3 * DAY),
        ],
    );

    let still_blocked = account(
        3,
        "still_blocked",
        vec![reset("weekly", at(4 * DAY), 1)],
        vec![
            meter_with_key("session", "Session", 1.0, 5 * DAY),
            meter_with_key("weekly", "Weekly", 1.0, 3 * DAY),
        ],
    );

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::ChatGpt,
        vec![coterminous_branch1, cleared_branch2, still_blocked],
    ));
    let by_name = |name: &str| {
        rows.iter()
            .find(|r| account_name(r) == name)
            .expect("missing row")
    };

    let b1 = by_name("coterminous_b1");
    assert_eq!(b1.kind, SpendKind::QuotaWindow);
    assert_eq!(b1.spendable, "Weekly 100% used");
    assert_eq!(
        b1.recommendation,
        "1. Wait for reset, then burn weekly (~24h)"
    );
    assert_eq!(
        b1.steps[1].recommendation,
        "2. Claim at cap before Fri 22:37, then burn again (~24h)"
    );
    assert_close(b1.required_pct_per_hour, 100.0 / 66.0);

    let b2 = by_name("cleared_b2");
    assert_eq!(b2.kind, SpendKind::ResetCredit);
    assert_eq!(b2.deadline_at, at(12 * HOUR));
    assert_eq!(b2.recommendation, "1. Claim, then burn weekly (~24h)");
    assert_eq!(b2.steps[1].spendable, "Weekly 100% used");
    assert_eq!(b2.steps[1].deadline_at, at(3 * DAY));
    assert_eq!(
        b2.steps[1].recommendation,
        "2. Burn weekly again after rollover"
    );

    let blocked = by_name("still_blocked");
    assert_eq!(blocked.kind, SpendKind::ResetCredit);
    assert_eq!(blocked.steps.len(), 1);
    assert_eq!(blocked.spendable, "1 ready weekly reset");
}

#[test]
fn spend_priority_multi_pool_preserves_collision_burn_order_and_extra_resets() {
    let scoped_meter = |key: &str, name: &str, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, Role::Scoped, used, Some(at(resets_at)))
    };

    let mut active_colliding = account(
        1,
        "ag_active_colliding",
        vec![reset("gemini", at(2 * DAY), 1)],
        Vec::new(),
    );
    active_colliding.meter_trees = vec![
        jackin_usage::view::MeterTree {
            root: scoped_meter("gemini-weekly", "Weekly", 0.20, 4 * DAY),
            children: Vec::new(),
        },
        jackin_usage::view::MeterTree {
            root: scoped_meter("3p-weekly", "Claude Weekly", 0.50, 5 * DAY),
            children: Vec::new(),
        },
    ];

    let mut capped_with_extra = account(
        2,
        "ag_capped_extra",
        vec![
            reset("gemini", at(4 * DAY), 1),
            reset("gemini", at(11 * DAY), 1),
        ],
        Vec::new(),
    );
    capped_with_extra.meter_trees = vec![
        jackin_usage::view::MeterTree {
            root: scoped_meter("gemini-weekly", "Weekly", 1.0, 3 * DAY),
            children: Vec::new(),
        },
        jackin_usage::view::MeterTree {
            root: scoped_meter("3p-weekly", "Claude Weekly", 0.50, 5 * DAY),
            children: Vec::new(),
        },
    ];

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Antigravity,
        vec![active_colliding, capped_with_extra],
    ));
    let by_name = |name: &str| {
        rows.iter()
            .find(|r| account_name(r) == name)
            .expect("missing multi-pool row")
    };

    let active = by_name("ag_active_colliding");
    assert_eq!(active.steps[0].kind, SpendKind::QuotaWindow);
    assert_eq!(active.steps[0].spendable, "Weekly 20% used");
    assert_eq!(
        active.steps[0].recommendation,
        "1. Burn weekly to the cap (~19h)"
    );
    assert_eq!(active.steps[1].kind, SpendKind::ResetCredit);
    assert_eq!(active.steps[1].spendable, "1 ready gemini reset");
    assert_eq!(
        active.steps[1].recommendation,
        "2. Claim by Thu 22:37, then burn again (~24h)"
    );
    assert_close(active.required_pct_per_hour, 80.0 / 48.0);

    let capped_claude = rows
        .iter()
        .find(|r| account_name(r) == "ag_capped_extra" && r.spendable == "Claude Weekly 50% used")
        .expect("missing claude pool row");
    assert_eq!(capped_claude.steps.len(), 1);

    let capped = rows
        .iter()
        .find(|r| account_name(r) == "ag_capped_extra" && r.spendable == "Weekly 100% used")
        .expect("missing capped pool row");
    assert_eq!(capped.steps[0].spendable, "Weekly 100% used");
    assert_eq!(
        capped.steps[0].recommendation,
        "1. Wait for reset, then burn weekly (~24h)"
    );
    assert_eq!(capped.steps[1].spendable, "1 ready gemini reset");
    assert_eq!(
        capped.steps[1].recommendation,
        "2. Claim at cap before Sat 22:37, then burn again (~24h)"
    );
    assert_eq!(capped.steps[2].spendable, "1 ready gemini reset");
    assert_eq!(
        capped.steps[2].recommendation,
        "3. Spare reset; claim only at cap, before 5 Dec"
    );
}

#[test]
fn spend_priority_multi_pool_assigns_scoped_before_wildcard_resets() {
    let scoped_meter = |key: &str, name: &str, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, Role::Scoped, used, Some(at(resets_at)))
    };
    let ag_account =
        |id: u128, label: &str, notes: Vec<Note>, gemini: (f64, i64), claude: (f64, i64)| {
            let mut acc = account(id, label, notes, Vec::new());
            acc.meter_trees = vec![
                jackin_usage::view::MeterTree {
                    root: scoped_meter("gemini-weekly", "Weekly", gemini.0, gemini.1),
                    children: Vec::new(),
                },
                jackin_usage::view::MeterTree {
                    root: scoped_meter("3p-weekly", "Claude Weekly", claude.0, claude.1),
                    children: Vec::new(),
                },
            ];
            acc
        };

    let both_capped_two_resets = ag_account(
        1,
        "ag_both_capped_two_resets",
        vec![reset("3p", at(3 * DAY), 1), reset("full", at(4 * DAY), 1)],
        (1.0, 6 * HOUR),
        (1.0, 6 * HOUR),
    );
    let active_two_pools = ag_account(
        2,
        "ag_active_two_pools",
        vec![
            reset("gemini", at(2 * DAY), 1),
            reset("full", at(3 * DAY), 1),
        ],
        (0.20, 4 * DAY),
        (0.20, 5 * DAY),
    );
    let shared_single_reset = ag_account(
        3,
        "ag_shared_single_reset",
        vec![reset("full", at(3 * DAY), 1)],
        (1.0, 6 * HOUR),
        (1.0, 6 * HOUR),
    );

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Antigravity,
        vec![
            both_capped_two_resets,
            active_two_pools,
            shared_single_reset,
        ],
    ));
    let by_name_all = |name: &str| -> Vec<&jackin_usage::view::SpendPriorityRow> {
        rows.iter().filter(|r| account_name(r) == name).collect()
    };

    let case_a_rows = by_name_all("ag_both_capped_two_resets");
    assert_eq!(case_a_rows.len(), 2);
    for row in &case_a_rows {
        assert!(row.required_pct_per_hour.is_some());
        assert_eq!(row.steps.len(), 2);
        assert!(
            row.steps[0]
                .recommendation
                .contains("Wait for reset, then burn")
        );
        assert!(row.steps[1].recommendation.contains("Claim at cap before"));
    }

    let case_b_rows = by_name_all("ag_active_two_pools");
    assert_eq!(case_b_rows.len(), 2);
    assert_eq!(case_b_rows[0].steps[0].spendable, "Weekly 20% used");
    assert_eq!(
        case_b_rows[0].steps[0].recommendation,
        "1. Burn weekly to the cap (~19h)"
    );
    assert_eq!(case_b_rows[0].steps[1].spendable, "1 ready gemini reset");
    assert_eq!(
        case_b_rows[0].steps[1].recommendation,
        "2. Claim by Thu 22:37, then burn again (~24h)"
    );
    assert_eq!(case_b_rows[1].steps[0].spendable, "Claude Weekly 20% used");
    assert_eq!(
        case_b_rows[1].steps[0].recommendation,
        "1. Burn claude weekly to the cap (~19h)"
    );
    assert_eq!(case_b_rows[1].steps[1].spendable, "1 ready full reset");
    assert_eq!(
        case_b_rows[1].steps[1].recommendation,
        "2. Claim by Fri 22:37, then burn again (~24h)"
    );

    let case_neg_rows = by_name_all("ag_shared_single_reset");
    assert_eq!(case_neg_rows.len(), 1);
    let case_neg = case_neg_rows[0];
    assert!(case_neg.required_pct_per_hour.is_some());
    assert_eq!(case_neg.steps.len(), 2);
    assert_eq!(case_neg.steps[0].kind, SpendKind::QuotaWindow);
    assert_eq!(case_neg.steps[0].spendable, "Claude Weekly 100% used");
    assert_eq!(
        case_neg.steps[0].recommendation,
        "1. Wait for reset, then burn claude weekly (~24h)"
    );
    assert_eq!(case_neg.steps[1].kind, SpendKind::ResetCredit);
    assert_eq!(case_neg.steps[1].spendable, "1 ready full reset");
    assert_eq!(
        case_neg.steps[1].recommendation,
        "2. Claim at cap before Fri 22:37, then burn again (~24h)"
    );
}

#[test]
fn spend_priority_scores_all_independent_pools_on_multi_pool_account() {
    let scoped_meter = |key: &str, name: &str, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, Role::Scoped, used, Some(at(resets_at)))
    };
    let ag_account =
        |id: u128, label: &str, notes: Vec<Note>, trees: Vec<jackin_usage::view::MeterTree>| {
            let mut acc = account(id, label, notes, Vec::new());
            acc.meter_trees = trees;
            acc
        };
    let tree = |root: Meter| jackin_usage::view::MeterTree {
        root,
        children: Vec::new(),
    };

    let mixed = ag_account(
        1,
        "ag_mixed_pools",
        vec![reset("gemini", at(10 * DAY), 1)],
        vec![
            tree(scoped_meter("gemini-weekly", "Weekly", 1.0, DAY)),
            tree(scoped_meter("3p-weekly", "Claude Weekly", 0.20, 2 * DAY)),
        ],
    );
    let active_only = ag_account(
        2,
        "ag_active_only",
        Vec::new(),
        vec![tree(scoped_meter(
            "3p-weekly",
            "Claude Weekly",
            0.50,
            5 * DAY,
        ))],
    );
    let low_only = ag_account(
        3,
        "ag_low_only",
        vec![reset("gemini", at(10 * DAY), 1)],
        vec![
            tree(scoped_meter("gemini-weekly", "Weekly", 1.0, DAY)),
            tree(scoped_meter("3p-weekly", "Claude Weekly", 0.85, 5 * DAY)),
        ],
    );

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Antigravity,
        vec![low_only, active_only, mixed],
    ));
    let ordered: Vec<_> = rows.iter().map(account_name).collect();
    assert_eq!(
        ordered,
        [
            "ag_mixed_pools",
            "ag_active_only",
            "ag_low_only",
            "ag_low_only",
            "ag_mixed_pools",
        ]
    );

    assert_close(rows[0].required_pct_per_hour, 80.0 / 48.0);
    assert_eq!(rows[0].spendable, "Claude Weekly 20% used");

    assert_eq!(rows[2].spendable, "Claude Weekly 85% used");

    assert_eq!(rows[4].spendable, "Weekly 100% used");
    assert_eq!(rows[4].steps[1].spendable, "1 ready gemini reset");
}

#[test]
fn spend_priority_distributes_same_expiry_wildcard_reset_bucket_across_capped_pools() {
    let scoped_meter = |key: &str, name: &str, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, Role::Scoped, used, Some(at(resets_at)))
    };
    let two_capped = |id: u128, label: &str, notes: Vec<Note>| {
        let mut acc = account(id, label, notes, Vec::new());
        acc.meter_trees = vec![
            jackin_usage::view::MeterTree {
                root: scoped_meter("gemini-weekly", "Weekly", 1.0, 6 * HOUR),
                children: Vec::new(),
            },
            jackin_usage::view::MeterTree {
                root: scoped_meter("3p-weekly", "Claude Weekly", 1.0, 6 * HOUR),
                children: Vec::new(),
            },
        ];
        acc
    };

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Antigravity,
        vec![
            two_capped(1, "ag_wildcard_two", vec![reset("full", at(3 * DAY), 2)]),
            two_capped(2, "ag_wildcard_three", vec![reset("full", at(3 * DAY), 3)]),
            two_capped(3, "ag_specific_two", vec![reset("3p", at(3 * DAY), 2)]),
            two_capped(4, "ag_wildcard_one", vec![reset("full", at(3 * DAY), 1)]),
        ],
    ));
    let by_name_all = |name: &str| -> Vec<&jackin_usage::view::SpendPriorityRow> {
        rows.iter().filter(|r| account_name(r) == name).collect()
    };

    let wild_two = by_name_all("ag_wildcard_two");
    assert_eq!(wild_two.len(), 2);
    for row in &wild_two {
        assert!(row.required_pct_per_hour.is_some());
        assert_eq!(row.steps.len(), 2);
        assert!(
            row.steps[0]
                .recommendation
                .contains("Wait for reset, then burn")
        );
        assert_eq!(row.steps[1].spendable, "1 ready full reset");
        assert!(
            row.steps[1]
                .recommendation
                .contains("Claim at cap before Fri 22:37, then burn again")
        );
    }

    let wild_three = by_name_all("ag_wildcard_three");
    assert_eq!(wild_three.len(), 2);
    assert!(
        wild_three
            .iter()
            .flat_map(|r| &r.steps)
            .any(|s| s.spendable == "2 ready full resets")
    );
    assert!(
        wild_three
            .iter()
            .flat_map(|r| &r.steps)
            .any(|s| s.spendable == "1 ready full reset")
    );

    let spec_two = by_name_all("ag_specific_two");
    assert_eq!(spec_two.len(), 1);
    assert_eq!(spec_two[0].steps[0].spendable, "Claude Weekly 100% used");
    assert_eq!(spec_two[0].steps[1].spendable, "2 ready 3p resets");

    let wild_one = by_name_all("ag_wildcard_one");
    assert_eq!(wild_one.len(), 1);
    assert_eq!(wild_one[0].steps[0].spendable, "Claude Weekly 100% used");
    assert_eq!(wild_one[0].steps[1].spendable, "1 ready full reset");
}

#[test]
fn spend_priority_claims_blocker_clearing_reset_before_burning_uncapped_quota() {
    let meter_with_key = |key: &str, name: &str, role: Role, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, role, used, Some(at(resets_at)))
    };

    let chatgpt_cleared = account(
        1,
        "chatgpt_cleared",
        vec![
            reset("full", at(2 * DAY), 1),
            reset("weekly", at(10 * DAY), 1),
        ],
        vec![
            meter_with_key("weekly", "Weekly", Role::Overall, 0.20, 4 * DAY),
            meter_with_key("session", "Session", Role::Overall, 1.0, 5 * DAY),
        ],
    );
    let chatgpt_rows = spend_priority_rows(&provider_view(
        UsageProvider::ChatGpt,
        vec![chatgpt_cleared],
    ));
    assert_eq!(chatgpt_rows.len(), 1);
    let cg = &chatgpt_rows[0];
    assert_eq!(cg.kind, SpendKind::ResetCredit);
    assert_eq!(cg.deadline_at, at(2 * DAY));
    assert_eq!(cg.spendable, "1 ready full reset");
    assert_eq!(cg.recommendation, "1. Claim by Thu 22:37 to lift the cap");
    assert_eq!(cg.recommendation_tone, Tone::Warn);
    assert_close(cg.required_pct_per_hour, 80.0 / 96.0);
    assert_eq!(cg.steps.len(), 3);
    assert_eq!(cg.steps[1].kind, SpendKind::QuotaWindow);
    assert_eq!(cg.steps[1].spendable, "Weekly 20% used");
    assert_eq!(cg.steps[1].recommendation, "2. Then burn weekly (~19h)");
    assert_eq!(cg.steps[2].spendable, "1 ready weekly reset");
    assert_eq!(
        cg.steps[2].recommendation,
        "3. Spare reset; claim only at cap, before 4 Dec"
    );

    let mut ag_pool_cleared = account(
        2,
        "ag_pool_cleared",
        vec![reset("gemini", at(2 * DAY), 1)],
        Vec::new(),
    );
    ag_pool_cleared.meter_trees = vec![
        jackin_usage::view::MeterTree {
            root: meter_with_key("gemini-weekly", "Weekly", Role::Scoped, 0.20, 4 * DAY),
            children: vec![meter_with_key(
                "gemini-5h",
                "Session",
                Role::Scoped,
                1.0,
                5 * DAY,
            )],
        },
        jackin_usage::view::MeterTree {
            root: meter_with_key("3p-weekly", "Claude Weekly", Role::Scoped, 0.30, 5 * DAY),
            children: Vec::new(),
        },
    ];

    let mut ag_partial_blocked = account(
        3,
        "ag_partial_blocked",
        vec![reset("gemini", at(2 * DAY), 1)],
        Vec::new(),
    );
    ag_partial_blocked.meter_trees = vec![jackin_usage::view::MeterTree {
        root: meter_with_key("gemini-weekly", "Weekly", Role::Scoped, 0.20, 4 * DAY),
        children: vec![
            meter_with_key("gemini-5h", "Gemini Session", Role::Scoped, 1.0, 5 * DAY),
            meter_with_key("session", "Session", Role::Overall, 1.0, 5 * DAY),
        ],
    }];

    let ag_rows = spend_priority_rows(&provider_view(
        UsageProvider::Antigravity,
        vec![ag_pool_cleared, ag_partial_blocked],
    ));
    let ag_cleared = ag_rows
        .iter()
        .find(|r| account_name(r) == "ag_pool_cleared" && r.spendable == "1 ready gemini reset")
        .expect("missing ag_pool_cleared reset row");
    assert_eq!(
        ag_cleared.steps[0].recommendation,
        "1. Claim by Thu 22:37 to lift the cap"
    );
    assert_eq!(ag_cleared.steps[1].spendable, "Weekly 20% used");
    assert_eq!(
        ag_cleared.steps[1].recommendation,
        "2. Then burn weekly (~19h)"
    );
    assert_close(ag_cleared.required_pct_per_hour, 80.0 / 96.0);
    assert!(ag_rows.iter().any(|r| {
        account_name(r) == "ag_pool_cleared" && r.spendable == "Claude Weekly 30% used"
    }));

    let ag_blocked = ag_rows
        .iter()
        .find(|r| account_name(r) == "ag_partial_blocked")
        .expect("missing ag_partial_blocked");
    assert_eq!(ag_blocked.kind, SpendKind::ResetCredit);
    assert_eq!(ag_blocked.steps.len(), 1);
    assert_eq!(ag_blocked.spendable, "1 ready gemini reset");
}

#[test]
fn spend_priority_ignores_passive_buffer_resets_and_preserves_quota_pace() {
    let weekly = |used: f64, resets_at: i64| Meter {
        key: "weekly".to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter("Weekly", Role::Overall, used, Some(at(resets_at)))
    };

    let passive_buffer = account(
        1,
        "cg_passive_buffer",
        vec![reset("weekly", at(65 * HOUR), 1)],
        vec![weekly(0.85, 40 * HOUR)],
    );
    let later_booster = account(
        2,
        "cg_later_booster",
        vec![balance_with_key(
            "booster",
            "Booster",
            25.0,
            USD,
            Some(at(6 * DAY)),
        )],
        vec![weekly(0.20, 5 * DAY)],
    );
    let capped_second_reset = account(
        3,
        "cg_capped_two_resets",
        vec![
            reset("weekly", at(23 * HOUR), 1),
            reset("weekly", at(24 * HOUR), 1),
        ],
        vec![weekly(1.0, 20 * HOUR)],
    );

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::ChatGpt,
        vec![passive_buffer, later_booster, capped_second_reset],
    ));
    let by_name = |name: &str| {
        rows.iter()
            .find(|r| account_name(r) == name)
            .expect("missing row")
    };

    let buf = by_name("cg_passive_buffer");
    assert_eq!(
        buf.steps[1].recommendation,
        "2. Spare reset; claim only at cap, before Fri 15:37"
    );
    assert_close(buf.required_pct_per_hour, 15.0 / 40.0);

    let booster = by_name("cg_later_booster");
    assert_eq!(booster.spendable, "Weekly 20% used");
    assert_close(booster.required_pct_per_hour, 80.0 / 120.0);

    let capped = by_name("cg_capped_two_resets");
    assert_close(capped.required_pct_per_hour, 100.0 / 20.0);
}

#[test]
fn spend_priority_reserves_blocker_clearing_reset_over_unblocked_pool_buffer() {
    let meter_with_key = |key: &str, name: &str, role: Role, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, role, used, Some(at(resets_at)))
    };
    let ag_account = |id: u128, label: &str, gemini_5h_used: f64| {
        let mut acc = account(id, label, vec![reset("full", at(3 * DAY), 1)], Vec::new());
        acc.meter_trees = vec![
            jackin_usage::view::MeterTree {
                root: meter_with_key("3p-weekly", "Claude Weekly", Role::Scoped, 0.20, 12 * HOUR),
                children: Vec::new(),
            },
            jackin_usage::view::MeterTree {
                root: meter_with_key("gemini-weekly", "Weekly", Role::Scoped, 0.20, 4 * DAY),
                children: vec![meter_with_key(
                    "gemini-5h",
                    "Session",
                    Role::Scoped,
                    gemini_5h_used,
                    5 * DAY,
                )],
            },
        ];
        acc
    };

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Antigravity,
        vec![
            ag_account(1, "ag_reserved_clear", 1.0),
            ag_account(2, "ag_unblocked_buffer", 0.50),
        ],
    ));
    let reserved_weekly = rows
        .iter()
        .find(|r| account_name(r) == "ag_reserved_clear" && r.spendable == "1 ready full reset")
        .expect("missing reserved row");
    assert!(reserved_weekly.steps.iter().any(|s| {
        s.spendable == "1 ready full reset"
            && s.deadline_at == at(3 * DAY)
            && s.recommendation.ends_with("to lift the cap")
    }));
    assert!(reserved_weekly.steps.iter().any(|s| {
        s.spendable == "Weekly 20% used"
            && s.deadline_at == at(4 * DAY)
            && s.recommendation.ends_with("Then burn weekly (~19h)")
    }));
    assert!(
        !rows
            .iter()
            .filter(|r| account_name(r) == "ag_reserved_clear")
            .flat_map(|r| &r.steps)
            .any(|s| s.recommendation.contains("Spare reset; claim only at cap"))
    );

    let unblocked_claude = rows
        .iter()
        .find(|r| {
            account_name(r) == "ag_unblocked_buffer" && r.spendable == "Claude Weekly 20% used"
        })
        .expect("missing unblocked claude row");
    assert!(unblocked_claude.steps.iter().any(|s| {
        s.spendable == "1 ready full reset"
            && s.deadline_at == at(3 * DAY)
            && s.recommendation.contains("Spare reset; claim only at cap")
    }));
    assert!(
        !rows
            .iter()
            .filter(|r| account_name(r) == "ag_unblocked_buffer")
            .flat_map(|r| &r.steps)
            .any(|s| s.recommendation.ends_with("Then burn weekly (~19h)"))
    );
}

#[test]
fn spend_priority_checks_capped_credit_burn_deadline_against_exhausted_blockers() {
    let meter_with_key = |key: &str, name: &str, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, Role::Overall, used, Some(at(resets_at)))
    };

    let blocked = account(
        1,
        "cg_blocked_1h",
        vec![reset("weekly", at(HOUR), 1)],
        vec![
            meter_with_key("session", "Session", 1.0, 5 * HOUR),
            meter_with_key("weekly", "Weekly", 1.0, 3 * DAY),
        ],
    );
    let blocked_rows = spend_priority_rows(&provider_view(UsageProvider::ChatGpt, vec![blocked]));
    assert_eq!(blocked_rows.len(), 1);
    assert_eq!(blocked_rows[0].steps.len(), 1);
    assert!(
        !blocked_rows[0]
            .steps
            .iter()
            .any(|s| s.kind == SpendKind::QuotaWindow)
    );
    assert_eq!(blocked_rows[0].spendable, "1 ready weekly reset");
    assert_eq!(
        blocked_rows[0].recommendation,
        "Claim by 23:37, then burn (~24h)"
    );
    assert!(blocked_rows[0].required_pct_per_hour.is_none());

    let admitted = account(
        2,
        "cg_wait_10h",
        vec![reset("weekly", at(10 * HOUR), 1)],
        vec![
            meter_with_key("session", "Session", 1.0, 5 * HOUR),
            meter_with_key("weekly", "Weekly", 1.0, 3 * DAY),
        ],
    );
    let admitted_rows = spend_priority_rows(&provider_view(UsageProvider::ChatGpt, vec![admitted]));
    assert_eq!(admitted_rows.len(), 1);
    let row = &admitted_rows[0];
    assert_close(row.required_pct_per_hour, 20.0);
    assert_eq!(row.steps.len(), 3);
    assert_eq!(row.steps[0].kind, SpendKind::QuotaWindow);
    assert_eq!(row.steps[0].deadline_at, at(5 * HOUR));
    assert_eq!(
        row.steps[0].recommendation,
        "1. Wait until Wed 03:37, then claim and burn"
    );
    assert_eq!(row.deadline_at, at(5 * HOUR));
    assert!(!row.spare);
    assert_eq!(row.steps[1].kind, SpendKind::ResetCredit);
    assert_eq!(row.steps[1].deadline_at, at(10 * HOUR));
    assert_eq!(
        row.steps[1].recommendation,
        "2. Claim at Wed 03:37, then burn weekly (~24h)"
    );
    assert_eq!(row.steps[2].kind, SpendKind::QuotaWindow);
    assert_eq!(row.steps[2].deadline_at, at(3 * DAY));
    assert_eq!(
        row.steps[2].recommendation,
        "3. Burn weekly again after rollover"
    );
}

#[test]
fn priority_truncation_ignores_hex_suffix_on_non_duplicates_and_preserves_duplicate_short_id()
-> Result<()> {
    use std::collections::BTreeMap;

    use jackin_usage::accounts::{Email, EmailSource};

    let alpha_id = Uuid::from_u128(0x1111_0001_0000_4000_8000_0000_0000_0001);
    let beta_a_id = Uuid::from_u128(0x2222_0001_0000_4000_8000_0000_0000_0002);
    let beta_b_id = Uuid::from_u128(0x3333_0002_0000_4000_8000_0000_0000_0003);

    let alpha_email =
        Email::parse("alpha-long-address-one-two@example.com").ok_or("alpha email")?;
    let beta_email = Email::parse("beta-long-address@example.com").ok_or("beta email")?;

    let mut identities = BTreeMap::new();
    identities.insert(alpha_id, "org-alpha".to_owned());
    identities.insert(beta_a_id, "org-beta-dup".to_owned());
    identities.insert(beta_b_id, "org-beta-dup".to_owned());

    let entry = |id, email: &Email, label: &str, position| {
        (
            (
                ConnectedAccount {
                    id,
                    provider: UsageProvider::Claude,
                    email: Some(email.clone()),
                    email_source: Some(EmailSource::Provider),
                    label: label.to_owned(),
                    position,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(NOW.0 - 60),
                Some(json!({
                    "resources": {
                        "weekly": {
                            "kind": "consumption",
                            "unit": "percent",
                            "used": 45.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + 3 * DAY,
                        }
                    }
                })),
            ),
            None,
        )
    };

    let bundle = SnapshotBundle {
        identities,
        entries: vec![
            entry(alpha_id, &alpha_email, "Nick #1234abcd", 0),
            entry(beta_a_id, &beta_email, "Beta", 1),
            entry(beta_b_id, &beta_email, "Beta", 2),
        ],
        ..SnapshotBundle::default()
    };

    let built = build_from_bundle(&bundle, &ViewFilter::default(), NOW, OFFSET);
    let beta_a_short = jackin_usage::view::short_id(beta_a_id);
    let beta_b_short = jackin_usage::view::short_id(beta_b_id);

    let table = render::plain(&spend_priority_lines(&built, &Ctx::new(140)));
    assert!(table.contains('┌'), "expected 140-col table:\n{table}");
    assert!(
        !table.contains("#1234abcd"),
        "non-duplicate #1234abcd suffix must not be artificially preserved:\n{table}"
    );
    assert!(
        table.contains("alpha-long-address-one-two"),
        "expected leading email on alpha row:\n{table}"
    );
    let beta_rows: Vec<&str> = table
        .lines()
        .filter(|line| line.contains("beta-long-address"))
        .collect();
    assert!(!beta_rows.is_empty(), "{table}");
    for row in beta_rows {
        let account_cell = row.split('│').nth(4).unwrap_or("").trim();
        assert!(
            account_cell.ends_with(&format!("#{beta_a_short}"))
                || account_cell.ends_with(&format!("#{beta_b_short}")),
            "expected duplicate short id preserved in priority Account cell `{account_cell}`:\n{row}"
        );
    }

    let narrow = render::plain(&spend_priority_lines(&built, &Ctx::new(55)));
    assert!(
        !narrow.contains("#1234abcd"),
        "non-duplicate #1234abcd suffix must truncate in narrow priority view:\n{narrow}"
    );
    let beta_narrow: Vec<&str> = narrow
        .lines()
        .filter(|line| line.contains("beta-long-"))
        .collect();
    assert_eq!(beta_narrow.len(), 1, "{narrow}");
    for line in beta_narrow {
        assert!(
            line.contains(&format!("#{beta_a_short}"))
                || line.contains(&format!("#{beta_b_short}")),
            "expected duplicate short id preserved in narrow priority header `{line}`:\n{narrow}"
        );
    }
    Ok(())
}

#[test]
fn spend_priority_demotes_short_window_blocked_quotas_and_orders_by_unlock_time() {
    let long_meter = |key: &str, name: &str, role: Role, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, role, used, Some(at(resets_at)))
    };
    let short_meter = |key: &str, name: &str, role: Role, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(5 * 3_600),
        ..meter(name, role, used, Some(at(resets_at)))
    };
    let cooled = |id: u128,
                  name: &str,
                  notes: Vec<Note>,
                  weekly_at: i64,
                  session_used: f64,
                  session_at: i64| {
        account(
            id,
            name,
            notes,
            vec![
                long_meter("weekly", "Weekly", Role::Overall, 0.20, weekly_at),
                short_meter(
                    "session",
                    "Session",
                    Role::Overall,
                    session_used,
                    session_at,
                ),
            ],
        )
    };

    let mut rolled_session = short_meter("session", "Session", Role::Overall, 1.0, 2 * HOUR);
    rolled_session.rolled_over = true;

    let rows = spend_priority_rows(&view(vec![
        account(
            10,
            "waiting_for_reset",
            vec![reset("weekly", at(10 * DAY), 1)],
            vec![long_meter("weekly", "Weekly", Role::Overall, 1.0, 6 * HOUR)],
        ),
        cooled(3, "cooling_dim_late", Vec::new(), 3 * DAY, 1.0, 4 * HOUR),
        cooled(
            4,
            "cooling_non_matching",
            vec![reset("weekly", at(10 * DAY), 1)],
            4 * DAY,
            1.0,
            2 * HOUR,
        ),
        account(
            9,
            "other_scope_blocker",
            Vec::new(),
            vec![
                long_meter("gemini-weekly", "Weekly", Role::Scoped, 0.20, 9 * DAY),
                short_meter("3p-5h", "Claude Session", Role::Scoped, 1.0, 2 * HOUR),
            ],
        ),
        cooled(1, "cooling_warn", Vec::new(), 10 * HOUR, 1.0, 3 * HOUR),
        account(
            8,
            "rolled_session",
            Vec::new(),
            vec![
                long_meter("weekly", "Weekly", Role::Overall, 0.20, 8 * DAY),
                rolled_session,
            ],
        ),
        cooled(7, "partial_session", Vec::new(), 7 * DAY, 0.99, 2 * HOUR),
        cooled(
            6,
            "cleared_by_session",
            vec![reset("session", at(10 * DAY), 1)],
            6 * DAY,
            1.0,
            2 * HOUR,
        ),
        account(
            5,
            "actionable_later",
            Vec::new(),
            vec![long_meter("weekly", "Weekly", Role::Overall, 0.20, 5 * DAY)],
        ),
        cooled(2, "cooling_dim_early", Vec::new(), 3 * DAY, 1.0, 2 * HOUR),
    ]));

    let ordered: Vec<_> = rows.iter().map(account_name).collect();
    assert_eq!(
        ordered,
        [
            "cooling_warn",
            "cooling_dim_early",
            "cooling_dim_late",
            "cooling_non_matching",
            "actionable_later",
            "cleared_by_session",
            "partial_session",
            "waiting_for_reset",
            "rolled_session",
            "other_scope_blocker",
        ]
    );
    assert_eq!(
        rows.iter().map(|row| row.rank).collect::<Vec<_>>(),
        [1, 2, 2, 3, 4, 5, 6, 6, 7, 8]
    );

    let by_name = |name: &str| {
        rows.iter()
            .find(|r| account_name(r) == name)
            .expect("missing row")
    };
    let warn = by_name("cooling_warn");
    assert_eq!(
        warn.recommendation,
        "Session capped until Wed 01:37; then burn weekly (~7h)"
    );
    assert_eq!(warn.recommendation_tone, Tone::Warn);
    assert_eq!(warn.start, StartState::From);
    assert_eq!(warn.available_at, at(3 * HOUR));
    assert_eq!(warn.start_by, at(3 * HOUR));
    assert_close(warn.required_pct_per_hour, 100.0 / 24.0);
    assert_eq!(by_name("cooling_dim_early").recommendation_tone, Tone::Dim);
    assert!(
        by_name("cooling_non_matching")
            .recommendation
            .contains("Session capped until Wed 00:37; then burn weekly (~19h)")
    );
    assert!(
        by_name("cleared_by_session")
            .recommendation
            .contains("Session capped until"),
        "a session reset never moves the weekly start earlier"
    );
    assert_ne!(
        by_name("other_scope_blocker").rank,
        by_name("cooling_warn").rank
    );
    assert_ne!(
        by_name("cooling_non_matching").rank,
        by_name("waiting_for_reset").rank
    );
}

#[test]
fn spend_priority_ranks_by_start_and_groups_within_two_hours_of_the_leader() {
    let weekly_at = |name: &str, id: u128, resets_at: i64| {
        account(
            id,
            name,
            Vec::new(),
            vec![meter("Weekly", Role::Overall, 0.30, Some(at(resets_at)))],
        )
    };
    let earlier_low = account(
        1,
        "earlier_low",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.85, Some(at(40 * HOUR)))],
    );
    let later_urgent = account(
        2,
        "later_urgent",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.10, Some(at(3 * DAY)))],
    );
    let day2_a = weekly_at("day2_a", 3, 2 * DAY);
    let day2_api = account(
        4,
        "day2_api",
        vec![balance("Prepaid", 50.0, USD, Some(at(2 * DAY + 2 * HOUR)))],
        Vec::new(),
    );
    let day2_inside = weekly_at("day2_inside", 7, 2 * DAY + 2 * HOUR);
    let day2_outside = weekly_at("day2_outside", 5, 2 * DAY + 2 * HOUR + 1);
    let cooling_same_deadline = account(
        6,
        "cooling_same_deadline",
        Vec::new(),
        vec![
            meter("Weekly", Role::Overall, 0.30, Some(at(2 * DAY))),
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..meter("Session", Role::Overall, 1.0, Some(at(2 * HOUR)))
            },
        ],
    );

    let rows = spend_priority_rows(&view(vec![
        later_urgent,
        day2_outside,
        cooling_same_deadline,
        day2_api,
        day2_inside,
        day2_a,
        earlier_low,
    ]));

    let ordered: Vec<_> = rows
        .iter()
        .map(|row| (account_name(row), row.rank, row.parallel_count))
        .collect();
    assert_eq!(
        ordered,
        [
            ("day2_api", 1, 1),
            ("cooling_same_deadline", 2, 3),
            ("day2_a", 2, 3),
            ("day2_inside", 2, 3),
            ("day2_outside", 3, 1),
            ("earlier_low", 4, 1),
            ("later_urgent", 5, 1),
        ]
    );
    assert_eq!(rows[1].run, "parallel (3)");
    assert_eq!(rows[0].run, "next");
    assert_eq!(rows[1].start, StartState::From);
    assert_eq!(rows[1].start_by.0 - NOW.0, 2 * DAY - 16 * HOUR - 48 * 60);
}

#[test]
fn spend_priority_multi_pool_attaches_balances_once_and_falls_back_when_all_pools_capped_without_resets()
 {
    let scoped_meter = |key: &str, name: &str, used: f64, resets_at: i64| Meter {
        key: key.to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter(name, Role::Scoped, used, Some(at(resets_at)))
    };
    let tree = |root: Meter| jackin_usage::view::MeterTree {
        root,
        children: Vec::new(),
    };

    let mut active_with_balance = account(
        1,
        "active_with_balance",
        vec![balance_with_key(
            "booster",
            "Booster",
            25.0,
            USD,
            Some(at(4 * DAY)),
        )],
        Vec::new(),
    );
    active_with_balance.meter_trees = vec![
        tree(scoped_meter("gemini-weekly", "Weekly", 0.20, 2 * DAY)),
        tree(scoped_meter("3p-weekly", "Claude Weekly", 0.30, 3 * DAY)),
    ];

    let mut capped_with_balance = account(
        2,
        "capped_with_balance",
        vec![balance_with_key(
            "booster",
            "Booster",
            25.0,
            USD,
            Some(at(6 * DAY)),
        )],
        Vec::new(),
    );
    capped_with_balance.meter_trees = vec![
        tree(scoped_meter("gemini-weekly", "Weekly", 1.0, 2 * DAY)),
        tree(scoped_meter("3p-weekly", "Claude Weekly", 1.0, 3 * DAY)),
    ];

    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Antigravity,
        vec![active_with_balance, capped_with_balance],
    ));
    let active_rows: Vec<_> = rows
        .iter()
        .filter(|r| account_name(r) == "active_with_balance")
        .collect();
    assert_eq!(active_rows.len(), 2);
    let balance_step_count: usize = active_rows
        .iter()
        .flat_map(|r| &r.steps)
        .filter(|s| s.kind == SpendKind::ExpiringBalance)
        .count();
    assert_eq!(balance_step_count, 1);

    let fallback_rows: Vec<_> = rows
        .iter()
        .filter(|r| account_name(r) == "capped_with_balance")
        .collect();
    assert_eq!(fallback_rows.len(), 1);
    assert_eq!(fallback_rows[0].kind, SpendKind::ExpiringBalance);
    assert_eq!(fallback_rows[0].deadline_at, at(6 * DAY));
}
