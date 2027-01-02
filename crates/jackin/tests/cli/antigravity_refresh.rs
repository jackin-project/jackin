// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use jackin::ExitClass;
use jackin_core::{Clock, Provider, Secret, SecretBytes};
use jackin_testkit::{
    Method, Route, TestResult, UsageServer, World, guard, is_unsplittable_command,
};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, ConnectionError, CredentialVault, UsageProvider,
};
use jackin_usage::onboarding::{LoginPrompt, OwnedLogin, receive_antigravity_statusline};
use jackin_usage::view::text;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::support::{
    Failure, Harness, Ran, ScriptedTerminal, TerminalSizeHandle, term_size, until,
};

#[derive(Debug, Default)]
pub(super) struct Memory {
    values: Mutex<HashMap<Uuid, Vec<u8>>>,
    pub(super) stalling: AtomicBool,
    pub(super) entered: AtomicBool,
}

impl CredentialVault for Memory {
    fn store(&self, id: Uuid, secret: &SecretBytes) -> Result<(), ConnectionError> {
        if self.stalling.load(Ordering::Acquire) {
            self.entered.store(true, Ordering::Release);
            while self.stalling.load(Ordering::Acquire) {
                let (_hold, wait) = mpsc::channel::<()>();
                let _timed_out = wait.recv_timeout(Duration::from_millis(5)).is_err();
            }
        }
        self.values
            .lock()
            .map_err(|_| ConnectionError::Vault)?
            .insert(id, secret.expose().to_vec());
        Ok(())
    }
    fn load(&self, id: Uuid) -> Result<SecretBytes, ConnectionError> {
        self.values
            .lock()
            .map_err(|_| ConnectionError::Vault)?
            .get(&id)
            .cloned()
            .map(SecretBytes::new)
            .ok_or(ConnectionError::MissingCredential)
    }
    fn delete(&self, id: Uuid) -> Result<(), ConnectionError> {
        self.values
            .lock()
            .map_err(|_| ConnectionError::Vault)?
            .remove(&id);
        Ok(())
    }
}

const READING: &str = r#"{"groups":[{"displayName":"Gemini","buckets":[
        {"bucketId":"gemini-5h","remainingFraction":0.99965,"resetTime":"2027-03-02T14:00:00Z"},
        {"bucketId":"gemini-weekly","remainingFraction":0.9742,"resetTime":"2027-03-08T09:00:00Z"},
        {"bucketId":"3p-5h","remainingFraction":0.5,"resetTime":"2027-03-02T15:00:00Z"},
        {"bucketId":"3p-weekly","remainingFraction":0.4,"resetTime":"2027-03-08T09:00:00Z"}
    ]},{"displayName":"Gemini 4 Argon","buckets":[
        {"bucketId":"gemini-argon-wtu-weekly","window":"weekly","remainingFraction":0.8,"resetTime":"2027-03-09T00:00:00Z"}
    ]}]}"#;

const DENIED: &str = r#"{"error":{"code":403,"status":"PERMISSION_DENIED","details":[{"reason":"SERVICE_DISABLED"}]}}"#;

const LOAD: &str =
    r#"{"paidTier":{"id":"g1-ultra-tier","name":"ignored"},"cloudaicompanionProject":"proj-1"}"#;

const BUCKETS: [(&str, f64, i64); 5] = [
    ("gemini-5h", 0.99965, 1_803_996_000),
    ("gemini-weekly", 0.9742, 1_804_496_400),
    ("gemini-argon-wtu-weekly", 0.8, 1_804_550_400),
    ("3p-5h", 0.5, 1_803_999_600),
    ("3p-weekly", 0.4, 1_804_496_400),
];

const QUOTA: &str = "/daily/v1internal:retrieveUserQuotaSummary";
const QUOTA_FALLBACK: &str = "/production/v1internal:retrieveUserQuotaSummary";

struct Lab {
    world: World,
    server: UsageServer,
    cli: Harness,
    vault: Arc<Memory>,
    path: PathBuf,
    id: Uuid,
}

impl Lab {
    async fn open() -> Result<Lab, Failure> {
        Lab::open_as("Personal").await
    }

    async fn open_as(label: &str) -> Result<Lab, Failure> {
        let world = World::builder().build()?;
        let server = UsageServer::start().await?;
        let mut cli = Harness::new(&world);
        cli.usage_endpoints = server.endpoints();
        let vault = Arc::new(Memory::default());
        let shared = Arc::clone(&vault);
        let shared: Arc<dyn CredentialVault> = shared;
        cli.usage_vault = shared;
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join("usage/accounts.sqlite3");
        let now = world.clock.now().0;
        let stored = Arc::clone(&vault);
        let stored: Arc<dyn CredentialVault> = stored;
        let mut db = AccountRegistry::with_vault(&path, stored)?;
        let id = db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Antigravity,
            None,
            label,
            &CandidateIdentity::OAuth(Some("ultra@example.com".into())),
            &SecretBytes::new(serde_json::to_vec(&json!({
                "product": "antigravity",
                "client_id": "jackin-fixture-desktop.apps.googleusercontent.com",
                "client_secret": "fixture-not-a-secret",
                "access": "old-access",
                "refresh": "refresh-1",
                "expires_at": now + 10_000
            }))?),
            (now - 60, &json!({"plan":"stale","resources":{"gemini-5h":{"kind":"quota","unit":"percent","remaining_fraction":0.1,"window_seconds":18000}}})),
        )?;
        drop(db);
        server.serve(
            Provider::Antigravity,
            Method::Post,
            "/production/v1internal:loadCodeAssist",
            Route::json(200, LOAD),
        );
        let lab = Lab {
            world,
            server,
            cli,
            vault,
            path,
            id,
        };
        lab.serve_quota(READING);
        Ok(lab)
    }

    fn serve_quota(&self, body: &str) {
        self.server.replace(
            Provider::Antigravity,
            Method::Post,
            QUOTA,
            Route::json(200, body).requires_json_body(json!({"project": "proj-1"})),
        );
    }

    fn fail_quota(&self, route: fn() -> Route) {
        for path in [QUOTA, QUOTA_FALLBACK] {
            self.server
                .replace(Provider::Antigravity, Method::Post, path, route());
        }
    }

    async fn refresh(&self) -> Result<Ran, Failure> {
        self.cli
            .run(&[
                "usage",
                "refresh",
                "--json",
                "--account",
                &self.id.to_string(),
            ])
            .await
    }

    async fn succeeded_then_failed(&self) -> Result<(Ran, Ran), Failure> {
        let first = self.refresh().await?;
        first.ok()?;
        self.world.clock.advance(Duration::from_secs(120));
        self.fail_quota(|| Route::status(500));
        let failed = self.refresh().await?;
        Ok((first, failed))
    }
}

