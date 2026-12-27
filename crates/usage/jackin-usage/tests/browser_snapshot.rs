// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use jackin_core::{Secret, SecretBytes, Timestamp};
use jackin_testkit::{FakeClock, MemoryVault};
use jackin_usage::ProviderEndpoints;
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, FailureKind, UsageProvider,
};
use jackin_usage::onboarding::OwnedLogin;
use jackin_usage::onboarding::RefreshTrigger;
use jackin_usage::view::{self, Attention, Note, Unit, ViewFilter};
use jackin_usage::{AcquisitionMode, FreshnessState, LastOutcome, RecoveryAction};
use serde_json::json;
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn registry(path: &Path) -> Result<AccountRegistry> {
    Ok(AccountRegistry::with_vault(path, MemoryVault::shared())?)
}

async fn register_browser_snapshot(
    service: &OwnedLogin,
    provider: UsageProvider,
    label: &str,
    identity: &str,
) -> Result<uuid::Uuid> {
    let label = label.to_owned();
    let identity = identity.to_owned();
    Ok(service
        .with_registry(move |mut db| {
            db.add_browser_snapshot_account(provider, None, &label, &identity)
        })
        .await?)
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

fn seed_claude(path: &Path) -> Result<uuid::Uuid> {
    let mut db = registry(path)?;
    let write = jackin_core::CriticalWrite::begin();
    let secret = SecretBytes::new(b"fixture".to_vec());
    let existing = json!({
        "plan": "Max",
        "prepaidReadAt": 50,
        "resources": {
            "session": {"kind": "consumption", "unit": "percent", "used": 10.0, "limit": 100.0},
            "prepaidCredits": {"kind": "balance", "label": "Prepaid credits", "unit": "usd", "exponent": 2, "available": 500.0},
            "prepaidCredits/00000000-0000-4000-8000-0000000000c3": {"kind": "balance", "label": "Prepaid · Other", "unit": "eur", "exponent": 2, "available": 700.0}
        }
    });
    Ok(db.add_with_snapshot(
        &write,
        UsageProvider::Claude,
        None,
        "Claude",
        &CandidateIdentity::OAuth(Some("11111111-1111-4111-8111-111111111111".into())),
        &secret,
        (100, &existing),
    )?)
}

fn stored(path: &Path, id: uuid::Uuid) -> Result<(Option<i64>, Option<serde_json::Value>)> {
    let db = registry(path)?;
    Ok(db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .map_or((None, None), |(_, fetched, payload)| (fetched, payload)))
}

fn claude_payload(identity: &str, captured_at: i64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "source": "browser-snapshot",
        "identity": identity,
        "captured_at": captured_at,
        "balance": {"available_minor": 12345, "currency": "USD", "expires_at": NOW + 30 * DAY}
    }))
    .unwrap_or_default()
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
fn browser_snapshot_merge_preserves_inconclusive_offers_and_unverified_expiry() {
    let existing = json!({
        "identity": "org-fixture",
        "resources": {
            "platformCredits": {
                "kind": "balance",
                "available": 20000.0,
                "captured_at": NOW - 2 * DAY,
                "credit_parts": [
                    {"available": 12000.0, "expires_at": NOW + 30 * DAY},
                    {"available": 8000.0, "expires_at": NOW + 60 * DAY}
                ],
                "expires_at": NOW + 30 * DAY
            },
            "dataSharing": {"kind": "offer", "state": "enrolled"},
            "freeTrial": {"kind": "offer", "state": "eligible"}
        }
    });
    let incoming = json!({
        "identity": "org-fixture",
        "resources": {
            "platformCredits": {
                "kind": "balance",
                "available": 15000.0,
                "expires_at": null
            },
            "dataSharing": {"kind": "offer", "state": "eligible"}
        }
    });
    let merged = jackin_usage::snapshot::merge_browser_snapshot(
        Some(&existing),
        &incoming,
        NOW,
        false,
        true,
    );
    assert_eq!(
        merged["resources"]["platformCredits"]["expires_at"],
        NOW + 30 * DAY
    );
    assert_eq!(merged["resources"]["dataSharing"]["state"], "enrolled");
    assert_eq!(merged["resources"]["freeTrial"]["state"], "eligible");

    let mut unchanged = incoming.clone();
    unchanged["resources"]["platformCredits"]["available"] = json!(20000.0);
    unchanged["resources"]["platformCredits"]["credit_parts"] = json!([]);
    let unchanged = jackin_usage::snapshot::merge_browser_snapshot(
        Some(&existing),
        &unchanged,
        NOW,
        false,
        false,
    );
    let unchanged = &unchanged["resources"]["platformCredits"];
    assert!(unchanged.get("credit_parts").is_none());
    assert!(unchanged.get("credit_parts_observed_at").is_none());
    assert_eq!(unchanged["expires_at"], NOW + 30 * DAY);
    assert_eq!(unchanged["amount_at_risk_verified"], false);

    let confirmed_none = json!({
        "identity": "org-fixture",
        "resources": {
            "platformCredits": {
                "kind": "balance",
                "available": 15000.0,
                "expires_at": null
            }
        }
    });
    let replaced = jackin_usage::snapshot::merge_browser_snapshot(
        Some(&existing),
        &confirmed_none,
        NOW,
        false,
        false,
    );
    assert!(replaced["resources"].get("dataSharing").is_none());
    assert!(replaced["resources"].get("freeTrial").is_none());

    let top_up = json!({
        "identity": "org-fixture",
        "resources": {
            "platformCredits": {
                "kind": "balance",
                "available": 25000.0,
                "expires_at": null
            }
        }
    });
    let topped_up =
        jackin_usage::snapshot::merge_browser_snapshot(Some(&existing), &top_up, NOW, false, false);
    let topped_up = &topped_up["resources"]["platformCredits"];
    assert_eq!(topped_up["available"], 25000.0);
    assert!(topped_up.get("credit_parts").is_none());
    assert_eq!(topped_up["expires_at"], NOW + 30 * DAY);
    assert_eq!(topped_up["amount_at_risk_verified"], false);
}

