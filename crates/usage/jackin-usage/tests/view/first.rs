// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::export::SpendPriorityExport;
use jackin_usage::state::{FreshnessState, LastOutcome};
use jackin_usage::view::render;
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, MeterTree, Role, ScheduleActionKind, Unit, UsageView,
    spend_plan, spend_priority_lines, spend_priority_rows, spend_summary_lines,
};

use super::priority::{account, at, balance, balance_with_key, meter, provider_view, reset, view};
use super::{NOW, Result};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;
const USD: Unit = Unit::Money(Currency::USD);

fn weekly(used: f64, resets_at: i64) -> Meter {
    Meter {
        window_secs: Some(7 * 86_400),
        ..meter("Weekly", Role::Overall, used, Some(at(resets_at)))
    }
}

fn summary(view: &UsageView, columns: u16) -> String {
    render::plain(&spend_summary_lines(view, &Ctx::new(columns)))
}

fn failed(mut account: AccountQuota) -> AccountQuota {
    account.outcome = LastOutcome::Failed {
        kind: FailureKind::Service,
        message: "unavailable".to_owned(),
        retry_at: None,
        failed_at: Some(NOW.0),
    };
    account
}

fn read(mut account: AccountQuota, freshness: FreshnessState) -> AccountQuota {
    account.freshness = freshness;
    account
}

#[test]
fn the_summary_names_what_to_start_and_what_to_claim_now() {
    let view = view(vec![
        account(1, "late", Vec::new(), vec![weekly(0.5, 5 * HOUR)]),
        account(2, "calm", Vec::new(), vec![weekly(0.5, 5 * DAY)]),
        account(
            3,
            "capped",
            vec![reset("weekly", at(3 * DAY), 1)],
            vec![weekly(1.0, 6 * DAY)],
        ),
        account(
            4,
            "money",
            vec![balance("Prepaid", 20.0, USD, Some(at(12 * HOUR)))],
            Vec::new(),
        ),
    ]);
    let text = summary(&view, 160);
    let lines: Vec<_> = text.lines().map(str::trim_end).collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(
        lines[0].starts_with("Now      Claude · no email · "),
        "{text}"
    );
    assert!(
        text.contains("late · Weekly 50% used · needs 10.0%/h until Wed 03:37"),
        "{text}"
    );
    assert!(
        text.contains("money · 20 USD · Prepaid · [API key] until Wed 10:37"),
        "{text}"
    );
    assert!(lines[2].starts_with("Claim    "), "{text}");
    assert!(
        lines[2].contains("capped · 1 ready weekly reset · by Fri 22:37"),
        "{text}"
    );
    assert!(
        !text.contains("calm") && !text.contains("Look at"),
        "{text}"
    );
}

#[test]
fn without_urgent_work_the_summary_names_the_next_start() {
    let next = view(vec![
        account(1, "later", Vec::new(), vec![weekly(0.5, 6 * DAY)]),
        account(2, "sooner", Vec::new(), vec![weekly(0.5, 5 * DAY)]),
    ]);
    let text = summary(&next, 160);
    assert_eq!(
        text.trim_end(),
        "Now      nothing has to start yet · next: Claude · no email · sooner, by Sun 10:37"
    );
    assert_eq!(summary(&view(Vec::new()), 160), "");
}

#[test]
fn look_at_names_each_real_cause_and_nothing_else() {
    let window = || vec![weekly(0.5, 5 * DAY)];
    let old = FreshnessState::Stale {
        fetched_at: NOW.0 - 30 * HOUR,
    };
    let view = view(vec![
        account(
            1,
            "good",
            vec![balance("Dated", 5.0, USD, Some(at(5 * DAY)))],
            window(),
        ),
        failed(account(2, "broken", Vec::new(), window())),
        read(account(3, "old", Vec::new(), window()), old),
        read(
            account(4, "unread", Vec::new(), Vec::new()),
            FreshnessState::NeverRead,
        ),
        account(
            5,
            "undated",
            vec![balance("Prepaid", 5.0, USD, None)],
            Vec::new(),
        ),
        account(
            6,
            "empty",
            vec![
                balance("Prepaid", 0.0, USD, None),
                balance("payAsYouGo", 9.0, USD, None),
            ],
            Vec::new(),
        ),
    ]);
    let text = summary(&view, 200);
    let look = &text[text.find("Look at").unwrap_or(text.len())..];
    for (cause, name) in [
        ("failed reading", "broken"),
        ("never read", "unread"),
        ("old reading", "old (1d 6h)"),
    ] {
        let line = look.lines().find(|line| line.contains(cause));
        assert!(
            line.is_some_and(|line| line.trim_end().ends_with(name)),
            "{cause}\n{text}"
        );
    }
    assert_eq!(look.lines().count(), 3, "{text}");
    assert!(
        !look.contains("good") && !look.contains("undated") && !look.contains("empty"),
        "{text}"
    );
}

