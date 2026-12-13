// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeSet;
use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jackin_core::{Clock, CriticalWrite, Provider, SecretBytes};
use jackin_testkit::{FakeClock, MemoryVault, Method, Route, UsageServer};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectedAccount, FailureKind, UsageProvider,
};
use jackin_usage::connected::KeyConnection;
use jackin_usage::onboarding::{LoginError, OwnedLogin};
use jackin_usage::resets::ResetSelection;
use jackin_usage::{SkipReason, claude_inter_account_delay};
use jackin_usage_provider_core::ProviderError;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn seed_claude_account(
    db: &mut AccountRegistry,
    index: usize,
    expires_at: Option<i64>,
) -> Result<Uuid> {
    let token = SecretBytes::new(serde_json::to_vec(&(
        format!("access-{index}"),
        Some(format!("refresh-{index}")),
        expires_at,
        format!("org-{index}"),
    ))?);
    Ok(db.add(
        &CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        &format!("Claude {index}"),
        &CandidateIdentity::OAuth(Some(format!("member-{index}/org-{index}"))),
        &token,
    )?)
}

fn seed_claude_with_snapshot(
    db: &mut AccountRegistry,
    index: usize,
    expires_at: Option<i64>,
    fetched_at: i64,
    snapshot: &Value,
) -> Result<Uuid> {
    let token = SecretBytes::new(serde_json::to_vec(&(
        format!("access-{index}"),
        Some(format!("refresh-{index}")),
        expires_at,
        format!("org-{index}"),
    ))?);
    Ok(db.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        &format!("Claude {index}"),
        &CandidateIdentity::OAuth(Some(format!("member-{index}/org-{index}"))),
        &token,
        (fetched_at, snapshot),
    )?)
}

fn find_account(accounts: &[ConnectedAccount], id: Uuid) -> Result<ConnectedAccount> {
    accounts
        .iter()
        .find(|account| account.id == id)
        .cloned()
        .ok_or_else(|| format!("missing account {id}").into())
}

#[tokio::test]
async fn claude_host_hold_halts_accounts_two_through_seven_and_resets_on_ok() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let service = OwnedLogin::new(
        path.clone(),
        server.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::clone(&vault),
    );
    let ids: Vec<Uuid> = (1..=7)
        .map(|i| seed_claude_account(&mut db, i, None))
        .collect::<Result<_>>()?;
    let accounts = db.list()?;

    static USAGE_HITS: AtomicUsize = AtomicUsize::new(0);
    fn count_usage(_: &[u8]) -> Value {
        USAGE_HITS.fetch_add(1, Ordering::SeqCst);
        json!({})
    }
    USAGE_HITS.store(0, Ordering::SeqCst);
    let p = Provider::Claude;
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage",
        Route::status(429)
            .reply_header("Retry-After", "5")
            .responding_with(count_usage),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        Route::json(200, "{}"),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        Route::json(
            200,
            r#"{"account":{"uuid":"member"},"organization":{"uuid":"org"}}"#,
        ),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );

    let cancel = CancellationToken::new();
    let start = clock.now().0;
    let first = service
        .refresh_outcome(&find_account(&accounts, ids[0])?, true, &cancel)
        .await;
    let Err(LoginError::Provider(ProviderError::RateLimited {
        retry_after_seconds: Some(first_wait),
    })) = first
    else {
        return Err(format!("expected rate limit on first account, got {first:?}").into());
    };
    assert!((255..=345).contains(&first_wait), "got {first_wait}");
    let host_retry_at = service
        .claude_host_hold()?
        .ok_or("expected host hold after 429")?;
    assert_eq!(host_retry_at, start + i64::try_from(first_wait)?);

    let hits_after_first = USAGE_HITS.load(Ordering::SeqCst);
    assert_eq!(hits_after_first, 1);

    for &id in &ids[1..] {
        let acct = find_account(&accounts, id)?;
        let manual = service.refresh_outcome(&acct, true, &cancel).await;
        assert!(matches!(manual, Err(LoginError::Wait(at)) if at == host_retry_at));
        let scheduled = service.refresh_outcome(&acct, false, &cancel).await?;
        assert_eq!(
            scheduled,
            Some(SkipReason::RateLimitHold {
                retry_at: host_retry_at
            })
        );
        assert!(db.failure(id)?.is_none());
    }
    assert_eq!(USAGE_HITS.load(Ordering::SeqCst), hits_after_first);

    clock.advance(Duration::from_secs(first_wait));
    assert!(service.claude_host_hold()?.is_none());
    server.replace(
        p,
        Method::Get,
        "/api/oauth/usage",
        Route::json(200, r#"{"five_hour":{"utilization":12}}"#),
    );
    let second = service
        .refresh_outcome(&find_account(&accounts, ids[1])?, true, &cancel)
        .await?;
    assert!(second.is_none());
    assert!(service.claude_host_hold()?.is_none());

    server.replace(
        p,
        Method::Get,
        "/api/oauth/usage",
        Route::status(429).reply_header("Retry-After", "3"),
    );
    let third = service
        .refresh_outcome(&find_account(&accounts, ids[2])?, true, &cancel)
        .await;
    let Err(LoginError::Provider(ProviderError::RateLimited {
        retry_after_seconds: Some(reset_wait),
    })) = third
    else {
        return Err(format!("expected first-strike rate limit after reset, got {third:?}").into());
    };
    assert!((255..=345).contains(&reset_wait), "got {reset_wait}");
    Ok(())
}

