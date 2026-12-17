// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::Timestamp;
use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::view::{
    AccountQuota, AccountSpendPlan, Ctx, Currency, Meter, MeterTree, Note, ProviderGroup,
    ResetCredit, ResetStatus, Role, ScheduleActionKind, SchedulePhase, SpendRoute, Unit, UsageView,
    UsedFraction, render, spend_plan, spend_plan_lines, spend_priority_rows,
};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome};
use uuid::Uuid;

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

fn assert_opt_close(actual: Option<f64>, expected: Option<f64>) {
    match (actual, expected) {
        (Some(got), Some(want)) => {
            assert!((got - want).abs() < 1e-6, "expected {want}, got {got}");
        }
        _ => assert!(
            actual.is_none() && expected.is_none(),
            "expected {expected:?}, got {actual:?}"
        ),
    }
}

fn assert_phase(phase: &SchedulePhase, expected: &SchedulePhase) {
    assert_eq!(phase.kind, expected.kind);
    assert_eq!(phase.starts_at, expected.starts_at);
    assert_eq!(phase.ends_at, expected.ends_at);
    assert_opt_close(phase.target_pct_per_hour, expected.target_pct_per_hour);
    assert_eq!(phase.reset_number, expected.reset_number);
    assert_eq!(phase.summary, expected.summary);
}

fn phase(
    kind: ScheduleActionKind,
    starts_at: Timestamp,
    ends_at: Option<Timestamp>,
    target_pct_per_hour: Option<f64>,
    reset_number: Option<usize>,
    summary: &str,
) -> SchedulePhase {
    SchedulePhase {
        kind,
        starts_at,
        ends_at,
        target_pct_per_hour,
        reset_number,
        summary: summary.to_owned(),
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

#[test]
fn spend_plan_builds_owner_time_ordered_schedules_and_excludes_non_expiring() {
    let view = fleet_view();
    let plans = spend_plan(&view);

    let ordered: Vec<_> = plans
        .iter()
        .map(|plan| {
            (
                plan.rank,
                plan.account
                    .strip_prefix("no email · ")
                    .unwrap_or(&plan.account),
                plan.route,
            )
        })
        .collect();
    assert_eq!(
        ordered,
        [
            (1, "alexey@", SpendRoute::RunningClient),
            (1, "alexey3", SpendRoute::RunningClient),
            (1, "alexey3", SpendRoute::ApiKey),
            (1, "alexey2", SpendRoute::RunningClient),
            (2, "no email", SpendRoute::RunningClient),
            (3, "ali-org", SpendRoute::ApiKey),
            (3, "alexey-org", SpendRoute::ApiKey),
            (4, "codex", SpendRoute::RunningClient),
            (5, "buffer", SpendRoute::RunningClient),
        ]
    );
    assert!(plans.iter().all(|plan| plan.account != "credits-only"));
    assert_eq!(plans[1].account_id, Uuid::from_u128(2));
    assert_eq!(plans[2].account_id, Uuid::from_u128(2));
    assert_eq!(plans[3].account_id, Uuid::from_u128(3));
    assert_fleet_phases(&plans);
}

fn assert_fleet_phases(plans: &[AccountSpendPlan]) {
    assert_eq!(
        plans[0].current_action,
        "Burn weekly to cap at ~40.0%/h before Today 10:30, redeem reset #1, then burn"
    );
    let expected_p0 = [
        phase(
            ScheduleActionKind::Burn,
            SCHEDULE_NOW,
            Some(sat(2 * HOUR)),
            Some(40.0),
            None,
            "Burn weekly to cap at ~40.0%/h before Today 10:30",
        ),
        phase(
            ScheduleActionKind::RedeemReset,
            SCHEDULE_NOW,
            Some(sat(2 * HOUR)),
            None,
            Some(1),
            "Redeem reset #1 before Today 10:30",
        ),
        phase(
            ScheduleActionKind::Burn,
            SCHEDULE_NOW,
            Some(sat(10 * HOUR)),
            None,
            None,
            "Burn fresh weekly window",
        ),
    ];
    assert_eq!(plans[0].phases.len(), expected_p0.len());
    for (got, want) in plans[0].phases.iter().zip(&expected_p0) {
        assert_phase(got, want);
    }

    assert_eq!(
        plans[1].current_action,
        "Burn weekly now at ~8.0%/h until Today 14:30"
    );
    assert_eq!(plans[1].phases.len(), 1);
    assert_phase(
        &plans[1].phases[0],
        &phase(
            ScheduleActionKind::Burn,
            SCHEDULE_NOW,
            Some(sat(6 * HOUR)),
            Some(8.0),
            None,
            "Burn weekly at ~8.0%/h until Today 14:30",
        ),
    );
    assert_fleet_later_phases(plans);
}

fn assert_fleet_later_phases(plans: &[AccountSpendPlan]) {
    assert_eq!(
        plans[7].current_action,
        "Wait until Fri 08:30 for weekly reset, then burn at ~1.0%/h & redeem reset #1 before Tue 08:30"
    );
    let expected_p4 = [
        phase(
            ScheduleActionKind::Wait,
            SCHEDULE_NOW,
            Some(sat(DAY)),
            None,
            None,
            "Wait until Fri 08:30 for weekly reset",
        ),
        phase(
            ScheduleActionKind::Burn,
            sat(DAY),
            Some(sat(5 * DAY)),
            Some(1.04),
            None,
            "Burn weekly to cap at ~1.0%/h before Tue 08:30",
        ),
        phase(
            ScheduleActionKind::RedeemReset,
            sat(DAY),
            Some(sat(5 * DAY)),
            None,
            Some(1),
            "Redeem reset #1 at cap before Tue 08:30",
        ),
        phase(
            ScheduleActionKind::Burn,
            sat(DAY),
            None,
            None,
            None,
            "Burn fresh weekly window",
        ),
    ];
    assert_eq!(plans[7].phases.len(), expected_p4.len());
    for (got, want) in plans[7].phases.iter().zip(&expected_p4) {
        assert_phase(got, want);
    }

    assert_eq!(
        plans[8].current_action,
        "Hold reset #1 until cap; redeem before 20 Dec"
    );
    assert_eq!(plans[8].phases.len(), 1);
    assert_phase(
        &plans[8].phases[0],
        &phase(
            ScheduleActionKind::RedeemReset,
            SCHEDULE_NOW,
            Some(sat(10 * DAY)),
            None,
            Some(1),
            "Hold reset #1 until cap; redeem before 20 Dec",
        ),
    );

    assert_eq!(
        plans[2].current_action,
        "Route API key traffic to spend 50 USD · Prepaid before Today 20:30"
    );
    assert_eq!(plans[2].phases.len(), 1);
    assert_phase(
        &plans[2].phases[0],
        &phase(
            ScheduleActionKind::SpendBalance,
            SCHEDULE_NOW,
            Some(sat(12 * HOUR)),
            None,
            None,
            "Route API key traffic to spend 50 USD · Prepaid before Today 20:30",
        ),
    );
}

fn find_plan<'a>(
    plans: &'a [AccountSpendPlan],
    account_name: &str,
) -> super::Result<&'a AccountSpendPlan> {
    plans
        .iter()
        .find(|plan| {
            plan.account
                .strip_prefix("no email · ")
                .unwrap_or(&plan.account)
                == account_name
        })
        .ok_or_else(|| format!("missing account spend plan: {account_name}").into())
}

