// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_testkit::assert_golden;
use jackin_usage::accounts::UsageProvider;
use jackin_usage::export::{EXPORT_SCHEMA, SpendPriorityExport};
use jackin_usage::view::render;
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, MeterTree, Role, SpendKind, SpendPriorityRow, SpendRoute,
    StartState, Unit, pace_text, spend_priority_lines, spend_priority_rows,
};

use super::priority::{
    account, account_name, at, balance, balance_with_key, meter, provider_view, reset, view,
};
use super::{NOW, Result};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;
const WEEK_BURN: i64 = DAY;
const USD: Unit = Unit::Money(Currency::USD);

fn weekly(used: f64, resets_at: i64) -> Meter {
    Meter {
        window_secs: Some(7 * 86_400),
        ..meter("Weekly", Role::Overall, used, Some(at(resets_at)))
    }
}

fn gemini(used: f64, resets_at: i64) -> Meter {
    Meter {
        key: "gemini-weekly".to_owned(),
        window_secs: Some(7 * 86_400),
        ..meter("Gemini weekly", Role::Scoped, used, Some(at(resets_at)))
    }
}

fn session(used: f64, resets_at: i64) -> Meter {
    Meter {
        key: "session".to_owned(),
        window_secs: Some(5 * HOUR as u32),
        ..meter("Session", Role::Overall, used, Some(at(resets_at)))
    }
}

fn covered(
    id: u128,
    notes: Vec<jackin_usage::view::Note>,
    overall: Meter,
    pool: Meter,
) -> AccountQuota {
    let mut acc = account(id, &format!("covered {id}"), notes, Vec::new());
    acc.meter_trees = vec![
        MeterTree {
            root: overall,
            children: Vec::new(),
        },
        MeterTree {
            root: pool,
            children: Vec::new(),
        },
    ];
    acc
}

fn pool_rows(rows: &[SpendPriorityRow]) -> Vec<&SpendPriorityRow> {
    rows.iter()
        .filter(|row| row.spendable.starts_with("Gemini weekly"))
        .collect()
}

fn offset(row: &SpendPriorityRow) -> (i64, i64) {
    (row.start_by.0 - NOW.0, row.available_at.0 - NOW.0)
}

fn close(actual: i64, expected: i64) {
    assert!(
        (actual - expected).abs() <= 1,
        "expected {expected}s, got {actual}s"
    );
}

fn start_by_of(rows: &[SpendPriorityRow], name: &str) -> i64 {
    rows.iter()
        .find(|row| account_name(row) == name)
        .map_or(i64::MIN, |row| row.start_by.0 - NOW.0)
}

#[test]
fn effective_left_is_negligible_when_the_overall_window_is_nearly_full() {
    let equal = covered(1, Vec::new(), weekly(0.99, 3 * DAY), gemini(0.0, 3 * DAY));
    let one_minute_earlier = covered(
        2,
        Vec::new(),
        weekly(0.99, 3 * DAY - 60),
        gemini(0.0, 3 * DAY),
    );
    let rows = spend_priority_rows(&view(vec![equal, one_minute_earlier]));
    assert!(pool_rows(&rows).is_empty(), "{rows:?}");
}

#[test]
fn effective_left_follows_the_overall_window_that_covers_the_pool() {
    let half = covered(1, Vec::new(), weekly(0.50, 3 * DAY), gemini(0.0, 3 * DAY));
    let days_earlier = covered(2, Vec::new(), weekly(0.99, DAY), gemini(0.0, 3 * DAY));
    let partial = covered(
        3,
        Vec::new(),
        weekly(0.99, 3 * DAY - 12 * HOUR),
        gemini(0.0, 3 * DAY),
    );
    let rows = spend_priority_rows(&view(vec![half, days_earlier, partial]));
    let by_id = |label: &str| {
        pool_rows(&rows)
            .into_iter()
            .find(|row| account_name(row) == label)
            .expect("row present")
            .start_by
            .0
            - NOW.0
    };
    close(by_id("covered 1"), 3 * DAY - 12 * HOUR);
    close(by_id("covered 2"), 3 * DAY - WEEK_BURN);
    close(by_id("covered 3"), 3 * DAY - (0.51 * DAY as f64) as i64);
}

#[test]
fn effective_left_ignores_rolled_over_overall_windows_and_keeps_open_ended_caps() {
    let mut rolled = weekly(0.99, 3 * DAY);
    rolled.rolled_over = true;
    let no_reset = Meter {
        resets_at: None,
        ..weekly(0.99, 3 * DAY)
    };
    let rows = spend_priority_rows(&view(vec![
        covered(1, Vec::new(), rolled, gemini(0.0, 3 * DAY)),
        covered(2, Vec::new(), no_reset, gemini(0.0, 3 * DAY)),
    ]));
    let found = pool_rows(&rows);
    assert_eq!(found.len(), 1, "{rows:?}");
    assert_eq!(account_name(found[0]), "covered 1");
    close(found[0].start_by.0 - NOW.0, 3 * DAY - WEEK_BURN);
}