#[test]
fn browser_capture_merge_metadata_defaults_safely_when_omitted() -> Result<()> {
    let (_, snapshot) = jackin_usage::snapshot::build_snapshot(
        UsageProvider::OpenAiPlatform,
        "org-fixture",
        &openai_payload(NOW, NOW + 30 * DAY),
        NOW,
        None,
        None,
    )?;
    assert_eq!(snapshot["grants_verified"], false);
    assert_eq!(snapshot["offer_probe"], "inconclusive");
    assert_eq!(snapshot["identity"], "org-fixture");
    Ok(())
}

#[test]
fn browser_snapshot_kind_is_gated_to_the_two_new_providers() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let mut db = registry(&path)?;
    let write = jackin_core::CriticalWrite::begin();
    let secret = SecretBytes::new(b"fixture".to_vec());
    for provider in UsageProvider::ALL {
        let identity = if provider == UsageProvider::GoogleCloudBilling {
            "012345-ABCDEF-678901"
        } else {
            "org-fixture"
        };
        let snapshot = CandidateIdentity::BrowserSnapshot(identity.into());
        let added = db.add(&write, provider, None, "x", &snapshot, &secret);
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
    ] {
        for provider in [
            UsageProvider::OpenAiPlatform,
            UsageProvider::GoogleCloudBilling,
        ] {
            assert!(matches!(
                db.add(&write, provider, None, "x", &kind, &secret),
                Err(ConnectionError::CredentialKind)
            ));
        }
    }
    for identity in ["", "  "] {
        for provider in [
            UsageProvider::OpenAiPlatform,
            UsageProvider::GoogleCloudBilling,
        ] {
            assert!(matches!(
                db.add(
                    &write,
                    provider,
                    None,
                    "x",
                    &CandidateIdentity::BrowserSnapshot(identity.into()),
                    &secret
                ),
                Err(ConnectionError::Invalid)
            ));
        }
    }
    assert!(matches!(
        db.add_browser_snapshot_account(UsageProvider::Claude, None, "x", "org-fixture"),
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
        None,
        "Platform billing",
        "org-fixture",
    )?;
    let google = db.add_browser_snapshot_account(
        UsageProvider::GoogleCloudBilling,
        None,
        "Cloud billing",
        "012345-ABCDEF-678901",
    )?;
    let listed = db.list()?;
    for id in [openai, google] {
        let row = listed
            .iter()
            .find(|account| account.id == id)
            .expect("listed");
        assert_eq!(row.acquisition, AcquisitionMode::BrowserCapture);
        assert!(matches!(
            db.credential(id),
            Err(ConnectionError::MissingCredential)
        ));
    }
    assert!(matches!(
        db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "again",
            "org-fixture",
        ),
        Err(ConnectionError::Duplicate)
    ));
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    assert_eq!(view.account_count(), 2);
    for id in [openai, google] {
        let (_, account) = view.account(id).expect("account renders");
        assert_eq!(account.freshness, FreshnessState::NeverRead);
        assert_eq!(account.outcome, LastOutcome::Ok);
        assert!(account.notes.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn openai_snapshot_renders_balance_expiring_and_claimable() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = register_browser_snapshot(
        &service,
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
    assert_eq!(account.freshness, FreshnessState::Fresh { fetched_at: NOW });
    assert_eq!(account.outcome, LastOutcome::Ok);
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

fn check_wallet(db: &AccountRegistry, now: i64, total: i64) -> Result<serde_json::Value> {
    let (account, fetched, snapshot) = db
        .snapshots()?
        .into_iter()
        .next()
        .ok_or("missing snapshot")?;
    let data = jackin_usage::export::snapshot_account(&account, fetched, snapshot.as_ref(), now);
    let entries = data["usage"]["credit_balances"]
        .as_array()
        .ok_or("missing credits")?;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["available"].as_f64().unwrap_or_default())
            .sum::<f64>(),
        total as f64
    );
    assert_eq!(entries.len(), 1);
    let view = view::build(db, &ViewFilter::default(), Timestamp(now), 0)?;
    let rows = view::balance_rows(&view);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].balance.starts_with(&format!("{} USD", total / 100)));
    Ok(data)
}