fn edge_cases_view() -> UsageView {
    let b2_now = s_account(
        10,
        "b2-now",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Queued, 1, sat(DAY), 0),
            s_credit("weekly", ResetStatus::Queued, 1, sat(DAY), 1),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * DAY), 2),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * DAY), 3),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(5 * DAY))],
    );
    let b2_wait = s_account(
        11,
        "b2-wait",
        vec![s_reset("weekly", sat(2 * DAY), 0)],
        vec![
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(12 * HOUR))
            },
            s_meter("Weekly", Role::Overall, 1.0, sat(5 * DAY)),
        ],
    );
    let cleared = s_account(
        12,
        "cleared",
        vec![s_reset("full", sat(HOUR), 0)],
        vec![
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(5 * HOUR))
            },
            s_meter("Weekly", Role::Overall, 0.30, sat(3 * HOUR)),
        ],
    );
    let near_reset = s_account(
        13,
        "near-reset",
        vec![s_reset("weekly", sat(2 * DAY), 0)],
        Vec::new(),
    );
    let buffer_paired = s_account(
        14,
        "buffer-paired",
        vec![s_reset("weekly", sat(10 * DAY), 0)],
        vec![s_meter("Weekly", Role::Overall, 0.20, sat(2 * DAY))],
    );
    let kimi_multi = s_account(
        15,
        "kimi-multi",
        vec![s_balance("booster", "Booster", 200.0, USD, Some(sat(DAY)))],
        vec![s_meter("Weekly", Role::Overall, 0.20, sat(4 * DAY))],
    );
    let mut ag_multi = s_account(16, "ag-multi", Vec::new(), Vec::new());
    ag_multi.meter_trees = vec![
        MeterTree {
            root: Meter {
                key: "gemini-weekly".to_owned(),
                ..s_meter("Weekly", Role::Scoped, 0.20, sat(3 * DAY))
            },
            children: Vec::new(),
        },
        MeterTree {
            root: Meter {
                key: "3p-weekly".to_owned(),
                ..s_meter("Claude Weekly", Role::Scoped, 0.65, sat(2 * DAY))
            },
            children: Vec::new(),
        },
    ];
    let gcp_browser = s_account(
        17,
        "gcp-trial",
        vec![s_balance("trial", "Trial", 300.0, USD, Some(sat(4 * DAY)))],
        Vec::new(),
    );
    let mut stale_fail = s_account(
        18,
        "stale-fail",
        vec![s_balance(
            "prepaid",
            "Prepaid",
            40.0,
            USD,
            Some(sat(2 * DAY)),
        )],
        vec![s_meter("Weekly", Role::Overall, 0.10, sat(DAY))],
    );
    stale_fail.acquisition = AcquisitionMode::BrowserCapture;
    stale_fail.outcome = LastOutcome::Failed {
        kind: FailureKind::Authentication,
        message: "Sign in again".to_owned(),
        retry_at: None,
        failed_at: Some(SCHEDULE_NOW.0 - 60),
    };

    s_view(vec![
        s_group(
            UsageProvider::Claude,
            vec![b2_now, near_reset, buffer_paired],
        ),
        s_group(UsageProvider::ChatGpt, vec![b2_wait, cleared]),
        s_group(UsageProvider::Kimi, vec![kimi_multi]),
        s_group(UsageProvider::Antigravity, vec![ag_multi]),
        s_group(UsageProvider::GoogleCloudBilling, vec![gcp_browser]),
        s_group(UsageProvider::OpenAiPlatform, vec![stale_fail]),
    ])
}

#[test]
fn spend_plan_covers_branch2_blocker_cleared_buffer_multistep_stale_and_reset_numbers()
-> super::Result<()> {
    let plans = spend_plan(&edge_cases_view());
    assert_edge_case_branches(&plans)?;
    assert_multistep_stale_and_empty(&plans)
}

fn assert_edge_case_branches(plans: &[AccountSpendPlan]) -> super::Result<()> {
    let p_b2_now = find_plan(plans, "b2-now")?;
    assert_eq!(p_b2_now.phases.len(), 4);
    assert_phase(
        &p_b2_now.phases[0],
        &phase(
            ScheduleActionKind::RedeemReset,
            SCHEDULE_NOW,
            Some(sat(2 * DAY)),
            None,
            Some(3),
            "Redeem reset #3 before Sat 08:30",
        ),
    );
    assert_phase(
        &p_b2_now.phases[1],
        &phase(
            ScheduleActionKind::Burn,
            SCHEDULE_NOW,
            Some(sat(2 * DAY)),
            Some(2.08),
            None,
            "Burn weekly to cap at ~2.1%/h before Sat 08:30",
        ),
    );
    assert_phase(
        &p_b2_now.phases[2],
        &phase(
            ScheduleActionKind::RedeemReset,
            SCHEDULE_NOW,
            Some(sat(2 * DAY)),
            None,
            Some(4),
            "Redeem reset #4 before Sat 08:30",
        ),
    );
    assert_phase(
        &p_b2_now.phases[3],
        &phase(
            ScheduleActionKind::Burn,
            SCHEDULE_NOW,
            Some(sat(5 * DAY)),
            Some(1.67),
            None,
            "Burn weekly at ~1.7%/h until Tue 08:30",
        ),
    );

    let p_b2_wait = find_plan(plans, "b2-wait")?;
    assert_eq!(p_b2_wait.phases.len(), 3);
    assert_phase(
        &p_b2_wait.phases[0],
        &phase(
            ScheduleActionKind::Wait,
            SCHEDULE_NOW,
            Some(sat(12 * HOUR)),
            None,
            None,
            "Wait until Today 20:30 for reset",
        ),
    );
    assert_phase(
        &p_b2_wait.phases[1],
        &phase(
            ScheduleActionKind::RedeemReset,
            sat(12 * HOUR),
            Some(sat(2 * DAY)),
            None,
            Some(1),
            "Redeem reset #1 before Sat 08:30",
        ),
    );
    assert_phase(
        &p_b2_wait.phases[2],
        &phase(
            ScheduleActionKind::Burn,
            sat(12 * HOUR),
            Some(sat(5 * DAY)),
            Some(0.93),
            None,
            "Burn weekly at ~0.9%/h until Tue 08:30",
        ),
    );

    let p_cleared = find_plan(plans, "cleared")?;
    assert_eq!(p_cleared.phases.len(), 2);
    assert_phase(
        &p_cleared.phases[0],
        &phase(
            ScheduleActionKind::RedeemReset,
            SCHEDULE_NOW,
            Some(sat(HOUR)),
            None,
            Some(1),
            "Redeem reset #1 before Today 09:30",
        ),
    );
    assert_phase(
        &p_cleared.phases[1],
        &phase(
            ScheduleActionKind::Burn,
            SCHEDULE_NOW,
            Some(sat(3 * HOUR)),
            Some(33.33),
            None,
            "Burn weekly at ~33.3%/h until Today 11:30",
        ),
    );

    let p_near = find_plan(plans, "near-reset")?;
    assert_eq!(p_near.phases.len(), 1);
    assert_phase(
        &p_near.phases[0],
        &phase(
            ScheduleActionKind::RedeemReset,
            SCHEDULE_NOW,
            Some(sat(2 * DAY)),
            None,
            Some(1),
            "Redeem reset #1 before Sat 08:30",
        ),
    );
    Ok(())
}

fn assert_multistep_stale_and_empty(plans: &[AccountSpendPlan]) -> super::Result<()> {
    let p_buf = find_plan(plans, "buffer-paired")?;
    assert_eq!(p_buf.phases.len(), 2);
    assert_eq!(p_buf.phases[0].kind, ScheduleActionKind::Burn);
    assert_phase(
        &p_buf.phases[1],
        &phase(
            ScheduleActionKind::RedeemReset,
            SCHEDULE_NOW,
            Some(sat(10 * DAY)),
            None,
            Some(1),
            "Hold reset #1 until cap; redeem before 20 Dec",
        ),
    );

    let p_kimi = find_plan(plans, "kimi-multi")?;
    assert_eq!(
        p_kimi.phases.iter().map(|p| p.kind).collect::<Vec<_>>(),
        [ScheduleActionKind::SpendBalance, ScheduleActionKind::Burn]
    );
    let ag_plans: Vec<_> = plans
        .iter()
        .filter(|plan| {
            plan.account
                .strip_prefix("no email · ")
                .unwrap_or(&plan.account)
                == "ag-multi"
        })
        .collect();
    assert_eq!(ag_plans.len(), 2);
    assert_eq!(
        ag_plans[0]
            .phases
            .iter()
            .map(|p| p.kind)
            .collect::<Vec<_>>(),
        [ScheduleActionKind::Burn]
    );
    assert!(
        ag_plans[0].phases[0].summary.contains("claude weekly"),
        "{}",
        ag_plans[0].phases[0].summary
    );
    assert_eq!(
        ag_plans[1]
            .phases
            .iter()
            .map(|p| p.kind)
            .collect::<Vec<_>>(),
        [ScheduleActionKind::Burn]
    );
    assert!(ag_plans[1].phases[0].summary.contains("weekly"));

    let p_gcp = find_plan(plans, "gcp-trial")?;
    assert_eq!(p_gcp.route, SpendRoute::Browser);
    assert_eq!(
        p_gcp.current_action,
        "Route browser usage to spend 300 USD · Trial before Mon 08:30"
    );

    let p_stale = find_plan(plans, "stale-fail")?;
    assert_eq!(p_stale.phases.len(), 1);
    assert_eq!(p_stale.phases[0].kind, ScheduleActionKind::SpendBalance);
    assert!(
        p_stale.current_action.ends_with(" (stale)"),
        "{}",
        p_stale.current_action
    );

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
    Ok(())
}

