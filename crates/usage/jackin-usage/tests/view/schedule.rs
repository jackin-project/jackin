// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::export::{SpendPlanExport, SpendPriorityExport};
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, Note, ProviderGroup, ResetCredit, ResetStatus, Role,
    ScheduleActionKind, SpendRoute, StartState, Unit, UsageView, UsedFraction, render, spend_plan,
    spend_plan_lines, spend_priority_rows,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};

use super::OFFSET;
use super::priority::{account, meter};

const SCHEDULE_NOW: Timestamp = Timestamp(1_796_866_200);
const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;
const USD: Unit = Unit::Money(Currency::USD);

fn sat(seconds: i64) -> Timestamp {
    Timestamp(SCHEDULE_NOW.0 + seconds)
}

fn s_meter(name: &str, role: Role, used: f64, resets_at: Timestamp) -> Meter {
    Meter {
        window_secs: Some(7 * 86_400),
        ..meter(name, role, used, Some(resets_at))
    }
}

fn s_account(id: u128, label: &str, notes: Vec<Note>, meters: Vec<Meter>) -> AccountQuota {
    let mut base = account(id, label, notes, meters);
    base.freshness = FreshnessState::Fresh {
        fetched_at: SCHEDULE_NOW.0 - 60,
    };
    base
}

fn s_reset(kind: &str, expires_at: Timestamp, index: usize) -> Note {
    Note::Resets(vec![ResetCredit {
        kind: kind.to_owned(),
        status: ResetStatus::Ready,
        expires_at,
        remaining: 1,
        index,
    }])
}

fn s_credit(
    kind: &str,
    status: ResetStatus,
    remaining: u64,
    expires_at: Timestamp,
    index: usize,
) -> ResetCredit {
    ResetCredit {
        kind: kind.to_owned(),
        status,
        expires_at,
        remaining,
        index,
    }
}

fn s_balance(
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

fn s_group(provider: UsageProvider, accounts: Vec<AccountQuota>) -> ProviderGroup {
    ProviderGroup {
        provider,
        name: provider.display_name(),
        accounts,
    }
}

fn s_view(groups: Vec<ProviderGroup>) -> UsageView {
    UsageView {
        now: SCHEDULE_NOW,
        utc_offset_secs: OFFSET,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups,
        attention: Vec::new(),
    }
}

fn fleet_view() -> UsageView {
    let alexey_at = s_account(
        1,
        "alexey@",
        vec![s_reset("weekly", sat(2 * HOUR), 0)],
        vec![s_meter("Weekly", Role::Overall, 0.20, sat(10 * HOUR))],
    );
    let alexey3 = s_account(
        2,
        "alexey3",
        vec![
            s_balance("prepaidCredits", "Prepaid", 50.0, USD, Some(sat(12 * HOUR))),
            s_balance("credits", "Credits", 250.0, Unit::Credits, None),
        ],
        vec![s_meter("Weekly", Role::Overall, 0.52, sat(6 * HOUR))],
    );
    let alexey2 = s_account(
        3,
        "alexey2",
        Vec::new(),
        vec![s_meter("Weekly", Role::Overall, 0.60, sat(10 * HOUR))],
    );
    let kimi_default = s_account(
        4,
        "default",
        Vec::new(),
        vec![s_meter("Weekly", Role::Overall, 0.68, sat(16 * HOUR))],
    );
    let codex = s_account(
        5,
        "codex",
        vec![s_reset("weekly", sat(5 * DAY), 0)],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(DAY))],
    );
    let buffer = s_account(
        6,
        "buffer",
        vec![s_reset("weekly", sat(10 * DAY), 0)],
        Vec::new(),
    );
    let credits_only = s_account(
        7,
        "credits-only",
        vec![s_balance("credits", "Credits", 500.0, Unit::Credits, None)],
        Vec::new(),
    );
    let ali_org = s_account(
        8,
        "ali-org",
        vec![s_balance(
            "prepaid",
            "Prepaid",
            200.0,
            USD,
            Some(sat(2 * DAY)),
        )],
        Vec::new(),
    );
    let alexey_org = s_account(
        9,
        "alexey-org",
        vec![s_balance(
            "prepaid",
            "Prepaid",
            100.0,
            USD,
            Some(sat(2 * DAY)),
        )],
        Vec::new(),
    );

    s_view(vec![
        s_group(
            UsageProvider::Claude,
            vec![alexey_at, alexey3, alexey2, codex, buffer, credits_only],
        ),
        s_group(UsageProvider::Kimi, vec![kimi_default]),
        s_group(UsageProvider::OpenAiPlatform, vec![ali_org, alexey_org]),
    ])
}

