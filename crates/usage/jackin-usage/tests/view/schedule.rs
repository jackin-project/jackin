// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::export::{SpendPlanExport, SpendPriorityExport};
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, Note, PhaseCredit, ProviderGroup, ResetCredit, ResetStatus,
    Role, ScheduleActionKind, SpendKind, SpendRoute, StartState, Unit, UsageView, UsedFraction,
    render, spend_plan, spend_plan_lines, spend_priority_rows,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};

use super::OFFSET;
use super::priority::{account, meter};

pub(super) const SCHEDULE_NOW: Timestamp = Timestamp(1_796_866_200);
pub(super) const HOUR: i64 = 3_600;
pub(super) const DAY: i64 = 24 * HOUR;
pub(super) const USD: Unit = Unit::Money(Currency::USD);

pub(super) fn sat(seconds: i64) -> Timestamp {
    Timestamp(SCHEDULE_NOW.0 + seconds)
}

pub(super) fn s_meter(name: &str, role: Role, used: f64, resets_at: Timestamp) -> Meter {
    Meter {
        window_secs: Some(7 * 86_400),
        ..meter(name, role, used, Some(resets_at))
    }
}

pub(super) fn s_account(
    id: u128,
    label: &str,
    notes: Vec<Note>,
    meters: Vec<Meter>,
) -> AccountQuota {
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

pub(super) fn s_credit(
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

pub(super) fn s_balance(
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

pub(super) fn s_group(provider: UsageProvider, accounts: Vec<AccountQuota>) -> ProviderGroup {
    ProviderGroup {
        provider,
        name: provider.display_name(),
        accounts,
    }
}

pub(super) fn s_view(groups: Vec<ProviderGroup>) -> UsageView {
    UsageView {
        organization: None,
        now: SCHEDULE_NOW,
        utc_offset_secs: OFFSET,
        warn_at: UsedFraction::new(0.8),
        critical_at: UsedFraction::new(0.95),
        groups,
        attention: Vec::new(),
        expected_resets: Vec::new(),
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
            _ if plan.phases[0].kind == ScheduleActionKind::Hold => {
                assert_eq!(plan.current_action, first);
            }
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
            vec![s_reset("weekly", sat(4 * DAY + 2 * HOUR), 0)],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(3 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start, StartState::From);
    assert_eq!(plan.available_at, sat(3 * DAY));
    assert!(plan.start_by >= plan.available_at);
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
    assert_eq!(
        reset.reset_credits,
        [PhaseCredit {
            number: 3,
            count: 1
        }]
    );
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
    assert_eq!(plan.phases[0].summary, "Burn weekly; needs ~24h");
    assert!(
        plan.phases[1].summary.starts_with("Spare reset;"),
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

pub(super) fn covered(id: u128, notes: Vec<Note>, overall: Meter, pool: Meter) -> AccountQuota {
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

pub(super) fn gemini_pool(used: f64, resets_at: Timestamp, window_days: u32) -> Meter {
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
    assert_eq!(
        plan.phases[0].summary, "Wait for reset, then burn weekly (~24h)",
        "{:#?}",
        plan.phases
    );
    assert!(
        plan.phases.iter().any(|phase| phase
            .summary
            .starts_with("Spare reset; Weekly stays capped")),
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

pub(super) fn monthly_overall(used: f64, resets_at: Timestamp) -> Meter {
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

fn burn_phase_rate(plan: &jackin_usage::view::AccountSpendPlan) -> Option<f64> {
    plan.phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::Burn)
        .and_then(|phase| phase.target_pct_per_hour)
}

fn two_weekly_credits(first: i64, second: i64) -> UsageView {
    s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "chained",
            vec![
                s_reset("weekly", sat(first), 0),
                s_reset("weekly", sat(second), 1),
            ],
            vec![s_meter("Weekly", Role::Overall, 0.0, sat(5 * DAY))],
        )],
    )])
}

#[test]
fn the_target_rate_counts_the_burn_between_two_claims() {
    let together = two_weekly_credits(2 * DAY, 2 * DAY);
    let plan = &spend_plan(&together)[0];
    let row = &spend_priority_rows(&together)[0];
    assert!((burn_phase_rate(plan).expect("rate") - 200.0 / 48.0).abs() < 0.01);
    assert!((row.required_pct_per_hour.expect("rate") - 200.0 / 48.0).abs() < 0.01);

    let staggered = two_weekly_credits(DAY, DAY + 6 * HOUR);
    let plan = &spend_plan(&staggered)[0];
    let row = &spend_priority_rows(&staggered)[0];
    assert!((burn_phase_rate(plan).expect("rate") - 200.0 / 30.0).abs() < 0.01);
    assert!((row.required_pct_per_hour.expect("rate") - 200.0 / 30.0).abs() < 0.01);

    let early_first = two_weekly_credits(12 * HOUR, 2 * DAY);
    let plan = &spend_plan(&early_first)[0];
    assert!((burn_phase_rate(plan).expect("rate") - 100.0 / 48.0).abs() < 0.01);
    let phases = &plan.phases;
    assert!(
        phases.iter().any(|phase| {
            phase.kind == ScheduleActionKind::Hold
                && phase.ends_at == Some(sat(12 * HOUR))
                && phase.reset_credits.is_empty()
        }),
        "{phases:#?}"
    );
    assert!(
        phases.iter().any(|phase| {
            phase.kind == ScheduleActionKind::RedeemReset
                && phase.ends_at == Some(sat(2 * DAY))
                && phase.reset_credits
                    == [PhaseCredit {
                        number: 2,
                        count: 1,
                    }]
        }),
        "{phases:#?}"
    );
}

#[test]
fn a_reset_behind_an_exhausted_overall_window_adds_no_burn_time() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![s_reset("gemini", sat(3 * DAY), 0)],
            monthly_overall(0.9, sat(20 * DAY)),
            gemini_pool(0.0, sat(5 * DAY), 7),
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    let burn_only = sat(5 * DAY - DAY / 10);
    assert_eq!(plan.start_by, burn_only, "{plan:#?}");
    assert_eq!(row.start_by, burn_only, "{row:#?}");
    let reset = plan
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::Hold)
        .expect("reset phase");
    assert!(reset.summary.starts_with("Spare reset;"), "{plan:#?}");
    assert_eq!(reset.ends_at, Some(sat(3 * DAY)));
    assert!(reset.reset_credits.is_empty(), "{reset:?}");
    assert_eq!(
        reset.held_reset_credits,
        [PhaseCredit {
            number: 1,
            count: 1
        }]
    );
    let json = serde_json::to_value(jackin_usage::export::SchedulePhaseExport::from(
        reset.clone(),
    ))
    .expect("hold export");
    assert_eq!(json["kind"], "hold");
    assert_eq!(json["ends_at"], sat(3 * DAY).0);
    assert!(json.get("reset_credits").is_none(), "{json}");
    assert!(
        !plan
            .phases
            .iter()
            .any(|phase| phase.summary.contains("then burn again")),
        "{plan:#?}"
    );
}

#[test]
fn a_reset_behind_a_part_used_overall_window_adds_only_the_burn_it_can_use() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![s_reset("gemini", sat(3 * DAY), 0)],
            monthly_overall(0.0, sat(20 * DAY)),
            gemini_pool(0.5, sat(5 * DAY), 7),
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    assert_eq!(plan.start_by, sat(2 * DAY + 12 * HOUR), "{plan:#?}");
    assert_eq!(row.start_by, sat(2 * DAY + 12 * HOUR), "{row:#?}");
    assert!(
        plan.phases
            .iter()
            .any(|phase| phase.summary.starts_with("Claim by ")),
        "{plan:#?}"
    );
}

#[test]
fn the_action_to_follow_is_one_that_can_start_before_the_latest_start() {
    let kimi = s_account(
        1,
        "kimi",
        vec![
            s_reset("weekly", sat(5 * DAY), 0),
            s_balance("booster", "Booster", 10.0, USD, Some(sat(36 * HOUR))),
        ],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(DAY))],
    );
    let view = s_view(vec![s_group(UsageProvider::Kimi, vec![kimi])]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start, StartState::By, "{plan:#?}");
    assert_eq!(plan.start_by, sat(12 * HOUR), "{plan:#?}");
    assert_eq!(plan.available_at, SCHEDULE_NOW, "{plan:#?}");
    let balance = plan
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::SpendBalance)
        .expect("balance phase");
    assert!(
        plan.current_action
            .ends_with(&format!(": {}", balance.summary)),
        "{}",
        plan.current_action
    );
    assert!(
        !plan.current_action.contains("Wait for reset"),
        "{}",
        plan.current_action
    );
}