#[test]
fn a_matching_ready_reset_decides_whether_the_overall_window_caps_the_pool() {
    let both = covered(
        1,
        vec![reset("full", at(2 * DAY), 1)],
        weekly(0.99, 3 * DAY),
        gemini(0.0, 3 * DAY),
    );
    let pool_only = covered(
        2,
        vec![reset("gemini", at(2 * DAY), 1)],
        weekly(0.99, 3 * DAY),
        gemini(0.0, 3 * DAY),
    );
    let rows = spend_priority_rows(&view(vec![both, pool_only]));
    let both_rows: Vec<_> = rows
        .iter()
        .filter(|row| account_name(row) == "covered 1" && row.spendable.starts_with("Gemini"))
        .collect();
    assert_eq!(both_rows.len(), 1, "{rows:?}");
    let only_rows: Vec<_> = rows
        .iter()
        .filter(|row| account_name(row) == "covered 2" && row.spendable.starts_with("Gemini"))
        .collect();
    assert_eq!(only_rows.len(), 1, "{rows:?}");
    assert!(
        offset(only_rows[0]).0 > offset(both_rows[0]).0 - 2 * DAY,
        "{only_rows:?}"
    );
}

#[test]
fn the_ten_percent_boundary_keeps_the_pool_and_less_drops_it() {
    let kept = covered(1, Vec::new(), weekly(0.90, 3 * DAY), gemini(0.0, 3 * DAY));
    let dropped = covered(2, Vec::new(), weekly(0.9001, 3 * DAY), gemini(0.0, 3 * DAY));
    let rows = spend_priority_rows(&view(vec![kept, dropped]));
    let found = pool_rows(&rows);
    assert_eq!(found.len(), 1, "{rows:?}");
    assert_eq!(account_name(found[0]), "covered 1");
}

#[test]
fn an_exhausted_overall_window_gives_no_row_unless_enough_remains_after_it_resets() {
    let rows = spend_priority_rows(&view(vec![covered(
        1,
        Vec::new(),
        weekly(1.0, 3 * DAY - 60),
        gemini(0.0, 3 * DAY),
    )]));
    assert!(pool_rows(&rows).is_empty(), "{rows:?}");

    let rows = spend_priority_rows(&view(vec![covered(
        2,
        Vec::new(),
        weekly(1.0, 3 * DAY - 3 * HOUR),
        gemini(0.0, 3 * DAY),
    )]));
    let found = pool_rows(&rows);
    assert_eq!(found.len(), 1, "{rows:?}");
    let row = found[0];
    assert_eq!(row.start, StartState::From);
    close(row.available_at.0 - NOW.0, 3 * DAY - 3 * HOUR);
    close(row.start_by.0 - NOW.0, 3 * DAY - 3 * HOUR);
    assert_eq!(
        row.recommendation,
        "Weekly capped until Fri 19:37; then burn gemini weekly (~3h)"
    );
}

#[test]
fn an_unlock_keeps_the_pool_only_when_a_tenth_of_the_window_is_usable() {
    let exact = account(
        1,
        "exact",
        Vec::new(),
        vec![weekly(0.0, 3 * DAY), session(1.0, 3 * DAY - 8_640)],
    );
    let short = account(
        2,
        "short",
        Vec::new(),
        vec![weekly(0.0, 3 * DAY), session(1.0, 3 * DAY - 8_639)],
    );
    let rows = spend_priority_rows(&view(vec![exact, short]));
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(account_name(row), "exact");
    assert_eq!(row.start, StartState::From);
    assert_eq!(row.available_at, row.start_by);
    assert_eq!(
        row.recommendation,
        "Session capped until Fri 20:13; then burn weekly (~2h)"
    );
}

#[test]
fn an_unexhausted_session_gives_no_unlock() {
    let rows = spend_priority_rows(&view(vec![account(
        1,
        "open",
        Vec::new(),
        vec![weekly(0.0, 3 * DAY), session(0.5, 2 * HOUR)],
    )]));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].available_at, NOW);
    assert_eq!(rows[0].start, StartState::By);
    assert!(!rows[0].recommendation.contains("capped"));
}

#[test]
fn a_short_unlock_does_not_move_the_start_when_the_deadline_is_the_binding_limit() {
    let rows = spend_priority_rows(&view(vec![account(
        1,
        "soon",
        Vec::new(),
        vec![weekly(0.86, 6 * HOUR + 13 * 60), session(1.0, 3 * 60)],
    )]));
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.start, StartState::From);
    close(row.available_at.0 - NOW.0, 180);
    close(row.start_by.0 - NOW.0, 6 * HOUR + 13 * 60 - 12_096);
}

