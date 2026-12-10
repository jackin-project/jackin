// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::path::PathBuf;

use jackin_usage_client::{
    Amount, Balance, ClientError, Consumption, Install, InstallSource, Meter, MoneyText, Number,
    Offer, ProviderId, Quota, Reading, Snapshot, Status, TerminalAction, balance_text,
    decode_details, decode_snapshot, meter, resource_order, terminal_script, title,
};

const USAGE: &[u8] = include_bytes!("fixtures/usage.json");
const SNAPSHOT: &[u8] = include_bytes!("fixtures/snapshot.json");
const DETAILS: &[u8] = include_bytes!("fixtures/details.json");
const REFRESH: &[u8] = include_bytes!("fixtures/refresh.json");
const EVOLVED: &[u8] = include_bytes!("fixtures/evolved.json");

fn fail(detail: impl Into<String>) -> ClientError {
    ClientError::Internal {
        detail: detail.into(),
    }
}

fn provider(id: &str) -> Result<ProviderId, ClientError> {
    ProviderId::parse(id)
}

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() < 1e-9
}

fn num(value: f64) -> Number {
    Number { value, exact: None }
}

fn consumption(shape: Consumption) -> Reading {
    Reading::Consumption(shape)
}

fn expect_meter(reading: &Reading) -> Result<Meter, ClientError> {
    meter(reading).ok_or_else(|| fail(format!("no meter for {reading:?}")))
}

fn expect_fraction(
    reading: &Reading,
    used: f64,
    limit: f64,
    fraction: f64,
) -> Result<(), ClientError> {
    let found = expect_meter(reading)?;
    assert!(close(found.used, used), "used {} != {used}", found.used);
    assert!(
        close(found.limit, limit),
        "limit {} != {limit}",
        found.limit
    );
    assert!(
        close(found.fraction_used, fraction),
        "fraction {} != {fraction}",
        found.fraction_used
    );
    assert!(!found.stale);
    Ok(())
}

fn status(status: Status) -> Consumption {
    Consumption {
        used: Some(num(40.0)),
        limit: Some(num(100.0)),
        status: Some(status),
        ..Consumption::default()
    }
}

#[test]
fn meter_uses_used_over_limit_with_the_reported_scale() -> Result<(), ClientError> {
    let percent = consumption(Consumption {
        used: Some(num(25.0)),
        limit: Some(num(100.0)),
        ..Consumption::default()
    });
    expect_fraction(&percent, 25.0, 100.0, 0.25)?;
    let credits = consumption(Consumption {
        used: Some(num(5.0)),
        limit: Some(num(50.0)),
        ..Consumption::default()
    });
    expect_fraction(&credits, 5.0, 50.0, 0.1)?;
    let zero = consumption(Consumption {
        used: Some(num(0.0)),
        limit: Some(num(50.0)),
        ..Consumption::default()
    });
    expect_fraction(&zero, 0.0, 50.0, 0.0)
}

#[test]
fn meter_clamps_overuse_to_a_full_meter() -> Result<(), ClientError> {
    let over = consumption(Consumption {
        used: Some(num(130.0)),
        limit: Some(num(100.0)),
        ..Consumption::default()
    });
    assert!(close(expect_meter(&over)?.fraction_used, 1.0));
    let negative = consumption(Consumption {
        utilization: Some(-0.5),
        ..Consumption::default()
    });
    assert!(close(expect_meter(&negative)?.fraction_used, 0.0));
    Ok(())
}

#[test]
fn meter_prefers_used_and_limit_over_every_other_shape() -> Result<(), ClientError> {
    let all = consumption(Consumption {
        used: Some(num(10.0)),
        limit: Some(num(100.0)),
        utilization: Some(0.9),
        remaining_percent: Some(5.0),
        remaining_fraction: Some(0.01),
        ..Consumption::default()
    });
    expect_fraction(&all, 10.0, 100.0, 0.1)
}

#[test]
fn meter_falls_back_from_utilization_to_percent_to_fraction() -> Result<(), ClientError> {
    let utilization = consumption(Consumption {
        utilization: Some(0.4),
        remaining_percent: Some(5.0),
        remaining_fraction: Some(0.01),
        ..Consumption::default()
    });
    expect_fraction(&utilization, 40.0, 100.0, 0.4)?;
    let remaining_percent = consumption(Consumption {
        remaining_percent: Some(75.0),
        remaining_fraction: Some(0.01),
        ..Consumption::default()
    });
    expect_fraction(&remaining_percent, 25.0, 100.0, 0.25)?;
    let remaining_fraction = Reading::Quota(Quota {
        remaining_fraction: Some(0.94),
        ..Quota::default()
    });
    expect_fraction(&remaining_fraction, 6.0, 100.0, 0.06)
}

