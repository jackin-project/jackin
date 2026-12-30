// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;

use jackin_usage::accounts::{AccountPreferences, FailureKind as ExportFailureKind, UsageProvider};
use jackin_usage::dashboard::DashboardSettings;
use jackin_usage::export::{
    AccountExport, AccountRefExport, EXPORT_SCHEMA, ExpectedMarkExport, ExpectedResetExport,
    OutcomeExport, RefreshSummaryExport, SpendPriorityExport, UsageExportReport, details_account,
};
use jackin_usage::state::{
    AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction, SkipReason,
};
use jackin_usage::view::{
    HintStatus, ObservedReset, ResetCause, SpendKind as ExportSpendKind, SpendPriorityRow,
    SpendPriorityStep, SpendRoute, StartState, Tone, WindowPoint,
};
use jackin_usage_client::{
    AccountDetails, Acquisition, ClientError, CreditPart, ExpectedMark as ClientExpectedMark,
    ExpectedReset as ClientExpectedReset, FailureKind, Freshness, HintForm,
    HintKind as ClientHintKind, HintStatus as ClientHintStatus, HintTime as ClientHintTime,
    KeyType, Number, ObservedReset as ClientObservedReset, Outcome, ProviderId, Recovery,
    ResetCause as ClientResetCause, SUPPORTED_SCHEMA, SkipReason as ClientSkipReason, Snapshot,
    SpendKind, SpendRoute as ClientSpendRoute, StartState as ClientStartState, UnixSeconds,
    decode_details, decode_snapshot,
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
            email: None,
            email_source: None,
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
        observed_resets: Vec::new(),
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
        expected_resets: Vec::new(),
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
            assert_eq!(retry_at.map(UnixSeconds::get), Some(3_000));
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
    start: StartState,
    required_pct_per_hour: Option<f64>,
) -> Result<SpendPriorityExport, ClientError> {
    Ok(SpendPriorityRow {
        rank: 3,
        parallel_count: 2,
        account_id: Uuid::from_u128(7),
        route,
        start,
        start_by: timestamp_by_inference(4_000)?,
        available_at: timestamp_by_inference(3_000)?,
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
        spare: false,
        expected: None,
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
fn spend_priority_routes_and_starts_decode_to_known_variants() -> Result<(), ClientError> {
    let routes = [
        (SpendRoute::RunningClient, ClientSpendRoute::RunningClient),
        (SpendRoute::ApiKey, ClientSpendRoute::ApiKey),
        (SpendRoute::Browser, ClientSpendRoute::Browser),
    ];
    let starts = [
        (StartState::Now, ClientStartState::Now),
        (StartState::From, ClientStartState::From),
        (StartState::By, ClientStartState::By),
    ];
    for (route, expected_route) in &routes {
        for (start, expected_start) in &starts {
            let mut source = report(vec![plain(UsageProvider::Claude)]);
            source.spend_priority = vec![priority_row(*route, *start, None)?];
            let row = decode(&source)?.spend_priority.remove(0);
            assert_eq!(&row.route, expected_route);
            assert_eq!(&row.start, expected_start);
            assert_eq!(row.required_pct_per_hour, None);
        }
    }
    match SpendRoute::Browser {
        SpendRoute::RunningClient | SpendRoute::ApiKey | SpendRoute::Browser => {}
    }
    match StartState::By {
        StartState::Now | StartState::From | StartState::By => {}
    }
    Ok(())
}

#[test]
fn spend_priority_summary_and_account_fields_survive_a_round_trip() -> Result<(), ClientError> {
    let mut source = report(vec![plain(UsageProvider::Claude)]);
    let account_id = Uuid::from_u128(7);
    source.spend_priority = vec![priority_row(
        SpendRoute::RunningClient,
        StartState::By,
        Some(3.333),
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
    assert_eq!(row.start, ClientStartState::By);
    assert_eq!(row.start_by.get(), 4_000);
    assert_eq!(row.available_at.get(), 3_000);
    assert_eq!(row.required_pct_per_hour, Some(3.33));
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
    assert_eq!(decoded.fetched_at.map(UnixSeconds::get), Some(1_000));
    assert_eq!(decoded.expires_at.map(UnixSeconds::get), Some(1_600));
    assert!(!decoded.stale);
    Ok(())
}

fn export_details_bytes(
    accounts: Vec<(
        jackin_usage::accounts::ConnectedAccount,
        Option<serde_json::Value>,
    )>,
) -> Result<Vec<u8>, ClientError> {
    let settings = DashboardSettings::default();
    let now = timestamp_by_inference(2_000)?;
    let exported: Vec<_> = accounts
        .into_iter()
        .enumerate()
        .map(|(index, (acc, usage))| {
            details_account((acc, Some(1_000), usage), index, &settings, None, now)
        })
        .collect();
    serde_json::to_vec(&serde_json::json!({
        "schema": EXPORT_SCHEMA,
        "generated_at": 2_000,
        "accounts": exported,
    }))
    .map_err(|e| ClientError::Internal {
        detail: e.to_string(),
    })
}

fn connected(provider: UsageProvider, label: &str) -> jackin_usage::accounts::ConnectedAccount {
    jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(match provider {
            UsageProvider::Grok => 11,
            UsageProvider::OpenRouter => 12,
            _ => 13,
        }),
        provider,
        email: None,
        email_source: None,
        label: label.to_owned(),
        position: 0,
        preferences: AccountPreferences::default(),
        acquisition: AcquisitionMode::PolledApi,
    }
}

fn find_details(
    details: &[AccountDetails],
    provider: UsageProvider,
) -> Result<&AccountDetails, ClientError> {
    let target = match provider {
        UsageProvider::Grok => Uuid::from_u128(11),
        UsageProvider::OpenRouter => Uuid::from_u128(12),
        _ => Uuid::from_u128(13),
    };
    details
        .iter()
        .find(|d| d.account.as_uuid() == target)
        .ok_or_else(|| ClientError::Internal {
            detail: "missing details account".into(),
        })
}

#[test]
fn details_account_round_trips_notice_cap_activity_and_key_type() -> Result<(), ClientError> {
    let grok_raw = serde_json::json!({
        "plan": "SuperGrok Heavy",
        "notice": "Team accounts have no personal quota",
        "extraUsageCap": { "limit": 75.5, "unit": "usd" },
        "resources": {}
    });
    let openrouter_raw = serde_json::json!({
        "plan": "Pay-as-you-go",
        "key_type": "management",
        "activity": {
            "expected_days": 30,
            "observed_days": 14,
            "as_of": "2026-12-10",
            "days": {
                "2026-12-10": {
                    "observedDays": 1,
                    "expectedDays": 1,
                    "totals": { "tokens": 900, "reasoningTokens": 150, "usageValue": 40, "spend": "1.25" },
                    "byModel": { "openai/gpt-5": { "tokens": 900, "reasoningTokens": 150, "usageValue": 40, "spend": "1.25" } }
                }
            },
            "yesterday": {
                "observedDays": 1,
                "expectedDays": 1,
                "totals": { "tokens": 450, "reasoningTokens": 50, "spend": "0.50" },
                "by_model": { "anthropic/claude": { "tokens": 450, "reasoningTokens": 50 } }
            },
            "prior30Days": { "tokens": 12_000, "reasoningTokens": 600, "usageValue": 95, "spend": "19.75" }
        },
        "resources": {}
    });
    let claude_raw = serde_json::json!({
        "extraUsageCap": { "limit": 100, "unit": "usd" },
        "key_type": "standard",
        "resources": {}
    });
    let bytes = export_details_bytes(vec![
        (connected(UsageProvider::Grok, "grok"), Some(grok_raw)),
        (
            connected(UsageProvider::OpenRouter, "router"),
            Some(openrouter_raw),
        ),
        (connected(UsageProvider::Claude, "claude"), Some(claude_raw)),
    ])?;
    let decoded = decode_details(&bytes)?;

    let grok = find_details(&decoded, UsageProvider::Grok)?;
    assert_eq!(
        grok.notice.as_deref(),
        Some("Team accounts have no personal quota")
    );
    let cap = grok
        .extra_usage_cap
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing extra_usage_cap".into(),
        })?;
    assert_eq!(cap.limit.to_bits(), 75.5_f64.to_bits());
    assert_eq!(cap.unit, "usd");
    assert_eq!(grok.activity, None);
    assert_eq!(grok.key_type, None);

    let router = find_details(&decoded, UsageProvider::OpenRouter)?;
    assert_eq!(router.key_type, Some(KeyType::Management));
    let activity = router
        .activity
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing activity".into(),
        })?;
    assert_eq!(activity.expected_days, Some(30));
    assert_eq!(activity.observed_days, Some(14));
    assert_eq!(activity.as_of.as_deref(), Some("2026-12-10"));
    let day = activity
        .days
        .get("2026-12-10")
        .ok_or_else(|| ClientError::Internal {
            detail: "missing activity day".into(),
        })?;
    assert!(day.by_model.contains_key("openai/gpt-5"));
    assert_eq!(
        day.totals
            .values
            .get("spend")
            .and_then(|n| n.exact.as_deref()),
        Some("1.25")
    );
    let yesterday = activity
        .yesterday
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing yesterday".into(),
        })?;
    assert_eq!(
        yesterday
            .totals
            .values
            .get("tokens")
            .map(|n| n.value.to_bits()),
        Some(450.0_f64.to_bits())
    );
    let prior = activity
        .prior_30_days
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing prior_30_days".into(),
        })?;
    assert_eq!(
        prior.values.get("tokens").map(|n| n.value.to_bits()),
        Some(12_000.0_f64.to_bits())
    );
    assert_eq!(
        prior
            .values
            .get("reasoningTokens")
            .map(|n| n.value.to_bits()),
        Some(600.0_f64.to_bits())
    );
    assert_eq!(
        prior.values.get("usageValue").map(|n| n.value.to_bits()),
        Some(95.0_f64.to_bits())
    );
    assert_eq!(
        prior.values.get("spend").and_then(|n| n.exact.as_deref()),
        Some("19.75")
    );
    assert!(
        router
            .lines
            .iter()
            .any(|line| line.starts_with("Activity · 2026-12-10 · "))
    );

    let claude = find_details(&decoded, UsageProvider::Claude)?;
    assert_eq!(claude.key_type, Some(KeyType::Standard));
    assert_eq!(
        claude.extra_usage_cap.as_ref().map(|c| c.limit.to_bits()),
        Some(100.0_f64.to_bits())
    );
    Ok(())
}