#[tokio::test]
async fn cli_refresh_prints_the_google_plan_and_every_quota_bucket_with_its_reset() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        let ran = lab.refresh().await?;
        ran.ok()?;
        let body = ran.value()?;
        let account = &body["accounts"][0];
        assert_eq!(account["account"]["id"], lab.id.to_string());
        assert_eq!(account["usage"]["plan"], "Google AI Ultra");
        let resources = &account["usage"]["resources"];
        assert_eq!(resources.as_object().map(serde_json::Map::len), Some(5));
        for (key, fraction, reset) in BUCKETS {
            assert_eq!(resources[key]["remaining_fraction"], fraction, "{key}");
            assert_eq!(resources[key]["resets_at"], reset, "{key}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_later_launch_replaces_the_saved_reading_with_the_new_quota() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        let first = lab.refresh().await?;
        first.ok()?;
        assert_eq!(
            first.value()?["accounts"][0]["usage"]["resources"]["gemini-5h"]["remaining_fraction"],
            0.99965
        );
        lab.world.clock.advance(Duration::from_secs(30));
        lab.serve_quota(&READING.replace("0.99965", "0.25"));
        let second = lab.refresh().await?;
        second.ok()?;
        assert_eq!(
            second.value()?["accounts"][0]["usage"]["resources"]["gemini-5h"]["remaining_fraction"],
            0.25
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn details_lists_every_antigravity_window() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        lab.refresh().await?.ok()?;
        let details = lab
            .cli
            .run(&["usage", "details", "--account", &lab.id.to_string()])
            .await?;
        details.ok()?;
        assert!(!details.stdout.contains('\x1b'));
        let labels: Vec<&str> = details
            .stdout
            .lines()
            .filter_map(|line| {
                let stripped = line
                    .trim_start()
                    .trim_start_matches("├─ ")
                    .trim_start_matches("└─ ");
                [
                    "Claude Weekly",
                    "Argon Weekly",
                    "Session",
                    "Weekly",
                    "Claude Session",
                ]
                .into_iter()
                .find(|label| stripped.starts_with(&format!("{label} ")))
            })
            .collect();
        assert_eq!(
            labels,
            [
                "Weekly",
                "Session",
                "Argon Weekly",
                "Claude Weekly",
                "Claude Session",
            ],
            "{}",
            details.stdout
        );
        for stale in ["Claude 5h", "Gemini 5h", "Gemini weekly", "Argon weekly"] {
            assert!(
                !details.stdout.contains(stale),
                "{stale} is not an OpenUsage label\n{}",
                details.stdout
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_console_board_lists_every_bucket_of_the_account_the_cli_refreshed() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        lab.refresh().await?.ok()?;
        let clock = Arc::<jackin_testkit::FakeClock>::clone(&lab.world.clock);
        let clock: Arc<dyn Clock> = clock;
        let vault = Arc::<Memory>::clone(&lab.vault);
        let vault: Arc<dyn CredentialVault> = vault;
        let login = OwnedLogin::new(lab.path.clone(), lab.server.endpoints(), clock, vault);
        let board = jackin_tui::reload_usage_board(&login).await?;
        let mut titles: Vec<&str> = board
            .iter()
            .map(|(_, title, _, _)| title.as_str())
            .collect();
        titles.sort_unstable();
        assert_eq!(
            titles,
            [
                "ultra@example.com · Personal · Argon Weekly",
                "ultra@example.com · Personal · Claude Session",
                "ultra@example.com · Personal · Claude Weekly",
                "ultra@example.com · Personal · Session",
                "ultra@example.com · Personal · Weekly"
            ],
            "{board:?}"
        );
        let id = lab.id.to_string();
        assert!(
            board
                .iter()
                .any(|(account, _, _, _)| account.as_deref() == Some(id.as_str())),
            "{board:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_last_reading_and_its_fetch_time() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        let (first, failed) = lab.succeeded_then_failed().await?;
        let fetched = first.value()?["accounts"][0]["fetched_at"].clone();
        assert!(fetched.is_i64(), "{fetched}");
        let body = failed.value()?;
        let account = &body["accounts"][0];
        assert_eq!(account["fetched_at"], fetched);
        assert_eq!(
            account["usage"]["resources"]["gemini-5h"]["remaining_fraction"],
            0.99965
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_refresh_exits_with_failure_and_says_the_quota_is_unavailable() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        let (_, failed) = lab.succeeded_then_failed().await?;
        assert_eq!(failed.exit, ExitClass::Failure, "{}", failed.stderr);
        let body = failed.value()?;
        assert_eq!(body["schema"], 4);
        let account = &body["accounts"][0];
        assert_eq!(account["outcome"]["state"], "failed");
        let message = account["outcome"]["message"]
            .as_str()
            .ok_or("missing refresh error")?;
        assert!(message.contains("unavailable"), "{message}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_failed_refresh_prints_no_credential_material() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        let (_, failed) = lab.succeeded_then_failed().await?;
        assert!(
            failed.stdout.contains(&lab.id.to_string()),
            "{}",
            failed.stdout
        );
        for secret in ["fixture-not-a-secret", "old-access", "refresh-1"] {
            assert!(!failed.stdout.contains(secret), "{secret}");
            assert!(!failed.stderr.contains(secret), "{secret}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_generic_403_asks_for_a_reconnect_and_keeps_the_last_reading() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        let first = lab.refresh().await?;
        first.ok()?;
        let fetched = first.value()?["accounts"][0]["fetched_at"].clone();
        let fraction =
            first.value()?["accounts"][0]["usage"]["resources"]["gemini-5h"]["remaining_fraction"]
                .clone();
        lab.world.clock.advance(Duration::from_secs(30));
        lab.fail_quota(|| Route::json(403, DENIED));
        let command = format!("jackin account usage reconnect {}", lab.id);
        for round in 0..2 {
            let refreshed = lab.refresh().await?;
            assert_eq!(
                refreshed.exit,
                ExitClass::Failure,
                "{round}: {}",
                refreshed.stderr
            );
            let body = refreshed.value()?;
            let account = &body["accounts"][0];
            assert_eq!(account["fetched_at"], fetched, "{round}");
            assert_eq!(
                account["usage"]["resources"]["gemini-5h"]["remaining_fraction"], fraction,
                "{round}"
            );
            let usage = lab.cli.run(&["usage"]).await?;
            assert!(
                usage.stdout.contains("the login was rejected"),
                "{round}: {}",
                usage.stdout
            );
            assert!(usage.stdout.contains(&command), "{round}: {}", usage.stdout);
            assert!(
                usage.stdout.contains("Session"),
                "{round}: {}",
                usage.stdout
            );
            assert!(
                !usage.stdout.contains("HTTP 403 SERVICE_DISABLED"),
                "{round}: {}",
                usage.stdout
            );
            assert!(
                !usage.stdout.contains("retry due"),
                "{round}: {}",
                usage.stdout
            );
            lab.world.clock.advance(Duration::from_hours(2));
        }
        Ok(())
    })
    .await
}

async fn statusline_account(
    world: &World,
    cli: &Harness,
    path: &std::path::Path,
) -> Result<(Uuid, i64), Box<dyn std::error::Error>> {
    let clock = Arc::clone(&world.clock);
    let clock: Arc<dyn Clock> = clock;
    let vault: Arc<dyn CredentialVault> = Arc::new(Memory::default());
    let service = OwnedLogin::new(
        path.to_path_buf(),
        cli.usage_endpoints.clone(),
        clock,
        Arc::clone(&vault),
    );
    let cancel = CancellationToken::new();
    let (send, mut prompts) = tokio::sync::mpsc::channel(2);
    let pending = tokio::spawn(async move {
        service
            .connect_antigravity_statusline(None, send, &cancel)
            .await
    });
    let LoginPrompt::Field { reply, .. } = prompts.recv().await.ok_or("missing email prompt")?
    else {
        return Err("expected an email prompt".into());
    };
    reply
        .send(Secret::new("cached@example.com".into()))
        .map_err(|_| "prompt closed")?;
    let LoginPrompt::AntigravityStatusLine { .. } =
        prompts.recv().await.ok_or("missing status line")?
    else {
        return Err("expected the status-line command".into());
    };
    let observed = world.clock.now().0;
    let input = json!({"product":"antigravity","email":"cached@example.com","plan_tier":"ultra","quota":{"3p-weekly":{"remaining_fraction":0.05}}});
    assert!(receive_antigravity_statusline(
        path,
        &serde_json::to_vec(&input)?,
        observed,
        Arc::clone(&vault)
    )?);
    let id = pending.await?.map_err(|error| error.to_string())?;
    Ok((id, observed))
}

#[tokio::test]
async fn cli_refresh_of_a_statusline_snapshot_is_not_a_network_success() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let path = root.join("usage/accounts.sqlite3");
        let (id, observed) = statusline_account(&world, &cli, &path).await?;
        let args = ["usage", "refresh", "--json", "--account", &id.to_string()];
        let ran = cli.run(&args).await?;
        assert_eq!(ran.exit, ExitClass::Ok);
        assert!(!ran.stderr.contains("last report"));
        assert!(!ran.stdout.contains("last report"));
        let body: Value = serde_json::from_str(&ran.stdout)?;
        assert_eq!(body["schema"], 4);
        let account = &body["accounts"][0];
        assert_eq!(account["fetched_at"], observed);
        assert_eq!(
            account["usage"]["resources"]["3p-weekly"]["remaining_fraction"],
            0.05
        );
        assert_eq!(account["outcome"]["state"], "skipped");
        assert_eq!(account["outcome"]["reason"], "push_feed_only");
        assert!(account.get("failure").is_none());
        assert_eq!(body["summary"]["skipped"], 1);
        assert!(ran.stderr.contains("status-line hook"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_prints_a_summary_by_default_and_json_only_with_the_flag() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join("usage/accounts.sqlite3");
        let (id, _) = statusline_account(&world, &cli, &path).await?;
        let account = id.to_string();
        let human = cli
            .run(&["usage", "refresh", "--account", &account])
            .await?;
        assert_eq!(human.exit, ExitClass::Ok);
        assert!(
            serde_json::from_str::<Value>(&human.stdout).is_err(),
            "{}",
            human.stdout
        );
        assert!(
            human
                .stdout
                .starts_with("Refreshed 0 of 1 accounts · 1 skipped\n"),
            "{}",
            human.stdout
        );
        assert!(!human.stdout.contains("failed"), "{}", human.stdout);
        let normalized = human
            .stdout
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            human.stdout.contains("  skipped Google AI")
                && human.stdout.contains("cached@example.com")
                && normalized.contains("updated by the Antigravity status-line hook"),
            "{}",
            human.stdout
        );
        assert!(
            human.stdout.contains("cached@example.com"),
            "{}",
            human.stdout
        );
        assert!(
            human.stdout.contains("status-line hook"),
            "{}",
            human.stdout
        );
        assert!(
            human.stdout.contains("jackin usage details"),
            "{}",
            human.stdout
        );
        assert!(human.stderr.is_empty(), "{}", human.stderr);
        let json = cli
            .run(&["usage", "refresh", "--json", "--account", &account])
            .await?;
        let body: Value = serde_json::from_str(&json.stdout)?;
        assert_eq!(body["accounts"][0]["account"]["id"], account);
        Ok(())
    })
    .await
}

struct LogicalLine {
    cells: Vec<(String, usize)>,
    cursor_width: Option<usize>,
}

#[derive(Clone, Debug, Default)]
struct ScreenRow {
    cells: Vec<(String, usize)>,
    width: usize,
    wrapped: bool,
}

impl ScreenRow {
    fn width(&self) -> usize {
        self.width
    }

    fn push(&mut self, unit: String, width: usize) {
        self.cells.push((unit, width));
        self.width += width;
    }

    fn truncate_before(&mut self, limit: usize) {
        let mut used = 0;
        let keep = self
            .cells
            .iter()
            .take_while(|(_, cell_width)| {
                if used + *cell_width <= limit {
                    used += *cell_width;
                    true
                } else {
                    false
                }
            })
            .count();
        self.cells.truncate(keep);
        self.width = used;
    }

    fn text(&self) -> String {
        self.cells.iter().map(|(unit, _)| unit.as_str()).collect()
    }
}

#[derive(Debug)]
struct ScreenState {
    cols: usize,
    rows: usize,
    history: Vec<ScreenRow>,
    visible: Vec<ScreenRow>,
    row: usize,
    col: usize,
    cursor_visible: bool,
    saw_hidden: bool,
    wrapped_live_row: bool,
    live_frames: Vec<Vec<String>>,
    pending: Vec<u8>,
    unexpected: Vec<String>,
}

impl ScreenState {
    fn new(cols: u16, rows: u16) -> Self {
        let cols = usize::from(cols).max(1);
        let rows = usize::from(rows).max(1);
        Self {
            cols,
            rows,
            history: Vec::new(),
            visible: vec![ScreenRow::default(); rows],
            row: 0,
            col: 0,
            cursor_visible: true,
            saw_hidden: false,
            wrapped_live_row: false,
            live_frames: Vec::new(),
            pending: Vec::new(),
            unexpected: Vec::new(),
        }
    }

    fn newline(&mut self) {
        self.col = 0;
        if self.row + 1 < self.rows {
            self.row += 1;
        } else {
            let scrolled = self.visible.remove(0);
            self.history.push(scrolled);
            self.visible.push(ScreenRow::default());
        }
    }

    fn write_unit(&mut self, unit: &str) {
        let width = text::width(unit);
        if width > 0 && self.col + width > self.cols && self.col > 0 {
            self.visible[self.row].wrapped = true;
            if !self.cursor_visible && self.cols >= 2 {
                self.wrapped_live_row = true;
            }
            self.newline();
        }
        let row = &mut self.visible[self.row];
        if self.col < row.width() {
            row.truncate_before(self.col);
        }
        while row.width() < self.col {
            row.push(" ".to_owned(), 1);
        }
        row.push(unit.to_owned(), width);
        self.col += width;
    }

    fn write_text(&mut self, mut slice: &str) {
        while !slice.is_empty() {
            let end = text::display_unit_end(slice);
            self.write_unit(&slice[..end]);
            slice = &slice[end..];
        }
    }

    fn erase_to_end(&mut self) {
        let row = &mut self.visible[self.row];
        row.truncate_before(self.col);
        row.wrapped = false;
        for below in (self.row + 1)..self.rows {
            self.visible[below] = ScreenRow::default();
        }
    }

    fn resize(&mut self, new_cols: u16, new_rows: u16) {
        let new_cols = usize::from(new_cols).max(1);
        let new_rows = usize::from(new_rows).max(1);
        let logical = self.collect_logical();
        let (mut physical, mut cursor_row, cursor_col) = reflow_logical(logical, new_cols);
        if physical.len() > new_rows {
            let overflow = physical.len() - new_rows;
            self.history.extend(physical.drain(..overflow));
            cursor_row = cursor_row.saturating_sub(overflow);
        }
        while physical.len() < new_rows {
            physical.push(ScreenRow::default());
        }
        self.cols = new_cols;
        self.rows = new_rows;
        self.visible = physical;
        self.row = cursor_row.min(new_rows - 1);
        self.col = cursor_col;
    }

    fn collect_logical(&self) -> Vec<LogicalLine> {
        let last_used = self
            .visible
            .iter()
            .rposition(|row| !row.cells.is_empty())
            .map_or(self.row, |idx| idx.max(self.row));
        let mut logical = Vec::new();
        let mut current: Vec<(String, usize)> = Vec::new();
        let mut current_width = 0_usize;
        let mut cursor_width = None;
        for (idx, row) in self.visible[..=last_used].iter().enumerate() {
            if idx == self.row {
                cursor_width = Some(current_width + self.col);
            }
            current.extend(row.cells.iter().cloned());
            current_width += row.width();
            if !row.wrapped {
                logical.push(LogicalLine {
                    cells: std::mem::take(&mut current),
                    cursor_width: cursor_width.take(),
                });
                current_width = 0;
            }
        }
        if !current.is_empty() || cursor_width.is_some() {
            logical.push(LogicalLine {
                cells: current,
                cursor_width,
            });
        }
        logical
    }

    fn handle_csi(&mut self, seq: &[u8]) {
        let params = &seq[2..seq.len() - 1];
        let final_byte = seq[seq.len() - 1];
        match (params, final_byte) {
            (b"?25", b'l') => {
                self.cursor_visible = false;
                self.saw_hidden = true;
            }
            (b"?25", b'h') => {
                self.cursor_visible = true;
            }
            (_, b'm') => {}
            (params, b'A') => {
                let count = self.parse_cuu(params, seq);
                self.row = self.row.saturating_sub(count);
            }
            (b"" | b"0", b'J') => {
                if !self.cursor_visible {
                    let frame: Vec<String> = self.visible[self.row..self.rows]
                        .iter()
                        .map(ScreenRow::text)
                        .filter(|line| !line.is_empty())
                        .collect();
                    if !frame.is_empty() {
                        self.live_frames.push(frame);
                    }
                }
                self.erase_to_end();
            }
            _ => self.unexpected.push(format!(
                "unexpected CSI: {:?}",
                String::from_utf8_lossy(seq)
            )),
        }
    }

    fn parse_cuu(&mut self, params: &[u8], seq: &[u8]) -> usize {
        if params.is_empty() {
            return 1;
        }
        if let Ok(text) = std::str::from_utf8(params)
            && let Ok(n) = text.parse::<usize>()
        {
            return n.max(1);
        }
        self.unexpected
            .push(format!("bad CUU: {:?}", String::from_utf8_lossy(seq)));
        1
    }

    fn feed(&mut self, bytes: &[u8]) {
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(bytes);
        let mut i = 0;
        while i < buf.len() {
            match buf[i] {
                b'\x1b' => {
                    if i + 1 >= buf.len() {
                        self.pending = buf[i..].to_vec();
                        return;
                    }
                    if buf[i + 1] != b'[' {
                        self.unexpected
                            .push(format!("non-CSI escape: {:?}", &buf[i..i + 2]));
                        i += 2;
                        continue;
                    }
                    let Some(rel_end) = buf[i + 2..].iter().position(|b| (0x40..=0x7e).contains(b))
                    else {
                        self.pending = buf[i..].to_vec();
                        return;
                    };
                    let end = i + 2 + rel_end;
                    self.handle_csi(&buf[i..=end]);
                    i = end + 1;
                }
                b'\r' => {
                    self.col = 0;
                    i += 1;
                }
                b'\n' => {
                    self.newline();
                    i += 1;
                }
                byte if byte < 0x20 || byte == 0x7f => {
                    self.unexpected.push(format!("control byte 0x{byte:02x}"));
                    i += 1;
                }
                _ => {
                    let Some(next) = self.feed_text_run(&buf, i) else {
                        return;
                    };
                    i = next;
                }
            }
        }
    }

    fn feed_text_run(&mut self, buf: &[u8], start: usize) -> Option<usize> {
        let run_end = buf[start..]
            .iter()
            .position(|b| *b < 0x20 || *b == 0x7f)
            .map_or(buf.len(), |offset| start + offset);
        let err = match std::str::from_utf8(&buf[start..run_end]) {
            Ok(valid) => {
                self.write_text(valid);
                return Some(run_end);
            }
            Err(err) => err,
        };
        let valid_end = start + err.valid_up_to();
        if let Ok(valid) = std::str::from_utf8(&buf[start..valid_end]) {
            self.write_text(valid);
        }
        if err.error_len().is_none() && run_end == buf.len() {
            self.pending = buf[valid_end..].to_vec();
            return None;
        }
        self.unexpected
            .push(format!("invalid UTF-8 at {valid_end}"));
        Some(valid_end + err.error_len().unwrap_or(1))
    }

    fn all_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .history
            .iter()
            .chain(&self.visible)
            .map(ScreenRow::text)
            .collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }
}

fn reflow_logical(logical: Vec<LogicalLine>, new_cols: usize) -> (Vec<ScreenRow>, usize, usize) {
    let mut physical = Vec::new();
    let mut cursor_row = 0;
    let mut cursor_col = 0;
    for line in logical {
        let mut row = ScreenRow::default();
        let mut seen_width = 0_usize;
        if line.cursor_width == Some(0) {
            cursor_row = physical.len();
            cursor_col = 0;
        }
        for (unit, width) in line.cells {
            if width > 0 && row.width() + width > new_cols && !row.cells.is_empty() {
                row.wrapped = true;
                physical.push(row);
                row = ScreenRow::default();
            }
            row.push(unit, width);
            seen_width += width;
            if line.cursor_width == Some(seen_width) {
                cursor_row = physical.len();
                cursor_col = row.width();
            }
        }
        if let Some(target) = line.cursor_width
            && target > seen_width
        {
            cursor_row = physical.len();
            cursor_col = row.width() + (target - seen_width);
        }
        physical.push(row);
    }
    (physical, cursor_row, cursor_col)
}

#[derive(Clone, Debug)]
struct TerminalRecorder(Arc<Mutex<ScreenState>>);

impl TerminalRecorder {
    fn new(cols: u16, rows: u16) -> Self {
        Self(Arc::new(Mutex::new(ScreenState::new(cols, rows))))
    }

    fn resize(&self, handle: &TerminalSizeHandle, cols: u16, rows: u16) -> Result<(), Failure> {
        handle.set(term_size(cols, rows)?);
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .resize(cols, rows);
        Ok(())
    }

    fn all_lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .all_lines()
    }

    fn text(&self) -> String {
        self.all_lines().join("\n")
    }

    fn cursor_visible(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cursor_visible
    }

    fn saw_hidden(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .saw_hidden
    }

    fn live_frames(&self) -> Vec<Vec<String>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .live_frames
            .clone()
    }

    fn wrapped_live_row(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wrapped_live_row
    }

    fn unexpected(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .unexpected
            .clone()
    }

    fn min_cols(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).cols
    }

    fn assert_settled(&self) -> Result<(), Failure> {
        let unexpected = self.unexpected();
        if !unexpected.is_empty() {
            return Err(format!("unexpected terminal sequences: {unexpected:?}").into());
        }
        if self.min_cols() >= 40 && self.wrapped_live_row() {
            return Err("live refresh emitted a line wider than the terminal".into());
        }
        if !self.cursor_visible() {
            return Err("cursor remained hidden".into());
        }
        if !self.saw_hidden() {
            return Err("cursor was never hidden for live refresh".into());
        }
        for line in self.all_lines() {
            if has_transient_marker(&line) {
                return Err(format!("stale transient footer line remained: {line:?}").into());
            }
        }
        Ok(())
    }
}

impl Write for TerminalRecorder {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .feed(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn has_transient_marker(line: &str) -> bool {
    ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "█", "░"]
        .iter()
        .any(|marker| line.contains(marker))
}

struct FailOnFooter {
    inner: TerminalRecorder,
    failed: Arc<AtomicBool>,
}

impl Write for FailOnFooter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(bytes);
        if !self.failed.load(Ordering::Acquire)
            && (text.contains(" active") || has_transient_marker(&text))
        {
            self.failed.store(true, Ordering::Release);
            return Err(io::Error::other("write failed"));
        }
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[tokio::test]
async fn live_refresh_streams_account_results_before_the_summary() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        statusline_account(&lab.world, &lab.cli, &lab.path).await?;
        let separate_vault: Arc<dyn CredentialVault> = Arc::new(Memory::default());
        let mut db = AccountRegistry::with_vault(&lab.path, separate_vault)?;
        let missing = db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Antigravity,
            None,
            "Unavailable",
            &CandidateIdentity::OAuth(Some("unavailable@example.com".into())),
            &SecretBytes::new(vec![1]),
            (
                lab.world.clock.now().0 - 60,
                &json!({"plan":"Ultra","resources":{}}),
            ),
        )?;
        drop(db);

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let recorder = TerminalRecorder::new(100, 30);
        let ran = lab
            .cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .run_with_writer(Box::new(recorder.clone()))
            .await?;
        assert_eq!(ran.exit, ExitClass::Failure, "{ran:?}");
        recorder.assert_settled()?;
        let screen = recorder.text();
        let (rows, summary) = screen
            .split_once("Refreshed 1 of 3 accounts · 1 skipped · 1 failed · ")
            .ok_or_else(|| format!("missing live summary in {screen:?}"))?;
        assert!(rows.starts_with("Refreshing 3 accounts…\n"), "{rows:?}");
        for status in ["  ok      ", "  skipped ", "  failed  "] {
            assert!(
                rows.lines().any(|line| line.starts_with(status)),
                "{rows:?}"
            );
        }
        assert!(
            rows.contains("updated by the Antigravity status-line hook"),
            "{rows:?}"
        );
        assert!(
            rows.contains(&format!("↳ jackin account usage reconnect {missing}")),
            "{rows:?}"
        );
        assert!(
            summary.contains(
                "View usage: jackin usage · jackin usage details · jackin usage refresh --json"
            ),
            "{summary:?}"
        );
        assert!(
            ran.stderr.contains("refresh failed for 1 account"),
            "{ran:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn live_refresh_cancellation_keeps_completed_rows_and_clears_the_footer() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        statusline_account(&lab.world, &lab.cli, &lab.path).await?;
        let held = lab.server.hold(Provider::Antigravity, Method::Post, QUOTA);
        let cancel = CancellationToken::new();
        let recorder = TerminalRecorder::new(100, 30);
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let refresh = lab
            .cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .cancel(cancel.clone())
            .run_with_writer(Box::new(recorder.clone()));
        let interrupt = async {
            held.arrived().await;
            let drawn =
                until(|| !recorder.cursor_visible() && recorder.text().contains("1/2 · 1 active"))
                    .await;
            cancel.cancel();
            drawn
        };
        let (ran, drawn) = tokio::join!(refresh, interrupt);
        held.release();
        let ran = ran?;
        drawn.map_err(|err| format!("{err}: {:?}", recorder.text()))?;
        assert_eq!(ran.exit, ExitClass::Cancelled, "{ran:?}");
        recorder.assert_settled()?;
        let lines = recorder.all_lines();
        assert!(
            lines.iter().any(|line| line.starts_with("  skipped ")),
            "{lines:?}"
        );
        let cancel_index = lines
            .iter()
            .position(|line| line.starts_with("Cancelled after 1 of 2 accounts (1 interrupted) · "))
            .ok_or_else(|| format!("missing cancelled summary in {lines:?}"))?;
        assert!(cancel_index >= 2, "{lines:?}");
        assert!(!recorder.text().contains("Refreshed"), "{lines:?}");
        run_live_browser_cancel_case().await
    })
    .await
}

