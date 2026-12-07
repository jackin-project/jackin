// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;

use jackin_testkit::MemoryVault;
use jackin_usage::accounts::{AccountRegistry, ConnectionError, FailureKind, UsageProvider};
use jackin_usage::antigravity_statusline::antigravity_statusline;
use jackin_usage::state::is_rolled_over;
use jackin_usage::{AcquisitionMode, FreshnessState, RecoveryAction};
use serde_json::json;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_800_000_000;

#[test]
fn account_kind_projects_to_acquisition_mode_and_rejects_unknown_kinds() -> Result<()> {
    assert_eq!(
        AcquisitionMode::from_account_kind("oauth")?,
        AcquisitionMode::PolledApi
    );
    assert_eq!(
        AcquisitionMode::from_account_kind("key")?,
        AcquisitionMode::PolledApi
    );
    assert_eq!(
        AcquisitionMode::from_account_kind("hub")?,
        AcquisitionMode::PolledApi
    );
    assert_eq!(
        AcquisitionMode::from_account_kind("statusline")?,
        AcquisitionMode::PushStatusLine
    );
    assert_eq!(
        AcquisitionMode::from_account_kind("browser-session")?,
        AcquisitionMode::BrowserSession
    );
    assert_eq!(
        AcquisitionMode::from_account_kind("browser-snapshot")?,
        AcquisitionMode::ManualBrowserCapture
    );
    assert_eq!(
        serde_json::to_string(&AcquisitionMode::BrowserSession)?,
        "\"browser_session\""
    );
    assert!(AcquisitionMode::BrowserSession.supports_active_refresh());
    assert_eq!(AcquisitionMode::BrowserSession.skip_reason(), None);
    assert!(matches!(
        AcquisitionMode::from_account_kind("bogus"),
        Err(ConnectionError::Invalid)
    ));

    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.sqlite3");
    let mut db = AccountRegistry::with_vault(&path, MemoryVault::shared())?;
    let id =
        db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Platform", "org-bogus")?;
    assert_eq!(
        db.list()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or("missing")?
            .acquisition,
        AcquisitionMode::ManualBrowserCapture
    );
    drop(db);

    let raw = rusqlite::Connection::open(&path)?;
    raw.execute(
        "UPDATE accounts SET kind='bogus' WHERE id=?1",
        [id.to_string()],
    )?;
    drop(raw);

    let reopened = AccountRegistry::with_vault(&path, MemoryVault::shared())?;
    drop(reopened.list().unwrap_err());
    Ok(())
}

#[test]
fn freshness_ttl_and_past_reset_boundaries_match_acquisition_mode() {
    let empty_snapshot = json!({"resources": {}});
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::PolledApi,
            UsageProvider::Claude,
            None,
            None,
            None,
            NOW,
        ),
        FreshnessState::NeverRead
    );
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::PolledApi,
            UsageProvider::Claude,
            Some(NOW - 599),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Fresh {
            fetched_at: NOW - 599
        }
    );
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::PolledApi,
            UsageProvider::Claude,
            Some(NOW - 600),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Stale {
            fetched_at: NOW - 600
        }
    );
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::PushStatusLine,
            UsageProvider::Antigravity,
            Some(NOW - 599),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Fresh {
            fetched_at: NOW - 599
        }
    );
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::PushStatusLine,
            UsageProvider::Antigravity,
            Some(NOW - 600),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Stale {
            fetched_at: NOW - 600
        }
    );
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::ManualBrowserCapture,
            UsageProvider::OpenAiPlatform,
            Some(NOW - 86_399),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Fresh {
            fetched_at: NOW - 86_399
        }
    );
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::ManualBrowserCapture,
            UsageProvider::OpenAiPlatform,
            Some(NOW - 86_400),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Stale {
            fetched_at: NOW - 86_400
        }
    );

    let past_reset_snapshot = json!({
        "resources": {
            "session": {
                "kind": "quota",
                "unit": "percent",
                "used": 95.0,
                "limit": 100.0,
                "resetsAt": NOW - 10
            },
            "weekly": {
                "kind": "quota",
                "unit": "percent",
                "used": 40.0,
                "limit": 100.0,
                "resetsAt": NOW - 30
            }
        }
    });
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::PolledApi,
            UsageProvider::Claude,
            Some(NOW - 120),
            Some(&past_reset_snapshot),
            None,
            NOW,
        ),
        FreshnessState::PastReset {
            fetched_at: NOW - 120,
            oldest_reset_at: NOW - 30,
        }
    );

    assert!(!is_rolled_over(Some(NOW - 120), Some(0), NOW));
    assert!(!is_rolled_over(Some(NOW - 120), Some(-5), NOW));
    assert!(!is_rolled_over(Some(NOW - 10), Some(NOW - 20), NOW));
    assert!(is_rolled_over(Some(NOW - 120), Some(NOW), NOW));
}

