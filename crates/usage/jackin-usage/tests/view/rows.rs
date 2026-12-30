// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use jackin_testkit::{SeedRow, seed_usage_rows};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, FailureKind, UsageProvider};
use jackin_usage::view::render::{self, Ctx};
use jackin_usage::view::{Report, ViewFilter, build, report, text};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{NOW, OFFSET, Result};

const FETCHED: i64 = 1_795_534_500;

struct Rows {
    dir: tempfile::TempDir,
    ids: Vec<Uuid>,
}

impl Rows {
    fn new(rows: Vec<SeedRow<'_>>) -> Result<Rows> {
        let dir = tempfile::tempdir()?;
        let seeded = seed_usage_rows(&dir.path().join(DATABASE_PATH), rows)?;
        Ok(Rows {
            dir,
            ids: seeded.iter().map(|account| account.id).collect(),
        })
    }

    fn text(&self, kind: Report) -> Result<String> {
        let registry = AccountRegistry::open_read_only_with_vault(
            &self.dir.path().join(DATABASE_PATH),
            jackin_testkit::MemoryVault::shared(),
        )?
        .ok_or("the usage registry is missing")?;
        let view = build(&registry, &ViewFilter::default(), NOW, OFFSET)?;
        Ok(render::plain(&report(&view, &Ctx::new(80), kind)))
    }
}

fn row(provider: UsageProvider, snapshot: Value) -> SeedRow<'static> {
    SeedRow {
        provider,
        label: "Account",
        identity: None,
        fetched_at: FETCHED,
        snapshot,
        failure: None,
    }
}

fn has_line(text: &str, wanted: &str) -> bool {
    text.lines().any(|line| line.trim() == wanted)
}

#[test]
fn the_reconnect_command_names_the_id_in_the_form_asked_for() {
    let id = Uuid::from_u128(0xa000_0014_0000_4000_8000_0000_0000_0014);
    assert_eq!(
        text::reconnect_command(id, text::IdForm::Hyphenated),
        "jackin account usage reconnect a0000014-0000-4000-8000-000000000014"
    );
    assert_eq!(
        text::reconnect_command(id, text::IdForm::Simple),
        "jackin account usage reconnect a0000014000040008000000000000014"
    );
}

#[test]
fn a_spend_period_the_provider_did_not_report_is_not_shown_as_zero() -> Result<()> {
    let rows = Rows::new(vec![row(
        UsageProvider::OpenRouter,
        json!({"plan":"Pay-as-you-go","period_spend":{"today":{"spend":1.5}},"resources":{}}),
    )])?;
    let text = rows.text(Report::Details)?;
    assert!(has_line(&text, "Spend          today 1.50 USD"), "{text}");
    assert!(!text.contains("week"), "{text}");
    assert!(!text.contains("month"), "{text}");
    Ok(())
}

#[test]
fn a_zai_reset_queued_behind_the_usable_one_is_queued_not_ready() -> Result<()> {
    let expiry = NOW.0 + 86_400;
    let rows = Rows::new(vec![row(
        UsageProvider::Zai,
        json!({"plan":"GLM Coding Max",
            "resets":[
                {"expiresAt":expiry,"kind":"weekly","remaining":1,"usable":true},
                {"expiresAt":expiry,"kind":"weekly","remaining":1,"usable":false}],
            "resources":{"rateLimitResets":{"available":2,"expires_at":[expiry,expiry],"kind":"balance","unit":"resets"}}}),
    )])?;
    let text = rows.text(Report::Details)?;
    assert!(text.contains("Weekly reset"), "{text}");
    assert!(text.contains("1 ready"), "{text}");
    assert!(text.contains("1 queued"), "{text}");
    assert!(!text.contains("unavailable"), "{text}");
    assert!(text.contains("1  weekly ready "), "{text}");
    assert!(text.contains("2  weekly queued "), "{text}");
    assert!(text.contains("redeem a reset"), "{text}");
    Ok(())
}

#[test]
fn a_reset_the_provider_reports_unusable_stays_unavailable() -> Result<()> {
    let expiry = NOW.0 + 86_400;
    let rows = Rows::new(vec![row(
        UsageProvider::Claude,
        json!({"plan":"Max",
            "resets":[
                {"expiresAt":expiry,"kind":"weekly","remaining":1,"usable":true},
                {"expiresAt":expiry,"kind":"fable","remaining":1,"usable":false}],
            "resources":{"rateLimitResets":{"available":2,"expires_at":[expiry,expiry],"kind":"balance","unit":"resets"}}}),
    )])?;
    let text = rows.text(Report::Details)?;
    assert!(text.contains("Weekly reset"), "{text}");
    assert!(text.contains("1 ready"), "{text}");
    Ok(())
}

