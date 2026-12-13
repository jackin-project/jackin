// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex};

use jackin_core::{Clock, CriticalWrite, Provider, SecretBytes};
use jackin_testkit::{FakeClock, Method, Route, UsageServer};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, CredentialVault, Email, EmailSource,
    UsageProvider,
};
use jackin_usage::onboarding::{LoginError, LoginPrompt, OwnedLogin, UsageAuth};
use serde_json::json;
use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug, Default)]
struct Vault {
    values: Mutex<BTreeMap<Uuid, Vec<u8>>>,
}

impl CredentialVault for Vault {
    fn store(&self, id: Uuid, secret: &SecretBytes) -> std::result::Result<(), ConnectionError> {
        self.values
            .lock()
            .map_err(|_| ConnectionError::MissingCredential)?
            .insert(id, secret.expose().to_vec());
        Ok(())
    }

    fn load(&self, id: Uuid) -> std::result::Result<SecretBytes, ConnectionError> {
        self.values
            .lock()
            .map_err(|_| ConnectionError::MissingCredential)?
            .get(&id)
            .cloned()
            .map(SecretBytes::new)
            .ok_or(ConnectionError::MissingCredential)
    }

    fn delete(&self, id: Uuid) -> std::result::Result<(), ConnectionError> {
        self.values
            .lock()
            .map_err(|_| ConnectionError::MissingCredential)?
            .remove(&id);
        Ok(())
    }
}

#[tokio::test]
async fn kimi_profile_me_cached_for_one_hour_unless_renewed_or_default_label() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("private/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let vault = Arc::new(Vault::default());
    let s = UsageServer::start().await?;
    let p = Provider::Kimi;
    s.serve(
        p,
        Method::Post,
        "/api/oauth/device_authorization",
        Route::json(
            200,
            r#"{"user_code":"USER","verification_uri_complete":"https://auth.kimi.com/approve","device_code":"dev","expires_in":600,"interval":1}"#,
        ),
    );
    s.serve(
        p,
        Method::Post,
        "/api/oauth/token",
        Route::json(
            200,
            r#"{"access_token":"access","refresh_token":"refresh","expires_in":7200}"#,
        ),
    );
    s.serve(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::json(
            200,
            r#"{"user_id":"one","nickname":"Work","user_level_name":"Pro"}"#,
        ),
    );
    s.serve(
        p,
        Method::Get,
        "/coding/v1/usages",
        Route::json(200, r#"{"usages":{"limit_5h":{"used_ratio":0.5}}}"#),
    );

    let login = OwnedLogin::new(
        path.clone(),
        s.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::<Vault>::clone(&vault),
    );
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let connect_task = tokio::spawn(async move {
        login
            .connect_with_auth(
                UsageProvider::Kimi,
                Some(UsageAuth::Device),
                Some("cn"),
                None,
                tx,
                &cancel,
            )
            .await
    });
    while let Some(prompt) = rx.recv().await {
        match prompt {
            LoginPrompt::Field { label, reply, .. } => {
                let value = if label.contains("client") {
                    "registered-client"
                } else {
                    "kimi@example.com"
                };
                drop(reply.send(jackin_core::Secret::new(value.into())));
            }
            LoginPrompt::Device { .. } => {
                tokio::time::pause();
                tokio::time::advance(std::time::Duration::from_secs(2)).await;
                tokio::time::resume();
            }
            _ => {}
        }
    }
    let id = connect_task.await??;
    let db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let snap0 = db
        .snapshots()?
        .pop()
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    let t0 = clock.now().0;
    assert_eq!(snap0["planReadAt"], t0);
    assert_eq!(snap0["plan"], "Pro");

    let login = OwnedLogin::new(
        path.clone(),
        s.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::<Vault>::clone(&vault),
    );
    clock.advance(std::time::Duration::from_mins(30));
    s.replace(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::status(500).requires_header("x-must-not-be-called", "1"),
    );
    let row = db.list()?.pop().ok_or("missing row")?;
    login.refresh(&row, &CancellationToken::new()).await?;
    assert!(s.mismatches().is_empty(), "{:?}", s.mismatches());
    let snap1 = db
        .snapshots()?
        .pop()
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap1["plan"], "Pro");
    assert_eq!(snap1["planReadAt"], t0);

    clock.advance(std::time::Duration::from_mins(30));
    s.replace(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::json(
            200,
            r#"{"user_id":"one","nickname":"Work","user_level_name":"Max"}"#,
        ),
    );
    login
        .refresh_if_due(&row, false, &CancellationToken::new())
        .await?;
    let snap2 = db
        .snapshots()?
        .pop()
        .and_then(|(_, _, v)| v)
        .ok_or("missing snapshot")?;
    assert_eq!(snap2["plan"], "Max");
    assert_eq!(snap2["planReadAt"], t0 + 3600);
    let _ = id;
    Ok(())
}