#[tokio::test]
async fn incomplete_grant_readings_keep_each_deadline_until_replaced() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let clock = Arc::new(FakeClock::new());
    clock.advance(std::time::Duration::from_secs((NOW - 1_767_225_600) as u64));
    let service = OwnedLogin::new(
        path.clone(),
        ProviderEndpoints::real(),
        Arc::<FakeClock>::clone(&clock),
        MemoryVault::shared(),
    );
    let id = register_browser_snapshot(
        &service,
        UsageProvider::OpenAiPlatform,
        "Platform billing",
        "org-fixture",
    )
    .await?;
    let first = NOW + 3 * DAY;
    let later = NOW + 10 * DAY;
    let mut payload: serde_json::Value = serde_json::from_slice(&openai_payload(NOW - 60, first))?;
    payload["grants_verified"] = json!(true);
    payload["balance"]["credit_parts"] = json!([
        {"available": 5000, "expires_at": first},
        {"available": 15000, "expires_at": later}
    ]);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let db = registry(&path)?;
    let initial = check_wallet(&db, NOW, 20000)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let rows = view::balance_rows(&view);
    assert_eq!(rows[0].parts.len(), 2);
    assert!(rows[0].parts[0].contains("Part · 50 USD"));
    assert!(rows[0].parts[1].contains("Part · 150 USD"));
    for width in [80, 120] {
        let shown = view::render::plain(&view::report(
            &view,
            &view::Ctx::new(width),
            view::Report::Usage,
        ));
        assert!(
            shown.contains("Part · 50 USD") && shown.contains("Part · 150 USD"),
            "{shown}"
        );
    }
    let row = &initial["usage"]["credit_balances"][0];
    assert_eq!(row["expires_at"], first);
    assert_eq!(row["parts"][0]["available"], 5000.0);
    assert_eq!(row["parts"][1]["available"], 15000.0);
    assert_eq!(row["per_day"], 16.67);
    payload["grants_verified"] = json!(false);
    payload["balance"] = json!({"currency":"USD","available_minor":20000});
    payload["captured_at"] = json!(NOW);
    payload["balance"]["available_minor"] = json!(19900);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let rows = view::balance_rows(&view);
    assert_eq!(rows[0].expires_at, Some(Timestamp(first)));
    assert!(!rows[0].amount_at_risk_verified);
    assert!(rows[0].parts.is_empty());
    assert!(rows[0].balance.contains("amount at risk not verified"));
    let partial = check_wallet(&db, NOW, 19900)?;
    assert_eq!(
        partial["usage"]["resources"]["platformCredits"]["amount_at_risk_verified"],
        false
    );
    assert!(
        partial["usage"]["credit_balances"][0]
            .get("parts")
            .is_none()
    );
    let rendered = view::render::plain(&view::report(
        &view,
        &view::Ctx::new(120),
        view::Report::Usage,
    ));
    assert!(rendered.contains("Spend first") && rendered.contains("Needs attention"));
    assert!(!rendered.contains("/day"));
    clock.advance(std::time::Duration::from_secs((3 * DAY + 2) as u64));
    payload["captured_at"] = json!(first + 1);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let expired = check_wallet(&db, first + 1, 19900)?;
    for row in [
        &expired["usage"]["credit_balances"][0],
        &expired["usage"]["resources"]["platformCredits"],
    ] {
        assert_eq!(row["expires_at"], first);
        assert_eq!(row["needs_attention"], true);
        assert_eq!(row["amount_at_risk_verified"], false);
        assert!(row.get("lost").is_none() && row.get("per_day").is_none());
    }
    let view = view::build(&db, &ViewFilter::default(), Timestamp(first), 0)?;
    assert_eq!(
        view.attention
            .iter()
            .filter(|item| matches!(item, Attention::ExpiringBalance { .. }))
            .count(),
        1
    );
    payload["captured_at"] = json!(first + 2);
    payload["grants_verified"] = json!(true);
    payload["balance"]["credit_parts"] = json!([
        {"available": 9900, "expires_at": later},
        {"available": 10000, "expires_at": later}
    ]);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let replaced = check_wallet(&db, first + 2, 19900)?;
    let row = &replaced["usage"]["credit_balances"][0];
    assert_eq!(row["expires_at"], later);
    assert_eq!(
        row["parts"],
        json!([{"available":19900.0,"expires_at":later}])
    );
    assert_eq!(row["per_day"], 28.43);
    payload["captured_at"] = json!(first + 3);
    payload["balance"]["credit_parts"] = json!([{"available": 10000, "expires_at": later + DAY}]);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&payload)?)
        .await?;
    let mismatch = check_wallet(&db, first + 3, 19900)?;
    let row = &mismatch["usage"]["credit_balances"][0];
    assert_eq!(row["expires_at"], later);
    assert_eq!(row["amount_at_risk_verified"], false);
    assert!(row.get("parts").is_none() && row.get("per_day").is_none());

    check_manual_import(&temp.path().join("manual/accounts.db"), first, later).await
}

