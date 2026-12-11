// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_usage::accounts::{FailureKind as ExportFailureKind, UsageProvider};
use jackin_usage::export::{
    AccountExport, AccountRefExport, EXPORT_SCHEMA, OutcomeExport, RefreshSummaryExport,
    SpendPriorityExport, UsageExportReport,
};
use jackin_usage::state::{
    AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction, SkipReason,
};
use jackin_usage::view::{
    SpendKind as ExportSpendKind, SpendPriorityRow, SpendPriorityStep, SpendRoute, Tone,
    UrgencyTier,
};
use jackin_usage_client::{
    Acquisition, ClientError, FailureKind, Freshness, Outcome, ProviderId, Recovery,
    SUPPORTED_SCHEMA, SkipReason as ClientSkipReason, Snapshot, SpendKind,
    SpendRoute as ClientSpendRoute, UrgencyTier as ClientUrgencyTier, decode_snapshot,
};
use uuid::Uuid;

const USAGE: &[u8] = include_bytes!("fixtures/usage.json");

fn account(
    provider: UsageProvider,
    acquisition: AcquisitionMode,
    freshness: FreshnessState,
    outcome: OutcomeExport,
) -> AccountExport {
    AccountExport {
        account: AccountRefExport {
            id: Uuid::from_u128(7),
            provider,
            label: "drift".into(),
        },
        acquisition,
        freshness: freshness.as_str(),
        stale: false,
        fetched_at: Some(1_000),
        expires_at: Some(1_600),
        oldest_reset_at: None,
        outcome,
        usage: None,
        details: None,
    }
}

fn plain(provider: UsageProvider) -> AccountExport {
    account(
        provider,
        AcquisitionMode::PolledApi,
        FreshnessState::Fresh { fetched_at: 1_000 },
        OutcomeExport::Ok,
    )
}

fn report(accounts: Vec<AccountExport>) -> UsageExportReport {
    UsageExportReport {
        schema: EXPORT_SCHEMA,
        generated_at: 2_000,
        accounts,
        spend_priority: Vec::new(),
        spend_plan: Vec::new(),
        providers: None,
        summary: None,
    }
}

fn decode(report: &UsageExportReport) -> Result<Snapshot, ClientError> {
    let bytes = serde_json::to_vec(report).map_err(|e| ClientError::Internal {
        detail: e.to_string(),
    })?;
    decode_snapshot(&bytes)
}

fn only_account(report: UsageExportReport) -> Result<jackin_usage_client::Account, ClientError> {
    decode(&report)?
        .accounts
        .into_iter()
        .next()
        .ok_or_else(|| ClientError::Internal {
            detail: "no account decoded".into(),
        })
}

#[test]
fn export_schema_is_the_supported_schema() {
    assert_eq!(EXPORT_SCHEMA, SUPPORTED_SCHEMA);
}

#[test]
fn every_provider_id_decodes_and_matches_the_recorded_fixture() -> Result<(), ClientError> {
    let snapshot = decode(&report(UsageProvider::ALL.into_iter().map(plain).collect()))?;
    let decoded: Vec<_> = snapshot
        .accounts
        .iter()
        .map(|a| a.provider.as_str().to_owned())
        .collect();
    let expected: Vec<_> = UsageProvider::ALL
        .into_iter()
        .map(|p| p.as_str().to_owned())
        .collect();
    assert_eq!(decoded, expected);
    for id in &expected {
        ProviderId::parse(id)?;
    }
    let recorded: BTreeSet<_> = decode_snapshot(USAGE)?
        .accounts
        .iter()
        .map(|a| a.provider.as_str().to_owned())
        .collect();
    assert_eq!(recorded, expected.into_iter().collect());
    Ok(())
}