fn text_after_number(recommendation: &str) -> &str {
    recommendation
        .split_once(". ")
        .filter(|(number, _)| number.chars().all(|c| c.is_ascii_digit()))
        .map_or(recommendation, |(_, rest)| rest)
}

#[test]
fn the_plan_says_what_the_table_says() {
    let view = fleet_view();
    let plans = spend_plan(&view);
    let rows = spend_priority_rows(&view);
    assert_eq!(plans.len(), rows.len());
    for (plan, row) in plans.iter().zip(&rows) {
        let table: Vec<&str> = row
            .steps
            .iter()
            .map(|step| text_after_number(&step.recommendation))
            .collect();
        let phases: Vec<&str> = plan
            .phases
            .iter()
            .map(|phase| phase.summary.as_str())
            .collect();
        assert_eq!(phases, table, "{}", plan.account);
        let first = table[0];
        match plan.start {
            StartState::Now => assert_eq!(plan.current_action, format!("Now: {first}")),
            StartState::By => assert!(
                plan.current_action.starts_with("Start by ")
                    && plan.current_action.ends_with(&format!(": {first}")),
                "{}",
                plan.current_action
            ),
            StartState::From => assert!(
                plan.current_action.starts_with("From ")
                    && plan.current_action.ends_with(&format!(": {first}")),
                "{}",
                plan.current_action
            ),
        }
        assert!(
            !plan.current_action.contains("%/h"),
            "{}",
            plan.current_action
        );
        assert!(
            plan.phases
                .iter()
                .all(|phase| !phase.summary.contains("%/h"))
        );
    }
}

#[test]
fn a_row_that_must_start_by_a_time_says_start_by_and_never_now() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "work",
            Vec::new(),
            vec![s_meter("Weekly", Role::Overall, 0.0, sat(3 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start, StartState::By);
    assert!(
        plan.current_action.starts_with("Start by "),
        "{}",
        plan.current_action
    );
    assert!(plan.current_action.ends_with(": Burn weekly; needs ~24h"));
    let text = render::plain(&spend_plan_lines(&view, &Ctx::new(120)));
    assert!(text.contains("Start by "), "{text}");
    assert!(!text.contains("Now:"), "{text}");
    assert!(!text.contains("%/h"), "{text}");
}

#[test]
fn a_row_that_waits_for_its_window_says_from_and_keeps_the_latest_start() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "waiting",
            vec![s_reset("weekly", sat(3 * DAY + 2 * HOUR), 0)],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(3 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start, StartState::From);
    assert_eq!(plan.available_at, sat(3 * DAY));
    assert!(plan.start_by < plan.available_at);
    assert!(
        plan.current_action.starts_with("From "),
        "{}",
        plan.current_action
    );
    assert_eq!(plan.phases[0].starts_at, sat(3 * DAY));
    let text = render::plain(&spend_plan_lines(&view, &Ctx::new(120)));
    assert!(text.contains("· from "), "{text}");
    assert!(!text.contains("Now:"), "{text}");
}

#[test]
fn burn_phases_carry_the_required_rate_only_for_running_clients() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "work",
            vec![s_balance(
                "prepaid",
                "Prepaid",
                40.0,
                USD,
                Some(sat(2 * DAY)),
            )],
            vec![s_meter("Weekly", Role::Overall, 0.50, sat(6 * HOUR))],
        )],
    )]);
    let plans = spend_plan(&view);
    let running = plans
        .iter()
        .find(|plan| plan.route == SpendRoute::RunningClient)
        .expect("running");
    let rate = running.phases[0].target_pct_per_hour.expect("rate");
    assert!((rate - 50.0 / 6.0).abs() < 0.01, "{rate}");
    assert_eq!(running.phases[0].kind, ScheduleActionKind::Burn);
    assert_eq!(running.phases[0].ends_at, Some(sat(6 * HOUR)));
    let api = plans
        .iter()
        .find(|plan| plan.route == SpendRoute::ApiKey)
        .expect("api");
    assert_eq!(api.phases[0].kind, ScheduleActionKind::SpendBalance);
    assert_eq!(api.phases[0].target_pct_per_hour, None);
}