async fn check_manual_import(manual_path: &Path, first: i64, later: i64) -> Result<()> {
    let id = seed_claude(manual_path)?;
    let db = registry(manual_path)?;
    let org = "abcdef00-1234-4abc-8def-0000000000aa";
    let snapshot = json!({"prepaidPrimary":org,"resources":{"prepaidCredits":{
        "kind":"balance","unit":"usd","exponent":2,"available":20000,"expires_at":first,
        "credit_parts":[{"available":5000,"expires_at":first},{"available":15000,"expires_at":later}]
    }}});
    db.put_snapshot(id, db.version(id)?, NOW - 60, &snapshot)?;
    let mut manual: serde_json::Value = serde_json::from_slice(&claude_payload(org, NOW))?;
    manual["balance"] = json!({"currency":"USD","available_minor":19900});
    login(manual_path)
        .import_browser_snapshot(id, &serde_json::to_vec(&manual)?)
        .await?;
    let imported = check_wallet(&db, NOW, 19900)?;
    let row = &imported["usage"]["credit_balances"][0];
    assert_eq!(row["expires_at"], first);
    assert_eq!(row["amount_at_risk_verified"], false);
    assert!(row.get("parts").is_none() && row.get("per_day").is_none());
    Ok(())
}

#[tokio::test]
async fn openai_refresh_without_grants_preserves_the_deadline_after_spending() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = register_browser_snapshot(
        &service,
        UsageProvider::OpenAiPlatform,
        "Platform billing",
        "org-fixture",
    )
    .await?;
    let expiry = NOW + 3 * DAY;
    let mut initial: serde_json::Value = serde_json::from_slice(&openai_payload(NOW - 60, expiry))?;
    initial["grants_verified"] = json!(true);
    initial["balance"]["credit_parts"] = json!([{"available": 20000, "expires_at": expiry}]);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&initial)?)
        .await?;
    let mut changed = initial;
    changed["captured_at"] = json!(NOW);
    changed["grants_verified"] = json!(false);
    changed["balance"] = json!({"currency":"USD","available_minor":19900,"credit_parts":[]});
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&changed)?)
        .await?;

    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let rows = view::balance_rows(&view);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].expires_at, Some(Timestamp(expiry)));
    assert!(rows[0].balance.contains("199 USD"));
    let rendered = view::render::plain(&view::report(
        &view,
        &view::Ctx::new(120),
        view::Report::Usage,
    ));
    assert!(rendered.contains("Needs attention"), "{rendered}");
    assert!(rendered.contains("Spend first"), "{rendered}");
    assert!(
        rendered.contains("amount at risk not verified"),
        "{rendered}"
    );
    assert!(!rendered.contains("/day"), "{rendered}");

    let (account, fetched, snapshot) = db
        .snapshots()?
        .into_iter()
        .next()
        .ok_or("missing snapshot")?;
    let export =
        |now| jackin_usage::export::snapshot_account(&account, fetched, snapshot.as_ref(), now);
    let current = export(NOW);
    let wallet = &current["usage"]["resources"]["platformCredits"];
    assert_eq!(wallet["expires_at"], expiry);
    assert_eq!(wallet["needs_attention"], true);
    assert_eq!(wallet["amount_at_risk_verified"], false);
    assert!(wallet.get("per_day").is_none());
    let expired = export(expiry);
    assert!(
        expired["usage"]["resources"]["platformCredits"]
            .get("lost")
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn enrolled_offer_and_fifteen_day_expiry_raise_no_attention() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = register_browser_snapshot(
        &service,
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
    let id = register_browser_snapshot(
        &service,
        UsageProvider::GoogleCloudBilling,
        "Cloud billing",
        "012345-ABCDEF-678901",
    )
    .await?;
    let payload = serde_json::to_vec(&json!({
        "source": "browser-snapshot",
        "identity": "012345-ABCDEF-678901",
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
    let id = register_browser_snapshot(
        &service,
        UsageProvider::OpenAiPlatform,
        "Platform billing",
        "org-fixture",
    )
    .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW - 86_400, NOW - DAY))
        .await?;
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    assert_eq!(
        account.freshness,
        FreshnessState::Stale {
            fetched_at: NOW - 86_400
        }
    );
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, .. } if (*amount - 200.0).abs() < 1e-9
    )));
    assert!(
        view.attention
            .iter()
            .any(|item| matches!(item, Attention::ExpiringBalance { .. })),
        "a passed unverified date still needs a balance check"
    );
    Ok(())
}

