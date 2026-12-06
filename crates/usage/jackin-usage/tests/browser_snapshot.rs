// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::path::Path;
use std::sync::Arc;

use jackin_core::{Secret, SecretBytes, Timestamp};
use jackin_testkit::{FakeClock, MemoryVault};
use jackin_usage::ProviderEndpoints;
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, FailureKind, UsageProvider,
};
use jackin_usage::onboarding::OwnedLogin;
use jackin_usage::view::{self, Attention, Note, Reading, Unit, ViewFilter};
use serde_json::json;
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn registry(path: &Path) -> Result<AccountRegistry> {
    Ok(AccountRegistry::with_vault(path, MemoryVault::shared())?)
}

fn login(path: &Path) -> OwnedLogin {
    let clock = Arc::new(FakeClock::new());
    clock.advance(std::time::Duration::from_secs(
        u64::try_from(NOW - 1_767_225_600).unwrap_or_default(),
    ));
    OwnedLogin::new(
        path.to_path_buf(),
        ProviderEndpoints::real(),
        clock,
        MemoryVault::shared(),
    )
}

fn openai_payload(captured_at: i64, expires_at: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "source": "browser-snapshot",
        "identity": "org-fixture",
        "captured_at": captured_at,
        "balance": {"available_minor": 20000, "currency": "USD", "expires_at": expires_at, "label": "API credit balance"},
        "offer": {"kind": "data-sharing", "state": "eligible", "detail": "Share inputs and outputs"}
    }))
    .unwrap_or_default()
}

#[test]
fn browser_snapshot_kind_is_gated_to_the_two_new_providers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let mut db = registry(&path)?;
    let write = jackin_core::CriticalWrite::begin();
    let secret = SecretBytes::new(b"fixture".to_vec());
    for provider in UsageProvider::ALL {
        let snapshot = CandidateIdentity::BrowserSnapshot("org-fixture".into());
        let added = db.add(&write, provider, "x", &snapshot, &secret);
        if matches!(
            provider,
            UsageProvider::OpenAiPlatform | UsageProvider::GoogleCloudBilling
        ) {
            assert!(added.is_ok(), "{provider}");
        } else {
            assert!(
                matches!(added, Err(ConnectionError::CredentialKind)),
                "{provider}"
            );
        }
    }
    for kind in [
        CandidateIdentity::OAuth(Some("org-fixture".into())),
        CandidateIdentity::api_key(&Secret::new("sk-fixture".into())),
        CandidateIdentity::BrowserSnapshot(String::new()),
        CandidateIdentity::BrowserSnapshot("  ".into()),
    ] {
        for provider in [
            UsageProvider::OpenAiPlatform,
            UsageProvider::GoogleCloudBilling,
        ] {
            assert!(matches!(
                db.add(&write, provider, "x", &kind, &secret),
                Err(ConnectionError::CredentialKind)
            ));
        }
    }
    assert!(matches!(
        db.add_browser_snapshot_account(UsageProvider::Claude, "x", "org-fixture"),
        Err(ConnectionError::CredentialKind)
    ));
    Ok(())
}

