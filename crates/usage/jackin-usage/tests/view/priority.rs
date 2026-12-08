// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::accounts::{
    AccountPreferences, ConnectedAccount, FailureKind, SnapshotBundle, UsageProvider,
};
use jackin_usage::view::render;
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, Note, PositiveAmount, ProviderGroup, RESETS_MIN_WIDTH,
    Report, ResetCredit, ResetStatus, Role, SPEND_PRIORITY_MIN_WIDTH, Span, SpendKind, Unit,
    UsageView, Used, UsedFraction, ViewFilter, build_from_bundle, report, reset_rows, resets_lines,
    spend_priority_lines, spend_priority_rows, text,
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

fn credit(kind: &str, status: ResetStatus, remaining: u64, expires_at: Timestamp) -> ResetCredit {
    ResetCredit {
        kind: kind.to_owned(),
        status,
        expires_at,
        remaining,
        index: 0,
    }
}

fn ready(kind: &str, remaining: u64, seconds: i64) -> Note {
    Note::Resets(vec![credit(
        kind,
        ResetStatus::Ready,
        remaining,
        at(seconds),
    )])
}

fn weekly(used: f64, seconds: i64) -> Meter {
    Meter {
        window_secs: Some((7 * DAY) as u32),
        ..meter("Weekly", Role::Overall, used, Some(at(seconds)))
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
fn spend_priority_selects_one_finite_balance_by_expiry_then_usd_value() {
    let approximate_usd = Note::Balance {
        key: "Converted".to_owned(),
        label: "Converted".to_owned(),
        amount: 1_000.0,
        unit: Unit::Credits,
        approx: Some((25.0, Currency::USD)),
        expires_at: Some(at(3 * DAY)),
    };
    let view = view(vec![account(
        1,
        "work",
        vec![
            balance("Later", 1_000.0, USD, Some(at(5 * DAY))),
            balance("Cents", 4_000.0, Unit::Cents, Some(at(3 * DAY))),
            balance(
                "Yen",
                1_000.0,
                Unit::Money(Currency::new("JPY").expect("JPY")),
                Some(at(3 * DAY)),
            ),
            approximate_usd,
            balance("Dollars", 10.0, USD, Some(at(3 * DAY))),
            balance("Expired", 800.0, USD, Some(NOW)),
            balance("Zero", 0.0, USD, Some(at(DAY))),
            balance("Negative", -1.0, USD, Some(at(DAY))),
            balance("Infinite", f64::INFINITY, USD, Some(at(DAY))),
            balance("Not a number", f64::NAN, USD, Some(at(DAY))),
            balance("Undated", 5.0, USD, None),
        ],
        Vec::new(),
    )]);

    let rows = spend_priority_rows(&view);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.kind, SpendKind::ExpiringBalance);
    assert_eq!(row.spendable, "Converted · 1,000 credits ≈ 25 USD");
    assert_eq!(row.deadline_at, at(3 * DAY));
    assert_eq!(row.deadline_in, "3d 0h");
    assert_eq!(row.deadline_date, "Fri 22:37");
    assert_eq!(row.deadline, "3d 0h · Fri 22:37");
    assert_eq!(
        row.recommendation,
        "spend 1,000 credits ≈ 25 USD before expiry"
    );
}

#[test]
fn reset_collisions_choose_the_primary_quota_and_boost_pressure_within_a_wave() {
    let mut failed = account(
        4,
        "failed",
        vec![
            balance("Unavailable", 50.0, USD, Some(at(HOUR))),
            ready("full", 2, HOUR),
        ],
        vec![weekly(0.0, HOUR)],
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
                balance("Prepaid", 100.0, USD, Some(at(HOUR))),
                ready("full", 2, 4 * HOUR),
                ready("full", 3, 4 * HOUR),
                ready("full", 6, 6 * HOUR),
                ready("scoped", 1, 5 * HOUR),
            ],
            vec![
                meter("Smaller pool", Role::Overall, 0.8, Some(at(6 * HOUR))),
                meter("Scoped", Role::Scoped, 0.1, Some(at(2 * HOUR))),
                weekly(0.5, 6 * HOUR),
                meter("Alphabetical loser", Role::Overall, 0.0, Some(at(8 * HOUR))),
                meter("Yearly", Role::Overall, 0.5, Some(at(6 * HOUR))),
            ],
        ),
        account(
            2,
            "finish",
            vec![ready("full", 1, 2 * HOUR)],
            vec![weekly(0.75, 2 * HOUR)],
        ),
        account(
            3,
            "earliest",
            vec![balance("Credit", 100.0, USD, Some(at(HOUR)))],
            Vec::new(),
        ),
        failed,
    ]);

    let rows = spend_priority_rows(&view);
    let shown: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.account.as_str(),
                row.deadline_at,
                row.rank,
                row.run.as_str(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("mixed", at(4 * HOUR), 1, "parallel (3)"),
            ("finish", at(2 * HOUR), 1, "parallel (3)"),
            ("earliest", at(HOUR), 1, "parallel (3)"),
        ]
    );
    assert_eq!(rows[0].kind, SpendKind::QuotaWindow);
    assert_eq!(rows[0].spendable, "Weekly 50% + 5 resets");
    assert_eq!(rows[0].recommendation, "burn 50% + claim reset");
    assert_eq!(rows[1].spendable, "Weekly 25% + 1 reset");
    assert_eq!(rows[1].recommendation, "finish 25% -> claim reset");
}

