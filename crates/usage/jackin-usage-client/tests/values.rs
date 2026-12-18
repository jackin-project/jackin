// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_usage_client::{
    Account, ClientError, FailureKind, KeyType, Number, Outcome, Reading, Recovery, SkipReason,
    Snapshot, SpendKind, SpendRoute, StartState, Status, UnixSeconds, decode_details,
    decode_snapshot,
};

const USAGE: &[u8] = include_bytes!("fixtures/usage.json");
const SNAPSHOT: &[u8] = include_bytes!("fixtures/snapshot.json");
const DETAILS: &[u8] = include_bytes!("fixtures/details.json");
const REFRESH: &[u8] = include_bytes!("fixtures/refresh.json");

fn numbered(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|n| (1..=4).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

fn is_text(value: &str) -> bool {
    numbered(value, "text-")
}

fn distinct_texts(values: &[&str]) -> bool {
    values.iter().all(|v| is_text(v))
        && values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

fn fail(detail: impl Into<String>) -> ClientError {
    ClientError::Internal {
        detail: detail.into(),
    }
}

fn at(value: i64) -> UnixSeconds {
    UnixSeconds::new(value)
}

fn bits(number: Option<&Number>) -> Option<u64> {
    number.map(|n| n.value.to_bits())
}

fn float(value: f64) -> Option<u64> {
    Some(value.to_bits())
}

fn nth(snapshot: &Snapshot, index: usize) -> Result<&Account, ClientError> {
    snapshot
        .accounts
        .get(index)
        .ok_or_else(|| fail(format!("no account {index}")))
}

fn reading<'a>(
    snapshot: &'a Snapshot,
    index: usize,
    key: &str,
) -> Result<&'a Reading, ClientError> {
    nth(snapshot, index)?
        .usage
        .iter()
        .flat_map(|u| &u.resources)
        .find(|r| r.key == key)
        .map(|r| &r.reading)
        .ok_or_else(|| fail(format!("account {index} has no resource {key}")))
}

macro_rules! measure {
    ($reading:expr, $variant:ident) => {
        match $reading {
            Reading::$variant(measure) => measure,
            other => return Err(fail(format!("not a {}: {other:?}", stringify!($variant)))),
        }
    };
}

#[test]
fn usage_fixture_consumption_values_land_in_the_right_fields() -> Result<(), ClientError> {
    let snapshot = decode_snapshot(USAGE)?;
    assert_eq!(snapshot.generated_at, at(1_796_871_752));
    let codex = nth(&snapshot, 0)?;
    assert_eq!(codex.fetched_at, Some(at(1_796_870_234)));
    assert_eq!(codex.expires_at, Some(at(1_796_870_834)));
    assert_eq!(codex.outcome, Outcome::Ok);

    let weekly = measure!(reading(&snapshot, 0, "weekly")?, Consumption);
    assert_eq!(bits(weekly.used.as_ref()), float(100.0));
    assert_eq!(bits(weekly.limit.as_ref()), float(100.0));
    assert_eq!(bits(weekly.remaining.as_ref()), float(0.0));
    assert_eq!(weekly.utilization.map(f64::to_bits), float(1.0));
    assert_eq!(weekly.resets_at, Some(at(1_796_888_371)));

    let claude = measure!(reading(&snapshot, 1, "weekly")?, Consumption);
    assert_eq!(bits(claude.used.as_ref()), float(66.0));
    assert_eq!(bits(claude.limit.as_ref()), float(100.0));
    assert_eq!(bits(claude.remaining.as_ref()), float(34.0));
    assert_eq!(claude.utilization.map(f64::to_bits), float(0.66));
    assert_eq!(claude.resets_at, Some(at(1_796_972_400)));

    let extra = measure!(reading(&snapshot, 1, "extraUsage")?, Consumption);
    assert_eq!(bits(extra.used.as_ref()), float(0.0));
    assert_eq!(bits(extra.limit.as_ref()), float(50.0));
    assert_eq!(bits(extra.remaining.as_ref()), float(50.0));
    assert_eq!(extra.resets_at, None);

    let tokens = measure!(reading(&snapshot, 10, "tokenPlan")?, Consumption);
    assert_eq!(bits(tokens.used.as_ref()), float(44_487_072_404.0));
    assert_eq!(bits(tokens.limit.as_ref()), float(82_000_000_000.0));
    assert_eq!(bits(tokens.remaining.as_ref()), float(37_512_927_596.0));
    assert_eq!(tokens.resets_at, Some(at(1_797_033_599)));
    Ok(())
}