#[test]
fn spend_plan_matches_the_spend_first_table_in_order_and_start() {
    let view = fleet_view();
    let plans = spend_plan(&view);
    let rows = spend_priority_rows(&view);
    assert_eq!(plans.len(), rows.len());
    for (plan, row) in plans.iter().zip(&rows) {
        assert_eq!(plan.rank, row.rank);
        assert_eq!(plan.account_id, row.account_id);
        assert_eq!(plan.route, row.route);
        assert_eq!(plan.start, row.start);
        assert_eq!(plan.start_by, row.start_by);
        assert_eq!(plan.available_at, row.available_at);
    }

    let text = render::plain(&spend_plan_lines(&view, &Ctx::new(160)));
    let headers: Vec<&str> = text
        .lines()
        .filter(|line| line.trim_start().starts_with('#'))
        .collect();
    assert_eq!(headers.len(), rows.len());
    for (header, plan) in headers.iter().zip(&plans) {
        assert!(
            header.trim_start().starts_with(&format!("#{} ", plan.rank)),
            "{header}"
        );
    }
    assert!(!text.contains("Running clients"));
    assert!(!text.contains("Other clients"));
}

#[test]
fn spend_plan_lines_formats_sections_and_respects_column_widths() {
    let running_only = s_view(vec![s_group(
        UsageProvider::Claude,
        vec![s_account(
            1,
            "work",
            Vec::new(),
            vec![s_meter("Weekly", Role::Overall, 0.50, sat(6 * HOUR))],
        )],
    )]);
    let other_only = s_view(vec![
        s_group(
            UsageProvider::OpenAiPlatform,
            vec![s_account(
                2,
                "api-acct",
                vec![s_balance(
                    "prepaid",
                    "Prepaid",
                    100.0,
                    USD,
                    Some(sat(2 * DAY)),
                )],
                Vec::new(),
            )],
        ),
        s_group(
            UsageProvider::GoogleCloudBilling,
            vec![s_account(
                3,
                "gcp-acct",
                vec![s_balance("trial", "Trial", 200.0, USD, Some(sat(3 * DAY)))],
                Vec::new(),
            )],
        ),
    ]);
    let both = s_view(vec![
        s_group(
            UsageProvider::Claude,
            vec![s_account(
                1,
                "very-long-running-account-name-for-narrow-width-testing",
                vec![s_reset("weekly", sat(10 * DAY), 0)],
                vec![s_meter("Weekly", Role::Overall, 0.50, sat(2 * DAY))],
            )],
        ),
        s_group(
            UsageProvider::OpenAiPlatform,
            vec![s_account(
                2,
                "api-acct",
                vec![s_balance(
                    "prepaid",
                    "Prepaid",
                    100.0,
                    USD,
                    Some(sat(2 * DAY)),
                )],
                Vec::new(),
            )],
        ),
        s_group(
            UsageProvider::GoogleCloudBilling,
            vec![s_account(
                3,
                "gcp-acct",
                vec![s_balance("trial", "Trial", 200.0, USD, Some(sat(3 * DAY)))],
                Vec::new(),
            )],
        ),
    ]);

    let running_text = render::plain(&spend_plan_lines(&running_only, &Ctx::new(100)));
    assert!(running_text.contains("Spend when"));
    assert!(!running_text.contains("Running clients"));
    assert!(!running_text.contains("Other clients"));
    assert!(!running_text.contains("[API key]"));
    assert!(!running_text.contains("[Browser]"));

    let other_text = render::plain(&spend_plan_lines(&other_only, &Ctx::new(100)));
    assert!(other_text.contains("Spend when"));
    assert!(!other_text.contains("Running clients"));
    assert!(!other_text.contains("Other clients"));
    assert!(other_text.contains("[API key]"));
    assert!(other_text.contains("[Browser]"));

    let both_text = render::plain(&spend_plan_lines(&both, &Ctx::new(120)));
    assert!(!both_text.contains("Running clients"));
    assert!(!both_text.contains("Other clients"));
    assert!(both_text.contains("Now: "));
    assert!(both_text.contains("1. "));
    assert!(both_text.contains("2. "));
    for header in both_text
        .lines()
        .filter(|line| line.trim_start().starts_with('#'))
    {
        assert!(
            header.contains("· now") || header.contains("· by ") || header.contains("· from "),
            "start missing from {header}"
        );
        if header.contains("Claude") {
            assert!(!header.contains("[API key]") && !header.contains("[Browser]"));
        } else if header.contains("OpenAI API") {
            assert!(header.contains("[API key]"));
        } else if header.contains("Google Cloud") {
            assert!(header.contains("[Browser]"));
        } else {
            panic!("unexpected header: {header}");
        }
    }

    for width in [20_u16, 40, 60, 80, 100, 120] {
        let ctx = Ctx::new(width);
        let lines = spend_plan_lines(&both, &ctx);
        assert!(
            lines.iter().all(|line| line.width() <= ctx.columns()),
            "width {width} (clamped {}) exceeded",
            ctx.columns()
        );
    }
}

fn mixed_capped_and_active_view() -> UsageView {
    let mut ag_mixed = s_account(
        20,
        "ag-mixed",
        vec![s_reset("gemini", sat(10 * DAY), 0)],
        Vec::new(),
    );
    ag_mixed.meter_trees = vec![
        MeterTree {
            root: Meter {
                key: "gemini-weekly".to_owned(),
                ..s_meter("Weekly", Role::Scoped, 1.0, sat(DAY))
            },
            children: Vec::new(),
        },
        MeterTree {
            root: Meter {
                key: "3p-weekly".to_owned(),
                ..s_meter("Claude Weekly", Role::Scoped, 0.20, sat(2 * DAY))
            },
            children: Vec::new(),
        },
    ];

    let cg_capped_booster = s_account(
        21,
        "cg-capped-booster",
        vec![
            s_reset("weekly", sat(5 * DAY), 0),
            s_balance("booster", "Booster", 100.0, USD, Some(sat(3 * DAY))),
        ],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(DAY))],
    );

    let cg_two_resets = s_account(
        22,
        "cg-two-resets",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(4 * DAY + 12 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(5 * DAY), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(4 * DAY))],
    );

    let cg_colliding = s_account(
        23,
        "cg-colliding",
        vec![
            Note::Resets(vec![
                s_credit("weekly", ResetStatus::Ready, 1, sat(DAY), 0),
                s_credit("weekly", ResetStatus::Ready, 1, sat(3 * DAY), 1),
            ]),
            s_balance("booster", "Booster", 100.0, USD, Some(sat(2 * DAY))),
        ],
        vec![s_meter("Weekly", Role::Overall, 0.59, sat(3 * DAY))],
    );

    s_view(vec![
        s_group(UsageProvider::Antigravity, vec![ag_mixed]),
        s_group(
            UsageProvider::ChatGpt,
            vec![cg_capped_booster, cg_two_resets, cg_colliding],
        ),
    ])
}