#[test]
fn a_capped_window_targets_the_burn_between_its_claims_too() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "capped",
            vec![
                s_reset("weekly", sat(DAY), 0),
                s_reset("weekly", sat(DAY + 12 * HOUR), 1),
            ],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(5 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    assert!(
        plan.phases
            .iter()
            .filter(|phase| phase.kind == ScheduleActionKind::Burn)
            .all(|phase| phase
                .target_pct_per_hour
                .is_some_and(|rate| (rate - 200.0 / 36.0).abs() < 0.01)),
        "{plan:#?}"
    );
    assert!((row.required_pct_per_hour.expect("rate") - 200.0 / 36.0).abs() < 0.01);
}

fn capped_gemini_behind(overall_used: f64) -> UsageView {
    s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![s_reset("gemini", sat(3 * DAY), 0)],
            monthly_overall(overall_used, sat(20 * DAY)),
            gemini_pool(1.0, sat(5 * DAY), 7),
        )],
    )])
}

fn every_text(
    plan: &jackin_usage::view::AccountSpendPlan,
    row: &jackin_usage::view::SpendPriorityRow,
) -> Vec<String> {
    plan.phases
        .iter()
        .map(|phase| phase.summary.clone())
        .chain([plan.current_action.clone()])
        .chain(row.steps.iter().map(|step| step.recommendation.clone()))
        .collect()
}