#[test]
fn start_by_is_the_deadline_minus_the_burn_time() {
    let zero = account(1, "zero", Vec::new(), vec![weekly(0.0, 78 * HOUR)]);
    let overdue = account(2, "overdue", Vec::new(), vec![weekly(0.0, 10 * HOUR)]);
    let long = account(
        3,
        "long",
        Vec::new(),
        vec![Meter {
            window_secs: Some(30 * 86_400),
            ..meter("Monthly", Role::Overall, 0.0, Some(at(10 * DAY)))
        }],
    );
    let open = account(
        4,
        "open",
        Vec::new(),
        vec![meter("Weekly", Role::Overall, 0.0, Some(at(78 * HOUR)))],
    );
    let rows = spend_priority_rows(&view(vec![zero, overdue, long, open]));
    close(start_by_of(&rows, "zero"), 54 * HOUR);
    close(start_by_of(&rows, "open"), 54 * HOUR);
    close(start_by_of(&rows, "long"), 10 * DAY - 30 * 86_400 / 7);
    let overdue = rows
        .iter()
        .find(|row| account_name(row) == "overdue")
        .expect("overdue row");
    assert_eq!(overdue.start, StartState::Now);
    assert!(overdue.start_by <= NOW);
}

#[test]
fn a_colliding_reset_that_needs_a_second_window_moves_the_start_earlier_and_a_buffer_does_not() {
    let alone = account(1, "alone", Vec::new(), vec![weekly(0.0, 5 * DAY)]);
    let colliding = account(
        2,
        "colliding",
        vec![reset("weekly", at(5 * DAY + 12 * HOUR), 1)],
        vec![weekly(0.0, 5 * DAY)],
    );
    let two = account(
        3,
        "two",
        vec![reset("weekly", at(5 * DAY + 12 * HOUR), 2)],
        vec![weekly(0.0, 5 * DAY)],
    );
    let buffer = account(
        4,
        "buffer",
        vec![reset("weekly", at(5 * DAY + DAY + 1), 1)],
        vec![weekly(0.0, 5 * DAY)],
    );
    let edge = account(
        5,
        "edge",
        vec![reset("weekly", at(5 * DAY + DAY), 1)],
        vec![weekly(0.0, 5 * DAY)],
    );
    let rows = spend_priority_rows(&view(vec![alone, colliding, two, buffer, edge]));
    close(start_by_of(&rows, "alone"), 4 * DAY);
    close(start_by_of(&rows, "colliding"), 4 * DAY);
    close(start_by_of(&rows, "two"), 3 * DAY);
    close(start_by_of(&rows, "buffer"), 4 * DAY);
    close(start_by_of(&rows, "edge"), 4 * DAY);
    let step = |name: &str| {
        rows.iter()
            .find(|row| account_name(row) == name)
            .expect("row")
            .steps[1]
            .recommendation
            .clone()
    };
    assert!(
        step("buffer").starts_with("2. Spare reset;"),
        "{}",
        step("buffer")
    );
    assert!(step("edge").starts_with("2. Claim by"), "{}", step("edge"));
    assert!(step("colliding").starts_with("2. Claim by"));
}

#[test]
fn a_capped_pool_treats_a_reset_as_work_only_within_a_window_of_the_rollover() {
    let rollover = 2 * DAY;
    let within = account(
        1,
        "within",
        vec![reset("weekly", at(rollover + 7 * DAY), 1)],
        vec![weekly(1.0, rollover)],
    );
    let beyond = account(
        2,
        "beyond",
        vec![reset("weekly", at(rollover + 7 * DAY + 1), 1)],
        vec![weekly(1.0, rollover)],
    );
    let rows = spend_priority_rows(&view(vec![within, beyond]));
    let row = |name: &str| {
        rows.iter()
            .find(|row| account_name(row) == name)
            .expect("row present")
    };
    let within = row("within");
    close(offset(within).0, rollover + 7 * DAY - WEEK_BURN);
    close(offset(within).1, rollover);
    assert_eq!(within.start, StartState::From);
    assert!(
        within.steps[1]
            .recommendation
            .starts_with("2. Claim at cap before")
    );
    let beyond = row("beyond");
    assert!(
        beyond.steps[1]
            .recommendation
            .starts_with("2. Spare reset;")
    );
    close(offset(beyond).0, rollover + 7 * DAY - WEEK_BURN);
}

#[test]
fn a_capped_pool_with_a_reset_before_the_rollover_claims_it_now() {
    let rows = spend_priority_rows(&view(vec![account(
        1,
        "claim",
        vec![reset("weekly", at(2 * DAY), 1)],
        vec![weekly(1.0, 3 * DAY)],
    )]));
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.available_at, NOW);
    close(row.start_by.0 - NOW.0, 2 * DAY);
    assert_eq!(row.start, StartState::By);
    assert_eq!(row.recommendation, "1. Claim, then burn weekly (~24h)");
}