#[test]
fn metadata_only_accounts_store_no_credential_and_render_waiting() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let mut db = registry(&path)?;
    let openai = db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        "Platform billing",
        "org-fixture",
    )?;
    let google = db.add_browser_snapshot_account(
        UsageProvider::GoogleCloudBilling,
        "Cloud billing",
        "billing-fixture",
    )?;
    for id in [openai, google] {
        assert!(db.is_browser_snapshot(id)?);
        assert!(matches!(
            db.credential(id),
            Err(ConnectionError::MissingCredential)
        ));
    }
    assert!(matches!(
        db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "again", "org-fixture"),
        Err(ConnectionError::Duplicate)
    ));
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    assert_eq!(view.account_count(), 2);
    for id in [openai, google] {
        let (_, account) = view.account(id).expect("account renders");
        assert_eq!(account.reading, Reading::Waiting);
        assert!(account.notes.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn openai_snapshot_renders_balance_expiring_and_claimable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::OpenAiPlatform,
            "Platform billing",
            "org-fixture",
        )
        .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + 10 * DAY))
        .await?;
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    assert_eq!(account.reading, Reading::Fresh { at: Timestamp(NOW) });
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, unit: Unit::Money(c), expires_at: Some(at), .. }
        if (*amount - 200.0).abs() < 1e-9 && c.as_str() == "USD" && at.0 == NOW + 10 * DAY
    )));
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Offer {
            state: view::OfferState::Eligible,
            ..
        }
    )));
    assert!(
        view.attention
            .iter()
            .any(|a| matches!(a, Attention::ExpiringBalance { account, .. } if *account == id))
    );
    assert!(
        view.attention
            .iter()
            .any(|a| matches!(a, Attention::Claimable { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn enrolled_offer_and_fifteen_day_expiry_raise_no_attention() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::OpenAiPlatform,
            "Platform billing",
            "org-fixture",
        )
        .await?;
    let mut payload: serde_json::Value =
        serde_json::from_slice(&openai_payload(NOW, NOW + 15 * DAY))?;
    payload["offer"]["state"] = json!("enrolled");
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    assert!(
        !view
            .attention
            .iter()
            .any(|a| matches!(a, Attention::Claimable { .. }))
    );
    assert!(
        !view
            .attention
            .iter()
            .any(|a| matches!(a, Attention::ExpiringBalance { .. }))
    );
    let mut payload: serde_json::Value =
        serde_json::from_slice(&openai_payload(NOW + 1, NOW + 14 * DAY))?;
    payload["offer"]["state"] = json!("enrolled");
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW + 1), 0)?;
    assert!(
        view.attention
            .iter()
            .any(|a| matches!(a, Attention::ExpiringBalance { .. }))
    );
    Ok(())
}

#[tokio::test]
async fn google_snapshot_uses_currency_exponent_and_trial_offer_gate() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::GoogleCloudBilling,
            "Cloud billing",
            "billing-fixture",
        )
        .await?;
    let payload = serde_json::to_vec(&json!({
        "source": "browser-snapshot",
        "identity": "billing-fixture",
        "captured_at": NOW,
        "balance": {"available_minor": 30000, "currency": "SGD", "expires_at": NOW + 30 * DAY, "label": "Welcome credit"},
        "offer": {"kind": "free-trial-upgrade", "state": "eligible"},
        "trial_active": false
    }))?;
    service.import_browser_snapshot(id, &payload).await?;
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, unit: Unit::Money(c), .. }
        if (*amount - 300.0).abs() < 1e-9 && c.as_str() == "SGD"
    )));
    assert!(
        !account
            .notes
            .iter()
            .any(|note| matches!(note, Note::Offer { .. }))
    );
    let mut payload: serde_json::Value = serde_json::from_slice(&payload)?;
    payload["captured_at"] = json!(NOW + 1);
    payload["trial_active"] = json!(true);
    payload["balance"]["currency"] = json!("JPY");
    payload["balance"]["available_minor"] = json!(300);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW + 1), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, unit: Unit::Money(c), .. }
        if (*amount - 300.0).abs() < 1e-9 && c.as_str() == "JPY"
    )));
    assert!(
        account
            .notes
            .iter()
            .any(|note| matches!(note, Note::Offer { .. }))
    );
    payload["captured_at"] = json!(NOW + 2);
    payload["balance"]["currency"] = json!("US");
    let invalid = service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await;
    assert!(
        matches!(
            invalid,
            Err(jackin_usage::onboarding::LoginError::Capture(_))
        ),
        "{invalid:?}"
    );
    let db = registry(&path)?;
    assert_eq!(
        db.failure(id)?.expect("parse failure recorded").kind,
        FailureKind::Parse
    );
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW + 2), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, unit: Unit::Money(c), .. }
        if (*amount - 300.0).abs() < 1e-9 && c.as_str() == "JPY"
    )));
    Ok(())
}

