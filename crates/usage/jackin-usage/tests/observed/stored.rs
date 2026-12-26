// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_core::{CriticalWrite, Provider};
use jackin_usage::accounts::{AccountPreferences, CandidateIdentity, FailureKind, UsageProvider};
use jackin_usage::view::{HintStatus, ViewFilter};
use serde_json::{Value, json};

use super::hints::hinted_for;
use super::story::{
    DAY, EMPTY, END, FULL, HOUR, PROVIDER, Reading, Result, Story, UNKNOWN, WEEK, secret, window,
};

const EXPIRES: i64 = FULL + 20 * DAY;

fn openai(before: &Reading, after: &Reading) -> Result<Option<String>> {
    pair(UsageProvider::ChatGpt, before, after)
}

fn pair(provider: UsageProvider, before: &Reading, after: &Reading) -> Result<Option<String>> {
    let story = Story::begin(provider, FULL, before)?;
    story.then(EMPTY, after)?;
    story.cause(EMPTY + 60)
}

fn used(percent: f64) -> Reading {
    Reading::weekly(percent, END).saved(&[]).all_read()
}

#[test]
fn a_gift_with_an_unchanged_week_end_is_told_with_its_times_and_size() -> Result<()> {
    let google = |gemini: f64, claude: f64| {
        Reading(json!({"plan": "Google AI Ultra", "resources": {
            "gemini-weekly": window(gemini, END), "3p-weekly": window(claude, END)}}))
        .plan_read()
    };
    let story = Story::begin(UsageProvider::Antigravity, FULL, &google(93.9, 40.0))?;
    assert_eq!(story.exported(FULL + 60)?, Value::Null);
    story.then(EMPTY, &google(0.0, 40.0))?;
    let text = story.text(EMPTY + 60)?;
    assert!(text.contains("Resets seen (1)"), "{text}");
    assert!(
        text.contains("reset by the provider between 05:41 and 06:20, 94 percent came back"),
        "{text}"
    );
    let exported = story.exported(EMPTY + 60)?;
    assert_eq!(exported.as_array().map(Vec::len), Some(1), "{exported}");
    let seen = &exported[0];
    assert_eq!(seen["window"], "gemini-weekly");
    assert_eq!(seen["cause"], "provider");
    assert_eq!(seen["from"], FULL);
    assert_eq!(seen["until"], EMPTY);
    assert_eq!(seen["used_percent_before"], 94);
    assert_eq!(seen["used_percent_after"], 0);
    assert_eq!(seen["returned_percent"], 94);
    assert_eq!(seen["resets_at"], END);
    Ok(())
}

#[test]
fn only_a_fall_of_five_points_or_more_counts() -> Result<()> {
    assert_eq!(openai(&used(42.0), &used(38.0))?, None);
    assert_eq!(openai(&used(42.0), &used(37.0))?.as_deref(), PROVIDER);
    let later = Reading::weekly(1.0, END + 5 * DAY).saved(&[]).all_read();
    assert_eq!(openai(&used(42.0), &later)?.as_deref(), PROVIDER);
    Ok(())
}

#[test]
fn a_week_that_ended_is_not_a_gift() -> Result<()> {
    for (old_end, moved, expected) in [
        (EMPTY - 1, WEEK, None),
        (EMPTY + 299, WEEK, None),
        (EMPTY + 301, WEEK, UNKNOWN),
        (EMPTY + 301, 0, PROVIDER),
        (EMPTY + HOUR + 1, WEEK, PROVIDER),
    ] {
        let before = Reading::weekly(90.0, old_end).saved(&[]).all_read();
        let after = Reading::weekly(0.0, old_end + moved).saved(&[]).all_read();
        assert_eq!(
            openai(&before, &after)?.as_deref(),
            expected,
            "old end {} s after the reading, moved by {moved} s",
            old_end - EMPTY
        );
    }
    Ok(())
}