#[test]
fn claude_inter_account_delay_is_bounded_and_deterministic() {
    let mut seen = BTreeSet::new();
    for step in 0..16 {
        let now = 1_800_000_000 + i64::try_from(step).unwrap_or(0);
        let delay = claude_inter_account_delay(now, step);
        assert!(delay >= Duration::from_millis(1500), "{delay:?}");
        assert!(delay <= Duration::from_millis(3000), "{delay:?}");
        assert_eq!(delay, claude_inter_account_delay(now, step));
        seen.insert(delay.as_millis());
    }
    assert!(seen.len() > 1);
}

#[test]
fn hub_sync_stamp_tracks_hourly_cadence_and_recovers_from_corrupt_stamp() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let db = AccountRegistry::with_vault(&path, MemoryVault::shared())?;
    assert!(db.claim_hub_sync(10_000)?);
    assert!(!db.claim_hub_sync(10_000)?);
    assert!(!db.claim_hub_sync(13_599)?);
    assert!(db.claim_hub_sync(13_600)?);
    assert!(!db.claim_hub_sync(13_600)?);
    std::fs::write(temp.path().join("usage/hub-sync.stamp"), b"corrupt")?;
    assert!(db.claim_hub_sync(13_600)?);
    assert!(!db.claim_hub_sync(13_600)?);
    Ok(())
}