#[test]
fn a_balance_joins_the_burn_chain_of_the_same_account() {
    let kimi = |id: u128, label: &str, expiry: i64| {
        account(
            id,
            label,
            vec![balance_with_key(
                "booster",
                "Booster",
                25.0,
                USD,
                Some(at(expiry)),
            )],
            vec![weekly(0.0, 5 * DAY)],
        )
    };
    let rows = spend_priority_rows(&provider_view(
        UsageProvider::Kimi,
        vec![
            kimi(1, "after", 5 * DAY + 10 * HOUR),
            kimi(2, "before", 3 * DAY),
        ],
    ));
    assert_eq!(rows.len(), 2, "{rows:?}");
    close(
        start_by_of(&rows, "after"),
        5 * DAY + 10 * HOUR - 2 * WEEK_BURN,
    );
    close(start_by_of(&rows, "before"), 3 * DAY - WEEK_BURN);
}

#[test]
fn start_states_follow_the_availability_against_the_start_by() {
    let rollover = 10 * HOUR;
    let capped = |id: u128, label: &str, expiry: i64| {
        account(
            id,
            label,
            vec![reset("weekly", at(expiry), 1)],
            vec![weekly(1.0, rollover)],
        )
    };
    let rows = spend_priority_rows(&view(vec![
        capped(1, "by", rollover + 60 * HOUR),
        capped(2, "equal", rollover + 2 * WEEK_BURN),
        capped(3, "from", rollover + WEEK_BURN),
        account(4, "now", Vec::new(), vec![weekly(0.0, 5 * HOUR)]),
        account(5, "available", Vec::new(), vec![weekly(0.0, 78 * HOUR)]),
    ]));
    let state = |name: &str| {
        rows.iter()
            .find(|row| account_name(row) == name)
            .expect("row present")
            .start
    };
    assert_eq!(state("by"), StartState::From);
    assert_eq!(state("equal"), StartState::From);
    assert_eq!(state("from"), StartState::From);
    assert_eq!(state("now"), StartState::Now);
    assert_eq!(state("available"), StartState::By);
}

#[test]
fn rows_within_two_hours_of_the_leader_share_a_rank() {
    let start = |name: &str, id: u128, start_by: i64| {
        account(
            id,
            name,
            Vec::new(),
            vec![weekly(0.0, start_by + WEEK_BURN)],
        )
    };
    let rows = spend_priority_rows(&view(vec![
        start("a", 1, 50 * HOUR),
        start("b", 2, 52 * HOUR),
        start("c", 3, 52 * HOUR + 1),
    ]));
    let ranks: Vec<_> = rows
        .iter()
        .map(|row| (account_name(row), row.rank, row.parallel_count))
        .collect();
    assert_eq!(ranks, [("a", 1, 2), ("b", 1, 2), ("c", 2, 1)]);
}

#[test]
fn groups_are_anchored_on_the_leader_not_chained() {
    let start = |name: &str, id: u128, start_by: i64| {
        account(
            id,
            name,
            Vec::new(),
            vec![weekly(0.0, start_by + WEEK_BURN)],
        )
    };
    let rows = spend_priority_rows(&view(vec![
        start("a", 1, 50 * HOUR),
        start("b", 2, 51 * HOUR + 30 * 60),
        start("c", 3, 53 * HOUR),
    ]));
    let ranks: Vec<_> = rows
        .iter()
        .map(|row| (account_name(row), row.rank))
        .collect();
    assert_eq!(ranks, [("a", 1), ("b", 1), ("c", 2)]);
}

#[test]
fn overdue_rows_form_one_group_ordered_by_deadline_and_it_reaches_two_hours() {
    let rows = spend_priority_rows(&view(vec![
        account(1, "late", Vec::new(), vec![weekly(0.0, 20 * HOUR)]),
        account(
            2,
            "balance",
            vec![balance("Prepaid", 25.0, USD, Some(at(15 * HOUR)))],
            Vec::new(),
        ),
        account(3, "early", Vec::new(), vec![weekly(0.0, 10 * HOUR)]),
        account(
            4,
            "near",
            Vec::new(),
            vec![weekly(0.0, WEEK_BURN + HOUR + 59 * 60)],
        ),
        account(
            5,
            "edge",
            Vec::new(),
            vec![weekly(0.0, WEEK_BURN + 2 * HOUR)],
        ),
        account(
            6,
            "apart",
            Vec::new(),
            vec![weekly(0.0, WEEK_BURN + 2 * HOUR + 1)],
        ),
    ]));
    let order: Vec<_> = rows
        .iter()
        .map(|row| (account_name(row), row.rank, row.parallel_count))
        .collect();
    assert_eq!(
        order,
        [
            ("early", 1, 5),
            ("balance", 1, 5),
            ("late", 1, 5),
            ("near", 1, 5),
            ("edge", 1, 5),
            ("apart", 2, 1),
        ]
    );
    assert_eq!(rows[0].start, StartState::Now);
    assert_eq!(rows[4].start, StartState::By);
}