#[test]
fn spend_plan_orders_mixed_capped_and_active_pools_chronologically() -> super::Result<()> {
    let plans = spend_plan(&mixed_capped_and_active_view());

    let ag_plans: Vec<_> = plans
        .iter()
        .filter(|plan| {
            plan.account
                .strip_prefix("no email · ")
                .unwrap_or(&plan.account)
                == "ag-mixed"
        })
        .collect();
    assert_eq!(ag_plans.len(), 2);
    let p_ag = ag_plans[0];
    assert!(
        p_ag.current_action.starts_with("Burn claude weekly"),
        "{}",
        p_ag.current_action
    );
    assert!(!p_ag.current_action.starts_with("Wait until"));
    assert_eq!(p_ag.phases.len(), 1);
    assert_eq!(p_ag.phases[0].kind, ScheduleActionKind::Burn);
    assert_eq!(p_ag.phases[0].starts_at, SCHEDULE_NOW);
    assert_eq!(p_ag.phases[0].ends_at, Some(sat(2 * DAY)));
    assert_opt_close(p_ag.phases[0].target_pct_per_hour, Some(1.67));
    assert!(
        p_ag.phases[0].summary.contains("claude weekly"),
        "{}",
        p_ag.phases[0].summary
    );
    let p_ag_wait = ag_plans[1];
    assert!(p_ag_wait.current_action.starts_with("Wait until"));
    let ag_wait_starts: Vec<_> = p_ag_wait
        .phases
        .iter()
        .map(|phase| phase.starts_at)
        .collect();
    assert_eq!(ag_wait_starts, [SCHEDULE_NOW, sat(DAY), sat(DAY)]);
    assert_eq!(p_ag_wait.phases[1].kind, ScheduleActionKind::RedeemReset);
    assert_eq!(
        p_ag_wait.phases[1].summary,
        "Hold reset #1 until cap; redeem before 20 Dec"
    );
    assert_eq!(p_ag_wait.phases[0].kind, ScheduleActionKind::Wait);
    assert_eq!(p_ag_wait.phases[0].starts_at, SCHEDULE_NOW);
    assert_eq!(p_ag_wait.phases[0].ends_at, Some(sat(DAY)));

    let p_booster = find_plan(&plans, "cg-capped-booster")?;
    assert!(
        p_booster.current_action.starts_with("Spend "),
        "{}",
        p_booster.current_action
    );
    assert!(!p_booster.current_action.starts_with("Wait until"));
    assert_eq!(p_booster.phases[0].kind, ScheduleActionKind::SpendBalance);
    assert_eq!(p_booster.phases[0].starts_at, SCHEDULE_NOW);
    assert_eq!(p_booster.phases[0].ends_at, Some(sat(3 * DAY)));
    assert_eq!(p_booster.phases[1].kind, ScheduleActionKind::Wait);
    assert_eq!(p_booster.phases[1].starts_at, SCHEDULE_NOW);
    assert_eq!(p_booster.phases[1].ends_at, Some(sat(DAY)));

    let p_two = find_plan(&plans, "cg-two-resets")?;
    assert!(
        p_two.current_action.starts_with("Wait until "),
        "{}",
        p_two.current_action
    );
    let redeems: Vec<_> = p_two
        .phases
        .iter()
        .filter(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .collect();
    assert_eq!(redeems.len(), 2);
    assert_eq!(redeems[0].starts_at, sat(4 * DAY));
    assert_eq!(redeems[0].reset_number, Some(1));
    assert_eq!(redeems[1].starts_at, sat(4 * DAY));
    assert_eq!(redeems[1].reset_number, Some(2));
    assert!(redeems.iter().all(|phase| phase.starts_at != SCHEDULE_NOW));

    let p_colliding = find_plan(&plans, "cg-colliding")?;
    assert_eq!(
        p_colliding
            .phases
            .iter()
            .map(|phase| phase.kind)
            .collect::<Vec<_>>(),
        [
            ScheduleActionKind::Burn,
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::SpendBalance,
            ScheduleActionKind::Burn,
            ScheduleActionKind::RedeemReset,
            ScheduleActionKind::Burn,
        ]
    );
    assert!(
        p_colliding
            .phases
            .iter()
            .all(|phase| phase.starts_at == SCHEDULE_NOW)
    );
    let colliding_ends: Vec<_> = p_colliding
        .phases
        .iter()
        .filter_map(|phase| phase.ends_at)
        .collect();
    assert_eq!(
        colliding_ends,
        [
            sat(DAY),
            sat(DAY),
            sat(2 * DAY),
            sat(3 * DAY),
            sat(3 * DAY),
            sat(3 * DAY),
        ]
    );
    assert_eq!(p_colliding.phases[1].reset_number, Some(1));
    assert_eq!(p_colliding.phases[4].reset_number, Some(2));
    assert_eq!(p_colliding.phases[3].target_pct_per_hour, Some(1.96));
    assert!(
        p_colliding.phases[5].summary.contains("Burn fresh"),
        "{}",
        p_colliding.phases[5].summary
    );

    Ok(())
}

#[test]
fn spend_plan_defers_capped_pool_buffer_resets_until_unlock() -> super::Result<()> {
    let b1_buffer = s_account(
        24,
        "b1-buffer",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(5 * DAY), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(10 * DAY), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(DAY))],
    );

    let b2_buffer = s_account(
        25,
        "b2-buffer",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * DAY), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(10 * DAY), 1),
        ])],
        vec![
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(12 * HOUR))
            },
            s_meter("Weekly", Role::Overall, 1.0, sat(5 * DAY)),
        ],
    );

    let mut ag_buffer = s_account(
        26,
        "ag-buffer",
        vec![Note::Resets(vec![
            s_credit("gemini", ResetStatus::Ready, 1, sat(5 * DAY), 0),
            s_credit("3p", ResetStatus::Ready, 1, sat(10 * DAY), 1),
        ])],
        Vec::new(),
    );
    ag_buffer.meter_trees = vec![
        MeterTree {
            root: Meter {
                key: "gemini-weekly".to_owned(),
                ..s_meter("Weekly", Role::Scoped, 1.0, sat(DAY))
            },
            children: Vec::new(),
        },
        MeterTree {
            root: Meter {
                key: "3p-weekly".to_owned(),
                ..s_meter("Claude Weekly", Role::Scoped, 0.5, sat(2 * DAY))
            },
            children: Vec::new(),
        },
    ];

    let plans = spend_plan(&s_view(vec![
        s_group(UsageProvider::ChatGpt, vec![b1_buffer, b2_buffer]),
        s_group(UsageProvider::Antigravity, vec![ag_buffer]),
    ]));

    let p_b1 = find_plan(&plans, "b1-buffer")?;
    assert!(
        p_b1.current_action.starts_with("Wait until "),
        "{}",
        p_b1.current_action
    );
    assert_eq!(p_b1.phases[0].kind, ScheduleActionKind::Wait);
    assert_eq!(p_b1.phases[0].starts_at, SCHEDULE_NOW);
    assert_eq!(p_b1.phases[0].ends_at, Some(sat(DAY)));
    let b1_second = p_b1
        .phases
        .iter()
        .find(|phase| {
            phase.kind == ScheduleActionKind::RedeemReset && phase.reset_number == Some(2)
        })
        .ok_or("missing b1 reset #2")?;
    assert_eq!(b1_second.starts_at, sat(DAY));

    let p_b2 = find_plan(&plans, "b2-buffer")?;
    assert!(
        p_b2.current_action.starts_with("Wait until "),
        "{}",
        p_b2.current_action
    );
    assert_eq!(p_b2.phases[0].kind, ScheduleActionKind::Wait);
    assert_eq!(p_b2.phases[0].starts_at, SCHEDULE_NOW);
    assert_eq!(p_b2.phases[0].ends_at, Some(sat(12 * HOUR)));
    let b2_second = p_b2
        .phases
        .iter()
        .find(|phase| {
            phase.kind == ScheduleActionKind::RedeemReset && phase.reset_number == Some(2)
        })
        .ok_or("missing b2 reset #2")?;
    assert_eq!(b2_second.starts_at, sat(12 * HOUR));

    let p_ag = find_plan(&plans, "ag-buffer")?;
    assert!(
        p_ag.current_action.starts_with("Burn claude weekly"),
        "{}",
        p_ag.current_action
    );
    let ag_second = p_ag
        .phases
        .iter()
        .find(|phase| {
            phase.kind == ScheduleActionKind::RedeemReset && phase.reset_number == Some(2)
        })
        .ok_or("missing ag reset #2")?;
    assert_eq!(ag_second.starts_at, SCHEDULE_NOW);

    Ok(())
}

