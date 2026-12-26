// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;
use std::time::Duration;

use jackin_core::{Clock, CriticalWrite, Provider, Secret, SecretBytes, Timestamp};
use jackin_testkit::{FakeClock, MemoryVault, Method, Route, UsageServer};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, FailureKind, KeptGrant, UsageProvider,
};
use jackin_usage::onboarding::{LoginPrompt, OwnedLogin, receive_antigravity_statusline};
use jackin_usage::view::{HintStatus, build};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::hints::hinted_for;
use super::story::{DAY, HOUR, PROVIDER, Result, UNKNOWN, WEEK, window};

struct Login {
    _dir: tempfile::TempDir,
    server: UsageServer,
    clock: Arc<FakeClock>,
    db: AccountRegistry,
    login: OwnedLogin,
    start: i64,
}

impl Login {
    async fn new() -> Result<Login> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("usage/accounts.sqlite3");
        let vault = MemoryVault::shared();
        let server = UsageServer::start().await?;
        let clock = Arc::new(FakeClock::new());
        Ok(Login {
            db: AccountRegistry::with_vault(&path, Arc::clone(&vault))?,
            login: OwnedLogin::new(
                path,
                server.endpoints(),
                Arc::<FakeClock>::clone(&clock),
                vault,
            ),
            _dir: dir,
            server,
            start: clock.now().0,
            clock,
        })
    }

    fn add(
        &mut self,
        provider: UsageProvider,
        subject: &str,
        credential: &Value,
        reading: &Value,
    ) -> Result<Uuid> {
        Ok(self.db.add_with_snapshot(
            &CriticalWrite::begin(),
            provider,
            None,
            "one@example.com",
            &CandidateIdentity::OAuth(Some(subject.to_owned())),
            &SecretBytes::new(serde_json::to_vec(credential)?),
            (self.start, reading),
        )?)
    }

    async fn refresh_after(&self, hours: u64) -> Result<()> {
        self.clock.advance(Duration::from_hours(hours));
        let account = self.db.list()?.pop().ok_or("no account")?;
        Ok(self
            .login
            .refresh(&account, &CancellationToken::new())
            .await?)
    }

    fn seen(&self) -> Result<usize> {
        Ok(self.exported()?.as_array().map_or(0, Vec::len))
    }

    fn cause(&self) -> Result<Option<String>> {
        Ok(self.exported()?[0]["cause"].as_str().map(str::to_owned))
    }

    fn exported(&self) -> Result<Value> {
        let (account, at, snapshot) = self.db.snapshots()?.pop().ok_or("no account")?;
        Ok(jackin_usage::export::snapshot_account(
            &account,
            at,
            snapshot.as_ref(),
            self.clock.now().0,
        )["observed_resets"]
            .clone())
    }
}

fn utc(at: i64) -> String {
    Timestamp(at).rfc3339()
}

fn ok(body: &Value) -> Route {
    Route::json(200, &body.to_string())
}