fn dec17_accounts() -> Vec<AccountQuota> {
    let h = |hours: f64| (hours * HOUR as f64).round() as i64;
    let weekly_at = |id: u128, name: &str, used: f64, left: f64| {
        account(id, name, Vec::new(), vec![weekly(used, h(left))])
    };
    let with_reset = |id: u128, name: &str, used: f64, left: f64, kind: &str, expiry: f64| {
        account(
            id,
            name,
            vec![reset(kind, at(h(expiry)), 1)],
            vec![weekly(used, h(left))],
        )
    };
    let credit = |id: u128, name: &str, expiry: f64| {
        account(
            id,
            name,
            vec![balance("API credit", 100.0, USD, Some(at(h(expiry))))],
            Vec::new(),
        )
    };
    vec![
        weekly_at(1, "a3", 0.65, 4.0 + 58.0 / 60.0),
        weekly_at(2, "a1", 0.15, 18.0 + 58.0 / 60.0),
        with_reset(3, "zai", 0.26, 75.0, "weekly", 123.0),
        weekly_at(4, "a2", 0.0, 78.0),
        weekly_at(5, "google", 0.73, 80.0),
        weekly_at(6, "oc", 0.0, 83.0),
        weekly_at(7, "muse", 0.30, 83.0),
        with_reset(8, "mm", 0.0, 167.0, "full", 89.0),
        weekly_at(9, "tech", 0.86, 103.0),
        with_reset(10, "oa2", 0.15, 107.0, "weekly", 210.0),
        with_reset(11, "zh", 0.0, 110.0, "weekly", 210.0),
        with_reset(12, "oa1", 0.03, 113.0, "weekly", 209.0),
        weekly_at(13, "grok", 0.01, 121.0),
        weekly_at(14, "ai", 0.0, 138.0),
        weekly_at(15, "a4", 0.0, 144.0),
        with_reset(16, "sb", 1.0, 128.0, "weekly", 210.0),
        credit(17, "c1", 435.0),
        credit(18, "c2", 436.0),
        credit(19, "c3", 460.0),
        credit(20, "c4", 521.0),
    ]
}

#[test]
fn the_seventeenth_of_december_fleet_orders_by_latest_safe_start() {
    let rows = spend_priority_rows(&view(dec17_accounts()));
    let h = |hours: f64| (hours * HOUR as f64).round() as i64;
    let expected: [(&str, usize, usize, StartState, f64, f64); 20] = [
        ("a3", 1, 2, StartState::Now, 0.0, 0.0),
        ("a1", 1, 2, StartState::Now, 0.0, 0.0),
        ("a2", 2, 1, StartState::By, 54.0, 0.0),
        ("zai", 3, 2, StartState::By, 57.24, 0.0),
        ("oc", 3, 2, StartState::By, 59.0, 0.0),
        ("mm", 4, 2, StartState::By, 65.0, 0.0),
        ("muse", 4, 2, StartState::By, 66.2, 0.0),
        ("google", 5, 1, StartState::By, 73.52, 0.0),
        ("zh", 6, 2, StartState::By, 86.0, 0.0),
        ("oa2", 6, 2, StartState::By, 86.6, 0.0),
        ("oa1", 7, 1, StartState::By, 89.72, 0.0),
        ("grok", 8, 1, StartState::By, 97.24, 0.0),
        ("tech", 9, 1, StartState::By, 99.64, 0.0),
        ("ai", 10, 1, StartState::By, 114.0, 0.0),
        ("a4", 11, 1, StartState::By, 120.0, 0.0),
        ("sb", 12, 1, StartState::From, 186.0, 128.0),
        ("c1", 13, 2, StartState::By, 411.0, 0.0),
        ("c2", 13, 2, StartState::By, 412.0, 0.0),
        ("c3", 14, 1, StartState::By, 436.0, 0.0),
        ("c4", 15, 1, StartState::By, 497.0, 0.0),
    ];
    assert_eq!(rows.len(), expected.len(), "{rows:#?}");
    for (row, (name, rank, count, state, start_by, available)) in rows.iter().zip(expected) {
        assert_eq!(account_name(row), name);
        assert_eq!(row.rank, rank, "{name}");
        assert_eq!(row.parallel_count, count, "{name}");
        assert_eq!(row.start, state, "{name}");
        assert!(
            (offset(row).0 - h(start_by)).abs() <= 60,
            "{name} start_by {} vs {}",
            offset(row).0,
            h(start_by)
        );
        assert!(
            (offset(row).1 - h(available)).abs() <= 1,
            "{name} available_at {} vs {}",
            offset(row).1,
            h(available)
        );
    }
}