#[test]
fn acquisition_modes_decode_to_known_variants() -> Result<(), ClientError> {
    for (mode, expected) in [
        (AcquisitionMode::PolledApi, Acquisition::PolledApi),
        (AcquisitionMode::PushStatusLine, Acquisition::PushStatusLine),
        (AcquisitionMode::BrowserCapture, Acquisition::BrowserCapture),
    ] {
        let decoded = only_account(report(vec![account(
            UsageProvider::Claude,
            mode,
            FreshnessState::NeverRead,
            OutcomeExport::Ok,
        )]))?;
        assert_eq!(decoded.acquisition, expected);
        assert_eq!(decoded.acquisition.as_str(), mode.as_str());
    }
    match AcquisitionMode::PolledApi {
        AcquisitionMode::PolledApi
        | AcquisitionMode::PushStatusLine
        | AcquisitionMode::BrowserCapture => {}
    }
    Ok(())
}

#[test]
fn freshness_states_decode_to_known_variants() -> Result<(), ClientError> {
    for (state, expected) in [
        (FreshnessState::NeverRead, Freshness::NeverRead),
        (FreshnessState::Fresh { fetched_at: 1 }, Freshness::Fresh),
        (FreshnessState::Stale { fetched_at: 1 }, Freshness::Stale),
        (
            FreshnessState::PastReset {
                fetched_at: 1,
                oldest_reset_at: 2,
            },
            Freshness::PastReset,
        ),
    ] {
        let decoded = only_account(report(vec![account(
            UsageProvider::Claude,
            AcquisitionMode::PolledApi,
            state,
            OutcomeExport::Ok,
        )]))?;
        assert_eq!(decoded.freshness, expected);
    }
    match FreshnessState::NeverRead {
        FreshnessState::NeverRead
        | FreshnessState::Fresh { .. }
        | FreshnessState::Stale { .. }
        | FreshnessState::PastReset { .. } => {}
    }
    Ok(())
}

fn failed(kind: ExportFailureKind, recovery: RecoveryAction) -> OutcomeExport {
    OutcomeExport::Failed {
        kind,
        message: "drift".into(),
        retry_at: Some(3_000),
        recovery,
    }
}

#[test]
fn failure_kinds_and_recovery_actions_decode_to_known_variants() -> Result<(), ClientError> {
    let kinds = [
        (
            ExportFailureKind::Authentication,
            FailureKind::Authentication,
        ),
        (ExportFailureKind::Network, FailureKind::Network),
        (ExportFailureKind::Service, FailureKind::Service),
        (ExportFailureKind::RateLimited, FailureKind::RateLimited),
        (ExportFailureKind::Timeout, FailureKind::Timeout),
        (ExportFailureKind::Limitation, FailureKind::Limitation),
        (ExportFailureKind::Parse, FailureKind::Parse),
    ];
    let recoveries = [
        (RecoveryAction::Reconnect, Recovery::Reconnect),
        (RecoveryAction::Recapture, Recovery::Recapture),
        (
            RecoveryAction::WaitForStatusLine,
            Recovery::WaitForStatusLine,
        ),
        (RecoveryAction::RetryOrWait, Recovery::RetryOrWait),
    ];
    for (kind, expected_kind) in &kinds {
        for (recovery, expected_recovery) in &recoveries {
            let decoded = only_account(report(vec![account(
                UsageProvider::Claude,
                AcquisitionMode::PolledApi,
                FreshnessState::NeverRead,
                failed(*kind, *recovery),
            )]))?;
            let Outcome::Failed {
                kind,
                message,
                retry_at,
                recovery,
            } = decoded.outcome
            else {
                return Err(ClientError::Internal {
                    detail: "outcome did not stay failed".into(),
                });
            };
            assert_eq!(&kind, expected_kind);
            assert_eq!(&recovery, expected_recovery);
            assert_eq!(message, "drift");
            assert_eq!(
                retry_at.map(jackin_usage_client::UnixSeconds::get),
                Some(3_000)
            );
        }
    }
    match ExportFailureKind::Parse {
        ExportFailureKind::Authentication
        | ExportFailureKind::Network
        | ExportFailureKind::Service
        | ExportFailureKind::RateLimited
        | ExportFailureKind::Timeout
        | ExportFailureKind::Limitation
        | ExportFailureKind::Parse => {}
    }
    match RecoveryAction::Reconnect {
        RecoveryAction::Reconnect
        | RecoveryAction::Recapture
        | RecoveryAction::WaitForStatusLine
        | RecoveryAction::RetryOrWait => {}
    }
    Ok(())
}