#[test]
fn details_account_absence_and_exporter_sanitization_round_trip() -> Result<(), ClientError> {
    let invalid_activity = serde_json::json!({
        "activity": {
            "as_of": "2026-02-30",
            "days": {
                "not-a-day": { "totals": { "tokens": 1 } },
                "2026-12-10": { "totals": { "tokens": 5 } }
            }
        },
        "resources": {}
    });
    let bytes = export_details_bytes(vec![
        (connected(UsageProvider::Grok, "none"), None),
        (
            connected(UsageProvider::OpenRouter, "empty"),
            Some(serde_json::json!({ "resources": {} })),
        ),
        (
            connected(UsageProvider::Claude, "clean"),
            Some(invalid_activity),
        ),
    ])?;
    let decoded = decode_details(&bytes)?;

    let none_acc = find_details(&decoded, UsageProvider::Grok)?;
    assert_eq!(none_acc.notice, None);
    assert_eq!(none_acc.extra_usage_cap, None);
    assert_eq!(none_acc.activity, None);
    assert_eq!(none_acc.key_type, None);

    let empty_acc = find_details(&decoded, UsageProvider::OpenRouter)?;
    assert_eq!(empty_acc.notice, None);
    assert_eq!(empty_acc.extra_usage_cap, None);
    assert_eq!(empty_acc.activity, None);
    assert_eq!(empty_acc.key_type, None);

    let clean_acc = find_details(&decoded, UsageProvider::Claude)?;
    let activity = clean_acc
        .activity
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing activity".into(),
        })?;
    assert_eq!(activity.as_of, None);
    assert!(!activity.days.contains_key("not-a-day"));
    assert!(activity.days.contains_key("2026-12-10"));
    Ok(())
}