#[test]
fn a_capped_pool_behind_an_exhausted_overall_window_promises_no_burn() {
    let view = capped_gemini_behind(1.0);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    let texts = every_text(plan, row);
    assert!(
        texts.iter().all(|text| !text.contains("then burn")),
        "{texts:#?}"
    );
    assert!(
        plan.phases
            .iter()
            .any(|phase| phase.summary.starts_with("Spare reset;")),
        "{plan:#?}"
    );
    assert!(
        plan.phases
            .iter()
            .all(|phase| phase.target_pct_per_hour.is_none()),
        "{plan:#?}"
    );
    assert!(row.required_pct_per_hour.is_none(), "{row:#?}");
}

#[test]
fn a_capped_pool_behind_a_part_used_overall_window_claims_only_the_burn_it_can_use() {
    let view = capped_gemini_behind(0.9);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    let start_by = sat(3 * DAY);
    assert_eq!(plan.start_by, start_by, "{plan:#?}");
    assert_eq!(row.start_by, start_by, "{row:#?}");
    assert_eq!(
        plan.phases[0].summary, "Claim, then burn gemini weekly (~2h)",
        "{plan:#?}"
    );
    let texts = every_text(plan, row);
    assert!(
        texts.iter().all(|text| !text.contains("~24h")),
        "{texts:#?}"
    );
    assert!(
        !plan
            .phases
            .iter()
            .any(|phase| phase.summary.contains("again after rollover")),
        "{plan:#?}"
    );
    let plan_json = serde_json::to_value(SpendPlanExport::from(plan.clone())).expect("json");
    let row_json = serde_json::to_value(SpendPriorityExport::from(row.clone())).expect("json");
    assert_eq!(plan_json["start_by"], start_by.0);
    assert_eq!(row_json["start_by"], start_by.0);
}

#[test]
fn a_capped_pool_behind_an_untouched_overall_window_keeps_its_full_claim() {
    let view = capped_gemini_behind(0.0);
    let plan = &spend_plan(&view)[0];
    assert_eq!(
        plan.phases[0].summary, "Claim, then burn gemini weekly (~24h)",
        "{plan:#?}"
    );
    assert_eq!(plan.start_by, sat(3 * DAY), "{plan:#?}");
}

