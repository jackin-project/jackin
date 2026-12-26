// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use jackin_core::{Clock, Provider, Secret, SecretBytes};
use jackin_testkit::{FakeClock, Method, Route, UsageServer};
use jackin_usage::accounts::{AccountRegistry, CandidateIdentity, UsageProvider};
use jackin_usage::connected::KeyConnection;
use jackin_usage::onboarding::{LoginError, OwnedLogin};
use jackin_usage::resets::{ClaimOutcome, ResetError, ResetSelection};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Result, Vault};

#[tokio::test]
async fn claude_confirmation_checks_fresh_grant_and_remembers_spent_selection() -> Result<()> {
    static FIRST_CLAUDE_REQUEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let login = OwnedLogin::new(path, server.endpoints(), clock, vault);
    let org = "00000000-0000-4000-8000-0000000000a1";
    let bytes = SecretBytes::new(serde_json::to_vec(&(
        "access",
        Option::<String>::None,
        Option::<i64>::None,
        org,
    ))?);
    let snapshot = json!({"resets":[{"kind":"session","id":"a","remaining":2,"expiresAt":now.0+600,"usable":true,"clears":["five_hour"]}]});
    let id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Claude,
        None,
        "work",
        &CandidateIdentity::OAuth(Some(format!("member/{org}"))),
        &bytes,
        (now.0, &snapshot),
    )?;
    let selection = ResetSelection::from_snapshot(id, UsageProvider::Claude, &snapshot, 0, now)?;
    assert!(selection.description().contains("session"));
    let p = Provider::Claude;
    let grants = "/api/oauth/usage?cedar_ember=1&skip_spend=1";
    let listing = |usable| {
        Route::json(200,&json!({"cedar_ember":{"eligible":true,"next_grant_id":"b","grants":[{"id":"a","resets_left":2,"ends_at":now.0+600,"usable_now":usable,"clears":["five_hour"]}]}}).to_string()).requires_header("authorization","Bearer access")
    };
    server.serve(p, Method::Get, grants, listing(false));
    server.serve(
        p,
        Method::Get,
        &format!("/api/oauth/organizations/{org}/prepaid/credits"),
        Route::json(200, "{}"),
    );
    server.serve(p, Method::Get, "/api/oauth/usage", Route::json(200, "{}"));
    server.serve(
        p,
        Method::Get,
        "/api/oauth/organizations",
        Route::status(403),
    );
    server.serve(
        p,
        Method::Get,
        "/api/oauth/profile",
        Route::json(
            200,
            r#"{"organization":{"organization_type":"claude_max"}}"#,
        ),
    );
    let cancel = CancellationToken::new();
    assert!(matches!(
        login.redeem_reset(selection.clone(), &cancel).await,
        Err(LoginError::Reset(ResetError::Changed))
    ));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    server.replace(p, Method::Get, grants, listing(true));
    let spend = format!("/api/organizations/{org}/reset_rate_limits");
    server.serve(
        p,
        Method::Post,
        &spend,
        Route::status(503)
            .matching_json(|body| {
                body["grant_id"] == "a"
                    && body["request_id"]
                        .as_str()
                        .is_some_and(|id| FIRST_CLAUDE_REQUEST.set(id.to_owned()).is_ok())
            })
            .requires_header("authorization", "Bearer access"),
    );
    login
        .redeem_reset(selection.clone(), &cancel)
        .await
        .expect_err("an ambiguous reset response must not be treated as confirmed");
    let first = FIRST_CLAUDE_REQUEST.get().ok_or("no initial claim")?;
    let mut after = snapshot.clone();
    after["resets"][0]["remaining"] = json!(1);
    let retry = ResetSelection::from_snapshot(id, UsageProvider::Claude, &after, 0, now)?;
    server.replace(p, Method::Get, grants, listing(false));
    server.replace(
        p,
        Method::Post,
        &spend,
        Route::json(200, r#"{"result":"already_used"}"#)
            .requires_json_body(json!({"program":"cedar_ember","grant_id":"a","request_id":first})),
    );
    assert_eq!(
        login.redeem_reset(retry, &cancel).await?,
        ClaimOutcome::Spent
    );
    server.replace(p, Method::Post, &spend, Route::status(500));
    assert_eq!(
        login.redeem_reset(selection, &cancel).await?,
        ClaimOutcome::Spent
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn chatgpt_ambiguous_consume_can_replay_without_selecting_another_credit() -> Result<()> {
    static FIRST_REQUEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let login = OwnedLogin::new(path, server.endpoints(), clock, vault);
    let bytes = SecretBytes::new(serde_json::to_vec(&(
        "scoped",
        Option::<String>::None,
        Option::<i64>::None,
        "workspace",
    ))?);
    let expiry = now.0 + 1000;
    let snap = json!({"resets":[{"kind":"full","remaining":1,"expiresAt":expiry,"usable":true}]});
    let id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "work",
        &CandidateIdentity::OAuth(Some("workspace/member".into())),
        &bytes,
        (now.0, &snap),
    )?;
    let selection = ResetSelection::from_snapshot(id, UsageProvider::ChatGpt, &snap, 0, now)?;
    let p = Provider::Codex;
    let list = "/backend-api/wham/rate-limit-reset-credits";
    let post = format!("{list}/consume");
    let headers = |route: Route| {
        route
            .requires_header("chatgpt-account-id", "workspace")
            .requires_header("originator", "Codex Desktop")
    };
    server.serve(
        p,
        Method::Get,
        list,
        headers(Route::json(
            200,
            &json!({"available_count":1,"credits":[{"id":"credit","expires_at":expiry}]})
                .to_string(),
        )),
    );
    server.serve(
        p,
        Method::Post,
        &post,
        headers(Route::status(503).matching_json(|v| {
            v["credit_id"] == "credit"
                && v["redeem_request_id"]
                    .as_str()
                    .is_some_and(|s| FIRST_REQUEST.set(s.to_owned()).is_ok())
        })),
    );
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/usage",
        Route::json(200, r#"{"rate_limit_reset_credits":{"available_count":0}}"#),
    );
    server.serve(p,Method::Get,"/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-03&end_date=2026-01-01&group_by=day&workspace_user=true",Route::json(200,r#"{"data":[]}"#));
    server.serve(p,Method::Get,"/backend-api/wham/analytics/daily-workspace-usage-counts?start_date=2025-12-31&end_date=2026-01-01&group_by=day&workspace_user=true",Route::json(200,r#"{"data":[]}"#));
    let cancel = CancellationToken::new();
    server.replace(p,Method::Get,list,headers(Route::json(200,&json!({"available_count":2,"credits":[{"id":"other","expires_at":expiry},{"id":"credit","expires_at":expiry}]}).to_string())));
    assert!(matches!(
        login.redeem_reset(selection.clone(), &cancel).await,
        Err(LoginError::Reset(ResetError::Changed))
    ));
    assert!(FIRST_REQUEST.get().is_none());
    server.replace(
        p,
        Method::Get,
        list,
        headers(Route::json(
            200,
            &json!({"available_count":1,"credits":[{"id":"credit","expires_at":expiry}]})
                .to_string(),
        )),
    );
    login
        .redeem_reset(selection.clone(), &cancel)
        .await
        .expect_err("an ambiguous credit response must not be treated as confirmed");
    server.replace(
        p,
        Method::Get,
        list,
        headers(Route::json(200, r#"{"available_count":0,"credits":[]}"#)),
    );
    server.replace(
        p,
        Method::Post,
        &post,
        headers(Route::json(200, r#"{"code":"already_redeemed"}"#)
            .requires_json_body(json!({"credit_id":"credit","redeem_request_id":FIRST_REQUEST.get().ok_or("missing credit selection")?}))),
    );
    assert_eq!(
        login.redeem_reset(selection, &cancel).await?,
        ClaimOutcome::Spent
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn zai_earliest_reset_is_rechecked_and_ambiguous_claim_is_never_retried() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let endpoints = server.endpoints();
    let login = OwnedLogin::new(path, endpoints.clone(), clock, vault);
    let key = Secret::new("plan-only".into());
    let p = Provider::Zai;
    server.serve(
        p,
        Method::Get,
        "/api/monitor/usage/quota/limit",
        Route::json(200, r#"{"success":true,"code":200,"data":{"limits":[]}}"#),
    );
    server.serve(
        p,
        Method::Get,
        "/api/biz/subscription/list",
        Route::json(200, r#"{"data":[{"productName":"GLM Coding Plan"}]}"#),
    );
    server.serve(
        p,
        Method::Get,
        "/api/biz/boosterPack/usage/remaining",
        Route::json(200, r#"{"success":true,"data":{}}"#),
    );
    let list = "/api/biz/customer-package-reset/list?targetType=PERSONAL";
    let record = |id, unit: &str| json!({"available":true,"recordId":id,"grantType":"monthly","expireTime":format!("2026-01-01 {unit}:00:00")});
    let listing = |session: Value| {
        Route::json(200,&json!({"success":true,"data":{"fiveHourResets":session,"weekResets":[record(3,"10")]}}).to_string())
    };
    server.serve(
        p,
        Method::Get,
        list,
        listing(json!([record(1, "09"), record(2, "12")])),
    );
    let snapshot = KeyConnection::Zai
        .read_with_policy(&endpoints, &key, now, None, false)
        .await?;
    let id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Zai,
        None,
        "work",
        &CandidateIdentity::api_key(&key),
        &KeyConnection::Zai.encode(&key)?,
        (now.0, &snapshot),
    )?;
    assert_eq!(snapshot["resets"][0]["expiresAt"], now.0 + 3600);
    assert_eq!(snapshot["resources"]["rateLimitResets"]["available"], 3);
    ResetSelection::from_snapshot(id, UsageProvider::Zai, &snapshot, 2, now)
        .expect_err("selection must reject an unavailable reset index");
    let selection = ResetSelection::from_snapshot(id, UsageProvider::Zai, &snapshot, 0, now)?;
    let cancel = CancellationToken::new();
    server.replace(
        p,
        Method::Get,
        list,
        listing(json!([record(0, "09"), record(1, "09")])),
    );
    assert!(matches!(
        login.redeem_reset(selection.clone(), &cancel).await,
        Err(LoginError::Reset(ResetError::Changed))
    ));
    server.replace(p, Method::Get, list, listing(json!([record(1, "09")])));
    let spend = "/api/biz/customer-package-reset/use";
    server.serve(p, Method::Post, spend, Route::status(500));
    login
        .redeem_reset(selection.clone(), &cancel)
        .await
        .expect_err("an ambiguous reset response must not be treated as confirmed");
    server.replace(
        p,
        Method::Post,
        spend,
        Route::json(200, r#"{"success":true}"#),
    );
    assert!(matches!(
        login.redeem_reset(selection, &cancel).await,
        Err(LoginError::Reset(ResetError::Unconfirmed))
    ));
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

#[tokio::test]
async fn mirrored_claude_claim_uses_hub_login_and_verified_organization() -> Result<()> {
    const ORG: &str = "00000000-0000-4000-8000-0000000000a1";
    const PROFILE: &str = "https://api.anthropic.com/api/oauth/profile";
    const GRANTS: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1";
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let login = OwnedLogin::new(path, server.endpoints(), clock, vault);
    let p = Provider::Claude;
    server.serve(
        p,
        Method::Get,
        "/v0/management/auth-files",
        Route::json(
            200,
            r#"{"files":[{"id":"login","provider":"claude","auth_index":"slot","email":"work"}]}"#,
        )
        .requires_header("authorization", "Bearer hub-key"),
    );
    let cancel = CancellationToken::new();
    login
        .connect_hub(
            &server.provider_base(p),
            &Secret::new("hub-key".into()),
            None,
            &cancel,
        )
        .await?;
    let mirror = db.list()?.pop().ok_or("no mirror")?;
    let endpoint = "/v0/management/api-call";
    let upstream = |body: Value, check: fn(&Value) -> bool| {
        Route::json(
            200,
            &json!({"status_code":200,"header":{},"body":body.to_string()}).to_string(),
        )
        .requires_header("authorization", "Bearer hub-key")
        .matching_json(check)
    };
    let expiry = now.0 + 900;
    server.serve(
        p,
        Method::Post,
        endpoint,
        upstream(json!({"organization":{"uuid":ORG}}), |v| {
            v["url"] == PROFILE
                && v["method"] == "GET"
                && v["auth_index"] == "slot"
                && v["header"]["Authorization"] == "Bearer $TOKEN$"
        }),
    );
    server.serve(p,Method::Post,endpoint,upstream(json!({"cedar_ember":{"eligible":true,"grants":[{"id":"g","type":"weekly","resets_left":1,"ends_at":expiry,"usable_now":true}]}}),|v|v["url"]==GRANTS && v["method"]=="GET"));
    server.serve(
        p,
        Method::Post,
        endpoint,
        upstream(json!([{"uuid":ORG,"name":"Primary"}]), |v| {
            v["url"] == "https://api.anthropic.com/api/oauth/organizations" && v["method"] == "GET"
        }),
    );
    server.serve(p,Method::Post,endpoint,upstream(json!({}),|v|v["url"]=="https://api.anthropic.com/api/oauth/organizations/00000000-0000-4000-8000-0000000000a1/prepaid/credits" && v["method"]=="GET"));
    server.serve(p,Method::Post,endpoint,upstream(json!({"result":"reset"}),|v|{
        let payload=v["data"].as_str().and_then(|s|serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null);
        v["url"]=="https://api.anthropic.com/api/organizations/00000000-0000-4000-8000-0000000000a1/reset_rate_limits" && v["method"]=="POST" && v["auth_index"]=="slot" && v["header"]["Authorization"]=="Bearer $TOKEN$" && payload["program"]=="cedar_ember" && payload["grant_id"]=="g" && payload["request_id"].as_str().is_some_and(|s|Uuid::parse_str(s).is_ok())
    }));
    server.serve(
        p,
        Method::Post,
        endpoint,
        upstream(json!({"seven_day":{"utilization":0}}), |v| {
            v["url"] == "https://api.anthropic.com/api/oauth/usage" && v["method"] == "GET"
        }),
    );
    login.refresh(&mirror, &cancel).await?;
    let snap = db
        .snapshots()?
        .pop()
        .and_then(|(_, _, s)| s)
        .ok_or("missing mirror inventory")?;
    let selection = ResetSelection::from_snapshot(mirror.id, mirror.provider, &snap, 0, now)?;
    assert_eq!(
        login.redeem_reset(selection, &cancel).await?,
        ClaimOutcome::Spent
    );
    assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
    Ok(())
}

const MINIMAX_CARDS: &str = "/backend/account/reset_card/list?page=1&size=20";
const MINIMAX_USE: &str = "/backend/account/reset_card/use";
const MINIMAX_PLAN: &str = r#"{"base_resp":{"status_code":0},"model_remains":[{"model_name":"general","current_interval_remaining_percent":50,"end_time":1767243600000}]}"#;
const MINIMAX_SOURCE: &str = "mcode_inner_privilege";
const MINIMAX_OUT_BIZ_NO: &str = "biz-3176743";

fn minimax_card(id: &str, expiry_seconds: i64) -> String {
    format!(
        r#"{{"cards":[{{"card_id":"{id}","source_type":"{MINIMAX_SOURCE}","expire_time":{expiry_seconds}000,"out_biz_no":"{MINIMAX_OUT_BIZ_NO}"}}],"total":1,"base_resp":{{"status_code":0}}}}"#
    )
}

fn minimax_use_body(body: &Value) -> bool {
    body["source_type"] == MINIMAX_SOURCE && body["out_biz_no"] == MINIMAX_OUT_BIZ_NO
}

struct MinimaxClaim {
    _dir: tempfile::TempDir,
    db: AccountRegistry,
    server: UsageServer,
    login: OwnedLogin,
    id: Uuid,
    snapshot: Value,
}

async fn minimax_claim(card_id: &str, listing: &str) -> Result<MinimaxClaim> {
    minimax_claim_in("global", card_id, listing).await
}

async fn minimax_claim_in(
    credential_region: &str,
    card_id: &str,
    listing: &str,
) -> Result<MinimaxClaim> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let login = OwnedLogin::new(path, server.endpoints(), clock, vault);
    let p = Provider::Minimax;
    let expiry = now.0 + 86_400;
    let credential = SecretBytes::new(serde_json::to_vec(&json!({
        "region":credential_region,"client":"registered-client","access":"card-access",
        "refresh":"renew","expires_at_ms":1893456000000_i64
    }))?);
    let row = json!({"id":card_id,"kind":"full","region":"global","remaining":1,"usable":true,
        "expiresAt":expiry,"sourceType":MINIMAX_SOURCE,"outBizNo":MINIMAX_OUT_BIZ_NO});
    let snapshot = json!({"region":"global","authMethod":"device","resets":[row],
        "resources":{"rateLimitResets":{"kind":"balance","unit":"resets","available":1}}});
    let id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::MiniMax,
        None,
        "work",
        &CandidateIdentity::OAuth(None),
        &credential,
        (now.0, &snapshot),
    )?;
    server.serve(
        p,
        Method::Get,
        "/v1/token_plan/remains",
        Route::json(200, MINIMAX_PLAN).requires_header("authorization", "Bearer card-access"),
    );
    server.serve(
        p,
        Method::Get,
        MINIMAX_CARDS,
        Route::json(200, listing).requires_header("authorization", "Bearer card-access"),
    );
    Ok(MinimaxClaim {
        _dir: temp,
        db,
        server,
        login,
        id,
        snapshot,
    })
}

#[tokio::test]
async fn minimax_claim_sends_the_card_and_settles_success_as_spent() -> Result<()> {
    let now = FakeClock::new().now();
    let expiry = now.0 + 86_400;
    let f = minimax_claim("3176743", &minimax_card("3176743", expiry)).await?;
    let selection =
        ResetSelection::from_snapshot(f.id, UsageProvider::MiniMax, &f.snapshot, 0, now)?;
    let description = selection.description();
    assert!(description.contains("Full"), "{description}");
    assert!(
        description.contains(&jackin_core::Timestamp(expiry).rfc3339()),
        "{description}"
    );
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        MINIMAX_USE,
        Route::json(200, r#"{"outcome":"SUCCESS"}"#)
            .requires_header("authorization", "Bearer card-access")
            .matching_json(minimax_use_body),
    );
    let held = f.server.hold(Provider::Minimax, Method::Post, MINIMAX_USE);
    let swap = async {
        held.arrived().await;
        f.server.replace(
            Provider::Minimax,
            Method::Get,
            MINIMAX_CARDS,
            Route::json(
                200,
                r#"{"cards":[],"total":0,"base_resp":{"status_code":0}}"#,
            )
            .requires_header("authorization", "Bearer card-access"),
        );
        held.release();
    };
    let cancel = CancellationToken::new();
    let (outcome, ()) = tokio::join!(f.login.redeem_reset(selection, &cancel), swap);
    assert_eq!(outcome?, ClaimOutcome::Spent);
    let snap =
        f.db.snapshots()?
            .into_iter()
            .find(|(row, _, _)| row.id == f.id)
            .and_then(|(_, _, v)| v)
            .ok_or("missing refreshed snapshot")?;
    assert!(snap["resets"].as_array().is_none_or(Vec::is_empty));
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn minimax_not_found_is_no_credit_and_lock_busy_is_unavailable_now() -> Result<()> {
    let now = FakeClock::new().now();
    let expiry = now.0 + 86_400;
    let f = minimax_claim("3176743", &minimax_card("3176743", expiry)).await?;
    let selection =
        ResetSelection::from_snapshot(f.id, UsageProvider::MiniMax, &f.snapshot, 0, now)?;
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        MINIMAX_USE,
        Route::json(200, r#"{"outcome":"NOT_FOUND"}"#)
            .requires_header("authorization", "Bearer card-access")
            .matching_json(minimax_use_body),
    );
    let cancel = CancellationToken::new();
    assert_eq!(
        f.login.redeem_reset(selection.clone(), &cancel).await?,
        ClaimOutcome::NoCredit
    );
    f.server.replace(
        Provider::Minimax,
        Method::Post,
        MINIMAX_USE,
        Route::json(200, r#"{"outcome":"LOCK_BUSY"}"#)
            .requires_header("authorization", "Bearer card-access")
            .matching_json(minimax_use_body),
    );
    assert_eq!(
        f.login.redeem_reset(selection, &cancel).await?,
        ClaimOutcome::UnavailableNow { until: None }
    );
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn an_unknown_minimax_outcome_stays_unconfirmed_and_a_retry_settles_as_spent() -> Result<()> {
    let now = FakeClock::new().now();
    let expiry = now.0 + 86_400;
    let f = minimax_claim("3176743", &minimax_card("3176743", expiry)).await?;
    let selection =
        ResetSelection::from_snapshot(f.id, UsageProvider::MiniMax, &f.snapshot, 0, now)?;
    let pending = Route::json(200, r#"{"outcome":"SURPRISE"}"#)
        .requires_header("authorization", "Bearer card-access")
        .matching_json(minimax_use_body);
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        MINIMAX_USE,
        pending.clone(),
    );
    let cancel = CancellationToken::new();
    assert_eq!(
        f.login.redeem_reset(selection.clone(), &cancel).await?,
        ClaimOutcome::Unconfirmed
    );
    f.server.replace(
        Provider::Minimax,
        Method::Post,
        MINIMAX_USE,
        Route::json(200, r#"{"outcome":"SUCCESS"}"#)
            .requires_header("authorization", "Bearer card-access")
            .matching_json(minimax_use_body),
    );
    assert_eq!(
        f.login.redeem_reset(selection, &cancel).await?,
        ClaimOutcome::Spent
    );
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_minimax_claim_settles_through_a_replay_when_the_card_is_gone() -> Result<()> {
    let now = FakeClock::new().now();
    let expiry = now.0 + 86_400;
    let f = minimax_claim("3176743", &minimax_card("3176743", expiry)).await?;
    let selection =
        ResetSelection::from_snapshot(f.id, UsageProvider::MiniMax, &f.snapshot, 0, now)?;
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        MINIMAX_USE,
        Route::json(200, r#"{"outcome":"SURPRISE"}"#)
            .requires_header("authorization", "Bearer card-access")
            .matching_json(minimax_use_body),
    );
    let cancel = CancellationToken::new();
    assert_eq!(
        f.login.redeem_reset(selection.clone(), &cancel).await?,
        ClaimOutcome::Unconfirmed
    );
    f.server.replace(
        Provider::Minimax,
        Method::Get,
        MINIMAX_CARDS,
        Route::json(
            200,
            r#"{"cards":[],"total":0,"base_resp":{"status_code":0}}"#,
        )
        .requires_header("authorization", "Bearer card-access"),
    );
    f.server.replace(
        Provider::Minimax,
        Method::Post,
        MINIMAX_USE,
        Route::json(200, r#"{"outcome":"REPLAYED"}"#)
            .requires_header("authorization", "Bearer card-access")
            .matching_json(minimax_use_body),
    );
    assert_eq!(
        f.login.redeem_reset(selection, &cancel).await?,
        ClaimOutcome::Spent
    );
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_claim_for_a_row_in_another_region_than_the_credential_is_changed_without_a_request()
-> Result<()> {
    let now = FakeClock::new().now();
    let expiry = now.0 + 86_400;
    let f = minimax_claim_in("cn", "3176743", &minimax_card("3176743", expiry)).await?;
    let selection =
        ResetSelection::from_snapshot(f.id, UsageProvider::MiniMax, &f.snapshot, 0, now)?;
    assert!(matches!(
        f.login
            .redeem_reset(selection, &CancellationToken::new())
            .await,
        Err(LoginError::Reset(ResetError::Changed))
    ));
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_minimax_row_that_is_not_a_full_reset_is_not_selectable() -> Result<()> {
    let now = FakeClock::new().now();
    let row = json!({"id":"3176743","kind":"weekly","region":"global","remaining":1,"usable":true,
        "expiresAt":now.0 + 86_400,"sourceType":MINIMAX_SOURCE,"outBizNo":MINIMAX_OUT_BIZ_NO});
    let snapshot = json!({"resets":[row]});
    assert!(matches!(
        ResetSelection::from_snapshot(Uuid::nil(), UsageProvider::MiniMax, &snapshot, 0, now),
        Err(ResetError::Ineligible)
    ));
    Ok(())
}

#[tokio::test]
async fn a_minimax_row_without_an_out_biz_no_is_not_selectable_and_a_missing_card_is_changed()
-> Result<()> {
    let now = FakeClock::new().now();
    let expiry = now.0 + 86_400;
    let f = minimax_claim("3176743", &minimax_card("3176743", expiry)).await?;
    let mut naked = f.snapshot.clone();
    naked["resets"][0]
        .as_object_mut()
        .ok_or("row")?
        .remove("outBizNo");
    assert!(matches!(
        ResetSelection::from_snapshot(f.id, UsageProvider::MiniMax, &naked, 0, now),
        Err(ResetError::Ineligible)
    ));
    f.server.replace(
        Provider::Minimax,
        Method::Get,
        MINIMAX_CARDS,
        Route::json(
            200,
            r#"{"cards":[],"total":0,"base_resp":{"status_code":0}}"#,
        )
        .requires_header("authorization", "Bearer card-access"),
    );
    let selection =
        ResetSelection::from_snapshot(f.id, UsageProvider::MiniMax, &f.snapshot, 0, now)?;
    assert!(matches!(
        f.login
            .redeem_reset(selection, &CancellationToken::new())
            .await,
        Err(LoginError::Reset(ResetError::Changed))
    ));
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_reset_claimed_here_is_no_gift_while_the_provider_still_lists_it() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("usage/accounts.db");
    let vault = Arc::new(Vault::default());
    let mut db = AccountRegistry::with_vault(&path, Arc::<Vault>::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let now = clock.now();
    let login = OwnedLogin::new(path, server.endpoints(), clock, vault);
    let bytes = SecretBytes::new(serde_json::to_vec(&(
        "scoped",
        Option::<String>::None,
        Option::<i64>::None,
        "workspace",
    ))?);
    let expiry = now.0 + 10 * 86_400;
    let week_ends = now.0 + 3 * 86_400;
    let before = json!({"plan": "Pro 200",
        "resets": [{"kind": "full", "id": "credit", "remaining": 1, "expiresAt": expiry, "usable": true}],
        "resources": {
            "weekly": {"kind": "consumption", "unit": "percent", "limit": 100.0, "used": 90.0,
                "resets_at": week_ends, "window_seconds": 604_800},
            "rateLimitResets": {"kind": "balance", "unit": "resets", "available": 1}}});
    let id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "work",
        &CandidateIdentity::OAuth(Some("workspace/member".into())),
        &bytes,
        (now.0 - 600, &before),
    )?;
    let store = rusqlite::Connection::open(login.database())?;
    let mut mirrors = Vec::new();
    for (provider, email, cause) in [
        (UsageProvider::ChatGpt, "ONE@example.com", "unknown"),
        (UsageProvider::ChatGpt, "two@example.com", "provider"),
        (UsageProvider::Claude, "one@example.com", "provider"),
    ] {
        let mirror = db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            provider,
            None,
            email,
            &CandidateIdentity::OAuth(Some(email.to_owned())),
            &bytes,
            (now.0 - 600, &before),
        )?;
        mirrors.push((mirror, email, cause));
    }
    for (account, email) in mirrors
        .iter()
        .map(|(account, email, _)| (*account, *email))
        .chain([(id, "one@example.com")])
    {
        store.execute(
            "UPDATE accounts SET email=?1 WHERE id=?2",
            [email.to_owned(), account.to_string()],
        )?;
    }
    let selection = ResetSelection::from_snapshot(id, UsageProvider::ChatGpt, &before, 0, now)?;
    let p = Provider::Codex;
    let list = "/backend-api/wham/rate-limit-reset-credits";
    let still_listed = json!({"available_count": 1, "credits": [{"id": "credit",
        "status": "available", "expires_at": expiry}]});
    server.serve(
        p,
        Method::Get,
        list,
        Route::json(200, &still_listed.to_string()),
    );
    server.serve(
        p,
        Method::Post,
        &format!("{list}/consume"),
        Route::json(200, r#"{"code":"already_redeemed"}"#),
    );
    let usage = json!({"plan_type": "pro", "rate_limit_reset_credits": still_listed,
        "rate_limit": {"primary_window": {"limit_window_seconds": 604_800, "used_percent": 0,
            "reset_at": week_ends}}});
    server.serve(
        p,
        Method::Get,
        "/backend-api/wham/usage",
        Route::json(200, &usage.to_string()),
    );
    for start in ["2025-12-03", "2025-12-31"] {
        server.serve(
            p,
            Method::Get,
            &format!("/backend-api/wham/analytics/daily-workspace-usage-counts?start_date={start}&end_date=2026-01-01&group_by=day&workspace_user=true"),
            Route::json(200, r#"{"data":[]}"#),
        );
    }
    assert_eq!(
        login
            .redeem_reset(selection, &CancellationToken::new())
            .await?,
        ClaimOutcome::Spent
    );
    let cause = |db: &AccountRegistry, id| -> Result<Value> {
        for (account, fetched_at, snapshot) in db.snapshots()? {
            if account.id == id {
                let exported = jackin_usage::export::snapshot_account(
                    &account,
                    fetched_at,
                    snapshot.as_ref(),
                    now.0 + 120,
                );
                return Ok(exported["observed_resets"][0]["cause"].clone());
            }
        }
        Err("no such account".into())
    };
    assert_eq!(cause(&db, id)?, "unknown");
    let late = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::ChatGpt,
        None,
        "added after the claim",
        &CandidateIdentity::OAuth(Some("late".into())),
        &bytes,
        (now.0, &before),
    )?;
    store.execute(
        "UPDATE accounts SET email='one@example.com' WHERE id=?1",
        [late.to_string()],
    )?;
    mirrors.push((late, "added after the claim", "unknown"));
    db.remove(id)?;
    let mut after = before.clone();
    after["resources"]["weekly"]["used"] = json!(0.0);
    after["confirmed"] = json!({"plan": true, "saved_resets": true});
    for (mirror, _, _) in &mirrors {
        db.put_snapshot(*mirror, db.version(*mirror)?, now.0 + 60, &after)?;
    }
    for (mirror, name, expected) in mirrors {
        assert_eq!(cause(&db, mirror)?, expected, "{name}");
    }
    Ok(())
}
