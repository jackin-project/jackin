// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, VecDeque};

use jackin_usage::accounts::UsageProvider;
use jackin_usage::view::{
    AccountSpendPlan, Note, ResetCredit, ResetStatus, Role, ScheduleActionKind, SchedulePhase,
    spend_plan, spend_priority_rows,
};

use super::schedule::{
    DAY, HOUR, SCHEDULE_NOW, USD, covered, gemini_pool, monthly_overall, s_account, s_balance,
    s_group, s_meter, s_view, sat,
};

const SCENARIOS: u64 = 5000;
const TOLERANCE: i64 = 5;
const HORIZON: i64 = 14 * DAY;
const WEEK: i64 = 7 * DAY;
const EXPIRIES: [i64; 12] = [
    3 * HOUR,
    6 * HOUR,
    12 * HOUR,
    30 * HOUR,
    50 * HOUR,
    60 * HOUR,
    75 * HOUR,
    100 * HOUR,
    120 * HOUR,
    160 * HOUR,
    200 * HOUR,
    300 * HOUR,
];
const USES: [f64; 5] = [0.0, 0.2, 0.5, 0.8, 1.0];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound).unwrap_or(1)).unwrap_or(0)
    }

    fn hours(&mut self, low: usize, span: usize) -> i64 {
        i64::try_from(low + self.below(span)).unwrap_or(1) * HOUR
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> Option<T> {
        items.get(self.below(items.len())).copied()
    }
}

#[derive(Clone, Debug)]
struct Credit {
    kind: &'static str,
    expires: i64,
    remaining: u64,
    index: usize,
}

#[derive(Clone, Debug)]
struct Scenario {
    seed: u64,
    exhausted_overall: bool,
    used: f64,
    rollover: i64,
    credits: Vec<Credit>,
    balances: Vec<i64>,
}

fn scenario(seed: u64) -> Scenario {
    let mut rng = Rng(seed);
    let exhausted_overall = rng.below(3) == 0;
    let used = if exhausted_overall {
        rng.pick(&USES[..3]).unwrap_or(0.0)
    } else {
        rng.pick(&USES).unwrap_or(0.0)
    };
    let rollover = if exhausted_overall {
        rng.hours(4, 7 * 24 - 3)
    } else {
        rng.hours(1, 7 * 24)
    };
    let kinds: &[&'static str] = if exhausted_overall {
        &["full", "gemini"]
    } else {
        &["weekly"]
    };
    let mut credits = Vec::new();
    if exhausted_overall {
        let latest = usize::try_from(rollover / HOUR).unwrap_or(4) - 2;
        credits.push(Credit {
            kind: "full",
            expires: rng.hours(2, latest),
            remaining: 1 + u64::try_from(rng.below(3)).unwrap_or(0),
            index: 0,
        });
    }
    for index in credits.len()..rng.below(6).max(credits.len()) {
        let expires = if rng.below(3) == 0 {
            rng.hours(3, 298)
        } else {
            rng.pick(&EXPIRIES).unwrap_or(3 * HOUR)
        };
        credits.push(Credit {
            kind: rng.pick(kinds).unwrap_or("weekly"),
            expires,
            remaining: 1 + u64::try_from(rng.below(3)).unwrap_or(0),
            index,
        });
    }
    if !exhausted_overall && rng.below(4) == 0 {
        credits.push(Credit {
            kind: "session",
            expires: rng.pick(&EXPIRIES).unwrap_or(3 * HOUR),
            remaining: 1,
            index: credits.len(),
        });
    }
    let (low, span, extra) = if exhausted_overall {
        (12, usize::try_from(rollover / HOUR).unwrap_or(24) + 12, 1)
    } else {
        (36, 684, 0)
    };
    let mut balances: Vec<i64> = (0..extra + rng.below(5))
        .map(|_| rng.hours(low, span))
        .collect();
    balances.sort_unstable();
    balances.dedup();
    Scenario {
        seed,
        exhausted_overall,
        used,
        rollover,
        credits,
        balances,
    }
}

