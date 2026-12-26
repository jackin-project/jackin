// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{
    Config, ConfigEdit, CriticalWrite, Hint, HintId, HintKind, HintTime, Provider, Timestamp,
};
use jackin_usage::accounts::{CandidateIdentity, UsageProvider};
use jackin_usage::view::{HintStatus, ViewFilter};
use serde_json::json;

use super::story::{DAY, EMPTY, END, FULL, HOUR, Reading, Result, Story, secret, window};

const RECORDED: i64 = FULL + 600;
const EXPIRES: i64 = FULL + 20 * DAY;

fn status(
    story: &Story,
    kind: HintKind,
    time: HintTime,
    created_at: i64,
    now: i64,
) -> Result<HintStatus> {
    let mut config = Config::empty();
    config.apply(ConfigEdit::AddHint {
        id: HintId::parse("3f9a1c2e")?,
        hint: Box::new(Hint {
            provider: Provider::Codex,
            accounts: [story.id].into_iter().collect(),
            time,
            zone: None,
            kind,
            note: None,
            url: None,
            created_at: Timestamp(created_at),
        }),
    })?;
    let filter = ViewFilter {
        hints: config.hints().clone(),
        ..ViewFilter::default()
    };
    let view = story.view(&filter, now)?;
    Ok(view.expected_resets.first().ok_or("no hint")?.status)
}

fn by(hours: i64) -> HintTime {
    HintTime::By(Timestamp(EMPTY + hours * HOUR))
}

fn used(percent: f64, expiries: &[i64]) -> Reading {
    Reading::weekly(percent, END).saved(expiries).all_read()
}

fn named(names: &[&str]) -> Reading {
    let mut reading = used(40.0, &vec![EXPIRES; names.len()]);
    for (index, name) in names.iter().enumerate() {
        reading.0["resets"][index]["id"] = json!(name);
    }
    reading
}

#[test]
fn a_credit_hint_lands_on_a_new_saved_reset_and_on_nothing_else() -> Result<()> {
    let landed = HintStatus::Landed;
    let active = HintStatus::Active;
    let one = || used(40.0, &[EXPIRES]);
    let empty = || Reading::weekly(40.0, END).all_read();
    for (name, before, after, expected) in [
        ("one more", one(), used(40.0, &[EXPIRES, EXPIRES]), landed),
        ("first one", used(40.0, &[]), one(), landed),
        ("first one after no list", empty(), one(), landed),
        ("claim and new name", named(&["a"]), named(&["b"]), landed),
        ("same", one(), one(), active),
        ("refill", one(), used(0.0, &[EXPIRES]), active),
        ("claim", one(), used(0.0, &[]), active),
        (
            "claimed one of two",
            named(&["a", "b"]),
            named(&["b"]),
            active,
        ),
        ("moved end", one(), used(40.0, &[EXPIRES + DAY]), active),
    ] {
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &before)?;
        story.then(EMPTY, &after)?;
        let now = EMPTY + 60;
        let credit = status(&story, HintKind::Credit, by(10), RECORDED, now)?;
        assert_eq!(credit, expected, "{name}");
        if expected == landed {
            let refill = status(&story, HintKind::Refill, by(10), RECORDED, now)?;
            assert_eq!(refill, active, "{name}");
        }
    }
    Ok(())
}

#[test]
fn a_credit_hint_uses_complete_lists_and_the_time_of_the_grant() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(40.0, &[EXPIRES]))?;
    let mut partial = used(40.0, &[EXPIRES]);
    partial.0["resources"]["rateLimitResets"]["available"] = json!(2);
    story.then(EMPTY - 60, &partial)?;
    let now = EMPTY + 60;
    let credit = |story: &Story, time, created_at, now| {
        status(story, HintKind::Credit, time, created_at, now)
    };
    assert_eq!(credit(&story, by(10), RECORDED, now)?, HintStatus::Active);
    story.then(EMPTY, &used(40.0, &[EXPIRES, EXPIRES]))?;
    assert_eq!(credit(&story, by(10), RECORDED, now)?, HintStatus::Landed);
    assert_eq!(credit(&story, by(10), EMPTY, now)?, HintStatus::Active);
    for (seconds, expected) in [(DAY - 1, HintStatus::Landed), (DAY, HintStatus::Active)] {
        let time = HintTime::At(Timestamp(EMPTY + seconds));
        assert_eq!(credit(&story, time, RECORDED, now)?, expected);
    }

    let version = story.version()?;
    story.db.replace_with_snapshot(
        &CriticalWrite::begin(),
        story.id,
        version,
        &CandidateIdentity::OAuth(Some("subject-one".into())),
        None,
        &secret(),
        (EMPTY + HOUR, &used(40.0, &[EXPIRES]).0),
    )?;
    let later = EMPTY + 40 * DAY;
    story.then(later, &used(10.0, &[]))?;
    assert_eq!(credit(&story, by(10), RECORDED, later)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn a_landed_hint_stays_landed_when_its_ended_week_comes_back() -> Result<()> {
    let spark = |reading: Reading| reading.with("sparkWeekly", window(50.0, FULL + 60 * DAY));
    let missing = || spark(Reading(json!({"plan": "Pro", "resources": {}})));
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &spark(used(90.0, &[])))?;
    story.then(EMPTY, &spark(used(0.0, &[])))?;
    story.then(EMPTY + HOUR, &missing())?;
    story.then(END + HOUR, &missing())?;
    let back = END + 2 * HOUR;
    let week = Reading::weekly(5.0, END + 7 * DAY).saved(&[]).all_read();
    story.then(back, &spark(week))?;
    let refill = status(&story, HintKind::Refill, by(10), RECORDED, back + 60)?;
    assert_eq!(refill, HintStatus::Landed);
    Ok(())
}