#[test]
fn exporter_email_round_trip_and_invalid_wire_emails_fail_cleanly() -> Result<(), ClientError> {
    let mut with_email = plain(UsageProvider::Claude);
    with_email.account.email = Some("USER1@EXAMPLE.COM".into());
    with_email.account.email_source = Some(jackin_usage::accounts::EmailSource::Provider);
    with_email.account.label = "Work".into();
    let decoded_account = only_account(report(vec![with_email]))?;
    assert_eq!(decoded_account.email.as_deref(), Some("user1@example.com"));
    assert_eq!(
        decoded_account.email_source,
        Some(jackin_usage_client::EmailSource::Provider)
    );
    assert_eq!(decoded_account.label, "Work");
    assert_eq!(decoded_account.display_name(), "user1@example.com · Work");

    for invalid_email in ["", "not-an-email", "a b@example.com", "a@b@example.com"] {
        let mut bad = plain(UsageProvider::Grok);
        bad.account.email = Some(invalid_email.into());
        bad.account.email_source = Some(jackin_usage::accounts::EmailSource::User);
        let bytes = serde_json::to_vec(&report(vec![bad])).map_err(|e| ClientError::Internal {
            detail: e.to_string(),
        })?;
        assert!(
            matches!(
                decode_snapshot(&bytes),
                Err(ClientError::InvalidDocument { .. })
            ),
            "expected InvalidDocument for {invalid_email:?}"
        );
    }

    let mut orphan_source = plain(UsageProvider::Grok);
    orphan_source.account.email = None;
    orphan_source.account.email_source = Some(jackin_usage::accounts::EmailSource::User);
    let bytes =
        serde_json::to_vec(&report(vec![orphan_source])).map_err(|e| ClientError::Internal {
            detail: e.to_string(),
        })?;
    assert!(matches!(
        decode_snapshot(&bytes),
        Err(ClientError::InvalidDocument { .. })
    ));
    Ok(())
}