fn planning_view(case: &Scenario) -> jackin_usage::view::UsageView {
    let mut notes = Vec::new();
    let resets: Vec<ResetCredit> = case
        .credits
        .iter()
        .map(|credit| ResetCredit {
            kind: credit.kind.to_owned(),
            status: ResetStatus::Ready,
            expires_at: sat(credit.expires),
            remaining: credit.remaining,
            index: credit.index,
        })
        .collect();
    if !resets.is_empty() {
        notes.push(Note::Resets(resets));
    }
    for (index, expires) in case.balances.iter().enumerate() {
        notes.push(s_balance(
            &format!("pack{index}/booster"),
            &format!("Booster {index}"),
            50.0,
            USD,
            Some(sat(*expires)),
        ));
    }
    let account = if case.exhausted_overall {
        covered(
            1,
            notes,
            monthly_overall(1.0, sat(20 * DAY)),
            gemini_pool(case.used, sat(case.rollover), 7),
        )
    } else {
        s_account(
            1,
            "property",
            notes,
            vec![s_meter(
                "Weekly",
                Role::Overall,
                case.used,
                sat(case.rollover),
            )],
        )
    };
    s_view(vec![s_group(UsageProvider::ChatGpt, vec![account])])
}

fn plan_for(case: &Scenario) -> Option<AccountSpendPlan> {
    spend_plan(&planning_view(case)).into_iter().next()
}

fn cannot_reach_first_cap(case: &Scenario, credit: &Credit) -> bool {
    let remaining = DAY - (case.used * DAY as f64).round() as i64;
    !case.exhausted_overall
        && credit.kind == "weekly"
        && credit.expires <= case.rollover
        && credit.expires < remaining
}

struct Sim<'a> {
    case: &'a Scenario,
    strict: bool,
    t: i64,
    left_secs: i64,
    blocked: bool,
    rollover: i64,
    pending: VecDeque<(usize, i64)>,
    claimed: BTreeMap<usize, u64>,
    errors: Vec<String>,
}

impl Sim<'_> {
    fn roll(&mut self) {
        while self.t >= self.rollover {
            self.left_secs = DAY;
            self.rollover += WEEK;
        }
    }

    fn wait(&mut self, until: i64) {
        self.t = self.t.max(until);
        self.roll();
    }

    fn claim_next(&mut self) -> bool {
        let Some((number, expires)) = self.pending.pop_front() else {
            return false;
        };
        if self.t > expires + TOLERANCE {
            self.errors.push(format!(
                "claim of reset {number} at {} is after its expiry {expires}",
                self.t
            ));
        }
        self.restore(number);
        *self.claimed.entry(number).or_default() += 1;
        true
    }

    fn restore(&mut self, number: usize) {
        match self.kind_of(number) {
            Some("full") if self.blocked => self.blocked = false,
            Some("gemini") if self.blocked => self.errors.push(format!(
                "reset {number} is claimed while the overall window is exhausted"
            )),
            _ => self.left_secs = DAY,
        }
    }

    fn kind_of(&self, number: usize) -> Option<&'static str> {
        self.case
            .credits
            .iter()
            .find(|credit| credit.index + 1 == number)
            .map(|credit| credit.kind)
    }

    fn burn(&mut self) {
        loop {
            self.roll();
            if self.blocked {
                if self.left_secs > 0 && self.pending.is_empty() {
                    self.errors
                        .push("the plan burns while the overall window is exhausted".to_owned());
                }
                if !self.claim_next() {
                    return;
                }
                continue;
            }
            let end = self.t + self.left_secs;
            if end > self.rollover {
                if self.strict {
                    self.errors.push("a burn is cut by the rollover".to_owned());
                }
                self.t = self.rollover;
                if self.pending.is_empty() {
                    return;
                }
                continue;
            }
            self.t = end;
            self.left_secs = 0;
            if !self.claim_next() {
                return;
            }
        }
    }

    fn drain(&mut self) {
        if !self.pending.is_empty() || (self.strict && !self.blocked && self.left_secs > 0) {
            self.burn();
        }
    }

    fn expiry_of(&self, number: usize) -> Option<i64> {
        self.case
            .credits
            .iter()
            .find(|credit| credit.index + 1 == number)
            .map(|credit| credit.expires)
    }

    fn is_session(&self, number: usize) -> bool {
        self.case
            .credits
            .iter()
            .any(|credit| credit.index + 1 == number && credit.kind == "session")
    }
}

struct Ledger {
    listed: BTreeMap<usize, u64>,
    held: BTreeMap<i64, usize>,
    spent: Vec<i64>,
}