#[tokio::test]
async fn failed_captures_keep_the_prior_snapshot_and_split_failure_kinds() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = register_browser_snapshot(
        &service,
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
async fn browser_refresh_skips_availability_without_failures_and_scheduled_capture_is_on_demand()
-> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = register_browser_snapshot(
        &service,
        UsageProvider::GoogleCloudBilling,
        "Cloud billing",
        "012345-ABCDEF-678901",
    )
    .await?;
    let db = registry(&path)?;
    let account = db
        .list()?
        .into_iter()
        .find(|row| row.id == id)
        .expect("account listed");
    let cancel = CancellationToken::new();
    let interactive = service
        .refresh_browser_accounts(
            std::slice::from_ref(&account),
            RefreshTrigger::Manual,
            &cancel,
        )
        .await;
    assert!(matches!(
        interactive.get(&id),
        Some(Ok(Some(jackin_usage::SkipReason::BrowserNotConnected)))
    ));
    let scheduled = service
        .refresh_browser_accounts(
            std::slice::from_ref(&account),
            RefreshTrigger::Scheduled,
            &cancel,
        )
        .await;
    assert!(matches!(
        scheduled.get(&id),
        Some(Ok(Some(jackin_usage::SkipReason::BrowserOnDemandOnly)))
    ));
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
async fn whole_second_import_preserves_a_newer_browser_observation() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = register_browser_snapshot(
        &service,
        UsageProvider::OpenAiPlatform,
        "Platform billing",
        "org-fixture",
    )
    .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + DAY))
        .await?;
    let (_, recorded) = stored(&path, id)?;
    let mut recorded = recorded.expect("seeded browser snapshot");
    recorded["observed_at_ms"] = json!(NOW * 1000 + 500);
    let db = registry(&path)?;
    db.put_snapshot(id, db.version(id)?, NOW, &recorded)?;
    drop(db);

    assert!(
        service
            .import_browser_snapshot(id, &openai_payload(NOW, NOW + 2 * DAY))
            .await
            .is_err()
    );
    assert_eq!(stored(&path, id)?, (Some(NOW), Some(recorded)));
    assert!(registry(&path)?.failure(id)?.is_none());

    service
        .import_browser_snapshot(id, &openai_payload(NOW + 1, NOW + 2 * DAY))
        .await?;
    assert_eq!(stored(&path, id)?.0, Some(NOW + 1));
    Ok(())
}