#[test]
fn spend_plan_breaks_equal_wait_deadline_ties_by_step_deadline() -> super::Result<()> {
    let ag_capped_trees = || {
        vec![
            MeterTree {
                root: Meter {
                    key: "3p-weekly".to_owned(),
                    ..s_meter("Claude Weekly", Role::Scoped, 1.0, sat(2 * DAY))
                },
                children: Vec::new(),
            },
            MeterTree {
                root: Meter {
                    key: "gemini-weekly".to_owned(),
                    ..s_meter("Weekly", Role::Scoped, 1.0, sat(2 * DAY))
                },
                children: Vec::new(),
            },
        ]
    };

    let mut ag_gemini_urgent = s_account(
        27,
        "ag-gemini-urgent",
        vec![Note::Resets(vec![
            s_credit("3p", ResetStatus::Ready, 1, sat(10 * DAY), 0),
            s_credit("gemini", ResetStatus::Ready, 1, sat(3 * DAY), 1),
        ])],
        Vec::new(),
    );
    ag_gemini_urgent.meter_trees = ag_capped_trees();

    let mut ag_claude_urgent = s_account(
        28,
        "ag-claude-urgent",
        vec![Note::Resets(vec![
            s_credit("3p", ResetStatus::Ready, 1, sat(3 * DAY), 0),
            s_credit("gemini", ResetStatus::Ready, 1, sat(10 * DAY), 1),
        ])],
        Vec::new(),
    );
    ag_claude_urgent.meter_trees = ag_capped_trees();

    let plans = spend_plan(&s_view(vec![s_group(
        UsageProvider::Antigravity,
        vec![ag_gemini_urgent, ag_claude_urgent],
    )]));

    let p_gemini = plans
        .iter()
        .find(|plan| {
            plan.account
                .strip_prefix("no email · ")
                .unwrap_or(&plan.account)
                == "ag-gemini-urgent"
        })
        .ok_or("missing ag-gemini-urgent plan")?;
    assert!(
        p_gemini.current_action.contains("for weekly reset"),
        "{}",
        p_gemini.current_action
    );
    assert!(
        p_gemini.current_action.contains("reset #2"),
        "{}",
        p_gemini.current_action
    );
    assert!(
        p_gemini.current_action.contains("4.2%/h"),
        "{}",
        p_gemini.current_action
    );
    assert!(
        !p_gemini.current_action.contains("claude weekly"),
        "{}",
        p_gemini.current_action
    );

    let p_claude = find_plan(&plans, "ag-claude-urgent")?;
    assert!(
        p_claude.current_action.contains("for claude weekly reset"),
        "{}",
        p_claude.current_action
    );
    assert!(
        p_claude.current_action.contains("reset #1"),
        "{}",
        p_claude.current_action
    );
    assert!(
        p_claude.current_action.contains("4.2%/h"),
        "{}",
        p_claude.current_action
    );

    Ok(())
}

#[test]
fn spend_plan_preserves_distinct_reset_numbers_for_same_expiry_and_multipool() -> super::Result<()>
{
    let same_expiry_pair = s_account(
        29,
        "same-expiry-pair",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Queued, 1, sat(DAY), 0),
            s_credit("weekly", ResetStatus::Queued, 1, sat(DAY), 1),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * DAY), 2),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * DAY), 3),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(5 * DAY))],
    );
    let single_only = s_account(
        30,
        "single-only",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Queued, 1, sat(DAY), 0),
            s_credit("weekly", ResetStatus::Queued, 1, sat(DAY), 1),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * DAY), 2),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(5 * DAY))],
    );
    let mut ag_shared_bucket = s_account(
        31,
        "ag-shared-bucket",
        vec![Note::Resets(vec![
            s_credit("full", ResetStatus::Ready, 1, sat(5 * DAY), 0),
            s_credit("full", ResetStatus::Ready, 1, sat(5 * DAY), 1),
        ])],
        Vec::new(),
    );
    ag_shared_bucket.meter_trees = vec![
        MeterTree {
            root: Meter {
                key: "gemini-weekly".to_owned(),
                ..s_meter("Weekly", Role::Scoped, 1.0, sat(DAY))
            },
            children: Vec::new(),
        },
        MeterTree {
            root: Meter {
                key: "3p-weekly".to_owned(),
                ..s_meter("Claude Weekly", Role::Scoped, 1.0, sat(DAY))
            },
            children: Vec::new(),
        },
    ];

    let view = s_view(vec![
        s_group(UsageProvider::Claude, vec![same_expiry_pair, single_only]),
        s_group(UsageProvider::Antigravity, vec![ag_shared_bucket]),
    ]);
    let priority_rows = spend_priority_rows(&view);
    let pair_priority = priority_rows
        .iter()
        .find(|row| row.account == "no email · same-expiry-pair")
        .ok_or("missing same-expiry-pair priority row")?;
    assert!(
        pair_priority
            .steps
            .iter()
            .any(|step| step.spendable == "2 ready weekly resets")
    );

    let plans = spend_plan(&view);
    let p_pair = find_plan(&plans, "same-expiry-pair")?;
    let pair_sequence: Vec<(ScheduleActionKind, Option<usize>)> = p_pair
        .phases
        .iter()
        .map(|phase| (phase.kind, phase.reset_number))
        .collect();
    assert_eq!(
        pair_sequence,
        vec![
            (ScheduleActionKind::RedeemReset, Some(3)),
            (ScheduleActionKind::Burn, None),
            (ScheduleActionKind::RedeemReset, Some(4)),
            (ScheduleActionKind::Burn, None),
        ]
    );

    let p_single = find_plan(&plans, "single-only")?;
    let single_sequence: Vec<(ScheduleActionKind, Option<usize>)> = p_single
        .phases
        .iter()
        .map(|phase| (phase.kind, phase.reset_number))
        .collect();
    assert_eq!(
        single_sequence,
        vec![
            (ScheduleActionKind::RedeemReset, Some(3)),
            (ScheduleActionKind::Burn, None),
        ]
    );

    let mut ag_resets: Vec<Option<usize>> = plans
        .iter()
        .filter(|plan| {
            plan.account
                .strip_prefix("no email · ")
                .unwrap_or(&plan.account)
                == "ag-shared-bucket"
        })
        .flat_map(|plan| &plan.phases)
        .filter(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .map(|phase| phase.reset_number)
        .collect();
    ag_resets.sort();
    assert_eq!(ag_resets, vec![Some(1), Some(2)]);

    Ok(())
}

#[test]
fn spend_plan_recomputes_post_redemption_burn_pace_after_blocker_clear() -> super::Result<()> {
    let blocker_cleared = s_account(
        32,
        "blocker-cleared",
        vec![s_reset("full", sat(2 * HOUR), 0)],
        vec![
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(5 * HOUR))
            },
            s_meter("Weekly", Role::Overall, 0.99, sat(3 * HOUR)),
        ],
    );
    let unblocked_colliding = s_account(
        33,
        "unblocked-colliding",
        vec![s_reset("weekly", sat(2 * HOUR), 0)],
        vec![s_meter("Weekly", Role::Overall, 0.99, sat(3 * HOUR))],
    );

    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![blocker_cleared, unblocked_colliding],
    )]);
    let plans = spend_plan(&view);

    let p_cleared = find_plan(&plans, "blocker-cleared")?;
    assert_eq!(p_cleared.phases.len(), 2);
    assert_eq!(p_cleared.phases[0].kind, ScheduleActionKind::RedeemReset);
    assert_eq!(p_cleared.phases[0].reset_number, Some(1));
    assert_eq!(p_cleared.phases[1].kind, ScheduleActionKind::Burn);
    assert_eq!(p_cleared.phases[1].target_pct_per_hour, Some(33.33));
    assert!(
        p_cleared.phases[1].summary.contains("~33.3%/h"),
        "{}",
        p_cleared.phases[1].summary
    );
    assert!(
        !p_cleared.phases[1].summary.contains("~0.5%/h"),
        "{}",
        p_cleared.phases[1].summary
    );

    let p_colliding = find_plan(&plans, "unblocked-colliding")?;
    assert_eq!(p_colliding.phases.len(), 3);
    assert_eq!(p_colliding.phases[0].kind, ScheduleActionKind::Burn);
    assert_eq!(p_colliding.phases[0].target_pct_per_hour, Some(0.5));
    assert!(
        p_colliding.phases[0].summary.contains("~0.5%/h"),
        "{}",
        p_colliding.phases[0].summary
    );
    assert_eq!(p_colliding.phases[1].kind, ScheduleActionKind::RedeemReset);
    assert_eq!(p_colliding.phases[1].reset_number, Some(1));
    assert_eq!(p_colliding.phases[2].kind, ScheduleActionKind::Burn);

    Ok(())
}