impl Sim<'_> {
    fn new(case: &Scenario, start: i64, strict: bool) -> Sim<'_> {
        let used_secs = (case.used * 86_400.0).round() as i64;
        Sim {
            case,
            strict,
            t: start,
            left_secs: DAY - used_secs,
            blocked: case.exhausted_overall,
            rollover: case.rollover,
            pending: VecDeque::new(),
            claimed: BTreeMap::new(),
            errors: Vec::new(),
        }
    }

    fn phase(&mut self, phase: &SchedulePhase, ledger: &mut Ledger) {
        let starts = phase.starts_at.0 - SCHEDULE_NOW.0;
        match phase.kind {
            ScheduleActionKind::Burn => {
                self.drain();
                self.wait(starts);
                self.burn();
            }
            ScheduleActionKind::RedeemReset => self.redeem(phase, starts, ledger),
            ScheduleActionKind::SpendBalance => self.spend(phase, starts, ledger),
            ScheduleActionKind::Hold => self.hold(phase, ledger),
        }
    }

    fn hold(&mut self, phase: &SchedulePhase, ledger: &mut Ledger) {
        let expires = phase.ends_at.map(|at| at.0 - SCHEDULE_NOW.0);
        if !phase.reset_credits.is_empty() || phase.target_pct_per_hour.is_some() {
            self.errors.push(format!("executable hold: {phase:?}"));
        } else if !phase.held_reset_credits.is_empty()
            && phase.summary.starts_with("Spare reset")
            && expires.is_some()
            && phase
                .held_reset_credits
                .iter()
                .all(|credit| credit.count > 0 && self.expiry_of(credit.number) == expires)
        {
            for credit in &phase.held_reset_credits {
                *ledger.listed.entry(credit.number).or_default() += credit.count;
            }
        } else if let Some(expires) = expires
            && phase.held_reset_credits.is_empty()
            && self.case.credits.iter().any(|credit| {
                credit.expires == expires && cannot_reach_first_cap(self.case, credit)
            })
        {
            *ledger.held.entry(expires).or_default() += 1;
        } else {
            self.errors.push(format!("unexpected hold: {phase:?}"));
        }
    }

    fn redeem(&mut self, phase: &SchedulePhase, starts: i64, ledger: &mut Ledger) {
        if phase.summary.starts_with("Spare reset")
            || phase.reset_credits.is_empty()
            || !phase.held_reset_credits.is_empty()
            || phase
                .reset_credits
                .iter()
                .any(|credit| self.is_session(credit.number))
        {
            self.errors
                .push(format!("unexpected redemption: {phase:?}"));
            return;
        }
        for credit in &phase.reset_credits {
            *ledger.listed.entry(credit.number).or_default() += credit.count;
        }
        self.drain();
        self.wait(starts);
        for credit in &phase.reset_credits {
            let Some(expires) = self.expiry_of(credit.number) else {
                self.errors
                    .push(format!("phase names unknown reset {}", credit.number));
                continue;
            };
            for _ in 0..credit.count {
                self.pending.push_back((credit.number, expires));
            }
        }
        if self.strict && !self.blocked && self.left_secs > 0 {
            self.errors
                .push("a claim is made before the window is spent".to_owned());
        }
        self.claim_next();
    }

    fn spend(&mut self, phase: &SchedulePhase, starts: i64, ledger: &mut Ledger) {
        self.drain();
        self.wait(starts);
        self.t += DAY;
        let ends = phase.ends_at.map(|at| at.0 - SCHEDULE_NOW.0);
        let Some(expires) = ends.filter(|ends| self.case.balances.contains(ends)) else {
            self.errors
                .push(format!("balance phase ends_at {ends:?} matches no balance"));
            return;
        };
        ledger.spent.push(expires);
        if self.t > expires + TOLERANCE {
            self.errors
                .push(format!("balance due {expires} is spent by {}", self.t));
        }
    }

    fn check_coverage(&mut self, ledger: &Ledger) {
        for credit in self
            .case
            .credits
            .iter()
            .filter(|credit| credit.expires <= HORIZON)
        {
            let number = credit.index + 1;
            let seen = ledger.listed.get(&number).copied().unwrap_or(0);
            let expected = if cannot_reach_first_cap(self.case, credit) {
                let held = ledger.held.get(&credit.expires).copied().unwrap_or(0);
                if held != 1 {
                    self.errors.push(format!(
                        "infeasible reset {number} expires {} with {held} hold phases",
                        credit.expires
                    ));
                }
                0
            } else {
                credit.remaining
            };
            if seen != expected {
                self.errors.push(format!(
                    "reset {number} expires {}: expected {expected} executable or spare credits, found {seen}",
                    credit.expires
                ));
            }
        }
        for expires in self
            .case
            .balances
            .iter()
            .filter(|expires| **expires <= HORIZON)
        {
            if !ledger.spent.contains(expires) {
                self.errors
                    .push(format!("balance due {expires} has no phase"));
            }
        }
    }
}