#[tokio::test]
async fn future_captured_at_is_rejected_at_the_skew_boundary_and_prior_is_kept() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let service = login(&path);
    let id = register_browser_snapshot(
        &service,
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
    let id = register_browser_snapshot(
        &service,
        UsageProvider::OpenAiPlatform,
        "Platform billing",
        "org-fixture",
    )
    .await?;
    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + 30 * DAY))
        .await?;
    let err = service
        .import_browser_snapshot(id, &openai_payload(NOW - 1, NOW + 30 * DAY))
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
    drop(db);

    service
        .import_browser_snapshot(id, &openai_payload(NOW, NOW + 30 * DAY))
        .await?;
    let db = registry(&path)?;
    let (_, fetched, _) = db
        .snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .expect("same-second snapshot accepted");
    assert_eq!(fetched, Some(NOW));
    drop(db);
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

#[tokio::test]
async fn claude_capture_merges_prepaid_org_into_existing_snapshot() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let org = "abcdef00-1234-4abc-8def-0000000000aa";
    let key = format!("prepaidCredits/{org}");
    let id = seed_claude(&path)?;
    let service = login(&path);
    service
        .import_browser_snapshot(id, &claude_payload(org, NOW))
        .await?;
    let (fetched, payload) = stored(&path, id)?;
    assert_eq!(fetched, Some(100));
    let payload = payload.expect("merged snapshot kept");
    assert_eq!(
        payload["resources"][&key],
        json!({"kind": "balance", "label": "Prepaid · abcdef00", "unit": "usd", "exponent": 2, "available": 12345.0, "amount_at_risk_verified": false, "expires_at": NOW + 30 * DAY, "captured_at": NOW})
    );
    assert_eq!(payload["resources"]["session"]["used"], 10.0);
    assert_eq!(payload["resources"]["prepaidCredits"]["available"], 500.0);
    assert_eq!(
        payload["resources"]["prepaidCredits/00000000-0000-4000-8000-0000000000c3"]["available"],
        700.0
    );
    assert_eq!(payload["plan"], "Max");
    let mut labelled: serde_json::Value =
        serde_json::from_slice(&claude_payload("ABCDEF00-1234-4ABC-8DEF-0000000000AA", NOW))?;
    labelled["balance"]["available_minor"] = json!(999);
    labelled["balance"]["label"] = json!("Team prepaid");
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&labelled)?)
        .await?;
    let (_, payload) = stored(&path, id)?;
    let payload = payload.expect("merged snapshot kept");
    assert_eq!(
        payload["resources"][&key],
        json!({"kind": "balance", "label": "Team prepaid", "unit": "usd", "exponent": 2, "available": 999.0, "amount_at_risk_verified": false, "expires_at": NOW + 30 * DAY, "captured_at": NOW})
    );
    assert_eq!(payload["resources"]["prepaidCredits"]["available"], 500.0);
    let db = registry(&path)?;
    let view = view::build(&db, &ViewFilter::default(), Timestamp(NOW), 0)?;
    let (_, account) = view.account(id).expect("account renders");
    assert!(account.notes.iter().any(|note| matches!(
        note,
        Note::Balance { amount, unit: Unit::Money(c), label, .. }
        if (*amount - 9.99).abs() < 1e-9 && c.as_str() == "USD" && label == "Team prepaid"
    )));
    Ok(())
}