#[test]
fn snapshot_account_round_trips_and_omits_extra_usage_cap() -> Result<(), ClientError> {
    use jackin_usage::export::export_account;

    let grok = connected(UsageProvider::Grok, "grok-cap");
    let absent = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(21),
        ..connected(UsageProvider::Grok, "grok-absent")
    };
    let negative = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(22),
        ..connected(UsageProvider::Grok, "grok-negative")
    };

    let with_cap_raw = serde_json::json!({
        "plan": "SuperGrok Heavy",
        "extraUsageCap": { "limit": 75.5, "unit": "usd" },
        "resources": {}
    });
    let absent_raw = serde_json::json!({
        "plan": "SuperGrok",
        "resources": {}
    });
    let negative_raw = serde_json::json!({
        "plan": "SuperGrok",
        "extraUsageCap": { "limit": -5.0, "unit": "usd" },
        "resources": {}
    });

    let exported = vec![
        export_account(
            &grok,
            Some(1_000),
            Some(&with_cap_raw),
            LastOutcome::Ok,
            2_000,
        ),
        export_account(
            &absent,
            Some(1_000),
            Some(&absent_raw),
            LastOutcome::Ok,
            2_000,
        ),
        export_account(
            &negative,
            Some(1_000),
            Some(&negative_raw),
            LastOutcome::Ok,
            2_000,
        ),
    ];
    let decoded = decode(&report(exported))?;
    assert_eq!(decoded.accounts.len(), 3);

    let cap = decoded.accounts[0]
        .usage
        .as_ref()
        .and_then(|u| u.extra_usage_cap.as_ref())
        .ok_or_else(|| ClientError::Internal {
            detail: "missing snapshot extra_usage_cap".into(),
        })?;
    assert_eq!(cap.limit.to_bits(), 75.5_f64.to_bits());
    assert_eq!(cap.unit, "usd");

    assert_eq!(
        decoded.accounts[1]
            .usage
            .as_ref()
            .and_then(|u| u.extra_usage_cap.as_ref()),
        None
    );
    assert_eq!(
        decoded.accounts[2]
            .usage
            .as_ref()
            .and_then(|u| u.extra_usage_cap.as_ref()),
        None
    );
    Ok(())
}

#[test]
fn snapshot_account_round_trips_and_omits_key_type() -> Result<(), ClientError> {
    use jackin_usage::export::export_account;

    let management = connected(UsageProvider::OpenRouter, "router-management");
    let standard = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(31),
        ..connected(UsageProvider::OpenRouter, "router-standard")
    };
    let absent = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(32),
        ..connected(UsageProvider::OpenRouter, "router-absent")
    };
    let unlisted = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(33),
        ..connected(UsageProvider::OpenRouter, "router-unlisted")
    };

    let management_raw = serde_json::json!({
        "plan": "Pay-as-you-go",
        "key_type": "management",
        "resources": {}
    });
    let standard_raw = serde_json::json!({
        "plan": "Pay-as-you-go",
        "key_type": "standard",
        "resources": {}
    });
    let absent_raw = serde_json::json!({
        "plan": "Pay-as-you-go",
        "resources": {}
    });
    let unlisted_raw = serde_json::json!({
        "plan": "Pay-as-you-go",
        "key_type": "enterprise",
        "resources": {}
    });

    let exported = vec![
        export_account(
            &management,
            Some(1_000),
            Some(&management_raw),
            LastOutcome::Ok,
            2_000,
        ),
        export_account(
            &standard,
            Some(1_000),
            Some(&standard_raw),
            LastOutcome::Ok,
            2_000,
        ),
        export_account(
            &absent,
            Some(1_000),
            Some(&absent_raw),
            LastOutcome::Ok,
            2_000,
        ),
        export_account(
            &unlisted,
            Some(1_000),
            Some(&unlisted_raw),
            LastOutcome::Ok,
            2_000,
        ),
    ];
    let decoded = decode(&report(exported))?;
    assert_eq!(decoded.accounts.len(), 4);

    let key_type_of = |index: usize| {
        decoded.accounts[index]
            .usage
            .as_ref()
            .and_then(|u| u.key_type.clone())
    };
    assert_eq!(key_type_of(0), Some(KeyType::Management));
    assert_eq!(key_type_of(1), Some(KeyType::Standard));
    assert_eq!(key_type_of(2), None);
    assert_eq!(key_type_of(3), None);
    Ok(())
}