fn has_saved_snapshot(path: &std::path::Path, vault: &Arc<dyn CredentialVault>, id: Uuid) -> bool {
    let Ok(db) = AccountRegistry::with_vault(path, Arc::clone(vault)) else {
        return false;
    };
    let Ok(rows) = db.snapshots() else {
        return false;
    };
    rows.into_iter()
        .any(|(account, _, snap)| account.id == id && snap.is_some())
}

async fn run_live_browser_cancel_case() -> Result<(), Failure> {
    use jackin_core::HostPath;
    use jackin_usage::accounts::DATABASE_PATH;
    use jackin_usage::browser_bridge::BridgeToExtension;

    use super::usage_capture::{ConnectedExtension, platform_capture};

    let world = World::builder().build()?;
    let dir = tempfile::tempdir_in("/tmp")?;
    let mut cli = Harness::new(&world);
    cli.config_path = HostPath::parse(&dir.path().join("config.toml"))?;
    let path = dir.path().join(DATABASE_PATH);
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&cli.usage_vault))?;
    let first = db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "First",
        "org-cancel-first",
    )?;
    db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "Second",
        "org-cancel-second",
    )?;
    drop(db);

    let mut extension = ConnectedExtension::start(&path, world.home().as_path()).await?;
    let cancel = CancellationToken::new();
    let recorder = TerminalRecorder::new(100, 30);
    let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
    let refresh = cli
        .command(&["usage", "refresh"])
        .terminal(terminal)
        .cancel(cancel.clone())
        .run_with_writer(Box::new(recorder.clone()));
    let vault = Arc::clone(&cli.usage_vault);
    let interrupt = async {
        until(|| !recorder.cursor_visible() && recorder.text().contains("Browser capture")).await?;
        let BridgeToExtension::Refresh { request_id, .. } = extension.receive().await? else {
            return Err("expected refresh from the native host".into());
        };
        let mut capture = platform_capture("org-cancel-first");
        capture["type"] = json!("capture");
        capture["request_id"] = json!(request_id);
        extension.send(&capture).await?;
        until(|| has_saved_snapshot(&path, &vault, first)).await?;
        cancel.cancel();
        Ok::<(), Failure>(())
    };
    let (ran, interrupt) = tokio::join!(refresh, interrupt);
    interrupt?;
    let ran = ran?;
    assert_eq!(ran.exit, ExitClass::Cancelled, "{ran:?}");
    recorder.assert_settled()?;
    let lines = recorder.all_lines();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("  ok   "))
            .count(),
        1,
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("Cancelled after 1 of 2 accounts (1 interrupted) · ")),
        "{lines:?}"
    );
    Ok(())
}

