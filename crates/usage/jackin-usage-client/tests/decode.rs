// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_usage_client::{
    Account, Acquisition, CatalogStatus, ClientError, FailureKind, Freshness, Outcome, Reading,
    Recovery, SkipReason, Snapshot, SpendKind, SpendRoute, StartState, Status, decode_details,
    decode_snapshot,
};

const USAGE: &[u8] = include_bytes!("fixtures/usage.json");
const SNAPSHOT: &[u8] = include_bytes!("fixtures/snapshot.json");
const DETAILS: &[u8] = include_bytes!("fixtures/details.json");
const EMPTY: &[u8] = include_bytes!("fixtures/empty.json");
const REFRESH: &[u8] = include_bytes!("fixtures/refresh.json");
const REFRESH_EMPTY: &[u8] = include_bytes!("fixtures/refresh-empty.json");
const EVOLVED: &[u8] = include_bytes!("fixtures/evolved.json");

fn is_text_placeholder(value: &str) -> bool {
    value
        .strip_prefix("text-")
        .is_some_and(|n| (1..=4).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

fn snapshot(bytes: &[u8]) -> Result<Snapshot, ClientError> {
    decode_snapshot(bytes)
}

fn count(snapshot: &Snapshot, provider: &str) -> usize {
    snapshot
        .accounts
        .iter()
        .filter(|a| a.provider.as_str() == provider)
        .count()
}

fn account<'a>(snapshot: &'a Snapshot, provider: &str) -> Result<&'a Account, ClientError> {
    snapshot
        .accounts
        .iter()
        .find(|a| a.provider.as_str() == provider)
        .ok_or_else(|| ClientError::Internal {
            detail: format!("no {provider} account"),
        })
}

#[test]
fn usage_fixture_decodes_every_provider_account_and_catalog_entry() -> Result<(), ClientError> {
    let snapshot = snapshot(USAGE)?;
    assert_eq!(snapshot.accounts.len(), 22);
    assert_eq!(count(&snapshot, "claude"), 4);
    assert_eq!(count(&snapshot, "codex"), 3);
    assert_eq!(count(&snapshot, "openai-platform"), 3);
    assert_eq!(count(&snapshot, "anthropic-platform"), 1);
    let providers: BTreeSet<_> = snapshot
        .accounts
        .iter()
        .map(|a| a.provider.as_str().to_owned())
        .collect();
    assert_eq!(providers.len(), 15);
    assert_eq!(snapshot.providers.len(), 15);
    assert!(
        snapshot
            .providers
            .iter()
            .all(|p| p.status == CatalogStatus::Connected && p.account_count > 0)
    );
    assert!(snapshot.has_usage);
    assert!(snapshot.summary.is_none());
    Ok(())
}

#[test]
fn usage_fixture_covers_every_reading_kind_and_known_enum() -> Result<(), ClientError> {
    let snapshot = snapshot(USAGE)?;
    let mut kinds = BTreeSet::new();
    for account in &snapshot.accounts {
        assert!(!matches!(account.acquisition, Acquisition::Unknown(_)));
        assert!(!matches!(account.freshness, Freshness::Unknown(_)));
        for resource in account.usage.iter().flat_map(|u| &u.resources) {
            kinds.insert(match &resource.reading {
                Reading::Consumption(_) => "consumption",
                Reading::Quota(_) => "quota",
                Reading::Balance(_) => "balance",
                Reading::Amount(_) => "amount",
                Reading::Offer(_) => "offer",
                Reading::Unknown { kind } => {
                    return Err(ClientError::Internal {
                        detail: format!("unexpected unknown resource kind {kind}"),
                    });
                }
            });
        }
    }
    assert_eq!(
        kinds,
        BTreeSet::from(["balance", "consumption", "offer", "quota"])
    );
    Ok(())
}

#[test]
fn usage_fixture_decodes_spend_priority_with_steps() -> Result<(), ClientError> {
    let snapshot = snapshot(USAGE)?;
    assert_eq!(snapshot.spend_priority.len(), 17);
    let with_steps = snapshot
        .spend_priority
        .iter()
        .filter(|row| !row.steps.is_empty())
        .count();
    assert_eq!(with_steps, 6);
    let first = &snapshot.spend_priority[0];
    assert_eq!(first.rank, 1);
    assert_eq!(first.kind, SpendKind::QuotaWindow);
    assert_eq!(first.steps.len(), 2);
    assert_eq!(first.steps[1].kind, SpendKind::ExpiringBalance);
    assert!(
        snapshot
            .spend_priority
            .iter()
            .all(|row| snapshot.accounts.iter().any(|a| a.id == row.account))
    );
    Ok(())
}