#[test]
fn spend_plan_budgets_initial_burn_into_chained_reset_pacing() -> super::Result<()> {
    let b1_two = s_account(
        34,
        "b1-two-resets",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(3 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(3 * HOUR), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(HOUR))],
    );
    let b1_single = s_account(
        35,
        "b1-single-reset",
        vec![s_reset("weekly", sat(3 * HOUR), 0)],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(HOUR))],
    );
    let active_two = s_account(
        36,
        "active-two-resets",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(3 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(3 * HOUR), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 0.50, sat(4 * HOUR))],
    );

    let active_reset_before = s_account(
        37,
        "active-reset-before-credits",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(28 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(28 * HOUR), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 0.50, sat(4 * HOUR))],
    );

    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![b1_two, b1_single, active_two, active_reset_before],
    )]);
    let plans = spend_plan(&view);

    let p_b1_two = find_plan(&plans, "b1-two-resets")?;
    assert_eq!(
        chained_phase_tuples(p_b1_two),
        vec![
            (ScheduleActionKind::Wait, SCHEDULE_NOW, None, None),
            (ScheduleActionKind::Burn, sat(HOUR), Some(100.0), None),
            (ScheduleActionKind::RedeemReset, sat(HOUR), None, Some(1)),
            (ScheduleActionKind::Burn, sat(HOUR), Some(100.0), None),
            (ScheduleActionKind::RedeemReset, sat(HOUR), None, Some(2)),
            (ScheduleActionKind::Burn, sat(HOUR), None, None),
        ]
    );
    assert!(
        p_b1_two.current_action.contains("~100.0%/h"),
        "{}",
        p_b1_two.current_action
    );
    assert!(
        !p_b1_two.current_action.contains("~50.0%/h"),
        "{}",
        p_b1_two.current_action
    );

    let p_b1_single = find_plan(&plans, "b1-single-reset")?;
    assert_eq!(p_b1_single.phases[1].kind, ScheduleActionKind::Burn);
    assert_eq!(p_b1_single.phases[1].target_pct_per_hour, Some(50.0));
    assert!(
        p_b1_single.current_action.contains("~50.0%/h"),
        "{}",
        p_b1_single.current_action
    );

    let p_active_two = find_plan(&plans, "active-two-resets")?;
    assert_eq!(
        chained_phase_tuples(p_active_two),
        vec![
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(50.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(50.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(2)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, None, None),
        ]
    );
    assert!(
        p_active_two.current_action.contains("~50.0%/h"),
        "{}",
        p_active_two.current_action
    );

    let p_reset_before = find_plan(&plans, "active-reset-before-credits")?;
    assert_eq!(
        chained_phase_tuples(p_reset_before),
        vec![
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(12.5), None),
            (ScheduleActionKind::Burn, sat(4 * HOUR), Some(8.33), None),
            (
                ScheduleActionKind::RedeemReset,
                sat(4 * HOUR),
                None,
                Some(1)
            ),
            (ScheduleActionKind::Burn, sat(4 * HOUR), Some(8.33), None),
            (
                ScheduleActionKind::RedeemReset,
                sat(4 * HOUR),
                None,
                Some(2)
            ),
            (ScheduleActionKind::Burn, sat(4 * HOUR), None, None),
        ]
    );
    assert_eq!(p_reset_before.phases[0].ends_at, Some(sat(4 * HOUR)));
    assert!(
        p_reset_before.phases[1..]
            .iter()
            .all(|phase| phase.ends_at == Some(sat(28 * HOUR))),
        "{:?}",
        p_reset_before.phases
    );
    assert!(
        p_reset_before.current_action.contains("~12.5%/h"),
        "{}",
        p_reset_before.current_action
    );

    Ok(())
}

fn chained_phase_tuples(
    plan: &AccountSpendPlan,
) -> Vec<(ScheduleActionKind, Timestamp, Option<f64>, Option<usize>)> {
    plan.phases
        .iter()
        .map(|phase| {
            (
                phase.kind,
                phase.starts_at,
                phase.target_pct_per_hour,
                phase.reset_number,
            )
        })
        .collect()
}

#[test]
fn spend_plan_interleaves_burns_across_separate_capped_reset_buckets() -> super::Result<()> {
    let b2_separate = s_account(
        38,
        "b2-separate",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * HOUR), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(4 * HOUR))],
    );
    let b1_separate = s_account(
        39,
        "b1-separate",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(5 * HOUR), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(HOUR))],
    );
    let b2_single = s_account(
        40,
        "b2-single",
        vec![s_reset("weekly", sat(HOUR), 0)],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(4 * HOUR))],
    );
    let b2_cross_reset = s_account(
        41,
        "b2-cross-reset",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(5 * HOUR), 1),
            s_credit("weekly", ResetStatus::Ready, 1, sat(7 * HOUR), 2),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(4 * HOUR))],
    );

    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![b2_separate, b1_separate, b2_single, b2_cross_reset],
    )]);
    let plans = spend_plan(&view);

    let p_b2_sep = find_plan(&plans, "b2-separate")?;
    assert_eq!(
        chained_phase_tuples(p_b2_sep),
        vec![
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(50.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(2)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(50.0), None),
        ]
    );
    assert_eq!(
        p_b2_sep
            .phases
            .iter()
            .map(|phase| phase.ends_at)
            .collect::<Vec<_>>(),
        vec![
            Some(sat(HOUR)),
            Some(sat(2 * HOUR)),
            Some(sat(2 * HOUR)),
            Some(sat(4 * HOUR)),
        ]
    );

    let p_b1_sep = find_plan(&plans, "b1-separate")?;
    assert_eq!(
        chained_phase_tuples(p_b1_sep),
        vec![
            (ScheduleActionKind::Wait, SCHEDULE_NOW, None, None),
            (ScheduleActionKind::Burn, sat(HOUR), Some(100.0), None),
            (ScheduleActionKind::RedeemReset, sat(HOUR), None, Some(1)),
            (ScheduleActionKind::Burn, sat(HOUR), Some(50.0), None),
            (ScheduleActionKind::RedeemReset, sat(HOUR), None, Some(2)),
            (ScheduleActionKind::Burn, sat(HOUR), None, None),
        ]
    );
    assert_eq!(
        p_b1_sep
            .phases
            .iter()
            .map(|phase| phase.ends_at)
            .collect::<Vec<_>>(),
        vec![
            Some(sat(HOUR)),
            Some(sat(2 * HOUR)),
            Some(sat(2 * HOUR)),
            Some(sat(5 * HOUR)),
            Some(sat(5 * HOUR)),
            None,
        ]
    );

    let p_b2_single = find_plan(&plans, "b2-single")?;
    assert_eq!(
        chained_phase_tuples(p_b2_single),
        vec![
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(25.0), None),
        ]
    );

    let p_b2_cross = find_plan(&plans, "b2-cross-reset")?;
    assert_eq!(
        chained_phase_tuples(p_b2_cross),
        vec![
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(25.0), None),
            (ScheduleActionKind::Burn, sat(4 * HOUR), Some(100.0), None),
            (
                ScheduleActionKind::RedeemReset,
                sat(4 * HOUR),
                None,
                Some(2),
            ),
            (ScheduleActionKind::Burn, sat(4 * HOUR), Some(66.67), None),
            (
                ScheduleActionKind::RedeemReset,
                sat(4 * HOUR),
                None,
                Some(3),
            ),
            (ScheduleActionKind::Burn, sat(4 * HOUR), None, None),
        ]
    );
    assert_eq!(
        p_b2_cross
            .phases
            .iter()
            .map(|phase| phase.ends_at)
            .collect::<Vec<_>>(),
        vec![
            Some(sat(2 * HOUR)),
            Some(sat(4 * HOUR)),
            Some(sat(5 * HOUR)),
            Some(sat(5 * HOUR)),
            Some(sat(7 * HOUR)),
            Some(sat(7 * HOUR)),
            None,
        ]
    );

    Ok(())
}

