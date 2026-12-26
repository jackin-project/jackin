// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_core::{
    Config, ConfigEdit, CriticalWrite, Hint, HintId, HintKind, HintRange, HintTime, Provider,
    Secret, Timestamp,
};
use jackin_usage::accounts::{AccountPreferences, CandidateIdentity, FailureKind, UsageProvider};
use jackin_usage::view::{
    HintStatus, UsageView, ViewFilter, build_from_bundle, expected_lines, observed_lines, render,
    spend_priority_rows, takes_hints,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::story::{
    DAY, EMPTY, END, FULL, HOUR, PROVIDER, Reading, Result, Story, UNKNOWN, WEEK, secret, window,
};

const RECORDED: i64 = FULL + 600;
const BY: i64 = EMPTY + 10 * HOUR;
const EXPIRES: i64 = FULL + 20 * DAY;

fn hinted(accounts: &[Uuid], created_at: i64) -> Result<ViewFilter> {
    hinted_for(Provider::Codex, accounts, created_at, BY)
}

pub(super) fn hinted_for(
    provider: Provider,
    accounts: &[Uuid],
    created_at: i64,
    by: i64,
) -> Result<ViewFilter> {
    let time = HintTime::By(Timestamp(by));
    hinted_as(provider, accounts, created_at, time, HintKind::Unknown)
}

fn hinted_as(
    provider: Provider,
    accounts: &[Uuid],
    created_at: i64,
    time: HintTime,
    kind: HintKind,
) -> Result<ViewFilter> {
    let mut config = Config::empty();
    config.apply(ConfigEdit::AddHint {
        id: HintId::parse("3f9a1c2e")?,
        hint: Box::new(Hint {
            provider,
            accounts: accounts.iter().copied().collect::<BTreeSet<_>>(),
            time,
            zone: None,
            kind,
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
    let listed = |now| -> Result<String> {
        Ok(render::plain(&expected_lines(
            &story.view(&filter, now)?,
            200,
        )))
    };
    assert_eq!(deadline(&filter, RECORDED + 60)?, Timestamp(BY));
    assert!(listed(RECORDED + 60)?.contains("Expected resets (1)"));
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(listed(EMPTY + 60)?, "");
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

fn deadlines(view: &UsageView) -> Vec<(Uuid, i64)> {
    let mut rows: Vec<_> = spend_priority_rows(view)
        .into_iter()
        .map(|row| (row.account_id, row.deadline_at.0))
        .collect();
    rows.sort_unstable();
    rows
}

#[test]
fn a_reset_seen_on_one_connection_counts_for_the_row_that_is_shown() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    let other = story.db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "one@example.com",
        &CandidateIdentity::OAuth(Some("subject-two".into())),
        &secret(),
        (FULL + 60, &used(42.0).0),
    )?;
    let filter = hinted(&[story.id], RECORDED)?;
    let view = |story: &Story, now| -> Result<UsageView> {
        let mut bundle = story.db.snapshot_bundle()?;
        for id in [story.id, other] {
            bundle.identities.insert(id, "subject".to_owned());
        }
        Ok(build_from_bundle(&bundle, &filter, Timestamp(now), 0))
    };
    assert_eq!(deadlines(&view(&story, RECORDED + 60)?), [(other, BY)]);
    let version = story.db.version(other)?;
    story.db.put_snapshot(other, version, EMPTY, &used(0.0).0)?;
    story.then(EMPTY, &used(0.0))?;
    let shown = view(&story, EMPTY + 60)?;
    assert_eq!(shown.expected_resets[0].status, HintStatus::Landed);
    assert_eq!(deadlines(&shown).len(), 1);
    assert_eq!(deadlines(&shown)[0].1, END);
    let text = render::plain(&observed_lines(&shown, 200));
    assert!(text.contains("Resets seen (1)"), "{text}");
    Ok(())
}

#[test]
fn one_landed_connection_is_enough() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    let other = story.db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "one@example.com",
        &CandidateIdentity::OAuth(Some("subject-two".into())),
        &secret(),
        (FULL + 60, &used(42.0).0),
    )?;
    let filter = hinted(&[story.id], RECORDED)?;
    let version = story.db.version(other)?;
    story.db.put_snapshot(other, version, EMPTY, &used(0.0).0)?;
    let mut bundle = story.db.snapshot_bundle()?;
    let status = |bundle: &_| {
        build_from_bundle(bundle, &filter, Timestamp(EMPTY + 60), 0).expected_resets[0].status
    };
    assert_eq!(status(&bundle), HintStatus::Active);
    for id in [story.id, other] {
        bundle.identities.insert(id, "subject".to_owned());
    }
    assert_eq!(status(&bundle), HintStatus::Landed);
    Ok(())
}

#[test]
fn a_landed_hint_survives_a_new_login_and_the_end_of_the_record() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    story.then(EMPTY, &used(0.0))?;
    let version = story.version()?;
    story.db.replace_with_snapshot(
        &CriticalWrite::begin(),
        story.id,
        version,
        &CandidateIdentity::OAuth(Some("subject-one".into())),
        None,
        &secret(),
        (EMPTY + HOUR, &used(1.0).0),
    )?;
    let shown = story.view(&filter, EMPTY + HOUR + 60)?;
    assert_eq!(shown.expected_resets[0].status, HintStatus::Landed);
    assert_eq!(deadlines(&shown), [(story.id, END)]);

    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(42.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    story.then(EMPTY, &used(0.0))?;
    for days in [31, 32] {
        let at = EMPTY + days * DAY;
        story.then(
            at,
            &Reading::weekly(5.0, at + 3 * DAY)
                .saved(&[at + DAY])
                .all_read(),
        )?;
        assert_eq!(status(&story, &filter, at + 60)?, HintStatus::Landed);
    }
    Ok(())
}

#[test]
fn another_key_does_not_inherit_a_landed_hint() -> Result<()> {
    for (key, expected) in [
        ("tp-fixture", HintStatus::Landed),
        ("tp-other", HintStatus::Active),
    ] {
        let mut story = Story::begin(UsageProvider::Zai, FULL, &used(90.0))?;
        let filter = hinted_for(Provider::Zai, &[story.id], RECORDED, BY)?;
        story.then(EMPTY, &used(0.0))?;
        assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
        let version = story.version()?;
        story.db.replace_with_snapshot(
            &CriticalWrite::begin(),
            story.id,
            version,
            &CandidateIdentity::api_key(&Secret::new(key.into())),
            None,
            &secret(),
            (EMPTY + HOUR, &used(70.0).0),
        )?;
        assert_eq!(
            status(&story, &filter, EMPTY + HOUR + 60)?,
            expected,
            "{key}"
        );
    }
    Ok(())
}

fn google(gemini: f64, claude: f64) -> Reading {
    Reading(json!({"plan": "Google AI Ultra", "resources": {
        "gemini-weekly": window(gemini, END), "3p-weekly": window(claude, END)}}))
    .plan_read()
}

#[test]
fn the_overview_counts_each_reset_window_across_duplicate_connections() -> Result<()> {
    for (first, second, same_identity, weekly, claude) in [
        (google(0.0, 60.0), google(80.0, 0.0), true, 1, 1),
        (google(80.0, 0.0), google(0.0, 60.0), true, 1, 1),
        (google(0.0, 60.0), google(0.0, 0.0), true, 1, 1),
        (google(0.0, 60.0), google(0.0, 60.0), false, 2, 0),
    ] {
        let initial = google(80.0, 60.0);
        let mut story = Story::begin(UsageProvider::Antigravity, FULL, &initial)?;
        let other = story.db.add_with_snapshot(
            &CriticalWrite::begin(),
            UsageProvider::Antigravity,
            None,
            "one@example.com",
            &CandidateIdentity::OAuth(Some("subject-two".into())),
            &secret(),
            (FULL + 60, &initial.0),
        )?;
        story.then(EMPTY, &first)?;
        let version = story.db.version(other)?;
        story.db.put_snapshot(other, version, EMPTY, &second.0)?;
        let mut bundle = story.db.snapshot_bundle()?;
        bundle.identities.insert(story.id, "subject-one".to_owned());
        let identity = if same_identity {
            "subject-one"
        } else {
            "subject-two"
        };
        bundle.identities.insert(other, identity.to_owned());
        let shown = build_from_bundle(&bundle, &ViewFilter::default(), Timestamp(EMPTY + 60), 0);
        let text = render::plain(&observed_lines(&shown, 200));
        assert!(text.contains("Resets seen (2)"), "{text}");
        assert_eq!(text.matches("· Weekly").count(), weekly, "{text}");
        assert_eq!(
            text.matches("80 percent came back").count(),
            weekly,
            "{text}"
        );
        assert_eq!(text.matches("· Claude Weekly").count(), claude, "{text}");
        assert_eq!(
            text.matches("60 percent came back").count(),
            claude,
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn the_overview_keeps_a_later_reset_that_only_a_duplicate_connection_saw() -> Result<()> {
    let initial = google(80.0, 60.0);
    let mut story = Story::begin(UsageProvider::Antigravity, FULL, &initial)?;
    let other = story.db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "one@example.com",
        &CandidateIdentity::OAuth(Some("subject-two".into())),
        &secret(),
        (FULL, &initial.0),
    )?;
    let refilled = google(0.0, 60.0);
    story.then(EMPTY, &refilled)?;
    for (at, reading) in [(EMPTY, &initial), (EMPTY + HOUR, &refilled)] {
        let version = story.db.version(other)?;
        story.db.put_snapshot(other, version, at, &reading.0)?;
    }
    let mut bundle = story.db.snapshot_bundle()?;
    for id in [story.id, other] {
        bundle.identities.insert(id, "subject-one".to_owned());
    }
    let shown = build_from_bundle(
        &bundle,
        &ViewFilter::default(),
        Timestamp(EMPTY + HOUR + 60),
        0,
    );
    let text = render::plain(&observed_lines(&shown, 200));
    assert!(text.contains("Resets seen (2)"), "{text}");
    assert_eq!(text.matches("· Weekly").count(), 2, "{text}");
    Ok(())
}

#[test]
fn a_reset_of_one_window_leaves_the_hint_for_the_other() -> Result<()> {
    for (gemini, later, expected) in [
        (5.0, 5.0, HintStatus::Active),
        (4.9, 4.9, HintStatus::Active),
        (4.9, 4.8, HintStatus::Active),
        (4.9, 0.0, HintStatus::Landed),
        (0.0, 0.0, HintStatus::Landed),
    ] {
        let story = Story::begin(UsageProvider::Antigravity, FULL, &google(gemini, 60.0))?;
        let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
        story.then(EMPTY, &google(later, 0.0))?;
        assert_eq!(
            status(&story, &filter, EMPTY + 60)?,
            expected,
            "{gemini} %, then {later} %"
        );
    }

    let story = Story::begin(UsageProvider::Antigravity, FULL, &google(80.0, 60.0))?;
    let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
    story.then(EMPTY, &google(80.0, 0.0))?;
    assert_eq!(
        deadlines(&story.view(&filter, EMPTY + 60)?),
        [(story.id, BY), (story.id, END)]
    );
    let mut preferences = AccountPreferences::default();
    preferences.hidden.insert("gemini-weekly".to_owned());
    story.db.set_preferences(story.id, &preferences)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    story.then(EMPTY + HOUR, &google(0.0, 0.0))?;
    assert_eq!(
        status(&story, &filter, EMPTY + HOUR + 60)?,
        HintStatus::Landed
    );
    Ok(())
}

#[test]
fn the_week_of_the_whole_account_decides_when_there_is_one() -> Result<()> {
    let mut month = window(80.0, END);
    month["window_seconds"] = json!(30 * DAY);
    for (key, other) in [("opus", window(80.0, END)), ("monthly", month)] {
        for (week, side, expected) in [
            (0.0, 80.0, HintStatus::Landed),
            (80.0, 0.0, HintStatus::Active),
        ] {
            let reading = |week: f64, side: f64| {
                let mut other = other.clone();
                other["used"] = json!(side);
                Reading::weekly(week, END)
                    .with(key, other)
                    .saved(&[])
                    .all_read()
            };
            let story = Story::begin(UsageProvider::Claude, FULL, &reading(80.0, 80.0))?;
            let filter = hinted_for(Provider::Claude, &[story.id], RECORDED, BY)?;
            story.then(EMPTY, &reading(week, side))?;
            assert_eq!(
                status(&story, &filter, EMPTY + 60)?,
                expected,
                "week {week} %, {key} {side} %"
            );
        }
    }
    Ok(())
}

#[test]
fn use_that_comes_back_takes_the_landing_back() -> Result<()> {
    let story = Story::begin(UsageProvider::Antigravity, FULL, &google(90.0, 80.0))?;
    let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
    story.then(EMPTY, &google(0.0, 0.0))?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    story.then(EMPTY + 600, &google(90.0, 1.0))?;
    assert_eq!(status(&story, &filter, EMPTY + 660)?, HintStatus::Active);
    assert_eq!(
        deadlines(&story.view(&filter, EMPTY + 660)?),
        [(story.id, BY), (story.id, END)]
    );
    Ok(())
}

#[test]
fn a_partial_reading_keeps_the_hint_for_the_missing_window() -> Result<()> {
    let only_claude = Reading(json!({"plan": "Google AI Ultra",
        "resources": {"3p-weekly": window(0.0, END)}}))
    .plan_read();
    let story = Story::begin(UsageProvider::Antigravity, FULL, &google(80.0, 60.0))?;
    let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
    story.then(EMPTY, &only_claude)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    story.then(EMPTY + 600, &only_claude)?;
    assert_eq!(status(&story, &filter, EMPTY + 660)?, HintStatus::Active);
    Ok(())
}

#[test]
fn a_window_that_ended_or_is_new_inherits_no_landing() -> Result<()> {
    let reading = |gemini: Option<Value>, claude: f64| {
        let mut reading = Reading(json!({"plan": "Google AI Ultra",
            "resources": {"3p-weekly": window(claude, END)}}))
        .plan_read();
        if let Some(gemini) = gemini {
            reading.0["resources"]["gemini-weekly"] = gemini;
        }
        reading
    };
    let soon = EMPTY + 1_800;
    for (before, next) in [
        (Some(window(80.0, EMPTY - 60)), EMPTY - 60 + WEEK),
        (Some(window(80.0, FULL + 60)), FULL + 60 + WEEK + 5 * HOUR),
        (Some(window(80.0, soon)), soon + WEEK),
        (None, EMPTY + WEEK),
    ] {
        let story = Story::begin(
            UsageProvider::Antigravity,
            FULL,
            &reading(before.clone(), 60.0),
        )?;
        let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
        story.then(EMPTY, &reading(Some(window(0.0, next)), 0.0))?;
        assert_eq!(
            status(&story, &filter, EMPTY + 60)?,
            HintStatus::Active,
            "{before:?}"
        );
    }
    Ok(())
}

#[test]
fn a_moved_end_without_a_refill_does_not_land_a_hint() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    let moved = Reading::weekly(80.0, END + 2 * HOUR)
        .saved(&[EXPIRES])
        .all_read();
    story.then(EMPTY, &moved)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    Ok(())
}

#[test]
fn a_login_that_reads_the_old_use_takes_the_landing_back() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    let version = story.version()?;
    story.db.replace_with_snapshot(
        &CriticalWrite::begin(),
        story.id,
        version,
        &CandidateIdentity::OAuth(Some("subject-one".into())),
        None,
        &secret(),
        (EMPTY + 600, &used(90.0).0),
    )?;
    assert_eq!(status(&story, &filter, EMPTY + 660)?, HintStatus::Active);
    assert_eq!(story.cause(EMPTY + 660)?.as_deref(), UNKNOWN);
    Ok(())
}

#[test]
fn a_hint_still_lands_when_only_a_balance_is_visible() -> Result<()> {
    let reading = |percent| {
        used(percent).saved(&[]).with(
            "credits",
            json!({"kind": "balance", "currency": "USD", "available": 5.0}),
        )
    };
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &reading(80.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    let mut preferences = AccountPreferences::default();
    preferences.hidden.insert("weekly".to_owned());
    story.db.set_preferences(story.id, &preferences)?;
    story.then(EMPTY, &reading(0.0))?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn an_account_whose_week_was_reset_no_longer_waits_with_the_others() -> Result<()> {
    let reading = |week, opus| {
        Reading::weekly(week, END)
            .with("opus", window(opus, END))
            .saved(&[])
            .all_read()
    };
    let mut story = Story::begin(UsageProvider::Claude, FULL, &reading(80.0, 80.0))?;
    let other = story.db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "two@example.com",
        &CandidateIdentity::OAuth(Some("subject-two".into())),
        &secret(),
        (FULL, &reading(80.0, 80.0).0),
    )?;
    let filter = hinted_for(Provider::Claude, &[story.id, other], RECORDED, BY)?;
    story.then(EMPTY, &reading(0.0, 80.0))?;
    let view = story.view(&filter, EMPTY + 60)?;
    assert_eq!(view.expected_resets[0].status, HintStatus::Active);
    let deadlines = deadlines(&view);
    assert!(deadlines.contains(&(other, BY)), "{deadlines:?}");
    assert!(!deadlines.contains(&(story.id, BY)), "{deadlines:?}");
    Ok(())
}

#[test]
fn only_a_refill_near_the_announced_time_ends_a_hint() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    story.then(EMPTY, &used(0.0))?;
    let on = |time, kind| {
        let filter = hinted_as(Provider::Codex, &[story.id], RECORDED, time, kind)?;
        status(&story, &filter, EMPTY + 60)
    };
    let near = Timestamp(EMPTY + DAY - 1);
    let far = Timestamp(EMPTY + DAY);
    let range = HintRange::new(far, Timestamp(far.0 + HOUR)).ok_or("range")?;
    for (time, expected) in [
        (HintTime::At(near), HintStatus::Landed),
        (HintTime::At(far), HintStatus::Active),
        (HintTime::Around(far), HintStatus::Active),
        (HintTime::Between(range), HintStatus::Active),
        (HintTime::By(far), HintStatus::Landed),
    ] {
        assert_eq!(on(time, HintKind::Refill)?, expected, "{time:?}");
        assert_eq!(on(time, HintKind::Unknown)?, expected, "{time:?}");
        assert_eq!(on(time, HintKind::Credit)?, HintStatus::Active, "{time:?}");
    }
    let early = hinted_as(
        Provider::Codex,
        &[story.id],
        RECORDED,
        HintTime::At(far),
        HintKind::Refill,
    )?;
    let view = story.view(&early, EMPTY + 60)?;
    assert_eq!(deadlines(&view), [(story.id, far.0)]);
    Ok(())
}

#[test]
fn an_empty_week_whose_end_moves_a_little_does_not_land_a_hint() -> Result<()> {
    for (end, expected) in [
        (END + 2 * HOUR, HintStatus::Active),
        (EMPTY + WEEK, HintStatus::Landed),
    ] {
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(0.0))?;
        let filter = hinted(&[story.id], RECORDED)?;
        let moved = Reading::weekly(0.0, end).saved(&[EXPIRES]).all_read();
        story.then(EMPTY, &moved)?;
        assert_eq!(status(&story, &filter, EMPTY + 60)?, expected, "{end}");
    }
    Ok(())
}

#[test]
fn a_window_with_an_earlier_or_unknown_end_inherits_no_landing() -> Result<()> {
    let mut endless = window(80.0, END);
    endless["resets_at"] = Value::Null;
    for (before, after) in [
        (window(80.0, END), window(0.0, END - 120)),
        (endless, window(0.0, END)),
    ] {
        let with = |gemini: &Value, claude| {
            let mut reading = google(0.0, claude);
            reading.0["resources"]["gemini-weekly"] = gemini.clone();
            reading
        };
        let story = Story::begin(UsageProvider::Antigravity, FULL, &with(&before, 60.0))?;
        let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
        story.then(EMPTY, &with(&after, 0.0))?;
        assert_eq!(
            status(&story, &filter, EMPTY + 60)?,
            HintStatus::Active,
            "{before}"
        );
    }
    Ok(())
}

#[test]
fn a_missing_window_holds_the_hint_until_its_week_ends() -> Result<()> {
    let end = EMPTY + 2 * HOUR;
    let mut both = google(80.0, 60.0);
    both.0["resources"]["gemini-weekly"] = window(80.0, end);
    let story = Story::begin(UsageProvider::Antigravity, FULL, &both)?;
    let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
    let only_claude = Reading(json!({"plan": "Google AI Ultra",
        "resources": {"3p-weekly": window(0.0, END)}}))
    .plan_read();
    story.then(EMPTY, &only_claude)?;
    assert_eq!(status(&story, &filter, end - 1)?, HintStatus::Active);
    assert_eq!(status(&story, &filter, end)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn use_in_the_next_week_does_not_take_the_landing_back() -> Result<()> {
    let end = EMPTY + 1_800;
    let reading = |percent, end| Reading::weekly(percent, end).saved(&[EXPIRES]).all_read();
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &reading(25.0, end))?;
    let filter = hinted(&[story.id], RECORDED)?;
    story.then(EMPTY, &reading(0.0, end))?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    story.then(EMPTY + 3_000, &reading(25.0, end + WEEK))?;
    assert_eq!(status(&story, &filter, EMPTY + 3_060)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn a_landed_hint_stays_landed_when_the_week_is_missing_from_a_reading() -> Result<()> {
    let reading = |week| {
        Reading::weekly(week, END)
            .with("opus", window(80.0, END))
            .saved(&[])
            .all_read()
    };
    let story = Story::begin(UsageProvider::Claude, FULL, &reading(80.0))?;
    let filter = hinted_for(Provider::Claude, &[story.id], RECORDED, BY)?;
    story.then(EMPTY, &reading(0.0))?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    let mut partial = reading(0.0);
    partial.0["resources"]["weekly"] = Value::Null;
    for at in [EMPTY + 600, EMPTY + 1_200] {
        story.then(at, &partial)?;
        assert_eq!(status(&story, &filter, at + 60)?, HintStatus::Landed);
    }
    Ok(())
}

#[test]
fn use_measured_by_another_plan_does_not_take_the_landing_back() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    story.then(EMPTY, &used(20.0))?;
    for (at, percent) in [(EMPTY + 600, 80.0), (EMPTY + 1_200, 81.0)] {
        story.then(at, &used(percent).plan(json!("Plus")))?;
        assert_eq!(status(&story, &filter, at + 60)?, HintStatus::Landed);
    }
    Ok(())
}

#[test]
fn a_missing_window_without_an_end_holds_the_hint() -> Result<()> {
    let mut before = google(80.0, 60.0);
    before.0["resources"]["gemini-weekly"]["resets_at"] = Value::Null;
    let story = Story::begin(UsageProvider::Antigravity, FULL, &before)?;
    let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
    let only_claude = Reading(json!({"plan": "Google AI Ultra",
        "resources": {"3p-weekly": window(0.0, END)}}))
    .plan_read();
    story.then(EMPTY, &only_claude)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    Ok(())
}

#[test]
fn a_refill_before_the_hint_was_recorded_does_not_land_it() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    story.then(EMPTY, &used(0.0))?;
    let filter = hinted_as(
        Provider::Codex,
        &[story.id],
        EMPTY + 600,
        HintTime::At(Timestamp(BY)),
        HintKind::Refill,
    )?;
    assert_eq!(status(&story, &filter, EMPTY + 660)?, HintStatus::Active);
    Ok(())
}

#[test]
fn a_missing_model_window_does_not_decide_for_the_week() -> Result<()> {
    let reading = |week| {
        Reading::weekly(week, END)
            .with("opus", window(80.0, END))
            .saved(&[])
            .all_read()
    };
    let story = Story::begin(UsageProvider::Claude, FULL, &reading(80.0))?;
    let filter = hinted_for(Provider::Claude, &[story.id], RECORDED, BY)?;
    let mut partial = reading(0.0);
    partial.0["resources"]["opus"] = Value::Null;
    story.then(EMPTY, &partial)?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn a_missing_window_without_an_end_holds_for_one_week_at_most() -> Result<()> {
    let mut before = google(80.0, 60.0);
    before.0["resources"]["gemini-weekly"]["resets_at"] = Value::Null;
    let story = Story::begin(UsageProvider::Antigravity, FULL, &before)?;
    let filter = hinted_for(Provider::Antigravity, &[story.id], RECORDED, BY)?;
    let only = |end| {
        Reading(json!({"plan": "Google AI Ultra",
        "resources": {"3p-weekly": window(0.0, end)}}))
        .plan_read()
    };
    story.then(EMPTY, &only(END))?;
    assert_eq!(status(&story, &filter, EMPTY + 60)?, HintStatus::Active);
    let later = EMPTY + 8 * DAY;
    story.then(later, &only(END + 14 * DAY))?;
    assert_eq!(status(&story, &filter, later + 60)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn a_target_that_shows_only_a_balance_keeps_the_hint_past_its_old_week() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    let soon = EMPTY + HOUR;
    let other = story.db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "two@example.com",
        &CandidateIdentity::OAuth(Some("subject-two".into())),
        &secret(),
        (FULL, &Reading::weekly(80.0, soon).0),
    )?;
    let filter = hinted(&[story.id, other], RECORDED)?;
    let balance = json!({"plan": "Pro", "resources": {"credits":
        {"kind": "balance", "currency": "USD", "available": 5.0}}});
    let version = story.db.version(other)?;
    for at in [EMPTY, soon + HOUR] {
        story.db.put_snapshot(other, version, at, &balance)?;
    }
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(story.cause(soon + HOUR + 60)?.as_deref(), PROVIDER);
    assert_eq!(
        status(&story, &filter, soon + HOUR + 60)?,
        HintStatus::Active
    );
    Ok(())
}

#[test]
fn a_landed_hint_stays_landed_when_only_a_balance_is_left() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    story.then(EMPTY, &used(0.0))?;
    let balance = json!({"plan": "Pro", "resources": {"credits":
        {"kind": "balance", "currency": "USD", "available": 5.0}}});
    for at in [EMPTY + HOUR, END + HOUR] {
        story.then(at, &Reading(balance.clone()))?;
        assert_eq!(status(&story, &filter, at + 60)?, HintStatus::Landed);
    }
    Ok(())
}

#[test]
fn an_account_whose_week_is_missing_from_one_reading_still_takes_hints() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    let balance = json!({"plan": "Pro", "resources": {"credits":
        {"kind": "balance", "currency": "USD", "available": 5.0}}});
    story.then(EMPTY, &Reading(balance))?;
    for (now, expected) in [(EMPTY + 60, true), (END + HOUR, false)] {
        let view = story.view(&ViewFilter::default(), now)?;
        let account = &view.groups[0].accounts[0];
        assert_eq!(takes_hints(account, UsageProvider::ChatGpt), expected);
    }
    Ok(())
}

#[test]
fn a_plan_confirmed_after_the_fall_is_used_when_the_level_returns() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    let filter = hinted(&[story.id], RECORDED)?;
    let unread = Reading::weekly(0.0, END)
        .saved(&[EXPIRES])
        .saved_read()
        .plan(Value::Null);
    story.then(EMPTY, &unread)?;
    story.then(EMPTY + 600, &used(1.0))?;
    assert_eq!(status(&story, &filter, EMPTY + 660)?, HintStatus::Landed);
    story.then(EMPTY + 1_200, &used(85.0).plan(json!("Plus")))?;
    assert_eq!(status(&story, &filter, EMPTY + 1_260)?, HintStatus::Landed);
    Ok(())
}