#[tokio::test]
async fn google_and_kimi_need_a_good_plan_reading() -> Result<()> {
    for (good, expected) in [(true, PROVIDER), (false, UNKNOWN)] {
        let mut google = Login::new().await?;
        let end = google.start + 3 * DAY;
        google.add(
            UsageProvider::Antigravity,
            "one@example.com",
            &json!({"product": "antigravity", "access": "access", "refresh": "refresh",
                "expires_at": google.start + WEEK}),
            &json!({"plan": "Google AI Ultra", "plan_read_at": google.start,
                "resources": {"gemini-weekly": window(93.9, end)}}),
        )?;
        let p = Provider::Antigravity;
        let tier = json!({"paidTier": {"id": "g1-ultra-tier"}, "cloudaicompanionProject": "proj"});
        for host in ["production", "daily"] {
            google.server.serve(
                p,
                Method::Post,
                &format!("/{host}/v1internal:loadCodeAssist"),
                if good { ok(&tier) } else { Route::status(500) },
            );
            google.server.serve(
                p,
                Method::Post,
                &format!("/{host}/v1internal:retrieveUserQuotaSummary"),
                ok(&json!({"groups": [{"displayName": "Gemini", "buckets": [
                    {"bucketId": "gemini-weekly", "remainingFraction": 1.0,
                        "resetTime": utc(end)}]}]})),
            );
        }
        google.refresh_after(2).await?;
        assert_eq!(google.cause()?.as_deref(), expected, "Google {good}");
    }

    for (hours, expected) in [(2, PROVIDER), (0, UNKNOWN)] {
        let mut kimi = Login::new().await?;
        let end = kimi.start + 3 * DAY;
        kimi.add(
            UsageProvider::Kimi,
            "one",
            &json!({"region": "cn", "client": "registered", "subject": "one",
                "access": "access", "refresh": "refresh", "expires_at": kimi.start + WEEK}),
            &json!({"plan": "Pro", "planReadAt": kimi.start,
                "resources": {"weekly": window(90.0, end)}}),
        )?;
        let p = Provider::Kimi;
        kimi.server.serve(
            p,
            Method::Get,
            "/coding/v1/me",
            ok(&json!({"user_id": "one", "user_level_name": "Pro"})),
        );
        kimi.server.serve(
            p,
            Method::Get,
            "/coding/v1/usages",
            ok(&json!({"usages": {"limit_7d": {"used_ratio": 0.0, "reset_time": utc(end)}}})),
        );
        kimi.clock.advance(Duration::from_mins(10));
        kimi.refresh_after(hours).await?;
        assert_eq!(kimi.cause()?.as_deref(), expected, "Kimi after {hours} h");
    }
    Ok(())
}

#[tokio::test]
async fn minimax_without_a_plan_name_never_claims_a_gift() -> Result<()> {
    for (kept, expected) in [(true, UNKNOWN), (false, None)] {
        let mut minimax = Login::new().await?;
        let end = minimax.start + 3 * DAY;
        let expires = minimax.start + 20 * DAY;
        minimax.add(
            UsageProvider::MiniMax,
            "one",
            &json!({"region": "global", "client": "registered", "access": "access",
                "refresh": "refresh", "expires_at_ms": (minimax.start + WEEK) * 1000}),
            &json!({"region": "global", "authMethod": "device",
                "resets": [{"id": "7", "kind": "full", "remaining": 1, "expiresAt": expires}],
                "resources": {
                    "general/interval": {"kind": "consumption", "remaining_percent": 10.0,
                        "resets_at": minimax.start + 3 * HOUR},
                    "general/weekly": {"kind": "consumption", "remaining_percent": 10.0,
                        "resets_at": end}}}),
        )?;
        let p = Provider::Minimax;
        minimax.server.serve(
            p,
            Method::Get,
            "/v1/token_plan/remains",
            ok(
                &json!({"base_resp": {"status_code": 0}, "model_remains": [{"model_name": "general",
                "current_interval_remaining_percent": 100, "end_time": (minimax.start + 3 * HOUR) * 1000,
                "current_weekly_remaining_percent": 100, "weekly_end_time": end * 1000}]}),
            ),
        );
        let card = json!({"card_id": "7", "source_type": "gift", "expire_time": expires * 1000,
            "out_biz_no": "biz-7"});
        let cards = if kept { vec![card] } else { Vec::new() };
        minimax.server.serve(
            p,
            Method::Get,
            "/backend/account/reset_card/list?page=1&size=20",
            ok(&json!({"total": cards.len(), "cards": cards, "base_resp": {"status_code": 0}})),
        );
        minimax.refresh_after(2).await?;
        assert_eq!(minimax.cause()?.as_deref(), expected, "card kept: {kept}");
        assert_eq!(minimax.seen()?, usize::from(kept));
    }
    Ok(())
}