#[test]
fn usage_fixture_percent_only_windows_keep_the_percent_and_no_counts() -> Result<(), ClientError> {
    let snapshot = decode_snapshot(USAGE)?;
    let interval = measure!(reading(&snapshot, 9, "general/interval")?, Consumption);
    assert_eq!(bits(interval.limit.as_ref()), float(0.0));
    assert_eq!(interval.used, None);
    assert_eq!(interval.remaining, None);
    assert_eq!(interval.remaining_percent.map(f64::to_bits), float(99.0));
    assert_eq!(interval.resets_at, Some(at(1_796_880_602)));
    Ok(())
}

#[test]
fn usage_fixture_balances_keep_minor_units_exponent_currency_and_expiry() -> Result<(), ClientError>
{
    let snapshot = decode_snapshot(USAGE)?;
    let credits = measure!(reading(&snapshot, 1, "prepaidCredits")?, Balance);
    assert_eq!(bits(credits.available.as_ref()), float(48_583.0));
    assert_eq!(credits.exponent, Some(2));
    assert_eq!(credits.currency, None);
    assert_eq!(credits.expires_at, vec![at(1_825_977_600)]);
    assert_eq!(credits.used, None);
    assert_eq!(credits.limit, None);

    let platform = measure!(reading(&snapshot, 16, "platformCredits")?, Balance);
    assert_eq!(bits(platform.available.as_ref()), float(20_000.0));
    assert_eq!(platform.exponent, Some(2));
    assert_eq!(platform.currency.as_deref(), Some("USD"));
    assert_eq!(platform.expires_at, vec![at(1_797_489_688)]);
    assert_eq!(nth(&snapshot, 16)?.fetched_at, Some(at(1_796_855_834)));
    assert_eq!(nth(&snapshot, 16)?.expires_at, Some(at(1_796_942_234)));

    let cloud = measure!(reading(&snapshot, 18, "cloudCredits")?, Balance);
    assert_eq!(bits(cloud.available.as_ref()), float(38_483.0));
    assert_eq!(cloud.exponent, Some(2));
    assert_eq!(cloud.currency.as_deref(), Some("SGD"));
    assert_eq!(cloud.expires_at, vec![at(1_801_930_122)]);

    let codex = measure!(reading(&snapshot, 0, "credits")?, Balance);
    assert_eq!(bits(codex.available.as_ref()), float(10_168.0));
    assert_eq!(codex.exponent, None);

    let resets = measure!(reading(&snapshot, 1, "rateLimitResets")?, Balance);
    assert_eq!(bits(resets.available.as_ref()), float(3.0));
    assert_eq!(
        resets.expires_at,
        vec![at(1_796_940_000), at(1_804_579_140), at(1_804_579_140)]
    );
    Ok(())
}

#[test]
fn usage_fixture_spend_priority_rows_keep_every_field() -> Result<(), ClientError> {
    let snapshot = decode_snapshot(USAGE)?;
    let first = snapshot
        .spend_priority
        .first()
        .ok_or_else(|| fail("no spend priority"))?;
    assert_eq!((first.rank, first.parallel_count), (1, 1));
    assert_eq!(first.kind, SpendKind::QuotaWindow);
    assert_eq!(first.route, SpendRoute::RunningClient);
    assert_eq!(first.start, StartState::Now);
    assert_eq!(first.start_by, at(1_796_871_752));
    assert_eq!(first.available_at, at(1_796_871_752));
    assert_eq!(first.required_pct_per_hour, Some(3.37));
    assert_eq!(first.provider_name, "Claude");
    assert!(
        first
            .account_label
            .strip_suffix("@example.com")
            .is_some_and(|name| numbered(name, "user")),
        "{:?}",
        first.account_label
    );
    assert!(distinct_texts(&[
        &first.spendable,
        &first.deadline,
        &first.run,
        &first.recommendation
    ]));
    assert_eq!(first.deadline_at, at(1_796_921_999));
    let second_step = first.steps.get(1).ok_or_else(|| fail("no second step"))?;
    assert_eq!(second_step.kind, SpendKind::ExpiringBalance);
    assert!(distinct_texts(&[
        &second_step.spendable,
        &second_step.deadline,
        &second_step.recommendation
    ]));
    assert_eq!(second_step.deadline_at, at(1_797_267_600));

    let second = snapshot
        .spend_priority
        .get(1)
        .ok_or_else(|| fail("no second row"))?;
    assert_eq!((second.rank, second.parallel_count), (2, 2));
    assert_eq!(second.kind, SpendKind::ResetCredit);
    assert_eq!(second.route, SpendRoute::RunningClient);
    assert_eq!(second.start, StartState::By);
    assert_eq!(second.start_by, at(1_796_853_600));
    assert_eq!(second.required_pct_per_hour, Some(0.05));
    assert!(is_text(&second.run), "{:?}", second.run);
    assert_ne!(second.run, first.run);

    let balance = snapshot
        .spend_priority
        .iter()
        .find(|row| row.kind == SpendKind::ExpiringBalance)
        .ok_or_else(|| fail("no expiring balance row"))?;
    assert_eq!(balance.route, SpendRoute::ApiKey);
    assert_eq!(balance.start, StartState::From);
    assert_eq!(balance.required_pct_per_hour, None);
    assert_eq!(second.deadline_at, at(1_796_940_000));
    Ok(())
}

