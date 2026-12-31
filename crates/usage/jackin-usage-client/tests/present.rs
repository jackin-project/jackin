// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_usage_client::{
    Amount, Balance, ClientError, Consumption, ExtraUsageCap, ExtraUsageCapText, KeyType,
    KeyTypeText, Meter, MoneyText, Number, Offer, ProviderId, Quota, Reading, Snapshot, Status,
    UnixSeconds, balance_text, decode_details, decode_snapshot, extra_usage_cap_text,
    is_fresh_session_window, key_type_text, meter, resource_order, resource_title,
    starts_on_first_use, title, visible_reset,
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
fn meter_clamps_fraction_while_keeping_used_value() -> Result<(), ClientError> {
    let over = consumption(Consumption {
        used: Some(num(130.0)),
        limit: Some(num(100.0)),
        ..Consumption::default()
    });
    expect_fraction(&over, 130.0, 100.0, 1.0)?;

    let negative_used = consumption(Consumption {
        used: Some(num(-10.0)),
        limit: Some(num(100.0)),
        ..Consumption::default()
    });
    expect_fraction(&negative_used, -10.0, 100.0, 0.0)?;

    let negative_util = consumption(Consumption {
        utilization: Some(-0.5),
        ..Consumption::default()
    });
    expect_fraction(&negative_util, -50.0, 100.0, 0.0)?;

    let negative_rem_pct = consumption(Consumption {
        remaining_percent: Some(-20.0),
        ..Consumption::default()
    });
    expect_fraction(&negative_rem_pct, 120.0, 100.0, 1.0)?;

    let high_rem_pct = consumption(Consumption {
        remaining_percent: Some(120.0),
        ..Consumption::default()
    });
    expect_fraction(&high_rem_pct, -20.0, 100.0, 0.0)?;

    let negative_rem_frac = Reading::Quota(Quota {
        remaining_fraction: Some(-0.2),
        ..Quota::default()
    });
    expect_fraction(&negative_rem_frac, 120.0, 100.0, 1.0)?;

    let high_rem_frac = Reading::Quota(Quota {
        remaining_fraction: Some(1.3),
        ..Quota::default()
    });
    expect_fraction(&high_rem_frac, -30.0, 100.0, 0.0)
}

#[test]
fn meter_prefers_used_and_limit_and_falls_back_in_order() -> Result<(), ClientError> {
    let all = consumption(Consumption {
        used: Some(num(25.0)),
        limit: Some(num(100.0)),
        utilization: Some(0.9),
        remaining_percent: Some(5.0),
        remaining_fraction: Some(0.01),
        ..Consumption::default()
    });
    expect_fraction(&all, 25.0, 100.0, 0.25)?;

    let utilization = consumption(Consumption {
        utilization: Some(0.4),
        remaining_percent: Some(10.0),
        remaining_fraction: Some(0.01),
        ..Consumption::default()
    });
    expect_fraction(&utilization, 40.0, 100.0, 0.4)?;

    let remaining_percent = consumption(Consumption {
        remaining_percent: Some(30.0),
        remaining_fraction: Some(0.1),
        ..Consumption::default()
    });
    expect_fraction(&remaining_percent, 70.0, 100.0, 0.7)?;

    let remaining_fraction = Reading::Quota(Quota {
        remaining_fraction: Some(0.94),
        ..Quota::default()
    });
    expect_fraction(&remaining_fraction, 6.0, 100.0, 0.06)?;

    let boosted = consumption(Consumption {
        used: Some(num(60.0)),
        limit: Some(num(100.0)),
        utilization: Some(0.6),
        remaining_percent: Some(80.0),
        base_remaining_percent: Some(40.0),
        boost_permille: Some(2000),
        ..Consumption::default()
    });
    expect_fraction(&boosted, 20.0, 100.0, 0.2)?;

    let unboosted_thousand = consumption(Consumption {
        used: Some(num(30.0)),
        limit: Some(num(50.0)),
        utilization: Some(0.6),
        remaining_percent: Some(10.0),
        base_remaining_percent: Some(10.0),
        boost_permille: Some(1000),
        ..Consumption::default()
    });
    expect_fraction(&unboosted_thousand, 30.0, 50.0, 0.6)?;

    let boosted_quota = Reading::Quota(Quota {
        used: Some(num(60.0)),
        limit: Some(num(100.0)),
        remaining_percent: Some(80.0),
        boost_permille: Some(2000),
        ..Quota::default()
    });
    expect_fraction(&boosted_quota, 20.0, 100.0, 0.2)?;

    let boosted_non_finite_rem = consumption(Consumption {
        used: Some(num(30.0)),
        limit: Some(num(50.0)),
        remaining_percent: Some(f64::NAN),
        boost_permille: Some(2000),
        ..Consumption::default()
    });
    expect_fraction(&boosted_non_finite_rem, 30.0, 50.0, 0.6)?;

    let boosted_exhausted = consumption(Consumption {
        remaining_percent: Some(80.0),
        boost_permille: Some(2000),
        status: Some(Status::Exhausted),
        ..Consumption::default()
    });
    expect_fraction(&boosted_exhausted, 100.0, 100.0, 1.0)?;

    let boosted_rolled_over = consumption(Consumption {
        remaining_percent: Some(80.0),
        boost_permille: Some(2000),
        rolled_over: true,
        ..Consumption::default()
    });
    let found = expect_meter(&boosted_rolled_over)?;
    assert!(close(found.used, 0.0));
    assert!(close(found.limit, 100.0));
    assert!(close(found.fraction_used, 0.0));
    assert!(found.stale);
    Ok(())
}