#[test]
fn the_seventeenth_of_december_fleet_matches_the_goldens() -> Result<()> {
    let fleet = view(dec17_accounts());
    for (columns, name) in [
        (160, "spend-order-160"),
        (140, "spend-order-140"),
        (120, "spend-order-120"),
        (100, "spend-order-100"),
        (80, "spend-order-80"),
    ] {
        let shown = render::plain(&spend_priority_lines(&fleet, &Ctx::new(columns)));
        assert_golden(&format!("tests/golden/view/{name}.txt"), &shown, &[])?;
    }
    Ok(())
}

#[test]
fn a_session_unlock_that_is_not_binding_sorts_by_the_start_by() {
    let rows = spend_priority_rows(&view(vec![
        account(1, "now", Vec::new(), vec![weekly(0.65, 5 * HOUR)]),
        account(
            2,
            "unlock",
            Vec::new(),
            vec![weekly(0.86, 6 * HOUR + 13 * 60), session(1.0, 3 * 60)],
        ),
        account(3, "later", Vec::new(), vec![weekly(0.0, 78 * HOUR)]),
    ]));
    let order: Vec<_> = rows
        .iter()
        .map(|row| (account_name(row), row.rank))
        .collect();
    assert_eq!(order, [("now", 1), ("unlock", 2), ("later", 3)]);
}

#[test]
fn the_export_carries_the_start_fields_in_schema_four() {
    assert_eq!(EXPORT_SCHEMA, 4);
    let rows = spend_priority_rows(&view(vec![
        account(1, "now", Vec::new(), vec![weekly(0.0, 5 * HOUR)]),
        account(2, "by", Vec::new(), vec![weekly(0.0, 78 * HOUR)]),
    ]));
    let encoded: Vec<_> = rows
        .into_iter()
        .map(|row| serde_json::to_value(SpendPriorityExport::from(row)).expect("json"))
        .collect();
    assert_eq!(encoded[0]["start"], "now");
    assert_eq!(encoded[1]["start"], "by");
    assert_eq!(encoded[1]["start_by"], NOW.0 + 54 * HOUR);
    assert_eq!(encoded[1]["available_at"], NOW.0);
    for row in &encoded {
        assert!(row.get("urgency").is_none());
        assert!(row.get("pace_ratio").is_none());
        for key in ["rank", "parallel_count", "run"] {
            assert!(row.get(key).is_some(), "{key}");
        }
    }
}

fn plan_cells(shown: &str) -> Vec<String> {
    let mut plans: Vec<String> = Vec::new();
    for line in shown.lines().filter(|line| line.starts_with('│')) {
        let cells: Vec<&str> = line.split('│').collect();
        if cells[1].trim() == "#" {
            continue;
        }
        let plan = cells[8].trim();
        if cells[1..8].iter().all(|cell| cell.trim().is_empty()) {
            if let Some(last) = plans.last_mut() {
                last.push(' ');
                last.push_str(plan);
            }
        } else {
            plans.push(plan.to_owned());
        }
    }
    plans
}

fn row_blocks(shown: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    for line in shown.lines() {
        let is_header = line
            .get(..4)
            .is_some_and(|rank| rank.starts_with("  ") && rank.trim().parse::<usize>().is_ok());
        if is_header {
            blocks.push(String::new());
        }
        if let Some(block) = blocks.last_mut() {
            block.push_str(line);
            block.push('\n');
        }
    }
    blocks.iter().map(|block| without_dots(block)).collect()
}

fn without_dots(text: &str) -> String {
    text.split_whitespace()
        .filter(|word| *word != "·")
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn the_plan_stays_whole_at_every_width_and_the_block_layout_takes_over_when_it_cannot() {
    let fleet = view(dec17_accounts());
    let rows = spend_priority_rows(&fleet);
    let expected: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let window = row
                .steps
                .iter()
                .position(|step| step.kind == SpendKind::QuotaWindow);
            row.steps
                .iter()
                .enumerate()
                .map(move |(index, step)| {
                    let route = if index == 0 && row.route == SpendRoute::ApiKey {
                        "[API key] "
                    } else {
                        ""
                    };
                    let pace = row
                        .required_pct_per_hour
                        .filter(|_| window == Some(index))
                        .map_or(String::new(), |rate| format!(" {}", pace_text(rate)));
                    format!("{route}{}{pace}", step.recommendation)
                })
                .collect()
        })
        .collect();
    let paced = expected
        .iter()
        .flatten()
        .filter(|plan| plan.ends_with("%/h"))
        .count();
    assert!(paced > 10, "{expected:?}");
    let mut drawn = Vec::new();
    for columns in (100..=200).step_by(5) {
        let lines = spend_priority_lines(&fleet, &Ctx::new(columns));
        assert!(
            lines
                .iter()
                .all(|line| line.width() <= usize::from(columns))
        );
        let shown = render::plain(&lines);
        if shown.contains('┌') {
            drawn.push(columns);
            let plans: Vec<_> = plan_cells(&shown)
                .iter()
                .map(|plan| without_dots(plan))
                .collect();
            assert_eq!(plans, expected.concat(), "{columns} columns");
            for line in shown.lines().filter(|line| line.starts_with('│')) {
                let cells: Vec<&str> = line.split('│').collect();
                for index in [2, 6, 7] {
                    assert!(!cells[index].contains('…'), "{columns}: {line}");
                }
            }
        } else {
            let blocks = row_blocks(&shown);
            assert_eq!(blocks.len(), expected.len(), "{columns}: {shown}");
            for (block, plans) in blocks.iter().zip(&expected) {
                for plan in plans {
                    assert!(block.contains(plan.as_str()), "{columns}: {plan}\n{block}");
                }
                let paces = plans.iter().filter(|plan| plan.ends_with("%/h")).count();
                assert_eq!(block.matches("%/h").count(), paces, "{columns}: {block}");
            }
        }
    }
    assert!(drawn.contains(&200), "{drawn:?}");
    assert!(!drawn.contains(&100), "{drawn:?}");
    assert!(
        drawn.windows(2).all(|pair| pair[0] < pair[1]) && drawn.first() > Some(&100),
        "{drawn:?}"
    );
}