#[test]
fn snapshot_fixture_failed_outcome_keeps_its_retry_time() -> Result<(), ClientError> {
    let snapshot = decode_snapshot(SNAPSHOT)?;
    let failed = snapshot
        .accounts
        .iter()
        .find(|a| a.provider.as_str() == "google-cloud-billing")
        .ok_or_else(|| fail("no google-cloud-billing account"))?;
    let Outcome::Failed {
        kind,
        message,
        retry_at,
        recovery,
    } = &failed.outcome
    else {
        return Err(fail("google-cloud-billing should have failed"));
    };
    assert_eq!(*kind, FailureKind::Limitation);
    assert!(is_text(message), "{message:?}");
    assert_eq!(*retry_at, Some(at(1_796_860_651)));
    assert_eq!(*recovery, Recovery::RetryOrWait);
    assert_eq!(failed.fetched_at, Some(at(1_796_835_908)));
    assert_eq!(failed.expires_at, Some(at(1_796_922_308)));
    Ok(())
}

#[test]
fn refresh_fixture_outcomes_keep_reason_kind_and_retry_time() -> Result<(), ClientError> {
    let snapshot = decode_snapshot(REFRESH)?;
    let generated = 1_796_871_752;
    assert_eq!(snapshot.generated_at, at(generated));
    assert_eq!(
        nth(&snapshot, 0)?.outcome,
        Outcome::Skipped {
            reason: SkipReason::PushFeedOnly,
            retry_at: None
        }
    );
    assert_eq!(
        nth(&snapshot, 1)?.outcome,
        Outcome::Skipped {
            reason: SkipReason::RateLimitHold,
            retry_at: Some(at(generated + 600))
        }
    );
    assert_eq!(
        nth(&snapshot, 2)?.outcome,
        Outcome::Failed {
            kind: FailureKind::RateLimited,
            message: "the provider is rate limiting requests".into(),
            retry_at: Some(at(generated + 300)),
            recovery: Recovery::RetryOrWait,
        }
    );
    Ok(())
}

#[test]
fn details_fixture_reset_grants_keep_expiry_remaining_and_flags() -> Result<(), ClientError> {
    let details = decode_details(DETAILS)?;
    let usage = decode_snapshot(USAGE)?;
    let codex = &usage.accounts[0].id;
    let codex = details
        .iter()
        .find(|d| d.account == *codex)
        .ok_or_else(|| fail("no codex details"))?;
    let grants: Vec<_> = codex
        .resets
        .iter()
        .map(|g| {
            (
                g.number,
                g.kind.as_str(),
                g.expires_at,
                g.remaining,
                g.usable,
            )
        })
        .collect();
    assert_eq!(
        grants,
        vec![
            (1, "full", Some(at(1_797_113_965)), 1, true),
            (2, "full", Some(at(1_798_264_252)), 1, true),
        ]
    );
    let claude = &usage.accounts[1].id;
    let claude = details
        .iter()
        .find(|d| d.account == *claude)
        .ok_or_else(|| fail("no claude details"))?;
    let grant = claude
        .resets
        .first()
        .ok_or_else(|| fail("no claude reset"))?;
    assert_eq!(grant.kind, "weekly");
    assert_eq!(grant.expires_at, Some(at(1_796_940_000)));
    assert_eq!(
        grant.clears,
        vec![
            "seven_day".to_owned(),
            "seven_day_overage_included".to_owned()
        ]
    );
    assert!(!grant.gives_back_weekly);
    Ok(())
}