#[test]
fn meter_treats_a_zero_limit_with_remaining_percent_as_a_percent_meter() -> Result<(), ClientError>
{
    let minimax = consumption(Consumption {
        used: Some(num(0.0)),
        limit: Some(num(0.0)),
        remaining_percent: Some(99.0),
        base_remaining_percent: Some(99.0),
        status: Some(Status::Limited),
        ..Consumption::default()
    });
    expect_fraction(&minimax, 1.0, 100.0, 0.01)?;
    let no_percent = consumption(Consumption {
        used: Some(num(3.0)),
        limit: Some(num(0.0)),
        ..Consumption::default()
    });
    assert_eq!(meter(&no_percent), None);
    Ok(())
}

#[test]
fn meter_is_absent_without_any_usage_shape() {
    assert_eq!(meter(&consumption(Consumption::default())), None);
    assert_eq!(meter(&Reading::Quota(Quota::default())), None);
    let only_limit = consumption(Consumption {
        limit: Some(num(100.0)),
        ..Consumption::default()
    });
    assert_eq!(meter(&only_limit), None);
}

#[test]
fn meter_is_absent_for_readings_that_are_not_windows() {
    let balance = Reading::Balance(Balance {
        used: Some(num(1.0)),
        limit: Some(num(2.0)),
        utilization: Some(0.5),
        ..Balance::default()
    });
    let amount = Reading::Amount(Amount {
        utilization: Some(0.5),
        ..Amount::default()
    });
    let offer = Reading::Offer(Offer::default());
    let unknown = Reading::Unknown {
        kind: "galaxy".to_owned(),
    };
    for reading in [balance, amount, offer, unknown] {
        assert_eq!(meter(&reading), None, "{reading:?}");
    }
}

#[test]
fn meter_hides_unlimited_not_in_plan_and_unreported() {
    for hidden in [Status::Unlimited, Status::NotInPlan, Status::Unreported] {
        assert_eq!(
            meter(&consumption(status(hidden.clone()))),
            None,
            "{hidden:?}"
        );
    }
}

#[test]
fn meter_shows_an_exhausted_window_full() -> Result<(), ClientError> {
    let with_data = consumption(status(Status::Exhausted));
    expect_fraction(&with_data, 100.0, 100.0, 1.0)?;
    let bare = consumption(Consumption {
        status: Some(Status::Exhausted),
        ..Consumption::default()
    });
    assert!(close(expect_meter(&bare)?.fraction_used, 1.0));
    Ok(())
}

#[test]
fn meter_reads_a_limited_or_unknown_status_from_the_data() -> Result<(), ClientError> {
    expect_fraction(&consumption(status(Status::Limited)), 40.0, 100.0, 0.4)?;
    expect_fraction(
        &consumption(status(Status::Unknown("paused".to_owned()))),
        40.0,
        100.0,
        0.4,
    )
}

#[test]
fn meter_marks_a_rolled_over_window_empty_and_stale() -> Result<(), ClientError> {
    let rolled = Reading::Quota(Quota {
        remaining_fraction: Some(0.94),
        rolled_over: true,
        ..Quota::default()
    });
    let found = expect_meter(&rolled)?;
    assert!(found.stale);
    assert!(close(found.fraction_used, 0.0));
    assert!(close(found.used, 0.0));
    assert!(close(found.limit, 100.0));
    let bare = Reading::Quota(Quota {
        rolled_over: true,
        ..Quota::default()
    });
    assert!(expect_meter(&bare)?.stale);
    let hidden = consumption(Consumption {
        rolled_over: true,
        status: Some(Status::NotInPlan),
        ..Consumption::default()
    });
    assert_eq!(meter(&hidden), None);
    Ok(())
}

fn decoded(bytes: &[u8]) -> Result<Snapshot, ClientError> {
    decode_snapshot(bytes)
}

fn fixture_snapshots() -> Result<Vec<Snapshot>, ClientError> {
    [USAGE, SNAPSHOT, REFRESH, EVOLVED]
        .into_iter()
        .map(decoded)
        .collect()
}