#[tokio::test]
async fn a_refresh_with_too_many_models_is_a_failed_refresh() -> Result<()> {
    let mut minimax = Login::new().await?;
    let end = minimax.start + 3 * DAY;
    let reading = json!({"region": "global", "authMethod": "device", "resources": {
        "general/weekly": {"kind": "consumption", "remaining_percent": 10.0, "resets_at": end}}});
    let id = minimax.add(
        UsageProvider::MiniMax,
        "one",
        &json!({"region": "global", "client": "registered", "access": "access",
            "refresh": "refresh", "expires_at_ms": (minimax.start + WEEK) * 1000}),
        &reading,
    )?;
    let models: Vec<Value> = (0..65)
        .map(|number| {
            json!({"model_name": format!("model-{number}"),
                "current_weekly_remaining_percent": 100, "weekly_end_time": end * 1000})
        })
        .collect();
    minimax.server.serve(
        Provider::Minimax,
        Method::Get,
        "/v1/token_plan/remains",
        ok(&json!({"base_resp": {"status_code": 0}, "model_remains": models})),
    );
    minimax.server.serve(
        Provider::Minimax,
        Method::Get,
        "/backend/account/reset_card/list?page=1&size=20",
        ok(&json!({"total": 0, "cards": [], "base_resp": {"status_code": 0}})),
    );
    assert!(minimax.refresh_after(2).await.is_err());
    let failure = minimax.db.failure(id)?.ok_or("no failure recorded")?;
    assert!(failure.message.contains("too many"), "{failure:?}");
    let (_, at, snapshot) = minimax.db.snapshots()?.pop().ok_or("no account")?;
    assert_eq!(at, Some(minimax.start));
    assert_eq!(
        snapshot.ok_or("no reading")?["resources"],
        reading["resources"]
    );
    Ok(())
}

#[tokio::test]
async fn a_status_line_report_is_compared_like_any_other_reading() -> Result<()> {
    let google = Login::new().await?;
    let email = "one@example.com";
    let end = google.start + 3 * DAY;
    let report = |fraction: f64, plan: Option<&str>, at: i64| -> Result<bool> {
        let input = json!({"product": "antigravity", "email": email, "plan_tier": plan,
            "quota": {"gemini-weekly": {"remaining_fraction": fraction, "reset_time": utc(end)}}});
        Ok(receive_antigravity_statusline(
            google.login.database(),
            &serde_json::to_vec(&input)?,
            at,
            MemoryVault::shared(),
        )?)
    };
    let service = google.login.clone();
    let (send, mut prompts) = tokio::sync::mpsc::channel(2);
    let connecting = tokio::spawn(async move {
        service
            .connect_antigravity_statusline(None, send, &CancellationToken::new())
            .await
    });
    let Some(LoginPrompt::Field { reply, .. }) = prompts.recv().await else {
        return Err("missing email prompt".into());
    };
    reply
        .send(Secret::new(email.into()))
        .map_err(|_| "closed prompt")?;
    let Some(LoginPrompt::AntigravityStatusLine { .. }) = prompts.recv().await else {
        return Err("missing status-line command".into());
    };
    assert!(report(0.061, Some("ultra"), google.start)?);
    connecting.await??;

    assert!(report(1.0, None, google.start + HOUR)?);
    google.clock.advance(Duration::from_hours(2));
    assert_eq!(google.cause()?.as_deref(), UNKNOWN);
    assert!(report(0.99, Some("ultra"), google.start + 2 * HOUR)?);
    assert_eq!(google.cause()?.as_deref(), PROVIDER);

    rusqlite::Connection::open(google.login.database())?
        .execute_batch("DROP TRIGGER clear_reset_facts; DROP TABLE reset_facts;")?;
    assert!(report(0.98, Some("ultra"), google.start + 3 * HOUR)?);
    Ok(())
}

