// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, VecDeque};

use jackin_usage::accounts::UsageProvider;
use jackin_usage::view::{
    AccountSpendPlan, Note, ResetCredit, ResetStatus, Role, ScheduleActionKind, spend_plan,
};

use super::schedule::{
    DAY, HOUR, SCHEDULE_NOW, USD, s_account, s_balance, s_group, s_meter, s_view, sat,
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
    used: f64,
    rollover: i64,
    credits: Vec<Credit>,
    balances: Vec<i64>,
}

fn scenario(seed: u64) -> Scenario {
    let mut rng = Rng(seed);
    let used = rng.pick(&USES).unwrap_or(0.0);
    let rollover = rng.hours(1, 7 * 24);
    let mut credits = Vec::new();
    for index in 0..rng.below(4) {
        let expires = if rng.below(3) == 0 {
            rng.hours(3, 298)
        } else {
            rng.pick(&EXPIRIES).unwrap_or(3 * HOUR)
        };
        credits.push(Credit {
            kind: "weekly",
            expires,
            remaining: 1 + u64::try_from(rng.below(2)).unwrap_or(0),
            index,
        });
    }
    if rng.below(4) == 0 {
        credits.push(Credit {
            kind: "session",
            expires: rng.pick(&EXPIRIES).unwrap_or(3 * HOUR),
            remaining: 1,
            index: credits.len(),
        });
    }
    let mut balances: Vec<i64> = (0..rng.below(3)).map(|_| rng.hours(36, 684)).collect();
    balances.sort_unstable();
    balances.dedup();
    Scenario {
        seed,
        used,
        rollover,
        credits,
        balances,
    }
}

fn plan_for(case: &Scenario) -> Option<AccountSpendPlan> {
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
    let view = s_view(vec![s_group(
        UsageProvider::ChatGpt,
        vec![s_account(
            1,
            "property",
            notes,
            vec![s_meter(
                "Weekly",
                Role::Overall,
                case.used,
                sat(case.rollover),
            )],
        )],
    )]);
    spend_plan(&view).into_iter().next()
}

struct Sim<'a> {
    case: &'a Scenario,
    t: i64,
    left_secs: i64,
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
        self.left_secs = DAY;
        *self.claimed.entry(number).or_default() += 1;
        true
    }

    fn burn(&mut self) {
        loop {
            self.roll();
            let end = self.t + self.left_secs;
            if end > self.rollover {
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
        if !self.pending.is_empty() {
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

fn follow(case: &Scenario, plan: &AccountSpendPlan) -> Vec<String> {
    let used_secs = (case.used * 86_400.0).round() as i64;
    let mut sim = Sim {
        case,
        t: plan.start_by.0 - SCHEDULE_NOW.0,
        left_secs: DAY - used_secs,
        rollover: case.rollover,
        pending: VecDeque::new(),
        claimed: BTreeMap::new(),
        errors: Vec::new(),
    };
    let mut spent = Vec::new();
    let mut listed: BTreeMap<usize, u64> = BTreeMap::new();
    for phase in &plan.phases {
        let starts = phase.starts_at.0 - SCHEDULE_NOW.0;
        match phase.kind {
            ScheduleActionKind::Burn => {
                sim.drain();
                sim.wait(starts);
                sim.burn();
            }
            ScheduleActionKind::RedeemReset => {
                for credit in &phase.reset_credits {
                    *listed.entry(credit.number).or_default() += credit.count;
                }
                let spare = phase.summary.starts_with("Spare reset")
                    || phase
                        .reset_credits
                        .iter()
                        .all(|credit| sim.is_session(credit.number));
                if spare {
                    continue;
                }
                sim.drain();
                sim.wait(starts);
                for credit in &phase.reset_credits {
                    let Some(expires) = sim.expiry_of(credit.number) else {
                        sim.errors
                            .push(format!("phase names unknown reset {}", credit.number));
                        continue;
                    };
                    for _ in 0..credit.count {
                        sim.pending.push_back((credit.number, expires));
                    }
                }
                sim.claim_next();
            }
            ScheduleActionKind::SpendBalance => {
                sim.drain();
                sim.wait(starts);
                sim.t += DAY;
                let ends = phase.ends_at.map(|at| at.0 - SCHEDULE_NOW.0);
                match ends.filter(|ends| case.balances.contains(ends)) {
                    Some(expires) => {
                        spent.push(expires);
                        if sim.t > expires + TOLERANCE {
                            sim.errors
                                .push(format!("balance due {expires} is spent by {}", sim.t));
                        }
                    }
                    None => sim
                        .errors
                        .push(format!("balance phase ends_at {ends:?} matches no balance")),
                }
            }
        }
    }
    sim.drain();
    for credit in case
        .credits
        .iter()
        .filter(|credit| credit.expires <= HORIZON)
    {
        let number = credit.index + 1;
        let seen = listed.get(&number).copied().unwrap_or(0);
        if seen != credit.remaining {
            sim.errors.push(format!(
                "reset {number} expires {} with {} credits and the plan lists {seen}",
                credit.expires, credit.remaining
            ));
        }
    }
    for expires in case.balances.iter().filter(|expires| **expires <= HORIZON) {
        if !spent.contains(expires) {
            sim.errors
                .push(format!("balance due {expires} has no phase"));
        }
    }
    sim.errors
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
    let mut failures = Vec::new();
    let mut checked = 0_u64;
    for seed in 0..SCENARIOS {
        let case = scenario(seed);
        let Some(plan) = plan_for(&case) else {
            continue;
        };
        if plan.start_by.0 <= SCHEDULE_NOW.0 || plan.start_by < plan.available_at {
            continue;
        }
        checked += 1;
        let errors = follow(&case, &plan);
        if !errors.is_empty() {
            failures.push(describe(&case, &plan, &errors));
        }
    }
    assert!(
        checked >= SCENARIOS / 4,
        "only {checked} scenarios had a start_by"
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