#[tokio::test]
async fn antigravity_daily_429_stops_before_production() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("private/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let vault = Arc::new(Vault::default());
    let s = UsageServer::start().await?;
    let p = Provider::Antigravity;
    let future = clock.now().0 + 7200;
    let stored = serde_json::to_vec(&json!({
        "product": "antigravity",
        "access": "ag-access",
        "refresh": "ag-refresh",
        "expires_at": future
    }))?;
    let mut db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let email = Email::parse("user@example.com").ok_or("invalid email")?;
    let _id = db.add(
        &CriticalWrite::begin(),
        UsageProvider::Antigravity,
        Some((&email, EmailSource::Provider)),
        "Antigravity",
        &CandidateIdentity::OAuth(Some("user@example.com".to_owned())),
        &SecretBytes::new(stored),
    )?;
    drop(db);

    s.serve(
        p,
        Method::Post,
        "/production/v1internal:loadCodeAssist",
        Route::json(
            200,
            r#"{"cloudaicompanionProject":"proj-1","currentTier":{"id":"g1-pro-tier"}}"#,
        ),
    );
    s.serve(
        p,
        Method::Post,
        "/daily/v1internal:retrieveUserQuotaSummary",
        Route::status(429).reply_header("Retry-After", "120"),
    );
    s.serve(
        p,
        Method::Post,
        "/production/v1internal:retrieveUserQuotaSummary",
        Route::status(500).requires_header("x-must-not-be-called", "1"),
    );

    let login = OwnedLogin::new(
        path.clone(),
        s.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::<Vault>::clone(&vault),
    );
    let db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let row = db.list()?.pop().ok_or("missing row")?;
    let err = login
        .refresh(&row, &CancellationToken::new())
        .await
        .err()
        .ok_or("expected RateLimited")?;
    assert!(matches!(
        err,
        LoginError::Provider(jackin_usage_provider_core::ProviderError::RateLimited {
            retry_after_seconds: Some(120)
        })
    ));
    assert!(s.mismatches().is_empty(), "{:?}", s.mismatches());
    Ok(())
}

#[tokio::test]
async fn kimi_renew_rejects_mismatched_identity_before_persisting_rotation() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("private/accounts.sqlite3");
    let clock = Arc::new(FakeClock::new());
    let vault = Arc::new(Vault::default());
    let s = UsageServer::start().await?;
    let p = Provider::Kimi;

    let initial_stored = serde_json::to_vec(&json!({
        "region": "cn",
        "client": "registered-client",
        "subject": "one",
        "access": "old-access",
        "refresh": "old-refresh",
        "expires_at": clock.now().0 + 60,
    }))?;
    let mut db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let email = Email::parse("kimi@example.com").ok_or("invalid email")?;
    let id = db.add(
        &CriticalWrite::begin(),
        UsageProvider::Kimi,
        Some((&email, EmailSource::Provider)),
        "Work",
        &CandidateIdentity::OAuth(Some("user-one".to_owned())),
        &SecretBytes::new(initial_stored.clone()),
    )?;
    let (version_before, _) = db.credential(id)?;
    let row = db.list()?.pop().ok_or("missing row")?;
    drop(db);

    s.serve(
        p,
        Method::Post,
        "/api/oauth/token",
        Route::json(
            200,
            r#"{"access_token":"other-access","refresh_token":"other-refresh","expires_in":7200}"#,
        ),
    );
    s.serve(
        p,
        Method::Get,
        "/coding/v1/me",
        Route::json(
            200,
            r#"{"user_id":"two","nickname":"Other","user_level_name":"Pro"}"#,
        ),
    );
    s.serve(
        p,
        Method::Get,
        "/coding/v1/usages",
        Route::status(500).requires_header("x-must-not-be-called", "1"),
    );

    let login = OwnedLogin::new(
        path.clone(),
        s.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::<Vault>::clone(&vault),
    );
    let err = login
        .refresh(&row, &CancellationToken::new())
        .await
        .err()
        .ok_or("expected DifferentIdentity")?;
    assert!(matches!(
        err,
        LoginError::Store(ConnectionError::DifferentIdentity)
    ));
    assert!(s.mismatches().is_empty(), "{:?}", s.mismatches());

    let db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let (version_after, stored_after) = db.credential(id)?;
    assert_eq!(version_after, version_before);
    let stored_json: serde_json::Value = serde_json::from_slice(stored_after.expose())?;
    assert_eq!(stored_json["subject"], "one");
    assert_eq!(stored_json["access"], "old-access");
    assert_eq!(stored_json["refresh"], "old-refresh");
    Ok(())
}