#[test]
fn a_usable_reset_with_nothing_remaining_is_unavailable_not_ready() -> Result<()> {
    let expiry = NOW.0 + 86_400;
    for provider in [UsageProvider::Claude, UsageProvider::Zai] {
        let rows = Rows::new(vec![row(
            provider,
            json!({"plan":"Max",
                "resets":[{"expiresAt":expiry,"kind":"weekly","remaining":0,"usable":true}],
                "resources":{}}),
        )])?;
        let text = rows.text(Report::Details)?;
        assert!(
            text.lines()
                .any(|line| line.contains("weekly") && line.contains("unavailable")),
            "{text}"
        );
        assert!(!text.contains("redeem"), "{text}");
    }
    Ok(())
}

#[test]
fn failures_show_scheduled_retries_and_reconnect_only_when_needed() -> Result<()> {
    let mut failing = row(UsageProvider::Claude, json!({"plan":"Max","resources":{}}));
    failing.failure = Some((
        FailureKind::Authentication,
        "the credential is missing; sign in again",
        NOW.0 - 60,
    ));
    let mut timing = row(UsageProvider::ChatGpt, json!({"plan":"Pro","resources":{}}));
    timing.label = "slow@example.com";
    timing.failure = Some((FailureKind::Timeout, "refresh timed out", NOW.0 - 600));
    let mut pending = row(
        UsageProvider::Antigravity,
        json!({"plan":"Pro","resources":{}}),
    );
    pending.label = "pending@example.test";
    pending.failure = Some((FailureKind::Timeout, "request timed out", NOW.0 - 60));
    let mut notice = row(
        UsageProvider::OpenRouter,
        json!({"notice": "The saved snapshot has no quota data"}),
    );
    notice.label = "notice@example.test";
    let rows = Rows::new(vec![failing, timing, pending, notice])?;
    let text = rows.text(Report::Usage)?;
    let command = format!(
        "jackin account usage reconnect {}",
        rows.ids[0].hyphenated()
    );
    assert_eq!(text.matches(&command).count(), 2, "{text}");
    let (_, attention) = text.split_once("Needs attention").ok_or("attention")?;
    let failures: Vec<_> = attention.split("FAILING").skip(1).collect();
    let auth = failures
        .iter()
        .find(|entry| entry.contains("credential is missing"))
        .ok_or("authentication failure")?;
    let auth = auth.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(!auth.contains("retry") && auth.contains(&command), "{auth}");
    let timeout = failures
        .iter()
        .find(|entry| entry.contains("refresh timed out"))
        .ok_or("timed-out failure")?;
    let timeout = timeout.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(timeout.contains("retry due since "), "{timeout}");
    let pending = failures
        .iter()
        .find(|entry| entry.contains("request timed out"))
        .ok_or("pending retry")?;
    let pending = pending.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(pending.contains("next retry in "), "{pending}");
    assert!(!pending.contains("reconnect") && !timeout.contains("reconnect"));
    let notice = failures
        .iter()
        .find(|entry| entry.contains("no quota data"))
        .ok_or("saved notice")?;
    let notice = notice.split("\n\n").next().ok_or("notice body")?;
    assert!(!notice.contains("retry"), "{notice}");
    assert!(
        !text.contains(&rows.ids[1].hyphenated().to_string()),
        "{text}"
    );
    Ok(())
}