#[test]
fn many_accounts_with_one_cause_are_counted_and_every_width_holds() {
    let accounts = (1..=6)
        .map(|id| failed(account(id, &format!("name-{id}"), Vec::new(), Vec::new())))
        .chain([account(9, "late", Vec::new(), vec![weekly(0.1, 5 * HOUR)])])
        .collect();
    let view = view(accounts);
    let text = summary(&view, 200);
    assert!(
        text.contains("name-3 · 3 more") && !text.contains("name-4"),
        "{text}"
    );
    for columns in [40, 60, 80, 100, 160] {
        for line in summary(&view, columns).lines() {
            let width = jackin_usage::view::text::width(line);
            assert!(width <= usize::from(columns), "{columns}: {line}");
        }
    }
}

#[test]
fn each_window_row_shows_the_pace_it_needs_and_a_balance_shows_none() -> Result<()> {
    let view = view(vec![
        account(1, "week", Vec::new(), vec![weekly(0.5, 100 * HOUR)]),
        account(2, "slow", Vec::new(), vec![weekly(0.89, 6 * DAY)]),
        account(
            3,
            "money",
            vec![balance("Prepaid", 20.0, USD, Some(at(5 * DAY)))],
            Vec::new(),
        ),
    ]);
    for columns in [80, 160] {
        let text = render::plain(&spend_priority_lines(&view, &Ctx::new(columns)));
        assert!(text.contains("needs ~12h · 0.5%/h"), "{text}");
        assert_eq!(text.matches("%/h").count(), 3, "{text}");
        assert!(text.contains("· 0.1%/h"), "{text}");
        let money = text
            .lines()
            .find(|line| line.contains("Spend before"))
            .ok_or("balance")?;
        assert!(!money.contains("%/h"), "{text}");
    }
    Ok(())
}

#[test]
fn the_shown_pace_is_exact_on_a_tenth_and_rounds_up_above_it() {
    for (left, shown) in [
        (0.2, "0.2%/h"),
        (0.200_000_05, "0.3%/h"),
        (0.3, "0.3%/h"),
        (0.100_000_05, "0.2%/h"),
    ] {
        let view = view(vec![account(
            1,
            "week",
            Vec::new(),
            vec![weekly(1.0 - left, 100 * HOUR)],
        )]);
        let text = render::plain(&spend_priority_lines(&view, &Ctx::new(160)));
        assert!(text.contains(&format!("· {shown}")), "{left}: {text}");
    }
}

fn kimi(booster_at: i64, used: f64, weekly_at: i64) -> UsageView {
    provider_view(
        UsageProvider::Kimi,
        vec![account(
            1,
            "weekly budget",
            vec![balance_with_key(
                "booster",
                "Booster balance",
                25.0,
                USD,
                Some(at(booster_at)),
            )],
            vec![meter("Weekly", Role::Overall, used, Some(at(weekly_at)))],
        )],
    )
}

#[test]
fn a_line_under_now_takes_all_its_parts_from_one_step() {
    let booster = "Now      Kimi · no email · weekly budget · 25 USD · Booster · until 23:37";
    let text = summary(&kimi(HOUR, 0.59, 2 * DAY), 160);
    assert_eq!(text.trim_end(), booster);

    let both = summary(&kimi(HOUR, 0.5, 5 * HOUR), 160);
    let lines: Vec<_> = both.lines().map(str::trim_end).collect();
    assert_eq!(lines.len(), 2, "{both}");
    assert_eq!(lines[0], booster);
    assert_eq!(
        lines[1].trim_start(),
        "Kimi · no email · weekly budget · Weekly 50% used · needs 10.0%/h until Wed 03:37"
    );
}