#[test]
fn a_reset_before_the_hint_does_not_land_it_when_only_a_balance_is_left() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(80.0))?;
    story.then(EMPTY, &used(0.0))?;
    let balance = json!({"plan": "Pro", "resources": {"credits":
        {"kind": "balance", "currency": "USD", "available": 5.0}}});
    let at = END + HOUR;
    story.then(at, &Reading(balance))?;
    let by = HintTime::By(Timestamp(at + DAY));
    let filter = hinted_as(
        Provider::Codex,
        &[story.id],
        EMPTY + 600,
        by,
        HintKind::Refill,
    )?;
    assert_eq!(status(&story, &filter, at + 60)?, HintStatus::Active);
    Ok(())
}

#[test]
fn a_hint_waits_for_each_window_also_when_only_a_balance_is_left() -> Result<()> {
    let both = |gemini: f64, other: f64| {
        let mut reading = Reading::weekly(0.0, END).all_read();
        reading.0["resources"] = json!({"gemini-weekly": window(gemini, END),
            "3p-weekly": window(other, END)});
        reading
    };
    let balance = json!({"plan": "Pro", "resources": {"credits":
        {"kind": "balance", "currency": "USD", "available": 5.0}}});
    for (left, expected) in [(80.0, HintStatus::Active), (0.0, HintStatus::Landed)] {
        let story = Story::begin(UsageProvider::Antigravity, FULL, &both(80.0, 80.0))?;
        let filter = hinted_for(
            Provider::Antigravity,
            &[story.id],
            RECORDED,
            END + 10 * HOUR,
        )?;
        story.then(EMPTY, &both(0.0, left))?;
        assert_eq!(status(&story, &filter, EMPTY + 60)?, expected, "{left}");
        for at in [EMPTY + HOUR, END + HOUR] {
            story.then(at, &Reading(balance.clone()))?;
            assert_eq!(status(&story, &filter, at + 60)?, expected, "{left}");
        }
    }
    Ok(())
}
