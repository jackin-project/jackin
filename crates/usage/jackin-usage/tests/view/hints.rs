// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_core::{
    Config, ConfigEdit, Hint, HintId, HintKind, HintNote, HintRange, HintTime, HintUrl, Hints,
    Provider, Timestamp,
};
use jackin_testkit::assert_golden;
use jackin_usage::AcquisitionMode;
use jackin_usage::accounts::{
    AccountPreferences, ConnectedAccount, Email, EmailSource, SnapshotBundle, UsageProvider,
};
use jackin_usage::dashboard::DashboardSettings;
use jackin_usage::view::{
    Ctx, HintStatus, SpendKind, SpendPriorityRow, StartState, UsageView, ViewFilter,
    build_from_bundle, render, spend_plan, spend_priority_rows,
};
use jackin_usage::view::{Report, report};
use serde_json::{Map, Value, json};
use unicode_width::UnicodeWidthStr;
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
        self.notice(
            config,
            id,
            "Reset landing tomorrow by 4pm PST",
            "https://x.com/thsottiaux/status/2134162240869916889",
        )
    }

    fn notice(&self, config: &mut Config, id: &str, note: &str, url: &str) -> Result<()> {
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
                note: Some(HintNote::parse(note)?),
                url: Some(HintUrl::parse(url)?),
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
    render::plain(&report(view, &Ctx::new(160), Report::Usage))
}

fn status(view: &UsageView) -> Result<HintStatus> {
    Ok(view.expected_resets.first().ok_or("no hint listed")?.status)
}