#[test]
fn snapshot_account_round_trips_notice_accounts_with_ok_outcome_and_keeps_limitation_failures()
-> Result<(), ClientError> {
    use jackin_usage::accounts::RefreshFailure;
    use jackin_usage::export::export_account;

    let grok = connected(UsageProvider::Grok, "grok-team");
    let muse = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(31),
        ..connected(UsageProvider::Muse, "muse-free")
    };
    let opencode = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(32),
        ..connected(UsageProvider::OpenCode, "opencode-free")
    };
    let zai = jackin_usage::accounts::ConnectedAccount {
        id: Uuid::from_u128(33),
        ..connected(UsageProvider::Zai, "zai-free")
    };

    let grok_raw = serde_json::json!({
        "plan": "SuperGrok",
        "notice": "Grok team accounts have no personal quota.",
        "resources": {}
    });
    let muse_raw = serde_json::json!({
        "notice": "No Muse Code subscription on this account.",
        "resources": {}
    });
    let opencode_raw = serde_json::json!({
        "notice": "No OpenCode Go subscription on this account.",
        "resources": {}
    });
    let zai_failure = RefreshFailure {
        kind: ExportFailureKind::Limitation,
        message: "no active GLM Coding Plan".into(),
        retry_at: 5_600,
        failures: 1,
        failed_at: Some(2_000),
    };

    let exported = vec![
        export_account(
            &grok,
            Some(1_800),
            Some(&grok_raw),
            LastOutcome::from_failure(None, None),
            2_000,
        ),
        export_account(
            &muse,
            Some(1_800),
            Some(&muse_raw),
            LastOutcome::from_failure(None, None),
            2_000,
        ),
        export_account(
            &opencode,
            Some(1_800),
            Some(&opencode_raw),
            LastOutcome::from_failure(None, None),
            2_000,
        ),
        export_account(
            &zai,
            None,
            None,
            LastOutcome::from_failure(Some(&zai_failure), None),
            2_000,
        ),
    ];
    let decoded = decode(&report(exported))?;
    assert_eq!(decoded.accounts.len(), 4);

    assert_eq!(decoded.accounts[0].outcome, Outcome::Ok);
    assert!(!decoded.accounts[0].stale);
    assert_eq!(
        decoded.accounts[0]
            .usage
            .as_ref()
            .and_then(|u| u.plan.as_deref()),
        Some("SuperGrok")
    );
    assert_eq!(
        decoded.accounts[0]
            .usage
            .as_ref()
            .and_then(|u| u.notice.as_deref()),
        Some("Grok team accounts have no personal quota.")
    );

    assert_eq!(decoded.accounts[1].outcome, Outcome::Ok);
    assert_eq!(
        decoded.accounts[1]
            .usage
            .as_ref()
            .and_then(|u| u.notice.as_deref()),
        Some("No Muse Code subscription on this account.")
    );

    assert_eq!(decoded.accounts[2].outcome, Outcome::Ok);
    assert_eq!(
        decoded.accounts[2]
            .usage
            .as_ref()
            .and_then(|u| u.notice.as_deref()),
        Some("No OpenCode Go subscription on this account.")
    );

    match &decoded.accounts[3].outcome {
        Outcome::Failed {
            kind: FailureKind::Limitation,
            message,
            retry_at,
            recovery: Recovery::RetryOrWait,
        } => {
            assert_eq!(message, "no active GLM Coding Plan");
            assert_eq!(retry_at.map(UnixSeconds::get), Some(5_600));
        }
        other => {
            return Err(ClientError::Internal {
                detail: format!("unexpected zai outcome: {other:?}"),
            });
        }
    }
    assert!(decoded.accounts[3].usage.is_none());
    Ok(())
}

