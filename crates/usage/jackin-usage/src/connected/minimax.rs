// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use jackin_core::{Secret, Timestamp};
use jackin_usage_provider_core::{Http, PostFields, ProviderError};
use jackin_usage_provider_minimax::{Region, ResetCard, fetch_reset_cards};
use serde_json::{Map, Value, json};

const SECONDARY_TTL_SECONDS: i64 = 3600;
const HOST_REFRESH_BUFFER_SECONDS: i64 = 600;
const HOST_CLIENT: &str = "mcode-public";
const HOST_SCOPE: &str = "agent.default";
const HOST_AUDIENCE: &str = "agent-backend";
const MAX_EXPIRES_IN: i64 = 2_592_000;
const MAX_AUTH_BYTES: u64 = 1 << 20;

pub(crate) async fn read(
    http: &Http,
    region: Region,
    key: &str,
    oauth: bool,
    now: Timestamp,
    previous: Option<&Value>,
    manual: bool,
) -> Result<Value, ProviderError> {
    if !oauth && key.starts_with("sk-api-") {
        return balance(http, region, key).await;
    }
    let mut out = plan(http, region, key, oauth).await?;
    if !oauth {
        return Ok(out);
    }
    let previous = previous.unwrap_or(&Value::Null);
    let due = manual
        || previous["secondaryReadAt"]
            .as_i64()
            .is_none_or(|at| now.0.saturating_sub(at) >= SECONDARY_TTL_SECONDS);
    if due {
        match fetch_reset_cards(http, region, key, now.0).await {
            Ok(cards) => {
                out["resets"] = json!(rows(&cards, region));
                out["secondaryReadAt"] = json!(now.0);
            }
            Err(error) if keeps_previous(&error) => {
                for field in ["resets", "secondaryReadAt"] {
                    if let Some(value) = previous.get(field) {
                        out[field] = value.clone();
                    }
                }
            }
            Err(_) => {
                if let Some(resets) = previous.get("resets") {
                    out["resets"] = resets.clone();
                }
                out["secondaryReadAt"] = json!(now.0);
            }
        }
    } else {
        for field in ["secondaryReadAt", "resets"] {
            if let Some(value) = previous.get(field) {
                out[field] = value.clone();
            }
        }
    }
    if let Some(rows) = out.get_mut("resets").and_then(Value::as_array_mut) {
        rows.retain(|row| row["expiresAt"].as_i64().is_some_and(|at| at > now.0));
    }
    if let Some(rows) = out["resets"].as_array()
        && !rows.is_empty()
    {
        out["resources"]["rateLimitResets"] =
            json!({"kind":"balance","unit":"resets","available":rows.len()});
    }
    Ok(out)
}

fn keeps_previous(error: &ProviderError) -> bool {
    match error {
        ProviderError::Network(_) | ProviderError::RateLimited { .. } => true,
        ProviderError::Status(status) => (500..600).contains(status),
        _ => false,
    }
}

pub(crate) fn rows(cards: &[ResetCard], region: Region) -> Vec<Value> {
    let name = match region {
        Region::China => "cn",
        Region::Global => "global",
    };
    cards
        .iter()
        .map(|card| {
            json!({"id": card.id, "kind": "full", "region": name, "remaining": 1, "usable": true,
                "expiresAt": card.expires_at, "sourceType": card.source_type,
                "outBizNo": card.out_biz_no})
        })
        .collect()
}

pub(crate) async fn attach_host_resets(
    http: &Http,
    host: &Path,
    now: Timestamp,
    previous: Option<&Value>,
    manual: bool,
    snapshot: &mut Value,
) {
    if snapshot.get("label").and_then(Value::as_str) == Some("MiniMax Balance") {
        return;
    }
    let Some(region) = (match snapshot.get("region").and_then(Value::as_str) {
        Some("global") => Some(Region::Global),
        Some("cn") => Some(Region::China),
        _ => None,
    }) else {
        return;
    };
    let previous = previous.unwrap_or(&Value::Null);
    let due = manual
        || previous["secondaryReadAt"]
            .as_i64()
            .is_none_or(|at| now.0.saturating_sub(at) >= SECONDARY_TTL_SECONDS);
    if !due {
        carry_previous(snapshot, previous, now.0);
        return;
    }
    let Some(token) = host_access(http, host, region, now.0).await else {
        carry_previous(snapshot, previous, now.0);
        return;
    };
    match fetch_reset_cards(http, region, token.expose(), now.0).await {
        Ok(cards) => {
            apply_reset_rows(snapshot, rows(&cards, region), now.0);
            snapshot["secondaryReadAt"] = json!(now.0);
        }
        Err(error) if keeps_previous(&error) => {
            carry_previous(snapshot, previous, now.0);
        }
        Err(_) => {
            carry_previous(snapshot, previous, now.0);
            snapshot["secondaryReadAt"] = json!(now.0);
        }
    }
}

