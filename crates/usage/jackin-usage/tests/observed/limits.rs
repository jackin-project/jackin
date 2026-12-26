// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::CriticalWrite;
use jackin_usage::accounts::{CandidateIdentity, UsageProvider};
use jackin_usage::view::ViewFilter;
use serde_json::{Value, json};

use super::story::{DAY, EMPTY, FULL, HOUR, Reading, Result, Story, secret, window};

const FAR: i64 = FULL + 400 * DAY;

fn models(names: impl Iterator<Item = String>, used: f64) -> Reading {
    let resources = names.map(|name| (format!("{name}/weekly"), window(used, FAR)));
    Reading(json!({"resources": Value::Object(resources.collect())}))
}

fn numbered(numbers: std::ops::Range<usize>, used: f64) -> Reading {
    models(numbers.map(|number| format!("model-{number}")), used)
}

fn stored(story: &Story) -> Result<Value> {
    let (_, _, snapshot) = story.db.snapshots()?.pop().ok_or("no account")?;
    Ok(snapshot.ok_or("no reading")?)
}

#[test]
fn a_reading_with_too_many_windows_fails_and_keeps_the_last_one() -> Result<()> {
    let story = Story::begin(UsageProvider::MiniMax, FULL, &numbered(0..64, 80.0))?;
    story.then(EMPTY, &numbered(0..64, 0.0))?;
    let last = stored(&story)?;
    assert_eq!(
        story.exported(EMPTY + 60)?.as_array().map(Vec::len),
        Some(64)
    );
    let long_name = models(std::iter::once("m".repeat(300)), 0.0);
    for oversized in [numbered(0..65, 0.0), long_name] {
        let error = story
            .then(EMPTY + HOUR, &oversized)
            .expect_err("an oversized reading must fail");
        assert!(error.to_string().contains("too many"), "{error}");
        assert_eq!(stored(&story)?, last);
        assert!(Story::begin(UsageProvider::MiniMax, FULL, &oversized).is_err());
    }
    Ok(())
}

#[test]
fn a_reading_with_too_many_saved_resets_fails_and_keeps_the_last_one() -> Result<()> {
    let saved = |count| Reading::weekly(50.0, FAR).saved(&vec![FULL + 20 * DAY; count]);
    let story = Story::begin(UsageProvider::Claude, FULL, &saved(256))?;
    let last = stored(&story)?;
    let error = story
        .then(EMPTY, &saved(257))
        .expect_err("an oversized reading must fail");
    assert!(error.to_string().contains("too many"), "{error}");
    assert_eq!(stored(&story)?, last);
    story.then(EMPTY, &saved(255))?;
    Ok(())
}

#[test]
fn missing_windows_count_against_the_limit_for_a_month_at_most() -> Result<()> {
    let story = Story::begin(UsageProvider::MiniMax, FULL, &numbered(0..30, 50.0))?;
    story.then(FULL + HOUR, &numbered(30..60, 50.0))?;
    let third = numbered(60..90, 50.0);
    assert!(story.then(FULL + 2 * HOUR, &third).is_err());
    assert!(story.then(FULL + 30 * DAY, &third).is_err());
    story.then(FULL + 32 * DAY, &third)?;
    Ok(())
}

#[test]
fn repeated_falls_do_not_make_the_reading_grow_without_end() -> Result<()> {
    let story = Story::begin(UsageProvider::MiniMax, FULL, &numbered(0..16, 80.0))?;
    let mut sizes = Vec::new();
    for fall in 1..=40 {
        let at = FULL + fall * 4 * HOUR;
        story.then(at, &numbered(0..16, 0.0))?;
        sizes.push(stored(&story)?.to_string().len());
        story.then(at + 2 * HOUR, &numbered(0..16, 80.0))?;
    }
    assert!(sizes[39] <= sizes[19], "{sizes:?}");
    let seen = story.exported(FULL + 161 * HOUR)?;
    let seen = seen.as_array().ok_or("no resets seen")?;
    assert_eq!(seen.len(), 16);
    Ok(())
}

#[test]
fn a_new_login_with_too_many_old_windows_starts_without_them() -> Result<()> {
    let mut story = Story::begin(UsageProvider::MiniMax, FULL, &numbered(0..40, 50.0))?;
    let after = numbered(40..80, 50.0);
    let version = story.version()?;
    story.db.replace_with_snapshot(
        &CriticalWrite::begin(),
        story.id,
        version,
        &CandidateIdentity::OAuth(Some("subject-one".into())),
        None,
        &secret(),
        (EMPTY, &after.0),
    )?;
    story.then(EMPTY + HOUR, &after)?;
    Ok(())
}

#[test]
fn landings_of_rotating_windows_are_bounded_and_a_shown_window_keeps_its_own() -> Result<()> {
    let reading = |round: usize, used: f64, end: i64, week: f64| {
        let names = (0..60).map(|number| format!("round-{round}-model-{number}/weekly"));
        let resources: serde_json::Map<String, Value> =
            names.map(|name| (name, window(used, end))).collect();
        Reading(json!({"plan": "Ultra", "resources": resources}))
            .with("gemini-weekly", window(week, FAR))
            .plan_read()
    };
    let story = Story::begin(
        UsageProvider::Antigravity,
        FULL,
        &reading(0, 80.0, FULL + 360, 80.0),
    )?;
    let mut now = FULL;
    for round in 0..8 {
        let start = FULL + i64::try_from(round)? * 400;
        let end = start + 360;
        if round > 0 {
            story.then(start, &reading(round, 80.0, end, 5.0))?;
        }
        now = start + 10;
        story.then(now, &reading(round, 0.0, end, 5.0))?;
    }
    let view = story.view(&ViewFilter::default(), now)?;
    let (_, account) = view.accounts().next().ok_or("no account")?;
    let landed = &account.provider_resets;
    assert!(landed.contains_key("round-7-model-0/weekly"), "{landed:?}");
    assert_eq!(landed.get("gemini-weekly").map(|at| at.0), Some(FULL + 10));
    assert!(landed.len() <= 256, "{} landings", landed.len());
    Ok(())
}

#[test]
fn rotating_names_of_saved_resets_do_not_make_the_reading_grow_without_end() -> Result<()> {
    let expires = FULL + 20 * DAY;
    let grant = |id: Value, remaining: u64| {
        json!({"id": id, "kind": "weekly",
        "remaining": remaining, "expiresAt": expires})
    };
    let reading = |round: usize| {
        let mut reading = Reading::weekly(50.0, FAR).all_read();
        let mut grants: Vec<Value> = (0..100)
            .map(|number| grant(json!(format!("grant-{round:02}-{number:02}")), 1))
            .collect();
        grants.push(grant(Value::Null, 1_000_000));
        reading.0["resets"] = json!(grants);
        reading
    };
    let story = Story::begin(UsageProvider::Claude, FULL, &reading(0))?;
    let mut sizes = Vec::new();
    for round in 1..=12 {
        story.then(FULL + i64::try_from(round)? * HOUR, &reading(round))?;
        sizes.push(stored(&story)?.to_string().len());
    }
    let largest = sizes[..6].iter().max();
    assert!(sizes[6..].iter().max() <= largest, "{sizes:?}");
    let mut long_name = reading(1);
    long_name.0["resets"][0]["id"] = json!("g".repeat(300));
    assert!(story.then(FULL + 20 * HOUR, &long_name).is_err());
    Ok(())
}