#[test]
fn details_fixture_history_and_period_spend_keep_their_numbers() -> Result<(), ClientError> {
    let details = decode_details(DETAILS)?;
    let history = details
        .iter()
        .filter_map(|d| d.history.as_ref())
        .find(|h| {
            h.ranges
                .get("last30")
                .is_some_and(|r| r.totals.values.contains_key("turns"))
        })
        .ok_or_else(|| fail("no history with turns"))?;
    let last30 = history
        .ranges
        .get("last30")
        .ok_or_else(|| fail("no last30"))?;
    assert_eq!(
        (last30.observed_days, last30.expected_days),
        (Some(30), Some(30))
    );
    let total = |key: &str| bits(last30.totals.values.get(key));
    assert_eq!(total("turns"), float(3_512.0));
    assert_eq!(total("tokens"), float(39_456_361_450.0));
    assert_eq!(total("inputTokens"), float(772_216_333.0));
    assert_eq!(total("outputTokens"), float(95_760_989.0));
    assert_eq!(total("cacheReadTokens"), float(38_588_384_128.0));
    let busiest = last30
        .by_model
        .iter()
        .filter(|(_, m)| bits(m.values.get("turns")) == float(294.0))
        .map(|(model, _)| model.as_str())
        .collect::<Vec<_>>();
    assert_eq!(busiest.len(), 1);
    assert!(busiest.iter().all(|model| numbered(model, "key-")));

    let spend = details
        .iter()
        .find_map(|d| d.period_spend.as_ref())
        .ok_or_else(|| fail("no period spend"))?;
    let exact = |totals: &Option<_>, key: &str| -> Option<String> {
        let totals: &jackin_usage_client::Totals = totals.as_ref()?;
        totals.values.get(key)?.exact.clone()
    };
    assert_eq!(
        exact(&spend.this_month, "spend").as_deref(),
        Some("0.00000176")
    );
    assert_eq!(exact(&spend.this_week, "spend").as_deref(), Some("0"));
    assert_eq!(exact(&spend.today, "byokSpend").as_deref(), Some("0"));
    Ok(())
}

const ID: &str = "00000000-0000-4000-8000-000000000001";

fn measure_json(kind: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": kind,
        "unit": "u",
        "used": 1,
        "limit": 2,
        "remaining": 3,
        "available": 4,
        "amount": 5,
        "utilization": 0.6,
        "remaining_percent": 0.7,
        "base_remaining_percent": 0.8,
        "remaining_fraction": 0.9,
        "remaining_ms": 10,
        "boost_permille": 11,
        "starts_at": 12,
        "resets_at": 13,
        "window_seconds": 14,
        "expires_at": [15, 16],
        "exponent": 17,
        "currency": "EUR",
        "usd": 18.5,
        "status": "limited",
        "rolled_over": true,
    })
}

macro_rules! assert_distinct_measure {
    ($measure:expr) => {{
        let m = $measure;
        assert_eq!(m.unit.as_deref(), Some("u"));
        assert_eq!(bits(m.used.as_ref()), float(1.0));
        assert_eq!(bits(m.limit.as_ref()), float(2.0));
        assert_eq!(bits(m.remaining.as_ref()), float(3.0));
        assert_eq!(bits(m.available.as_ref()), float(4.0));
        assert_eq!(bits(m.amount.as_ref()), float(5.0));
        assert_eq!(m.utilization.map(f64::to_bits), float(0.6));
        assert_eq!(m.remaining_percent.map(f64::to_bits), float(0.7));
        assert_eq!(m.base_remaining_percent.map(f64::to_bits), float(0.8));
        assert_eq!(m.remaining_fraction.map(f64::to_bits), float(0.9));
        assert_eq!(m.remaining_ms, Some(10));
        assert_eq!(m.boost_permille, Some(11));
        assert_eq!(m.starts_at, Some(at(12)));
        assert_eq!(m.resets_at, Some(at(13)));
        assert_eq!(m.window_seconds, Some(14));
        assert_eq!(m.expires_at, vec![at(15), at(16)]);
        assert_eq!(m.exponent, Some(17));
        assert_eq!(m.currency.as_deref(), Some("EUR"));
        assert_eq!(m.usd.map(f64::to_bits), float(18.5));
        assert_eq!(m.status, Some(Status::Limited));
        assert!(m.rolled_over);
    }};
}

