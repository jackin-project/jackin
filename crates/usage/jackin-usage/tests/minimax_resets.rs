// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use jackin_core::{Provider, Secret, Timestamp};
use jackin_testkit::{FakeClock, MemoryVault, Method, Route, UsageServer};
use jackin_usage::accounts::{AccountRegistry, UsageProvider};
use jackin_usage::onboarding::{LoginPrompt, OwnedLogin, UsageAuth};
use jackin_usage::resets::{ClaimOutcome, ResetSelection};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const NOW: i64 = 1_767_225_600;
const USE_PATH: &str = "/backend/account/reset_card/use";
static GRANT_LOCK_ROOT: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);
static TOKEN_POSTS: AtomicUsize = AtomicUsize::new(0);
const PLAN_PATH: &str = "/v1/token_plan/remains";
const CARDS_PATH: &str = "/backend/account/reset_card/list?page=1&size=20";
const PLAN_BODY: &str = r#"{"base_resp":{"status_code":0},"model_remains":[{"model_name":"general","current_interval_remaining_percent":50,"end_time":1767243600000}]}"#;
const GRANTED: &str = r#"{"status":"success","access_token":"card-access","refresh_token":"renew","expired_in":1893456000000}"#;

fn card(id: &str, expiry_ms: i64) -> String {
    format!(
        r#"{{"card_id":"{id}","source_type":"mcode_inner_privilege","expire_time":{expiry_ms},"out_biz_no":"biz-{id}"}}"#
    )
}

fn card_list(cards: &[String], total: usize) -> String {
    format!(
        r#"{{"cards":[{}],"total":{total},"base_resp":{{"status_code":0}}}}"#,
        cards.join(",")
    )
}

fn listed(body: &str) -> Route {
    Route::json(200, body).requires_header("authorization", "Bearer card-access")
}

fn device_code(bytes: &[u8]) -> Value {
    let fields: HashMap<String, String> = url::form_urlencoded::parse(bytes).into_owned().collect();
    if fields["scope"] != "openid profile coding_plan" || fields["client_id"] != "registered-client"
    {
        return json!({});
    }
    json!({"state":fields["state"],"user_code":"USER","verification_uri":"https://account.minimax.io/confirm","expired_in":1893456000000_i64,"interval":1})
}

struct Fixture {
    _dir: tempfile::TempDir,
    server: UsageServer,
    clock: Arc<FakeClock>,
    db: AccountRegistry,
    login: OwnedLogin,
}

async fn fixture() -> Result<Fixture> {
    opened(None).await
}

async fn opened(host: Option<std::path::PathBuf>) -> Result<Fixture> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("usage/accounts.db");
    let vault = MemoryVault::shared();
    let db = AccountRegistry::with_vault(&path, Arc::clone(&vault))?;
    let server = UsageServer::start().await?;
    let clock = Arc::new(FakeClock::new());
    let login = OwnedLogin::new(
        path,
        server.endpoints(),
        Arc::<FakeClock>::clone(&clock),
        vault,
    );
    let login = match host {
        Some(root) => login.with_minimax_host(root),
        None => login,
    };
    Ok(Fixture {
        _dir: dir,
        server,
        clock,
        db,
        login,
    })
}

fn serve_device_flow(server: &UsageServer, cards: &str) {
    let p = Provider::Minimax;
    server.serve(
        p,
        Method::Post,
        "/oauth2/device/code",
        Route::status(200).responding_with(device_code),
    );
    server.serve(p, Method::Post, "/oauth2/token", Route::json(200, GRANTED));
    server.serve(
        p,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer card-access"),
    );
    server.serve(p, Method::Get, CARDS_PATH, listed(cards));
}