#[test]
fn skip_reasons_decode_to_known_variants() -> Result<(), ClientError> {
    for (reason, expected) in [
        (SkipReason::PushFeedOnly, ClientSkipReason::PushFeedOnly),
        (
            SkipReason::WithinPollCooldown,
            ClientSkipReason::WithinPollCooldown,
        ),
        (
            SkipReason::RateLimitHold { retry_at: 4_000 },
            ClientSkipReason::RateLimitHold,
        ),
        (
            SkipReason::BrowserNotConnected,
            ClientSkipReason::BrowserNotConnected,
        ),
        (
            SkipReason::BrowserSignInRequired,
            ClientSkipReason::BrowserSignInRequired,
        ),
        (
            SkipReason::BrowserOnDemandOnly,
            ClientSkipReason::BrowserOnDemandOnly,
        ),
    ] {
        let outcome = OutcomeExport::from_outcome(
            AcquisitionMode::PolledApi,
            LastOutcome::RefreshSkipped { reason },
        );
        let decoded = only_account(report(vec![account(
            UsageProvider::Claude,
            AcquisitionMode::PolledApi,
            FreshnessState::NeverRead,
            outcome,
        )]))?;
        let Outcome::Skipped {
            reason: decoded_reason,
            retry_at,
        } = decoded.outcome
        else {
            return Err(ClientError::Internal {
                detail: "outcome did not stay skipped".into(),
            });
        };
        assert_eq!(decoded_reason, expected);
        let wants_retry = matches!(reason, SkipReason::RateLimitHold { .. });
        assert_eq!(retry_at.is_some(), wants_retry);
    }
    match SkipReason::PushFeedOnly {
        SkipReason::PushFeedOnly
        | SkipReason::BrowserNotConnected
        | SkipReason::BrowserSignInRequired
        | SkipReason::BrowserOnDemandOnly
        | SkipReason::WithinPollCooldown
        | SkipReason::RateLimitHold { .. } => {}
    }
    Ok(())
}

fn timestamp_by_inference<T: serde::de::DeserializeOwned>(secs: i64) -> Result<T, ClientError> {
    serde_json::from_value(serde_json::Value::from(secs)).map_err(|e| ClientError::Internal {
        detail: e.to_string(),
    })
}

fn priority_row(
    route: SpendRoute,
    urgency: UrgencyTier,
    required_pct_per_hour: Option<f64>,
    pace_ratio: Option<f64>,
) -> Result<SpendPriorityExport, ClientError> {
    Ok(SpendPriorityRow {
        rank: 3,
        parallel_count: 2,
        account_id: Uuid::from_u128(7),
        route,
        urgency,
        kind: ExportSpendKind::ResetCredit,
        provider: "Claude".into(),
        account: "drift".into(),
        spendable: "1 reset".into(),
        deadline: "soon".into(),
        deadline_at: timestamp_by_inference(5_000)?,
        run: "now".into(),
        recommendation: "go".into(),
        recommendation_tone: Tone::Plain,
        required_pct_per_hour,
        pace_ratio,
        steps: vec![
            SpendPriorityStep {
                kind: ExportSpendKind::ResetCredit,
                spendable: "1 reset".into(),
                deadline: "soon".into(),
                deadline_at: timestamp_by_inference(5_000)?,
                recommendation: "go".into(),
            },
            SpendPriorityStep {
                kind: ExportSpendKind::ExpiringBalance,
                spendable: "10 USD".into(),
                deadline: "later".into(),
                deadline_at: timestamp_by_inference(6_000)?,
                recommendation: "spend".into(),
            },
        ],
    }
    .into())
}