#[test]
fn spend_plan_uses_suffix_bottleneck_rate_across_later_capped_buckets() -> super::Result<()> {
    let b1_bottleneck = s_account(
        42,
        "b1-bottleneck",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(3 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(4 * HOUR), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(HOUR))],
    );
    let b2_bottleneck = s_account(
        43,
        "b2-bottleneck",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(3 * HOUR), 1),
            s_credit("weekly", ResetStatus::Ready, 1, sat(4 * HOUR), 2),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(5 * HOUR))],
    );

    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![b1_bottleneck, b2_bottleneck],
    )]);
    let plans = spend_plan(&view);

    let p_b1_bot = find_plan(&plans, "b1-bottleneck")?;
    assert!(
        p_b1_bot.current_action.contains("~66.7%/h"),
        "{}",
        p_b1_bot.current_action
    );
    assert_eq!(
        chained_phase_tuples(p_b1_bot),
        vec![
            (ScheduleActionKind::Wait, SCHEDULE_NOW, None, None),
            (ScheduleActionKind::Burn, sat(HOUR), Some(66.67), None),
            (ScheduleActionKind::RedeemReset, sat(HOUR), None, Some(1)),
            (ScheduleActionKind::Burn, sat(HOUR), Some(66.67), None),
            (ScheduleActionKind::RedeemReset, sat(HOUR), None, Some(2)),
            (ScheduleActionKind::Burn, sat(HOUR), None, None),
        ]
    );

    let p_b2_bot = find_plan(&plans, "b2-bottleneck")?;
    assert_eq!(
        chained_phase_tuples(p_b2_bot),
        vec![
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(60.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(2)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(60.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(3)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(60.0), None),
        ]
    );

    Ok(())
}

#[test]
fn spend_plan_budgets_branch2_refill_and_chains_active_buckets() -> super::Result<()> {
    let b2_final_budget = s_account(
        44,
        "b2-final-budget",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * HOUR + 1_800), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(3 * HOUR))],
    );
    let active_separate = s_account(
        45,
        "active-separate",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * HOUR), 1),
        ])],
        vec![s_meter("Weekly", Role::Overall, 0.50, sat(4 * HOUR))],
    );
    let blocker_earlier_nonclearing = s_account(
        46,
        "blocker-earlier-nonclearing",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(HOUR), 0),
            s_credit("full", ResetStatus::Ready, 1, sat(2 * HOUR), 1),
        ])],
        vec![
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(5 * HOUR))
            },
            s_meter("Weekly", Role::Overall, 0.50, sat(3 * HOUR)),
        ],
    );

    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![
            b2_final_budget,
            active_separate,
            blocker_earlier_nonclearing,
        ],
    )]);
    let plans = spend_plan(&view);

    let p_b2_budget = find_plan(&plans, "b2-final-budget")?;
    assert_eq!(
        chained_phase_tuples(p_b2_budget),
        vec![
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(66.67), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(2)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(66.67), None),
        ]
    );
    assert!(
        p_b2_budget.current_action.contains("~66.7%/h"),
        "{}",
        p_b2_budget.current_action
    );

    let p_active_sep = find_plan(&plans, "active-separate")?;
    assert_eq!(
        chained_phase_tuples(p_active_sep),
        vec![
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(75.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(75.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(2)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, None, None),
        ]
    );
    assert_eq!(
        p_active_sep
            .phases
            .iter()
            .map(|phase| phase.ends_at)
            .collect::<Vec<_>>(),
        vec![
            Some(sat(HOUR)),
            Some(sat(HOUR)),
            Some(sat(2 * HOUR)),
            Some(sat(2 * HOUR)),
            Some(sat(4 * HOUR)),
        ]
    );

    let p_blocker = find_plan(&plans, "blocker-earlier-nonclearing")?;
    assert!(
        p_blocker.current_action.starts_with("Redeem reset #2")
            && p_blocker.current_action.contains("~100.0%/h"),
        "{}",
        p_blocker.current_action
    );
    assert_eq!(
        chained_phase_tuples(p_blocker),
        vec![
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(2)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(100.0), None),
            (ScheduleActionKind::RedeemReset, SCHEDULE_NOW, None, Some(1)),
            (ScheduleActionKind::Burn, SCHEDULE_NOW, Some(66.67), None),
        ]
    );
    assert_eq!(
        p_blocker
            .phases
            .iter()
            .map(|phase| phase.ends_at)
            .collect::<Vec<_>>(),
        vec![
            Some(sat(2 * HOUR)),
            Some(sat(HOUR)),
            Some(sat(HOUR)),
            Some(sat(3 * HOUR)),
        ]
    );

    Ok(())
}