#[test]
fn browser_session_freshness_ttl_is_one_hour() {
    let empty_snapshot = json!({"resources": {}});
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::BrowserSession,
            UsageProvider::OpenAiPlatform,
            Some(NOW - 3599),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Fresh {
            fetched_at: NOW - 3599
        }
    );
    assert_eq!(
        FreshnessState::evaluate(
            AcquisitionMode::BrowserSession,
            UsageProvider::OpenAiPlatform,
            Some(NOW - 3600),
            Some(&empty_snapshot),
            None,
            NOW,
        ),
        FreshnessState::Stale {
            fetched_at: NOW - 3600
        }
    );
}

#[test]
fn recovery_action_maps_by_acquisition_mode_and_failure_kind() {
    assert_eq!(
        AcquisitionMode::PolledApi.recovery_action(FailureKind::Authentication),
        RecoveryAction::Reconnect
    );
    assert_eq!(
        AcquisitionMode::PolledApi.recovery_action(FailureKind::Network),
        RecoveryAction::RetryOrWait
    );
    assert_eq!(
        AcquisitionMode::BrowserSession.recovery_action(FailureKind::Authentication),
        RecoveryAction::Recapture
    );
    assert_eq!(
        AcquisitionMode::BrowserSession.recovery_action(FailureKind::Parse),
        RecoveryAction::Recapture
    );
    for kind in [
        FailureKind::Network,
        FailureKind::Timeout,
        FailureKind::Service,
        FailureKind::RateLimited,
    ] {
        assert_eq!(
            AcquisitionMode::BrowserSession.recovery_action(kind),
            RecoveryAction::RetryOrWait
        );
    }
    assert_eq!(
        AcquisitionMode::ManualBrowserCapture.recovery_action(FailureKind::Parse),
        RecoveryAction::Recapture
    );
    assert_eq!(
        AcquisitionMode::ManualBrowserCapture.recovery_action(FailureKind::Authentication),
        RecoveryAction::Recapture
    );
    assert_eq!(
        AcquisitionMode::ManualBrowserCapture.recovery_action(FailureKind::Service),
        RecoveryAction::RetryOrWait
    );
    assert_eq!(
        AcquisitionMode::PushStatusLine.recovery_action(FailureKind::Authentication),
        RecoveryAction::WaitForStatusLine
    );
}

#[test]
fn antigravity_statusline_treats_epoch_zero_reset_time_as_unset() -> Result<()> {
    let payload = json!({
        "product": "antigravity",
        "email": "tester@example.test",
        "quota": {
            "3p-5h": {
                "remaining_fraction": 1.0,
                "reset_time": "1970-01-01T00:00:00Z"
            }
        }
    });
    let reading =
        antigravity_statusline(&serde_json::to_vec(&payload)?, NOW)?.ok_or("missing reading")?;
    assert!(
        reading.snapshot["resources"]["3p-5h"]
            .get("resets_at")
            .is_none()
    );
    Ok(())
}