#[test]
fn a_ready_reset_keeps_its_number() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            2,
            "numbered",
            vec![s_reset("weekly", sat(2 * DAY), 2)],
            vec![s_meter("Weekly", Role::Overall, 0.10, sat(DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let reset = plan
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .expect("reset phase");
    assert_eq!(reset.reset_number, Some(3));
    assert_eq!(reset.ends_at, Some(sat(2 * DAY)));
}

#[test]
fn a_failed_account_marks_every_phase_stale() {
    let mut stale = s_account(
        2,
        "stale",
        vec![s_balance(
            "prepaid",
            "Prepaid",
            40.0,
            USD,
            Some(sat(2 * DAY)),
        )],
        vec![s_meter("Weekly", Role::Overall, 0.10, sat(DAY))],
    );
    stale.acquisition = AcquisitionMode::BrowserCapture;
    stale.outcome = LastOutcome::Failed {
        kind: FailureKind::Authentication,
        message: "Sign in again".to_owned(),
        retry_at: None,
        failed_at: Some(SCHEDULE_NOW.0 - 60),
    };
    let view = s_view(vec![s_group(UsageProvider::Claude, vec![stale])]);
    let plans = spend_plan(&view);
    assert!(!plans.is_empty());
    for plan in &plans {
        assert!(
            plan.current_action.ends_with(" (stale)"),
            "{}",
            plan.current_action
        );
        assert!(
            plan.phases
                .iter()
                .all(|phase| phase.summary.ends_with(" (stale)"))
        );
    }
}

#[test]
fn nothing_expiring_makes_no_plan() {
    let empty = s_view(Vec::new());
    assert!(spend_plan(&empty).is_empty());
    assert!(spend_plan_lines(&empty, &Ctx::new(80)).is_empty());

    let exhausted = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            19,
            "exhausted",
            vec![
                s_balance("prepaid", "Prepaid", 100.0, USD, Some(SCHEDULE_NOW)),
                Note::Resets(vec![s_credit(
                    "weekly",
                    ResetStatus::Unavailable,
                    1,
                    sat(DAY),
                    0,
                )]),
            ],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(DAY))],
        )],
    )]);
    assert!(spend_plan(&exhausted).is_empty());
    assert!(spend_plan_lines(&exhausted, &Ctx::new(80)).is_empty());
}

#[test]
fn a_spare_first_step_never_carries_the_start_time_of_the_burn_after_it() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "spare",
            vec![s_reset("session", sat(DAY), 0)],
            vec![s_meter("Weekly", Role::Overall, 0.0, sat(5 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let rows = spend_priority_rows(&view);
    assert_eq!(plan.start, StartState::By);
    assert!(
        plan.phases[0].summary.starts_with("Spare reset;"),
        "{:#?}",
        plan.phases
    );
    assert!(
        plan.current_action.starts_with("Start by "),
        "{}",
        plan.current_action
    );
    assert!(
        plan.current_action.ends_with(": Burn weekly; needs ~24h"),
        "{}",
        plan.current_action
    );
    assert!(
        !plan.current_action.contains("Spare reset"),
        "{}",
        plan.current_action
    );
    let said = plan.current_action.split_once(": ").expect("prefix").1;
    assert!(
        rows[0]
            .steps
            .iter()
            .any(|step| text_after_number(&step.recommendation) == said),
        "{said}: {:#?}",
        rows[0].steps
    );
    let shown = render::plain(&spend_plan_lines(&view, &Ctx::new(120)));
    assert!(shown.contains(&plan.current_action), "{shown}");
}

fn covered(id: u128, notes: Vec<Note>, overall: Meter, pool: Meter) -> AccountQuota {
    let mut covered = s_account(id, "covered", notes, Vec::new());
    covered.meter_trees = vec![
        jackin_usage::view::MeterTree {
            root: overall,
            children: Vec::new(),
        },
        jackin_usage::view::MeterTree {
            root: pool,
            children: Vec::new(),
        },
    ];
    covered
}

fn gemini_pool(used: f64, resets_at: Timestamp, window_days: u32) -> Meter {
    Meter {
        key: "gemini-weekly".to_owned(),
        window_secs: Some(window_days * 86_400),
        ..s_meter("Gemini weekly", Role::Scoped, used, resets_at)
    }
}

#[test]
fn a_blocked_first_step_never_carries_the_from_time_of_the_burn_after_it() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![
                s_reset("gemini", sat(2 * DAY), 0),
                s_reset("weekly", sat(6 * DAY), 1),
            ],
            s_meter("Weekly", Role::Overall, 1.0, sat(4 * DAY)),
            gemini_pool(0.0, sat(20 * DAY), 30),
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start, StartState::From, "{plan:#?}");
    assert!(
        plan.phases[0]
            .summary
            .starts_with("Spare reset; Weekly stays capped"),
        "{:#?}",
        plan.phases
    );
    assert!(
        plan.current_action.starts_with("From "),
        "{}",
        plan.current_action
    );
    assert!(
        plan.current_action
            .ends_with(": Wait for reset, then burn weekly (~24h)"),
        "{}",
        plan.current_action
    );
    assert!(
        !plan.current_action.contains("Spare reset"),
        "{}",
        plan.current_action
    );
}