#[test]
fn spend_priority_uses_effective_deadlines_and_inclusive_follow_up_cutoffs() {
    use SpendKind::{ExpiringBalance, QuotaWindow, ResetCredit};
    let quota = || vec![weekly(0.8, DAY)];
    let prepaid = |seconds| balance("Prepaid", 200.0, USD, Some(at(seconds)));
    let view = view(vec![
        account(
            1,
            "reset at limit",
            vec![ready("full", 1, 5 * DAY), prepaid(HOUR)],
            quota(),
        ),
        account(
            2,
            "reset past limit",
            vec![ready("full", 1, 5 * DAY + 1)],
            quota(),
        ),
        account(3, "balance at reset", vec![prepaid(DAY)], quota()),
        account(4, "balance before reset", vec![prepaid(HOUR)], quota()),
        account(5, "balance at limit", vec![prepaid(8 * DAY)], quota()),
        account(6, "balance past limit", vec![prepaid(8 * DAY + 1)], quota()),
        account(
            7,
            "reset and balance only",
            vec![ready("reset", 2, 3 * DAY), prepaid(HOUR)],
            Vec::new(),
        ),
    ]);

    let rows = spend_priority_rows(&view);
    let shown: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.account.as_str(),
                row.kind,
                row.deadline_at,
                row.spendable.as_str(),
                row.recommendation.as_str(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            (
                "balance before reset",
                ExpiringBalance,
                at(HOUR),
                "Prepaid · 200 USD",
                "spend 200 USD + Weekly 20%"
            ),
            (
                "balance at reset",
                ExpiringBalance,
                at(DAY),
                "Prepaid · 200 USD",
                "spend 200 USD + Weekly 20%"
            ),
            (
                "reset at limit",
                QuotaWindow,
                at(DAY),
                "Weekly 20% · +1 reset",
                "finish 20%, then 29 Nov reset"
            ),
            (
                "balance at limit",
                QuotaWindow,
                at(DAY),
                "Weekly 20% + 200 USD",
                "burn 20%, then 200 USD (2 Dec)"
            ),
            (
                "balance past limit",
                QuotaWindow,
                at(DAY),
                "Weekly · 20% left",
                "burn 20% before reset"
            ),
            (
                "reset past limit",
                QuotaWindow,
                at(DAY),
                "Weekly · 20% left",
                "burn 20% before reset"
            ),
            (
                "reset and balance only",
                ResetCredit,
                at(3 * DAY),
                "2 ready limit resets",
                "claim limit resets now"
            ),
        ]
    );
}