fn carry_previous(snapshot: &mut Value, previous: &Value, now: i64) {
    if let Some(at) = previous.get("secondaryReadAt") {
        snapshot["secondaryReadAt"] = at.clone();
    }
    if let Some(rows) = previous.get("resets").and_then(Value::as_array) {
        apply_reset_rows(snapshot, rows.clone(), now);
    }
}

fn apply_reset_rows(snapshot: &mut Value, mut rows: Vec<Value>, now: i64) {
    rows.retain(|row| row["expiresAt"].as_i64().is_some_and(|at| at > now));
    if rows.is_empty() {
        if let Some(object) = snapshot.as_object_mut() {
            object.remove("resets");
        }
        if let Some(resources) = snapshot.get_mut("resources").and_then(Value::as_object_mut) {
            resources.remove("rateLimitResets");
        }
        return;
    }
    let available = rows.len();
    snapshot["resets"] = Value::Array(rows);
    snapshot["resources"]["rateLimitResets"] =
        json!({"kind":"balance","unit":"resets","available":available});
}

pub(crate) async fn host_access(
    http: &Http,
    host: &Path,
    region: Region,
    now: i64,
) -> Option<Secret> {
    let name = match region {
        Region::Global => "en",
        Region::China => "cn",
    };
    let dir = host.join(format!("auth/prod/{name}/mcode-public"));
    if !private_directories(&dir, host) {
        return None;
    }
    let auth_path = dir.join("auth.json");
    let auth = read_private_json(&auth_path)?;
    let key = matching_record_key(&auth, region)?;
    let expires_ms = json_i64(&auth["records"][&key]["expiresAtMs"])?;
    let access = auth["records"][&key]["accessToken"]
        .as_str()
        .filter(|token| !token.is_empty())?
        .to_owned();
    if beyond_buffer(expires_ms, now) || refresh_in_progress(&dir) {
        return still_valid(&access, expires_ms, now);
    }
    let refresh = {
        let Some(_lock) = HostLock::acquire(&dir.join("auth.lock")) else {
            return still_valid(&access, expires_ms, now);
        };
        let auth = read_private_json(&auth_path)?;
        let key = matching_record_key(&auth, region)?;
        let record = auth["records"].get(&key)?.as_object()?;
        let expires_ms = json_i64(record.get("expiresAtMs")?)?;
        let current = record
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())?
            .to_owned();
        if beyond_buffer(expires_ms, now) || refresh_in_progress(&dir) {
            return still_valid(&current, expires_ms, now);
        }
        let client = record.get("clientId").and_then(Value::as_str);
        if client.is_some_and(|id| id != HOST_CLIENT) {
            return still_valid(&current, expires_ms, now);
        }
        record
            .get("refreshToken")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())?
            .to_owned()
    };
    let refresh_secret = Secret::new(refresh);
    let reply = http
        .post_fields(
            token_url(region),
            PostFields::Form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_secret.expose()),
                ("client_id", HOST_CLIENT),
                ("scope", HOST_SCOPE),
                ("audience", HOST_AUDIENCE),
            ]),
        )
        .await;
    let Ok(reply) = reply else {
        return still_valid(&access, expires_ms, now);
    };
    if reply.ensure_success().is_err() {
        return still_valid(&access, expires_ms, now);
    }
    let Some(granted) = granted_access(&reply.body, refresh_secret.expose(), now) else {
        return still_valid(&access, expires_ms, now);
    };
    let Some(_lock) = acquire_for_store(&dir.join("auth.lock")).await else {
        return granted
            .access
            .or_else(|| still_valid(&access, expires_ms, now));
    };
    let Some(mut auth) = read_private_json(&auth_path) else {
        return granted
            .access
            .or_else(|| still_valid(&access, expires_ms, now));
    };
    let Some(key) = matching_record_key(&auth, region) else {
        return granted
            .access
            .or_else(|| still_valid(&access, expires_ms, now));
    };
    let Some(record) = auth["records"].get_mut(&key).and_then(Value::as_object_mut) else {
        return granted
            .access
            .or_else(|| still_valid(&access, expires_ms, now));
    };
    let current_expiry = record.get("expiresAtMs").and_then(json_i64).unwrap_or(0);
    if beyond_buffer(current_expiry, now) {
        let current = record
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        return still_valid(&current, current_expiry, now);
    }
    record.insert("refreshToken".to_owned(), json!(granted.refresh.expose()));
    if let Some(next) = &granted.access {
        record.insert("accessToken".to_owned(), json!(next.expose()));
        record.insert("expiresAtMs".to_owned(), json!(granted.expires_ms));
        record.insert("tokenType".to_owned(), json!("Bearer"));
        record.insert(
            "scopes".to_owned(),
            json!(granted.scopes.iter().collect::<Vec<_>>()),
        );
        let generation = record
            .get("generation")
            .and_then(json_i64)
            .unwrap_or(0)
            .saturating_add(1);
        record.insert("generation".to_owned(), json!(generation));
    }
    if !store_private_json(&auth_path, &auth) {
        return granted
            .access
            .or_else(|| still_valid(&access, expires_ms, now));
    }
    let state_path = dir.join("auth-state.json");
    let stored_access = granted.access;
    if let Some(next) = stored_access.as_ref()
        && let Some(mut state) = read_private_json(&state_path)
    {
        state["expiresAtMs"] = json!(granted.expires_ms);
        state["scopes"] = json!(granted.scopes);
        let generation = state
            .get("generation")
            .and_then(json_i64)
            .unwrap_or(0)
            .saturating_add(1);
        state["generation"] = json!(generation);
        if !store_private_json(&state_path, &state) {
            return Some(Secret::new(next.expose().to_owned()));
        }
    }
    stored_access.or_else(|| still_valid(&access, expires_ms, now))
}