fn hinted_report() -> Result<UsageExportReport, ClientError> {
    let mut reset = plain(UsageProvider::Claude);
    reset.observed_resets = vec![
        ObservedReset {
            window: "weekly".into(),
            name: "Weekly".into(),
            cause: ResetCause::Provider,
            before: WindowPoint {
                at: 1_000,
                used_bp: 9_390,
                ends_at: Some(9_000),
            },
            after: WindowPoint {
                at: 1_500,
                used_bp: 200,
                ends_at: Some(9_100),
            },
        }
        .into(),
    ];
    let mut row = priority_row(SpendRoute::RunningClient, StartState::Now, None)?;
    row.expected_reset = Some(ExpectedMarkExport {
        id: "3f9a1c2e".into(),
        kind: "refill",
        form: "between",
        at: 7_000,
        until: Some(8_000),
        provider_resets_at: Some(9_000),
    });
    let mut source = report(vec![reset]);
    source.spend_priority = vec![row];
    source.expected_resets = vec![ExpectedResetExport {
        id: "3f9a1c2e".into(),
        provider: UsageProvider::Claude.as_str().to_owned(),
        accounts: vec!["drift".into()],
        kind: "unknown",
        form: "between",
        at: 7_000,
        until: Some(8_000),
        status: HintStatus::Unconfirmed.as_str(),
        note: Some("tomorrow".into()),
        url: Some("https://status.example.com/1".into()),
        created_at: 6_000,
        zone: Some("America/Los_Angeles".into()),
    }];
    Ok(source)
}

#[test]
fn expected_and_observed_resets_decode_with_every_value() -> Result<(), ClientError> {
    let snapshot = decode(&hinted_report()?)?;
    let time = ClientHintTime {
        form: HintForm::Between,
        at: UnixSeconds::new(7_000),
        until: Some(UnixSeconds::new(8_000)),
    };
    assert_eq!(
        snapshot.accounts[0].observed_resets,
        [ClientObservedReset {
            window: "weekly".into(),
            name: "Weekly".into(),
            cause: ClientResetCause::Provider,
            from: UnixSeconds::new(1_000),
            until: UnixSeconds::new(1_500),
            used_percent_before: 94,
            used_percent_after: 2,
            returned_percent: 92,
            resets_at: Some(UnixSeconds::new(9_100)),
        }]
    );
    assert_eq!(
        snapshot.expected_resets,
        [ClientExpectedReset {
            id: "3f9a1c2e".into(),
            provider: ProviderId::parse("claude")?,
            accounts: vec!["drift".into()],
            kind: ClientHintKind::NotStated,
            time: time.clone(),
            status: ClientHintStatus::Unconfirmed,
            note: Some("tomorrow".into()),
            url: Some("https://status.example.com/1".into()),
            created_at: UnixSeconds::new(6_000),
            zone: Some("America/Los_Angeles".into()),
        }]
    );
    assert_eq!(
        snapshot.spend_priority[0].expected_reset,
        Some(ClientExpectedMark {
            hint: "3f9a1c2e".into(),
            kind: ClientHintKind::Refill,
            time,
            provider_resets_at: Some(UnixSeconds::new(9_000)),
        })
    );
    Ok(())
}

#[test]
fn every_word_about_a_reset_has_a_known_variant() {
    for (cause, expected) in [
        (ResetCause::Provider, ClientResetCause::Provider),
        (ResetCause::Unknown, ClientResetCause::NotKnown),
    ] {
        assert_eq!(serde_json::json!(cause), expected.as_str());
    }
    for (status, expected) in [
        (HintStatus::Active, ClientHintStatus::Active),
        (HintStatus::Unconfirmed, ClientHintStatus::Unconfirmed),
        (HintStatus::Landed, ClientHintStatus::Landed),
    ] {
        assert_eq!(status.as_str(), expected.as_str());
    }
    for (kind, word) in [
        (ClientHintKind::Refill, "refill"),
        (ClientHintKind::Credit, "credit"),
        (ClientHintKind::NotStated, "unknown"),
    ] {
        assert_eq!(kind.as_str(), word);
    }
}

#[test]
fn a_later_word_about_a_reset_is_kept_as_unknown() -> Result<(), ClientError> {
    let mut later = serde_json::json!(hinted_report()?);
    later["accounts"][0]["observed_resets"][0]["cause"] = "later".into();
    later["expected_resets"][0]["status"] = "later".into();
    let snapshot = decode_snapshot(later.to_string().as_bytes())?;
    assert_eq!(
        snapshot.accounts[0].observed_resets[0].cause,
        ClientResetCause::Unknown("later".into())
    );
    assert_eq!(
        snapshot.expected_resets[0].status,
        ClientHintStatus::Unknown("later".into())
    );
    Ok(())
}