#[test]
fn snapshot_fixture_has_the_same_accounts_without_a_catalog() -> Result<(), ClientError> {
    let from_snapshot = snapshot(SNAPSHOT)?;
    let from_usage = snapshot(USAGE)?;
    assert_eq!(from_snapshot.accounts, from_usage.accounts);
    assert_eq!(from_snapshot.spend_priority, from_usage.spend_priority);
    assert!(from_snapshot.providers.is_empty());
    Ok(())
}

#[test]
fn failed_outcome_keeps_kind_message_retry_and_recovery() -> Result<(), ClientError> {
    let snapshot = snapshot(SNAPSHOT)?;
    let google = account(&snapshot, "google-cloud-billing")?;
    let Outcome::Failed {
        kind,
        message,
        retry_at,
        recovery,
    } = &google.outcome
    else {
        return Err(ClientError::Internal {
            detail: "google-cloud-billing should have failed".into(),
        });
    };
    assert_eq!(*kind, FailureKind::Limitation);
    assert!(is_text_placeholder(message), "{message:?}");
    assert!(retry_at.is_some());
    assert_eq!(*recovery, Recovery::RetryOrWait);
    Ok(())
}

#[test]
fn rate_limit_resets_decode_expiry_arrays() -> Result<(), ClientError> {
    let snapshot = snapshot(SNAPSHOT)?;
    let codex = account(&snapshot, "codex")?;
    let resets = codex
        .usage
        .iter()
        .flat_map(|u| &u.resources)
        .find(|r| r.key == "rateLimitResets")
        .ok_or_else(|| ClientError::Internal {
            detail: "no rateLimitResets".into(),
        })?;
    let Reading::Balance(balance) = &resets.reading else {
        return Err(ClientError::Internal {
            detail: "rateLimitResets is not a balance".into(),
        });
    };
    assert_eq!(balance.expires_at.len(), 2);
    assert!(balance.expires_at[0] <= balance.expires_at[1]);
    Ok(())
}

#[test]
fn empty_document_decodes_without_usage() -> Result<(), ClientError> {
    let snapshot = snapshot(EMPTY)?;
    assert!(snapshot.accounts.is_empty());
    assert!(!snapshot.has_usage);
    assert_eq!(snapshot.providers.len(), 15);
    assert!(
        snapshot
            .providers
            .iter()
            .all(|p| p.status == CatalogStatus::NotConnected && p.account_count == 0)
    );
    Ok(())
}

#[test]
fn refresh_of_nothing_reports_a_zero_summary() -> Result<(), ClientError> {
    let snapshot = snapshot(REFRESH_EMPTY)?;
    let summary = snapshot.summary.ok_or_else(|| ClientError::Internal {
        detail: "refresh document has no summary".into(),
    })?;
    assert_eq!(
        (summary.total, summary.refreshed, summary.skipped),
        (0, 0, 0)
    );
    assert!(!snapshot.has_usage);
    Ok(())
}

#[test]
fn refresh_fixture_decodes_summary_and_every_outcome_state() -> Result<(), ClientError> {
    let snapshot = snapshot(REFRESH)?;
    let summary = snapshot.summary.ok_or_else(|| ClientError::Internal {
        detail: "refresh document has no summary".into(),
    })?;
    assert_eq!(
        (
            summary.total,
            summary.refreshed,
            summary.skipped,
            summary.failed
        ),
        (22, 18, 2, 2)
    );
    let skipped: Vec<_> = snapshot
        .accounts
        .iter()
        .filter_map(|a| match &a.outcome {
            Outcome::Skipped { reason, retry_at } => Some((reason.clone(), retry_at.is_some())),
            Outcome::Ok | Outcome::Failed { .. } => None,
        })
        .collect();
    assert_eq!(
        skipped,
        vec![
            (SkipReason::PushFeedOnly, false),
            (SkipReason::RateLimitHold, true)
        ]
    );
    assert!(snapshot.accounts.iter().any(|a| matches!(
        &a.outcome,
        Outcome::Failed {
            kind: FailureKind::RateLimited,
            ..
        }
    )));
    Ok(())
}