async fn run_short_height_case(rows: u16) -> Result<(), Failure> {
    let lab = Lab::open().await?;
    let vault = Arc::clone(&lab.vault);
    let vault: Arc<dyn CredentialVault> = vault;
    let mut db = AccountRegistry::with_vault(&lab.path, vault)?;
    let now = lab.world.clock.now().0;
    for idx in 2..=4 {
        db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Antigravity,
            None,
            &format!("Work {idx}"),
            &CandidateIdentity::OAuth(Some(format!("acct{idx}@example.com"))),
            &SecretBytes::new(serde_json::to_vec(&json!({
                "product": "antigravity",
                "client_id": "jackin-fixture-desktop.apps.googleusercontent.com",
                "client_secret": "fixture-not-a-secret",
                "access": "old-access",
                "refresh": "refresh-1",
                "expires_at": now + 10_000
            }))?),
            (now - 60, &json!({"plan":"stale","resources":{}})),
        )?;
    }
    drop(db);

    let held = lab.server.hold(Provider::Antigravity, Method::Post, QUOTA);
    let recorder = TerminalRecorder::new(100, rows);
    let terminal = ScriptedTerminal::new(Vec::new())?
        .0
        .sized_rows(100, rows)?
        .live();
    let refresh = lab
        .cli
        .command(&["usage", "refresh"])
        .terminal(terminal)
        .run_with_writer(Box::new(recorder.clone()));
    let gate = async {
        held.arrived().await;
        let ready = wait_short_height(&recorder, rows).await;
        held.release();
        ready
    };
    let (ran, ready) = tokio::join!(refresh, gate);
    ready?;
    ran?.ok()?;
    recorder.assert_settled()?;
    let screen = recorder.text();
    assert!(
        screen.contains("Refreshed 4 of 4 accounts · "),
        "rows={rows}: {screen:?}"
    );
    assert_eq!(
        recorder
            .all_lines()
            .iter()
            .filter(|line| line.starts_with("  ok      "))
            .count(),
        4,
        "rows={rows}: {screen:?}"
    );
    Ok(())
}

async fn wait_short_height(recorder: &TerminalRecorder, rows: u16) -> Result<(), Failure> {
    if rows >= 2 {
        until(|| !recorder.cursor_visible() && recorder.text().contains("0/4 · 4 active")).await
    } else {
        tokio::time::sleep(Duration::from_millis(160)).await;
        Ok(())
    }
}

#[tokio::test]
async fn live_refresh_bounds_transient_footer_to_short_terminal_height() -> TestResult {
    guard(async {
        for rows in [5_u16, 2, 1] {
            run_short_height_case(rows).await?;
        }
        Ok(())
    })
    .await
}