#[tokio::test]
async fn snapshot_ages_to_stale_and_expired_snapshot_keeps_its_amount() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::OpenAiPlatform,
            "Platform billing",
            "org-fixture",
        )
        .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW - 601, NOW - DAY))
        .await?;
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    assert_eq!(
        account.reading,
        Reading::Stale {
            at: Timestamp(NOW - 601)
        }
    );
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, .. } if (*amount - 200.0).abs() < 1e-9
    )));
    assert!(
        !view
            .attention
            .iter()
            .any(|item| matches!(item, Attention::ExpiringBalance { .. })),
        "already-expired balance must not raise EXPIRING"
    );
    Ok(())
}

#[tokio::test]
async fn failed_captures_keep_the_prior_snapshot_and_split_failure_kinds() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::OpenAiPlatform,
            "Platform billing",
            "org-fixture",
        )
        .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + 30 * DAY))
        .await?;
    assert!(
        service
            .import_browser_snapshot(id, b"{not json")
            .await
            .is_err()
    );
    let db = registry(&path)?;
    assert_eq!(
        db.failure(id)?.expect("parse failure recorded").kind,
        FailureKind::Parse
    );
    let (_, fetched_before, _) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("snapshot kept");
    let mut mismatch: serde_json::Value =
        serde_json::from_slice(&openai_payload(NOW + 60, NOW + 30 * DAY))?;
    mismatch["identity"] = json!("org-other");
    assert!(
        service
            .import_browser_snapshot(id, &serde_json::to_vec(&mismatch)?)
            .await
            .is_err()
    );
    let db = registry(&path)?;
    assert_eq!(
        db.failure(id)?.expect("auth failure recorded").kind,
        FailureKind::Authentication
    );
    let (_, fetched_after, payload) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("snapshot kept");
    assert_eq!(fetched_after, fetched_before);
    assert!(payload.is_some());
    Ok(())
}

#[tokio::test]
async fn auto_refresh_skips_browser_snapshot_accounts_without_egress() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::GoogleCloudBilling,
            "Cloud billing",
            "billing-fixture",
        )
        .await?;
    let db = registry(&path)?;
    let account = db
        .list()?
        .into_iter()
        .find(|row| row.id == id)
        .expect("account listed");
    let cancel = CancellationToken::new();
    let manual = service.refresh(&account, &cancel).await;
    assert!(
        matches!(
            manual,
            Err(jackin_usage::onboarding::LoginError::CaptureRequired)
        ),
        "{manual:?}"
    );
    assert!(
        manual
            .as_ref()
            .err()
            .is_some_and(|error| error.to_string().contains("jackin usage capture"))
    );
    service.refresh_if_due(&account, false, &cancel).await?;
    let db = registry(&path)?;
    assert!(db.failure(id)?.is_none());
    let (_, fetched, payload) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("account listed");
    assert_eq!(fetched, None);
    assert!(payload.is_none());
    Ok(())
}

#[tokio::test]
async fn future_captured_at_is_rejected_at_the_skew_boundary_and_prior_is_kept() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::OpenAiPlatform,
            "Platform billing",
            "org-fixture",
        )
        .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + 30 * DAY))
        .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW + 300, NOW + 30 * DAY))
        .await?;
    let db = registry(&path)?;
    let (_, fetched, _) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("snapshot kept");
    assert_eq!(fetched, Some(NOW + 300));
    assert!(
        service
            .import_browser_snapshot(id, &openai_payload(NOW + 301, NOW + 30 * DAY))
            .await
            .is_err()
    );
    let db = registry(&path)?;
    assert_eq!(
        db.failure(id)?.expect("future failure recorded").kind,
        FailureKind::Parse
    );
    let (_, fetched_after, payload) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("snapshot kept");
    assert_eq!(fetched_after, Some(NOW + 300));
    assert!(payload.is_some());
    assert!(
        service
            .import_browser_snapshot(
                id,
                &openai_payload(NOW.saturating_mul(1000), NOW + 30 * DAY)
            )
            .await
            .is_err()
    );
    let db = registry(&path)?;
    let (_, fetched_ms, _) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("snapshot kept");
    assert_eq!(fetched_ms, Some(NOW + 300));
    Ok(())
}