#[test]
fn evolved_document_degrades_to_unknown_values_instead_of_failing() -> Result<(), ClientError> {
    let snapshot = snapshot(EVOLVED)?;
    assert_eq!(snapshot.accounts.len(), 4);
    let first = &snapshot.accounts[0];
    assert_eq!(
        first.acquisition,
        Acquisition::Unknown("satellite_uplink".into())
    );
    assert_eq!(first.freshness, Freshness::Unknown("quantum".into()));
    assert!(matches!(
        &first.outcome,
        Outcome::Failed {
            kind: FailureKind::Unknown(kind),
            recovery: Recovery::Unknown(recovery),
            ..
        } if kind == "cosmic_ray" && recovery == "pray"
    ));
    assert!(matches!(
        &snapshot.accounts[1].outcome,
        Outcome::Skipped { reason: SkipReason::Unknown(reason), .. } if reason == "solar_eclipse"
    ));
    assert_eq!(
        snapshot.spend_priority[0].kind,
        SpendKind::Unknown("teleport".into())
    );
    assert_eq!(
        snapshot.spend_priority[0].route,
        SpendRoute::Unknown("relay".into())
    );
    assert_eq!(
        snapshot.spend_priority[0].start,
        StartState::Unknown("paused".into())
    );
    assert_eq!(
        snapshot.spend_priority[0].steps[0].kind,
        SpendKind::Unknown("wormhole".into())
    );
    assert_eq!(
        snapshot.providers[0].status,
        CatalogStatus::Unknown("paused".into())
    );
    Ok(())
}

#[test]
fn evolved_resources_cover_unknown_kind_string_decimals_and_scalar_expiry()
-> Result<(), ClientError> {
    let snapshot = snapshot(EVOLVED)?;
    let usage = snapshot.accounts[2]
        .usage
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "account has no usage".into(),
        })?;
    let find = |key: &str| {
        usage
            .resources
            .iter()
            .find(|r| r.key == key)
            .map(|r| &r.reading)
    };
    assert_eq!(
        find("telemetry"),
        Some(&Reading::Unknown {
            kind: "telemetry".into()
        })
    );
    let Some(Reading::Amount(wallet)) = find("wallet") else {
        return Err(ClientError::Internal {
            detail: "wallet is not an amount".into(),
        });
    };
    let amount = wallet
        .amount
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "wallet has no amount".into(),
        })?;
    assert!((amount.value - 12.5).abs() < f64::EPSILON);
    assert_eq!(amount.exact.as_deref(), Some("12.50"));
    let Some(Reading::Quota(cap)) = find("cap") else {
        return Err(ClientError::Internal {
            detail: "cap is not a quota".into(),
        });
    };
    assert_eq!(
        cap.used.as_ref().and_then(|n| n.exact.as_deref()),
        Some("1234.5")
    );
    assert_eq!(
        cap.limit.as_ref().map(|n| n.value.to_bits()),
        Some(2000.0_f64.to_bits())
    );
    assert_eq!(cap.expires_at.len(), 1);
    assert_eq!(cap.status, Some(Status::Unknown("galactic".into())));
    assert!(cap.rolled_over);
    Ok(())
}

#[test]
fn details_fixture_decodes_every_account() -> Result<(), ClientError> {
    let details = decode_details(DETAILS)?;
    let usage = snapshot(USAGE)?;
    assert_eq!(details.len(), 22);
    let ids: BTreeSet<_> = details.iter().map(|d| d.account.as_uuid()).collect();
    let expected: BTreeSet<_> = usage.accounts.iter().map(|a| a.id.as_uuid()).collect();
    assert_eq!(ids, expected);
    assert!(details.iter().all(|d| !d.lines.is_empty()));
    Ok(())
}

#[test]
fn reset_numbers_match_the_reset_lines_of_the_details_text() -> Result<(), ClientError> {
    let details = decode_details(DETAILS)?;
    let mut checked = 0;
    for account in &details {
        for (index, grant) in account.resets.iter().enumerate() {
            assert_eq!(usize::try_from(grant.number), Ok(index + 1));
            let prefix = format!("Reset {} · {} · ", grant.number, grant.kind);
            let line = account
                .lines
                .iter()
                .find_map(|line| line.strip_prefix(&prefix))
                .ok_or_else(|| ClientError::Internal {
                    detail: format!("no line {prefix:?} in {:?}", account.lines),
                })?;
            assert!(is_text_placeholder(line), "{line:?}");
            checked += 1;
        }
    }
    assert_eq!(checked, 13);
    Ok(())
}

#[test]
fn details_fixture_decodes_history_and_period_spend() -> Result<(), ClientError> {
    let details = decode_details(DETAILS)?;
    let with_history: Vec<_> = details.iter().filter_map(|d| d.history.as_ref()).collect();
    assert_eq!(with_history.len(), 3);
    assert!(with_history.iter().all(|h| h.counts.len() == 30));
    assert!(with_history.iter().all(|h| h.ranges.contains_key("last30")));
    let spend = details
        .iter()
        .find_map(|d| d.period_spend.as_ref())
        .ok_or_else(|| ClientError::Internal {
            detail: "no period_spend".into(),
        })?;
    let month = spend
        .this_month
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "no thisMonth".into(),
        })?;
    assert_eq!(
        month.values.get("spend").and_then(|n| n.exact.as_deref()),
        Some("0.00000176")
    );
    Ok(())
}