#[test]
fn spend_priority_recommends_quota_burn_by_pace_and_waste_risk() {
    let view = view(vec![
        account(1, "untouched", Vec::new(), vec![weekly(0.05, DAY)]),
        account(2, "use or lose", Vec::new(), vec![weekly(0.49, 2 * DAY)]),
        account(3, "behind pace", Vec::new(), vec![weekly(0.5, 2 * DAY)]),
        account(4, "on pace", Vec::new(), vec![weekly(0.5, 4 * DAY)]),
        account(
            5,
            "no pace",
            Vec::new(),
            vec![meter("Weekly", Role::Overall, 0.0, Some(at(DAY)))],
        ),
        account(6, "not started", Vec::new(), vec![weekly(0.1, 7 * DAY)]),
    ]);
    let recommendations: std::collections::BTreeMap<_, _> = spend_priority_rows(&view)
        .into_iter()
        .map(|row| (row.account, row.recommendation))
        .collect();
    assert_eq!(
        recommendations,
        [
            ("untouched", "burn 95% (untouched)"),
            ("use or lose", "burn 51% (use or lose)"),
            ("behind pace", "burn 50% (behind pace)"),
            ("on pace", "burn 50% before reset"),
            ("no pace", "burn 100% before reset"),
            ("not started", "burn 90% before reset"),
        ]
        .map(|(account, plan)| (account.to_owned(), plan.to_owned()))
        .into_iter()
        .collect()
    );
}