#[test]
fn an_earlier_or_missing_week_end_leaves_the_cause_open() -> Result<()> {
    let ending = |end| Reading::weekly(0.0, end).saved(&[]).all_read();
    assert_eq!(openai(&used(90.0), &ending(END - 60))?.as_deref(), PROVIDER);
    assert_eq!(openai(&used(90.0), &ending(END - 61))?.as_deref(), UNKNOWN);
    let mut endless = used(0.0);
    endless.0["resources"]["weekly"]["resets_at"] = Value::Null;
    assert_eq!(openai(&used(90.0), &endless)?.as_deref(), UNKNOWN);
    let mut endless = used(90.0);
    endless.0["resources"]["weekly"]["resets_at"] = Value::Null;
    assert_eq!(openai(&endless, &used(0.0))?.as_deref(), UNKNOWN);
    assert_eq!(openai(&endless, &used(0.0).plan(json!("Plus")))?, None);
    let holding = endless.saved(&[EXPIRES]);
    assert_eq!(openai(&holding, &used(0.0))?, None);
    Ok(())
}

#[test]
fn a_claimed_saved_reset_is_never_a_gift() -> Result<()> {
    let holding =
        |percent, expiries: &[i64]| Reading::weekly(percent, END).saved(expiries).all_read();
    let before = holding(90.0, &[EXPIRES, EXPIRES + DAY]);
    for (name, after, expected) in [
        (
            "both kept",
            holding(0.0, &[EXPIRES, EXPIRES + DAY]),
            PROVIDER,
        ),
        ("one claimed", holding(0.0, &[EXPIRES + DAY]), None),
        (
            "one claimed, another granted",
            holding(0.0, &[EXPIRES + DAY, EXPIRES + 2 * DAY]),
            None,
        ),
    ] {
        assert_eq!(openai(&before, &after)?.as_deref(), expected, "{name}");
    }
    Ok(())
}

#[test]
fn an_unknown_list_of_saved_resets_leaves_the_cause_open() -> Result<()> {
    let bare = Reading::weekly(90.0, END).plan_read();
    let one = Reading::weekly(0.0, END).saved(&[EXPIRES]).all_read();
    assert_eq!(openai(&bare, &used(0.0))?.as_deref(), UNKNOWN);
    let undated = bare.with(
        "rateLimitResets",
        json!({"kind": "balance", "unit": "resets", "available": 1}),
    );
    assert_eq!(openai(&undated, &one)?.as_deref(), UNKNOWN);
    assert_eq!(openai(&used(90.0), &used(0.0))?.as_deref(), PROVIDER);
    Ok(())
}

#[test]
fn a_saved_reset_that_ran_out_leaves_the_cause_open() -> Result<()> {
    let expiring = |at| Reading::weekly(90.0, END).saved(&[at]).all_read();
    assert_eq!(
        openai(&expiring(FULL + 600), &used(0.0))?.as_deref(),
        UNKNOWN
    );
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &expiring(EMPTY + 600))?;
    story.then(EMPTY, &Reading::weekly(0.0, END).saved(&[EMPTY + 600]))?;
    story.then(EMPTY + HOUR, &used(1.0))?;
    assert_eq!(story.cause(EMPTY + 2 * HOUR)?.as_deref(), UNKNOWN);
    Ok(())
}

#[test]
fn a_changed_plan_explains_the_fall_and_an_unknown_plan_does_not() -> Result<()> {
    let unplanned = used(90.0).plan(Value::Null);
    assert_eq!(
        openai(&used(90.0), &used(0.0).plan(json!("Pro 200")))?,
        None
    );
    assert_eq!(openai(&unplanned, &used(0.0))?.as_deref(), UNKNOWN);
    let holding = unplanned.saved(&[EXPIRES]);
    assert_eq!(openai(&holding, &used(0.0))?, None);
    Ok(())
}

#[test]
fn a_failed_reading_between_leaves_the_cause_open_even_after_a_token_renewal() -> Result<()> {
    let fail = |story: &mut Story, at| -> Result<()> {
        let version = story.version()?;
        story
            .db
            .record_failure(story.id, version, at, FailureKind::Network, None, "offline")?;
        Ok(())
    };
    for renew in [false, true] {
        let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
        fail(&mut story, FULL + 600)?;
        if renew {
            let version = story.version()?;
            story
                .db
                .rotate(&CriticalWrite::begin(), story.id, version, &secret())?;
        }
        story.then(EMPTY, &used(0.0))?;
        assert_eq!(
            story.cause(EMPTY + 60)?.as_deref(),
            UNKNOWN,
            "renewed: {renew}"
        );
    }
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL - HOUR, &used(80.0))?;
    fail(&mut story, FULL - 600)?;
    story.then(FULL, &used(90.0))?;
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(story.cause(EMPTY + 60)?.as_deref(), PROVIDER);
    Ok(())
}