#[test]
fn a_capped_pool_that_rolls_over_behind_a_part_used_overall_window_burns_only_what_is_left() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![s_reset("gemini", sat(4 * DAY), 0)],
            monthly_overall(0.9, sat(20 * DAY)),
            gemini_pool(1.0, sat(2 * DAY), 7),
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    let texts = every_text(plan, row);
    assert_eq!(
        plan.phases[0].summary, "Wait for reset, then burn gemini weekly (~2h)",
        "{plan:#?}"
    );
    assert!(
        texts.iter().all(|text| !text.contains("burn again")),
        "{texts:#?}"
    );
    assert!(
        plan.phases
            .iter()
            .any(|phase| phase.summary.starts_with("Spare reset;")),
        "{plan:#?}"
    );
}

fn gemini_behind_a_weekly_that_resets_between(resets: &[i64]) -> UsageView {
    s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            resets
                .iter()
                .enumerate()
                .map(|(index, &at)| s_reset("gemini", sat(at * HOUR), index))
                .collect(),
            s_meter("Weekly", Role::Overall, 0.75, sat(100 * HOUR)),
            gemini_pool(1.0, sat(208 * HOUR), 7),
        )],
    )])
}

#[test]
fn headroom_is_measured_when_each_step_burns_and_a_reset_window_stops_limiting() {
    let view = gemini_behind_a_weekly_that_resets_between(&[19]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    assert_eq!(
        plan.phases[0].summary, "Claim, then burn gemini weekly (~6h)",
        "{plan:#?}"
    );
    let rollover = plan
        .phases
        .iter()
        .find(|phase| phase.summary == "Burn gemini weekly again after rollover")
        .unwrap_or_else(|| panic!("{plan:#?}"));
    assert_eq!(rollover.starts_at, sat(208 * HOUR), "{plan:#?}");
    assert_eq!(plan.start_by, sat(19 * HOUR), "{plan:#?}");
    assert_eq!(row.start_by, plan.start_by, "{row:#?}");

    let later = gemini_behind_a_weekly_that_resets_between(&[19, 150]);
    let plan = &spend_plan(&later)[0];
    let second = plan
        .phases
        .iter()
        .find(|phase| phase.summary.starts_with("Claim by "))
        .unwrap_or_else(|| panic!("{plan:#?}"));
    assert!(second.summary.ends_with("(~24h)"), "{plan:#?}");
    assert!(
        plan.phases
            .iter()
            .all(|phase| !phase.summary.starts_with("Spare reset")),
        "{plan:#?}"
    );
}

fn varied_views() -> Vec<UsageView> {
    let kimi = s_account(
        1,
        "kimi",
        vec![
            s_reset("weekly", sat(5 * DAY), 0),
            s_balance("booster", "Booster", 10.0, USD, Some(sat(36 * HOUR))),
        ],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(DAY))],
    );
    let waiting = s_account(
        2,
        "waiting",
        vec![s_reset("weekly", sat(10 * HOUR), 0)],
        vec![
            s_meter("Session", Role::Overall, 1.0, sat(5 * HOUR)),
            s_meter("Weekly", Role::Overall, 1.0, sat(3 * DAY)),
        ],
    );
    let spare_first = s_account(
        3,
        "spare",
        vec![s_reset("session", sat(DAY), 0)],
        vec![s_meter("Weekly", Role::Overall, 0.0, sat(5 * DAY))],
    );
    vec![
        fleet_view(),
        s_view(vec![
            s_group(UsageProvider::Kimi, vec![kimi]),
            s_group(UsageProvider::Claude, vec![waiting, spare_first]),
        ]),
        kimi_with_booster_at(96, 72),
        kimi_with_booster_at(36, 120),
        capped_gemini_behind(0.0),
        capped_gemini_behind(0.9),
        capped_gemini_behind(1.0),
        gemini_behind_a_weekly_that_resets_between(&[19, 150]),
        two_weekly_credits(DAY, DAY + 6 * HOUR),
        s_view(vec![s_group(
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
        )]),
    ]
}