#[test]
fn a_reset_for_the_exhausted_overall_alone_does_not_lift_the_scoped_pool() {
    let rows = spend_priority_rows(&view(vec![covered(
        1,
        vec![reset("weekly", at(2 * DAY), 1)],
        weekly(1.0, 3 * DAY),
        gemini(0.0, 3 * DAY),
    )]));
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert!(pool_rows(&rows).is_empty());
    assert_eq!(rows[0].recommendation, "1. Claim, then burn weekly (~24h)");
    assert!(rows.iter().all(|row| {
        row.steps
            .iter()
            .all(|step| !step.recommendation.contains("gemini"))
    }));
}

#[test]
fn a_reset_for_the_scoped_pool_alone_promises_no_burn_while_the_overall_is_exhausted() {
    let rows = spend_priority_rows(&view(vec![covered(
        1,
        vec![reset("gemini", at(2 * DAY), 1)],
        weekly(1.0, 3 * DAY),
        gemini(0.0, 3 * DAY),
    )]));
    assert_eq!(rows.len(), 1, "{rows:#?}");
    let row = &rows[0];
    assert_eq!(row.kind, SpendKind::ResetCredit);
    assert!(
        row.recommendation
            .starts_with("Spare reset; Weekly stays capped until after it expires"),
        "{}",
        row.recommendation
    );
    assert!(!row.recommendation.contains("burn"));
    close(row.start_by.0 - NOW.0, 2 * DAY);
}

#[test]
fn a_blocked_reset_says_when_claiming_becomes_useful() {
    let far = Meter {
        window_secs: Some(30 * 86_400),
        ..gemini(1.0, 20 * DAY)
    };
    let rows = spend_priority_rows(&view(vec![covered(
        1,
        vec![reset("gemini", at(3 * DAY), 1)],
        weekly(1.0, DAY),
        far,
    )]));
    assert_eq!(rows.len(), 1, "{rows:#?}");
    let row = &rows[0];
    assert_eq!(
        row.recommendation,
        "Claim after Weekly resets Wed 22:37, by Fri 22:37"
    );
    assert!(!row.recommendation.contains("burn"));
    close(row.start_by.0 - NOW.0, 3 * DAY);
}

#[test]
fn an_unmatched_reset_is_sized_by_the_window_it_restores() {
    let month = Meter {
        window_secs: Some(30 * 86_400),
        ..gemini(1.0, 20 * DAY)
    };
    let mut acc = covered(
        1,
        vec![reset("gemini", at(2 * DAY), 1)],
        weekly(0.0, 5 * DAY),
        month,
    );
    acc.label = "month".to_owned();
    let rows = spend_priority_rows(&view(vec![acc]));
    assert_eq!(rows.len(), 1, "{rows:#?}");
    let reset_step = rows[0]
        .steps
        .iter()
        .find(|step| step.kind == SpendKind::ResetCredit)
        .expect("reset step");
    assert!(
        reset_step.recommendation.ends_with("then burn (~4d 7h)"),
        "{}",
        reset_step.recommendation
    );
}

#[test]
fn a_session_reset_never_moves_a_weekly_start_earlier() {
    let alone = account(1, "alone", Vec::new(), vec![weekly(0.0, 5 * DAY)]);
    let with_reset = account(
        2,
        "with reset",
        vec![reset("session", at(HOUR), 1)],
        vec![weekly(0.0, 5 * DAY), session(0.5, 2 * HOUR)],
    );
    let rows = spend_priority_rows(&view(vec![alone, with_reset]));
    close(start_by_of(&rows, "alone"), 4 * DAY);
    close(start_by_of(&rows, "with reset"), 4 * DAY);
    let row = rows
        .iter()
        .find(|row| account_name(row) == "with reset")
        .expect("row");
    let reset_step = row
        .steps
        .iter()
        .find(|step| step.kind == SpendKind::ResetCredit)
        .expect("reset step");
    assert!(
        reset_step.recommendation.contains("Spare reset;"),
        "{:#?}",
        row.steps
    );
}