#[test]
fn cached_copies_wait_for_the_next_real_reading() -> Result<()> {
    let later = EMPTY + HOUR;
    let cached = |percent| Reading::weekly(percent, END).saved(&[EXPIRES]);
    let fallen = || -> Result<Story> {
        let story = Story::begin(UsageProvider::Claude, FULL, &cached(90.0))?;
        story.then(EMPTY, &cached(0.0))?;
        assert_eq!(story.cause(EMPTY + 60)?.as_deref(), UNKNOWN);
        Ok(story)
    };

    let story = fallen()?;
    story.then(later, &cached(1.0).plan_read())?;
    assert_eq!(story.cause(later + 60)?.as_deref(), UNKNOWN);
    story.then(later + 600, &cached(2.0).saved_read())?;
    assert_eq!(story.cause(later + 660)?.as_deref(), PROVIDER);
    let seen = story.exported(later + 660)?;
    assert_eq!(seen[0]["from"], FULL);
    assert_eq!(seen[0]["until"], EMPTY);
    assert_eq!(seen[0]["returned_percent"], 90);

    let story = fallen()?;
    story.then(later, &cached(1.0).all_read().plan(json!("Max")))?;
    assert_eq!(story.cause(later + 60)?, None);

    let story = fallen()?;
    story.then(later, &cached(1.0).saved(&[]).all_read())?;
    assert_eq!(story.cause(later + 60)?, None);

    assert_eq!(fallen()?.cause(END - 1)?.as_deref(), UNKNOWN);
    assert_eq!(fallen()?.cause(END)?, None);
    Ok(())
}

#[test]
fn short_windows_new_windows_and_raised_limits_are_not_gifts() -> Result<()> {
    let session = |percent| {
        json!({"kind": "consumption", "unit": "percent", "limit": 100.0, "used": percent,
            "resets_at": EMPTY + HOUR, "window_seconds": 18_000})
    };
    let google = |percent, other: &str| {
        Reading(json!({"plan": "Google AI Pro", "resources": {
            "gemini-weekly": window(percent, END), "gemini-5h": session(percent),
            other: window(percent, END)}}))
        .plan_read()
    };
    let story = Story::begin(UsageProvider::Antigravity, FULL, &google(90.0, "3p-weekly"))?;
    story.then(EMPTY, &google(0.0, "gemini-argon-wtu-weekly"))?;
    let seen = story.exported(EMPTY + 60)?;
    assert_eq!(seen.as_array().map(Vec::len), Some(1), "{seen}");
    assert_eq!(seen[0]["window"], "gemini-weekly");

    let credits = |limit: f64, spent: f64| {
        Reading(
            json!({"plan": "Lite", "period_start": FULL - DAY, "resources": {"tokenPlan":
            {"kind": "consumption", "unit": "credits", "limit": limit, "used": spent,
                "resets_at": END, "window_seconds": WEEK}}}),
        )
        .plan_read()
    };
    let mimo = |after| pair(UsageProvider::Mimo, &credits(100.0, 50.0), &after);
    assert_eq!(mimo(credits(200.0, 50.0))?.as_deref(), UNKNOWN);
    assert_eq!(mimo(credits(100.0, 0.0))?.as_deref(), PROVIDER);
    Ok(())
}