#[test]
fn spend_priority_routes_and_urgencies_decode_to_known_variants() -> Result<(), ClientError> {
    let routes = [
        (SpendRoute::RunningClient, ClientSpendRoute::RunningClient),
        (SpendRoute::ApiKey, ClientSpendRoute::ApiKey),
        (SpendRoute::Browser, ClientSpendRoute::Browser),
    ];
    let urgencies = [
        (UrgencyTier::UrgentNow, ClientUrgencyTier::UrgentNow),
        (UrgencyTier::ActiveSoon, ClientUrgencyTier::ActiveSoon),
        (UrgencyTier::Low, ClientUrgencyTier::Low),
        (UrgencyTier::OtherClient, ClientUrgencyTier::OtherClient),
    ];
    for (route, expected_route) in &routes {
        for (urgency, expected_urgency) in &urgencies {
            let mut source = report(vec![plain(UsageProvider::Claude)]);
            source.spend_priority = vec![priority_row(*route, *urgency, None, None)?];
            let row = decode(&source)?.spend_priority.remove(0);
            assert_eq!(&row.route, expected_route);
            assert_eq!(&row.urgency, expected_urgency);
            assert_eq!((row.required_pct_per_hour, row.pace_ratio), (None, None));
        }
    }
    match SpendRoute::Browser {
        SpendRoute::RunningClient | SpendRoute::ApiKey | SpendRoute::Browser => {}
    }
    match UrgencyTier::Low {
        UrgencyTier::UrgentNow
        | UrgencyTier::ActiveSoon
        | UrgencyTier::Low
        | UrgencyTier::OtherClient => {}
    }
    Ok(())
}

#[test]
fn spend_priority_summary_and_account_fields_survive_a_round_trip() -> Result<(), ClientError> {
    let mut source = report(vec![plain(UsageProvider::Claude)]);
    let account_id = Uuid::from_u128(7);
    source.spend_priority = vec![priority_row(
        SpendRoute::RunningClient,
        UrgencyTier::UrgentNow,
        Some(3.333),
        Some(5.678),
    )?];
    source.summary = Some(RefreshSummaryExport {
        total: 5,
        refreshed: 2,
        skipped: 1,
        failed: 1,
        hubs_failed: 1,
    });
    let snapshot = decode(&source)?;
    assert_eq!(snapshot.generated_at.get(), 2_000);
    let row = &snapshot.spend_priority[0];
    assert_eq!((row.rank, row.parallel_count), (3, 2));
    assert_eq!(row.account.as_uuid(), account_id);
    assert_eq!(row.kind, SpendKind::ResetCredit);
    assert_eq!(row.route, ClientSpendRoute::RunningClient);
    assert_eq!(row.urgency, ClientUrgencyTier::UrgentNow);
    assert_eq!(row.required_pct_per_hour, Some(3.33));
    assert_eq!(row.pace_ratio, Some(5.68));
    assert_eq!(row.provider_name, "Claude");
    assert_eq!(row.account_label, "drift");
    assert_eq!(row.deadline_at.get(), 5_000);
    assert_eq!(row.steps[1].kind, SpendKind::ExpiringBalance);
    assert_eq!(row.steps[1].deadline_at.get(), 6_000);
    let summary = snapshot.summary.ok_or_else(|| ClientError::Internal {
        detail: "summary lost".into(),
    })?;
    assert_eq!(
        (
            summary.total,
            summary.refreshed,
            summary.skipped,
            summary.failed,
            summary.hubs_failed
        ),
        (5, 2, 1, 1, 1)
    );
    let decoded = &snapshot.accounts[0];
    assert_eq!(decoded.id.as_uuid(), account_id);
    assert_eq!(decoded.label, "drift");
    assert_eq!(
        decoded
            .fetched_at
            .map(jackin_usage_client::UnixSeconds::get),
        Some(1_000)
    );
    assert_eq!(
        decoded
            .expires_at
            .map(jackin_usage_client::UnixSeconds::get),
        Some(1_600)
    );
    assert!(!decoded.stale);
    Ok(())
}
