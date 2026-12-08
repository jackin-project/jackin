// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use jackin::ExitClass;
use jackin_core::{Clock, Provider, Secret, SecretBytes, TerminalText};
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

use super::support::{Failure, Harness, Ran, ScriptedTerminal, Shared, until};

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
                [
                    "Claude Weekly",
                    "Argon Weekly",
                    "Session",
                    "Weekly",
                    "Claude Session",
                ]
                .into_iter()
                .find(|label| line.trim_start().starts_with(&format!("{label} ")))
            })
            .collect();
        assert_eq!(
            labels,
            [
                "Claude Weekly",
                "Claude Session",
                "Session",
                "Argon Weekly",
                "Weekly"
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
                "Personal · Argon Weekly",
                "Personal · Claude Session",
                "Personal · Claude Weekly",
                "Personal · Session",
                "Personal · Weekly"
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
        assert_eq!(body["schema"], 3);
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
        assert_eq!(body["schema"], 3);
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
        assert!(
            human.stdout.contains(
                "  skipped Antigravity (Google AI) · cached@example.com:\n          updated by the Antigravity status-line hook\n"
            ),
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
            "Unavailable",
            &CandidateIdentity::OAuth(Some("unavailable@example.com".into())),
            &SecretBytes::new(vec![1]),
            (
                lab.world.clock.now().0,
                &json!({"plan":"Ultra","resources":{}}),
            ),
        )?;
        drop(db);

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let ran = lab
            .cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .run()
            .await?;
        assert_eq!(ran.exit, ExitClass::Failure, "{ran:?}");
        let plain = TerminalText::sanitize(ran.stdout.as_bytes());
        let (rows, summary) = plain
            .as_str()
            .split_once("Refreshed 1 of 3 accounts · 1 skipped · 1 failed · ")
            .ok_or_else(|| format!("missing live summary in {ran:?}"))?;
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
            rows.contains(&format!("run: jackin account usage reconnect {missing}")),
            "{rows:?}"
        );
        assert!(
            summary.contains(
                "View usage: jackin usage · jackin usage details · jackin usage refresh --json"
            ),
            "{summary:?}"
        );
        assert!(ran.stdout.starts_with("\x1b[?25l"), "{ran:?}");
        assert!(ran.stdout.contains("\x1b[?25h"), "{ran:?}");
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
        let stdout = Shared::default();
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let refresh = lab
            .cli
            .command(&["usage", "refresh"])
            .terminal(terminal)
            .cancel(cancel.clone())
            .run_with_stdout(stdout.clone());
        let interrupt = async {
            held.arrived().await;
            let drawn = until(|| {
                TerminalText::sanitize(stdout.text().as_bytes())
                    .as_str()
                    .contains("1/2 · 1 active")
            })
            .await;
            cancel.cancel();
            drawn
        };
        let (ran, drawn) = tokio::join!(refresh, interrupt);
        held.release();
        let ran = ran?;
        drawn.map_err(|err| format!("{err}: {ran:?}"))?;
        assert_eq!(ran.exit, ExitClass::Cancelled, "{ran:?}");
        let plain = TerminalText::sanitize(ran.stdout.as_bytes());
        assert!(
            plain
                .as_str()
                .lines()
                .any(|line| line.starts_with("  skipped ")),
            "{ran:?}"
        );
        assert!(
            plain
                .as_str()
                .contains("Cancelled after 1 of 2 accounts (1 interrupted) · "),
            "{ran:?}"
        );
        let (_, after_erase) = ran
            .stdout
            .rsplit_once("\r\x1b[3A\x1b[0J")
            .ok_or_else(|| format!("missing footer erase in {ran:?}"))?;
        assert!(
            TerminalText::sanitize(after_erase.as_bytes())
                .as_str()
                .trim_start()
                .starts_with("Cancelled after "),
            "{ran:?}"
        );
        assert_eq!(ran.stdout.matches("\x1b[?25h").count(), 1, "{ran:?}");
        assert!(!plain.as_str().contains("Refreshed"), "{ran:?}");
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
        let live = cli.command(&args).terminal(terminal).run().await?;
        live.ok()?;
        let live_plain = TerminalText::sanitize(live.stdout.as_bytes());
        assert!(
            live_plain.as_str().starts_with("Refreshing 1 account…\n"),
            "{live:?}"
        );
        assert!(live.stdout.contains("\x1b[?25l"), "{live:?}");
        assert!(live.stdout.contains("\x1b[?25h"), "{live:?}");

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
        let interrupted = cli
            .command(&args)
            .terminal(terminal)
            .cancel(cancel)
            .run()
            .await?;
        assert_eq!(interrupted.exit, ExitClass::Cancelled, "{interrupted:?}");
        assert!(
            interrupted.stdout.starts_with("\x1b[?25l"),
            "{interrupted:?}"
        );
        assert!(
            interrupted
                .stdout
                .contains("Cancelled after 0 of 1 accounts"),
            "{interrupted:?}"
        );
        assert!(interrupted.stdout.ends_with("\x1b[?25h"), "{interrupted:?}");

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let mut json_args = args.to_vec();
        json_args.push("--json");
        let json = cli.command(&json_args).terminal(terminal).run().await?;
        json.ok()?;
        assert_eq!(json.value()?["accounts"][0]["account"]["id"], account);

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let silent = cli.command(&args).terminal(terminal).run().await?;
        silent.ok()?;
        let plain = TerminalText::sanitize(silent.stdout.as_bytes());
        assert!(
            plain
                .as_str()
                .starts_with("Refreshed 0 of 1 accounts · 1 skipped\n"),
            "{silent:?}"
        );
        assert!(!silent.stdout.contains("\x1b[?25"), "{silent:?}");

        cli.env.push(("NO_COLOR".to_owned(), "1".to_owned()));
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?.live();
        let plain_terminal = cli.command(&args).terminal(terminal).run().await?;
        plain_terminal.ok()?;
        assert_eq!(plain_terminal.stdout, plain.as_str());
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
            "Personal",
            &CandidateIdentity::OAuth(Some("ultra@example.com".into())),
            &SecretBytes::new(vec![1]),
            (world.clock.now().0, &json!({"plan":"Ultra","resources":{}})),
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
            human.stdout.contains("failed  Antigravity"),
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
            "Personal",
            &CandidateIdentity::OAuth(Some("ultra@example.com".into())),
            &SecretBytes::new(vec![1]),
            (world.clock.now().0, &json!({"plan":"Ultra","resources":{}})),
        )?;
        drop(db);
        let refreshed = cli
            .run(&["usage", "refresh", "--account", &id.to_string()])
            .await?;
        assert!(
            refreshed
                .stdout
                .contains("the credential is missing; sign in again"),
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
        "Personal",
        &CandidateIdentity::OAuth(Some("ultra.quota.owner@example.com".into())),
        &SecretBytes::new(vec![1]),
        (world.clock.now().0, &json!({"plan":"Ultra","resources":{}})),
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
    assert!(stdout.contains(&id.to_string()), "{stdout}");
    assert!(stdout.contains("sign in again"), "{stdout}");
    assert!(stdout.contains("status-line hook"), "{stdout}");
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
            human.stdout.lines().any(|line| line.trim() == command),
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
            "Platform",
            "org-refresh-skip",
        )?;

        let json_never = cli.run(&["usage", "refresh", "--json"]).await?;
        assert_eq!(json_never.exit, ExitClass::Ok, "{}", json_never.stderr);
        let body: Value = serde_json::from_str(&json_never.stdout)?;
        assert_eq!(body["schema"], 3);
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
            assert!(
                tty.stdout.contains("browser extension is not connected"),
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
        assert_eq!(body["schema"], 3);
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
            "OpenAI acct-a",
            "org-compact-refresh",
        )?;
        db.add_browser_snapshot_account(
            UsageProvider::GoogleCloudBilling,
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
        assert!(
            tty.stdout
                .contains("OpenAI Platform · acct-a: browser extension is not connected"),
            "{}",
            tty.stdout
        );
        assert!(
            tty.stdout
                .contains("Google Cloud · acct-b: browser extension is not connected"),
            "{}",
            tty.stdout
        );
        assert!(
            !tty.stdout.contains("OpenAI Platform · OpenAI acct-a"),
            "{}",
            tty.stdout
        );
        assert!(
            !tty.stdout.contains("Google Cloud · Google Cloud acct-b"),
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
            "OpenAI",
            "org-connected-refresh",
        )?;
        let gcp = db.add_browser_snapshot_account(
            UsageProvider::GoogleCloudBilling,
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
