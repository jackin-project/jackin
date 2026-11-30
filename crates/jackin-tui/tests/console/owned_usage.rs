// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use jackin_console::screens::Go;
use jackin_core::{Clock, Secret, SecretBytes};
use jackin_testkit::{MemoryVault, TestResult};
use jackin_usage::accounts::{
    self, AccountRegistry, CandidateIdentity, ConnectionError, CredentialVault, UsageProvider,
};
use serde_json::Value;
use termrock::core::id::WidgetId;
use uuid::Uuid;

use super::support::Lab;

#[derive(Debug)]
pub(super) struct FixtureVault;

impl CredentialVault for FixtureVault {
    fn store(&self, _id: Uuid, _secret: &SecretBytes) -> Result<(), ConnectionError> {
        Ok(())
    }
    fn delete(&self, _id: Uuid) -> Result<(), ConnectionError> {
        Ok(())
    }
    fn load(&self, _id: Uuid) -> Result<SecretBytes, ConnectionError> {
        Err(ConnectionError::MissingCredential)
    }
}

pub(super) struct Expected<'a> {
    pub(super) account: &'a [&'a str],
    pub(super) board: &'a [&'a str],
    pub(super) absent: &'a [&'a str],
}

pub(super) struct ExpectedMetric<'a> {
    pub(super) name: &'a str,
    pub(super) present: &'a [&'a str],
    pub(super) absent: &'a [&'a str],
}

pub(super) async fn focus(lab: &mut Lab, dialog: &str, action: &str) -> TestResult {
    let button = WidgetId::of(dialog).sub(action);
    for _ in 0..24 {
        if lab.console.console().app().shell.focus.current() == Some(button) {
            return Ok(());
        }
        lab.step("tab").await?;
    }
    Err(format!("cannot focus {action}: {}", lab.console.screen()).into())
}

pub(super) async fn activate(lab: &mut Lab, dialog: &str, action: &str) -> TestResult {
    focus(lab, dialog, action).await?;
    lab.step("enter").await
}

pub(super) const BOARD: &str = "usage.connected_board";
const ACCOUNT: &str = "accounts.usage_connection";

pub(super) async fn select_reading(lab: &mut Lab, index: usize) -> TestResult {
    focus(lab, BOARD, "readings").await?;
    lab.step("home").await?;
    for _ in 0..index {
        lab.console.keys("down")?;
    }
    activate(lab, BOARD, "save").await
}

pub(super) async fn inspect(
    provider: UsageProvider,
    snapshot: Value,
    expected: Expected<'_>,
) -> TestResult {
    journey(provider, snapshot, expected, None).await
}

pub(super) async fn journey(
    provider: UsageProvider,
    snapshot: Value,
    expected: Expected<'_>,
    metric: Option<(&str, &[&str])>,
) -> TestResult {
    let metric = metric.map(|(name, present)| ExpectedMetric {
        name,
        present,
        absent: &[],
    });
    journey_metrics(provider, snapshot, expected, metric.as_slice()).await
}