#[test]
fn spend_priority_excludes_short_window_keys_durations_and_addons() {
    let mut accounts: Vec<_> = [
        "session",
        "freeRequests",
        "3p-5h",
        "gemini-5h",
        "spark",
        "model/interval",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, key)| {
        account(
            index as u128 + 1,
            key,
            Vec::new(),
            vec![meter(key, Role::Overall, 0.2, Some(at(HOUR)))],
        )
    })
    .collect();
    accounts.extend([
        account(
            10,
            "daily",
            Vec::new(),
            vec![Meter {
                window_secs: Some(DAY as u32),
                ..meter("Unrecognized daily key", Role::Overall, 0.2, Some(at(HOUR)))
            }],
        ),
        account(
            11,
            "5h",
            Vec::new(),
            vec![Meter {
                window_secs: Some((5 * HOUR) as u32),
                ..meter(
                    "Unrecognized session key",
                    Role::Overall,
                    0.2,
                    Some(at(HOUR)),
                )
            }],
        ),
        account(
            12,
            "addon",
            Vec::new(),
            vec![Meter {
                window_secs: Some((30 * DAY) as u32),
                ..meter("Add-on", Role::Addon, 0.2, Some(at(HOUR)))
            }],
        ),
        account(13, "weekly", Vec::new(), vec![weekly(0.5, DAY)]),
        account(
            14,
            "monthly",
            Vec::new(),
            vec![Meter {
                window_secs: Some((30 * DAY) as u32),
                ..meter("Monthly", Role::Scoped, 0.5, Some(at(5 * DAY)))
            }],
        ),
        account(
            15,
            "inactive",
            Vec::new(),
            vec![
                Meter {
                    rolled_over: true,
                    ..weekly(0.2, HOUR)
                },
                weekly(0.2, 0),
                meter("No deadline", Role::Overall, 0.2, None),
            ],
        ),
    ]);
    let rows = spend_priority_rows(&view(accounts));
    let selected: Vec<_> = rows.iter().map(|row| row.account.as_str()).collect();
    assert_eq!(selected, ["weekly", "monthly"]);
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
        vec![
            balance("Prepaid", 25.0, USD, Some(at(HOUR))),
            ready("full", 1, 4 * HOUR),
        ],
        vec![weekly(0.2, 4 * HOUR)],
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
    assert_eq!(rows[0].account_id, id_b);
    assert_eq!(rows[0].spendable, "Weekly 80% + 1 reset");
    assert_eq!(rows[1].account_id, id_c);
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
            meter("sparkWeekly", Role::Scoped, 0.5, Some(at(DAY))),
            meter("spark", Role::Scoped, 1.0, Some(at(2 * DAY))),
        ],
    );
    let unrelated_scope_open = account(
        34,
        "other_scope",
        Vec::new(),
        vec![
            meter("sparkWeekly", Role::Scoped, 0.5, Some(at(DAY))),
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
            ("other_scope", "sparkWeekly · 50% left"),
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
    let mut built = build_from_bundle(&bundle, &ViewFilter::default(), NOW, OFFSET);
    let account = &mut built.groups[0].accounts[0];
    assert_eq!(account.hidden_meters[0].key, "weekly");
    account
        .secondary
        .push(meter("Monthly", Role::Scoped, 0.25, Some(at(DAY))));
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
                            "used": 100.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + 2 * DAY,
                        },
                        "image-01/weekly": {
                            "kind": "consumption",
                            "unit": "count",
                            "used": 50.0,
                            "limit": 100.0,
                            "resets_at": NOW.0 + DAY,
                        },
                        "speech-01/weekly": {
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
    assert_eq!(minimax_rows[0].spendable, "speech-01/weekly · 75% left");
}

#[test]
fn spend_priority_groups_by_inclusive_six_hour_one_day_and_three_day_horizons() {
    let deadlines = [
        HOUR,
        7 * HOUR,
        7 * HOUR + 1,
        DAY,
        2 * DAY,
        2 * DAY + 1,
        7 * DAY,
        10 * DAY,
        10 * DAY + 1,
    ];
    let view = view(
        deadlines
            .into_iter()
            .enumerate()
            .map(|(index, seconds)| {
                account(
                    index as u128 + 1,
                    "balance",
                    vec![balance("Credit", 10.0, USD, Some(at(seconds)))],
                    Vec::new(),
                )
            })
            .collect(),
    );
    let schedule: Vec<_> = spend_priority_rows(&view)
        .into_iter()
        .map(|row| (row.deadline_at, row.rank, row.parallel_count, row.run))
        .collect();

    assert_eq!(
        schedule,
        [
            (HOUR, 1, 2, "parallel (2)"),
            (7 * HOUR, 1, 2, "parallel (2)"),
            (7 * HOUR + 1, 2, 1, "next"),
            (DAY, 3, 2, "parallel (2)"),
            (2 * DAY, 3, 2, "parallel (2)"),
            (2 * DAY + 1, 4, 1, "next"),
            (7 * DAY, 5, 2, "parallel (2)"),
            (10 * DAY, 5, 2, "parallel (2)"),
            (10 * DAY + 1, 6, 1, "next"),
        ]
        .map(|(seconds, rank, count, run)| (at(seconds), rank, count, run.to_owned()))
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
        "In",
        "Date",
        "Plan",
        "1d 0h",
        "Wed 22:37",
    ] {
        assert!(shown.contains(text), "{text} missing from {shown}");
    }

    let roomy = render::plain(&spend_priority_lines(&view, &Ctx::new(120)));
    assert!(
        roomy.contains("now · spend 200 USD before expiry"),
        "{roomy}"
    );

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
        for text in [
            label,
            "Prepaid development budget",
            "200 USD",
            "now · Claude",
            "1d 0h · Wed 22:37",
            "spend 200 USD before expiry",
        ] {
            assert!(joined.contains(text), "{text} missing from {shown}");
        }
    }
}