fn with_resource(resource: serde_json::Value) -> Result<Snapshot, ClientError> {
    let document = serde_json::json!({
        "schema": 4,
        "generated_at": 21,
        "accounts": [{
            "account": {"id": ID, "provider": "claude", "label": "x"},
            "acquisition": "polled_api",
            "freshness": "fresh",
            "stale": false,
            "fetched_at": 22,
            "expires_at": 23,
            "outcome": {"state": "ok"},
            "usage": {"plan": "pro", "resources": {"r": resource}},
        }],
    });
    decode_snapshot(&serde_json::to_vec(&document).map_err(|e| fail(e.to_string()))?)
}

#[test]
fn account_times_are_mapped_from_their_own_wire_fields() -> Result<(), ClientError> {
    let snapshot = with_resource(measure_json("quota"))?;
    assert_eq!(snapshot.generated_at, at(21));
    let account = nth(&snapshot, 0)?;
    assert_eq!(account.fetched_at, Some(at(22)));
    assert_eq!(account.expires_at, Some(at(23)));
    Ok(())
}

#[test]
fn every_consumption_field_is_mapped_from_its_own_wire_field() -> Result<(), ClientError> {
    let snapshot = with_resource(measure_json("consumption"))?;
    assert_distinct_measure!(measure!(reading(&snapshot, 0, "r")?, Consumption));
    Ok(())
}

#[test]
fn every_quota_field_is_mapped_from_its_own_wire_field() -> Result<(), ClientError> {
    let snapshot = with_resource(measure_json("quota"))?;
    assert_distinct_measure!(measure!(reading(&snapshot, 0, "r")?, Quota));
    Ok(())
}

#[test]
fn every_balance_field_is_mapped_from_its_own_wire_field() -> Result<(), ClientError> {
    let snapshot = with_resource(measure_json("balance"))?;
    assert_distinct_measure!(measure!(reading(&snapshot, 0, "r")?, Balance));
    Ok(())
}

#[test]
fn every_amount_field_is_mapped_from_its_own_wire_field() -> Result<(), ClientError> {
    let snapshot = with_resource(measure_json("amount"))?;
    assert_distinct_measure!(measure!(reading(&snapshot, 0, "r")?, Amount));
    Ok(())
}

#[test]
fn every_offer_field_is_mapped_from_its_own_wire_field() -> Result<(), ClientError> {
    let snapshot = with_resource(serde_json::json!({
        "kind": "offer", "unit": "u", "state": "open", "label": "L",
        "detail": "D", "value": 7, "expires_at": 8,
    }))?;
    let Reading::Offer(offer) = reading(&snapshot, 0, "r")? else {
        return Err(fail("r is not an offer"));
    };
    assert_eq!(offer.unit.as_deref(), Some("u"));
    assert_eq!(offer.state.as_deref(), Some("open"));
    assert_eq!(offer.label.as_deref(), Some("L"));
    assert_eq!(offer.detail.as_deref(), Some("D"));
    assert_eq!(bits(offer.value.as_ref()), float(7.0));
    assert_eq!(offer.expires_at, vec![at(8)]);
    Ok(())
}