#[test]
fn meter_falls_back_past_non_finite_values_and_rejects_all_non_finite() -> Result<(), ClientError> {
    let nan_used = consumption(Consumption {
        used: Some(num(f64::NAN)),
        limit: Some(num(100.0)),
        utilization: Some(0.4),
        ..Consumption::default()
    });
    expect_fraction(&nan_used, 40.0, 100.0, 0.4)?;

    let inf_limit = consumption(Consumption {
        used: Some(num(10.0)),
        limit: Some(num(f64::INFINITY)),
        utilization: Some(0.4),
        ..Consumption::default()
    });
    expect_fraction(&inf_limit, 40.0, 100.0, 0.4)?;

    let nan_util = consumption(Consumption {
        utilization: Some(f64::NAN),
        remaining_percent: Some(25.0),
        ..Consumption::default()
    });
    expect_fraction(&nan_util, 75.0, 100.0, 0.75)?;

    let overflow_util = consumption(Consumption {
        utilization: Some(1e308),
        remaining_percent: Some(25.0),
        ..Consumption::default()
    });
    expect_fraction(&overflow_util, 75.0, 100.0, 0.75)?;

    let overflow_rem = consumption(Consumption {
        remaining_fraction: Some(-1e308),
        remaining_percent: Some(25.0),
        ..Consumption::default()
    });
    expect_fraction(&overflow_rem, 75.0, 100.0, 0.75)?;

    let only_non_finite = consumption(Consumption {
        used: Some(num(f64::NAN)),
        limit: Some(num(100.0)),
        utilization: Some(f64::INFINITY),
        remaining_percent: Some(f64::NEG_INFINITY),
        remaining_fraction: Some(f64::NAN),
        ..Consumption::default()
    });
    assert_eq!(meter(&only_non_finite), None);
    Ok(())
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
fn meter_is_absent_for_negative_limit_or_incomplete_shapes() {
    let cases = [
        consumption(Consumption::default()),
        Reading::Quota(Quota::default()),
        consumption(Consumption {
            used: Some(num(10.0)),
            limit: Some(num(-10.0)),
            ..Consumption::default()
        }),
        consumption(Consumption {
            used: Some(num(10.0)),
            ..Consumption::default()
        }),
        consumption(Consumption {
            limit: Some(num(100.0)),
            ..Consumption::default()
        }),
        consumption(Consumption {
            limit: Some(num(100.0)),
            remaining: Some(num(50.0)),
            ..Consumption::default()
        }),
    ];
    for reading in cases {
        assert_eq!(meter(&reading), None, "{reading:?}");
    }
}

#[test]
fn meter_is_absent_for_non_window_readings_even_with_measure_fields() {
    let balance = Reading::Balance(Balance {
        used: Some(num(1.0)),
        limit: Some(num(2.0)),
        utilization: Some(0.5),
        status: Some(Status::Exhausted),
        rolled_over: true,
        ..Balance::default()
    });
    let amount = Reading::Amount(Amount {
        used: Some(num(1.0)),
        limit: Some(num(2.0)),
        utilization: Some(0.5),
        status: Some(Status::Exhausted),
        rolled_over: true,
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
fn meter_hides_unlimited_not_in_plan_and_unreported_even_when_rolled_over() {
    for hidden in [Status::Unlimited, Status::NotInPlan, Status::Unreported] {
        assert_eq!(
            meter(&consumption(status(hidden.clone()))),
            None,
            "{hidden:?}"
        );
        let rolled = Consumption {
            rolled_over: true,
            ..status(hidden.clone())
        };
        assert_eq!(meter(&consumption(rolled)), None, "rolled {hidden:?}");

        let quota_hidden = Reading::Quota(Quota {
            remaining_fraction: Some(0.5),
            status: Some(hidden.clone()),
            ..Quota::default()
        });
        assert_eq!(meter(&quota_hidden), None, "quota {hidden:?}");
        let quota_rolled = Reading::Quota(Quota {
            remaining_fraction: Some(0.5),
            rolled_over: true,
            status: Some(hidden.clone()),
            ..Quota::default()
        });
        assert_eq!(meter(&quota_rolled), None, "quota rolled {hidden:?}");
    }
}

#[test]
fn meter_shows_an_exhausted_window_full() -> Result<(), ClientError> {
    let partial = consumption(Consumption {
        used: Some(num(20.0)),
        limit: Some(num(100.0)),
        status: Some(Status::Exhausted),
        ..Consumption::default()
    });
    expect_fraction(&partial, 100.0, 100.0, 1.0)?;

    let scaled = consumption(Consumption {
        used: Some(num(1950.0)),
        limit: Some(num(2000.0)),
        status: Some(Status::Exhausted),
        ..Consumption::default()
    });
    expect_fraction(&scaled, 2000.0, 2000.0, 1.0)?;

    let bare = consumption(Consumption {
        status: Some(Status::Exhausted),
        ..Consumption::default()
    });
    expect_fraction(&bare, 100.0, 100.0, 1.0)?;

    let quota_exhausted = Reading::Quota(Quota {
        status: Some(Status::Exhausted),
        ..Quota::default()
    });
    expect_fraction(&quota_exhausted, 100.0, 100.0, 1.0)
}

#[test]
fn meter_reads_limited_and_unknown_status_from_data() -> Result<(), ClientError> {
    expect_fraction(&consumption(status(Status::Limited)), 40.0, 100.0, 0.4)?;
    expect_fraction(
        &consumption(status(Status::Unknown("paused".to_owned()))),
        40.0,
        100.0,
        0.4,
    )
}

#[test]
fn meter_marks_rolled_over_window_empty_and_stale() -> Result<(), ClientError> {
    let quota = Reading::Quota(Quota {
        remaining_fraction: Some(0.94),
        rolled_over: true,
        ..Quota::default()
    });
    let found = expect_meter(&quota)?;
    assert!(found.stale);
    assert!(close(found.used, 0.0));
    assert!(close(found.limit, 100.0));
    assert!(close(found.fraction_used, 0.0));

    let scaled = consumption(Consumption {
        used: Some(num(1234.5)),
        limit: Some(num(2000.0)),
        rolled_over: true,
        status: Some(Status::Exhausted),
        ..Consumption::default()
    });
    let found_scaled = expect_meter(&scaled)?;
    assert!(found_scaled.stale);
    assert!(close(found_scaled.used, 0.0));
    assert!(close(found_scaled.limit, 2000.0));
    assert!(close(found_scaled.fraction_used, 0.0));

    let bare = Reading::Quota(Quota {
        rolled_over: true,
        ..Quota::default()
    });
    let found_bare = expect_meter(&bare)?;
    assert!(found_bare.stale);
    assert!(close(found_bare.used, 0.0));
    assert!(close(found_bare.limit, 100.0));
    assert!(close(found_bare.fraction_used, 0.0));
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
                Reading::Consumption(c)
                    if !matches!(
                        c.status,
                        Some(Status::Unlimited | Status::NotInPlan | Status::Unreported)
                    ) =>
                {
                    let found =
                        found.ok_or_else(|| fail(format!("no meter for {}", resource.key)))?;
                    assert!(
                        (0.0..=1.0).contains(&found.fraction_used),
                        "{}",
                        resource.key
                    );
                    windows += 1;
                }
                Reading::Quota(q)
                    if !matches!(
                        q.status,
                        Some(Status::Unlimited | Status::NotInPlan | Status::Unreported)
                    ) =>
                {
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
                | Reading::Quota(_)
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
        |r| matches!(r, Reading::Consumption(c) if c.used.as_ref().is_some_and(|u| close(u.value, 66.0))),
    )?;
    assert!(close(claude.fraction_used, 0.66));
    let minimax = fixture_meter("general/interval", |_| true)?;
    assert!(close(minimax.fraction_used, 0.01));
    let cap = fixture_meter(
        "cap",
        |r| matches!(r, Reading::Quota(q) if q.rolled_over && q.limit.as_ref().is_some_and(|l| close(l.value, 2000.0))),
    )?;
    assert!(cap.stale && close(cap.fraction_used, 0.0) && close(cap.limit, 2000.0));
    let quota = fixture_meter("3p-weekly", |_| true)?;
    assert!(close(quota.fraction_used, 1.0 - 0.7430134));
    let credits = fixture_meter("tokenPlan", |_| true)?;
    assert!(close(credits.limit, 82_000_000_000.0));
    Ok(())
}

#[test]
fn title_names_every_known_key_for_openusage_parity() -> Result<(), ClientError> {
    let anyone = provider("claude")?;
    let table = [
        ("session", "Session"),
        ("weekly", "Weekly"),
        ("monthly", "Monthly"),
        ("sonnet", "Sonnet"),
        ("fable", "Fable"),
        ("spark", "Spark"),
        ("sparkWeekly", "Spark Weekly"),
        ("creditLimit", "Credit Limit"),
        ("general/interval", "General 5h"),
        ("general/weekly", "General weekly"),
        ("gemini-5h", "Gemini 5h"),
        ("gemini-weekly", "Gemini Weekly"),
        ("gemini-argon-wtu-weekly", "Argon Weekly"),
        ("3p-5h", "Other 5h"),
        ("3p-weekly", "Other Weekly"),
        ("tokenPlan", "Token Plan"),
        ("unlimited", "Unlimited refill"),
        ("window", "Unlimited refill"),
        ("freeRequests", "Free Requests"),
        ("webSearches", "Web Searches"),
        ("extraUsage", "Extra usage spent"),
        ("balance", "Balance"),
        ("keyLimit", "Key Limit"),
        ("budget", "Budget"),
        ("credits", "Credits"),
        ("prepaidCredits", "Prepaid credits"),
        ("platformCredits", "Platform credits"),
        ("cloudCredits", "Cloud credits"),
        ("freeTrial", "Free trial"),
        ("rateLimitResets", "Rate Limit Resets"),
    ];
    for (key, expected) in table {
        assert_eq!(title(&anyone, key), expected, "{key}");
    }
    Ok(())
}

#[test]
fn title_marks_organization_prepaid_credits_and_rejects_empty_suffix() -> Result<(), ClientError> {
    let claude = provider("claude")?;
    assert_eq!(
        title(
            &claude,
            "prepaidCredits/00000000-0000-4000-8000-000000000003"
        ),
        "Prepaid credits (organization)"
    );
    assert_eq!(title(&claude, "prepaidCredits"), "Prepaid credits");
    assert_eq!(title(&claude, "prepaidCredits/"), "Prepaid credits");
    Ok(())
}

#[test]
fn title_humanises_unknown_keys() -> Result<(), ClientError> {
    let anyone = provider("codex")?;
    let table = [
        ("monthlyChargeLimit", "Monthly charge limit"),
        ("some/newThing", "Some new thing"),
        ("snake_case-key", "Snake case key"),
        ("x", "X"),
        ("model5Max", "Model5 max"),
        ("a//b", "A b"),
        ("/leading", "Leading"),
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
fn resource_order_puts_windows_before_balances_and_unknown_last() -> Result<(), ClientError> {
    let claude = provider("claude")?;
    let shuffled = [
        "zeta",
        "rateLimitResets",
        "extraUsage",
        "prepaidCredits",
        "weekly",
        "alpha",
        "fable",
        "session",
        "prepaidCredits/",
        "freeTrial",
    ];
    assert_eq!(
        ordered(&shuffled, &claude),
        [
            "session",
            "weekly",
            "fable",
            "extraUsage",
            "prepaidCredits",
            "freeTrial",
            "rateLimitResets",
            "alpha",
            "prepaidCredits/",
            "zeta",
        ]
    );
    Ok(())
}

#[test]
fn resource_order_sorts_organization_credits_before_subsequent_balances() -> Result<(), ClientError>
{
    let claude = provider("claude")?;
    let org_b = "prepaidCredits/00000000-0000-4000-8000-00000000000b";
    let org_a = "prepaidCredits/00000000-0000-4000-8000-00000000000a";
    assert_eq!(
        ordered(
            &[
                "platformCredits",
                org_b,
                "prepaidCredits",
                org_a,
                "weekly",
                "rateLimitResets",
            ],
            &claude
        ),
        [
            "weekly",
            "prepaidCredits",
            org_a,
            org_b,
            "platformCredits",
            "rateLimitResets",
        ]
    );
    Ok(())
}

#[test]
fn resource_order_ranks_every_known_key_before_unknown_keys() -> Result<(), ClientError> {
    let anyone = provider("codex")?;
    let known = [
        "session",
        "weekly",
        "monthly",
        "sonnet",
        "fable",
        "spark",
        "sparkWeekly",
        "creditLimit",
        "general/interval",
        "general/weekly",
        "gemini-5h",
        "gemini-weekly",
        "gemini-argon-wtu-weekly",
        "3p-5h",
        "3p-weekly",
        "tokenPlan",
        "freeRequests",
        "webSearches",
        "extraUsage",
        "balance",
        "keyLimit",
        "budget",
        "credits",
        "prepaidCredits",
        "platformCredits",
        "cloudCredits",
        "freeTrial",
        "rateLimitResets",
    ];
    let mut input: Vec<&str> = known.iter().copied().rev().collect();
    input.push("aaaUnknown");
    input.insert(0, "zzzUnknown");
    let result = ordered(&input, &anyone);
    let mut expected: Vec<String> = known.iter().map(|k| (*k).to_owned()).collect();
    expected.push("aaaUnknown".to_owned());
    expected.push("zzzUnknown".to_owned());
    assert_eq!(result, expected);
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
        (-0.0, 2, "0.00"),
        (100.0, 2, "1.00"),
        (500.0, 0, "500"),
        (0.0, 0, "0"),
        (-5.0, 0, "-5"),
        (7.0, 3, "0.007"),
        (-5.0, 2, "-0.05"),
        (-12345.0, 2, "-123.45"),
        (1.0, 18, "0.000000000000000001"),
        (9_007_199_254_740_991.0, 2, "90071992547409.91"),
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
        value: text.trim().parse().unwrap_or(0.0),
        exact: Some(text.to_owned()),
    };
    let table = [
        ("123456789012345678", 2, "1234567890123456.78"),
        ("20000.00", 2, "200.00"),
        ("005", 2, "0.05"),
        (" 42 ", 2, "0.42"),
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
    let non_int_with_int_val = Number {
        value: 12.0,
        exact: Some("12.5".to_owned()),
    };
    assert_eq!(balance_text(&money(Some(num(1.5)), Some(2))), None);
    assert_eq!(balance_text(&money(Some(num(1e-16)), Some(2))), None);
    assert_eq!(balance_text(&money(Some(num(-1e-16)), Some(2))), None);
    assert_eq!(balance_text(&money(Some(num(1e25)), Some(2))), None);
    assert_eq!(
        balance_text(&money(Some(num(9_007_199_254_740_992.0)), Some(2))),
        None
    );
    assert_eq!(
        balance_text(&money(Some(num(9_007_199_254_740_994.0)), Some(2))),
        None
    );
    assert_eq!(
        balance_text(&money(Some(non_int_with_int_val), Some(2))),
        None
    );
    assert_eq!(balance_text(&money(Some(exact("12.5")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("100.")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact(".00")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("1e3")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("-")), Some(2))), None);
    assert_eq!(balance_text(&money(Some(exact("+")), Some(2))), None);
    assert_eq!(
        balance_text(&money(Some(num(f64::INFINITY)), Some(2))),
        None
    );
    assert_eq!(balance_text(&money(Some(num(100.0)), None)), None);
    assert_eq!(balance_text(&money(Some(num(100.0)), Some(-1))), None);
    assert_eq!(balance_text(&money(Some(num(100.0)), Some(19))), None);
    assert_eq!(balance_text(&money(None, Some(2))), None);
}

#[test]
fn balance_text_names_the_currency_from_currency_then_unit() {
    let both = Balance {
        currency: Some("eur".to_owned()),
        unit: Some("usd".to_owned()),
        ..money(Some(num(100.0)), Some(2))
    };
    let unit_only = Balance {
        unit: Some("sgd".to_owned()),
        ..money(Some(num(100.0)), Some(2))
    };
    let minimax_unit = Balance {
        unit: Some("monetary units".to_owned()),
        ..money(Some(num(100.0)), Some(2))
    };
    let credits_unit = Balance {
        unit: Some("credits".to_owned()),
        ..money(Some(num(50.0)), Some(0))
    };
    let invalid_currency = Balance {
        currency: Some("bad_code".to_owned()),
        unit: Some("usd".to_owned()),
        ..money(Some(num(100.0)), Some(2))
    };
    let neither = money(Some(num(100.0)), Some(2));
    assert_eq!(
        balance_text(&both),
        Some(MoneyText {
            amount: "1.00".to_owned(),
            currency: Some("EUR".to_owned())
        })
    );
    assert_eq!(
        balance_text(&unit_only).and_then(|t| t.currency).as_deref(),
        Some("SGD")
    );
    assert_eq!(
        balance_text(&minimax_unit),
        Some(MoneyText {
            amount: "1.00".to_owned(),
            currency: None
        })
    );
    assert_eq!(
        balance_text(&credits_unit),
        Some(MoneyText {
            amount: "50".to_owned(),
            currency: None
        })
    );
    assert_eq!(
        balance_text(&invalid_currency),
        Some(MoneyText {
            amount: "1.00".to_owned(),
            currency: None
        })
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
        "485.83".to_owned(),
        Some("SGD".to_owned()),
    );
    let platform = (
        "platformCredits".to_owned(),
        "200.00".to_owned(),
        Some("USD".to_owned()),
    );
    let cloud = (
        "cloudCredits".to_owned(),
        "384.83".to_owned(),
        Some("SGD".to_owned()),
    );
    assert!(rendered.contains(&claude), "{rendered:?}");
    assert!(rendered.contains(&platform), "{rendered:?}");
    assert!(rendered.contains(&cloud), "{rendered:?}");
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

#[test]
fn reset_number_equals_the_details_line() -> Result<(), ClientError> {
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
        checked += account.resets.len();
    }
    assert!(checked >= 10, "only {checked} resets checked");
    Ok(())
}

#[test]
fn extra_usage_cap_text_formats_valid_caps_and_rejects_invalid_limits() {
    let cap = |limit: f64, unit: &str| ExtraUsageCap {
        limit,
        unit: unit.to_owned(),
    };
    assert_eq!(
        extra_usage_cap_text(&cap(50.0, "usd")),
        Some(ExtraUsageCapText {
            label: "Pay-as-you-go cap",
            value: MoneyText {
                amount: "50".to_owned(),
                currency: Some("USD".to_owned()),
            },
        })
    );
    assert_eq!(
        extra_usage_cap_text(&cap(0.0, "usd")),
        Some(ExtraUsageCapText {
            label: "Pay-as-you-go cap",
            value: MoneyText {
                amount: "0".to_owned(),
                currency: Some("USD".to_owned()),
            },
        })
    );
    assert_eq!(
        extra_usage_cap_text(&cap(-0.0, "usd")),
        Some(ExtraUsageCapText {
            label: "Pay-as-you-go cap",
            value: MoneyText {
                amount: "0".to_owned(),
                currency: Some("USD".to_owned()),
            },
        })
    );
    assert_eq!(
        extra_usage_cap_text(&cap(75.5, "eur")),
        Some(ExtraUsageCapText {
            label: "Pay-as-you-go cap",
            value: MoneyText {
                amount: "75.50".to_owned(),
                currency: Some("EUR".to_owned()),
            },
        })
    );
    assert_eq!(
        extra_usage_cap_text(&cap(50.0, "credits")),
        Some(ExtraUsageCapText {
            label: "Pay-as-you-go cap",
            value: MoneyText {
                amount: "50".to_owned(),
                currency: None,
            },
        })
    );
    assert_eq!(
        extra_usage_cap_text(&cap(75.5, "credits")),
        Some(ExtraUsageCapText {
            label: "Pay-as-you-go cap",
            value: MoneyText {
                amount: "75.5".to_owned(),
                currency: None,
            },
        })
    );
    for invalid in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(extra_usage_cap_text(&cap(invalid, "usd")), None);
    }
}

#[test]
fn key_type_text_formats_known_variants_and_rejects_unknown() {
    assert_eq!(
        key_type_text(&KeyType::Management),
        Some(KeyTypeText {
            label: "Key type",
            value: "Management",
        })
    );
    assert_eq!(
        key_type_text(&KeyType::Standard),
        Some(KeyTypeText {
            label: "Key type",
            value: "Standard",
        })
    );
    assert_eq!(
        key_type_text(&KeyType::Unknown("enterprise".to_owned())),
        None
    );
}

#[test]
fn starts_on_first_use_matches_the_five_session_descriptors_only() -> Result<(), ClientError> {
    let positive = [
        ("claude", "session"),
        ("antigravity", "gemini-5h"),
        ("antigravity", "3p-5h"),
        ("muse", "session"),
        ("opencode", "session"),
    ];
    for (id, key) in positive {
        assert!(starts_on_first_use(&provider(id)?, key), "{id}:{key}");
    }
    let negative = [
        ("claude", "weekly"),
        ("codex", "session"),
        ("antigravity", "gemini-weekly"),
        ("antigravity", "3p-weekly"),
        ("antigravity", "gemini-argon-wtu-weekly"),
        ("zai", "session"),
        ("kimi", "session"),
        ("opencode", "weekly"),
        ("muse", "weekly"),
        ("claude", "gemini-5h"),
        ("codex", "3p-5h"),
        ("antigravity", "session"),
    ];
    for (id, key) in negative {
        assert!(!starts_on_first_use(&provider(id)?, key), "{id}:{key}");
    }
    Ok(())
}

fn quota_reading(fraction: f64, resets_at: Option<UnixSeconds>) -> Reading {
    Reading::Quota(Quota {
        remaining_fraction: Some(fraction),
        resets_at,
        ..Quota::default()
    })
}

fn idle_consumption_reading(resets_at: Option<UnixSeconds>) -> Reading {
    consumption(Consumption {
        used: Some(num(0.0)),
        limit: Some(num(100.0)),
        resets_at,
        ..Consumption::default()
    })
}

#[test]
fn visible_reset_and_fresh_session_window_suppress_idle_antigravity_resets()
-> Result<(), ClientError> {
    let now = UnixSeconds::new(1_800_000_000);
    let future = UnixSeconds::new(1_800_003_600);
    let epoch_zero = UnixSeconds::new(0);

    for (id, key, reading) in [
        ("antigravity", "gemini-5h", quota_reading(1.0, Some(future))),
        ("antigravity", "3p-5h", quota_reading(1.0, Some(future))),
        ("antigravity", "gemini-5h", quota_reading(1.2, Some(future))),
        (
            "antigravity",
            "gemini-5h",
            idle_consumption_reading(Some(future)),
        ),
        (
            "antigravity",
            "gemini-5h",
            quota_reading(1.0, Some(epoch_zero)),
        ),
        ("antigravity", "gemini-5h", quota_reading(1.0, None)),
        ("claude", "session", idle_consumption_reading(None)),
        (
            "muse",
            "session",
            idle_consumption_reading(Some(epoch_zero)),
        ),
        ("opencode", "session", idle_consumption_reading(None)),
    ] {
        let p = provider(id)?;
        assert_eq!(visible_reset(&p, key, &reading, now), None, "{id}:{key}");
        assert!(
            is_fresh_session_window(&p, key, &reading, now),
            "{id}:{key}"
        );
    }
    Ok(())
}

#[test]
fn visible_reset_preserves_active_past_non_antigravity_and_rolled_over_resets()
-> Result<(), ClientError> {
    let now = UnixSeconds::new(1_800_000_000);
    let future = UnixSeconds::new(1_800_003_600);
    let past = UnixSeconds::new(1_799_999_999);
    let epoch_zero = UnixSeconds::new(0);

    for (id, key, reading, expected_reset) in [
        (
            "antigravity",
            "gemini-5h",
            quota_reading(0.99965, Some(future)),
            Some(future),
        ),
        (
            "antigravity",
            "gemini-5h",
            quota_reading(0.9, Some(epoch_zero)),
            None,
        ),
        (
            "antigravity",
            "3p-5h",
            quota_reading(1.0, Some(past)),
            Some(past),
        ),
        (
            "antigravity",
            "gemini-5h",
            quota_reading(1.0, Some(now)),
            Some(now),
        ),
        (
            "antigravity",
            "gemini-weekly",
            quota_reading(1.0, Some(future)),
            Some(future),
        ),
        (
            "claude",
            "gemini-5h",
            quota_reading(1.0, Some(future)),
            Some(future),
        ),
        (
            "claude",
            "session",
            idle_consumption_reading(Some(future)),
            Some(future),
        ),
        (
            "muse",
            "session",
            idle_consumption_reading(Some(future)),
            Some(future),
        ),
        (
            "opencode",
            "session",
            idle_consumption_reading(Some(future)),
            Some(future),
        ),
        (
            "muse",
            "session",
            consumption(Consumption {
                used: Some(num(12.0)),
                limit: Some(num(100.0)),
                rolled_over: true,
                ..Consumption::default()
            }),
            None,
        ),
        (
            "antigravity",
            "gemini-5h",
            Reading::Quota(Quota {
                remaining_fraction: Some(1.0),
                rolled_over: true,
                resets_at: Some(future),
                ..Quota::default()
            }),
            Some(future),
        ),
        (
            "antigravity",
            "gemini-5h",
            Reading::Quota(Quota {
                status: Some(Status::Exhausted),
                resets_at: Some(future),
                ..Quota::default()
            }),
            Some(future),
        ),
        (
            "antigravity",
            "gemini-5h",
            Reading::Quota(Quota {
                status: Some(Status::Unreported),
                resets_at: Some(future),
                ..Quota::default()
            }),
            None,
        ),
        (
            "claude",
            "session",
            consumption(Consumption {
                used: Some(num(0.0)),
                limit: Some(num(100.0)),
                status: Some(Status::Unlimited),
                ..Consumption::default()
            }),
            None,
        ),
        (
            "antigravity",
            "gemini-5h",
            Reading::Balance(Balance {
                resets_at: Some(future),
                ..Balance::default()
            }),
            None,
        ),
        (
            "antigravity",
            "gemini-5h",
            Reading::Offer(Offer::default()),
            None,
        ),
    ] {
        let p = provider(id)?;
        assert_eq!(
            visible_reset(&p, key, &reading, now),
            expected_reset,
            "{id}:{key}"
        );
        assert!(
            !is_fresh_session_window(&p, key, &reading, now),
            "{id}:{key}"
        );
    }

    Ok(())
}

#[test]
fn resource_title_prefers_a_transported_resource_label() -> Result<(), ClientError> {
    let document = r#"{"schema":4,"generated_at":1,"accounts":[{"account":{"id":"00000000-0000-4000-8000-000000000001","provider":"boundless","label":"Mega"},"acquisition":"polled_api","freshness":"fresh","stale":false,"outcome":{"state":"ok"},"usage":{"resources":{"window":{"kind":"consumption","unit":"percent","used":10,"limit":100,"label":"Weekly refill"},"balance-2":{"kind":"balance","unit":"usd","currency":"USD","exponent":2,"available":2550,"label":"Balance"}}}}]}"#;
    let snapshot = decode_snapshot(document.as_bytes())?;
    let account = snapshot.accounts.first().ok_or_else(|| fail("account"))?;
    let usage = account.usage.as_ref().ok_or_else(|| fail("usage"))?;
    let window = usage
        .resources
        .iter()
        .find(|resource| resource.key == "window")
        .ok_or_else(|| fail("window resource"))?;
    assert_eq!(window.label.as_deref(), Some("Weekly refill"));
    assert_eq!(resource_title(&account.provider, window), "Weekly refill");
    let balance = usage
        .resources
        .iter()
        .find(|resource| resource.key == "balance-2")
        .ok_or_else(|| fail("balance resource"))?;
    assert_eq!(resource_title(&account.provider, balance), "Balance");
    let unlabeled = jackin_usage_client::Resource {
        key: window.key.clone(),
        label: None,
        reading: window.reading.clone(),
    };
    assert_eq!(
        resource_title(&account.provider, &unlabeled),
        "Unlimited refill"
    );
    Ok(())
}

#[test]
fn collision_suffixes_strip_for_titles_and_ordering() -> Result<(), ClientError> {
    let boundless = provider("boundless")?;
    assert_eq!(title(&boundless, "unlimited-2"), "Unlimited refill");
    assert_eq!(title(&boundless, "balance-2"), "Balance");
    assert_eq!(title(&boundless, "unlimited-02"), "Unlimited 02");
    assert_eq!(title(&boundless, "unlimited-+2"), "Unlimited +2");
    assert_eq!(
        resource_order(&boundless, "unlimited-2").0,
        resource_order(&boundless, "unlimited").0
    );
    assert_eq!(
        resource_order(&boundless, "balance-2").0,
        resource_order(&boundless, "balance").0
    );
    assert_eq!(resource_order(&boundless, "unlimited-02").0, u16::MAX);
    assert_eq!(resource_order(&boundless, "unlimited-+2").0, u16::MAX);
    assert_eq!(
        ordered(&["unlimited-2", "window", "unlimited"], &boundless),
        ["unlimited", "unlimited-2", "window"]
    );
    Ok(())
}