async fn drive_device(login: &OwnedLogin) -> Result<Uuid> {
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let prompts = async {
        for answer in ["user@example.com", "registered-client"] {
            let Some(LoginPrompt::Field { reply, .. }) = rx.recv().await else {
                return Err("expected a field prompt");
            };
            reply
                .send(Secret::new(answer.into()))
                .map_err(|_| "closed")?;
        }
        let Some(LoginPrompt::Device { code, .. }) = rx.recv().await else {
            return Err("expected device code");
        };
        if code.expose() != "USER" {
            return Err("wrong code");
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::time::resume();
        Ok(())
    };
    let (result, ui) = tokio::join!(
        login.connect_with_auth(
            UsageProvider::MiniMax,
            Some(UsageAuth::Device),
            Some("global"),
            None,
            tx,
            &cancel
        ),
        prompts
    );
    ui?;
    Ok(result?)
}

async fn drive_key(login: &OwnedLogin) -> Result<Uuid> {
    drive_secret(login, "plan-key").await
}

async fn drive_secret(login: &OwnedLogin, secret: &str) -> Result<Uuid> {
    let secret = secret.to_owned();
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let prompts = async {
        let Some(LoginPrompt::Field { reply, .. }) = rx.recv().await else {
            return Err("expected email prompt");
        };
        reply
            .send(Secret::new("user@example.com".into()))
            .map_err(|_| "closed")?;
        let Some(LoginPrompt::Key { reply, .. }) = rx.recv().await else {
            return Err("expected key prompt");
        };
        reply.send(Secret::new(secret)).map_err(|_| "closed")?;
        Ok(())
    };
    let (result, ui) = tokio::join!(
        login.connect_with_auth(
            UsageProvider::MiniMax,
            None,
            Some("global"),
            None,
            tx,
            &cancel
        ),
        prompts
    );
    ui?;
    Ok(result?)
}

fn snapshot(db: &AccountRegistry, id: Uuid) -> Result<Value> {
    db.snapshots()?
        .into_iter()
        .find(|(row, _, _)| row.id == id)
        .and_then(|(_, _, payload)| payload)
        .ok_or_else(|| "missing snapshot".into())
}

fn account_row(db: &AccountRegistry, id: Uuid) -> Result<jackin_usage::accounts::ConnectedAccount> {
    db.list()?
        .into_iter()
        .find(|row| row.id == id)
        .ok_or_else(|| "missing account".into())
}

#[tokio::test]
async fn a_device_account_records_one_unexpired_card_as_a_full_reset_row() -> Result<()> {
    let f = fixture().await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    serve_device_flow(&f.server, &cards);
    let id = drive_device(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    let row = &snap["resets"][0];
    assert_eq!(row["id"], "3176743");
    assert_eq!(row["kind"], "full");
    assert_eq!(row["region"], "global");
    assert_eq!(row["remaining"], 1);
    assert_eq!(row["usable"], true);
    assert_eq!(row["expiresAt"], NOW + 86_400);
    assert_eq!(row["sourceType"], "mcode_inner_privilege");
    assert_eq!(row["outBizNo"], "biz-3176743");
    assert_eq!(snap["secondaryReadAt"].as_i64(), Some(NOW));
    assert_eq!(snap["resources"]["rateLimitResets"]["available"], 1);
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_refresh_within_the_hour_keeps_the_row_until_a_manual_refresh() -> Result<()> {
    let f = fixture().await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    serve_device_flow(&f.server, &cards);
    let id = drive_device(&f.login).await?;
    let before = snapshot(&f.db, id)?;
    let replaced = card_list(&[card("9999", (NOW + 172_800) * 1000)], 1);
    f.server.replace(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        listed(&replaced),
    );
    f.clock.advance(Duration::from_secs(400));
    let row = account_row(&f.db, id)?;
    let outcome = f
        .login
        .refresh_outcome(&row, false, &CancellationToken::new())
        .await?;
    assert!(outcome.is_none(), "the scheduled refresh was skipped");
    let after = snapshot(&f.db, id)?;
    assert_eq!(after["resets"], before["resets"]);
    assert_eq!(after["secondaryReadAt"], before["secondaryReadAt"]);
    f.clock.advance(Duration::from_secs(31));
    f.login.refresh(&row, &CancellationToken::new()).await?;
    let manual = snapshot(&f.db, id)?;
    assert_eq!(manual["resets"][0]["id"], "9999");
    assert_eq!(manual["resources"]["rateLimitResets"]["available"], 1);
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_key_connection_never_requests_the_card_list() -> Result<()> {
    let f = fixture().await?;
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    assert!(snap.get("resets").is_none());
    assert!(snap["resources"]["rateLimitResets"].is_null());
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_failing_card_list_keeps_the_earlier_row_and_its_read_time() -> Result<()> {
    let f = fixture().await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    serve_device_flow(&f.server, &cards);
    let id = drive_device(&f.login).await?;
    let before = snapshot(&f.db, id)?;
    assert_eq!(before["resets"][0]["id"], "3176743");
    f.server.replace(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::status(500).requires_header("authorization", "Bearer card-access"),
    );
    f.clock.advance(Duration::from_secs(400));
    f.login
        .refresh(&account_row(&f.db, id)?, &CancellationToken::new())
        .await?;
    let snap = snapshot(&f.db, id)?;
    assert_eq!(snap["resets"][0]["id"], "3176743");
    assert_eq!(snap["secondaryReadAt"], before["secondaryReadAt"]);
    assert_eq!(snap["resources"]["rateLimitResets"]["available"], 1);
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_card_list_rejected_with_400_keeps_the_row_and_stamps_the_read() -> Result<()> {
    let f = fixture().await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    serve_device_flow(&f.server, &cards);
    let id = drive_device(&f.login).await?;
    assert_eq!(snapshot(&f.db, id)?["resets"][0]["id"], "3176743");
    f.server.replace(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::status(400).requires_header("authorization", "Bearer card-access"),
    );
    f.clock.advance(Duration::from_secs(400));
    f.login
        .refresh(&account_row(&f.db, id)?, &CancellationToken::new())
        .await?;
    let snap = snapshot(&f.db, id)?;
    assert_eq!(snap["resets"][0]["id"], "3176743");
    assert_eq!(snap["secondaryReadAt"].as_i64(), Some(NOW + 400));
    assert_eq!(snap["resources"]["rateLimitResets"]["available"], 1);
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_rejected_card_list_never_writes_a_resets_key() -> Result<()> {
    let f = fixture().await?;
    let p = Provider::Minimax;
    f.server.serve(
        p,
        Method::Post,
        "/oauth2/device/code",
        Route::status(200).responding_with(device_code),
    );
    f.server
        .serve(p, Method::Post, "/oauth2/token", Route::json(200, GRANTED));
    f.server.serve(
        p,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer card-access"),
    );
    f.server.serve(
        p,
        Method::Get,
        CARDS_PATH,
        Route::status(400).requires_header("authorization", "Bearer card-access"),
    );
    let id = drive_device(&f.login).await?;
    assert!(snapshot(&f.db, id)?.get("resets").is_none());
    f.login
        .refresh(&account_row(&f.db, id)?, &CancellationToken::new())
        .await?;
    assert!(snapshot(&f.db, id)?.get("resets").is_none());
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn an_expired_card_produces_no_row_and_no_resets_resource() -> Result<()> {
    let f = fixture().await?;
    let cards = card_list(&[card("3176740", (NOW - 3_600) * 1000)], 1);
    serve_device_flow(&f.server, &cards);
    let id = drive_device(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    assert!(snap["resets"].as_array().is_none_or(Vec::is_empty));
    assert!(snap["resources"]["rateLimitResets"].is_null());
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn an_emptied_card_list_clears_the_row_and_its_resource() -> Result<()> {
    let f = fixture().await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    serve_device_flow(&f.server, &cards);
    let id = drive_device(&f.login).await?;
    assert_eq!(snapshot(&f.db, id)?["resets"][0]["id"], "3176743");
    f.server.replace(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        listed(&card_list(&[], 0)),
    );
    f.clock.advance(Duration::from_secs(31));
    f.login
        .refresh(&account_row(&f.db, id)?, &CancellationToken::new())
        .await?;
    let snap = snapshot(&f.db, id)?;
    assert!(snap["resets"].as_array().is_none_or(Vec::is_empty));
    assert!(snap["resources"]["rateLimitResets"].is_null());
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_kept_row_that_expires_between_reads_is_dropped_before_it_is_counted() -> Result<()> {
    let f = fixture().await?;
    let cards = card_list(&[card("3176743", (NOW + 1_800) * 1000)], 1);
    serve_device_flow(&f.server, &cards);
    let id = drive_device(&f.login).await?;
    assert_eq!(snapshot(&f.db, id)?["resets"][0]["id"], "3176743");
    let replaced = card_list(&[card("9999", (NOW + 172_800) * 1000)], 1);
    f.server.replace(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        listed(&replaced),
    );
    f.clock.advance(Duration::from_secs(2_000));
    let outcome = f
        .login
        .refresh_outcome(&account_row(&f.db, id)?, false, &CancellationToken::new())
        .await?;
    assert!(outcome.is_none(), "the scheduled refresh was skipped");
    let snap = snapshot(&f.db, id)?;
    assert!(snap["resets"].as_array().is_none_or(Vec::is_empty));
    assert!(snap["resources"]["rateLimitResets"].is_null());
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

fn write_host(
    root: &std::path::Path,
    region: &str,
    access: &str,
    refresh: &str,
    expires_ms: i64,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = root.join(format!("auth/prod/{region}/mcode-public"));
    std::fs::create_dir_all(&dir)?;
    let mut cursor = dir.clone();
    loop {
        std::fs::set_permissions(&cursor, std::fs::Permissions::from_mode(0o700))?;
        if cursor.parent() == Some(root) {
            break;
        }
        let Some(parent) = cursor.parent().map(std::path::Path::to_path_buf) else {
            break;
        };
        cursor = parent;
    }
    let marker = if region == "cn" { "cn" } else { "en" };
    let key = format!("com.minimax.mcode.oauth.prod.{marker}\u{0}fixture");
    let auth = json!({"schemaVersion":1,"records":{key:{"schemaVersion":1,"accessToken":access,"refreshToken":refresh,"tokenType":"Bearer","clientId":"mcode-public","scopes":["agent.default"],"audience":"agent-backend","expiresAtMs":expires_ms,"generation":1}}});
    let state = json!({"schemaVersion":2,"status":"authenticated","storeKind":"file","clientId":"mcode-public","scopes":["agent.default"],"audience":"agent-backend","buildEnv":"prod","region":region,"generation":1,"expiresAtMs":expires_ms});
    for (name, value) in [("auth.json", auth), ("auth-state.json", state)] {
        let path = dir.join(name);
        std::fs::write(&path, format!("{value}\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn lock_host(root: &std::path::Path) -> Result<std::fs::File> {
    lock_host_at(&root.join("auth/prod/en/mcode-public/auth.lock"))
}

fn lock_host_at(path: &std::path::Path) -> Result<std::fs::File> {
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDWR
            | rustix::fs::OFlags::CREATE
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NOFOLLOW,
        rustix::fs::Mode::from_raw_mode(0o600),
    )?;
    let file = std::fs::File::from(fd);
    rustix::fs::fchmod(&file, rustix::fs::Mode::from_raw_mode(0o600))?;
    rustix::io::retry_on_intr(|| {
        rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
    })?;
    Ok(file)
}

fn grant_while_the_store_is_locked(bytes: &[u8]) -> Value {
    let root = GRANT_LOCK_ROOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(root) = root {
        let path = root.join("auth/prod/en/mcode-public/auth.lock");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let held = lock_host_at(&path);
            if tx.send(()).is_err() {
                return;
            }
            if held.is_ok() {
                std::thread::park_timeout(Duration::from_millis(250));
            }
            drop(held);
        });
        if rx.recv_timeout(Duration::from_secs(2)).is_err() {
            return json!({});
        }
    }
    refreshed_grant(bytes)
}

fn use_body(body: &Value) -> bool {
    body["source_type"] == "mcode_inner_privilege" && body["out_biz_no"] == "biz-3176743"
}

fn counting_grant(bytes: &[u8]) -> Value {
    TOKEN_POSTS.fetch_add(1, Ordering::SeqCst);
    refreshed_grant(bytes)
}

fn refreshed_grant(bytes: &[u8]) -> Value {
    let fields: HashMap<String, String> = url::form_urlencoded::parse(bytes).into_owned().collect();
    let scope = fields.get("scope").map_or("", String::as_str);
    if fields.get("grant_type").map(String::as_str) != Some("refresh_token")
        || fields.get("client_id").map(String::as_str) != Some("mcode-public")
        || fields.get("refresh_token").map(String::as_str) != Some("refresh-1")
        || fields.get("audience").map(String::as_str) != Some("agent-backend")
        || !scope.split_whitespace().any(|part| part == "agent.default")
    {
        return json!({});
    }
    json!({"access_token":"host-access-2","refresh_token":"refresh-2","token_type":"Bearer","expires_in":7200,"scope":"agent.default"})
}

#[tokio::test]
async fn a_key_account_records_a_full_reset_from_the_host_login() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "host-access",
        "refresh-1",
        (NOW + 86_400) * 1000,
    )?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::json(200, &cards).requires_header("authorization", "Bearer host-access"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    let row = &snap["resets"][0];
    assert_eq!(row["kind"], "full");
    assert_eq!(row["remaining"], 1);
    assert_eq!(row["usable"], true);
    assert_eq!(row["expiresAt"], NOW + 86_400);
    assert_eq!(snap["resources"]["rateLimitResets"]["available"], 1);
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn an_expired_host_login_is_refreshed_before_the_card_list() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "stale-access",
        "refresh-1",
        (NOW - 3_600) * 1000,
    )?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        "/oauth2/token",
        Route::status(200).responding_with(refreshed_grant),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::json(200, &cards).requires_header("authorization", "Bearer host-access-2"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    assert_eq!(snap["resets"][0]["id"], "3176743");
    assert_eq!(snap["resources"]["rateLimitResets"]["available"], 1);
    let stored: Value = serde_json::from_slice(&std::fs::read(
        root.path().join("auth/prod/en/mcode-public/auth.json"),
    )?)?;
    let record = stored["records"]
        .as_object()
        .and_then(|records| records.values().next())
        .ok_or("missing host record")?;
    assert_eq!(record["accessToken"], "host-access-2");
    assert_eq!(record["expiresAtMs"], (NOW + 7_200) * 1000);
    let state: Value = serde_json::from_slice(&std::fs::read(
        root.path()
            .join("auth/prod/en/mcode-public/auth-state.json"),
    )?)?;
    assert_eq!(state["expiresAtMs"], (NOW + 7_200) * 1000);
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_busy_lock_keeps_a_host_token_inside_the_refresh_window() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "host-access",
        "refresh-1",
        (NOW + 120) * 1000,
    )?;
    let _held = lock_host(root.path())?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::json(200, &cards).requires_header("authorization", "Bearer host-access"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    assert_eq!(snap["resets"][0]["kind"], "full");
    let stored: Value = serde_json::from_slice(&std::fs::read(
        root.path().join("auth/prod/en/mcode-public/auth.json"),
    )?)?;
    let record = stored["records"]
        .as_object()
        .and_then(|records| records.values().next())
        .ok_or("missing host record")?;
    assert_eq!(record["accessToken"], "host-access");
    assert_eq!(record["refreshToken"], "refresh-1");
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_busy_lock_does_not_spend_an_expired_host_token_or_the_plan_key() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "stale-access",
        "refresh-1",
        (NOW - 60) * 1000,
    )?;
    let _held = lock_host(root.path())?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    assert!(snap["resets"].as_array().is_none_or(Vec::is_empty));
    let stored: Value = serde_json::from_slice(&std::fs::read(
        root.path().join("auth/prod/en/mcode-public/auth.json"),
    )?)?;
    let record = stored["records"]
        .as_object()
        .and_then(|records| records.values().next())
        .ok_or("missing host record")?;
    assert_eq!(record["accessToken"], "stale-access");
    assert_eq!(record["refreshToken"], "refresh-1");
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_lock_taken_during_refresh_still_stores_the_rotated_token() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "stale-access",
        "refresh-1",
        (NOW - 3_600) * 1000,
    )?;
    *GRANT_LOCK_ROOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(root.path().to_path_buf());
    let f = opened(Some(root.path().to_path_buf())).await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        "/oauth2/token",
        Route::status(200).responding_with(grant_while_the_store_is_locked),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::json(200, &cards).requires_header("authorization", "Bearer host-access-2"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    assert_eq!(snap["resets"][0]["id"], "3176743");
    let stored: Value = serde_json::from_slice(&std::fs::read(
        root.path().join("auth/prod/en/mcode-public/auth.json"),
    )?)?;
    let record = stored["records"]
        .as_object()
        .and_then(|records| records.values().next())
        .ok_or("missing host record")?;
    assert_eq!(record["accessToken"], "host-access-2");
    assert_eq!(record["refreshToken"], "refresh-2");
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn two_key_accounts_exchange_the_host_refresh_token_once() -> Result<()> {
    TOKEN_POSTS.store(0, Ordering::SeqCst);
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "host-access",
        "refresh-1",
        (NOW + 86_400) * 1000,
    )?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::json(200, &cards),
    );
    let first = drive_secret(&f.login, "plan-key").await?;
    let second = drive_secret(&f.login, "plan-key-b").await?;
    f.clock.advance(Duration::from_secs(31));
    write_host(
        root.path(),
        "en",
        "host-access",
        "refresh-1",
        (NOW + 120) * 1000,
    )?;
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        "/oauth2/token",
        Route::status(200).responding_with(counting_grant),
    );
    let held = f
        .server
        .hold(Provider::Minimax, Method::Post, "/oauth2/token");
    let row_a = account_row(&f.db, first)?;
    let row_b = account_row(&f.db, second)?;
    let cancel_a = CancellationToken::new();
    let cancel_b = CancellationToken::new();
    let primary = f.login.refresh(&row_a, &cancel_a);
    let overlap = async {
        tokio::time::timeout(Duration::from_secs(5), held.arrived())
            .await
            .map_err(|_| "the host refresh never reached the token endpoint".to_owned())?;
        let started = f.login.refresh(&row_b, &cancel_b);
        tokio::pin!(started);
        tokio::select! {
            result = &mut started => {
                held.release();
                result.map_err(|error| format!("second refresh: {error}"))?;
            }
            () = tokio::time::sleep(Duration::from_secs(1)) => {
                held.release();
                started
                    .await
                    .map_err(|error| format!("second refresh: {error}"))?;
            }
        }
        Ok::<(), String>(())
    };
    let (primary, overlap) = tokio::join!(primary, overlap);
    primary.map_err(|error| -> Box<dyn Error> { format!("first refresh: {error}").into() })?;
    overlap.map_err(|error| -> Box<dyn Error> { error.into() })?;
    assert_eq!(TOKEN_POSTS.load(Ordering::SeqCst), 1);
    let stored: Value = serde_json::from_slice(&std::fs::read(
        root.path().join("auth/prod/en/mcode-public/auth.json"),
    )?)?;
    let record = stored["records"]
        .as_object()
        .and_then(|records| records.values().next())
        .ok_or("missing host record")?;
    assert_eq!(record["accessToken"], "host-access-2");
    assert_eq!(record["refreshToken"], "refresh-2");
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_key_account_spends_a_host_login_card() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "host-access",
        "refresh-1",
        (NOW + 86_400) * 1000,
    )?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    let cards = card_list(&[card("3176743", (NOW + 86_400) * 1000)], 1);
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        CARDS_PATH,
        Route::json(200, &cards).requires_header("authorization", "Bearer host-access"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    let selection =
        ResetSelection::from_snapshot(id, UsageProvider::MiniMax, &snap, 0, Timestamp(NOW))?;
    f.server.serve(
        Provider::Minimax,
        Method::Post,
        USE_PATH,
        Route::json(200, r#"{"outcome":"SUCCESS"}"#)
            .requires_header("authorization", "Bearer host-access")
            .matching_json(use_body),
    );
    let held = f.server.hold(Provider::Minimax, Method::Post, USE_PATH);
    let swap = async {
        held.arrived().await;
        f.server.replace(
            Provider::Minimax,
            Method::Get,
            CARDS_PATH,
            Route::json(
                200,
                r#"{"cards":[],"total":0,"base_resp":{"status_code":0}}"#,
            )
            .requires_header("authorization", "Bearer host-access"),
        );
        held.release();
    };
    let cancel = CancellationToken::new();
    let (outcome, ()) = tokio::join!(f.login.redeem_reset(selection, &cancel), swap);
    assert_eq!(outcome?, ClaimOutcome::Spent);
    let after = snapshot(&f.db, id)?;
    assert!(after["resets"].as_array().is_none_or(Vec::is_empty));
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_host_login_from_another_region_does_not_supply_cards() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "cn",
        "host-access",
        "refresh-1",
        (NOW + 86_400) * 1000,
    )?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        PLAN_PATH,
        Route::json(200, PLAN_BODY).requires_header("authorization", "Bearer plan-key"),
    );
    let id = drive_key(&f.login).await?;
    let snap = snapshot(&f.db, id)?;
    assert!(snap.get("resets").is_none());
    assert!(snap["resources"]["rateLimitResets"].is_null());
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}

#[tokio::test]
async fn a_metered_key_ignores_a_host_login() -> Result<()> {
    let root = tempfile::tempdir()?;
    write_host(
        root.path(),
        "en",
        "host-access",
        "refresh-1",
        (NOW + 86_400) * 1000,
    )?;
    let f = opened(Some(root.path().to_path_buf())).await?;
    let balance = r#"{"available_amount":"1.00","cash_balance":"0.00","voucher_balance":"0.00","credit_balance":"0","owed_amount":"0.00","balance_alert_switch":false,"balance_alert_threshold":"","base_resp":{"status_code":0}}"#;
    f.server.serve(
        Provider::Minimax,
        Method::Get,
        "/account/query_balance",
        Route::json(200, balance).requires_header("authorization", "Bearer sk-api-key"),
    );
    let id = drive_secret(&f.login, "sk-api-key").await?;
    let snap = snapshot(&f.db, id)?;
    assert_eq!(snap["label"], "MiniMax Balance");
    assert!(snap.get("resets").is_none());
    assert!(snap["resources"]["rateLimitResets"].is_null());
    assert!(
        f.server.mismatches().is_empty(),
        "{:?}",
        f.server.mismatches()
    );
    Ok(())
}