#[test]
fn a_reset_that_expires_before_the_burn_can_finish_says_how_much_fits() {
    let rows = spend_priority_rows(&view(vec![account(
        1,
        "short",
        vec![reset("weekly", at(30 * 60), 1)],
        vec![weekly(0.0, 3 * DAY)],
    )]));
    assert_eq!(rows.len(), 1);
    let steps: Vec<_> = rows[0]
        .steps
        .iter()
        .map(|step| step.recommendation.as_str())
        .collect();
    assert_eq!(
        steps[0],
        "1. Burn weekly until the claim; only ~30m of ~24h fits"
    );
    assert!(steps[1].starts_with("2. Claim by"), "{steps:?}");
    assert!(steps[1].ends_with("then burn again (~24h)"), "{steps:?}");
}

#[test]
fn a_reset_with_the_largest_possible_count_does_not_overflow() {
    let rows = spend_priority_rows(&view(vec![
        account(
            1,
            "huge",
            vec![reset("weekly", at(2 * DAY), u64::MAX)],
            vec![weekly(0.0, 5 * DAY)],
        ),
        account(
            2,
            "lonely",
            vec![reset("full", at(DAY), u64::MAX)],
            Vec::new(),
        ),
    ]));
    assert_eq!(rows.len(), 2);
    let fleet = view(vec![account(
        3,
        "lonely",
        vec![reset("full", at(DAY), u64::MAX)],
        Vec::new(),
    )]);
    assert!(!spend_priority_lines(&fleet, &Ctx::new(160)).is_empty());
    let encoded = serde_json::to_value(SpendPriorityExport::from(rows[0].clone())).expect("json");
    assert!(encoded["start_by"].is_i64());
}

#[test]
fn a_row_that_waits_for_its_window_ranks_by_when_it_can_start_not_when_it_must() {
    let ready = |name: &str, id: u128, resets: i64| {
        account(id, name, Vec::new(), vec![weekly(0.0, resets)])
    };
    let waiting = account(
        3,
        "waiting",
        vec![reset("weekly", at(100 * HOUR + DAY), 1)],
        vec![weekly(1.0, 100 * HOUR)],
    );
    let rows = spend_priority_rows(&view(vec![
        ready("late", 1, 140 * HOUR),
        waiting,
        ready("early", 2, 114 * HOUR),
    ]));
    let order: Vec<_> = rows
        .iter()
        .map(|row| (account_name(row), row.rank, row.start))
        .collect();
    assert_eq!(
        order,
        [
            ("early", 1, StartState::By),
            ("waiting", 2, StartState::From),
            ("late", 3, StartState::By),
        ]
    );
    close(offset(&rows[1]).0, 100 * HOUR);
    close(offset(&rows[1]).1, 100 * HOUR);
}

#[test]
fn a_reset_that_cannot_wait_for_the_pool_to_cap_after_the_rollover_is_claimed_now() {
    let capped = |id: u128, label: &str, expiry: i64| {
        account(
            id,
            label,
            vec![reset("weekly", at(expiry), 1)],
            vec![weekly(1.0, 3 * DAY)],
        )
    };
    let rows = spend_priority_rows(&view(vec![
        capped(1, "exact", 3 * DAY),
        capped(2, "soon", 3 * DAY + 1),
        capped(3, "later", 4 * DAY),
    ]));
    let row = |name: &str| {
        rows.iter()
            .find(|row| account_name(row) == name)
            .expect("row")
    };
    assert_eq!(
        row("exact").recommendation,
        "1. Claim, then burn weekly (~24h)"
    );
    assert_eq!(row("exact").available_at, NOW);
    assert_eq!(
        row("soon").recommendation,
        "1. Claim, then burn weekly (~24h)"
    );
    assert_eq!(row("soon").available_at, NOW);
    assert_eq!(
        row("later").recommendation,
        "1. Wait for reset, then burn weekly (~24h)"
    );
    close(offset(row("later")).1, 3 * DAY);
}

#[test]
fn a_balance_available_now_makes_the_account_available_now_while_its_pool_waits() {
    let kimi = account(
        1,
        "mixed",
        vec![
            reset("weekly", at(5 * DAY), 1),
            balance_with_key("booster", "Booster", 25.0, USD, Some(at(2 * DAY))),
        ],
        vec![weekly(1.0, DAY)],
    );
    let rows = spend_priority_rows(&provider_view(UsageProvider::Kimi, vec![kimi]));
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].steps.len(), 3, "{:#?}", rows[0].steps);
    assert_eq!(rows[0].available_at, NOW);
    assert_ne!(rows[0].start, StartState::From);
}