#[test]
fn the_table_first_line_is_the_step_the_plan_leads_with() {
    for view in varied_views() {
        let plans = spend_plan(&view);
        let rows = spend_priority_rows(&view);
        assert_eq!(plans.len(), rows.len());
        for (plan, row) in plans.iter().zip(&rows) {
            let first = text_after_number(&row.steps[0].recommendation);
            assert_eq!(text_after_number(&row.recommendation), first);
            assert_eq!(plan.phases[0].summary, first, "{plan:#?}");
            if plan.phases[0].kind == ScheduleActionKind::Hold {
                assert_eq!(plan.current_action, first);
            } else {
                assert!(
                    plan.current_action.ends_with(&format!(": {first}")),
                    "{}: {first}",
                    plan.current_action
                );
            }
        }
    }
}

fn kimi_with_booster_at(booster_hours: i64, reset_hours: i64) -> UsageView {
    let kimi = s_account(
        1,
        "kimi",
        vec![
            s_reset("weekly", sat(reset_hours * HOUR), 0),
            s_balance(
                "booster",
                "Booster",
                10.0,
                USD,
                Some(sat(booster_hours * HOUR)),
            ),
        ],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(DAY))],
    );
    s_view(vec![s_group(UsageProvider::Kimi, vec![kimi])])
}

#[test]
fn work_released_before_the_latest_start_leads_ahead_of_a_later_balance() {
    let view = kimi_with_booster_at(96, 72);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    assert_eq!(plan.start_by, sat(DAY), "{plan:#?}");
    assert_eq!(
        plan.phases[0].summary, "Wait for reset, then burn weekly (~24h)",
        "{plan:#?}"
    );
    assert_eq!(
        plan.phases
            .iter()
            .map(|phase| phase.kind)
            .collect::<Vec<_>>(),
        [
            ScheduleActionKind::Burn,
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::SpendBalance
        ],
        "{plan:#?}"
    );
    assert_eq!(
        text_after_number(&row.steps[0].recommendation),
        plan.phases[0].summary
    );
}

#[test]
fn a_balance_due_before_the_work_is_released_still_leads() {
    let view = kimi_with_booster_at(36, 120);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start_by, sat(12 * HOUR), "{plan:#?}");
    assert_eq!(
        plan.phases[0].kind,
        ScheduleActionKind::SpendBalance,
        "{plan:#?}"
    );
}

#[test]
fn claims_before_the_rollover_come_before_the_burn_after_it() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "capped",
            vec![
                s_reset("weekly", sat(2 * DAY), 0),
                s_reset("weekly", sat(2 * DAY + 12 * HOUR), 1),
            ],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(3 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    assert_eq!(plan.start_by, sat(36 * HOUR), "{plan:#?}");
    assert_eq!(
        plan.phases
            .iter()
            .map(|phase| phase.kind)
            .collect::<Vec<_>>(),
        [
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::Burn
        ],
        "{plan:#?}"
    );
    assert_eq!(
        row.steps.iter().map(|step| step.kind).collect::<Vec<_>>(),
        [
            SpendKind::ResetCredit,
            SpendKind::ResetCredit,
            SpendKind::QuotaWindow
        ],
        "{row:#?}"
    );
}