#[test]
fn wallet_and_cap_readings_get_their_own_labeled_lines() -> Result<()> {
    let rows = Rows::new(vec![
        row(
            UsageProvider::Kimi,
            json!({"resources":{
                "booster":{"kind":"balance","unit":"millionths_of_cent","available":125_000_000,"limit":500_000_000},
                "monthlyChargeLimit":{"kind":"amount","unit":"minor_currency","exponent":2,"currency":"USD","amount":5_000},
                "monthlyChargeUsed":{"kind":"amount","unit":"minor_currency","exponent":2,"currency":"USD","amount":1_250}}}),
        ),
        row(
            UsageProvider::MiniMax,
            json!({"label":"MiniMax Balance","resources":{
                "balance/totalAvailable":{"label":"Available","kind":"balance","unit":"monetary units","exponent":2,"available":2_550}}}),
        ),
        row(
            UsageProvider::Grok,
            json!({"plan":"SuperGrok","resources":{},"extraUsageCap":{"unit":"usd","limit":25.0}}),
        ),
        row(
            UsageProvider::Grok,
            json!({"plan":"SuperGrok Heavy","resources":{},"extraUsageCap":{"unit":"eur","limit":12.5}}),
        ),
        row(
            UsageProvider::Mimo,
            json!({"plan":"max","resources":{
                "CNY/cash":{"kind":"balance","unit":"minor_currency","exponent":2,"currency":"CNY","available":1_200},
                "CNY/gift":{"kind":"balance","unit":"minor_currency","exponent":2,"currency":"CNY","available":300},
                "CNY/frozen":{"kind":"balance","unit":"minor_currency","exponent":2,"currency":"CNY","available":0},
                "CNY/totalAvailable":{"kind":"balance","unit":"minor_currency","exponent":2,"currency":"CNY","available":1_500},
                "daily/bills":{"kind":"history","unit":"records","label":"Daily bills","amount":2,
                    "details":["2026-11-01 to 2026-11-02 UTC","Total 4.50 CNY","2026-11-01 · Plan 2.00 CNY","2026-11-02 · Plan 2.50 CNY"]}}}),
        ),
    ])?;
    let text = rows.text(Report::Details)?;
    for wanted in [
        "Booster        125 cents",
        "Charge limit   50 USD",
        "Charged        12.50 USD",
        "Available      25.5 monetary units",
        "Extra cap      25 USD",
        "Extra cap      12.50 EUR",
        "Available      15 CNY · ≈ 2.07 USD",
        "Cash           12 CNY · ≈ 1.65 USD",
        "Gift           3 CNY · ≈ 0.41 USD",
        "Daily bills    2 records · 2026-11-01 to 2026-11-02 UTC",
        "Total 4.50 CNY",
        "2026-11-02 · Plan 2.50 CNY",
    ] {
        assert!(has_line(&text, wanted), "{wanted}\n{text}");
    }
    assert!(!text.contains("Frozen"), "{text}");
    assert!(!text.contains("Balance  "), "{text}");
    Ok(())
}

#[test]
fn a_reset_grant_with_several_remaining_counts_every_one_and_keeps_its_index() -> Result<()> {
    let expires = NOW.0 + 86_400;
    let rows = Rows::new(vec![row(
        UsageProvider::Claude,
        json!({"plan":"Max","resources":{},"resets":[
            {"id":"grant-0","kind":"session","remaining":1,"usable":true},
            {"id":"grant-a","kind":"session","remaining":3,"usable":true,"expiresAt":expires},
            {"id":"grant-b","kind":"weekly","remaining":2,"usable":true,"expiresAt":expires + 3_600},
            {"id":"grant-c","kind":"full","remaining":1,"usable":false,"expiresAt":expires + 7_200},
        ]}),
    )])?;
    let usage = rows.text(Report::Usage)?;
    assert!(usage.contains("Session reset"), "{usage}");
    assert!(usage.contains("3 ready"), "{usage}");
    assert!(usage.contains("Weekly reset"), "{usage}");
    assert!(usage.contains("2 ready"), "{usage}");
    let details = rows.text(Report::Details)?;
    assert!(details.contains("Session reset"), "{details}");
    assert!(details.contains("Weekly reset"), "{details}");
    for wanted in [
        "2  session ready ×3",
        "3  weekly  ready ×2",
        "4  full    unavailable",
    ] {
        assert!(details.contains(wanted), "{wanted}\n{details}");
    }
    assert!(!details.contains("1  session"), "{details}");
    Ok(())
}

#[test]
fn claude_subscription_credit_reports_linked_remaining_and_cycle_or_billing_guidance() -> Result<()>
{
    let end = NOW.0 + 5 * 86_400;
    for (plan, monthly) in [("Max", "100 USD"), ("Ultra", "200 USD")] {
        let rows = Rows::new(vec![row(
            UsageProvider::Claude,
            json!({"plan":plan,"resources":{
                "prepaidCredits":{"kind":"balance","unit":"usd","exponent":2,
                    "available":5000,"expires_at":end,"amount_at_risk_verified":false,"fetched_at":FETCHED,
                    "subscription_api_credit":{"remaining_minor":2500,"expires_at":end}}
            }}),
        )])?;
        for kind in [Report::Usage, Report::Details] {
            let shown = rows.text(kind)?;
            assert!(shown.contains("linked"), "{shown}");
            assert!(shown.contains(monthly), "{shown}");
            assert!(shown.contains("50 USD"), "{shown}");
            assert!(shown.contains("amount at risk not verified"), "{shown}");
            assert!(shown.contains("expires"), "{shown}");
        }
        let unknown = Rows::new(vec![row(
            UsageProvider::Claude,
            json!({"plan":plan,"resources":{}}),
        )])?;
        let shown = unknown.text(Report::Details)?;
        assert!(
            shown
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains("not known, look at claude.ai Settings > Billing"),
            "{shown}"
        );
        assert!(!shown.contains(" 0 USD"), "{shown}");
    }
    let pro = Rows::new(vec![row(
        UsageProvider::Claude,
        json!({"plan":"Pro","resources":{}}),
    )])?;
    assert!(!pro.text(Report::Usage)?.contains("Settings > Billing"));
    Ok(())
}