#[test]
fn meter_covers_every_window_in_the_fixtures_and_nothing_else() -> Result<(), ClientError> {
    let mut windows = 0_usize;
    for snapshot in fixture_snapshots()? {
        for resource in snapshot
            .accounts
            .iter()
            .filter_map(|a| a.usage.as_ref())
            .flat_map(|u| &u.resources)
        {
            let found = meter(&resource.reading);
            match &resource.reading {
                Reading::Consumption(c) if c.status != Some(Status::Unlimited) => {
                    let found =
                        found.ok_or_else(|| fail(format!("no meter for {}", resource.key)))?;
                    assert!(
                        (0.0..=1.0).contains(&found.fraction_used),
                        "{}",
                        resource.key
                    );
                    windows += 1;
                }
                Reading::Quota(_) => {
                    let found =
                        found.ok_or_else(|| fail(format!("no meter for {}", resource.key)))?;
                    assert!(
                        (0.0..=1.0).contains(&found.fraction_used),
                        "{}",
                        resource.key
                    );
                    windows += 1;
                }
                Reading::Consumption(_)
                | Reading::Balance(_)
                | Reading::Amount(_)
                | Reading::Offer(_)
                | Reading::Unknown { .. } => assert_eq!(found, None, "{}", resource.key),
            }
        }
    }
    assert!(windows > 20, "only {windows} windows seen");
    Ok(())
}

fn fixture_meter(key: &str, matching: impl Fn(&Reading) -> bool) -> Result<Meter, ClientError> {
    for snapshot in fixture_snapshots()? {
        for resource in snapshot
            .accounts
            .iter()
            .filter_map(|a| a.usage.as_ref())
            .flat_map(|u| &u.resources)
        {
            if resource.key == key && matching(&resource.reading) {
                return expect_meter(&resource.reading);
            }
        }
    }
    Err(fail(format!("no fixture resource {key}")))
}

#[test]
fn meter_reads_the_recorded_provider_shapes() -> Result<(), ClientError> {
    let claude = fixture_meter(
        "weekly",
        |r| matches!(r, Reading::Consumption(c) if c.used.as_ref().is_some_and(|u| close(u.value, 99.0))),
    )?;
    assert!(close(claude.fraction_used, 0.99));
    let minimax = fixture_meter("general/interval", |_| true)?;
    assert!(close(minimax.fraction_used, 0.01));
    let rolled = fixture_meter("gemini-5h", |_| true)?;
    assert!(rolled.stale && close(rolled.fraction_used, 0.0));
    let quota = fixture_meter("3p-weekly", |_| true)?;
    assert!(close(quota.fraction_used, 1.0 - 0.7430134));
    let credits = fixture_meter("tokenPlan", |_| true)?;
    assert!(close(credits.limit, 82_000_000_000.0));
    Ok(())
}

#[test]
fn title_names_every_known_key() -> Result<(), ClientError> {
    let anyone = provider("claude")?;
    let table = [
        ("weekly", "Weekly"),
        ("session", "Session"),
        ("monthly", "Monthly"),
        ("fable", "Fable weekly"),
        ("extraUsage", "Extra usage"),
        ("prepaidCredits", "Prepaid credits"),
        ("rateLimitResets", "Limit resets"),
        ("credits", "Credits"),
        ("webSearches", "Web searches"),
        ("general/interval", "General 5h"),
        ("general/weekly", "General weekly"),
        ("tokenPlan", "Token Plan"),
        ("freeRequests", "Free requests"),
        ("gemini-5h", "Gemini session"),
        ("gemini-weekly", "Gemini weekly"),
        ("3p-5h", "Claude session"),
        ("3p-weekly", "Claude weekly"),
        ("platformCredits", "Platform credits"),
        ("cloudCredits", "Cloud credits"),
        ("freeTrial", "Free trial"),
    ];
    for (key, expected) in table {
        assert_eq!(title(&anyone, key), expected, "{key}");
    }
    Ok(())
}

#[test]
fn title_marks_organization_prepaid_credits() -> Result<(), ClientError> {
    let claude = provider("claude")?;
    assert_eq!(
        title(
            &claude,
            "prepaidCredits/00000000-0000-4000-8000-000000000003"
        ),
        "Prepaid credits (organization)"
    );
    assert_eq!(title(&claude, "prepaidCredits"), "Prepaid credits");
    Ok(())
}

#[test]
fn title_humanises_unknown_keys() -> Result<(), ClientError> {
    let anyone = provider("codex")?;
    let table = [
        ("monthlyChargeLimit", "Monthly charge limit"),
        ("keyLimit", "Key limit"),
        ("some/newThing", "Some new thing"),
        ("snake_case-key", "Snake case key"),
        ("x", "X"),
        ("model5Max", "Model5 max"),
        ("", ""),
    ];
    for (key, expected) in table {
        assert_eq!(title(&anyone, key), expected, "{key:?}");
    }
    Ok(())
}