#[test]
fn a_balance_due_before_the_rollover_comes_before_the_burn_after_it() {
    let view = s_view(vec![s_group(
        UsageProvider::Kimi,
        vec![s_account(
            1,
            "kimi",
            vec![
                s_reset("weekly", sat(DAY), 0),
                s_balance("booster", "Booster", 10.0, USD, Some(sat(2 * DAY))),
            ],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(3 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let burn = plan
        .phases
        .iter()
        .position(|phase| phase.kind == ScheduleActionKind::Burn)
        .expect("burn");
    let balance = plan
        .phases
        .iter()
        .position(|phase| phase.kind == ScheduleActionKind::SpendBalance)
        .expect("balance");
    assert!(balance < burn, "{plan:#?}");
}

#[test]
fn credits_that_expire_together_keep_every_number_and_count() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "pair",
            vec![
                s_reset("weekly", sat(2 * DAY), 4),
                s_reset("weekly", sat(2 * DAY), 7),
                Note::Resets(vec![s_credit(
                    "weekly",
                    ResetStatus::Ready,
                    2,
                    sat(2 * DAY),
                    9,
                )]),
            ],
            vec![s_meter("Weekly", Role::Overall, 0.0, sat(5 * DAY))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    let claim = plan
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .expect("claim");
    assert_eq!(
        claim.reset_credits,
        [
            PhaseCredit {
                number: 5,
                count: 1
            },
            PhaseCredit {
                number: 8,
                count: 1
            },
            PhaseCredit {
                number: 10,
                count: 2
            }
        ],
        "{plan:#?}"
    );
    let json = serde_json::to_value(SpendPlanExport::from(plan.clone())).expect("json");
    assert_eq!(
        json["phases"][1]["reset_credits"].as_array().map(Vec::len),
        Some(3)
    );
    assert!(
        row.steps[1].spendable.starts_with("4 ready weekly resets"),
        "{row:#?}"
    );
    assert_eq!(
        text_after_number(&row.steps[1].recommendation),
        claim.summary
    );
}

fn weekly_with_session_reset_due_in(hours: i64) -> UsageView {
    s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "spare",
            vec![s_reset("session", sat(hours * HOUR), 0)],
            vec![s_meter("Weekly", Role::Overall, 0.2, sat(5 * DAY))],
        )],
    )])
}

#[test]
fn a_spare_reset_does_not_set_the_deadline_of_the_row() {
    let view = weekly_with_session_reset_due_in(2);
    let row = &spend_priority_rows(&view)[0];
    assert_eq!(row.deadline_at, sat(5 * DAY), "{row:#?}");
    assert_eq!(row.kind, SpendKind::QuotaWindow);
    assert!(!row.spare, "{row:#?}");
    let json = serde_json::to_value(SpendPriorityExport::from(row.clone())).expect("json");
    assert!(json.get("spare").is_none(), "{json}");
}

#[test]
fn a_claim_that_gates_work_sets_the_deadline_of_the_row() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "claim",
            vec![s_reset("weekly", sat(2 * DAY), 0)],
            vec![s_meter("Weekly", Role::Overall, 0.2, sat(5 * DAY))],
        )],
    )]);
    let row = &spend_priority_rows(&view)[0];
    assert_eq!(row.deadline_at, sat(2 * DAY), "{row:#?}");
    assert!(!row.spare, "{row:#?}");
}

#[test]
fn a_row_of_spare_resets_only_starts_by_its_earliest_deadline() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "spare-only",
            vec![
                s_reset("session", sat(5 * HOUR), 0),
                s_reset("session", sat(2 * HOUR), 1),
            ],
            Vec::new(),
        )],
    )]);
    let row = &spend_priority_rows(&view)[0];
    assert!(row.spare, "{row:#?}");
    assert_eq!(row.start_by, sat(2 * HOUR), "{row:#?}");
}

#[test]
fn a_row_of_spare_resets_only_says_so_in_the_export() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "spare-only",
            vec![s_reset("session", sat(2 * HOUR), 0)],
            Vec::new(),
        )],
    )]);
    let row = &spend_priority_rows(&view)[0];
    assert!(row.spare, "{row:#?}");
    let json = serde_json::to_value(SpendPriorityExport::from(row.clone())).expect("json");
    assert_eq!(json["spare"], true);
}

fn plan_kinds(plan: &jackin_usage::view::AccountSpendPlan) -> Vec<ScheduleActionKind> {
    plan.phases.iter().map(|phase| phase.kind).collect()
}