#[test]
fn the_announced_reset_ranks_the_three_openai_accounts_first() -> Result<()> {
    for now in [ANNOUNCED, LATER] {
        let before = plain_view(&fleet(), now)?;
        assert_eq!(rows_of(&before, ONE)[0].deadline_at, Timestamp(TUESDAY));
        let view = view_of(&fleet(), Recorded::by_t().hints()?, now)?;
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
        "Announcements (your hints)",
        "OpenAI · assumed refill by Sun 20 Dec 07:00 · within 18h 19m",
        "3f9a1c2e",
        "until … hint: your hint, not the provider",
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
        let view = view_of(&fleet(), Recorded::new(time).hints()?, now)?;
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
    let readings = fleet();
    let deadline = Timestamp(ANNOUNCED + 20 * HOUR);
    let exact = Recorded::new(HintTime::At(deadline));
    let uncertain_time = HintTime::By(Timestamp(ANNOUNCED + 21 * HOUR));
    for (exact_id, uncertain_id) in [("3f9a1c2e", "4f9a1c2e"), ("4f9a1c2e", "3f9a1c2e")] {
        let mut config = Config::empty();
        exact.add_to(&mut config, exact_id)?;
        let fixed = row(
            &view_of(&readings, config.hints().clone(), ANNOUNCED)?,
            THREE,
        )?;
        assert_eq!(fixed.start, StartState::By);
        let mut unrelated = Recorded::new(uncertain_time);
        unrelated.accounts = vec![ONE];
        unrelated.add_to(&mut config, "5f9a1c2e")?;
        assert_eq!(
            row(
                &view_of(&readings, config.hints().clone(), ANNOUNCED)?,
                THREE,
            )?
            .start,
            StartState::By
        );

        Recorded::new(uncertain_time).add_to(&mut config, uncertain_id)?;
        let joint = row(
            &view_of(&readings, config.hints().clone(), ANNOUNCED)?,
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

    let after = view_of(&fleet(), hints, T)?;
    assert_eq!(status(&after)?, HintStatus::Unconfirmed);
    assert_eq!(
        spend_priority_rows(&after),
        spend_priority_rows(&plain_view(&fleet(), T)?)
    );
    let text = text_of(&after);
    for shown in [
        "time passed, not reported yet",
        "jackin usage refresh",
        "jackin usage hint rm 3f9a1c2e",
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
    assert!(text.contains("saved reset"), "{text}");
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
        Reading::codex(TWO, "two@example.com", 100.0).reset(T - 6 * HOUR),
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
    let readings = vec![Reading::codex(ONE, "one@example.com", 20.0).with(
        "monthly",
        json!({"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 50.0,
                "resets_at": ANNOUNCED + 10 * HOUR, "window_seconds": 30 * DAY}),
    )];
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
        let readings = vec![Reading::codex(ONE, "one@example.com", used).reset(expires)];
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
        let mut reading = Reading::codex(ONE, "one@example.com", 100.0).reset(expires);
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
            Reading::codex(ONE, "one@example.com", 100.0),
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
        let readings = vec![Reading::codex(ONE, "one@example.com", 20.0).reset(expires)];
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
        assert!(text.contains("Announcements (your hints)"), "{text}");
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
            .with("weekly", weekly(50.0, TUESDAY))
            .with("opus", weekly(20.0, T - HOUR)),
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

const NORTH: &str = "north@example.test";
const SOUTH: &str = "south@example.test";
const LINK: &str = "https://status.example.test/weekly/scheduled-maintenance-and-capacity";

fn announcements_view(conceal: bool, landed: &[u128], now: i64) -> Result<UsageView> {
    let readings = [
        Reading::codex(ONE, NORTH, 34.0),
        Reading::codex(TWO, SOUTH, 80.0),
        Reading::new(CLAUDE, UsageProvider::Claude, "west@example.test")
            .with("weekly", weekly(30.0, TUESDAY)),
    ];
    let mut bundle = bundle(&readings, conceal)?;
    for ((account, _, snapshot), _) in &mut bundle.entries {
        if landed.contains(&account.id.as_u128()) {
            snapshot.as_mut().ok_or("snapshot")?["provider_resets"] =
                json!({"weekly": ANNOUNCED + 1});
        }
    }
    let mut config = Config::empty();
    let mut hint = Recorded::by_t();
    hint.kind = HintKind::Refill;
    hint.accounts = vec![ONE, TWO];
    hint.notice(&mut config, "a1b2c3d4", "Capacity reset", LINK)?;
    hint.notice(
        &mut config,
        "e5f60718",
        "Maintenance ends",
        "https://status.example.test/end",
    )?;
    Ok(build_from_bundle(
        &bundle,
        &ViewFilter {
            hints: config.hints().clone(),
            ..ViewFilter::default()
        },
        Timestamp(now),
        OFFSET,
    ))
}

fn dashboard(view: &UsageView, width: u16, kind: Report) -> String {
    let text = render::plain(&report(view, &Ctx::new(width), kind));
    assert!(
        text.lines().all(|line| line.width() <= usize::from(width)),
        "{text}"
    );
    text
}

fn announcements(text: &str) -> Result<&str> {
    Ok(text
        .split_once("Announcements (your hints)")
        .ok_or("missing announcements")?
        .1
        .split("\n\n")
        .next()
        .ok_or("empty announcements")?)
}

#[test]
fn grouped_provider_announcements_render_once_and_fit_80_and_120() -> Result<()> {
    let view = announcements_view(false, &[], ANNOUNCED)?;
    for width in [80, 120] {
        let text = dashboard(&view, width, Report::Usage);
        let block = announcements(&text)?;
        assert_eq!(
            block,
            announcements(&dashboard(&view, width, Report::Snapshot))?
        );
        assert_eq!(block.matches("OpenAI").count(), 1);
        assert_eq!(block.matches("within 18h 19m").count(), 1);
        assert!(
            block.contains(NORTH) && block.contains(SOUTH) && !block.contains("west@example.test")
        );
        let flat = block
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace(" · ", " ");
        assert!(
            flat.contains(&format!("a1b2c3d4 Capacity reset {LINK}")),
            "{block}"
        );
        assert!(flat.contains("e5f60718 Maintenance ends https://status.example.test/end"));
        assert!(!text.contains("expected reset a1b2c3d4"));
        let subs = text.split_once("Subscriptions").ok_or("subscriptions")?.1;
        assert_eq!(subs.matches("hint ").count(), 2, "{subs}");
        assert!(subs.contains("Tue 16:00"), "{subs}");
        assert!(subs.contains("hint Sun 07:00"), "{subs}");
        assert!(block.contains("jackin usage hint rm <id>"));
    }
    Ok(())
}

#[test]
fn announcements_keep_distinct_deadlines_and_reset_kinds_separate() -> Result<()> {
    let mut config = Config::empty();
    let mut hint = Recorded::by_t();
    hint.accounts = vec![ONE];
    hint.kind = HintKind::Refill;
    hint.notice(&mut config, "a1b2c3d4", "First", LINK)?;
    hint.time = HintTime::By(Timestamp(T + HOUR));
    hint.notice(&mut config, "e5f60718", "Second", LINK)?;
    hint.kind = HintKind::Credit;
    hint.accounts = vec![TWO];
    hint.notice(&mut config, "12345678", "Credit", LINK)?;
    let view = view_of(&fleet(), config.hints().clone(), ANNOUNCED)?;
    let text = dashboard(&view, 120, Report::Usage);
    let block = announcements(&text)?;
    assert_eq!(block.matches("refill by ").count(), 2);
    assert!(block.contains("saved reset, order unchanged"));
    assert_eq!(row(&view, TWO)?.deadline_at, Timestamp(TUESDAY));
    assert_eq!(
        text.split_once("Subscriptions")
            .ok_or("subscriptions")?
            .1
            .matches("hint ")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn grouped_announcements_preserve_unconfirmed_and_landed_lifecycle() -> Result<()> {
    let expired = dashboard(&announcements_view(false, &[], T)?, 80, Report::Usage);
    let block = announcements(&expired)?;
    for phrase in [
        "time passed",
        "not reported yet",
        "jackin usage refresh",
        "jackin usage hint rm a1b2c3d4",
    ] {
        assert!(block.contains(phrase), "{block}");
    }
    let partial = dashboard(
        &announcements_view(false, &[ONE], LATER)?,
        80,
        Report::Usage,
    );
    assert!(!announcements(&partial)?.contains(NORTH));
    assert!(announcements(&partial)?.contains(SOUTH));
    assert_eq!(
        partial
            .split_once("Subscriptions")
            .ok_or("subscriptions")?
            .1
            .matches("hint ")
            .count(),
        1
    );
    let landed = dashboard(
        &announcements_view(false, &[ONE, TWO], LATER)?,
        80,
        Report::Usage,
    );
    assert!(!landed.contains("Announcements") && !landed.contains("hint "));
    Ok(())
}

#[test]
fn grouped_announcements_respect_concealed_names() -> Result<()> {
    let text = dashboard(
        &announcements_view(true, &[], ANNOUNCED)?,
        80,
        Report::Usage,
    );
    for secret in [
        "@example.test",
        "Capacity reset",
        "Maintenance ends",
        "status.example.test",
    ] {
        assert!(!text.contains(secret));
    }
    let block = announcements(&text)?;
    for label in ["OpenAI", "a1b2c3d4", "e5f60718"] {
        assert!(block.contains(label));
    }
    Ok(())
}

#[test]
fn usage_report_matches_the_golden_for_announcements_and_spending() -> Result<()> {
    let mut readings = fleet();
    readings[0] = Reading::codex(ONE, NORTH, 34.0);
    readings[1] = Reading::codex(TWO, SOUTH, 36.0);
    readings[2] = Reading::codex(THREE, "east@example.test", 100.0);
    readings[3] = Reading::new(CLAUDE, UsageProvider::Claude, "west@example.test")
        .with("weekly", weekly(99.99, TUESDAY))
        .reset(ANNOUNCED + 6 * DAY);
    readings[4].email = "billing-with-a-long-identity@example.test";
    readings[4] = readings[4].clone().with(
        "payAsYouGo",
        json!({"kind": "balance", "label": "Wallet", "currency": "USD", "available": 12.0,
            "expires_at": ANNOUNCED + 3 * DAY}),
    );
    const LONG_IDENTITIES: [&str; 2] = [
        "billing-with-an-extra-long-identity@example.a",
        "billing-with-an-extra-long-identity@example.b",
    ];
    for (index, identity) in LONG_IDENTITIES.iter().enumerate() {
        assert_eq!(identity.width(), 45);
        let mut reading = readings[4].clone();
        reading.id = 10 + index as u128;
        reading.email = identity;
        reading.resources.remove("payAsYouGo");
        readings.push(reading);
    }
    let mut config = Config::empty();
    let mut hint = Recorded::by_t();
    hint.kind = HintKind::Refill;
    hint.notice(&mut config, "a1b2c3d4", "Capacity reset", LINK)?;
    hint.notice(
        &mut config,
        "e5f60718",
        "Maintenance ends",
        "https://status.example.test/end",
    )?;
    hint.accounts = vec![ONE];
    hint.notice(
        &mut config,
        "12345678",
        "First region",
        "https://status.example.test/first",
    )?;
    hint.kind = HintKind::Unknown;
    hint.provider = Provider::Claude;
    hint.accounts = vec![CLAUDE];
    hint.time = HintTime::Around(Timestamp(T + DAY));
    hint.notice(
        &mut config,
        "87654321",
        "Estimate",
        "https://status.example.test/estimate",
    )?;
    let view = view_of(&readings, config.hints().clone(), ANNOUNCED)?;
    let quiet = plain_view(&[Reading::codex(ONE, NORTH, 80.0)], ANNOUNCED)?;
    let empty = plain_view(&[], ANNOUNCED)?;
    let passed = announcements_view(false, &[], T)?;
    let partial = announcements_view(false, &[ONE], LATER)?;
    let concealed = announcements_view(true, &[], ANNOUNCED)?;
    let tied = plain_view(
        &[
            Reading::codex(ONE, NORTH, 34.0),
            Reading::codex(TWO, SOUTH, 34.0),
            Reading::codex(THREE, "east@example.test", 34.0),
        ],
        ANNOUNCED,
    )?;
    let tied_rows = spend_priority_rows(&tied);
    assert_eq!(
        tied_rows.iter().map(|row| row.rank).collect::<Vec<_>>(),
        [1, 1, 1]
    );
    let ranks = spend_priority_rows(&view);
    let plan = spend_plan(&view);
    for width in [60, 80, 120, 160] {
        let mut lines = Vec::new();
        for fixture in [&view, &tied, &quiet, &empty, &passed, &partial, &concealed] {
            let shown = report(fixture, &Ctx::new(width), Report::Usage);
            assert!(
                shown.iter().all(|line| line.width() <= usize::from(width)),
                "{}",
                render::plain(&shown)
            );
            if !lines.is_empty() {
                lines.push(render::Line::blank());
            }
            lines.extend(shown);
        }
        let plain = render::plain(&lines);
        let first = plain.split("Usage ·").nth(1).ok_or("first report")?;
        assert_eq!(first.matches("at limit").count(), 1, "{first}");
        check_dashboard_rows(first, width, readings[4].email, LONG_IDENTITIES)?;
        assert!(first.contains("assumed refill around"), "{first}");
        assert!(first.contains("in about "), "{first}");
        assert!(plain.contains("Equal ranks can run in parallel"), "{plain}");
        assert!(plain.contains("nothing has to start yet"));
        assert!(plain.contains("No accounts in this scope"));
        assert_golden(
            &format!("tests/golden/view/usage-announcements-{width}.txt"),
            &plain,
            &[],
        )?;
        assert_golden(
            &format!("tests/golden/view/usage-announcements-{width}.markup.txt"),
            &render::markup(&lines),
            &[],
        )?;
    }
    assert_eq!(spend_priority_rows(&view), ranks);
    assert_eq!(spend_plan(&view), plan);
    Ok(())
}

fn check_dashboard_rows(
    first: &str,
    width: u16,
    email: &str,
    long_identities: [&str; 2],
) -> Result<()> {
    if width == 60 {
        let subscriptions = first.split_once("Subscriptions").ok_or("subscriptions")?.1;
        for (account, cap) in [(NORTH, false), ("east@example.test", true)] {
            let rows = subscriptions.split_once(account).ok_or("account")?.1;
            let (weekly, session) = rows.split_once("Session").ok_or("session")?;
            assert!(
                weekly.contains("Tue 16:00") && weekly.contains("hint Sun 07:00"),
                "{rows}"
            );
            assert_eq!(weekly.contains("at limit"), cap, "{weekly}");
            assert!(
                !session
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains("hint")),
                "{session}"
            );
        }
    }
    if width < 120 {
        let (_, balances) = first.split_once("Balances (4)").ok_or("balance cards")?;
        let heading = balances
            .lines()
            .find(|line| line.starts_with("OpenAI API"))
            .ok_or("provider balance heading")?;
        assert!(heading.ends_with("3 accounts"), "{heading}");
    }
    if width == 120 {
        let spend = first.split_once("Spend first").ok_or("Spend first")?.1;
        let (rows, _) = spend.split_once("Subscriptions").ok_or("subscriptions")?;
        for identity in std::iter::once(email).chain(long_identities) {
            assert!(rows.lines().any(|line| line.trim() == identity), "{rows}");
        }
    }
    let (_, attention) = first
        .split_once("Needs attention (4)")
        .ok_or("expiry attention")?;
    assert!(
        attention.contains("Wallet 12 USD · expires 22 Dec"),
        "{attention}"
    );
    assert_eq!(first.matches("EXPIRING").count(), 4, "{first}");
    Ok(())
}

#[test]
fn expiring_credit_rate_and_age_follow_the_reading_clock() -> Result<()> {
    for (left, age, rate) in [
        (14 * DAY, DAY, "10 USD/day"),
        (14 * DAY + 1, DAY + 1, "10 USD/day"),
        (DAY / 2, DAY + 1, "280 USD/day"),
    ] {
        let mut reading = Reading::new(
            BALANCE,
            UsageProvider::OpenAiPlatform,
            "wallet@example.test",
        )
        .with(
            "credits",
            json!({"kind":"balance","unit":"usd","available":140,"expires_at":T + left}),
        );
        reading.fetched_at = T - age;
        let view = plain_view(&[reading.clone()], T)?;
        for width in [80, 120] {
            let shown = render::plain(&report(&view, &Ctx::new(width), Report::Usage));
            assert_eq!(shown.contains("EXPIRING"), left <= 14 * DAY, "{shown}");
            let spend = shown.split_once("Spend first").ok_or("spend")?.1;
            assert!(spend.contains(rate), "{shown}");
            assert_eq!(spend.contains("140 USD (stale"), age > DAY, "{shown}");
            if age > DAY {
                assert!(
                    shown.contains("1d 0h") && shown.contains("jackin usage refresh"),
                    "{shown}"
                );
            }
        }
        let bundle = bundle(&[reading], false)?;
        let ((account, fetched, snapshot), _) = bundle.entries.first().ok_or("account")?;
        let exported =
            jackin_usage::export::snapshot_account(account, *fetched, snapshot.as_ref(), T);
        let credit = &exported["usage"]["resources"]["credits"];
        assert_eq!(credit["needs_attention"], left <= 14 * DAY);
        assert_eq!(
            credit["per_day"],
            if left == DAY / 2 { 280.0 } else { 10.0 }
        );
        assert_eq!(credit["age_seconds"].as_i64(), (age > DAY).then_some(age));
        if age > DAY {
            assert_eq!(credit["renew_command"], "jackin usage refresh");
        }
    }
    Ok(())
}