#[tokio::test]
async fn single_flight_coalescing_honors_manual_30s_and_scheduled_300s_cooldowns() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let service = OwnedLogin::new(
        path,
        server.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::clone(&vault),
    );
    static ZAI_HITS: AtomicUsize = AtomicUsize::new(0);
    fn count_zai(_: &[u8]) -> Value {
        ZAI_HITS.fetch_add(1, Ordering::SeqCst);
        json!({
            "success": true,
            "code": 200,
            "data": {"limits": [{"type": "TOKENS_LIMIT", "unit": 6, "number": 1, "percentage": 12}]}
        })
    }
    ZAI_HITS.store(0, Ordering::SeqCst);
    server.serve(
        Provider::Zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::status(200).responding_with(count_zai),
    );
    server.serve(
        Provider::Zai,
        Method::Get,
        "/api/biz/subscription/list",
        Route::json(200, r#"{"data":[]}"#),
    );
    server.serve(
        Provider::Zai,
        Method::Get,
        "/api/biz/customer-package-reset/list?targetType=PERSONAL",
        Route::json(200, r#"{"data":{}}"#),
    );
    server.serve(
        Provider::Zai,
        Method::Get,
        "/api/biz/boosterPack/usage/remaining",
        Route::json(200, r#"{"success":true,"data":{}}"#),
    );
    let raw_key = jackin_core::Secret::new("zai-key".into());
    let key = KeyConnection::Zai.encode(&raw_key)?;
    let id = db.add(
        &CriticalWrite::begin(),
        UsageProvider::Zai,
        None,
        "Zai",
        &CandidateIdentity::api_key(&raw_key),
        &key,
    )?;
    let account = find_account(&db.list()?, id)?;
    let cancel = CancellationToken::new();

    assert_eq!(
        service.refresh_outcome(&account, true, &cancel).await?,
        None
    );
    assert_eq!(ZAI_HITS.load(Ordering::SeqCst), 1);

    assert_eq!(
        service.refresh_outcome(&account, true, &cancel).await?,
        None
    );
    assert_eq!(ZAI_HITS.load(Ordering::SeqCst), 1);

    clock.advance(Duration::from_secs(29));
    assert_eq!(
        service.refresh_outcome(&account, true, &cancel).await?,
        None
    );
    assert_eq!(ZAI_HITS.load(Ordering::SeqCst), 1);

    clock.advance(Duration::from_secs(1));
    assert_eq!(
        service.refresh_outcome(&account, true, &cancel).await?,
        None
    );
    assert_eq!(ZAI_HITS.load(Ordering::SeqCst), 2);

    clock.advance(Duration::from_secs(299));
    assert_eq!(
        service.refresh_outcome(&account, false, &cancel).await?,
        Some(SkipReason::WithinPollCooldown)
    );
    assert_eq!(ZAI_HITS.load(Ordering::SeqCst), 2);

    clock.advance(Duration::from_secs(1));
    assert_eq!(
        service.refresh_outcome(&account, false, &cancel).await?,
        None
    );
    assert_eq!(ZAI_HITS.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn proactive_oauth_renewal_halts_on_429_without_falling_through_to_quota() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now().0;
    let service = OwnedLogin::new(
        path,
        server.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::clone(&vault),
    );
    let id_one = seed_claude_account(&mut db, 1, Some(now + 60))?;
    let id_two = seed_claude_account(&mut db, 2, Some(now + 60))?;
    let accounts = db.list()?;
    let account_one = find_account(&accounts, id_one)?;
    let account_two = find_account(&accounts, id_two)?;

    static TOKEN_HITS: AtomicUsize = AtomicUsize::new(0);
    static QUOTA_HITS: AtomicUsize = AtomicUsize::new(0);
    fn count_token(_: &[u8]) -> Value {
        TOKEN_HITS.fetch_add(1, Ordering::SeqCst);
        json!({})
    }
    fn count_token_ok(_: &[u8]) -> Value {
        TOKEN_HITS.fetch_add(1, Ordering::SeqCst);
        json!({
            "access_token": "fresh-access",
            "refresh_token": "fresh-refresh",
            "expires_in": 3600
        })
    }
    fn count_quota(_: &[u8]) -> Value {
        QUOTA_HITS.fetch_add(1, Ordering::SeqCst);
        json!({"five_hour":{"utilization":12}})
    }
    TOKEN_HITS.store(0, Ordering::SeqCst);
    QUOTA_HITS.store(0, Ordering::SeqCst);
    let p = Provider::Claude;
    server.serve(
        p,
        Method::Post,
        "/v1/oauth/token",
        Route::status(429)
            .reply_header("Retry-After", "120")
            .responding_with(count_token),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage",
        Route::status(200).responding_with(count_quota),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        Route::json(200, "{}"),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        Route::json(
            200,
            r#"{"account":{"uuid":"member-2"},"organization":{"uuid":"org-2"}}"#,
        ),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );

    let cancel = CancellationToken::new();
    let result = service.refresh(&account_one, &cancel).await;
    assert!(result.is_err(), "expected 429 from renewal, got {result:?}");
    assert_eq!(TOKEN_HITS.load(Ordering::SeqCst), 1);
    assert_eq!(QUOTA_HITS.load(Ordering::SeqCst), 0);
    let failure = db
        .failure(id_one)?
        .ok_or("expected recorded renewal 429 failure")?;
    assert_eq!(failure.kind, FailureKind::RateLimited);
    assert!(failure.retry_at >= now + 120);
    let hold = service
        .claude_host_hold()?
        .ok_or("expected host hold after renewal 429")?;
    assert!(hold >= now + 120);

    let blocked = service.refresh(&account_two, &cancel).await;
    assert!(
        matches!(blocked, Err(LoginError::Wait(until)) if until == hold),
        "expected host budget Wait({hold}) on second account token renewal, got {blocked:?}"
    );
    assert_eq!(TOKEN_HITS.load(Ordering::SeqCst), 1);
    assert_eq!(QUOTA_HITS.load(Ordering::SeqCst), 0);

    clock.advance(Duration::from_secs(u64::try_from(hold - now + 1)?));
    server.replace(
        p,
        Method::Post,
        "/v1/oauth/token",
        Route::status(200).responding_with(count_token_ok),
    );
    service.refresh(&account_two, &cancel).await?;
    assert_eq!(TOKEN_HITS.load(Ordering::SeqCst), 2);
    assert_eq!(QUOTA_HITS.load(Ordering::SeqCst), 1);
    assert!(db.failure(id_two)?.is_none());
    Ok(())
}

#[tokio::test]
async fn redemption_uses_claude_budget_on_recheck_and_honors_host_hold() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let service = OwnedLogin::new(
        path,
        server.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::clone(&vault),
    );
    let snapshot = json!({
        "resets": [{
            "kind": "session",
            "id": "grant-1",
            "remaining": 1,
            "expiresAt": now.0 + 600,
            "usable": true,
            "clears": ["five_hour"]
        }]
    });
    let id = seed_claude_with_snapshot(&mut db, 1, None, now.0, &snapshot)?;
    let selection = ResetSelection::from_snapshot(id, UsageProvider::Claude, &snapshot, 0, now)?;
    static REDEEM_USAGE_HITS: AtomicUsize = AtomicUsize::new(0);
    fn count_redeem_usage(_: &[u8]) -> Value {
        REDEEM_USAGE_HITS.fetch_add(1, Ordering::SeqCst);
        json!({})
    }
    REDEEM_USAGE_HITS.store(0, Ordering::SeqCst);
    server.serve(
        Provider::Claude,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        Route::status(429)
            .reply_header("Retry-After", "90")
            .responding_with(count_redeem_usage),
    );

    let err = service
        .redeem_reset(selection.clone(), &CancellationToken::new())
        .await
        .expect_err("redemption recheck 429 should fail");
    assert!(!err.to_string().is_empty());
    assert_eq!(REDEEM_USAGE_HITS.load(Ordering::SeqCst), 1);
    let hold = service
        .claude_host_hold()?
        .ok_or("expected host hold after redemption recheck 429")?;
    assert!(hold >= now.0 + 90);

    let second = service
        .redeem_reset(selection, &CancellationToken::new())
        .await
        .expect_err("second redemption should be blocked by host hold");
    assert!(!second.to_string().is_empty());
    assert_eq!(REDEEM_USAGE_HITS.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn write_failure_jitters_default_wait_and_preserves_explicit_retry_after() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let service = OwnedLogin::new(
        path,
        server.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::clone(&vault),
    );
    let raw_key = jackin_core::Secret::new("zai-key-jitter".into());
    let key = KeyConnection::Zai.encode(&raw_key)?;
    let id = db.add(
        &CriticalWrite::begin(),
        UsageProvider::Zai,
        None,
        "Zai",
        &CandidateIdentity::api_key(&raw_key),
        &key,
    )?;
    let account = find_account(&db.list()?, id)?;
    let cancel = CancellationToken::new();

    server.serve(
        Provider::Zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::status(500),
    );
    let t1 = clock.now().0;
    service
        .refresh(&account, &cancel)
        .await
        .expect_err("500 fails");
    let first = db.failure(id)?.ok_or("missing first failure")?;
    assert!((255..=345).contains(&(first.retry_at - t1)));

    server.replace(
        Provider::Zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::status(429).reply_header("Retry-After", "180"),
    );
    let t2 = clock.now().0;
    service
        .refresh(&account, &cancel)
        .await
        .expect_err("429 explicit fails");
    let explicit = db.failure(id)?.ok_or("missing explicit rate limit")?;
    assert_eq!(explicit.retry_at - t2, 180);

    clock.advance(Duration::from_secs(181));
    server.replace(
        Provider::Zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::status(429),
    );
    let t3 = clock.now().0;
    service
        .refresh(&account, &cancel)
        .await
        .expect_err("429 without Retry-After fails");
    let jittered_third = db.failure(id)?.ok_or("missing third failure")?;
    assert!((1020..=1380).contains(&(jittered_third.retry_at - t3)));

    clock.advance(Duration::from_secs(1400));
    server.replace(
        Provider::Zai,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::status(429).reply_header("Retry-After", "0"),
    );
    let t4 = clock.now().0;
    service
        .refresh(&account, &cancel)
        .await
        .expect_err("429 with Retry-After 0 must still back off");
    let zero_floor = db.failure(id)?.ok_or("missing fourth failure")?;
    assert!((2040..=2760).contains(&(zero_floor.retry_at - t4)));
    Ok(())
}

#[tokio::test]
async fn hub_mirrored_claude_429_does_not_arm_local_host_hold() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let service = OwnedLogin::new(
        path,
        server.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        Arc::clone(&vault),
    );
    let cancel = CancellationToken::new();
    let p = Provider::Claude;
    server.serve(
        p,
        Method::Get,
        "/v0/management/auth-files",
        Route::json(
            200,
            r#"{"files":[{"provider":"claude","id":"hub-one","auth_index":"hub1"}]}"#,
        ),
    );
    service
        .connect_hub(
            &server.provider_base(p),
            &jackin_core::Secret::new("hub".into()),
            None,
            &cancel,
        )
        .await?;
    let hub_account = db
        .list()?
        .into_iter()
        .find(|a| a.label == "hub-one")
        .ok_or("missing hub account")?;
    let local_id = seed_claude_account(&mut db, 99, None)?;
    let local_account = find_account(&db.list()?, local_id)?;
    server.serve(
        p,
        Method::Post,
        "/v0/management/api-call",
        Route::json(200, r#"{"status_code":429,"header":{},"body":""}"#),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage",
        Route::json(200, r#"{"five_hour":{"utilization":15}}"#),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/usage?cedar_ember=1&skip_spend=1",
        Route::json(200, r#"{"cedar_ember":{"eligible":false,"grants":[]}}"#),
    );
    server.serve(p, Method::Get, "/api/oauth/profile", Route::json(200, "{}"));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::json(200, "[]"),
    );
    server.serve(p, Method::Get, "/api/organizations", Route::json(200, "[]"));
    server.serve(
        p,
        Method::Get,
        &format!(
            "/api/oauth/organizations/{}/prepaid/credits",
            Uuid::from_u128(99)
        ),
        Route::status(404),
    );
    server.serve(
        p,
        Method::Get,
        &format!("/api/organizations/{}/prepaid/credits", Uuid::from_u128(99)),
        Route::status(404),
    );

    assert!(service.refresh(&hub_account, &cancel).await.is_err());
    assert!(service.claude_host_hold()?.is_none());
    service.refresh(&local_account, &cancel).await?;
    Ok(())
}