fn beyond_buffer(expires_ms: i64, now: i64) -> bool {
    expires_ms
        > now
            .saturating_add(HOST_REFRESH_BUFFER_SECONDS)
            .saturating_mul(1000)
}

fn still_valid(access: &str, expires_ms: i64, now: i64) -> Option<Secret> {
    if access.is_empty() || expires_ms <= now.saturating_mul(1000) {
        return None;
    }
    Some(Secret::new(access.to_owned()))
}

fn refresh_in_progress(dir: &Path) -> bool {
    let Some(state) = read_private_json(&dir.join("auth-state.json")) else {
        return false;
    };
    matches!(
        state.get("status").and_then(Value::as_str),
        Some("refreshing" | "authorizing" | "logging_out" | "logout_pending")
    )
}

fn private_directories(dir: &Path, host: &Path) -> bool {
    let mut current = dir.to_path_buf();
    loop {
        if !directory_is_private(&current) {
            return false;
        }
        let Some(parent) = current.parent() else {
            return false;
        };
        if parent == host {
            return true;
        }
        current = parent.to_path_buf();
    }
}

fn directory_is_private(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o077 == 0 && meta.uid() == rustix::process::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

struct Granted {
    access: Option<Secret>,
    refresh: Secret,
    expires_ms: i64,
    scopes: Vec<String>,
}

fn granted_access(body: &Value, previous_refresh: &str, now: i64) -> Option<Granted> {
    let rotated = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty());
    let refresh = rotated.unwrap_or(previous_refresh);
    if refresh.is_empty() {
        return None;
    }
    let access = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty());
    let bearer = body
        .get("token_type")
        .and_then(Value::as_str)
        .is_some_and(|token_type| token_type.eq_ignore_ascii_case("bearer"));
    let expires_in = body
        .get("expires_in")
        .and_then(json_i64)
        .filter(|seconds| (1..=MAX_EXPIRES_IN).contains(seconds));
    let listed = body.get("scope").and_then(Value::as_str).map(|scope| {
        scope
            .split_whitespace()
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    let scope_ok = listed
        .as_ref()
        .is_none_or(|scopes| scopes.iter().any(|scope| scope == HOST_SCOPE));
    let usable = access.is_some() && bearer && expires_in.is_some() && scope_ok;
    if !usable && rotated.is_none() {
        return None;
    }
    let scopes = listed.unwrap_or_else(|| vec![HOST_SCOPE.to_owned()]);
    Some(Granted {
        access: usable.then(|| Secret::new(access.unwrap_or_default().to_owned())),
        refresh: Secret::new(refresh.to_owned()),
        expires_ms: now
            .saturating_mul(1000)
            .saturating_add(expires_in.unwrap_or(0).saturating_mul(1000)),
        scopes,
    })
}

fn token_url(region: Region) -> &'static str {
    match region {
        Region::Global => "https://account.minimax.io/oauth2/token",
        Region::China => "https://account.minimax.cn/oauth2/token",
    }
}