#[test]
fn a_seen_reset_stays_until_its_week_ends_or_a_newer_one_replaces_it() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    story.then(EMPTY, &used(0.0))?;
    story.then(EMPTY + HOUR, &used(30.0))?;
    assert_eq!(story.exported(EMPTY + HOUR)?[0]["until"], EMPTY);
    assert_eq!(story.cause(END - 1)?.as_deref(), PROVIDER);
    assert_eq!(story.cause(END)?, None);
    story.then(EMPTY + 2 * HOUR, &used(3.0))?;
    let seen = story.exported(EMPTY + 2 * HOUR)?;
    assert_eq!(seen.as_array().map(Vec::len), Some(1), "{seen}");
    assert_eq!(seen[0]["until"], EMPTY + 2 * HOUR);
    assert_eq!(seen[0]["returned_percent"], 27);
    Ok(())
}

#[test]
fn a_new_login_keeps_what_was_seen_and_starts_a_new_comparison() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(story.cause(EMPTY + 60)?.as_deref(), PROVIDER);
    let version = story.version()?;
    story.db.replace_with_snapshot(
        &CriticalWrite::begin(),
        story.id,
        version,
        &CandidateIdentity::OAuth(Some("subject-one".into())),
        None,
        &secret(),
        (EMPTY + HOUR, &used(0.0).0),
    )?;
    assert_eq!(story.cause(EMPTY + 2 * HOUR)?.as_deref(), PROVIDER);

    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    let version = story.version()?;
    story.db.replace_with_snapshot(
        &CriticalWrite::begin(),
        story.id,
        version,
        &CandidateIdentity::OAuth(Some("subject-one".into())),
        None,
        &secret(),
        (EMPTY, &used(0.0).0),
    )?;
    assert_eq!(story.cause(EMPTY + 60)?, None);
    Ok(())
}

#[test]
fn use_that_comes_back_after_a_new_login_takes_the_landing_back() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    let filter = hinted_for(Provider::Codex, &[story.id], FULL + 600, EMPTY + 10 * HOUR)?;
    story.then(EMPTY, &used(0.0))?;
    let version = story.version()?;
    story.db.replace_with_snapshot(
        &CriticalWrite::begin(),
        story.id,
        version,
        &CandidateIdentity::OAuth(Some("subject-one".into())),
        None,
        &secret(),
        (EMPTY + 600, &used(1.0).0),
    )?;
    for (at, percent, expected) in [
        (EMPTY + 660, 1.0, HintStatus::Landed),
        (EMPTY + 1_200, 90.0, HintStatus::Active),
    ] {
        story.then(at, &used(percent))?;
        let view = story.view(&filter, at + 60)?;
        assert_eq!(view.expected_resets[0].status, expected, "{percent}");
    }
    assert_eq!(story.cause(EMPTY + 1_260)?.as_deref(), UNKNOWN);
    Ok(())
}

#[test]
fn hidden_windows_stay_hidden() -> Result<()> {
    let both = |percent| {
        Reading(json!({"plan": "Google AI Pro", "resources": {
            "gemini-weekly": window(percent, END), "3p-weekly": window(percent, END)}}))
        .plan_read()
    };
    let story = Story::begin(UsageProvider::Antigravity, FULL, &both(90.0))?;
    story.then(EMPTY, &both(0.0))?;
    let windows = |story: &Story| -> Result<usize> {
        Ok(story.exported(EMPTY + 60)?.as_array().map_or(0, Vec::len))
    };
    assert_eq!(windows(&story)?, 2);
    let account = story.view(&ViewFilter::default(), EMPTY + 60)?;
    assert_eq!(
        account
            .accounts()
            .map(|(_, account)| account.observed.len())
            .sum::<usize>(),
        2
    );
    let mut preferences = AccountPreferences::default();
    preferences.hidden.insert("gemini-weekly".to_owned());
    story.db.set_preferences(story.id, &preferences)?;
    let seen = story.exported(EMPTY + 60)?;
    assert_eq!(seen.as_array().map(Vec::len), Some(1), "{seen}");
    assert_eq!(seen[0]["window"], "3p-weekly");
    assert!(story.text(EMPTY + 60)?.contains("Resets seen (1)"));
    Ok(())
}