#[test]
fn a_balance_due_before_a_claim_is_spent_before_the_claim_burns() {
    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![s_account(
            1,
            "ordered",
            vec![
                Note::Resets(vec![s_credit(
                    "weekly",
                    ResetStatus::Ready,
                    2,
                    sat(100 * HOUR),
                    0,
                )]),
                s_balance("pack/booster", "Booster", 50.0, USD, Some(sat(96 * HOUR))),
            ],
            vec![s_meter("Weekly", Role::Overall, 0.5, sat(78 * HOUR))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(
        plan_kinds(plan),
        [
            ScheduleActionKind::Burn,
            ScheduleActionKind::SpendBalance,
            ScheduleActionKind::RedeemReset
        ],
        "{plan:#?}"
    );
}

#[test]
fn a_balance_due_before_the_next_rollover_is_spent_before_the_burn_after_this_one() {
    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![s_account(
            1,
            "capped",
            vec![
                s_reset("weekly", sat(30 * HOUR), 0),
                s_balance("pack/booster", "Booster", 50.0, USD, Some(sat(89 * HOUR))),
            ],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(53 * HOUR))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(
        plan_kinds(plan),
        [
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::SpendBalance,
            ScheduleActionKind::Burn
        ],
        "{plan:#?}"
    );
}

#[test]
fn a_claim_chain_that_crosses_the_rollover_makes_room_for_the_refilled_window() {
    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![s_account(
            1,
            "straddle",
            vec![Note::Resets(vec![s_credit(
                "weekly",
                ResetStatus::Ready,
                2,
                sat(60 * HOUR),
                0,
            )])],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(22 * HOUR))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(plan.start_by, sat(22 * HOUR - 1), "{plan:#?}");
}

fn exhausted_overall_with(resets: Vec<Note>) -> UsageView {
    s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            resets,
            monthly_overall(1.0, sat(20 * DAY)),
            gemini_pool(0.0, sat(5 * DAY), 7),
        )],
    )])
}

fn phase_summaries(plan: &jackin_usage::view::AccountSpendPlan) -> Vec<&str> {
    plan.phases
        .iter()
        .map(|phase| phase.summary.as_str())
        .collect()
}

#[test]
fn a_scoped_claim_waits_for_the_claim_that_lifts_the_overall_cap() {
    let view = exhausted_overall_with(vec![
        s_reset("gemini", sat(2 * DAY), 0),
        s_reset("full", sat(3 * DAY), 1),
    ]);
    let plan = &spend_plan(&view)[0];
    let table = &spend_priority_rows(&view)[0];
    let phases = phase_summaries(plan);
    assert!(
        phases[0].starts_with("Claim by") && phases[0].ends_with("to lift the cap"),
        "{phases:#?}"
    );
    assert!(phases[1].starts_with("Then burn"), "{phases:#?}");
    assert!(phases[2].starts_with("Claim by"), "{phases:#?}");
    assert_eq!(
        plan.phases[0].reset_credits,
        [PhaseCredit {
            number: 2,
            count: 1
        }]
    );
    assert_eq!(
        plan.phases[2].reset_credits,
        [PhaseCredit {
            number: 1,
            count: 1
        }]
    );
    assert!(
        plan.current_action.ends_with(phases[0]),
        "{}",
        plan.current_action
    );
    assert_eq!(table.steps.len(), 3, "{table:#?}");
}

#[test]
fn several_clearing_credits_count_the_burn_between_them() {
    let view = exhausted_overall_with(vec![Note::Resets(vec![s_credit(
        "full",
        ResetStatus::Ready,
        2,
        sat(3 * DAY),
        0,
    )])]);
    let plan = &spend_plan(&view)[0];
    let phases = phase_summaries(plan);
    assert!(phases[0].ends_with("to lift the cap"), "{phases:#?}");
    assert_eq!(
        plan.phases[0].reset_credits,
        [PhaseCredit {
            number: 1,
            count: 1
        }]
    );
    assert_eq!(
        plan.phases[2].reset_credits,
        [PhaseCredit {
            number: 1,
            count: 1
        }]
    );
    assert_eq!(plan.start_by, sat(2 * DAY), "{plan:#?}");
}

fn blocked_by_a_weekly_that_resets_in(hours: i64) -> UsageView {
    s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![s_reset("gemini", sat(3 * DAY), 0)],
            s_meter("Weekly", Role::Overall, 1.0, sat(hours * HOUR)),
            gemini_pool(1.0, sat(20 * DAY), 30),
        )],
    )])
}