#[tokio::test]
async fn an_imported_balance_does_not_hide_a_failed_reading() -> Result<()> {
    let organization = "11111111-1111-4111-8111-111111111111";
    for (fails, expected) in [(true, UNKNOWN), (false, PROVIDER)] {
        let mut claude = Login::new().await?;
        let start = claude.start;
        let reading = |used: f64| {
            json!({"plan": "Max", "resets": [], "confirmed": {"plan": true, "saved_resets": true},
                "resources": {"weekly": window(used, start + 3 * DAY)}})
        };
        let id = claude.add(
            UsageProvider::Claude,
            organization,
            &json!({}),
            &reading(90.0),
        )?;
        let version = claude.db.version(id)?;
        if fails {
            claude.db.record_failure(
                id,
                version,
                start + 60,
                FailureKind::Network,
                None,
                "offline",
            )?;
        }
        claude.clock.advance(Duration::from_mins(10));
        claude
            .login
            .import_browser_snapshot(
                id,
                &serde_json::to_vec(&json!({"source": "browser-snapshot",
                    "identity": organization, "captured_at": claude.clock.now().0,
                    "balance": {"available_minor": 12345, "currency": "USD",
                        "expires_at": start + 30 * DAY}}))?,
            )
            .await?;
        let stored = claude.db.snapshots()?.pop().and_then(|(_, _, body)| body);
        assert_eq!(
            stored.ok_or("no reading")?["resources"][format!("prepaidCredits/{organization}")]["available"],
            12345.0
        );
        claude
            .db
            .put_snapshot(id, version, start + HOUR, &reading(0.0))?;
        claude.clock.advance(Duration::from_hours(1));
        assert_eq!(claude.cause()?.as_deref(), expected, "failed: {fails}");
    }
    Ok(())
}

fn status_line(email: &str, end: i64) -> Value {
    json!({"product": "antigravity", "email": email, "plan_tier": "ultra",
        "quota": {"gemini-weekly": {"remaining_fraction": 0.99, "reset_time": utc(end)}}})
}

fn receive(google: &Login, report: &Value) -> Result<bool> {
    Ok(receive_antigravity_statusline(
        google.login.database(),
        &serde_json::to_vec(report)?,
        google.clock.now().0,
        MemoryVault::shared(),
    )?)
}

async fn connect_status_line(google: &Login, email: &str, report: &Value) -> Result<Uuid> {
    let service = google.login.clone();
    let (send, mut prompts) = tokio::sync::mpsc::channel(2);
    let connecting = tokio::spawn(async move {
        service
            .connect_antigravity_statusline(None, send, &CancellationToken::new())
            .await
    });
    let Some(LoginPrompt::Field { reply, .. }) = prompts.recv().await else {
        return Err("missing email prompt".into());
    };
    reply
        .send(Secret::new(email.into()))
        .map_err(|_| "closed prompt")?;
    let Some(LoginPrompt::AntigravityStatusLine { .. }) = prompts.recv().await else {
        return Err("missing status-line command".into());
    };
    assert!(receive(google, report)?);
    Ok(connecting.await??)
}

#[tokio::test]
async fn a_connection_change_with_too_many_old_windows_starts_without_them() -> Result<()> {
    let google = Login::new().await?;
    let email = "one@example.com";
    let end = google.start + 3 * DAY;
    let resources: serde_json::Map<String, Value> = (0..64)
        .map(|number| (format!("model-{number}/weekly"), window(50.0, end)))
        .collect();
    let mut elsewhere =
        AccountRegistry::with_vault(google.login.database(), MemoryVault::shared())?;
    let id = elsewhere.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        email,
        &CandidateIdentity::OAuth(Some(email.to_owned())),
        &SecretBytes::new(vec![1]),
        (google.start, &json!({"resources": resources})),
    )?;
    google.clock.advance(Duration::from_mins(5));
    let report = status_line(email, end);
    assert_eq!(connect_status_line(&google, email, &report).await?, id);
    google.clock.advance(Duration::from_mins(5));
    assert!(receive(&google, &report)?);
    let (_, at, snapshot) = google.db.snapshots()?.pop().ok_or("no account")?;
    assert_eq!(at, Some(google.start + 600));
    let shown = snapshot.ok_or("no reading")?["resources"].clone();
    assert_eq!(shown.as_object().map(serde_json::Map::len), Some(1));
    Ok(())
}