#[test]
fn title_is_unique_within_every_fixture_account() -> Result<(), ClientError> {
    for snapshot in fixture_snapshots()? {
        for account in &snapshot.accounts {
            let Some(usage) = &account.usage else {
                continue;
            };
            let titles: Vec<_> = usage
                .resources
                .iter()
                .map(|r| title(&account.provider, &r.key))
                .collect();
            let unique: BTreeSet<_> = titles.iter().collect();
            assert_eq!(unique.len(), titles.len(), "{titles:?}");
            assert!(titles.iter().all(|t| !t.is_empty()), "{titles:?}");
        }
    }
    Ok(())
}

fn ordered(keys: &[&str], provider: &ProviderId) -> Vec<String> {
    let mut sorted: Vec<_> = keys.iter().map(|k| (*k).to_owned()).collect();
    sorted.sort_by_key(|key| resource_order(provider, key));
    sorted
}

#[test]
fn resource_order_puts_windows_first_and_balances_after() -> Result<(), ClientError> {
    let claude = provider("claude")?;
    let shuffled = [
        "rateLimitResets",
        "extraUsage",
        "prepaidCredits",
        "weekly",
        "fable",
        "session",
    ];
    assert_eq!(
        ordered(&shuffled, &claude),
        [
            "session",
            "weekly",
            "fable",
            "extraUsage",
            "prepaidCredits",
            "rateLimitResets"
        ]
    );
    Ok(())
}

#[test]
fn resource_order_sorts_organization_credits_after_the_personal_balance() -> Result<(), ClientError>
{
    let claude = provider("claude")?;
    let org_b = "prepaidCredits/00000000-0000-4000-8000-00000000000b";
    let org_a = "prepaidCredits/00000000-0000-4000-8000-00000000000a";
    assert_eq!(
        ordered(
            &["rateLimitResets", org_b, "prepaidCredits", org_a, "weekly"],
            &claude
        ),
        ["weekly", "prepaidCredits", org_a, org_b, "rateLimitResets"]
    );
    Ok(())
}

#[test]
fn resource_order_puts_unknown_keys_last_in_key_order() -> Result<(), ClientError> {
    let anyone = provider("codex")?;
    assert_eq!(
        ordered(&["zeta", "freeTrial", "alpha", "weekly"], &anyone),
        ["weekly", "freeTrial", "alpha", "zeta"]
    );
    assert_eq!(
        resource_order(&anyone, "alpha"),
        (u16::MAX, "alpha".to_owned())
    );
    Ok(())
}

#[test]
fn resource_order_ranks_every_known_title_key_before_unknown_ones() -> Result<(), ClientError> {
    let anyone = provider("codex")?;
    let known = [
        "weekly",
        "session",
        "monthly",
        "fable",
        "extraUsage",
        "prepaidCredits",
        "rateLimitResets",
        "credits",
        "webSearches",
        "general/interval",
        "general/weekly",
        "tokenPlan",
        "freeRequests",
        "gemini-5h",
        "gemini-weekly",
        "3p-5h",
        "3p-weekly",
        "platformCredits",
        "cloudCredits",
        "freeTrial",
    ];
    let ranks: BTreeSet<_> = known.iter().map(|k| resource_order(&anyone, k).0).collect();
    assert_eq!(ranks.len(), known.len());
    assert!(ranks.iter().all(|rank| *rank < u16::MAX));
    Ok(())
}

fn money(available: Option<Number>, exponent: Option<i32>) -> Balance {
    Balance {
        available,
        exponent,
        ..Balance::default()
    }
}

fn amount_of(balance: &Balance) -> Option<String> {
    balance_text(balance).map(|text| text.amount)
}

#[test]
fn balance_text_renders_minor_units_with_exponent_decimals() {
    let table = [
        (28986.0, 2, "289.86"),
        (5.0, 2, "0.05"),
        (0.0, 2, "0.00"),
        (100.0, 2, "1.00"),
        (500.0, 0, "500"),
        (0.0, 0, "0"),
        (7.0, 3, "0.007"),
        (-5.0, 2, "-0.05"),
        (-12345.0, 2, "-123.45"),
    ];
    for (available, exponent, expected) in table {
        let balance = money(Some(num(available)), Some(exponent));
        assert_eq!(
            amount_of(&balance).as_deref(),
            Some(expected),
            "{available} e{exponent}"
        );
    }
}

#[test]
fn balance_text_keeps_exact_digits_beyond_float_precision() {
    let exact = |text: &str| Number {
        value: text.parse().unwrap_or(0.0),
        exact: Some(text.to_owned()),
    };
    let table = [
        ("123456789012345678", 2, "1234567890123456.78"),
        ("20000.00", 2, "200.00"),
        ("0007", 2, "0.07"),
        ("-0", 2, "0.00"),
        ("+42", 0, "42"),
    ];
    for (text, exponent, expected) in table {
        let balance = money(Some(exact(text)), Some(exponent));
        assert_eq!(amount_of(&balance).as_deref(), Some(expected), "{text}");
    }
}