#[test]
fn reset_summary_buckets_ready_credits_and_orders_canonical_accounts() {
    let mut older = account(1, "shared", vec![ready("full", 8, HOUR)], Vec::new());
    let mut canonical = account(
        2,
        "shared",
        vec![
            ready("reset", 4, 2 * HOUR),
            ready("reset", 2, 2 * HOUR),
            Note::Resets(vec![
                credit("full", ResetStatus::Ready, 1, at(2 * HOUR)),
                credit("full", ResetStatus::Ready, 3, at(3 * HOUR)),
                credit("full", ResetStatus::Ready, 4, NOW),
                credit("full", ResetStatus::Ready, 0, at(HOUR)),
                credit("full", ResetStatus::Queued, 8, at(HOUR)),
                credit("full", ResetStatus::Unavailable, 8, at(HOUR)),
            ]),
        ],
        Vec::new(),
    );
    let mut failed = account(3, "failed", vec![ready("full", 9, HOUR)], Vec::new());
    failed.outcome = LastOutcome::Failed {
        kind: FailureKind::Authentication,
        message: "Reauthenticate".to_owned(),
        retry_at: None,
        failed_at: Some(NOW.0),
    };
    canonical.freshness = FreshnessState::Fresh { fetched_at: NOW.0 };
    canonical.duplicates = vec![older.id];
    older.duplicates = vec![canonical.id];
    let canonical_id = canonical.id;
    let mut view = view(vec![
        older,
        canonical,
        failed,
        account(4, "alpha", vec![ready("scoped", 1, 2 * HOUR)], Vec::new()),
    ]);
    view.groups.push(ProviderGroup {
        provider: UsageProvider::Antigravity,
        name: "Antigravity",
        accounts: vec![account(
            5,
            "zeta",
            vec![ready("full", 2, 2 * HOUR)],
            Vec::new(),
        )],
    });

    let rows = reset_rows(&view);
    assert_eq!(rows[2].account_id, canonical_id);
    assert_eq!(rows[3].account_id, canonical_id);
    let shown: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row.expires_at,
                row.provider.as_str(),
                row.account.split_whitespace().next(),
                row.kind.as_str(),
                row.remaining,
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            (at(2 * HOUR), "Antigravity", Some("zeta"), "full", 2),
            (at(2 * HOUR), "Claude", Some("alpha"), "scoped", 1),
            (at(2 * HOUR), "Claude", Some("shared"), "full", 1),
            (at(2 * HOUR), "Claude", Some("shared"), "limit", 6),
            (at(3 * HOUR), "Claude", Some("shared"), "full", 3),
        ]
    );
    assert_eq!(rows[0].expires_in, "2h 0m");
    assert_eq!(rows[0].expires_date, "Wed 00:37");
    assert_eq!(RESETS_MIN_WIDTH, 100);
    assert!(resets_lines(&view, &Ctx::new(99)).is_empty());
    let ctx = Ctx::new(100);
    let lines = resets_lines(&view, &ctx);
    assert!(lines.iter().all(|line| line.width() <= ctx.columns()));
    assert_eq!(lines[0].0, [Span::strong("Limit resets (5)")]);
    let table = render::plain(&lines);
    for cell in [
        "Provider",
        "Account",
        "Kind",
        "Ready",
        "In",
        "Date",
        "limit",
        "Wed 00:37",
    ] {
        assert!(table.contains(cell), "{cell} missing from {table}");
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
        let resets = shown.find("Limit resets (").ok_or("resets header")?;
        let balances = shown.find("Balances (").ok_or("balances header")?;
        let weekly = shown[balances..].find("Weekly").ok_or("weekly quota")?;
        let reset_note = shown[balances + weekly..]
            .find("Limit resets   3 ready")
            .ok_or("per-account reset note")?;
        assert!(
            attention < stale
                && stale < priority
                && priority < resets
                && resets < balances
                && reset_note > 0,
            "{shown}"
        );
    }
    let details = render::plain(&report(&view, &ctx, Report::Details));
    assert!(!details.contains("Spend first ("));
    assert!(!details.contains("Limit resets ("));
    assert!(details.contains("Limit resets"), "{details}");
    Ok(())
}