#[test]
fn use_that_comes_back_at_once_leaves_the_cause_open_for_that_week() -> Result<()> {
    for (full, level, delay, expected) in [
        (90.0, 90.0, 600, UNKNOWN),
        (90.0, 90.0, HOUR, UNKNOWN),
        (90.0, 89.0, 600, PROVIDER),
        (90.0, 90.0, HOUR + 1, PROVIDER),
        (20.0, 20.0, 600, UNKNOWN),
        (19.0, 19.0, 600, PROVIDER),
    ] {
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(full))?;
        story.then(EMPTY, &used(0.0))?;
        story.then(EMPTY + delay, &used(level))?;
        assert_eq!(
            story.cause(EMPTY + delay + 60)?.as_deref(),
            expected,
            "{full} %, then {level} % after {delay} s"
        );
    }

    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    story.then(EMPTY, &used(0.0))?;
    story.then(EMPTY + 600, &used(90.0))?;
    story.then(EMPTY + 1_200, &used(0.0))?;
    assert_eq!(story.cause(EMPTY + 1_260)?.as_deref(), UNKNOWN);

    let next = |percent| {
        Reading::weekly(percent, END + WEEK)
            .saved(&[EXPIRES])
            .all_read()
    };
    story.then(END + HOUR, &next(80.0))?;
    story.then(END + 2 * HOUR, &next(0.0))?;
    assert_eq!(story.cause(END + 3 * HOUR)?.as_deref(), PROVIDER);
    Ok(())
}

#[test]
fn concealed_names_stay_out_of_the_text() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    story.then(EMPTY, &used(0.0))?;
    assert!(story.text(EMPTY + 60)?.contains("one@example.com"));
    story
        .db
        .set_dashboard_settings(&jackin_usage::dashboard::DashboardSettings {
            conceal_names: true,
            ..Default::default()
        })?;
    let text = story.text(EMPTY + 60)?;
    assert!(text.contains("reset by the provider"), "{text}");
    assert!(!text.contains("one@example.com"), "{text}");
    Ok(())
}

#[test]
fn a_failure_is_recorded_over_a_reading_that_cannot_be_parsed() -> Result<()> {
    let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    rusqlite::Connection::open(story.path())?
        .execute("UPDATE accounts SET snapshot='{broken'", [])?;
    story.db.record_failure(
        story.id,
        story.version()?,
        FULL + 60,
        FailureKind::Network,
        None,
        "offline",
    )?;
    let failure = story.db.failure(story.id)?.ok_or("no failure")?;
    assert_eq!(failure.kind, FailureKind::Network);
    Ok(())
}

#[test]
fn a_grant_replaced_by_another_with_the_same_end_leaves_the_cause_open() -> Result<()> {
    let holding = |percent, id: Value| {
        let mut reading = Reading::weekly(percent, END).saved(&[EXPIRES]).all_read();
        reading.0["resets"][0]["id"] = id;
        reading
    };
    for (before, after, expected) in [
        (json!("a"), json!("a"), PROVIDER),
        (json!("a"), json!("b"), UNKNOWN),
        (json!(1), json!(2), UNKNOWN),
        (json!("a"), Value::Null, UNKNOWN),
        (Value::Null, Value::Null, PROVIDER),
    ] {
        assert_eq!(
            openai(&holding(90.0, before.clone()), &holding(0.0, after.clone()))?.as_deref(),
            expected,
            "{before} then {after}"
        );
    }
    Ok(())
}

#[test]
fn a_claim_found_after_the_use_came_back_removes_the_record() -> Result<()> {
    let holding = |percent| Reading::weekly(percent, END).saved(&[EXPIRES]);
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &holding(90.0).all_read())?;
    story.then(EMPTY, &holding(0.0).plan_read())?;
    story.then(EMPTY + 600, &holding(90.0).plan_read())?;
    assert_eq!(story.cause(EMPTY + 660)?.as_deref(), UNKNOWN);
    story.then(EMPTY + HOUR, &used(91.0))?;
    assert_eq!(story.cause(EMPTY + 2 * HOUR)?, None);
    Ok(())
}