async fn run_poll_width_case(cols: u16, label: &str, hold_tenths: bool) -> Result<(), Failure> {
    let lab = Lab::open_as(label).await?;
    let held = lab.server.hold(Provider::Antigravity, Method::Post, QUOTA);
    let recorder = TerminalRecorder::new(cols, 30);
    let terminal = ScriptedTerminal::new(Vec::new())?
        .0
        .sized_rows(cols, 30)?
        .live();
    let refresh = lab
        .cli
        .command(&["usage", "refresh"])
        .terminal(terminal)
        .run_with_writer(Box::new(recorder.clone()));
    let marker = if cols > 50 {
        "0/1 · 1 active"
    } else {
        "0/1 (1 active)"
    };
    let gate = async {
        held.arrived().await;
        let ready = until(|| !recorder.cursor_visible() && recorder.text().contains(marker)).await;
        if hold_tenths {
            tokio::time::sleep(Duration::from_millis(1050)).await;
        }
        held.release();
        ready
    };
    let (ran, ready) = tokio::join!(refresh, gate);
    ready?;
    ran?.ok()?;
    recorder.assert_settled()?;
    assert!(
        recorder.text().contains("Refreshing 1 account…"),
        "cols={cols}: {:?}",
        recorder.text()
    );
    let frames = recorder.live_frames();
    assert!(!frames.is_empty(), "cols={cols}: missing live frames");
    for frame in &frames {
        for line in frame {
            assert!(
                text::width(line) < usize::from(cols) && !line.contains(['\n', '\r', '\t']),
                "cols={cols}: {line:?}"
            );
        }
    }
    if label.contains("👋🏽") {
        assert!(
            frames.iter().flatten().any(|line| line.contains("👋🏽")),
            "{frames:?}"
        );
    }
    if hold_tenths {
        assert!(
            frames.iter().flatten().any(|line| {
                line.rsplit_once(" · ")
                    .is_some_and(|(_, elapsed)| elapsed.ends_with('s') && elapsed.contains('.'))
            }),
            "expected tenths-of-seconds elapsed in {frames:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn live_refresh_footer_layout_fits_widths_and_sanitizes_poll_labels() -> TestResult {
    guard(async {
        let long_label = "Very long provider name · 山川 🌕 account with controls\n\t".repeat(3);
        for cols in [40_u16, 50, 60, 70, 100] {
            run_poll_width_case(cols, &long_label, cols == 70).await?;
        }
        let zero_width_label = format!("Mark{}", "\u{0301}".repeat(100_000));
        run_poll_width_case(40, &zero_width_label, false).await?;
        run_poll_width_case(50, &"👋🏽".repeat(5), false).await?;
        Ok(())
    })
    .await
}

async fn run_live_hub_case(cols: u16, rows: u16) -> Result<(), Failure> {
    let world = World::builder().build()?;
    let (mut cli, server) = failing_hub_lab(&world).await?;
    cli.env.retain(|(key, _)| key != "NO_COLOR");
    let listing = "/v0/management/auth-files";
    let held = server.hold(Provider::Claude, Method::Get, listing);
    let recorder = TerminalRecorder::new(cols, rows);
    let terminal = ScriptedTerminal::new(Vec::new())?
        .0
        .sized_rows(cols, rows)?
        .live();
    let refresh = cli
        .command(&["usage", "refresh"])
        .terminal(terminal)
        .run_with_writer(Box::new(recorder.clone()));
    let gate = async {
        held.arrived().await;
        let ready =
            until(|| !recorder.cursor_visible() && recorder.text().contains("Syncing hub 1/1"))
                .await;
        held.release();
        ready
    };
    let (ran, ready) = tokio::join!(refresh, gate);
    ready?;
    let ran = ran?;
    assert_ne!(ran.exit, ExitClass::Ok, "{ran:?}");
    recorder.assert_settled()?;
    assert!(
        recorder
            .live_frames()
            .iter()
            .flatten()
            .any(|line| line.contains("Syncing hub 1/1")),
        "{:?}",
        recorder.live_frames()
    );
    Ok(())
}

async fn run_live_browser_case(cols: u16, rows: u16) -> Result<(), Failure> {
    use jackin_core::HostPath;
    use jackin_usage::accounts::DATABASE_PATH;

    use super::usage_capture::{ConnectedExtension, platform_capture};

    let world = World::builder().build()?;
    let dir = tempfile::tempdir_in("/tmp")?;
    let mut cli = Harness::new(&world);
    cli.config_path = HostPath::parse(&dir.path().join("config.toml"))?;
    let path = dir.path().join(DATABASE_PATH);
    let mut db = AccountRegistry::with_vault(&path, Arc::clone(&cli.usage_vault))?;
    db.add_browser_snapshot_account(
        UsageProvider::OpenAiPlatform,
        None,
        "OpenAI",
        "org-connected-refresh",
    )?;
    drop(db);

    let mut extension = ConnectedExtension::start(&path, world.home().as_path()).await?;
    let recorder = TerminalRecorder::new(cols, rows);
    let terminal = ScriptedTerminal::new(Vec::new())?
        .0
        .sized_rows(cols, rows)?
        .live();
    let refresh = cli
        .command(&["usage", "refresh"])
        .terminal(terminal)
        .run_with_writer(Box::new(recorder.clone()));
    let bridge = async {
        until(|| !recorder.cursor_visible() && recorder.text().contains("Browser capture")).await?;
        extension
            .answer_refresh(&[platform_capture("org-connected-refresh")])
            .await
    };
    let (ran, ()) = tokio::try_join!(refresh, bridge)?;
    ran.ok()?;
    recorder.assert_settled()?;
    assert!(
        recorder
            .live_frames()
            .iter()
            .flatten()
            .any(|line| line.contains("Browser capture · waiting")),
        "{:?}",
        recorder.live_frames()
    );
    assert!(
        recorder.text().contains("Refreshed 1 of 1 account · "),
        "{:?}",
        recorder.text()
    );
    Ok(())
}

#[tokio::test]
async fn live_refresh_hub_and_browser_phases_render_and_clear_live_footers() -> TestResult {
    guard(async {
        for (cols, rows) in [(100_u16, 30_u16), (40, 3)] {
            run_live_hub_case(cols, rows).await?;
            run_live_browser_case(cols, rows).await?;
        }
        Ok(())
    })
    .await
}

async fn run_shrink_case(labels: &[&str], from_cols: u16, to_cols: u16) -> Result<(), Failure> {
    let lab = Lab::open_as(labels[0]).await?;
    if labels.len() > 1 {
        let vault = Arc::clone(&lab.vault);
        let vault: Arc<dyn CredentialVault> = vault;
        let mut db = AccountRegistry::with_vault(&lab.path, vault)?;
        let now = lab.world.clock.now().0;
        for (idx, label) in labels.iter().enumerate().skip(1) {
            db.add_with_snapshot(
                &jackin_core::CriticalWrite::begin(),
                UsageProvider::Antigravity,
                None,
                label,
                &CandidateIdentity::OAuth(Some(format!("shrink{idx}@example.com"))),
                &SecretBytes::new(serde_json::to_vec(&json!({
                    "product": "antigravity",
                    "client_id": "jackin-fixture-desktop.apps.googleusercontent.com",
                    "client_secret": "fixture-not-a-secret",
                    "access": "old-access",
                    "refresh": "refresh-1",
                    "expires_at": now + 10_000
                }))?),
                (now - 60, &json!({"plan":"stale","resources":{}})),
            )?;
        }
    }
    let held = lab.server.hold(Provider::Antigravity, Method::Post, QUOTA);
    let recorder = TerminalRecorder::new(from_cols, 30);
    let terminal = ScriptedTerminal::new(Vec::new())?
        .0
        .sized(from_cols)?
        .live();
    let size_handle = terminal.size_handle();
    let refresh = lab
        .cli
        .command(&["usage", "refresh"])
        .terminal(terminal)
        .run_with_writer(Box::new(recorder.clone()));
    let marker = format!("0/{} · {} active", labels.len(), labels.len());
    let shrink = async {
        held.arrived().await;
        let drawn = until(|| !recorder.cursor_visible() && recorder.text().contains(&marker)).await;
        let resized = recorder.resize(&size_handle, to_cols, 30);
        held.release();
        drawn.and(resized)
    };
    let (ran, shrink) = tokio::join!(refresh, shrink);
    shrink?;
    ran?.ok()?;
    recorder.assert_settled()?;
    let expected = format!(
        "Refreshed {} of {} · ",
        labels.len(),
        text::plural(labels.len(), "account")
    );
    assert!(recorder.text().contains(&expected), "{:?}", recorder.text());
    Ok(())
}

#[tokio::test]
async fn live_refresh_restores_screen_and_cursor_on_abandon_shrink_and_write_error() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        statusline_account(&lab.world, &lab.cli, &lab.path).await?;
        let held = lab.server.hold(Provider::Antigravity, Method::Post, QUOTA);
        let abandon = CancellationToken::new();
        let recorder = TerminalRecorder::new(100, 30);
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let refresh = lab
            .cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .abandon(abandon.clone())
            .run_with_writer(Box::new(recorder.clone()));
        let trigger = async {
            held.arrived().await;
            let drawn =
                until(|| !recorder.cursor_visible() && recorder.text().contains("1/2 · 1 active"))
                    .await;
            abandon.cancel();
            drawn
        };
        let (ran, drawn) = tokio::join!(refresh, trigger);
        held.release();
        let ran = ran?;
        drawn?;
        assert_eq!(ran.exit, ExitClass::Cancelled, "{ran:?}");
        recorder.assert_settled()?;

        let long_label = format!("Long-{}", "x".repeat(60));
        run_shrink_case(&[&long_label], 100, 40).await?;
        let cjk_label = "山".repeat(45);
        run_shrink_case(&[&cjk_label, &cjk_label], 100, 33).await?;

        let lab = Lab::open().await?;
        statusline_account(&lab.world, &lab.cli, &lab.path).await?;
        let held = lab.server.hold(Provider::Antigravity, Method::Post, QUOTA);
        let recorder = TerminalRecorder::new(100, 30);
        let failed = Arc::new(AtomicBool::new(false));
        let failing = FailOnFooter {
            inner: recorder.clone(),
            failed: Arc::clone(&failed),
        };
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let refresh = lab
            .cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .run_with_writer(Box::new(failing));
        let wait = async {
            held.arrived().await;
            let triggered = until(|| failed.load(Ordering::Acquire)).await;
            held.release();
            triggered
        };
        let (ran, triggered) = tokio::join!(refresh, wait);
        triggered?;
        let ran = ran?;
        assert_eq!(ran.exit, ExitClass::Failure, "{ran:?}");
        recorder.assert_settled()?;
        let text = recorder.text();
        assert!(text.contains("Refreshing 2 accounts…"), "{text:?}");
        assert!(
            text.lines().any(|line| line.starts_with("  skipped ")),
            "{text:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn live_refresh_requires_terminal_opt_in_and_color_and_honors_json() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join("usage/accounts.sqlite3");
        let (id, _) = statusline_account(&world, &cli, &path).await?;
        let account = id.to_string();
        let args = ["usage", "refresh", "--account", &account];

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let recorder = TerminalRecorder::new(100, 30);
        let live = cli
            .command(&args)
            .terminal(terminal)
            .run_with_writer(Box::new(recorder.clone()))
            .await?;
        live.ok()?;
        recorder.assert_settled()?;
        assert!(
            recorder.text().starts_with("Refreshing 1 account…\n"),
            "{:?}",
            recorder.text()
        );

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let missing = cli
            .command(&["usage", "refresh", "--account", &Uuid::nil().to_string()])
            .terminal(terminal)
            .run()
            .await?;
        super::support::failed(&missing, ExitClass::Usage, &["no matching usage account"])?;

        let cancel = CancellationToken::new();
        cancel.cancel();
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let recorder = TerminalRecorder::new(100, 30);
        let interrupted = cli
            .command(&args)
            .terminal(terminal)
            .cancel(cancel)
            .run_with_writer(Box::new(recorder.clone()))
            .await?;
        assert_eq!(interrupted.exit, ExitClass::Cancelled, "{interrupted:?}");
        recorder.assert_settled()?;
        assert!(
            recorder.text().contains("Cancelled after 0 of 1 accounts"),
            "{:?}",
            recorder.text()
        );

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let mut json_args = args.to_vec();
        json_args.push("--json");
        let json = cli.command(&json_args).terminal(terminal).run().await?;
        json.ok()?;
        assert_eq!(json.value()?["accounts"][0]["account"]["id"], account);

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let silent_recorder = TerminalRecorder::new(100, 30);
        let silent = cli
            .command(&args)
            .terminal(terminal)
            .run_with_writer(Box::new(silent_recorder.clone()))
            .await?;
        silent.ok()?;
        assert!(!silent_recorder.saw_hidden());
        assert!(silent_recorder.cursor_visible());
        assert!(
            silent_recorder
                .text()
                .starts_with("Refreshed 0 of 1 accounts · 1 skipped\n"),
            "{:?}",
            silent_recorder.text()
        );

        cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let plain_terminal = cli.command(&args).terminal(terminal).run().await?;
        plain_terminal.ok()?;
        assert_eq!(
            plain_terminal.stdout,
            format!("{}\n", silent_recorder.text())
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_real_failure_beside_a_skipped_status_line_account_still_fails_the_refresh() -> TestResult
{
    guard(async {
        let world = World::builder().build()?;
        let mut cli = Harness::new(&world);
        let empty: Arc<dyn CredentialVault> = Arc::new(Memory::default());
        cli.usage_vault = empty;
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join("usage/accounts.sqlite3");
        statusline_account(&world, &cli, &path).await?;
        let stored: Arc<dyn CredentialVault> = Arc::new(Memory::default());
        let mut db = AccountRegistry::with_vault(&path, stored)?;
        db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Antigravity,
            None,
            "Personal",
            &CandidateIdentity::OAuth(Some("ultra@example.com".into())),
            &SecretBytes::new(vec![1]),
            (
                world.clock.now().0 - 60,
                &json!({"plan":"Ultra","resources":{}}),
            ),
        )?;
        drop(db);
        let human = cli.run(&["usage", "refresh"]).await?;
        assert_ne!(human.exit, ExitClass::Ok);
        assert!(
            human
                .stdout
                .starts_with("Refreshed 0 of 2 accounts · 1 skipped · 1 failed\n"),
            "{}",
            human.stdout
        );
        assert!(
            human.stdout.contains("failed  Google AI"),
            "{}",
            human.stdout
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_status_line_reading_that_went_stale_says_which_hook_feeds_it() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join("usage/accounts.sqlite3");
        statusline_account(&world, &cli, &path).await?;
        world.clock.advance(Duration::from_hours(25));
        let usage = cli.run(&["usage"]).await?;
        assert!(
            usage.stdout.contains("updated 1d 1h ago"),
            "{}",
            usage.stdout
        );
        let details = cli.run(&["usage", "details"]).await?;
        assert!(
            details
                .stdout
                .contains("updated by the Antigravity status-line hook · last update 1d 1h ago"),
            "{}",
            details.stdout
        );
        let listed = cli.run(&["account", "usage", "ls"]).await?;
        let row = listed
            .stdout
            .lines()
            .find(|line| line.contains("cached@example.com"))
            .ok_or("missing row")?;
        assert!(
            row.contains("stale 1d 1h") && row.contains("status-line"),
            "{row}"
        );
        assert!(
            listed.stdout.contains("status-line hook runs"),
            "{}",
            listed.stdout
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_missing_credential_failure_names_the_sign_in_command_and_no_retry() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = Harness::new(&world);
        let empty: Arc<dyn CredentialVault> = Arc::new(Memory::default());
        cli.usage_vault = empty;
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?
            .join("usage/accounts.sqlite3");
        let stored: Arc<dyn CredentialVault> = Arc::new(Memory::default());
        let mut db = AccountRegistry::with_vault(&path, stored)?;
        let id = db.add_with_snapshot(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::Antigravity,
            None,
            "Personal",
            &CandidateIdentity::OAuth(Some("ultra@example.com".into())),
            &SecretBytes::new(vec![1]),
            (
                world.clock.now().0 - 60,
                &json!({"plan":"Ultra","resources":{}}),
            ),
        )?;
        drop(db);
        let refreshed = cli
            .run(&["usage", "refresh", "--account", &id.to_string()])
            .await?;
        let normalized = refreshed
            .stdout
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            normalized.contains("the credential is missing; sign in again"),
            "{}",
            refreshed.stdout
        );
        let command = format!("jackin account usage reconnect {id}");
        assert!(refreshed.stdout.contains(&command), "{}", refreshed.stdout);
        let usage = cli.run(&["usage"]).await?;
        assert!(usage.stdout.contains(&command), "{}", usage.stdout);
        assert!(!usage.stdout.contains("retry"), "{}", usage.stdout);
        let listed = cli.run(&["account", "usage", "ls"]).await?;
        assert!(
            !listed.stdout.contains(&id.to_string()),
            "{}",
            listed.stdout
        );
        assert!(
            listed
                .stdout
                .contains("jackin account usage reconnect <id>"),
            "{}",
            listed.stdout
        );
        Ok(())
    })
    .await
}

async fn mixed_refresh_lab(world: &World) -> Result<(Harness, Uuid), Failure> {
    let mut cli = Harness::new(world);
    cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
    let empty: Arc<dyn CredentialVault> = Arc::new(Memory::default());
    cli.usage_vault = empty;
    let path = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join("usage/accounts.sqlite3");
    statusline_account(world, &cli, &path).await?;
    let stored: Arc<dyn CredentialVault> = Arc::new(Memory::default());
    let mut db = AccountRegistry::with_vault(&path, stored)?;
    let id = db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        UsageProvider::Antigravity,
        None,
        "Personal",
        &CandidateIdentity::OAuth(Some("ultra.quota.owner@example.com".into())),
        &SecretBytes::new(vec![1]),
        (
            world.clock.now().0 - 60,
            &json!({"plan":"Ultra","resources":{}}),
        ),
    )?;
    drop(db);
    Ok((cli, id))
}

fn assert_summary_fits(stdout: &str, width: usize, id: Uuid) {
    assert!(!stdout.contains('\u{1b}'), "{stdout:?}");
    let wide: Vec<String> = stdout
        .lines()
        .filter(|line| !is_unsplittable_command(line, width))
        .filter(|line| text::width(line) > width)
        .map(|line| format!("{:>3}  {line}", text::width(line)))
        .collect();
    assert!(
        wide.is_empty(),
        "lines wider than {width} columns:\n{}",
        wide.join("\n")
    );
    for tag in ["  failed  ", "  skipped "] {
        let start = stdout
            .lines()
            .position(|line| line.starts_with(tag))
            .unwrap_or(usize::MAX);
        assert_ne!(start, usize::MAX, "{stdout}");
        let held = stdout
            .lines()
            .skip(start + 1)
            .take_while(|line| line.starts_with(&" ".repeat(10)))
            .count();
        assert!(held > 0, "{tag:?} has no hanging continuation:\n{stdout}");
    }
    let normalized = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(stdout.contains(&id.to_string()), "{stdout}");
    assert!(normalized.contains("sign in again"), "{stdout}");
    assert!(normalized.contains("status-line hook"), "{stdout}");
}

#[tokio::test]
async fn the_refresh_summary_wraps_to_80_columns_on_a_pipe() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let (cli, id) = mixed_refresh_lab(&world).await?;
        let human = cli.run(&["usage", "refresh"]).await?;
        assert_ne!(human.exit, ExitClass::Ok);
        assert_summary_fits(&human.stdout, 80, id);
        let command = format!("jackin account usage reconnect {id}");
        assert!(
            human
                .stdout
                .lines()
                .any(|line| line.trim().trim_start_matches("↳ ") == command),
            "{}",
            human.stdout
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_refresh_summary_keeps_each_view_command_whole() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let (cli, _) = mixed_refresh_lab(&world).await?;
        for width in [80, 60] {
            let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(width)?;
            let human = cli
                .command(&["usage", "refresh"])
                .terminal(terminal)
                .run()
                .await?;
            for command in [
                "jackin usage",
                "jackin usage details",
                "jackin usage refresh --json",
            ] {
                assert!(
                    human
                        .stdout
                        .lines()
                        .any(|line| line.split(" · ").any(|part| part.trim() == command
                            || part.trim().ends_with(&format!(": {command}")))),
                    "{command:?} is split at {width}:\n{}",
                    human.stdout
                );
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_refresh_summary_wraps_to_60_columns_on_a_terminal() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let (cli, id) = mixed_refresh_lab(&world).await?;
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(60)?;
        let human = cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .run()
            .await?;
        assert_ne!(human.exit, ExitClass::Ok);
        assert_summary_fits(&human.stdout, 60, id);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_long_ok_row_wraps_inside_60_columns_with_a_hanging_indent() -> TestResult {
    guard(async {
        let label = "a very long account label that has to wrap on the ok row";
        let mut lab = Lab::open_as(label).await?;
        lab.cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(60)?;
        let human = lab
            .cli
            .command(&["usage", "refresh", "--account", &lab.id.to_string()])
            .terminal(terminal)
            .run()
            .await?;
        assert_eq!(human.exit, ExitClass::Ok, "{}", human.stdout);
        let lines: Vec<&str> = human.stdout.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.starts_with("  ok      "))
            .ok_or_else(|| format!("no ok row:\n{}", human.stdout))?;
        let held = lines[start + 1..]
            .iter()
            .take_while(|line| line.starts_with(&" ".repeat(10)))
            .count();
        assert!(
            held > 0,
            "the ok row has no hanging continuation:\n{}",
            human.stdout
        );
        let wide: Vec<&&str> = lines.iter().filter(|line| text::width(line) > 60).collect();
        assert!(wide.is_empty(), "lines wider than 60 columns: {wide:?}");
        Ok(())
    })
    .await
}

fn assert_every_line_fits(label: &str, output: &str, width: usize) {
    let wide: Vec<String> = output
        .lines()
        .filter(|line| text::width(line) > width)
        .map(|line| format!("{:>3}  {line}", text::width(line)))
        .collect();
    assert!(
        wide.is_empty(),
        "{label} has lines wider than {width} columns:\n{}",
        wide.join("\n")
    );
}

#[tokio::test]
async fn the_final_error_line_of_a_failed_refresh_fits_80_piped_and_60_on_a_terminal() -> TestResult
{
    guard(async {
        let mut lab = Lab::open().await?;
        lab.cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
        lab.fail_quota(|| Route::status(500));
        let account = lab.id.to_string();
        let args = ["usage", "refresh", "--account", account.as_str()];
        let piped = lab.cli.run(&args).await?;
        assert_ne!(piped.exit, ExitClass::Ok);
        assert_every_line_fits("piped stdout", &piped.stdout, 80);
        assert_every_line_fits("piped stderr", &piped.stderr, 80);
        assert!(
            piped
                .stderr
                .lines()
                .any(|line| line == "error: refresh failed for 1 account"),
            "{}",
            piped.stderr
        );

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(60)?;
        let tty = lab.cli.command(&args).terminal(terminal).run().await?;
        assert_ne!(tty.exit, ExitClass::Ok);
        assert_every_line_fits("terminal stdout", &tty.stdout, 60);
        assert_every_line_fits("terminal stderr", &tty.stderr, 60);

        let json = lab
            .cli
            .run(&["usage", "refresh", "--json", "--account", &account])
            .await?;
        assert!(
            json.stderr
                .contains("Antigravity usage is temporarily unavailable"),
            "{}",
            json.stderr
        );
        Ok(())
    })
    .await
}

async fn failing_hub_lab(world: &World) -> Result<(Harness, UsageServer), Failure> {
    use jackin_usage::onboarding::OwnedLogin as Login;
    let server = UsageServer::start().await?;
    let mut cli = Harness::new(world);
    cli.usage_endpoints = server.endpoints();
    cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
    let vault: Arc<dyn CredentialVault> = Arc::new(Memory::default());
    cli.usage_vault = Arc::clone(&vault);
    let path = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join("usage/accounts.sqlite3");
    let listing = "/v0/management/auth-files";
    server.serve(
        Provider::Claude,
        Method::Get,
        listing,
        Route::json(200, r#"{"files":[]}"#).requires_header("authorization", "Bearer fixture"),
    );
    let clock = Arc::clone(&world.clock);
    let clock: Arc<dyn Clock> = clock;
    Login::new(path.clone(), cli.usage_endpoints.clone(), clock, vault)
        .connect_hub(
            &format!("{}/management.html", server.provider_base(Provider::Claude)),
            &Secret::new("fixture".into()),
            None,
            &CancellationToken::new(),
        )
        .await?;
    statusline_account(world, &cli, &path).await?;
    server.replace(Provider::Claude, Method::Get, listing, Route::status(500));
    Ok((cli, server))
}

#[tokio::test]
async fn a_failed_hub_sync_note_and_error_fit_80_piped_and_60_on_a_terminal() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let (cli, _server) = failing_hub_lab(&world).await?;
        let piped = cli.run(&["usage", "refresh"]).await?;
        assert_ne!(piped.exit, ExitClass::Ok, "{}", piped.stderr);
        assert!(!piped.stderr.is_empty());
        assert_every_line_fits("piped stderr", &piped.stderr, 80);
        assert_every_line_fits("piped stdout", &piped.stdout, 80);
        assert!(
            piped
                .stderr
                .lines()
                .any(|line| line == "error: refresh failed for 1 hub"),
            "{}",
            piped.stderr
        );

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(60)?;
        let tty = cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .run()
            .await?;
        assert_ne!(tty.exit, ExitClass::Ok);
        assert_every_line_fits("terminal stderr", &tty.stderr, 60);
        assert_every_line_fits("terminal stdout", &tty.stdout, 60);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_skips_browser_snapshot_without_egress_in_json_and_wrapped_text() -> TestResult {
    use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, UsageProvider};

    guard(async {
        let world = World::builder().build()?;
        let now = world.clock.now().0;
        let mut cli = Harness::new(&world);
        cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config dir")?
            .join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "Platform",
            "org-refresh-skip",
        )?;

        let json_never = cli.run(&["usage", "refresh", "--json"]).await?;
        assert_eq!(json_never.exit, ExitClass::Ok, "{}", json_never.stderr);
        let body: Value = serde_json::from_str(&json_never.stdout)?;
        assert_eq!(body["schema"], 4);
        assert_eq!(body["summary"]["total"], 1);
        assert_eq!(body["summary"]["skipped"], 1);
        assert_eq!(body["summary"]["failed"], 0);
        assert_eq!(body["accounts"][0]["outcome"]["state"], "skipped");
        assert_eq!(
            body["accounts"][0]["outcome"]["reason"],
            "browser_not_connected"
        );
        assert!(body["accounts"][0].get("failure").is_none());
        assert!(db.failure(id)?.is_none());

        let version = db.version(id)?;
        db.put_snapshot(
            id,
            version,
            now - 30,
            &serde_json::json!({
                "resources": {
                    "balance": {"kind":"balance","unit":"usd","available":42.0}
                }
            }),
        )?;
        let json_fresh = cli.run(&["usage", "refresh", "--json"]).await?;
        assert_eq!(json_fresh.exit, ExitClass::Ok, "{}", json_fresh.stderr);
        let fresh_body: Value = serde_json::from_str(&json_fresh.stdout)?;
        assert_eq!(fresh_body["accounts"][0]["freshness"], "fresh");
        assert_eq!(fresh_body["accounts"][0]["outcome"]["state"], "skipped");
        assert_eq!(
            fresh_body["accounts"][0]["outcome"]["reason"],
            "browser_not_connected"
        );

        for width in [60u16, 80u16] {
            let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(width)?;
            let tty = cli
                .command(&["usage", "refresh"])
                .terminal(terminal)
                .run()
                .await?;
            assert_eq!(tty.exit, ExitClass::Ok, "{}", tty.stderr);
            let normalized = tty.stdout.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                normalized.contains("browser extension is not connected"),
                "{}",
                tty.stdout
            );
            assert!(!tty.stdout.contains("Browser"), "{}", tty.stdout);
            assert!(
                !tty.stdout.contains("jackin usage capture"),
                "{}",
                tty.stdout
            );
            assert!(!tty.stdout.contains("run:"), "{}", tty.stdout);
            assert_every_line_fits("refresh stdout", &tty.stdout, usize::from(width));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_json_emits_rate_limit_hold_as_skipped_not_failed() -> TestResult {
    use jackin_core::SecretBytes;
    use jackin_usage::accounts::{
        AccountRegistry, CandidateIdentity, DATABASE_PATH, FailureKind, UsageProvider,
    };

    guard(async {
        let world = World::builder().build()?;
        let now = world.clock.now().0;
        let cli = Harness::new(&world);
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config dir")?
            .join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
        let id = db.add(
            &jackin_core::CriticalWrite::begin(),
            UsageProvider::OpenRouter,
            None,
            "Router",
            &CandidateIdentity::ApiKey(
                match CandidateIdentity::api_key(&Secret::new("sk-rl".into())) {
                    CandidateIdentity::ApiKey(fp) => fp,
                    _ => unreachable!(),
                },
            ),
            &SecretBytes::new(b"sk-rl".to_vec()),
        )?;
        let version = db.version(id)?;
        db.record_failure(id, version, now, FailureKind::RateLimited, Some(120), "429")?;

        let ran = cli.run(&["usage", "refresh", "--json"]).await?;
        assert_eq!(ran.exit, ExitClass::Ok, "{}", ran.stderr);
        let body: Value = serde_json::from_str(&ran.stdout)?;
        assert_eq!(body["schema"], 4);
        assert_eq!(body["summary"]["skipped"], 1);
        assert_eq!(body["summary"]["failed"], 0);
        assert_eq!(body["accounts"][0]["outcome"]["state"], "skipped");
        assert_eq!(body["accounts"][0]["outcome"]["reason"], "rate_limit_hold");
        assert_eq!(body["accounts"][0]["outcome"]["retry_at"], now + 120);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_compacts_redundant_provider_prefix_in_text_output() -> TestResult {
    use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, UsageProvider};

    guard(async {
        let world = World::builder().build()?;
        let mut cli = Harness::new(&world);
        cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config dir")?
            .join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, jackin_testkit::MemoryVault::shared())?;
        db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "OpenAI acct-a",
            "org-compact-refresh",
        )?;
        db.add_browser_snapshot_account(
            UsageProvider::GoogleCloudBilling,
            None,
            "Google Cloud acct-b",
            "012345-6789AB-CDEF01",
        )?;

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(120)?;
        let tty = cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .run()
            .await?;
        assert_eq!(tty.exit, ExitClass::Ok, "{}", tty.stderr);
        let normalized = tty.stdout.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            tty.stdout.contains("OpenAI API")
                && tty.stdout.contains("acct-a")
                && normalized.contains("browser extension is not connected"),
            "{}",
            tty.stdout
        );
        assert!(
            tty.stdout.contains("Google Cloud")
                && tty.stdout.contains("acct-b")
                && normalized.contains("browser extension is not connected"),
            "{}",
            tty.stdout
        );
        assert!(!tty.stdout.contains("OpenAI acct-a"), "{}", tty.stdout);
        assert!(
            !tty.stdout.contains("Google Cloud acct-b"),
            "{}",
            tty.stdout
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn manual_refresh_saves_connected_browser_accounts_and_skips_signed_out_accounts()
-> TestResult {
    use jackin_core::HostPath;
    use jackin_usage::accounts::DATABASE_PATH;

    use super::usage_capture::{ConnectedExtension, platform_capture};

    guard(async {
        let world = World::builder().build()?;
        let dir = tempfile::tempdir_in("/tmp")?;
        let mut cli = Harness::new(&world);
        cli.config_path = HostPath::parse(&dir.path().join("config.toml"))?;
        let path = dir.path().join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, Arc::clone(&cli.usage_vault))?;
        let openai = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "OpenAI",
            "org-connected-refresh",
        )?;
        let gcp = db.add_browser_snapshot_account(
            UsageProvider::GoogleCloudBilling,
            None,
            "Google Cloud",
            "012345-6789AB-CDEF01",
        )?;

        let mut extension = ConnectedExtension::start(&path, world.home().as_path()).await?;
        let captures = [platform_capture("org-connected-refresh")];
        let (ran, ()) = tokio::try_join!(
            cli.run(&["usage", "refresh", "--json"]),
            extension.answer_refresh(&captures),
        )?;
        ran.ok()?;
        let body = ran.value()?;
        assert_eq!(body["summary"]["refreshed"], 1);
        assert_eq!(body["summary"]["skipped"], 1);
        assert_eq!(body["summary"]["failed"], 0);
        let accounts = body["accounts"]
            .as_array()
            .ok_or("missing refresh outcomes")?;
        let skipped = accounts
            .iter()
            .find(|row| row["account"]["id"] == gcp.to_string())
            .ok_or("missing Google Cloud refresh outcome")?;
        assert_eq!(skipped["outcome"]["reason"], "browser_sign_in_required");

        for (account, _, snapshot) in db.snapshots()? {
            if account.id == openai {
                let snapshot = snapshot.ok_or("missing OpenAI snapshot")?;
                assert_eq!(
                    snapshot["resources"]["platformCredits"]["available"],
                    13500.0
                );
            } else {
                assert_eq!(account.id, gcp);
                assert!(snapshot.is_none());
            }
            assert!(db.failure(account.id)?.is_none());
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn scheduled_refresh_skips_browser_honors_cooldowns_and_syncs_hubs_hourly() -> TestResult {
    guard(async {
        let lab = Lab::open().await?;
        let mut db = AccountRegistry::with_vault(&lab.path, Arc::<Memory>::clone(&lab.vault))?;
        let browser_id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "OpenAI",
            "org-scheduled-skip",
        )?;
        static HUB_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn count_hub(_: &[u8]) -> Value {
            HUB_HITS.fetch_add(1, Ordering::SeqCst);
            json!({"files":[]})
        }
        HUB_HITS.store(0, Ordering::SeqCst);
        lab.server.serve(
            Provider::Claude,
            Method::Get,
            "/v0/management/auth-files",
            Route::status(200).responding_with(count_hub),
        );
        let service = OwnedLogin::new(
            lab.path.clone(),
            lab.server.endpoints(),
            Arc::<jackin_testkit::FakeClock>::clone(&lab.world.clock),
            Arc::<Memory>::clone(&lab.vault),
        );
        service
            .connect_hub(
                &lab.server.provider_base(Provider::Claude),
                &Secret::new("hub-secret".into()),
                None,
                &CancellationToken::new(),
            )
            .await?;
        let after_connect = HUB_HITS.load(Ordering::SeqCst);

        let first = lab
            .cli
            .run(&["usage", "refresh", "--scheduled", "--json"])
            .await?;
        first.ok()?;
        let body = first.value()?;
        assert_eq!(HUB_HITS.load(Ordering::SeqCst), after_connect + 1);
        let first_accounts = body["accounts"].as_array().ok_or("missing accounts")?;
        let browser_row = first_accounts
            .iter()
            .find(|row| row["account"]["id"] == browser_id.to_string())
            .ok_or("missing browser row")?;
        assert_eq!(browser_row["outcome"]["reason"], "browser_on_demand_only");

        lab.world.clock.advance(Duration::from_secs(60));
        let second = lab
            .cli
            .run(&["usage", "refresh", "--scheduled", "--json"])
            .await?;
        second.ok()?;
        assert_eq!(HUB_HITS.load(Ordering::SeqCst), after_connect + 1);
        let second_accounts = second.value()?["accounts"]
            .as_array()
            .ok_or("missing second accounts")?
            .clone();
        let polled_row = second_accounts
            .iter()
            .find(|row| row["account"]["id"] == lab.id.to_string())
            .ok_or("missing antigravity row")?;
        assert_eq!(polled_row["outcome"]["reason"], "within_poll_cooldown");

        lab.world.clock.advance(Duration::from_secs(3600));
        let third = lab
            .cli
            .run(&["usage", "refresh", "--scheduled", "--json"])
            .await?;
        third.ok()?;
        assert_eq!(HUB_HITS.load(Ordering::SeqCst), after_connect + 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn provider_aware_scheduler_serializes_claude_and_halts_remaining_on_429() -> TestResult {
    use std::sync::atomic::AtomicUsize;

    guard(async {
        let lab = Lab::open().await?;
        let mut db = AccountRegistry::with_vault(&lab.path, Arc::<Memory>::clone(&lab.vault))?;
        let mut claude_ids = Vec::new();
        for index in 1..=7 {
            let token = SecretBytes::new(serde_json::to_vec(&(
                format!("claude-access-{index}"),
                Option::<String>::None,
                Option::<i64>::None,
                format!("org-{index}"),
            ))?);
            let id = db.add(
                &jackin_core::CriticalWrite::begin(),
                UsageProvider::Claude,
                None,
                &format!("Claude {index}"),
                &CandidateIdentity::OAuth(Some(format!("user-{index}/org-{index}"))),
                &token,
            )?;
            claude_ids.push(id);
        }

        static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
        static MAX_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
        static CLAUDE_HITS: AtomicUsize = AtomicUsize::new(0);
        fn count_claude_usage(_: &[u8]) -> Value {
            let current = IN_FLIGHT.fetch_add(1, Ordering::SeqCst) + 1;
            MAX_IN_FLIGHT.fetch_max(current, Ordering::SeqCst);
            let count = CLAUDE_HITS.fetch_add(1, Ordering::SeqCst);
            IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
            json!({"five_hour":{"utilization": f64::from(u32::try_from(count).unwrap_or(0))}})
        }
        fn count_claude_429(_: &[u8]) -> Value {
            CLAUDE_HITS.fetch_add(1, Ordering::SeqCst);
            json!({})
        }
        IN_FLIGHT.store(0, Ordering::SeqCst);
        MAX_IN_FLIGHT.store(0, Ordering::SeqCst);
        CLAUDE_HITS.store(0, Ordering::SeqCst);
        lab.server.serve(
            Provider::Claude,
            Method::Get,
            "/api/oauth/usage",
            Route::status(200).responding_with(count_claude_usage),
        );
        lab.server.serve(
            Provider::Claude,
            Method::Get,
            "/api/oauth/usage?cedar_ember=1&skip_spend=1",
            Route::json(200, "{}"),
        );
        lab.server.serve(
            Provider::Claude,
            Method::Get,
            "/api/oauth/profile",
            Route::json(200, r#"{"account":{"uuid":"u"},"organization":{"uuid":"o"}}"#),
        );
        lab.server.serve(
            Provider::Claude,
            Method::Get,
            "/api/oauth/organizations",
            Route::status(403),
        );

        let ran = lab
            .cli
            .run(&["usage", "refresh", "--scheduled", "--json"])
            .await?;
        ran.ok()?;
        assert_eq!(MAX_IN_FLIGHT.load(Ordering::SeqCst), 1);
        assert_eq!(CLAUDE_HITS.load(Ordering::SeqCst), 7);
        assert!(
            lab.world
                .clock
                .slept()
                .iter()
                .filter(|d| *d >= &Duration::from_millis(1500) && *d <= &Duration::from_millis(3000))
                .count()
                >= 6
        );

        lab.world.clock.advance(Duration::from_secs(301));
        CLAUDE_HITS.store(0, Ordering::SeqCst);
        lab.server.replace(
            Provider::Claude,
            Method::Get,
            "/api/oauth/usage",
            Route::status(429)
                .reply_header("Retry-After", "5")
                .responding_with(count_claude_429),
        );
        let halted = lab
            .cli
            .run(&["usage", "refresh", "--scheduled", "--json"])
            .await?;
        assert_eq!(CLAUDE_HITS.load(Ordering::SeqCst), 1);
        let body = halted.value()?;
        let accounts = body["accounts"].as_array().ok_or("missing accounts")?;
        let anti = accounts
            .iter()
            .find(|row| row["account"]["id"] == lab.id.to_string())
            .ok_or("missing antigravity row")?;
        assert_eq!(anti["outcome"]["state"], "ok");
        let held_count = accounts
            .iter()
            .filter(|row| {
                row["account"]["provider"] == "claude"
                    && row["outcome"]["reason"] == "rate_limit_hold"
            })
            .count();
        assert_eq!(held_count, 6);
        for id in &claude_ids {
            assert!(
                accounts
                    .iter()
                    .any(|row| row["account"]["id"] == id.to_string())
            );
        }
        Ok(())
    })
    .await
}