#[tokio::test]
async fn claude_capture_rejects_invalid_identity_and_future_without_writing() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let id = seed_claude(&path)?;
    let service = login(&path);
    let (_, before) = stored(&path, id)?;
    assert!(
        service
            .import_browser_snapshot(id, &claude_payload("not-a-uuid", NOW))
            .await
            .is_err()
    );
    assert!(
        service
            .import_browser_snapshot(
                id,
                &claude_payload("abcdef00-1234-4abc-8def-0000000000aa", NOW + 301)
            )
            .await
            .is_err()
    );
    let (fetched, after) = stored(&path, id)?;
    assert_eq!(fetched, Some(100));
    assert_eq!(after, before);
    let db = registry(&path)?;
    assert!(db.failure(id)?.is_none());
    service
        .import_browser_snapshot(
            id,
            &claude_payload("abcdef00-1234-4abc-8def-0000000000aa", NOW),
        )
        .await?;
    let (_, payload) = stored(&path, id)?;
    assert!(
        payload.expect("snapshot kept")["resources"]
            .get("prepaidCredits/abcdef00-1234-4abc-8def-0000000000aa")
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn claude_capture_for_primary_org_updates_bare_balance() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let org = "abcdef00-1234-4abc-8def-0000000000aa";
    let mut db = registry(&path)?;
    let write = jackin_core::CriticalWrite::begin();
    let secret = SecretBytes::new(b"fixture".to_vec());
    let existing = json!({
        "plan": "Max",
        "prepaidReadAt": 50,
        "prepaidPrimary": org,
        "resources": {
            "prepaidCredits": {"kind": "balance", "label": "Prepaid credits", "unit": "usd", "exponent": 2, "available": 500.0},
            "prepaidCredits/abcdef00-1234-4abc-8def-0000000000aa": {"kind": "balance", "label": "Prepaid · abcdef00", "unit": "usd", "exponent": 2, "available": 700.0},
            "prepaidCredits/00000000-0000-4000-8000-0000000000c3": {"kind": "balance", "label": "Prepaid · Other", "unit": "eur", "exponent": 2, "available": 700.0}
        }
    });
    let id = db.add_with_snapshot(
        &write,
        UsageProvider::Claude,
        None,
        "Claude",
        &CandidateIdentity::OAuth(Some(format!("11111111-1111-4111-8111-111111111111/{org}"))),
        &secret,
        (100, &existing),
    )?;
    drop(db);
    let service = login(&path);
    service
        .import_browser_snapshot(id, &claude_payload(org, NOW))
        .await?;
    let (fetched, payload) = stored(&path, id)?;
    assert_eq!(fetched, Some(100));
    let payload = payload.expect("merged snapshot kept");
    assert_eq!(
        payload["resources"]["prepaidCredits"],
        json!({"kind": "balance", "label": "Prepaid credits", "unit": "usd", "exponent": 2, "available": 12345.0, "amount_at_risk_verified": false, "expires_at": NOW + 30 * DAY, "captured_at": NOW})
    );
    assert!(
        payload["resources"]
            .get(format!("prepaidCredits/{org}"))
            .is_none()
    );
    assert_eq!(
        payload["resources"]["prepaidCredits/00000000-0000-4000-8000-0000000000c3"]["available"],
        700.0
    );
    assert_eq!(payload["prepaidPrimary"], org);
    Ok(())
}