#[test]
fn summary_and_outcome_numbers_are_mapped_from_their_own_wire_fields() -> Result<(), ClientError> {
    let document = serde_json::json!({
        "schema": 4,
        "generated_at": 1,
        "accounts": [{
            "account": {"id": ID, "provider": "claude", "label": "x"},
            "acquisition": "polled_api", "freshness": "fresh", "stale": false,
            "outcome": {"state": "skipped", "reason": "rate_limit_hold", "retry_at": 31},
        }],
        "summary": {"total": 5, "refreshed": 4, "skipped": 3, "failed": 2, "hubs_failed": 1},
        "spend_priority": [{
            "rank": 6, "parallel_count": 7, "account_id": ID,
            "route": "browser", "start": "by", "start_by": 7, "available_at": 3,
            "kind": "reset_credit",
            "provider": "P", "account": "A", "spendable": "S", "deadline": "D",
            "deadline_at": 8, "run": "R", "recommendation": "C",
            "required_pct_per_hour": 4.5, "spare": true,
            "steps": [{
                "kind": "quota_window", "spendable": "s", "deadline": "d",
                "deadline_at": 9, "recommendation": "c",
            }],
        }],
        "providers": [{"id": "claude", "name": "Claude", "status": "connected", "account_count": 3}],
    });
    let snapshot =
        decode_snapshot(&serde_json::to_vec(&document).map_err(|e| fail(e.to_string()))?)?;
    let summary = snapshot.summary.ok_or_else(|| fail("no summary"))?;
    assert_eq!(
        (
            summary.total,
            summary.refreshed,
            summary.skipped,
            summary.failed,
            summary.hubs_failed
        ),
        (5, 4, 3, 2, 1)
    );
    assert_eq!(
        nth(&snapshot, 0)?.outcome,
        Outcome::Skipped {
            reason: SkipReason::RateLimitHold,
            retry_at: Some(at(31))
        }
    );
    let row = &snapshot.spend_priority[0];
    assert_eq!(
        (row.rank, row.parallel_count, row.deadline_at),
        (6, 7, at(8))
    );
    assert_eq!(row.route, SpendRoute::Browser);
    assert_eq!(row.start, StartState::By);
    assert_eq!((row.start_by, row.available_at), (at(7), at(3)));
    assert_eq!(row.required_pct_per_hour, Some(4.5));
    assert!(row.spare);
    assert_eq!(row.steps[0].deadline_at, at(9));
    assert_eq!(snapshot.providers[0].account_count, 3);
    Ok(())
}

#[test]
fn details_notice_cap_activity_and_key_type_map_every_field() -> Result<(), ClientError> {
    let document = serde_json::json!({
        "schema": 4,
        "generated_at": 1,
        "accounts": [
            {
                "account": {"id": ID, "provider": "openrouter", "label": "x"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "resources": {},
                    "notice": "No subscription active",
                    "extraUsageCap": {"limit": 125.5, "unit": "usd"},
                    "key_type": "management",
                    "activity": {
                        "expected_days": 30,
                        "observed_days": 29,
                        "as_of": "2026-12-11",
                        "days": {
                            "2026-12-10": {
                                "expectedDays": 1,
                                "observedDays": 2,
                                "totals": {"tokens": 11, "spend": "1.01"},
                                "by_model": {"m-day": {"tokens": 12, "spend": "0.22"}}
                            }
                        },
                        "yesterday": {
                            "expectedDays": 3,
                            "observedDays": 4,
                            "totals": {"tokens": 13, "spend": "2.03"},
                            "by_model": {"m-yest": {"tokens": 14, "spend": "0.44"}}
                        },
                        "prior30Days": {"tokens": 42, "spend": "12.3456"}
                    }
                }
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000002", "provider": "openrouter", "label": "y"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"resources": {}, "key_type": "standard"}
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000003", "provider": "openrouter", "label": "z"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"resources": {}, "key_type": "enterprise"}
            }
        ]
    });
    let details = decode_details(&serde_json::to_vec(&document).map_err(|e| fail(e.to_string()))?)?;
    assert_eq!(details.len(), 3);

    let first = &details[0];
    assert_eq!(first.notice.as_deref(), Some("No subscription active"));
    let cap = first
        .extra_usage_cap
        .as_ref()
        .ok_or_else(|| fail("missing cap"))?;
    assert_eq!(cap.limit.to_bits(), 125.5_f64.to_bits());
    assert_eq!(cap.unit, "usd");
    assert_eq!(first.key_type, Some(KeyType::Management));
    assert_eq!(
        first.key_type.as_ref().map(KeyType::as_str),
        Some("management")
    );

    let act = first.activity.as_ref().ok_or_else(|| fail("missing act"))?;
    assert_eq!((act.expected_days, act.observed_days), (Some(30), Some(29)));
    assert_eq!(act.as_of.as_deref(), Some("2026-12-11"));
    let day = act.days.get("2026-12-10").ok_or_else(|| fail("no day"))?;
    assert_eq!((day.expected_days, day.observed_days), (Some(1), Some(2)));
    assert_eq!(bits(day.totals.values.get("tokens")), float(11.0));
    assert_eq!(
        day.totals
            .values
            .get("spend")
            .and_then(|n| n.exact.as_deref()),
        Some("1.01")
    );
    let day_model = day
        .by_model
        .get("m-day")
        .ok_or_else(|| fail("no day model"))?;
    assert_eq!(bits(day_model.values.get("tokens")), float(12.0));
    assert_eq!(
        day_model
            .values
            .get("spend")
            .and_then(|n| n.exact.as_deref()),
        Some("0.22")
    );

    let yesterday = act.yesterday.as_ref().ok_or_else(|| fail("no yesterday"))?;
    assert_eq!(
        (yesterday.expected_days, yesterday.observed_days),
        (Some(3), Some(4))
    );
    assert_eq!(bits(yesterday.totals.values.get("tokens")), float(13.0));
    assert_eq!(
        yesterday
            .totals
            .values
            .get("spend")
            .and_then(|n| n.exact.as_deref()),
        Some("2.03")
    );
    let yest_model = yesterday
        .by_model
        .get("m-yest")
        .ok_or_else(|| fail("no yest model"))?;
    assert_eq!(bits(yest_model.values.get("tokens")), float(14.0));
    assert_eq!(
        yest_model
            .values
            .get("spend")
            .and_then(|n| n.exact.as_deref()),
        Some("0.44")
    );

    let prior = act.prior_30_days.as_ref().ok_or_else(|| fail("no prior"))?;
    assert_eq!(bits(prior.values.get("tokens")), float(42.0));
    assert!(
        prior
            .values
            .get("tokens")
            .and_then(|n| n.exact.as_deref())
            .is_none()
    );
    assert_eq!(
        prior.values.get("spend").and_then(|n| n.exact.as_deref()),
        Some("12.3456")
    );

    assert_eq!(details[1].key_type, Some(KeyType::Standard));
    assert_eq!(
        details[1].key_type.as_ref().map(KeyType::as_str),
        Some("standard")
    );
    assert_eq!(
        details[2].key_type,
        Some(KeyType::Unknown("enterprise".to_owned()))
    );
    assert_eq!(
        details[2].key_type.as_ref().map(KeyType::as_str),
        Some("enterprise")
    );
    Ok(())
}