#[test]
fn claude_subscription_credit_and_balance_advice_round_trip() -> Result<(), ClientError> {
    let account = connected(UsageProvider::Claude, "example");
    let snapshot = serde_json::json!({
        "plan":"Ultra · Individual org",
        "prepaidReadAt": 2_000,
        "resources":{
            "prepaidCredits":{"kind":"balance","unit":"usd","exponent":2,"available":2500,
                "expires_at": 345_600,
                "subscription_api_credit":{"remaining_minor":2500,"expires_at":345_600}},
            "prepaidCredits/other":{"kind":"balance","unit":"usd","exponent":2,"available":1000,
                "expires_at": 5_000, "captured_at": 170_000},
            "prepaidCredits/uncertain":{"kind":"balance","unit":"usd","exponent":2,"available":500,
                "expires_at": 260_000, "amount_at_risk_verified":false}
        }
    });
    let exported = jackin_usage::export::export_account(
        &account,
        Some(172_800),
        Some(&snapshot),
        LastOutcome::Ok,
        172_800,
    );
    let public = exported
        .usage
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing exported usage".into(),
        })?;
    assert_eq!(
        public["resources"]["prepaidCredits/uncertain"]["amount_at_risk_verified"],
        false
    );
    let usage =
        only_account(report(vec![exported]))?
            .usage
            .ok_or_else(|| ClientError::Internal {
                detail: "missing Claude usage".into(),
            })?;
    let credit = usage
        .subscription_api_credit
        .ok_or_else(|| ClientError::Internal {
            detail: "missing subscription credit".into(),
        })?;
    assert_eq!(credit.linked, Some(true));
    assert_eq!(credit.monthly_usd, Some(200));
    assert_eq!(credit.remaining_usd, Some(25.0));
    assert_eq!(credit.expires_at.map(UnixSeconds::get), Some(345_600));
    assert_eq!(credit.fetched_at.map(UnixSeconds::get), Some(2_000));
    assert!(credit.guidance.is_none());
    let balance = |key: &str| {
        usage
            .resources
            .iter()
            .find_map(|resource| match &resource.reading {
                jackin_usage_client::Reading::Balance(balance) if resource.key == key => {
                    Some(balance)
                }
                _ => None,
            })
            .ok_or_else(|| ClientError::Internal {
                detail: format!("missing {key}"),
            })
    };
    let subscription = usage
        .credit_balances
        .iter()
        .find_map(|reading| match reading {
            jackin_usage_client::Reading::Balance(balance)
                if balance.label.as_deref() == Some("Subscription API credits") =>
            {
                Some(balance)
            }
            _ => None,
        })
        .ok_or_else(|| ClientError::Internal {
            detail: "missing subscription credit balance".into(),
        })?;
    assert_eq!(subscription.needs_attention, Some(true));
    assert_eq!(subscription.per_day, Some(12.5));
    assert_eq!(subscription.age_seconds, Some(170_800));
    assert!(
        subscription
            .renew_command
            .as_deref()
            .is_some_and(|cmd| cmd.starts_with("jackin "))
    );
    assert_eq!(subscription.lost, None);
    assert_eq!(
        balance("prepaidCredits/uncertain")?.amount_at_risk_verified,
        Some(false)
    );
    assert_eq!(balance("prepaidCredits/uncertain")?.per_day, None);
    assert_eq!(
        balance("prepaidCredits/other")?.amount_at_risk_verified,
        None
    );
    assert_eq!(balance("prepaidCredits/other")?.lost, Some(true));
    assert_eq!(balance("prepaidCredits/other")?.age_seconds, None);

    let mut ambiguous = snapshot;
    ambiguous["resources"]["prepaidCredits/other"]["subscription_api_credit"] =
        serde_json::json!({"remaining_minor":1000,"expires_at":5000});
    let exported = jackin_usage::export::export_account(
        &account,
        Some(172_800),
        Some(&ambiguous),
        LastOutcome::Ok,
        172_800,
    );
    let credit = only_account(report(vec![exported]))?
        .usage
        .and_then(|usage| usage.subscription_api_credit)
        .ok_or_else(|| ClientError::Internal {
            detail: "missing ambiguous credit".into(),
        })?;
    assert_eq!(credit.linked, None);
    assert_eq!(credit.remaining_usd, None);
    assert_eq!(credit.expires_at, None);
    assert_eq!(
        credit.guidance.as_deref(),
        Some("not known, look at claude.ai Settings > Billing")
    );
    Ok(())
}