fn matching_record_key(auth: &Value, region: Region) -> Option<String> {
    let region_id = match region {
        Region::Global => "en",
        Region::China => "cn",
    };
    let suffix = format!(".oauth.prod.{region_id}");
    let mut found = None;
    for key in auth.get("records")?.as_object()?.keys() {
        let name = key.split('\0').next().unwrap_or(key);
        if name.ends_with(&suffix) {
            if found.is_some() {
                return None;
            }
            found = Some(key.clone());
        }
    }
    found
}

fn json_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|number| i64::try_from(number).ok()))
        .or_else(|| {
            value
                .as_f64()
                .filter(|number| number.is_finite())
                .map(|number| number as i64)
        })
}

fn read_private_json(path: &Path) -> Option<Value> {
    let mut file = open_readonly(path)?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_AUTH_BYTES {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0
            || meta.nlink() != 1
            || meta.uid() != rustix::process::geteuid().as_raw()
        {
            return None;
        }
    }
    let mut body = Vec::new();
    file.read_to_end(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

#[cfg(unix)]
fn open_readonly(path: &Path) -> Option<fs::File> {
    let flags =
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC | rustix::fs::OFlags::NOFOLLOW;
    let fd = rustix::fs::open(path, flags, rustix::fs::Mode::empty()).ok()?;
    Some(fs::File::from(fd))
}

#[cfg(not(unix))]
fn open_readonly(path: &Path) -> Option<fs::File> {
    let _ = path;
    None
}

fn store_private_json(path: &Path, value: &Value) -> bool {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(mut body) = serde_json::to_string_pretty(value) else {
        return false;
    };
    body.push('\n');
    let tmp = parent.join(format!(
        ".{}.part",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("auth")
    ));
    let mut wrote = false;
    let stored = (|| {
        let mut file = create_private(&tmp)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        wrote = true;
        fs::rename(&tmp, path)?;
        Ok::<(), std::io::Error>(())
    })();
    if stored.is_err() && !wrote && private_regular(&tmp) {
        drop(fs::remove_file(&tmp));
    }
    stored.is_ok()
}

fn private_regular(path: &Path) -> bool {
    let file = open_readonly(path);
    let Some(file) = file else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.is_file()
            && meta.mode() & 0o077 == 0
            && meta.nlink() == 1
            && meta.uid() == rustix::process::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

#[cfg(unix)]
fn open_lock(path: &Path) -> Option<fs::File> {
    let flags = rustix::fs::OFlags::RDWR
        | rustix::fs::OFlags::CREATE
        | rustix::fs::OFlags::CLOEXEC
        | rustix::fs::OFlags::NOFOLLOW;
    let fd = rustix::fs::open(path, flags, rustix::fs::Mode::from_raw_mode(0o600)).ok()?;
    let file = fs::File::from(fd);
    if !private_regular(path) {
        return None;
    }
    Some(file)
}

#[cfg(not(unix))]
fn open_lock(path: &Path) -> Option<fs::File> {
    let _ = path;
    None
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let flags = rustix::fs::OFlags::WRONLY
        | rustix::fs::OFlags::CREATE
        | rustix::fs::OFlags::EXCL
        | rustix::fs::OFlags::CLOEXEC
        | rustix::fs::OFlags::NOFOLLOW;
    let fd = match rustix::fs::open(path, flags, rustix::fs::Mode::from_raw_mode(0o600)) {
        Ok(fd) => fd,
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists && private_regular(path) =>
        {
            fs::remove_file(path)?;
            rustix::fs::open(path, flags, rustix::fs::Mode::from_raw_mode(0o600))?
        }
        Err(error) => return Err(error.into()),
    };
    let file = fs::File::from(fd);
    rustix::fs::fchmod(&file, rustix::fs::Mode::from_raw_mode(0o600))?;
    Ok(file)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let _ = path;
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "minimax host files are unix only",
    ))
}

struct HostLock {
    file: fs::File,
}

async fn acquire_for_store(path: &Path) -> Option<HostLock> {
    for _ in 0..40 {
        if let Some(lock) = HostLock::acquire(path) {
            return Some(lock);
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || HostLock::acquire_blocking(&path))
        .await
        .ok()
        .flatten()
}

impl HostLock {
    fn acquire(path: &Path) -> Option<Self> {
        let file = open_lock(path)?;
        #[cfg(unix)]
        {
            if rustix::io::retry_on_intr(|| {
                rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            })
            .is_err()
            {
                return None;
            }
        }
        Some(Self { file })
    }

    fn acquire_blocking(path: &Path) -> Option<Self> {
        let file = open_lock(path)?;
        #[cfg(unix)]
        {
            rustix::io::retry_on_intr(|| {
                rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
            })
            .ok()?;
        }
        Some(Self { file })
    }
}

impl Drop for HostLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let unlocked = rustix::io::retry_on_intr(|| {
                rustix::fs::flock(&self.file, rustix::fs::FlockOperation::Unlock)
            });
            let _ = unlocked.err();
        }
    }
}