#[test]
fn balance_text_refuses_what_it_cannot_render_exactly() {
    let exact = |text: &str| Number {
        value: text.parse().unwrap_or(0.0),
        exact: Some(text.to_owned()),
    };
    assert_eq!(balance_text(&money(Some(num(1.5)), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("12.5")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("1e3")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("-")), Some(2))), None);
    assert_eq!(
        balance_text(&money(Some(num(f64::INFINITY)), Some(2))),
        None
    );
    assert_eq!(balance_text(&money(Some(num(100.0)), None)), None);
    assert_eq!(balance_text(&money(Some(num(100.0)), Some(-1))), None);
    assert_eq!(balance_text(&money(None, Some(2))), None);
}

#[test]
fn balance_text_names_the_currency_from_currency_then_unit() {
    let both = Balance {
        currency: Some("USD".to_owned()),
        unit: Some("eur".to_owned()),
        ..money(Some(num(100.0)), Some(2))
    };
    let unit_only = Balance {
        unit: Some("sgd".to_owned()),
        ..money(Some(num(100.0)), Some(2))
    };
    let neither = money(Some(num(100.0)), Some(2));
    assert_eq!(
        balance_text(&both),
        Some(MoneyText {
            amount: "1.00".to_owned(),
            currency: Some("USD".to_owned())
        })
    );
    assert_eq!(
        balance_text(&unit_only).and_then(|t| t.currency).as_deref(),
        Some("SGD")
    );
    assert_eq!(balance_text(&neither).and_then(|t| t.currency), None);
}

#[test]
fn balance_text_reads_the_recorded_balances() -> Result<(), ClientError> {
    let snapshot = decoded(USAGE)?;
    let mut rendered = BTreeSet::new();
    let mut unrendered = BTreeSet::new();
    for resource in snapshot
        .accounts
        .iter()
        .filter_map(|a| a.usage.as_ref())
        .flat_map(|u| &u.resources)
    {
        if let Reading::Balance(balance) = &resource.reading {
            match balance_text(balance) {
                Some(text) => rendered.insert((resource.key.clone(), text.amount, text.currency)),
                None => unrendered.insert(resource.key.clone()),
            };
        }
    }
    let claude = (
        "prepaidCredits".to_owned(),
        "289.86".to_owned(),
        Some("SGD".to_owned()),
    );
    let platform = (
        "platformCredits".to_owned(),
        "200.00".to_owned(),
        Some("USD".to_owned()),
    );
    assert!(rendered.contains(&claude), "{rendered:?}");
    assert!(rendered.contains(&platform), "{rendered:?}");
    let counts = ["credits", "rateLimitResets"].map(str::to_owned);
    assert_eq!(unrendered, BTreeSet::from(counts));
    Ok(())
}

fn reset_lines(lines: &[String]) -> Vec<(u32, String)> {
    lines
        .iter()
        .filter_map(|line| {
            let mut parts = line.split(" · ");
            let number = parts.next()?.strip_prefix("Reset ")?.parse().ok()?;
            Some((number, parts.next()?.to_owned()))
        })
        .collect()
}

fn install() -> Install {
    Install {
        path: PathBuf::from("/usr/local/bin/jackin"),
        version: "1.0.0".to_owned(),
        commit: None,
        source: InstallSource::KnownDir,
    }
}

#[test]
fn reset_number_equals_the_details_line_and_the_redeem_argument() -> Result<(), ClientError> {
    let details = decode_details(DETAILS)?;
    let mut checked = 0_usize;
    for account in &details {
        let from_lines = reset_lines(&account.lines);
        let from_grants: Vec<_> = account
            .resets
            .iter()
            .map(|grant| (grant.number, grant.kind.clone()))
            .collect();
        assert_eq!(from_grants, from_lines, "{:?}", account.account);
        for (grant, (line_number, _)) in account.resets.iter().zip(&from_lines) {
            let reset = NonZeroU32::new(grant.number).ok_or_else(|| fail("reset number 0"))?;
            let script = terminal_script(
                &install(),
                &TerminalAction::Redeem {
                    account: account.account,
                    reset,
                },
            )?;
            assert!(
                script.display_command.ends_with(&format!(" {line_number}")),
                "{}",
                script.display_command
            );
            checked += 1;
        }
    }
    assert!(checked >= 10, "only {checked} resets checked");
    Ok(())
}