#[test]
fn a_month_that_ends_normally_is_not_a_gift() -> Result<()> {
    let month = |percent, end| {
        let mut window = window(percent, end);
        window["window_seconds"] = json!(30 * DAY);
        Reading(json!({"plan": "Go", "resources": {"monthly": window}})).plan_read()
    };
    let end = EMPTY + 301;
    for (days, expected) in [(28, UNKNOWN), (30, UNKNOWN), (31, UNKNOWN), (33, PROVIDER)] {
        let story = Story::begin(UsageProvider::OpenCode, FULL, &month(90.0, end))?;
        story.then(EMPTY, &month(0.0, end + days * DAY))?;
        assert_eq!(story.cause(EMPTY + 60)?.as_deref(), expected, "{days} days");
    }
    Ok(())
}

#[test]
fn a_grant_with_fewer_uses_left_leaves_the_cause_open() -> Result<()> {
    let holding = |percent, grants: &[(&str, u64)]| {
        let mut reading = Reading::weekly(percent, END).saved(&[]).all_read();
        reading.0["resets"] = grants
            .iter()
            .map(|(id, left)| json!({"id": id, "remaining": left, "expiresAt": EXPIRES}))
            .collect();
        reading.0["resources"]["rateLimitResets"]["available"] =
            json!(grants.iter().map(|(_, left)| left).sum::<u64>());
        reading
    };
    let before = holding(90.0, &[("a", 2)]);
    assert_eq!(
        openai(&before, &holding(0.0, &[("a", 1), ("b", 1)]))?.as_deref(),
        UNKNOWN
    );
    assert_eq!(
        openai(&before, &holding(0.0, &[("a", 2), ("b", 1)]))?.as_deref(),
        PROVIDER
    );
    Ok(())
}

#[test]
fn two_readings_in_one_second_are_compared() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    story.then(FULL, &used(0.0))?;
    assert_eq!(story.cause(FULL + 60)?.as_deref(), PROVIDER);
    Ok(())
}

#[test]
fn a_seen_reset_is_shown_for_thirty_days_without_a_new_reading() -> Result<()> {
    let end = EMPTY + 40 * DAY;
    let reading = |percent| Reading::weekly(percent, end).saved(&[]).all_read();
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &reading(90.0))?;
    story.then(EMPTY, &reading(0.0))?;
    assert_eq!(story.cause(EMPTY + 30 * DAY - 1)?.as_deref(), PROVIDER);
    assert_eq!(story.cause(EMPTY + 30 * DAY)?, None);
    Ok(())
}

#[test]
fn use_that_jumps_after_a_window_without_an_end_is_never_a_gift() -> Result<()> {
    let mut endless = used(90.0);
    endless.0["resources"]["weekly"]["resets_at"] = Value::Null;
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &endless)?;
    for (minutes, percent) in [(0, 20.0), (10, 90.0), (20, 20.0)] {
        story.then(EMPTY + minutes * 60, &used(percent))?;
    }
    assert_eq!(story.cause(EMPTY + 1_260)?.as_deref(), UNKNOWN);
    Ok(())
}

#[test]
fn a_fall_right_after_a_claim_or_a_plan_change_is_never_a_gift() -> Result<()> {
    let full = |plan, expiries: &[i64]| {
        Reading::weekly(90.0, END)
            .saved(expiries)
            .plan(json!(plan))
            .all_read()
    };
    for (name, changed) in [
        ("claimed", full("Pro", &[])),
        ("other plan", full("Plus", &[EXPIRES])),
    ] {
        let mut fallen = changed.clone();
        fallen.0["resources"]["weekly"] = window(0.0, END);
        for (wait, expected) in [(0, UNKNOWN), (HOUR, PROVIDER)] {
            let story = Story::begin(UsageProvider::ChatGpt, FULL, &full("Pro", &[EXPIRES]))?;
            story.then(EMPTY, &changed)?;
            if wait > 0 {
                story.then(EMPTY + wait, &changed)?;
            }
            let fell_at = EMPTY + wait + 600;
            story.then(fell_at, &fallen)?;
            assert_eq!(
                story.cause(fell_at + 60)?.as_deref(),
                expected,
                "{name}, {wait} s"
            );
        }
    }
    Ok(())
}