fn saver(used: Option<f64>, expires: i64) -> AccountQuota {
    let month = used.map(|used| Meter {
        window_secs: Some(30 * 86_400),
        ..meter("Monthly", Role::Overall, used, Some(at(20 * DAY)))
    });
    let saved = vec![reset("full", at(expires), 1)];
    account(1, "saver", saved, month.into_iter().collect())
}

fn behind_a_used_up_week(used: f64) -> AccountQuota {
    let mut both = account(
        1,
        "saver",
        vec![reset("gemini", at(12 * HOUR), 1)],
        vec![weekly(1.0, 11 * HOUR)],
    );
    both.meter_trees.push(MeterTree {
        root: Meter {
            key: "gemini-weekly".to_owned(),
            role: Role::Scoped,
            window_secs: Some(30 * 86_400),
            ..weekly(used, 20 * DAY)
        },
        children: Vec::new(),
    });
    both
}

#[test]
fn a_saved_reset_without_a_proven_used_up_window_is_a_note_and_never_a_redemption() -> Result<()> {
    let old = FreshnessState::Stale {
        fetched_at: NOW.0 - DAY,
    };
    let keep = "Keep; claim when the window is at 100%; expires";
    let unknown = "Keep; used share not known; expires";
    let blocked = "Keep; another used-up window blocks it; expires";
    let expiring = "Look at  saved reset expires Wed 10:37,";
    let who = "Claude · no email · saver";
    for (name, saver, note, attention) in [
        (
            "unused",
            saver(Some(0.0), 2 * DAY),
            format!("{keep} Thu 22:37"),
            None,
        ),
        (
            "unknown",
            saver(None, 2 * DAY),
            format!("{unknown} Thu 22:37"),
            None,
        ),
        (
            "unknown, last day",
            saver(None, 12 * HOUR),
            format!("{unknown} Wed 10:37"),
            Some(format!("{expiring} used share not known · {who}")),
        ),
        (
            "old reading at the cap",
            read(saver(Some(1.0), 12 * HOUR), old),
            format!("{unknown} Wed 10:37"),
            Some(format!("{expiring} used share not known · {who}")),
        ),
        (
            "half used, last day",
            saver(Some(0.5), 12 * HOUR),
            format!("{keep} Wed 10:37"),
            Some(format!("{expiring} window 50% used · {who}")),
        ),
        (
            "blocked and half used",
            behind_a_used_up_week(0.5),
            format!("{keep} Wed 10:37"),
            Some(format!("{expiring} window 50% used · {who}")),
        ),
        (
            "blocked and used up",
            behind_a_used_up_week(1.0),
            format!("{blocked} Wed 10:37"),
            Some(format!("{expiring} window 100% used · {who}")),
        ),
    ] {
        let view = view(vec![saver]);
        let text = summary(&view, 160);
        assert!(!text.contains("Claim"), "{name}: {text}");
        match attention {
            Some(line) => assert!(text.contains(&line), "{name}: {text}"),
            None => assert!(!text.contains("saved reset"), "{name}: {text}"),
        }
        let rows = spend_priority_rows(&view);
        let exported = serde_json::to_value(SpendPriorityExport::from(rows[0].clone()))?;
        assert_eq!(exported["recommendation"], note.as_str(), "{name}");
        assert_eq!(exported["spare"], true, "{name}");
        assert!(spend_plan(&view).is_empty(), "{name}");
        let table = render::plain(&spend_priority_lines(&view, &Ctx::new(160)));
        assert!(
            table.contains(&note) && table.contains("│ 1 │ - "),
            "{name}: {table}"
        );
    }
    Ok(())
}

#[test]
fn a_saved_reset_of_a_used_up_window_is_claimed() {
    let capped = view(vec![saver(Some(1.0), 2 * DAY)]);
    assert_eq!(
        summary(&capped, 160).trim_end(),
        "Claim    Claude · no email · saver · 1 ready full reset · by Thu 22:37"
    );
    let plan = &spend_plan(&capped)[0];
    assert_eq!(plan.phases[0].kind, ScheduleActionKind::RedeemReset);

    let mut two = saver(Some(1.0), 2 * DAY);
    two.notes = vec![reset("full", at(2 * DAY), 2)];
    assert!(summary(&view(vec![two]), 160).contains("claim one of 2 ready full resets"));
}