#[test]
fn details_optional_and_empty_activity_shapes_decode() -> Result<(), ClientError> {
    let document = serde_json::json!({
        "schema": 4,
        "generated_at": 1,
        "accounts": [
            {
                "account": {"id": ID, "provider": "openrouter", "label": "a"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"resources": {}, "activity": {}}
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000002", "provider": "openrouter", "label": "b"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "resources": {},
                    "activity": {"days": {}, "yesterday": null, "prior30Days": null}
                }
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000003", "provider": "openrouter", "label": "c"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "resources": {},
                    "notice": null,
                    "extraUsageCap": null,
                    "activity": null,
                    "key_type": null
                }
            }
        ]
    });
    let details = decode_details(&serde_json::to_vec(&document).map_err(|e| fail(e.to_string()))?)?;
    assert_eq!(details.len(), 3);
    for idx in [0, 1] {
        let act = details[idx]
            .activity
            .as_ref()
            .ok_or_else(|| fail("missing empty activity"))?;
        assert!(act.days.is_empty());
        assert_eq!(act.yesterday, None);
        assert_eq!(act.prior_30_days, None);
        assert_eq!((act.expected_days, act.observed_days), (None, None));
        assert_eq!(act.as_of, None);
    }
    assert_eq!(details[2].notice, None);
    assert_eq!(details[2].extra_usage_cap, None);
    assert_eq!(details[2].activity, None);
    assert_eq!(details[2].key_type, None);
    Ok(())
}