#[test]
fn a_reading_of_an_older_version_is_no_ground_for_a_gift() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    rusqlite::Connection::open(story.path())?.execute(
        "UPDATE accounts SET snapshot=?1,fetched_at=?2",
        rusqlite::params![used(90.0).0.to_string(), FULL + 60],
    )?;
    story.then(FULL + 120, &used(90.0))?;
    story.then(EMPTY, &used(0.0))?;
    assert_eq!(story.cause(EMPTY + 60)?.as_deref(), UNKNOWN);
    Ok(())
}

#[test]
fn a_claim_or_a_plan_change_seen_across_a_gap_is_never_a_gift() -> Result<()> {
    let full = || Reading::weekly(90.0, END).saved(&[EXPIRES]).all_read();
    let mut unlisted = full();
    unlisted.0["resets"] = json!([]);
    let named = |id: &str| {
        let mut reading = full();
        reading.0["resets"][0]["id"] = json!(id);
        reading
    };
    let mut doubted = full();
    doubted.0["reset_doubt"] = json!(true);
    let no_plan = full().plan(Value::Null);
    let plus = full().plan(json!("Plus"));
    let mut granted = full().saved(&[EXPIRES, EXPIRES + DAY]);
    granted.0["resets"] = full().0["resets"].clone();
    let both = full().saved(&[EXPIRES, EXPIRES + DAY]);
    for (name, readings, expected) in [
        ("plan unread", [full(), no_plan, plus], UNKNOWN),
        (
            "claimed while unlisted",
            [full(), unlisted, full().saved(&[])],
            UNKNOWN,
        ),
        (
            "another one with the same end",
            [named("a"), named("a"), named("b")],
            UNKNOWN,
        ),
        (
            "another name after a nameless reading",
            [named("a"), full(), named("b")],
            UNKNOWN,
        ),
        (
            "the same name after a nameless reading",
            [named("a"), full(), named("a")],
            PROVIDER,
        ),
        (
            "the same one without its name",
            [named("a"), named("a"), full()],
            PROVIDER,
        ),
        ("doubt just ended", [full(), doubted, full()], UNKNOWN),
        (
            "one of two unlisted for a while",
            [both.clone(), granted.clone(), both.clone()],
            PROVIDER,
        ),
        ("granted, listed later", [full(), granted, both], PROVIDER),
        ("nothing changed", [full(), full(), full()], PROVIDER),
    ] {
        let [first, second, third] = readings;
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &first)?;
        story.then(FULL + 600, &second)?;
        story.then(FULL + 1_200, &third)?;
        let mut fallen = third;
        fallen.0["resources"]["weekly"] = window(0.0, END);
        story.then(EMPTY, &fallen)?;
        assert_eq!(story.cause(EMPTY + 60)?.as_deref(), expected, "{name}");
    }
    Ok(())
}

#[test]
fn a_name_replaced_at_the_fall_after_an_unnamed_reading_is_not_a_gift() -> Result<()> {
    let named = |id: &str, used: f64| {
        let mut reading = Reading::weekly(used, END).saved(&[EXPIRES]).all_read();
        reading.0["resets"][0]["id"] = json!(id);
        reading
    };
    for (id, expected) in [("a", PROVIDER), ("b", UNKNOWN)] {
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &named("a", 90.0))?;
        story.then(
            FULL + 600,
            &Reading::weekly(90.0, END).saved(&[EXPIRES]).all_read(),
        )?;
        story.then(EMPTY, &named(id, 0.0))?;
        assert_eq!(story.cause(EMPTY + 60)?.as_deref(), expected, "{id}");
    }
    Ok(())
}

#[test]
fn partial_names_can_reveal_a_changed_saved_reset() -> Result<()> {
    let reading = |first: &str, second: Option<&str>, used: f64| {
        let mut reading = Reading::weekly(used, END)
            .saved(&[EXPIRES, EXPIRES])
            .all_read();
        reading.0["resets"][0]["id"] = json!(first);
        if let Some(id) = second {
            reading.0["resets"][1]["id"] = json!(id);
        }
        reading
    };
    for (partial, expected) in [("a", PROVIDER), ("c", UNKNOWN)] {
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &reading("a", Some("b"), 90.0))?;
        story.then(FULL + 600, &reading(partial, None, 90.0))?;
        story.then(EMPTY, &reading(partial, None, 0.0))?;
        assert_eq!(story.cause(EMPTY + 60)?.as_deref(), expected, "{partial}");
    }
    Ok(())
}