pub(super) async fn journey_metrics(
    provider: UsageProvider,
    snapshot: Value,
    expected: Expected<'_>,
    metrics: &[ExpectedMetric<'_>],
) -> TestResult {
    let mut lab = Lab::open().await?;
    let path = lab
        .console
        .config()
        .path()
        .as_path()
        .parent()
        .ok_or("config directory")?
        .join(accounts::DATABASE_PATH);
    let mut db = AccountRegistry::with_vault(&path, Arc::new(FixtureVault))?;
    let label = format!("Fixture {provider}");
    let identity = if matches!(
        provider,
        UsageProvider::Zai
            | UsageProvider::OpenRouter
            | UsageProvider::Mimo
            | UsageProvider::Kimi
            | UsageProvider::MiniMax
    ) {
        CandidateIdentity::api_key(&Secret::new("synthetic".into()))
    } else {
        CandidateIdentity::OAuth(Some("synthetic".into()))
    };
    db.add_with_snapshot(
        &jackin_core::CriticalWrite::begin(),
        provider,
        &label,
        &identity,
        &SecretBytes::new(vec![1]),
        (lab.rig.world.clock.now().0, &snapshot),
    )?;
    lab.console
        .console()
        .app()
        .go(Go::Accounts { select: None });
    lab.step("N").await?;
    let list = lab.console.screen_at(180, 80);
    let product = jackin_console::usage_connections::PRODUCTS
        .iter()
        .find(|(key, _)| *key == provider.as_str())
        .ok_or("missing product label")?
        .1;
    assert!(list.contains(&format!("{label} · {product}")), "{list}");
    activate(&mut lab, ACCOUNT, "save").await?;
    activate(&mut lab, ACCOUNT, "save").await?;
    let account = lab.console.screen_at(180, 120);
    for text in expected.account {
        assert!(
            account.contains(text),
            "missing account detail {text:?}\n{account}"
        );
    }
    activate(&mut lab, ACCOUNT, "save").await?;
    lab.step("esc").await?;
    lab.console.console().app().go(Go::AllUsage);
    lab.console.settle().await?;
    let overview = lab.console.screen_at(180, 120);
    assert!(overview.contains("All Usage"), "{overview}");
    let fake = Arc::clone(&lab.rig.world.clock);
    let clock: Arc<dyn Clock> = fake;
    let endpoints = lab.rig.world.usage.get().await?.endpoints();
    let vault: Arc<dyn CredentialVault> = Arc::<MemoryVault>::clone(&lab.rig.world.vault);
    let total = jackin_tui::read_usage_board(
        &jackin_usage::onboarding::OwnedLogin::new(path.clone(), endpoints, clock, vault),
        false,
    )?
    .rows
    .len();
    if total > 1 {
        activate(&mut lab, BOARD, "save").await?;
    }
    let board = format!("{overview}\n{}", lab.console.screen_at(180, 120));
    for text in expected.board {
        assert!(board.contains(text), "missing board row {text:?}\n{board}");
    }
    for text in expected.absent {
        assert!(
            !account.contains(text) && !board.contains(text),
            "unexpected {text:?}\n{account}\n{board}"
        );
    }
    let mut remaining: Vec<_> = metrics.iter().collect();
    for index in 0..total {
        if remaining.is_empty() {
            return Ok(());
        }
        if total > 1 {
            select_reading(&mut lab, index).await?;
        } else {
            activate(&mut lab, BOARD, "save").await?;
        }
        let screen = lab.console.screen_at(180, 100);
        if let Some((position, view)) =
            remaining.iter().enumerate().find_map(|(position, metric)| {
                metric_dialog(&screen, &format!("{label} · {}", metric.name))
                    .map(|view| (position, view))
            })
        {
            let metric = remaining.remove(position);
            for value in metric.present {
                assert!(
                    view.contains(value),
                    "missing metric detail {value:?}\n{view}"
                );
            }
            for value in metric.absent {
                assert!(
                    !view.contains(value),
                    "unexpected metric detail {value:?}\n{view}"
                );
            }
        }
        if !remaining.is_empty() {
            activate(&mut lab, BOARD, "save").await?;
        }
    }
    if let Some(metric) = remaining.first() {
        return Err(format!("metric {} unavailable", metric.name).into());
    }
    Ok(())
}

fn metric_dialog(screen: &str, title: &str) -> Option<String> {
    let decorated_title = format!("╭─ {title} ─");
    let mut headers = screen.lines().enumerate().flat_map(|(row, line)| {
        line.match_indices(decorated_title.as_str())
            .map(move |(start, _)| (row, line, start))
    });
    let (top, header, start) = headers.next()?;
    if headers.next().is_some() {
        return None;
    }
    let left = header[..start].chars().count();
    let width = header[start..].chars().position(|ch| ch == '╮')? + 1;
    let mut rows = screen
        .lines()
        .skip(top)
        .map(|line| line.chars().skip(left).take(width).collect::<String>());
    let mut dialog = vec![rows.next()?];
    for row in rows {
        if row.starts_with('╰') && row.ends_with('╯') {
            dialog.push(row);
            return Some(dialog.join("\n"));
        }
        if !row.starts_with('│') || !row.ends_with('│') {
            return None;
        }
        dialog.push(row);
    }
    None
}
