// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::{BTreeMap, BTreeSet};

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
    Ctx, HintStatus, SpendPriorityRow, StartState, UsageView, ViewFilter, build_from_bundle,
    hint_baseline, render, spend_priority_lines, spend_priority_rows,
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

    fn reset(mut self, expires_at: i64) -> Reading {
        self.resets
            .push(json!({"kind": "weekly", "expiresAt": expires_at,
            "remaining": 1, "usable": true}));
        self
    }

    fn fetched(mut self, at: i64) -> Reading {
        self.fetched_at = at;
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
    observed_from: Vec<Reading>,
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
            observed_from: fleet(),
            provider: Provider::Codex,
        }
    }

    fn hints(&self) -> Result<Hints> {
        let accounts: BTreeSet<Uuid> = self
            .accounts
            .iter()
            .map(|id| Uuid::from_u128(*id))
            .collect();
        let at_add = build_from_bundle(
            &bundle(&self.observed_from, false)?,
            &ViewFilter::default(),
            Timestamp(ANNOUNCED),
            OFFSET,
        );
        let observed: BTreeMap<_, _> = at_add
            .accounts()
            .filter(|(_, account)| accounts.contains(&account.id))
            .map(|(_, account)| (account.id, hint_baseline(account, Timestamp(ANNOUNCED))))
            .collect();
        let mut config = Config::empty();
        config.apply(ConfigEdit::AddHint {
            id: HintId::parse("3f9a1c2e")?,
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
                observed,
            }),
        })?;
        Ok(config.hints().clone())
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
    render::plain(&spend_priority_lines(view, &Ctx::new(160)))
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
    assert_eq!(
        start(HintTime::By(deadline), T - DAY - 1)?,
        (deadline, StartState::By)
    );
    assert_eq!(
        start(HintTime::By(deadline), T - DAY)?,
        (deadline, StartState::Now)
    );

    let from = Timestamp(T - 2 * HOUR);
    let between = HintTime::Between(HintRange::new(from, deadline).ok_or("range")?);
    assert_eq!(start(between, ANNOUNCED)?, (from, StartState::Now));
    assert_eq!(start(between, T - HOUR)?, (deadline, StartState::Now));
    assert_eq!(
        start(between, T)?,
        (Timestamp(TUESDAY), StartState::By),
        "between stops ordering after its end"
    );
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
fn a_hint_lands_only_when_a_later_reading_shows_the_reset() -> Result<()> {
    let baseline = || {
        vec![
            Reading::codex(ONE, "one@example.com", 40.0).reset(T + 10 * DAY),
            Reading::codex(TWO, "two@example.com", 42.0),
        ]
    };
    let recorded = || Recorded {
        accounts: vec![ONE, TWO],
        observed_from: baseline(),
        ..Recorded::by_t()
    };
    let fresh = |id, email, used, resets_at, at| {
        Reading::codex(id, email, used)
            .with("weekly", weekly(used, resets_at))
            .fetched(at)
    };
    let one = |used, resets_at, at| fresh(ONE, "one@example.com", used, resets_at, at);
    let two = |used, resets_at, at| fresh(TWO, "two@example.com", used, resets_at, at);
    let evaluate = |readings: &[Reading], now| -> Result<UsageView> {
        view_of(readings, recorded().hints()?, now)
    };
    let after = ANNOUNCED + HOUR;
    let now = ANNOUNCED + 2 * HOUR;

    let both = [
        one(0.0, TUESDAY, after).reset(T + 10 * DAY),
        two(0.0, TUESDAY, after),
    ];
    let view = evaluate(&both, now)?;
    assert_eq!(status(&view)?, HintStatus::Landed);
    assert_eq!(
        spend_priority_rows(&view),
        spend_priority_rows(&plain_view(&both, now)?)
    );
    assert!(!text_of(&view).contains("Expected resets"));

    let moved = [
        one(40.0, after + WEEK, after).reset(T + 10 * DAY),
        two(42.0, after + WEEK, after),
    ];
    assert_eq!(status(&evaluate(&moved, now)?)?, HintStatus::Landed);

    let half = [
        one(0.0, TUESDAY, after).reset(T + 10 * DAY),
        two(42.0, TUESDAY, after),
    ];
    let view = evaluate(&half, now)?;
    assert_eq!(status(&view)?, HintStatus::Active);
    assert_eq!(row(&view, ONE)?.deadline_at, Timestamp(TUESDAY));
    assert_eq!(row(&view, TWO)?.deadline_at, Timestamp(T));

    let stale = [
        one(0.0, TUESDAY, ANNOUNCED - 1).reset(T + 10 * DAY),
        two(0.0, TUESDAY, ANNOUNCED - 1),
    ];
    assert_eq!(status(&evaluate(&stale, now)?)?, HintStatus::Active);

    let claimed = [one(0.0, TUESDAY, after), two(42.0, TUESDAY, after)];
    let view = evaluate(&claimed, now)?;
    assert_eq!(row(&view, ONE)?.deadline_at, Timestamp(T));

    let unchanged = [
        one(40.0, TUESDAY, after).reset(T + 10 * DAY),
        two(42.0, TUESDAY, after),
    ];
    assert_eq!(
        status(&evaluate(&unchanged, T + HOUR)?)?,
        HintStatus::Unconfirmed
    );

    let rollover = [
        one(0.0, TUESDAY + WEEK, TUESDAY + HOUR).reset(T + 10 * DAY),
        two(0.0, TUESDAY + WEEK, TUESDAY + HOUR),
    ];
    assert_eq!(
        status(&evaluate(&rollover, TUESDAY + 2 * HOUR)?)?,
        HintStatus::Unconfirmed
    );
    Ok(())
}

#[test]
fn an_unstarted_window_is_not_taken_for_a_landed_reset() -> Result<()> {
    let idle = |at: i64| {
        vec![
            Reading::codex(ONE, "one@example.com", 0.0)
                .with("weekly", weekly(0.0, at + WEEK))
                .fetched(at),
        ]
    };
    let recorded = Recorded {
        accounts: vec![ONE],
        observed_from: idle(ANNOUNCED - HOUR),
        ..Recorded::by_t()
    };
    let view = view_of(
        &idle(ANNOUNCED + 2 * HOUR),
        recorded.hints()?,
        ANNOUNCED + 3 * HOUR,
    )?;
    assert_eq!(status(&view)?, HintStatus::Active);
    assert_eq!(row(&view, ONE)?.deadline_at, Timestamp(T));
    Ok(())
}

#[test]
fn a_hint_on_one_connection_of_an_account_applies_to_the_row_that_is_shown() -> Result<()> {
    let connection = |id, used, at| {
        let mut reading = Reading::codex(id, "one@example.com", used).fetched(at);
        reading.identity = Some("subject");
        reading
    };
    let recorded = Recorded {
        accounts: vec![ONE],
        observed_from: vec![connection(ONE, 40.0, ANNOUNCED - HOUR)],
        ..Recorded::by_t()
    };
    let shown = |used| {
        vec![
            connection(ONE, 40.0, ANNOUNCED - HOUR),
            connection(TWO, used, ANNOUNCED + HOUR),
        ]
    };
    let view = view_of(&shown(40.0), recorded.hints()?, ANNOUNCED + 2 * HOUR)?;
    assert!(rows_of(&view, ONE).is_empty());
    assert_eq!(row(&view, TWO)?.deadline_at, Timestamp(T));

    let view = view_of(&shown(0.0), recorded.hints()?, ANNOUNCED + 2 * HOUR)?;
    assert_eq!(row(&view, TWO)?.deadline_at, Timestamp(TUESDAY));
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