#[test]
fn credit_wallet_expiry_parts_and_expired_credits_round_trip() -> Result<(), ClientError> {
    use jackin_usage::export::export_account;

    let account = connected(UsageProvider::Claude, "claude-credit");
    let snapshot = serde_json::json!({
        "prepaidPrimary": "11111111-1111-4111-8111-111111111111",
        "resources": {
            "prepaidCredits": {
                "kind": "balance",
                "unit": "usd",
                "exponent": 2,
                "available": 1000,
                "amount_at_risk_verified": false,
                "known_dates": [1_500, 2_500],
                "expires_at": 1_500
            },
            "prepaidCredits/22222222-2222-4222-8222-222222222222": {
                "kind": "balance",
                "unit": "usd",
                "exponent": 2,
                "available": 1000,
                "credit_parts": [{"available": 1000, "expires_at": 2_500}],
                "expires_at": 2_500
            },
            "prepaidCredits/33333333-3333-4333-8333-333333333333": {
                "kind": "balance",
                "unit": "usd",
                "exponent": 2,
                "available": 500,
                "credit_parts": [{"available": 500, "expires_at": 1_500}],
                "expires_at": 1_500
            }
        }
    });
    let exported = export_account(
        &account,
        Some(1_000),
        Some(&snapshot),
        LastOutcome::Ok,
        2_000,
    );
    let public = exported
        .usage
        .as_ref()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing exported usage".into(),
        })?;
    assert_eq!(
        public["resources"]["prepaidCredits"]["next_expires_at"],
        2_500
    );
    let credit_parts = public["credit_balances"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|reading| reading.get("parts").and_then(serde_json::Value::as_array))
        .collect::<Vec<_>>();
    assert_eq!(credit_parts.len(), 1);
    assert_eq!(credit_parts[0].len(), 1);
    assert_eq!(credit_parts[0][0]["available"].as_f64(), Some(1_000.0));
    assert_eq!(credit_parts[0][0]["expires_at"].as_i64(), Some(2_500));
    let expired = public["expired_credits"]
        .as_array()
        .ok_or_else(|| ClientError::Internal {
            detail: "missing expired credits".into(),
        })?;
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0]["lost"], true);
    assert_eq!(expired[0]["available"].as_f64(), Some(500.0));
    assert_eq!(expired[0]["expires_at"].as_i64(), Some(1_500));

    let usage =
        only_account(report(vec![exported]))?
            .usage
            .ok_or_else(|| ClientError::Internal {
                detail: "missing Claude usage".into(),
            })?;
    let primary = usage
        .resources
        .iter()
        .find_map(|resource| match &resource.reading {
            jackin_usage_client::Reading::Balance(balance) if resource.key == "prepaidCredits" => {
                Some(balance)
            }
            _ => None,
        })
        .ok_or_else(|| ClientError::Internal {
            detail: "missing primary balance".into(),
        })?;
    assert_eq!(primary.expires_at, vec![UnixSeconds::new(1_500)]);
    assert_eq!(primary.next_expires_at, Some(UnixSeconds::new(2_500)));
    let parts = usage
        .credit_balances
        .iter()
        .find_map(|reading| match reading {
            jackin_usage_client::Reading::Balance(balance) if !balance.parts.is_empty() => {
                Some(balance)
            }
            _ => None,
        })
        .ok_or_else(|| ClientError::Internal {
            detail: "missing balance parts".into(),
        })?;
    assert_eq!(
        parts.parts,
        vec![CreditPart {
            available: Some(Number {
                value: 1_000.0,
                exact: None,
            }),
            expires_at: UnixSeconds::new(2_500),
        }]
    );
    assert_eq!(usage.expired_credits.len(), 1);
    match &usage.expired_credits[0] {
        jackin_usage_client::Reading::Balance(balance) => {
            assert_eq!(balance.lost, Some(true));
            assert_eq!(balance.expires_at, vec![UnixSeconds::new(1_500)]);
            assert_eq!(
                balance.available.as_ref().map(|number| number.value),
                Some(500.0)
            );
        }
        other => {
            return Err(ClientError::Internal {
                detail: format!("expired credit is not a balance: {other:?}"),
            });
        }
    }
    Ok(())
}