fn follow(case: &Scenario, start: i64, phases: &[SchedulePhase], strict: bool) -> Vec<String> {
    let mut sim = Sim::new(case, start, strict);
    let mut ledger = Ledger {
        listed: BTreeMap::new(),
        held: BTreeMap::new(),
        spent: Vec::new(),
    };
    for phase in phases {
        sim.phase(phase, &mut ledger);
    }
    sim.drain();
    sim.check_coverage(&ledger);
    sim.errors
}

fn permute(
    items: &mut Vec<SchedulePhase>,
    size: usize,
    found: &mut dyn FnMut(&[SchedulePhase]) -> bool,
) -> bool {
    if size <= 1 {
        return found(items);
    }
    for index in 0..size {
        if permute(items, size - 1, found) {
            return true;
        }
        let other = if size.is_multiple_of(2) { index } else { 0 };
        items.swap(other, size - 1);
    }
    false
}

fn feasible_reordering(case: &Scenario, plan: &AccountSpendPlan) -> Option<Vec<String>> {
    let start = plan.start_by.0 - SCHEDULE_NOW.0;
    if plan.phases.len() > 6 || follow(case, start, &plan.phases, false).is_empty() {
        return None;
    }
    let mut items = plan.phases.clone();
    let size = items.len();
    let mut winner = None;
    permute(&mut items, size, &mut |order| {
        let ok = follow(case, start, order, true).is_empty();
        if ok {
            winner = Some(order.iter().map(|phase| phase.summary.clone()).collect());
        }
        ok
    });
    winner
}

fn describe(case: &Scenario, plan: &AccountSpendPlan, errors: &[String]) -> String {
    let phases: Vec<String> = plan
        .phases
        .iter()
        .map(|phase| {
            format!(
                "{:?} {}..{:?} {:?} {}",
                phase.kind,
                phase.starts_at.0 - SCHEDULE_NOW.0,
                phase.ends_at.map(|at| at.0 - SCHEDULE_NOW.0),
                phase.reset_credits,
                phase.summary
            )
        })
        .collect();
    format!(
        "seed {} start_by {}\n{case:#?}\nphases:\n  {}\nerrors:\n  {}",
        case.seed,
        plan.start_by.0 - SCHEDULE_NOW.0,
        phases.join("\n  "),
        errors.join("\n  ")
    )
}