#[test]
fn a_claim_that_waits_for_its_blocker_is_mandatory_and_sets_the_deadline() {
    let view = blocked_by_a_weekly_that_resets_in(24);
    let row = &spend_priority_rows(&view)[0];
    assert!(
        row.steps[0]
            .recommendation
            .starts_with("Claim after Weekly resets")
    );
    assert!(!row.spare, "{row:#?}");
    assert_eq!(row.deadline_at, sat(3 * DAY), "{row:#?}");
    assert_eq!(row.available_at, sat(DAY), "{row:#?}");
    assert_eq!(row.start, StartState::From, "{row:#?}");
    let json = serde_json::to_value(SpendPriorityExport::from(row.clone())).expect("json");
    assert!(json.get("spare").is_none(), "{json}");
}

#[test]
fn a_claim_that_stays_blocked_until_after_it_expires_is_spare() {
    let view = blocked_by_a_weekly_that_resets_in(4 * 24);
    let row = &spend_priority_rows(&view)[0];
    assert!(
        row.steps[0].recommendation.starts_with("Spare reset;"),
        "{row:#?}"
    );
    assert!(row.spare, "{row:#?}");
    let json = serde_json::to_value(SpendPriorityExport::from(row.clone())).expect("json");
    assert_eq!(json["spare"], true);
}

#[test]
fn a_balance_waits_for_a_burn_that_is_released_later_and_due_sooner() {
    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![covered(
            1,
            vec![
                s_reset("gemini", sat(40 * HOUR), 0),
                s_balance("pack/booster", "Booster", 50.0, USD, Some(sat(96 * HOUR))),
            ],
            monthly_overall(1.0, sat(12 * HOUR)),
            gemini_pool(0.0, sat(120 * HOUR), 7),
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(
        plan_kinds(plan),
        [
            ScheduleActionKind::Burn,
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::SpendBalance
        ],
        "{plan:#?}"
    );
    assert_eq!(plan.start_by, sat(16 * HOUR), "{plan:#?}");
}

#[test]
fn a_balance_that_fits_before_a_claim_due_sooner_is_spent_first_and_the_start_moves_later() {
    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![s_account(
            1,
            "capped",
            vec![
                s_reset("weekly", sat(44 * HOUR), 0),
                s_balance("pack/booster", "Booster", 50.0, USD, Some(sat(57 * HOUR))),
            ],
            vec![s_meter("Weekly", Role::Overall, 1.0, sat(200 * HOUR))],
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    assert_eq!(
        plan_kinds(plan),
        [
            ScheduleActionKind::SpendBalance,
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::Burn
        ],
        "{plan:#?}"
    );
    assert_eq!(plan.start_by, sat(20 * HOUR), "{plan:#?}");
}

#[test]
fn a_claim_that_waits_for_the_clearing_claim_leaves_the_initial_burn_to_its_own_deadline() {
    let view = exhausted_overall_with(vec![
        s_reset("gemini", sat(2 * DAY), 0),
        s_reset("full", sat(3 * DAY), 1),
    ]);
    let plan = &spend_plan(&view)[0];
    let rate = plan
        .phases
        .iter()
        .filter_map(|phase| phase.target_pct_per_hour)
        .fold(0.0, f64::max);
    assert!((rate - 100.0 / 48.0).abs() < 0.01, "{rate} {plan:#?}");
}

#[test]
fn claims_enter_the_pace_in_expiry_order_when_the_clearing_bucket_has_a_remainder() {
    let view = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![covered(
            1,
            vec![Note::Resets(vec![
                s_credit("full", ResetStatus::Ready, 2, sat(72 * HOUR), 0),
                s_credit("gemini", ResetStatus::Ready, 1, sat(130 * HOUR), 1),
            ])],
            monthly_overall(1.0, sat(20 * DAY)),
            gemini_pool(0.0, sat(120 * HOUR), 7),
        )],
    )]);
    let plan = &spend_plan(&view)[0];
    let row = &spend_priority_rows(&view)[0];
    let rate = plan
        .phases
        .iter()
        .filter_map(|phase| phase.target_pct_per_hour)
        .fold(0.0, f64::max);
    assert!((rate - 100.0 / 72.0).abs() < 0.01, "{rate} {plan:#?}");
    let table = row.required_pct_per_hour.unwrap_or_default();
    assert!((table - rate).abs() < 0.01, "{table} {rate}");
}