#[test]
fn a_claim_under_a_start_prefix_does_not_say_now() {
    let covered = covered(
        1,
        vec![s_reset("weekly", sat(2 * DAY), 0)],
        s_meter("Weekly", Role::Overall, 1.0, sat(3 * DAY)),
        gemini_pool(0.0, sat(3 * DAY), 7),
    );
    let view = s_view(vec![s_group(UsageProvider::Claude, vec![covered])]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start, StartState::By);
    assert_eq!(plan.phases[0].summary, "Claim, then burn weekly (~24h)");
    assert!(
        plan.current_action
            .ends_with(": Claim, then burn weekly (~24h)"),
        "{}",
        plan.current_action
    );
}

#[test]
fn a_reset_with_the_largest_count_exports_a_bounded_start_and_a_bounded_span() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "huge",
            vec![Note::Resets(vec![s_credit(
                "weekly",
                ResetStatus::Ready,
                u64::MAX,
                sat(2 * DAY),
                0,
            )])],
            vec![s_meter("Weekly", Role::Overall, 0.0, sat(5 * DAY))],
        )],
    )]);
    let plan = spend_plan(&view).remove(0);
    let row = spend_priority_rows(&view).remove(0);
    let texts: Vec<String> = plan
        .phases
        .iter()
        .map(|phase| phase.summary.clone())
        .chain([plan.current_action.clone()])
        .chain(row.steps.iter().map(|step| step.recommendation.clone()))
        .collect();
    let plan_json = serde_json::to_value(SpendPlanExport::from(plan)).expect("json");
    let row_json = serde_json::to_value(SpendPriorityExport::from(row)).expect("json");
    assert!(
        texts.iter().all(|text| !text.contains("106751991167300")),
        "{texts:#?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("~3650d")),
        "{texts:#?}"
    );
    let ten_years = 3_650 * DAY;
    for json in [&plan_json, &row_json] {
        let start_by = json["start_by"].as_i64().expect("start_by");
        assert!(start_by >= 0, "{start_by}");
        assert!(
            start_by >= SCHEDULE_NOW.0 + 2 * DAY - ten_years - DAY,
            "{start_by}"
        );
    }
}

fn monthly_overall(used: f64, resets_at: Timestamp) -> Meter {
    Meter {
        window_secs: Some(30 * 86_400),
        ..s_meter("Monthly", Role::Overall, used, resets_at)
    }
}

#[test]
fn a_claim_that_lifts_a_cap_keeps_its_own_deadline_as_the_latest_start() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![s_reset("full", sat(DAY), 0)],
            monthly_overall(1.0, sat(20 * DAY)),
            gemini_pool(0.0, sat(5 * DAY), 7),
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    assert_eq!(plan.start, StartState::By, "{plan:#?}");
    assert_eq!(plan.start_by, sat(DAY), "{plan:#?}");
    assert_eq!(row.start_by, sat(DAY), "{row:#?}");
    assert!(
        plan.phases[0].summary.starts_with("Claim by "),
        "{:#?}",
        plan.phases
    );
    assert!(
        plan.current_action.ends_with(&plan.phases[0].summary),
        "{}",
        plan.current_action
    );
}

#[test]
fn a_burn_after_rollover_runs_from_the_rollover_to_the_next_claim() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "rolling",
            vec![s_reset("weekly", sat(4 * DAY), 0)],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(3 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let burn = &plan.phases[0];
    assert_eq!(burn.kind, ScheduleActionKind::Burn, "{plan:#?}");
    assert_eq!(burn.summary, "Wait for reset, then burn weekly (~24h)");
    assert_eq!(burn.starts_at, sat(3 * DAY), "{plan:#?}");
    assert_eq!(burn.ends_at, Some(sat(4 * DAY)), "{plan:#?}");
    for phase in &plan.phases {
        assert!(
            phase.ends_at.is_some_and(|end| end > phase.starts_at),
            "{plan:#?}"
        );
    }
}

#[test]
fn a_burn_again_after_rollover_starts_at_the_rollover_not_now() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "claiming",
            vec![s_reset("weekly", sat(2 * DAY), 0)],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(5 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let claim = &plan.phases[0];
    assert_eq!(claim.kind, ScheduleActionKind::RedeemReset, "{plan:#?}");
    assert_eq!(claim.starts_at, SCHEDULE_NOW, "{plan:#?}");
    assert_eq!(claim.ends_at, Some(sat(2 * DAY)), "{plan:#?}");
    let again = &plan.phases[1];
    assert_eq!(again.kind, ScheduleActionKind::Burn, "{plan:#?}");
    assert_eq!(again.summary, "Burn weekly again after rollover");
    assert_eq!(again.starts_at, sat(5 * DAY), "{plan:#?}");
    assert_eq!(again.ends_at, Some(sat(12 * DAY)), "{plan:#?}");
}