#[test]
fn following_the_plan_from_its_start_meets_every_deadline() {
    let seeds = std::env::var("PLAN_PROPERTY_SEEDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(SCENARIOS);
    let first: u64 = std::env::var("PLAN_PROPERTY_FIRST")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut failures = Vec::new();
    let mut checked = 0_u64;
    let mut exhausted = 0_u64;
    for seed in first..first + seeds {
        let case = scenario(seed);
        let Some(plan) = plan_for(&case) else {
            continue;
        };
        if plan.start_by < plan.available_at {
            continue;
        }
        if plan.start_by.0 <= SCHEDULE_NOW.0 {
            let burn_fits = case.exhausted_overall
                || DAY - (case.used * 86_400.0).round() as i64 <= case.rollover;
            if !burn_fits {
                continue;
            }
            if let Some(order) = feasible_reordering(&case, &plan) {
                failures.push(format!(
                    "{}\nstart-now plan is not met but this order is:\n  {}",
                    describe(&case, &plan, &[]),
                    order.join("\n  ")
                ));
            }
            continue;
        }
        checked += 1;
        exhausted += u64::from(case.exhausted_overall);
        let errors = follow(&case, plan.start_by.0 - SCHEDULE_NOW.0, &plan.phases, false);
        if !errors.is_empty() {
            failures.push(describe(&case, &plan, &errors));
        }
    }
    assert!(
        checked >= seeds / 4 && exhausted >= seeds / 32,
        "only {checked} scenarios ({exhausted} behind an exhausted overall window) had a start_by"
    );
    assert!(
        failures.is_empty(),
        "{} of {checked} scenarios fail\n{}",
        failures.len(),
        failures
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n---\n")
    );
}

fn credit(kind: &'static str, expires: i64, remaining: u64, index: usize) -> Credit {
    Credit {
        kind,
        expires,
        remaining,
        index,
    }
}

fn assert_follows(case: &Scenario) {
    let plan = plan_for(case);
    assert!(plan.is_some(), "seed {} has no plan", case.seed);
    let Some(plan) = plan else { return };
    assert!(
        plan.start_by > SCHEDULE_NOW,
        "{}",
        describe(case, &plan, &[])
    );
    let errors = follow(case, plan.start_by.0 - SCHEDULE_NOW.0, &plan.phases, false);
    assert!(errors.is_empty(), "{}", describe(case, &plan, &errors));
}

fn pinned(exhausted_overall: bool, used: f64, rollover: i64) -> Scenario {
    Scenario {
        seed: 0,
        exhausted_overall,
        used,
        rollover,
        credits: Vec::new(),
        balances: Vec::new(),
    }
}

#[test]
fn a_balance_after_the_idle_gap_before_the_rollover_is_met() {
    assert_follows(&Scenario {
        credits: vec![credit("weekly", 50 * HOUR, 1, 0)],
        balances: vec![95 * HOUR],
        ..pinned(false, 1.0, 48 * HOUR)
    });
}

#[test]
fn two_balances_around_a_claim_chain_that_waits_for_the_rollover_are_met() {
    assert_follows(&Scenario {
        credits: vec![credit("weekly", 928_800, 2, 0)],
        balances: vec![828_000, 939_600],
        ..pinned(false, 1.0, 604_800)
    });
}

#[test]
fn a_scoped_claim_after_the_claim_that_lifts_the_cap_is_met() {
    assert_follows(&Scenario {
        credits: vec![
            credit("gemini", 2 * DAY, 1, 0),
            credit("full", 3 * DAY, 1, 1),
        ],
        ..pinned(true, 0.0, 5 * DAY)
    });
}

#[test]
fn two_clearing_credits_with_a_burn_between_them_are_met() {
    assert_follows(&Scenario {
        credits: vec![credit("full", 3 * DAY, 2, 0)],
        ..pinned(true, 0.0, 5 * DAY)
    });
}

#[test]
fn balances_around_a_claim_now_and_a_burn_after_the_rollover_are_met() {
    assert_follows(&Scenario {
        credits: vec![
            credit("weekly", 1_015_200, 1, 0),
            credit("weekly", 662_400, 2, 1),
        ],
        balances: vec![399_600, 561_600],
        ..pinned(false, 1.0, 500_400)
    });
}

#[test]
fn a_balance_due_before_the_rollover_waits_for_a_chain_of_claims_that_expire_sooner() {
    assert_follows(&Scenario {
        credits: vec![credit("full", 48 * HOUR, 3, 0)],
        balances: vec![105 * HOUR],
        ..pinned(true, 0.5, 107 * HOUR)
    });
}

#[test]
fn three_claims_around_burns_and_a_balance_are_met() {
    assert_follows(&Scenario {
        credits: vec![credit("full", 60 * HOUR, 3, 0)],
        balances: vec![112 * HOUR],
        ..pinned(true, 0.0, 120 * HOUR)
    });
}

#[test]
fn early_unreachable_grants_are_reported_beside_a_feasible_claim() {
    let case = Scenario {
        credits: vec![
            credit("weekly", 3 * HOUR, 2, 0),
            credit("weekly", 3 * HOUR, 1, 1),
            credit("weekly", 2 * DAY, 1, 2),
        ],
        ..pinned(false, 0.5, 5 * DAY)
    };
    assert_follows(&case);
    let rows = spend_priority_rows(&planning_view(&case));
    let hold = rows[0]
        .steps
        .iter()
        .find(|step| step.deadline_at == sat(3 * HOUR))
        .expect("held credits in priority");
    assert_eq!(hold.spendable, "3 ready weekly resets");
    assert!(hold.recommendation.contains("assumed pace"), "{hold:?}");
}