#[tokio::test]
async fn claude_capture_out_of_order_is_rejected_without_writing() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let org = "abcdef00-1234-4abc-8def-0000000000aa";
    let key = format!("prepaidCredits/{org}");
    let id = seed_claude(&path)?;
    let service = login(&path);
    service
        .import_browser_snapshot(id, &claude_payload(org, NOW))
        .await?;
    let (_, before) = stored(&path, id)?;
    let mut older: serde_json::Value = serde_json::from_slice(&claude_payload(org, NOW - 100))?;
    older["balance"]["available_minor"] = json!(999);
    let rejected = service
        .import_browser_snapshot(id, &serde_json::to_vec(&older)?)
        .await;
    assert!(
        matches!(
            rejected,
            Err(jackin_usage::onboarding::LoginError::Capture(_))
        ),
        "{rejected:?}"
    );
    let (fetched, after) = stored(&path, id)?;
    assert_eq!(fetched, Some(100));
    assert_eq!(
        after.as_ref().expect("snapshot kept")["resources"][&key]["available"],
        12345.0
    );
    assert_eq!(after, before);
    let mut newer: serde_json::Value = serde_json::from_slice(&claude_payload(org, NOW))?;
    newer["balance"]["available_minor"] = json!(999);
    service
        .import_browser_snapshot(id, &serde_json::to_vec(&newer)?)
        .await?;
    let (_, payload) = stored(&path, id)?;
    assert_eq!(
        payload.expect("snapshot kept")["resources"][&key]["available"],
        999.0
    );
    Ok(())
}

#[tokio::test]
async fn claude_capture_imports_when_snapshot_fetched_at_is_newer_than_capture() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let org = "abcdef00-1234-4abc-8def-0000000000aa";
    let mut db = registry(&path)?;
    let write = jackin_core::CriticalWrite::begin();
    let secret = SecretBytes::new(b"fixture".to_vec());
    let existing = json!({"plan": "Max", "prepaidReadAt": NOW, "resources": {"session": {"kind": "consumption", "unit": "percent", "used": 10.0, "limit": 100.0}}});
    let id = db.add_with_snapshot(
        &write,
        UsageProvider::Claude,
        None,
        "Claude",
        &CandidateIdentity::OAuth(Some("11111111-1111-4111-8111-111111111111".into())),
        &secret,
        (NOW, &existing),
    )?;
    drop(db);
    let service = login(&path);
    service
        .import_browser_snapshot(id, &claude_payload(org, NOW - 1000))
        .await?;
    let (fetched, payload) = stored(&path, id)?;
    assert_eq!(fetched, Some(NOW));
    let payload = payload.expect("merged snapshot kept");
    assert_eq!(
        payload["resources"][format!("prepaidCredits/{org}")]["captured_at"],
        NOW - 1000
    );
    assert_eq!(payload["resources"]["session"]["used"], 10.0);
    Ok(())
}

#[tokio::test]
async fn claude_capture_import_waits_for_the_account_lease() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let org = "abcdef00-1234-4abc-8def-0000000000aa";
    let id = seed_claude(&path)?;
    let service = login(&path);
    let lock_path = temp.path().join("usage").join(format!("renew-{id}.lock"));
    let lock_file = std::fs::File::create(&lock_path)?;
    std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600))?;
    lock_file.lock()?;
    let payload = claude_payload(org, NOW);
    let mut import = Box::pin(service.import_browser_snapshot(id, &payload));
    tokio::time::timeout(std::time::Duration::from_millis(200), &mut import)
        .await
        .unwrap_err();
    drop(lock_file);
    import.await?;
    let (_, payload) = stored(&path, id)?;
    assert!(
        payload.expect("snapshot kept")["resources"]
            .get(format!("prepaidCredits/{org}"))
            .is_some()
    );
    Ok(())
}

#[derive(Debug)]
struct EmptyVault;

impl jackin_usage::accounts::CredentialVault for EmptyVault {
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
        Ok(())
    }
}

#[test]
fn metadata_only_removal_succeeds_with_an_empty_vault() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault: Arc<dyn jackin_usage::accounts::CredentialVault> = Arc::new(EmptyVault);
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let id = db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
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
    let id = register_browser_snapshot(
        &service,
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
    assert!(matches!(account.outcome, LastOutcome::Failed { .. }));
    assert_eq!(account.recovery_action(), Some(RecoveryAction::Recapture));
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
    assert!(matches!(account.outcome, LastOutcome::Failed { .. }));
    assert_eq!(account.recovery_action(), Some(RecoveryAction::Recapture));
    Ok(())
}
