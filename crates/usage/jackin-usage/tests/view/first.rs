// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_usage::accounts::{FailureKind, UsageProvider};
use jackin_usage::export::SpendPriorityExport;
use jackin_usage::state::{FreshnessState, LastOutcome};
use jackin_usage::view::render;
use jackin_usage::view::{
    AccountQuota, Ctx, Currency, Meter, MeterTree, Role, ScheduleActionKind, Unit, UsageView,
    spend_plan, spend_plan_lines, spend_priority_lines, spend_priority_rows, spend_summary_lines,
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

#[test]
fn a_saved_reset_is_claimed_only_at_the_cap_or_when_it_would_be_lost() {
    let monthly = |used, count, expires| {
        let month = Meter {
            window_secs: Some(30 * 86_400),
            ..meter("Monthly", Role::Overall, used, Some(at(20 * DAY)))
        };
        let saved = vec![reset("full", at(expires), count)];
        summary(&view(vec![account(1, "saver", saved, vec![month])]), 160)
    };
    for (name, used, expires) in [
        ("unused", 0.0, 2 * DAY),
        ("unused at the last hour", 0.0, HOUR),
        ("99 percent, far", 0.99, 12 * DAY),
        ("99 percent, cap comes first", 0.99, 20 * HOUR),
        ("half used, days left", 0.5, 3 * DAY),
    ] {
        let text = monthly(used, 1, expires);
        assert!(!text.contains("Claim"), "{name}: {text}");
    }
    assert_eq!(monthly(0.0, 1, 2 * DAY), "");
    let capped = monthly(1.0, 1, 2 * DAY);
    assert!(
        capped.contains("Claim    Claude · no email · saver · 1 ready full reset · by Thu 22:37"),
        "{capped}"
    );
    assert!(monthly(1.0, 2, 2 * DAY).contains("claim one of 2 ready full resets"));
    let last = monthly(0.5, 1, 3 * HOUR);
    assert!(
        last.contains(
            "1 ready full reset · expires before the window is used up · claim last, by Wed 01:37"
        ),
        "{last}"
    );
    let saved = vec![reset("full", at(HOUR), 1)];
    let unknown = summary(&view(vec![account(1, "saver", saved, Vec::new())]), 160);
    assert!(!unknown.contains("Claim"), "{unknown}");
}

fn saver(used: f64, expires: i64) -> UsageView {
    let month = Meter {
        window_secs: Some(30 * 86_400),
        ..meter("Monthly", Role::Overall, used, Some(at(20 * DAY)))
    };
    let saved = vec![reset("full", at(expires), 1)];
    view(vec![account(1, "saver", saved, vec![month])])
}

fn advice(view: &UsageView) -> Result<String> {
    let rows = spend_priority_rows(view);
    let plans = spend_plan(view);
    let step = &rows[0].steps[0].recommendation;
    let phase = &plans[0].phases[0];
    let exported = serde_json::to_value(SpendPriorityExport::from(rows[0].clone()))?;
    assert_eq!(exported["recommendation"], step.as_str());
    assert_eq!(&phase.summary, step);
    assert_eq!(phase.kind, ScheduleActionKind::RedeemReset);
    for lines in [
        spend_priority_lines(view, &Ctx::new(99)),
        spend_plan_lines(view, &Ctx::new(99)),
    ] {
        let text = render::plain(&lines);
        let words: Vec<_> = text.split_whitespace().collect();
        assert!(words.join(" ").contains(step.as_str()), "{text}");
    }
    Ok(step.clone())
}

#[test]
fn every_report_says_to_use_the_window_before_the_saved_reset() -> Result<()> {
    let unused = saver(0.0, 2 * DAY);
    assert_eq!(
        advice(&unused)?,
        "Burn monthly first; expires before the window is used up, claim last, by Thu 22:37"
    );
    assert_eq!(
        spend_plan(&unused)[0].phases[0].starts_at,
        at(2 * DAY - HOUR)
    );

    let enough = saver(0.5, 3 * DAY);
    assert_eq!(
        advice(&enough)?,
        "Burn monthly first, then claim at the cap, by Fri 22:37"
    );
    let starts_at = spend_plan(&enough)[0].phases[0].starts_at;
    assert!(
        starts_at > at(2 * DAY) && starts_at < at(3 * DAY),
        "{starts_at:?}"
    );

    let short = saver(0.5, 3 * HOUR);
    assert_eq!(
        advice(&short)?,
        "Burn monthly first; expires before the window is used up, claim last, by Wed 01:37"
    );
    assert_eq!(spend_plan(&short)[0].phases[0].starts_at, at(2 * HOUR));

    assert_eq!(
        advice(&saver(1.0, 2 * DAY))?,
        "Claim by Thu 22:37, then burn (~4d 7h)"
    );
    let saved = vec![reset("full", at(2 * DAY), 1)];
    let unknown = view(vec![account(1, "saver", saved, Vec::new())]);
    assert_eq!(
        advice(&unknown)?,
        "Used share unknown; look at it before you claim, by Thu 22:37"
    );
    assert!(
        summary(&unknown, 160)
            .contains("Look at  saved reset with an unknown used share · Claude no email saver")
    );
    Ok(())
}

#[test]
fn a_full_reset_waits_when_only_a_model_window_is_used_up() {
    let mut capped_model = account(
        1,
        "model",
        vec![reset("full", at(3 * DAY), 1)],
        vec![weekly(0.4, 5 * DAY)],
    );
    capped_model.meter_trees[0].children.push(Meter {
        key: "fable".to_owned(),
        name: "Fable weekly".to_owned(),
        role: Role::Scoped,
        ..weekly(1.0, 4 * DAY)
    });
    let view = view(vec![capped_model]);
    let rows = spend_priority_rows(&view);
    assert_eq!(rows[0].spendable, "Weekly 40% used", "{rows:?}");
    assert!(!summary(&view, 160).contains("Claim"));
}

#[test]
fn a_reset_behind_another_used_up_window_waits_and_is_not_claimed_unused() -> Result<()> {
    let blocked = |used| {
        let mut both = account(
            1,
            "both",
            vec![reset("gemini", at(3 * DAY), 1)],
            vec![weekly(1.0, DAY)],
        );
        both.meter_trees.push(MeterTree {
            root: Meter {
                key: "gemini-weekly".to_owned(),
                name: "Gemini weekly".to_owned(),
                role: Role::Scoped,
                window_secs: Some(30 * 86_400),
                ..weekly(used, 20 * DAY)
            },
            children: Vec::new(),
        });
        view(vec![both])
    };
    assert_eq!(
        advice(&blocked(0.0))?,
        "Wait until Weekly resets Wed 22:37, then burn gemini weekly first, claim last, by Fri 22:37"
    );
    assert_eq!(
        advice(&blocked(1.0))?,
        "Claim after Weekly resets Wed 22:37, by Fri 22:37"
    );
    Ok(())
}
