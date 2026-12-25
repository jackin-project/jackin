// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_core::{
    Config, ConfigEdit, CriticalWrite, Hint, HintId, HintKind, HintTime, Provider, Timestamp,
};
use jackin_usage::accounts::{CandidateIdentity, FailureKind, UsageProvider};
use jackin_usage::view::{HintStatus, ViewFilter, spend_priority_rows};
use serde_json::json;
use uuid::Uuid;

use super::story::{DAY, EMPTY, END, FULL, HOUR, Reading, Result, Story, WEEK, secret, window};

const RECORDED: i64 = FULL + 600;
const BY: i64 = EMPTY + 10 * HOUR;
const EXPIRES: i64 = FULL + 20 * DAY;

fn hinted(accounts: &[Uuid], created_at: i64) -> Result<ViewFilter> {
    let mut config = Config::empty();
    config.apply(ConfigEdit::AddHint {
        id: HintId::parse("3f9a1c2e")?,
        hint: Box::new(Hint {
            provider: Provider::Codex,
            accounts: accounts.iter().copied().collect::<BTreeSet<_>>(),
            time: HintTime::By(Timestamp(BY)),
            zone: None,
            kind: HintKind::Unknown,
            note: None,
            url: None,
            created_at: Timestamp(created_at),
        }),
    })?;
    Ok(ViewFilter {
        hints: config.hints().clone(),
        ..ViewFilter::default()
    })
}

fn status(story: &Story, filter: &ViewFilter, now: i64) -> Result<HintStatus> {
    Ok(story
        .view(filter, now)?
        .expected_resets
        .first()
        .ok_or("no hint listed")?
        .status)
}

fn used(percent: f64) -> Reading {
    Reading::weekly(percent, END).saved(&[EXPIRES]).all_read()
}

#[test]
fn a_hint_lands_only_on_a_reset_by_the_provider_after_it_was_recorded() -> Result<()> {
    let cached = Reading::weekly(0.0, END).saved(&[EXPIRES]);
    for (name, after, expected) in [
        ("gift", used(0.0), HintStatus::Landed),
        ("no fall", used(41.0), HintStatus::Active),
        (
            "claim and a new grant",
            used(0.0).saved(&[EXPIRES + DAY]),
            HintStatus::Active,
        ),
        (
            "other plan",
            used(0.0).plan(json!("Plus")),
            HintStatus::Active,
        ),
        ("cached copies", cached, HintStatus::Active),
    ] {
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
        story.then(EMPTY, &after)?;
        let filter = hinted(&[story.id], RECORDED)?;
        assert_eq!(status(&story, &filter, EMPTY + 60)?, expected, "{name}");
    }

    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    let version = story.version()?;
    story.db.record_failure(
        story.id,
        version,
        FULL + 60,
        FailureKind::Network,
        None,
        "offline",
    )?;
    story.then(EMPTY, &used(0.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    assert_eq!(status(&story, &filter, BY + HOUR)?, HintStatus::Unconfirmed);
    Ok(())
}

#[test]
fn a_gift_lands_a_hint_whatever_was_used_when_it_was_recorded() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    story.then(EMPTY, &used(94.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    story.then(EMPTY + HOUR, &used(50.0))?;
    assert_eq!(
        status(&story, &filter, EMPTY + HOUR + 60)?,
        HintStatus::Landed
    );
    let after = hinted(&[story.id], EMPTY + HOUR)?;
    assert_eq!(
        status(&story, &after, EMPTY + HOUR + 60)?,
        HintStatus::Active
    );
    Ok(())
}

#[test]
fn a_landed_hint_gives_back_the_provider_order_and_stays_landed() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    let deadline = |filter: &ViewFilter, now| -> Result<Timestamp> {
        Ok(spend_priority_rows(&story.view(filter, now)?)
            .first()
            .ok_or("no row")?
            .deadline_at)
    };
    assert_eq!(deadline(&filter, RECORDED + 60)?, Timestamp(BY));
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(deadline(&filter, EMPTY + 60)?, Timestamp(END));
    let next = Reading::weekly(5.0, END + WEEK)
        .saved(&[EXPIRES])
        .all_read();
    story.then(END + HOUR, &next)?;
    assert_eq!(status(&story, &filter, END + 2 * HOUR)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn a_moved_week_lands_a_hint_without_a_fall_and_an_unstarted_week_does_not() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(1.0))?;
    story.then(
        EMPTY,
        &Reading::weekly(0.0, END + 3 * DAY)
            .saved(&[EXPIRES])
            .all_read(),
    )?;
    let filter = hinted(&[story.id], RECORDED)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    assert_eq!(story.cause(EMPTY + 60)?, None);

    let idle = |at| Reading::weekly(0.0, at + WEEK).saved(&[EXPIRES]).all_read();
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &idle(FULL))?;
    story.then(FULL + 2 * HOUR, &idle(FULL + 2 * HOUR))?;
    let filter = hinted(&[story.id], RECORDED)?;
    assert_eq!(
        status(&story, &filter, FULL + 3 * HOUR)?,
        HintStatus::Active
    );
    Ok(())
}

#[test]
fn a_hint_for_two_accounts_waits_for_both() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    let other = story.db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "two@example.com",
        &CandidateIdentity::OAuth(Some("subject-two".into())),
        &secret(),
        (FULL, &used(30.0).with("extra", window(3.0, END)).0),
    )?;
    let filter = hinted(&[story.id, other], RECORDED)?;
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    let deadlines: Vec<_> = spend_priority_rows(&story.view(&filter, EMPTY + 60)?)
        .into_iter()
        .map(|row| (row.account_id, row.deadline_at))
        .collect();
    assert!(
        deadlines.contains(&(story.id, Timestamp(END))),
        "{deadlines:?}"
    );
    assert!(deadlines.contains(&(other, Timestamp(BY))), "{deadlines:?}");
    let version = story.db.version(other)?;
    story.db.put_snapshot(other, version, EMPTY, &used(0.0).0)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    Ok(())
}