#[test]
fn snapshot_extra_usage_cap_decodes_when_present_and_omits_when_absent() -> Result<(), ClientError>
{
    let document = serde_json::json!({
        "schema": 4,
        "generated_at": 1,
        "accounts": [
            {
                "account": {"id": ID, "provider": "grok", "label": "default"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "plan": "SuperGrok Heavy",
                    "extraUsageCap": {"limit": 75.5, "unit": "usd"},
                    "resources": {}
                }
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000002", "provider": "grok", "label": "absent"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"resources": {}}
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000003", "provider": "grok", "label": "null"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"extraUsageCap": null, "resources": {}}
            }
        ]
    });
    let snapshot =
        decode_snapshot(&serde_json::to_vec(&document).map_err(|e| fail(e.to_string()))?)?;
    assert_eq!(snapshot.accounts.len(), 3);

    let with_cap = snapshot.accounts[0]
        .usage
        .as_ref()
        .and_then(|u| u.extra_usage_cap.as_ref())
        .ok_or_else(|| fail("missing snapshot extra_usage_cap"))?;
    assert_eq!(with_cap.limit.to_bits(), 75.5_f64.to_bits());
    assert_eq!(with_cap.unit, "usd");

    assert_eq!(
        snapshot.accounts[1]
            .usage
            .as_ref()
            .and_then(|u| u.extra_usage_cap.as_ref()),
        None
    );
    assert_eq!(
        snapshot.accounts[2]
            .usage
            .as_ref()
            .and_then(|u| u.extra_usage_cap.as_ref()),
        None
    );
    Ok(())
}

#[test]
fn snapshot_key_type_decodes_when_present_and_omits_when_absent() -> Result<(), ClientError> {
    let document = serde_json::json!({
        "schema": 4,
        "generated_at": 1,
        "accounts": [
            {
                "account": {"id": ID, "provider": "openrouter", "label": "management"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "plan": "Pay-as-you-go",
                    "key_type": "management",
                    "resources": {}
                }
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000002", "provider": "openrouter", "label": "standard"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "key_type": "standard",
                    "resources": {}
                }
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000003", "provider": "openrouter", "label": "unknown"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "key_type": "enterprise",
                    "resources": {}
                }
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000004", "provider": "openrouter", "label": "absent"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"resources": {}}
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000005", "provider": "openrouter", "label": "null"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"key_type": null, "resources": {}}
            }
        ]
    });
    let snapshot =
        decode_snapshot(&serde_json::to_vec(&document).map_err(|e| fail(e.to_string()))?)?;
    assert_eq!(snapshot.accounts.len(), 5);

    let key_type_of = |index: usize| {
        snapshot.accounts[index]
            .usage
            .as_ref()
            .and_then(|u| u.key_type.clone())
    };
    assert_eq!(key_type_of(0), Some(KeyType::Management));
    assert_eq!(key_type_of(1), Some(KeyType::Standard));
    assert_eq!(
        key_type_of(2),
        Some(KeyType::Unknown("enterprise".to_owned()))
    );
    assert_eq!(key_type_of(3), None);
    assert_eq!(key_type_of(4), None);
    Ok(())
}

#[test]
fn snapshot_notice_decodes_when_present_and_omits_absent_null_or_blank() -> Result<(), ClientError>
{
    let document = serde_json::json!({
        "schema": 4,
        "generated_at": 1,
        "accounts": [
            {
                "account": {"id": ID, "provider": "grok", "label": "team"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {
                    "plan": "SuperGrok",
                    "notice": "  Grok team accounts have no personal quota.  ",
                    "resources": {}
                }
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000002", "provider": "muse", "label": "absent"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"resources": {}}
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000003", "provider": "opencode", "label": "null"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"notice": null, "resources": {}}
            },
            {
                "account": {"id": "00000000-0000-4000-8000-000000000004", "provider": "grok", "label": "blank"},
                "acquisition": "polled_api", "freshness": "fresh", "stale": false,
                "outcome": {"state": "ok"},
                "usage": {"notice": "   \t ", "resources": {}}
            }
        ]
    });
    let snapshot =
        decode_snapshot(&serde_json::to_vec(&document).map_err(|e| fail(e.to_string()))?)?;
    assert_eq!(snapshot.accounts.len(), 4);
    assert_eq!(
        snapshot.accounts[0]
            .usage
            .as_ref()
            .and_then(|u| u.notice.as_deref()),
        Some("Grok team accounts have no personal quota.")
    );
    assert_eq!(
        snapshot.accounts[0]
            .usage
            .as_ref()
            .and_then(|u| u.plan.as_deref()),
        Some("SuperGrok")
    );
    for (offset, account) in snapshot.accounts.iter().skip(1).enumerate() {
        assert_eq!(
            account.usage.as_ref().and_then(|u| u.notice.as_deref()),
            None,
            "expected None notice for index {}",
            offset + 1
        );
    }
    Ok(())
}