#[tokio::test]
async fn a_landed_hint_survives_the_change_between_google_connections() -> Result<()> {
    let google = Login::new().await?;
    let email = "one@example.com";
    let (start, end) = (google.start, google.start + 3 * DAY);
    let reading = |used: f64| {
        json!({"plan": "Google AI Ultra", "confirmed": {"plan": true},
            "resources": {"gemini-weekly": window(used, end)}})
    };
    let mut elsewhere =
        AccountRegistry::with_vault(google.login.database(), MemoryVault::shared())?;
    let owner = CandidateIdentity::OAuth(Some(email.to_owned()));
    let id = elsewhere.add_with_snapshot(
        &CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        email,
        &owner,
        &SecretBytes::new(vec![1]),
        (start, &reading(90.0)),
    )?;
    let filter = hinted_for(Provider::Antigravity, &[id], start + 60, start + 10 * HOUR)?;
    let status = |now: i64| -> Result<HintStatus> {
        let view = build(&google.db, &filter, Timestamp(now), 0)?;
        Ok(view.expected_resets.first().ok_or("no hint")?.status)
    };
    assert_eq!(status(start + 60)?, HintStatus::Active);
    elsewhere.put_snapshot(id, elsewhere.version(id)?, start + 120, &reading(0.0))?;
    assert_eq!(status(start + 180)?, HintStatus::Landed);

    google.clock.advance(Duration::from_mins(5));
    let now = google.clock.now().0;
    let report = status_line(email, end);
    assert_eq!(connect_status_line(&google, email, &report).await?, id);
    assert_eq!(status(now + 60)?, HintStatus::Landed);

    let version = elsewhere.version(id)?;
    elsewhere.replace_grant_keeping_reading(
        &CriticalWrite::begin(),
        id,
        version,
        KeptGrant {
            identity: &owner,
            email: None,
            secret: &SecretBytes::new(vec![2]),
            now: now + 60,
            kind: FailureKind::Service,
            retry_after: None,
            message: "unavailable",
        },
    )?;
    assert_eq!(status(now + 120)?, HintStatus::Landed);
    Ok(())
}

#[tokio::test]
async fn google_with_a_banked_reset_leaves_the_cause_open() -> Result<()> {
    let one = json!([{"resetId": "one"}]);
    for (before, after, expected) in [
        (json!([]), json!([]), PROVIDER),
        (one.clone(), json!([]), UNKNOWN),
        (json!([]), one, UNKNOWN),
    ] {
        let mut google = Login::new().await?;
        let end = google.start + 3 * DAY;
        google.add(
            UsageProvider::Antigravity,
            "one@example.com",
            &json!({"product": "antigravity", "access": "access", "refresh": "refresh",
                "expires_at": google.start + WEEK}),
            &json!({"plan": "Google AI Ultra", "resources": {"gemini-weekly": window(50.0, end)}}),
        )?;
        let p = Provider::Antigravity;
        let tier = json!({"paidTier": {"id": "g1-ultra-tier"}, "cloudaicompanionProject": "proj"});
        for (left, banked) in [(0.1, &before), (1.0, &after)] {
            for host in ["production", "daily"] {
                google.server.replace(
                    p,
                    Method::Post,
                    &format!("/{host}/v1internal:loadCodeAssist"),
                    ok(&tier),
                );
                google.server.replace(
                    p,
                    Method::Post,
                    &format!("/{host}/v1internal:retrieveUserQuotaSummary"),
                    ok(
                        &json!({"bankedResets": banked, "groups": [{"displayName": "Gemini",
                        "buckets": [{"bucketId": "gemini-weekly", "remainingFraction": left,
                            "resetTime": utc(end)}]}]}),
                    ),
                );
            }
            google.refresh_after(2).await?;
        }
        assert_eq!(google.cause()?.as_deref(), expected, "{before}, {after}");
    }
    Ok(())
}