#[test]
fn spend_plan_bounds_aggregate_expanded_reset_phases() -> super::Result<()> {
    let many_same = s_account(
        47,
        "many-grants-same-expiry",
        vec![Note::Resets(
            (0..100)
                .map(|idx| s_credit("weekly", ResetStatus::Ready, 64, sat(HOUR), idx))
                .collect(),
        )],
        vec![s_meter("Weekly", Role::Overall, 1.0, sat(2 * DAY))],
    );
    let many_distinct = s_account(
        48,
        "many-grants-distinct-expiries",
        vec![Note::Resets(
            (0..200_u32)
                .map(|idx| {
                    s_credit(
                        "weekly",
                        ResetStatus::Ready,
                        1,
                        sat(HOUR + i64::from(idx) * 60),
                        idx as usize,
                    )
                })
                .collect(),
        )],
        Vec::new(),
    );
    let small = s_account(
        49,
        "small-grants",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 1, sat(HOUR), 0),
            s_credit("weekly", ResetStatus::Ready, 1, sat(2 * HOUR), 1),
            s_credit("weekly", ResetStatus::Ready, 1, sat(3 * HOUR), 2),
        ])],
        Vec::new(),
    );
    let blocker_after_64 = s_account(
        50,
        "blocker-after-64-earlier-weekly",
        vec![Note::Resets(vec![
            s_credit("weekly", ResetStatus::Ready, 64, sat(HOUR), 0),
            s_credit("full", ResetStatus::Ready, 1, sat(2 * HOUR), 1),
        ])],
        vec![
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(5 * HOUR))
            },
            s_meter("Weekly", Role::Overall, 0.50, sat(3 * HOUR)),
        ],
    );

    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![many_same, many_distinct, small, blocker_after_64],
    )]);
    let priority_rows = spend_priority_rows(&view);
    let same_row = priority_rows
        .iter()
        .find(|row| row.account == "no email · many-grants-same-expiry")
        .ok_or("missing many-grants-same-expiry priority row")?;
    assert!(
        same_row
            .steps
            .iter()
            .any(|step| step.spendable == "6400 ready weekly resets"),
        "{:?}",
        same_row.steps
    );
    let blocker_row = priority_rows
        .iter()
        .find(|row| row.account == "no email · blocker-after-64-earlier-weekly")
        .ok_or("missing blocker-after-64-earlier-weekly priority row")?;
    assert!(
        blocker_row
            .steps
            .iter()
            .any(|step| step.spendable == "Weekly 50% used")
            && blocker_row
                .steps
                .iter()
                .any(|step| step.spendable == "1 ready full reset"),
        "{:?}",
        blocker_row.steps
    );

    let plans = spend_plan(&view);

    let p_same = find_plan(&plans, "many-grants-same-expiry")?;
    let same_redeems: Vec<_> = p_same
        .phases
        .iter()
        .filter(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .collect();
    assert_eq!(same_redeems.len(), 64);
    assert!(
        same_redeems
            .iter()
            .all(|phase| phase.reset_number == Some(1))
    );

    let p_distinct = find_plan(&plans, "many-grants-distinct-expiries")?;
    let distinct_redeems: Vec<_> = p_distinct
        .phases
        .iter()
        .filter(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .collect();
    assert_eq!(distinct_redeems.len(), 64);
    assert_eq!(
        distinct_redeems
            .iter()
            .filter_map(|phase| phase.ends_at)
            .min(),
        Some(sat(HOUR))
    );
    assert_eq!(
        distinct_redeems
            .iter()
            .filter_map(|phase| phase.ends_at)
            .max(),
        Some(sat(HOUR + 63 * 60))
    );

    let p_small = find_plan(&plans, "small-grants")?;
    assert_eq!(
        p_small
            .phases
            .iter()
            .map(|phase| (phase.reset_number, phase.ends_at))
            .collect::<Vec<_>>(),
        vec![
            (Some(1), Some(sat(HOUR))),
            (Some(2), Some(sat(2 * HOUR))),
            (Some(3), Some(sat(3 * HOUR))),
        ]
    );

    let p_blocker = find_plan(&plans, "blocker-after-64-earlier-weekly")?;
    let blocker_redeems: Vec<_> = p_blocker
        .phases
        .iter()
        .filter(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .collect();
    assert_eq!(blocker_redeems.len(), 64);
    assert_eq!(blocker_redeems[0].reset_number, Some(2));
    assert!(
        blocker_redeems[1..]
            .iter()
            .all(|phase| phase.reset_number == Some(1))
    );

    Ok(())
}

#[test]
fn spend_plan_emits_wait_then_burn_phases_for_short_window_cooldown() -> super::Result<()> {
    let cooling = s_account(
        50,
        "cooling-session",
        Vec::new(),
        vec![
            s_meter("Weekly", Role::Overall, 0.40, sat(26 * HOUR)),
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(2 * HOUR))
            },
        ],
    );
    let plans = spend_plan(&s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![cooling],
    )]));
    let plan = find_plan(&plans, "cooling-session")?;
    assert!(
        plan.current_action.starts_with("Wait until")
            && plan.current_action.contains("for session reset, then burn"),
        "{}",
        plan.current_action
    );
    assert_eq!(plan.phases.len(), 2);
    assert_eq!(plan.phases[0].kind, ScheduleActionKind::Wait);
    assert_eq!(plan.phases[0].starts_at, SCHEDULE_NOW);
    assert_eq!(plan.phases[0].ends_at, Some(sat(2 * HOUR)));
    assert_eq!(plan.phases[1].kind, ScheduleActionKind::Burn);
    assert_eq!(plan.phases[1].starts_at, sat(2 * HOUR));
    assert_eq!(plan.phases[1].ends_at, Some(sat(26 * HOUR)));
    assert_opt_close(plan.phases[1].target_pct_per_hour, Some(2.5));

    let cooling_colliding = s_account(
        51,
        "cooling-colliding",
        vec![s_reset("weekly", sat(2 * DAY), 1)],
        vec![
            s_meter("Weekly", Role::Overall, 0.40, sat(4 * DAY)),
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(2 * HOUR))
            },
        ],
    );
    let cooling_buffered = s_account(
        52,
        "cooling-buffered",
        vec![s_reset("weekly", sat(10 * DAY), 1)],
        vec![
            s_meter("Weekly", Role::Overall, 0.20, sat(4 * DAY)),
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(2 * HOUR))
            },
        ],
    );
    let extra_plans = spend_plan(&s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![cooling_colliding, cooling_buffered],
    )]));
    let p_col = find_plan(&extra_plans, "cooling-colliding")?;
    assert!(
        p_col.current_action.starts_with("Wait until"),
        "{}",
        p_col.current_action
    );
    assert_eq!(p_col.phases[0].kind, ScheduleActionKind::Wait);
    assert_eq!(p_col.phases[0].ends_at, Some(sat(2 * HOUR)));
    assert_eq!(p_col.phases[1].kind, ScheduleActionKind::Burn);
    assert_eq!(p_col.phases[1].starts_at, sat(2 * HOUR));
    assert_eq!(p_col.phases[1].ends_at, Some(sat(2 * DAY)));
    assert!(p_col.phases.iter().all(|phase| phase.kind == ScheduleActionKind::Wait || phase.starts_at >= sat(2 * HOUR)));

    let p_buf = find_plan(&extra_plans, "cooling-buffered")?;
    assert!(
        p_buf.current_action.starts_with("Wait until"),
        "{}",
        p_buf.current_action
    );
    assert_eq!(p_buf.phases[0].kind, ScheduleActionKind::Wait);
    assert!(p_buf.phases.iter().all(|phase| phase.kind == ScheduleActionKind::Wait || phase.starts_at >= sat(2 * HOUR)));
    Ok(())
}

#[test]
fn spend_plan_separates_reset_credit_expiring_before_session_unlock() -> super::Result<()> {
    let pre_unlock = s_account(
        53,
        "pre-unlock-reset",
        vec![s_reset("weekly", sat(HOUR), 1)],
        vec![
            s_meter("Weekly", Role::Overall, 0.40, sat(4 * DAY)),
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(2 * HOUR))
            },
        ],
    );
    let post_unlock = s_account(
        54,
        "post-unlock-reset",
        vec![s_reset("weekly", sat(3 * HOUR), 1)],
        vec![
            s_meter("Weekly", Role::Overall, 0.40, sat(4 * DAY)),
            Meter {
                key: "session".to_owned(),
                window_secs: Some(5 * 3_600),
                ..s_meter("Session", Role::Overall, 1.0, sat(2 * HOUR))
            },
        ],
    );
    let plans = spend_plan(&s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![pre_unlock, post_unlock],
    )]));

    let pre = find_plan(&plans, "pre-unlock-reset")?;
    assert!(
        pre.phases
            .iter()
            .all(|phase| phase.ends_at.is_none_or(|end| phase.starts_at <= end)),
        "{:?}",
        pre.phases
    );
    assert!(
        pre.current_action.starts_with("Redeem ") && !pre.current_action.contains("Wait until"),
        "{}",
        pre.current_action
    );
    let pre_redeem = pre
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .ok_or("missing pre-unlock redeem phase")?;
    assert_eq!(pre_redeem.starts_at, SCHEDULE_NOW);
    assert_eq!(pre_redeem.ends_at, Some(sat(HOUR)));
    let pre_wait = pre
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::Wait)
        .ok_or("missing pre-unlock wait phase")?;
    assert_eq!(pre_wait.starts_at, SCHEDULE_NOW);
    assert_eq!(pre_wait.ends_at, Some(sat(2 * HOUR)));
    let pre_burn = pre
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::Burn)
        .ok_or("missing pre-unlock burn phase")?;
    assert_eq!(pre_burn.starts_at, sat(2 * HOUR));
    assert_eq!(pre_burn.ends_at, Some(sat(4 * DAY)));
    assert_opt_close(pre_burn.target_pct_per_hour, Some(0.64));
    assert!(
        pre.phases
            .iter()
            .filter(|phase| phase.kind == ScheduleActionKind::Burn)
            .all(|phase| phase.starts_at >= sat(2 * HOUR))
    );

    let post = find_plan(&plans, "post-unlock-reset")?;
    assert!(
        post.current_action.starts_with("Wait until"),
        "{}",
        post.current_action
    );
    let post_wait = post
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::Wait)
        .ok_or("missing post-unlock wait phase")?;
    assert_eq!(post_wait.starts_at, SCHEDULE_NOW);
    assert_eq!(post_wait.ends_at, Some(sat(2 * HOUR)));
    let post_redeem = post
        .phases
        .iter()
        .find(|phase| phase.kind == ScheduleActionKind::RedeemReset)
        .ok_or("missing post-unlock redeem phase")?;
    assert_eq!(post_redeem.starts_at, sat(2 * HOUR));
    assert_eq!(post_redeem.ends_at, Some(sat(3 * HOUR)));
    Ok(())
}
