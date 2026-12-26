// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_core::{
    Config, ConfigEdit, Hint, HintId, HintKind, HintNote, HintRange, HintTime, HintUrl, Hints,
    Provider, Timestamp,
};
use jackin_usage::AcquisitionMode;
use jackin_usage::accounts::{
    AccountPreferences, ConnectedAccount, Email, EmailSource, SnapshotBundle, UsageProvider,
};
use jackin_usage::dashboard::DashboardSettings;
use jackin_usage::view::{
    Ctx, HintStatus, SpendKind, SpendPriorityRow, StartState, UsageView, ViewFilter,
    build_from_bundle, render, spend_plan, spend_priority_lines, spend_priority_rows,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{OFFSET, Result};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;
const T: i64 = 1_797_724_800;
const ANNOUNCED: i64 = 1_797_658_860;
const LATER: i64 = 1_797_676_380;
const TUESDAY: i64 = 1_797_930_000;

const ONE: u128 = 1;
const TWO: u128 = 2;
const THREE: u128 = 3;
const CLAUDE: u128 = 4;
const BALANCE: u128 = 5;

fn weekly(used: f64, resets_at: i64) -> Value {
    json!({"kind": "consumption", "unit": "percent", "limit": 100.0, "used": used,
        "resets_at": resets_at, "window_seconds": WEEK})
}

fn weekly_requests(used: f64, resets_at: i64) -> Value {
    json!({"kind": "consumption", "unit": "requests", "limit": 100.0, "used": used,
        "resets_at": resets_at, "window_seconds": WEEK})
}

#[derive(Clone)]
struct Reading {
    id: u128,
    provider: UsageProvider,
    email: &'static str,
    identity: Option<&'static str>,
    fetched_at: i64,
    resources: Map<String, Value>,
    resets: Vec<Value>,
}

impl Reading {
    fn new(id: u128, provider: UsageProvider, email: &'static str) -> Reading {
        Reading {
            id,
            provider,
            email,
            identity: None,
            fetched_at: ANNOUNCED - HOUR,
            resources: Map::new(),
            resets: Vec::new(),
        }
    }

    fn with(mut self, key: &str, resource: Value) -> Reading {
        self.resources.insert(key.to_owned(), resource);
        self
    }

    fn codex(id: u128, email: &'static str, used: f64) -> Reading {
        Reading::new(id, UsageProvider::ChatGpt, email)
            .with("weekly", weekly(used, TUESDAY))
            .with(
                "session",
                json!({"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 10.0,
                    "resets_at": ANNOUNCED + 3 * HOUR, "window_seconds": 18_000}),
            )
    }

    fn fetched_at(mut self, at: i64) -> Reading {
        self.fetched_at = at;
        self
    }

    fn reset(self, expires_at: i64) -> Reading {
        self.reset_kind("weekly", expires_at)
    }

    fn reset_kind(mut self, kind: &str, expires_at: i64) -> Reading {
        self.resets
            .push(json!({"kind": kind, "expiresAt": expires_at,
            "remaining": 1, "usable": true}));
        self
    }
}

fn fleet() -> Vec<Reading> {
    vec![
        Reading::codex(ONE, "one@example.com", 1.0),
        Reading::codex(TWO, "two@example.com", 3.0),
        Reading::codex(THREE, "three@example.com", 42.0),
        Reading::new(CLAUDE, UsageProvider::Claude, "claude@example.com")
            .with("weekly", weekly(30.0, ANNOUNCED + 4 * DAY)),
        Reading::new(
            BALANCE,
            UsageProvider::OpenAiPlatform,
            "platform@example.com",
        )
        .with(
            "credits",
            json!({"kind": "balance", "currency": "USD", "available": 500.0,
                "expires_at": ANNOUNCED + 10 * DAY}),
        ),
    ]
}

fn bundle(readings: &[Reading], conceal_names: bool) -> Result<SnapshotBundle> {
    let mut bundle = SnapshotBundle {
        settings: DashboardSettings {
            conceal_names,
            ..DashboardSettings::default()
        },
        ..SnapshotBundle::default()
    };
    for (position, reading) in readings.iter().enumerate() {
        let id = Uuid::from_u128(reading.id);
        if let Some(identity) = reading.identity {
            bundle.identities.insert(id, identity.to_owned());
        }
        bundle.entries.push((
            (
                ConnectedAccount {
                    id,
                    provider: reading.provider,
                    email: Some(Email::parse(reading.email).ok_or("email")?),
                    email_source: Some(EmailSource::User),
                    label: reading.email.to_owned(),
                    position: i64::try_from(position)?,
                    preferences: AccountPreferences::default(),
                    acquisition: AcquisitionMode::PolledApi,
                },
                Some(reading.fetched_at),
                Some(json!({"resources": reading.resources, "resets": reading.resets})),
            ),
            None,
        ));
    }
    Ok(bundle)
}

struct Recorded {
    time: HintTime,
    kind: HintKind,
    accounts: Vec<u128>,
    provider: Provider,
}

impl Recorded {
    fn by_t() -> Recorded {
        Recorded::new(HintTime::By(Timestamp(T)))
    }

    fn new(time: HintTime) -> Recorded {
        Recorded {
            time,
            kind: HintKind::Unknown,
            accounts: vec![ONE, TWO, THREE],
            provider: Provider::Codex,
        }
    }

    fn hints(&self) -> Result<Hints> {
        let mut config = Config::empty();
        self.add_to(&mut config, "3f9a1c2e")?;
        Ok(config.hints().clone())
    }

    fn add_to(&self, config: &mut Config, id: &str) -> Result<()> {
        let accounts: BTreeSet<Uuid> = self
            .accounts
            .iter()
            .map(|id| Uuid::from_u128(*id))
            .collect();
        config.apply(ConfigEdit::AddHint {
            id: HintId::parse(id)?,
            hint: Box::new(Hint {
                provider: self.provider,
                accounts,
                time: self.time,
                zone: None,
                kind: self.kind,
                note: Some(HintNote::parse("Reset landing tomorrow by 4pm PST")?),
                url: Some(HintUrl::parse(
                    "https://x.com/thsottiaux/status/2134162240869916889",
                )?),
                created_at: Timestamp(ANNOUNCED),
            }),
        })?;
        Ok(())
    }
}

fn view_of(readings: &[Reading], hints: Hints, now: i64) -> Result<UsageView> {
    let filter = ViewFilter {
        hints,
        ..ViewFilter::default()
    };
    Ok(build_from_bundle(
        &bundle(readings, false)?,
        &filter,
        Timestamp(now),
        OFFSET,
    ))
}

fn plain_view(readings: &[Reading], now: i64) -> Result<UsageView> {
    view_of(readings, Hints::default(), now)
}

fn fresh_fleet_view(hints: Hints, now: i64) -> Result<UsageView> {
    let mut readings = fleet();
    for reading in &mut readings {
        reading.fetched_at = now;
    }
    view_of(&readings, hints, now)
}

fn rows_of(view: &UsageView, id: u128) -> Vec<SpendPriorityRow> {
    spend_priority_rows(view)
        .into_iter()
        .filter(|row| row.account_id == Uuid::from_u128(id))
        .collect()
}

fn row(view: &UsageView, id: u128) -> Result<SpendPriorityRow> {
    rows_of(view, id)
        .into_iter()
        .next()
        .ok_or_else(|| format!("no row for account {id}").into())
}

fn unranked(view: &UsageView, id: u128) -> Vec<SpendPriorityRow> {
    rows_of(view, id)
        .into_iter()
        .map(|mut row| {
            row.rank = 0;
            row.parallel_count = 0;
            row.run = String::new();
            row
        })
        .collect()
}

fn text_of(view: &UsageView) -> String {
    render::plain(&spend_priority_lines(view, &Ctx::new(160)))
}

fn status(view: &UsageView) -> Result<HintStatus> {
    Ok(view.expected_resets.first().ok_or("no hint listed")?.status)
}

#[test]
fn the_announced_reset_ranks_the_three_openai_accounts_first() -> Result<()> {
    for now in [ANNOUNCED, LATER] {
        let before = fresh_fleet_view(Hints::default(), now)?;
        assert_eq!(rows_of(&before, ONE)[0].deadline_at, Timestamp(TUESDAY));
        let view = fresh_fleet_view(Recorded::by_t().hints()?, now)?;
        let rows = spend_priority_rows(&view);
        let leaders: Vec<_> = rows
            .iter()
            .take(3)
            .map(|row| {
                (
                    row.account_id.as_u128(),
                    row.rank,
                    row.start,
                    row.deadline_at,
                )
            })
            .collect();
        let top = |id| (id, 1, StartState::Now, Timestamp(T));
        assert_eq!(leaders, [top(ONE), top(TWO), top(THREE)], "now {now}");
        assert!(rows[3..].iter().all(|row| row.rank > 1), "{rows:?}");
        for id in [CLAUDE, BALANCE] {
            assert_eq!(unranked(&view, id), unranked(&before, id), "account {id}");
        }
        assert!(row(&view, CLAUDE)?.expected.is_none());
    }
    let text = text_of(&view_of(&fleet(), Recorded::by_t().hints()?, ANNOUNCED)?);
    for shown in [
        "An expected reset you recorded counts as the deadline.",
        "expected reset 3f9a1c2e",
        "your hint · provider reset Tue 22 Dec 16:00",
        "Expected resets (1)",
        "3f9a1c2e  OpenAI · by Sun 20 Dec 07:00 (+07), in 18h 19m · assumed refill, may land earlier",
        "Reset landing tomorrow by 4pm PST",
        "https://x.com/thsottiaux/status/2134162240869916889",
    ] {
        assert!(text.contains(shown), "{shown}\n{text}");
    }
    Ok(())
}

#[test]
fn each_time_form_sets_the_deadline_and_only_uncertain_forms_start_at_once() -> Result<()> {
    let start = |time, now| -> Result<(Timestamp, StartState)> {
        let view = fresh_fleet_view(Recorded::new(time).hints()?, now)?;
        let row = row(&view, THREE)?;
        Ok((row.deadline_at, row.start))
    };
    let deadline = Timestamp(T);
    assert_eq!(
        start(HintTime::At(deadline), ANNOUNCED)?,
        (deadline, StartState::By)
    );
    for time in [HintTime::By(deadline), HintTime::Around(deadline)] {
        assert_eq!(
            start(time, ANNOUNCED)?,
            (deadline, StartState::Now),
            "{time:?}"
        );
    }
    for time in [HintTime::By(deadline), HintTime::Around(deadline)] {
        for (now, state) in [(T - DAY - 1, StartState::By), (T - DAY, StartState::Now)] {
            assert_eq!(start(time, now)?, (deadline, state), "{time:?} at {now}");
        }
    }

    let from = Timestamp(T - 2 * HOUR);
    let between = HintTime::Between(HintRange::new(from, deadline).ok_or("range")?);
    assert_eq!(start(between, ANNOUNCED)?, (from, StartState::Now));
    let far = Timestamp(ANNOUNCED + 3 * DAY);
    let ahead = HintTime::Between(HintRange::new(far, Timestamp(far.0 + HOUR)).ok_or("range")?);
    assert_eq!(start(ahead, ANNOUNCED)?, (far, StartState::By));
    assert_eq!(start(between, T - HOUR)?, (deadline, StartState::Now));
    assert_eq!(
        start(between, T)?,
        (Timestamp(TUESDAY), StartState::By),
        "between stops ordering after its end"
    );
    Ok(())
}

#[test]
fn an_uncertain_hint_can_start_spending_before_the_selected_hint_requires_it() -> Result<()> {
    let deadline = Timestamp(ANNOUNCED + 20 * HOUR);
    let exact = Recorded::new(HintTime::At(deadline));
    let uncertain_time = HintTime::By(Timestamp(ANNOUNCED + 21 * HOUR));
    for (exact_id, uncertain_id) in [("3f9a1c2e", "4f9a1c2e"), ("4f9a1c2e", "3f9a1c2e")] {
        let mut config = Config::empty();
        exact.add_to(&mut config, exact_id)?;
        let fixed = row(
            &fresh_fleet_view(config.hints().clone(), ANNOUNCED)?,
            THREE,
        )?;
        assert_eq!(fixed.start, StartState::By);
        let mut unrelated = Recorded::new(uncertain_time);
        unrelated.accounts = vec![ONE];
        unrelated.add_to(&mut config, "5f9a1c2e")?;
        assert_eq!(
            row(
                &fresh_fleet_view(config.hints().clone(), ANNOUNCED)?,
                THREE,
            )?
            .start,
            StartState::By
        );

        Recorded::new(uncertain_time).add_to(&mut config, uncertain_id)?;
        let joint = row(
            &fresh_fleet_view(config.hints().clone(), ANNOUNCED)?,
            THREE,
        )?;
        assert_eq!(joint.deadline_at, deadline);
        assert_eq!(
            joint.expected.ok_or("no expected mark")?.hint.as_str(),
            exact_id
        );
        assert_eq!(joint.start, StartState::Now);
    }
    Ok(())
}

#[test]
fn a_passed_hint_stops_ordering_and_reads_unconfirmed() -> Result<()> {
    let hints = Recorded::by_t().hints()?;
    let during = view_of(&fleet(), hints.clone(), T - 1)?;
    assert_eq!(status(&during)?, HintStatus::Active);
    assert_eq!(row(&during, ONE)?.deadline_at, Timestamp(T));

    let after = fresh_fleet_view(hints, T)?;
    assert_eq!(status(&after)?, HintStatus::Unconfirmed);
    let plain_rows = spend_priority_rows(&fresh_fleet_view(Hints::default(), T)?);
    let mut after_rows = spend_priority_rows(&after);
    let covered = [ONE, TWO, THREE].map(Uuid::from_u128);
    for (actual, baseline) in after_rows.iter_mut().zip(&plain_rows) {
        if !covered.contains(&actual.account_id) {
            continue;
        }
        assert!(actual.recommendation.contains("up to 70%"), "{actual:?}");
        assert!(actual.start_by > baseline.start_by, "{actual:?}");
        let pace = actual.required_pct_per_hour.ok_or("no reserve pace")?;
        let full_pace = baseline.required_pct_per_hour.ok_or("no full pace")?;
        assert!(pace > 0.0 && pace < full_pace, "{actual:?}");
        actual.start_by = baseline.start_by;
        actual.required_pct_per_hour = baseline.required_pct_per_hour;
        actual.recommendation.clone_from(&baseline.recommendation);
        for (step, baseline_step) in actual.steps.iter_mut().zip(&baseline.steps) {
            assert!(step.recommendation.contains("up to 70%"), "{step:?}");
            step.recommendation
                .clone_from(&baseline_step.recommendation);
        }
    }
    assert_eq!(after_rows, plain_rows);
    let text = text_of(&after);
    for shown in [
        "time passed · assumed refill",
        "not reported yet, run jackin usage refresh, or jackin usage hint rm 3f9a1c2e",
    ] {
        assert!(text.contains(shown), "{shown}\n{text}");
    }
    assert!(!text.contains("(your hint)"), "{text}");
    Ok(())
}

#[test]
fn a_credit_hint_is_listed_and_moves_nothing() -> Result<()> {
    let recorded = Recorded {
        kind: HintKind::Credit,
        ..Recorded::by_t()
    };
    let view = view_of(&fleet(), recorded.hints()?, ANNOUNCED)?;
    assert_eq!(
        spend_priority_rows(&view),
        spend_priority_rows(&plain_view(&fleet(), ANNOUNCED)?)
    );
    assert_eq!(status(&view)?, HintStatus::Active);
    let text = text_of(&view);
    assert!(
        text.contains("saved reset, order unchanged, may land earlier"),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_hint_not_before_the_provider_reset_changes_no_row() -> Result<()> {
    let before = spend_priority_rows(&plain_view(&fleet(), ANNOUNCED)?);
    for at in [TUESDAY, TUESDAY + DAY] {
        let view = view_of(
            &fleet(),
            Recorded::new(HintTime::By(Timestamp(at))).hints()?,
            ANNOUNCED,
        )?;
        assert_eq!(spend_priority_rows(&view), before, "{at}");
        assert_eq!(view.expected_resets.len(), 1);
    }
    let earlier = view_of(
        &fleet(),
        Recorded::new(HintTime::By(Timestamp(TUESDAY - 1))).hints()?,
        ANNOUNCED,
    )?;
    assert_eq!(row(&earlier, ONE)?.deadline_at, Timestamp(TUESDAY - 1));
    Ok(())
}

#[test]
fn a_hint_for_one_account_leaves_the_others_alone() -> Result<()> {
    let recorded = Recorded {
        accounts: vec![TWO],
        ..Recorded::by_t()
    };
    let view = view_of(&fleet(), recorded.hints()?, ANNOUNCED)?;
    let before = plain_view(&fleet(), ANNOUNCED)?;
    assert_eq!(row(&view, TWO)?.deadline_at, Timestamp(T));
    for id in [ONE, THREE, CLAUDE, BALANCE] {
        assert_eq!(unranked(&view, id), unranked(&before, id), "account {id}");
    }
    assert_eq!(
        view.expected_resets[0].accounts,
        ["two@example.com".to_owned()]
    );
    Ok(())
}

#[test]
fn a_capped_account_and_a_meter_without_a_window_keep_their_dates() -> Result<()> {
    let readings = vec![
        Reading::codex(ONE, "one@example.com", 1.0),
        Reading::codex(TWO, "two@example.com", 100.0)
            .fetched_at(ANNOUNCED)
            .reset(T - 6 * HOUR),
        Reading::new(THREE, UsageProvider::ChatGpt, "three@example.com").with(
            "weekly",
            json!({"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 10.0}),
        ),
    ];
    let view = view_of(&readings, Recorded::by_t().hints()?, ANNOUNCED)?;
    let before = plain_view(&readings, ANNOUNCED)?;
    assert_eq!(
        row(&view, ONE)?.deadline_at,
        Timestamp(T),
        "positive control"
    );
    assert_eq!(unranked(&view, TWO), unranked(&before, TWO));
    assert!(!unranked(&view, TWO).is_empty());
    assert!(
        rows_of(&view, THREE).is_empty(),
        "{:?}",
        rows_of(&view, THREE)
    );
    Ok(())
}

#[test]
fn a_hint_moves_the_week_and_neither_the_session_nor_prepaid_credit() -> Result<()> {
    let readings = vec![
        Reading::codex(ONE, "one@example.com", 20.0)
            .with(
                "session",
                json!({"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 10.0,
                    "resets_at": T + HOUR, "window_seconds": 18_000}),
            )
            .with(
                "prepaidCredits",
                json!({"kind": "balance", "unit": "usd", "exponent": 2, "available": 50000.0,
                    "expires_at": ANNOUNCED + 10 * DAY}),
            ),
    ];
    let marked = |now| -> Result<Vec<(String, bool)>> {
        let view = view_of(&readings, Recorded::by_t().hints()?, now)?;
        let (_, account) = view.accounts().next().ok_or("no account")?;
        Ok(account
            .meters()
            .map(|meter| (meter.key.clone(), meter.expected.is_some()))
            .collect())
    };
    let mut found = marked(ANNOUNCED)?;
    found.sort();
    assert_eq!(
        found,
        [("session".to_owned(), false), ("weekly".to_owned(), true)]
    );

    let balances = |view: &UsageView| -> Vec<SpendPriorityRow> {
        unranked(view, ONE)
            .into_iter()
            .filter(|row| row.deadline_at == Timestamp(ANNOUNCED + 10 * DAY))
            .collect()
    };
    let view = view_of(&readings, Recorded::by_t().hints()?, ANNOUNCED)?;
    let before = plain_view(&readings, ANNOUNCED)?;
    assert_eq!(balances(&before).len(), 1);
    assert_eq!(balances(&view), balances(&before));
    Ok(())
}

#[test]
fn an_account_stays_marked_when_an_earlier_window_wins_the_pick() -> Result<()> {
    let readings = vec![
        Reading::codex(ONE, "one@example.com", 20.0)
            .fetched_at(ANNOUNCED)
            .with("weekly", weekly_requests(20.0, TUESDAY))
            .with(
                "monthly",
                json!({"kind": "consumption", "unit": "requests", "limit": 100.0, "used": 50.0,
                    "resets_at": ANNOUNCED + 10 * HOUR, "window_seconds": 30 * DAY}),
            ),
    ];
    let view = view_of(&readings, Recorded::by_t().hints()?, ANNOUNCED)?;
    let row = row(&view, ONE)?;
    assert_eq!(row.deadline_at, Timestamp(ANNOUNCED + 10 * HOUR));
    assert_eq!(row.start, StartState::Now);
    let mark = row.expected.ok_or("unmarked")?;
    assert_eq!(mark.provider_resets_at, Some(Timestamp(TUESDAY)));
    Ok(())
}

#[test]
fn saved_resets_are_kept_until_after_the_expected_reset_unless_they_expire_first() -> Result<()> {
    let plans = |expires: i64, used: f64, hinted: bool| -> Result<(Timestamp, Vec<String>)> {
        let readings = vec![
            Reading::codex(ONE, "one@example.com", used)
                .fetched_at(ANNOUNCED)
                .reset(expires),
        ];
        let view = if hinted {
            view_of(&readings, Recorded::by_t().hints()?, ANNOUNCED)?
        } else {
            plain_view(&readings, ANNOUNCED)?
        };
        let row = row(&view, ONE)?;
        Ok((
            row.deadline_at,
            row.steps
                .into_iter()
                .map(|step| step.recommendation)
                .collect(),
        ))
    };
    let kept = |plan: &String| plan.contains("Keep until after the expected reset; claim at cap");

    for expires in [T - HOUR, T + DAY - 1] {
        let (_, hinted) = plans(expires, 20.0, true)?;
        assert!(!hinted.iter().any(kept), "{expires}: {hinted:?}");
    }
    for (expires, waits) in [(T + 2 * DAY - 1, false), (T + 2 * DAY, true)] {
        let mut reading = Reading::codex(ONE, "one@example.com", 100.0)
            .fetched_at(ANNOUNCED)
            .reset(expires);
        for saved in &mut reading.resets {
            saved["remaining"] = json!(2);
        }
        let view = view_of(&[reading], Recorded::by_t().hints()?, ANNOUNCED)?;
        let row = row(&view, ONE)?;
        let held = row.steps.iter().any(|step| kept(&step.recommendation));
        assert_eq!(held, waits, "two resets, {expires}");
    }
    for (ends, fitting) in [
        (&[25, 26][..], 1),
        (&[26, 70], 2),
        (&[25, 26, 70], 2),
        (&[25, 26, 27, 49], 2),
    ] {
        let reading = ends.iter().fold(
            Reading::codex(ONE, "one@example.com", 100.0).fetched_at(ANNOUNCED),
            |reading, end| reading.reset(T + end * HOUR),
        );
        let view = view_of(&[reading], Recorded::by_t().hints()?, ANNOUNCED)?;
        let steps = row(&view, ONE)?.steps;
        let held = steps.iter().filter(|step| kept(&step.recommendation));
        assert_eq!(held.count(), fitting, "{ends:?}: {steps:?}");
    }
    let (deadline, hinted) = plans(T + DAY, 20.0, true)?;
    assert_eq!(deadline, Timestamp(T));
    assert!(hinted.iter().any(kept), "{hinted:?}");

    let (_, unhinted) = plans(T + 3 * DAY, 100.0, false)?;
    assert!(
        unhinted.iter().any(|plan| plan.contains("Claim")),
        "{unhinted:?}"
    );
    let (deadline, hinted) = plans(T + 3 * DAY, 100.0, true)?;
    assert_eq!(
        deadline,
        Timestamp(T + 3 * DAY),
        "a capped account keeps its date"
    );
    assert_eq!(hinted.len(), 1, "{hinted:?}");
    assert!(hinted.iter().all(kept), "{hinted:?}");
    Ok(())
}

#[test]
fn only_the_saved_reset_that_fits_is_held_when_two_kinds_share_an_expiry() -> Result<()> {
    for (hours_after_hint, held_count) in [(25, 1), (48, 2)] {
        let expires = T + hours_after_hint * HOUR;
        let readings = [Reading::codex(ONE, "one@example.com", 100.0)
            .fetched_at(ANNOUNCED)
            .reset_kind("full", expires)
            .reset(expires)];
        let view = view_of(&readings, Recorded::by_t().hints()?, ANNOUNCED)?;
        let steps = row(&view, ONE)?.steps;
        let mut saved: Vec<_> = steps
            .iter()
            .filter(|step| step.kind == SpendKind::ResetCredit)
            .collect();
        saved.sort_unstable_by(|left, right| left.spendable.cmp(&right.spendable));
        let labels: Vec<_> = saved.iter().map(|step| step.spendable.as_str()).collect();
        assert_eq!(labels, ["1 ready full reset", "1 ready weekly reset"]);
        assert!(
            saved
                .iter()
                .all(|step| step.deadline_at == Timestamp(expires))
        );
        let held = saved
            .iter()
            .filter(|step| {
                step.recommendation
                    .contains("Keep until after the expected reset")
            })
            .count();
        let claimable = saved
            .iter()
            .filter(|step| step.recommendation.contains("Claim"))
            .count();
        assert_eq!(held, held_count, "{steps:?}");
        assert_eq!(claimable, 2 - held_count, "{steps:?}");
    }
    Ok(())
}

#[test]
fn a_model_window_is_not_marked_by_the_hint_of_another_one() -> Result<()> {
    for other in ["3p-weekly", "gemini-argon-wtu-weekly"] {
        let readings = vec![
            Reading::new(ONE, UsageProvider::Antigravity, "one@example.com")
                .with("gemini-weekly", weekly(95.0, TUESDAY))
                .with(other, weekly(20.0, T - HOUR)),
        ];
        let mut recorded = Recorded::by_t();
        recorded.provider = Provider::Antigravity;
        recorded.accounts = vec![ONE];
        let view = view_of(&readings, recorded.hints()?, ANNOUNCED)?;
        let rows: Vec<_> = spend_priority_rows(&view)
            .into_iter()
            .filter(|row| row.deadline_at == Timestamp(T - HOUR))
            .collect();
        assert_eq!(rows.len(), 1, "{other}: {rows:?}");
        assert!(rows[0].expected.is_none(), "{other}: {rows:?}");
    }
    Ok(())
}

#[test]
fn a_saved_reset_waits_for_the_end_of_a_hinted_range() -> Result<()> {
    let until = T + 2 * DAY;
    let range = HintRange::new(Timestamp(T), Timestamp(until)).ok_or("range")?;
    let hints = Recorded::new(HintTime::Between(range)).hints()?;
    for (expires, kept) in [(until + DAY - 1, false), (until + DAY, true)] {
        let readings = vec![
            Reading::codex(ONE, "one@example.com", 20.0)
                .fetched_at(ANNOUNCED)
                .reset(expires),
        ];
        let view = view_of(&readings, hints.clone(), ANNOUNCED)?;
        let waits = spend_plan(&view).iter().any(|plan| {
            plan.phases.iter().any(|phase| {
                phase
                    .summary
                    .contains("Keep until after the expected reset")
                    && phase.starts_at == Timestamp(until)
            })
        });
        assert_eq!(waits, kept, "{expires}");
    }
    Ok(())
}

#[test]
fn concealed_names_also_hide_the_note_and_the_link() -> Result<()> {
    let filter = ViewFilter {
        hints: Recorded::by_t().hints()?,
        ..ViewFilter::default()
    };
    for (conceal, shown) in [(false, true), (true, false)] {
        let view = build_from_bundle(
            &bundle(&fleet(), conceal)?,
            &filter,
            Timestamp(ANNOUNCED),
            OFFSET,
        );
        let text = text_of(&view);
        assert!(text.contains("Expected resets (1)"), "{text}");
        assert_eq!(text.contains("Reset landing"), shown, "{text}");
        assert_eq!(text.contains("x.com/thsottiaux"), shown, "{text}");
        let reset = &view.expected_resets[0];
        assert_eq!(reset.note.is_some(), shown);
        assert_eq!(reset.url.is_some(), shown);
        assert_eq!(
            reset.accounts.iter().any(|label| label.contains('@')),
            shown
        );
    }
    Ok(())
}

#[test]
fn a_model_window_keeps_the_mark_of_the_overall_week() -> Result<()> {
    let readings = vec![
        Reading::new(ONE, UsageProvider::Claude, "one@example.com")
            .fetched_at(ANNOUNCED)
            .with("weekly", weekly_requests(50.0, TUESDAY))
            .with("opus", weekly_requests(20.0, T - HOUR)),
    ];
    let mut recorded = Recorded::by_t();
    recorded.provider = Provider::Claude;
    recorded.accounts = vec![ONE];
    let view = view_of(&readings, recorded.hints()?, ANNOUNCED)?;
    let row = row(&view, ONE)?;
    assert_eq!(row.deadline_at, Timestamp(T - HOUR));
    let mark = row.expected.ok_or("unmarked")?;
    assert_eq!(mark.provider_resets_at, Some(Timestamp(TUESDAY)));
    Ok(())
}