async fn balance(http: &Http, region: Region, key: &str) -> Result<Value, ProviderError> {
    let balance = jackin_usage_provider_minimax::fetch_balance(http, region, key).await?;
    let mut resources = Map::new();
    for (label, amount, exponent) in balance.amounts {
        let id = if label == "Available" {
            "totalAvailable".to_owned()
        } else {
            label.to_lowercase().replace(' ', "_")
        };
        resources.insert(
            format!("balance/{id}"),
            json!({"label":label,"kind":"balance","unit":"monetary units","exponent":exponent,"available":amount}),
        );
    }
    Ok(
        json!({"resources":resources,"label":"MiniMax Balance","authMethod":"key","region":match region {Region::China=>"cn",Region::Global=>"global"},"balanceAlertsEnabled":balance.alerts}),
    )
}

async fn plan(http: &Http, region: Region, key: &str, oauth: bool) -> Result<Value, ProviderError> {
    let models = if oauth {
        jackin_usage_provider_minimax::fetch_oauth_plan(http, region, key).await?
    } else {
        jackin_usage_provider_minimax::fetch_plan(http, region, key).await?
    };
    let mut resources = Map::new();
    for model in models {
        for (id, window, boost) in [
            ("interval", model.interval, None),
            ("weekly", model.weekly, model.weekly_boost_permille),
        ] {
            if window.status.is_none()
                && window.total.is_none()
                && window.remaining_percent.is_none()
                && window.starts_at_ms.is_none()
                && window.ends_at_ms.is_none()
                && window.remaining_ms.is_none()
            {
                continue;
            }
            let state = match (model.excluded_from_plan, window.status) {
                (true, _) => "not_in_plan",
                (_, Some(2)) => "exhausted",
                (_, Some(3)) => "unlimited",
                (_, Some(1)) => "limited",
                _ => "unreported",
            };
            let reported_percent = window
                .remaining_percent
                .or_else(|| (window.status == Some(2)).then_some(0.0));
            let effective_percent =
                reported_percent.map(|p| p * boost.unwrap_or(1000) as f64 / 1000.0);
            let quota = json!({"kind":"consumption","model":model.model_name,"window":id,"unit":"count","status":state,
               "limit":window.total,"remaining":window.remaining_count,"remaining_percent":effective_percent,"base_remaining_percent":reported_percent,
               "boost_permille":boost,"used":window.total.zip(window.remaining_count).map(|(n,r)| n-r),
               "starts_at":window.starts_at_ms.map(|t|t/1000),"resets_at":window.ends_at_ms.map(|t|t/1000),
               "remaining_ms":window.remaining_ms});
            resources.insert(format!("{}/{id}", model.model_name), quota);
        }
    }
    Ok(
        json!({"resources":resources,"authMethod":"key","region":match region {Region::China=>"cn",Region::Global=>"global"}}),
    )
}