#[tokio::test]
async fn capture_rejects_non_increasing_captured_at_with_clear_parse_error() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::OpenAiPlatform,
            "Platform billing",
            "org-fixture",
        )
        .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + 30 * DAY))
        .await?;
    for stale_at in [NOW, NOW - 1] {
        let err = service
            .import_browser_snapshot(id, &openai_payload(stale_at, NOW + 30 * DAY))
            .await;
        assert!(
            matches!(
                err,
                Err(jackin_usage::onboarding::LoginError::Capture(ref msg))
                    if msg.contains("captured_at")
            ),
            "{err:?}"
        );
        let db = registry(&path)?;
        assert_eq!(
            db.failure(id)?.expect("capture order failure").kind,
            FailureKind::Parse
        );
        let (_, fetched, _) = db
            .snapshots()?
            .into_iter()
            .find(|(row, _, _)| row.id == id)
            .expect("snapshot kept");
        assert_eq!(fetched, Some(NOW));
    }
    service
        .import_browser_snapshot(id, &openai_payload(NOW + 1, NOW + 30 * DAY))
        .await?;
    let db = registry(&path)?;
    let (_, fetched, _) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("snapshot updated");
    assert_eq!(fetched, Some(NOW + 1));
    Ok(())
}

#[derive(Debug)]
struct FailingDeleteVault;

impl jackin_usage::accounts::CredentialVault for FailingDeleteVault {
    fn store(
        &self,
        _slot: uuid::Uuid,
        _secret: &SecretBytes,
    ) -> std::result::Result<(), ConnectionError> {
        Ok(())
    }

    fn load(&self, _slot: uuid::Uuid) -> std::result::Result<SecretBytes, ConnectionError> {
        Err(ConnectionError::MissingCredential)
    }

    fn delete(&self, _slot: uuid::Uuid) -> std::result::Result<(), ConnectionError> {
        Err(ConnectionError::Vault)
    }
}

#[test]
fn metadata_only_removal_does_not_require_credential_deletion() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault: Arc<dyn jackin_usage::accounts::CredentialVault> = Arc::new(FailingDeleteVault);
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let id = db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        "Platform billing",
        "org-fixture",
    )?;
    db.remove(id)?;
    assert!(db.list()?.is_empty());
    let reopened = AccountRegistry::with_vault(&path, vault)?;
    assert!(reopened.list()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn snapshot_failures_recommend_capture_not_reconnect() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = service
        .register_browser_snapshot(
            UsageProvider::OpenAiPlatform,
            "Platform billing",
            "org-fixture",
        )
        .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + 30 * DAY))
        .await?;
    let mut mismatch: serde_json::Value =
        serde_json::from_slice(&openai_payload(NOW + 60, NOW + 30 * DAY))?;
    mismatch["identity"] = json!("org-other");
    assert!(
        service
            .import_browser_snapshot(id, &serde_json::to_vec(&mismatch)?)
            .await
            .is_err()
    );
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    let Reading::Failed {
        reconnect, capture, ..
    } = account.reading
    else {
        panic!("expected failed reading, got {:?}", account.reading);
    };
    assert!(!reconnect);
    assert!(capture);
    let capture_command = format!("jackin usage capture {id}");
    let rendered = view::render::plain(&view::report(
        &view,
        &view::Ctx::new(120),
        view::Report::Usage,
    ));
    assert!(rendered.contains(&capture_command), "{rendered}");
    assert!(!rendered.contains("usage reconnect"), "{rendered}");
    assert!(
        service
            .import_browser_snapshot(id, b"{not json")
            .await
            .is_err()
    );
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    let Reading::Failed {
        reconnect, capture, ..
    } = account.reading
    else {
        panic!("expected failed reading, got {:?}", account.reading);
    };
    assert!(!reconnect);
    assert!(capture);
    Ok(())
}