#[test]
fn a_conflicting_partial_name_at_the_fall_is_not_a_gift() -> Result<()> {
    let reading = |first: Option<&str>, second: Option<&str>, used: f64| {
        let mut reading = Reading::weekly(used, END)
            .saved(&[EXPIRES, EXPIRES])
            .all_read();
        if let Some(id) = first {
            reading.0["resets"][0]["id"] = json!(id);
        }
        if let Some(id) = second {
            reading.0["resets"][1]["id"] = json!(id);
        }
        reading
    };
    for (name, expected) in [("a", PROVIDER), ("c", UNKNOWN)] {
        let story = Story::begin(
            UsageProvider::ChatGpt,
            FULL,
            &reading(Some("a"), Some("b"), 90.0),
        )?;
        story.then(FULL + 600, &reading(None, None, 90.0))?;
        story.then(EMPTY, &reading(Some(name), None, 0.0))?;
        assert_eq!(story.cause(EMPTY + 60)?.as_deref(), expected, "{name}");
    }
    Ok(())
}

#[test]
fn a_change_is_remembered_until_an_hour_of_readings_has_passed() -> Result<()> {
    let full = |expiries: &[i64]| Reading::weekly(90.0, END).saved(expiries).all_read();
    for (readings, fell_at, expected) in [
        (&[600][..], 1_200, UNKNOWN),
        (&[], 2 * HOUR, UNKNOWN),
        (&[600, HOUR], HOUR + 600, PROVIDER),
    ] {
        let story = Story::begin(UsageProvider::ChatGpt, FULL, &full(&[EXPIRES]))?;
        story.then(EMPTY, &full(&[]))?;
        for wait in readings {
            story.then(EMPTY + wait, &full(&[]))?;
        }
        story.then(EMPTY + fell_at, &used(0.0))?;
        assert_eq!(
            story.cause(EMPTY + fell_at + 60)?.as_deref(),
            expected,
            "read again after {readings:?} s, fell after {fell_at} s"
        );
    }
    Ok(())
}

#[test]
fn an_old_reading_stays_doubtful_through_a_login_and_a_rewrite() -> Result<()> {
    for logs_in in [true, false] {
        let mut story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
        let old_at = FULL + 60;
        let claimed = used(90.0).saved(&[]);
        rusqlite::Connection::open(story.path())?.execute(
            "UPDATE accounts SET snapshot=?1,fetched_at=?2",
            rusqlite::params![claimed.0.to_string(), old_at],
        )?;
        let read_at = old_at + 2 * HOUR;
        if logs_in {
            let version = story.version()?;
            story.db.replace_with_snapshot(
                &CriticalWrite::begin(),
                story.id,
                version,
                &CandidateIdentity::OAuth(Some("subject-one".into())),
                None,
                &secret(),
                (read_at, &claimed.0),
            )?;
        } else {
            story.then(old_at, &claimed)?;
            story.then(read_at, &claimed)?;
        }
        story.then(read_at + 600, &used(0.0).saved(&[]))?;
        assert_eq!(
            story.cause(read_at + 660)?.as_deref(),
            UNKNOWN,
            "new login: {logs_in}"
        );
    }
    Ok(())
}

#[test]
fn a_gift_an_hour_after_an_update_is_told() -> Result<()> {
    let story = Story::begin(UsageProvider::ChatGpt, FULL, &used(90.0))?;
    rusqlite::Connection::open(story.path())?.execute(
        "UPDATE accounts SET snapshot=?1,fetched_at=?2",
        rusqlite::params![used(90.0).0.to_string(), FULL + 60],
    )?;
    story.then(FULL + 120, &used(90.0))?;
    story.then(FULL + 120 + HOUR, &used(90.0))?;
    story.then(FULL + 2 * HOUR, &used(0.0))?;
    assert_eq!(story.cause(FULL + 2 * HOUR + 60)?.as_deref(), PROVIDER);
    Ok(())
}
