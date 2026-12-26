// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::state::{FreshnessState, LastOutcome};
use jackin_usage::view::render;
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, Report, Role, Unit, UsageView, report,
};

use super::priority::{
    account, at, balance, balance_with_key, meter, provider_view, reset, spend_section, view,
};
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
    let text = render::plain(&report(view, &Ctx::new(columns), Report::Usage));
    let start = text
        .find("Now ")
        .or_else(|| text.find("Look at "))
        .unwrap_or(text.len());
    let tail = &text[start..];
    tail.split("\n\n").next().unwrap_or("").to_owned()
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
fn the_summary_names_what_to_start_now_and_no_saved_reset() {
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
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].starts_with("Now      Claude · no email · "),
        "{text}"
    );
    assert!(
        text.contains("late · Weekly · until Wed 03:37 · needs 10.0%/h"),
        "{text}"
    );
    assert!(
        text.contains("money · 20 USD · Prepaid · [API key] until Wed 10:37"),
        "{text}"
    );
    assert!(
        !text.contains("calm") && !text.contains("capped") && !text.contains("Look at"),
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
    assert!(text.contains("nothing has to start yet"), "{text}");
    assert!(
        text.contains("next: Claude · no email · sooner · Weekly · start by Sun 10:37"),
        "{text}"
    );
    assert!(summary(&view(Vec::new()), 160).contains("No accounts in this scope"));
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
        ("never read", "1 account never read"),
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
        text.contains("6 failed readings") && !text.contains("name-4"),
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
        let text = render::plain(&spend_section(&view, &Ctx::new(columns)));
        assert!(text.contains("~12h") && text.contains("0.5%/h"), "{text}");
        assert_eq!(text.matches("%/h").count(), 3, "{text}");
        assert!(text.contains("0.1%/h"), "{text}");
        let money = text
            .split_once("money")
            .ok_or("balance")?
            .1
            .split_once("Spend before")
            .ok_or("balance action")?
            .0;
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
        let text = render::plain(&spend_section(&view, &Ctx::new(160)));
        assert!(text.contains(shown), "{left}: {text}");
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

#[test]
fn a_saved_reset_that_leads_a_row_leaves_the_summary_without_a_line() {
    let month = Meter {
        window_secs: Some(30 * 86_400),
        ..meter("Monthly", Role::Overall, 0.0, Some(at(20 * DAY)))
    };
    let unused = vec![reset("full", at(2 * DAY), 1)];
    let capped = vec![reset("weekly", at(3 * DAY), 1)];
    for (saved, window) in [(unused, month), (capped, weekly(1.0, 6 * DAY))] {
        let view = view(vec![account(1, "saver", saved, vec![window])]);
        assert!(!summary(&view, 160).contains("saver"));
        let dashboard = render::plain(&report(&view, &Ctx::new(160), Report::Usage));
        assert!(dashboard.contains("Spend first"), "{dashboard}");
        assert!(!dashboard.contains("No spending scheduled"), "{dashboard}");
    }
}

#[test]
fn balances_that_are_only_urgent_together_name_the_first_one() {
    let view = view(vec![account(
        1,
        "money",
        vec![
            balance_with_key("one", "First grant", 20.0, USD, Some(at(35 * HOUR))),
            balance_with_key("two", "Second grant", 30.0, USD, Some(at(36 * HOUR))),
        ],
        Vec::new(),
    )]);
    let text = summary(&view, 160);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.starts_with("Now      Claude · no email · money · 20 USD · First grant"),
        "{text}"
    );
}

#[test]
fn balances_that_make_a_plan_urgent_come_before_a_calm_window() {
    let mut view = kimi(35 * HOUR, 0.5, 5 * DAY);
    view.groups[0].accounts[0].notes.push(balance_with_key(
        "second",
        "Second booster",
        25.0,
        USD,
        Some(at(36 * HOUR)),
    ));
    let text = summary(&view, 160);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("25 USD · Booster · until"), "{text}");
    assert!(!text.contains("Weekly"), "{text}");
}
