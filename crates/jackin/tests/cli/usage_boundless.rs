// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;
use std::time::Duration;

use jackin::ExitClass;
use jackin_core::{AccountName, AccountRegion, CriticalWrite, Provider, Secret};
use jackin_testkit::{Method, Route, TestResult, UsageServer, World, guard};
use jackin_usage::accounts::{
    AccountRegistry, CandidateIdentity, CredentialVault, DATABASE_PATH, UsageProvider,
};
use jackin_usage::connected::KeyConnection;
use serde_json::{Value, json};

use super::support::{Failure, Harness, failed};

const KEY: &str = "SECRET_TOKEN_BOUNDLESS";
const QUOTA_PATH: &str = "/v1/quota";
const CREDITS_PATH: &str = "/v1/credits";
const RENEWAL_EPOCH: i64 = 1_801_212_014;

const MEGA_QUOTA: &str = r#"{"accounts":[{"id":"org_mega","label":"Mega Unlimited","windows":[{"id":"unlimited","kind":"other","label":"Unlimited refill","usedPercent":37.5}]}],"version":1}"#;
const MAX_QUOTA: &str = r#"{"accounts":[{"id":"org_max","label":"Max Unlimited","windows":[{"id":"unlimited","kind":"other","label":"Unlimited refill","usedPercent":0}]}],"version":1}"#;
const MAX_FULL_QUOTA: &str = r#"{"accounts":[{"id":"org_max","label":"Max Unlimited","windows":[{"id":"unlimited","kind":"other","label":"Unlimited refill","usedPercent":100}]}],"version":1}"#;
const FIXED_QUOTA: &str = r#"{"accounts":[{"id":"org_team","label":"Team","windows":[{"id":"unlimited","kind":"other","label":"Unlimited refill","usedPercent":20}]}],"version":1}"#;

const MEGA_CREDITS: &str = r#"{"balance":0,"currency":"usd","key":{"limit":null,"spent":0},"object":"credits","total_credits":0,"total_spent":0,"plan":{"allowance":0,"left":0,"overage":false,"percent":0,"name":"Mega Unlimited","period_end":"2027-01-29T08:40:14.000Z","price":500,"status":"active","team_credits":0,"tier":500,"used":0}}"#;
const MAX_CREDITS: &str = r#"{"balance":0,"currency":"usd","key":{"limit":null,"spent":0},"object":"credits","total_credits":0,"total_spent":0,"plan":{"allowance":0,"left":0,"overage":false,"percent":0,"name":"Max Unlimited","period_end":"2027-01-29T08:40:14.000Z","price":200,"status":"active","team_credits":0,"tier":200,"used":0}}"#;
const FIXED_CREDITS: &str = r#"{"balance":25.5,"currency":"usd","key":{"limit":null,"spent":0},"object":"credits","total_credits":25.5,"total_spent":0,"plan":{"allowance":0,"left":0,"overage":false,"percent":0,"name":"Team","period_end":"2027-01-29T08:40:14.000Z","price":0,"status":"active","team_credits":5,"tier":0,"used":0}}"#;

fn serve(server: &UsageServer, quota: &str, credits: &str) {
    serve_for_host(server, quota, credits, None);
}

fn serve_for_host(server: &UsageServer, quota: &str, credits: &str, host: Option<&str>) {
    let bearer = format!("Bearer {KEY}");
    let route = |body: &str| {
        let route = Route::json(200, body).requires_header("authorization", &bearer);
        match host {
            Some(host) => route.requires_header("host", host),
            None => route,
        }
    };
    server.replace(Provider::Boundless, Method::Get, QUOTA_PATH, route(quota));
    server.replace(
        Provider::Boundless,
        Method::Get,
        CREDITS_PATH,
        route(credits),
    );
}

async fn connected(
    label: &str,
    region: Option<&str>,
) -> Result<(World, Harness, UsageServer, String), Failure> {
    let world = World::builder().build()?;
    let server = UsageServer::start().await?;
    let mut cli = Harness::new(&world);
    cli.usage_endpoints = server.endpoints();
    let root = cli
        .config_path
        .as_path()
        .parent()
        .ok_or("config directory")?
        .to_path_buf();
    let vault: Arc<dyn CredentialVault> = Arc::clone(&cli.usage_vault);
    let mut db = AccountRegistry::with_vault(&root.join(DATABASE_PATH), vault)?;
    let key = Secret::new(KEY.to_owned());
    let connection = KeyConnection::for_provider(Provider::Boundless, region)?;
    let id = db.add(
        &CriticalWrite::begin(),
        UsageProvider::Boundless,
        None,
        label,
        &CandidateIdentity::api_key(&key),
        &connection.encode(&key)?,
    )?;
    drop(db);
    Ok((world, cli, server, id.to_string()))
}

fn env_account(name: &str, var: &str) -> String {
    env_account_region(name, var, None)
}

fn env_account_region(name: &str, var: &str, region: Option<&str>) -> String {
    let region = region.map(|region| format!("region = \"{region}\"\n"));
    format!(
        "[accounts.{name}]\nprovider = \"boundless\"\n{}credential = {{ source = \"env\", var = \"{var}\" }}\n",
        region.unwrap_or_default()
    )
}

async fn host_harness(world: &World, config: &str) -> Result<Harness, Failure> {
    let server = world.usage.get().await?;
    let mut harness = Harness::new(world);
    harness.usage_endpoints = server.endpoints();
    harness.write_config(config)?;
    Ok(harness)
}

#[tokio::test]
async fn mega_unlimited_refresh_shows_refill_percent_and_renewal_date() -> TestResult {
    guard(async {
        let (_world, cli, server, id) = connected("Mega", Some("us")).await?;
        serve(&server, MEGA_QUOTA, MEGA_CREDITS);
        let refreshed = cli
            .run(&["usage", "refresh", "--json", "--account", &id])
            .await?;
        refreshed.ok()?;
        let snapshot = cli.run(&["usage", "--json"]).await?;
        snapshot.ok()?;
        let snapshot: Value = serde_json::from_str(&snapshot.stdout)?;
        let usage = &snapshot["accounts"][0]["usage"];
        assert_eq!(usage["plan"], "Mega Unlimited");
        let refill = &usage["resources"]["unlimited"];
        assert_eq!(refill["unit"], "percent");
        assert_eq!(refill["used"], json!(37.5));
        assert_eq!(refill["limit"], json!(100.0));
        assert_eq!(refill["remaining"], json!(62.5));
        assert_eq!(refill["resets_at"], json!(RENEWAL_EPOCH));
        assert_eq!(refill["label"], "Unlimited refill");
        assert!(usage["resources"].get("balance").is_none(), "{usage}");
        let details = cli.run(&["usage", "details", "--account", &id]).await?;
        details.ok()?;
        for expected in [
            "Boundless",
            "Mega Unlimited",
            "Unlimited refill",
            "38% used",
            "62% left",
            "29 Jan 2027",
            "region United States",
            "plan status active",
            "overage off",
            "team credits 0.00 USD",
        ] {
            assert!(
                details.stdout.contains(expected),
                "{expected}\n{}",
                details.stdout
            );
        }
        assert!(!details.stdout.contains(KEY));
        let details_json = cli
            .run(&["usage", "details", "--json", "--account", &id])
            .await?;
        details_json.ok()?;
        let details_json: Value = serde_json::from_str(&details_json.stdout)?;
        let lines = details_json["accounts"][0]["details"]
            .as_array()
            .ok_or("details lines")?;
        for expected in [
            "Region · United States",
            "Plan status · active",
            "Overage · Off",
            "Team credits · 0.00 USD",
        ] {
            assert!(
                lines.iter().any(|line| line == expected),
                "{expected}: {lines:?}"
            );
        }
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn max_unlimited_accepts_zero_and_full_refill_percentages() -> TestResult {
    guard(async {
        let (world, cli, server, id) = connected("Max", None).await?;
        serve(&server, MAX_QUOTA, MAX_CREDITS);
        cli.run(&["usage", "refresh", "--json", "--account", &id])
            .await?
            .ok()?;
        let snapshot = cli.run(&["usage", "--json"]).await?;
        snapshot.ok()?;
        let snapshot: Value = serde_json::from_str(&snapshot.stdout)?;
        let usage = &snapshot["accounts"][0]["usage"];
        assert_eq!(usage["plan"], "Max Unlimited");
        assert_eq!(usage["resources"]["unlimited"]["used"], json!(0.0));
        assert_eq!(usage["resources"]["unlimited"]["remaining"], json!(100.0));
        assert_eq!(
            usage["resources"]["unlimited"]["resets_at"],
            json!(RENEWAL_EPOCH)
        );
        world.clock.advance(Duration::from_secs(31));
        server.replace(
            Provider::Boundless,
            Method::Get,
            QUOTA_PATH,
            Route::json(200, MAX_FULL_QUOTA)
                .requires_header("authorization", &format!("Bearer {KEY}")),
        );
        cli.run(&["usage", "refresh", "--json", "--account", &id])
            .await?
            .ok()?;
        let snapshot = cli.run(&["usage", "--json"]).await?;
        snapshot.ok()?;
        let snapshot: Value = serde_json::from_str(&snapshot.stdout)?;
        let usage = &snapshot["accounts"][0]["usage"];
        assert_eq!(usage["resources"]["unlimited"]["used"], json!(100.0));
        assert_eq!(usage["resources"]["unlimited"]["remaining"], json!(0.0));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fixed_plan_with_positive_balance_shows_the_balance() -> TestResult {
    guard(async {
        let (_world, cli, server, id) = connected("Team", None).await?;
        serve(&server, FIXED_QUOTA, FIXED_CREDITS);
        cli.run(&["usage", "refresh", "--json", "--account", &id])
            .await?
            .ok()?;
        let snapshot = cli.run(&["usage", "--json"]).await?;
        snapshot.ok()?;
        let snapshot: Value = serde_json::from_str(&snapshot.stdout)?;
        let usage = &snapshot["accounts"][0]["usage"];
        assert_eq!(usage["plan"], "Team");
        let balance = &usage["resources"]["balance"];
        assert_eq!(balance["kind"], "balance");
        assert_eq!(balance["unit"], "usd");
        assert_eq!(balance["currency"], "USD");
        assert_eq!(balance["exponent"], 2);
        assert_eq!(balance["available"], 2550);
        let details = cli.run(&["usage", "details", "--account", &id]).await?;
        details.ok()?;
        assert!(
            details.stdout.contains("Balance")
                && details.stdout.contains("25.50")
                && details.stdout.contains("team credits 5.00 USD"),
            "{}",
            details.stdout
        );
        let overview = cli.run(&["usage"]).await?;
        overview.ok()?;
        assert!(
            overview.stdout.contains("Boundless") && overview.stdout.contains("Team"),
            "{}",
            overview.stdout
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn eu_region_is_saved_and_shown() -> TestResult {
    guard(async {
        let (_world, cli, server, id) = connected("Europe", Some("eu")).await?;
        serve_for_host(
            &server,
            MEGA_QUOTA,
            MEGA_CREDITS,
            Some("api.eu.inference.boundless.network"),
        );
        cli.run(&["usage", "refresh", "--json", "--account", &id])
            .await?
            .ok()?;
        let details = cli.run(&["usage", "details", "--account", &id]).await?;
        details.ok()?;
        assert!(
            details.stdout.contains("region Europe"),
            "{}",
            details.stdout
        );
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn blank_window_ids_keep_the_api_label_without_reserving_unlimited() -> TestResult {
    guard(async {
        let (_world, cli, server, id) = connected("Custom", None).await?;
        let quota = r#"{"accounts":[{"id":"org_custom","label":"Custom","windows":[{"id":"","kind":"other","label":"Weekly refill","usedPercent":10}]}],"version":1}"#;
        serve(&server, quota, MEGA_CREDITS);
        cli.run(&["usage", "refresh", "--json", "--account", &id])
            .await?
            .ok()?;
        let snapshot = cli.run(&["usage", "--json"]).await?;
        snapshot.ok()?;
        let snapshot: Value = serde_json::from_str(&snapshot.stdout)?;
        let resources = &snapshot["accounts"][0]["usage"]["resources"];
        assert_eq!(resources["window"]["used"], json!(10.0));
        assert!(resources.get("unlimited").is_none(), "{resources}");
        let details = cli.run(&["usage", "details", "--account", &id]).await?;
        details.ok()?;
        assert!(
            details.stdout.contains("Weekly refill"),
            "{}",
            details.stdout
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_balance_colliding_with_a_window_id_keeps_both_resources() -> TestResult {
    guard(async {
        let (_world, cli, server, id) = connected("Collision", None).await?;
        let quota = r#"{"accounts":[{"id":"org_collision","label":"Team","windows":[{"id":"balance","kind":"other","label":"Balance window","usedPercent":5}]}],"version":1}"#;
        serve(&server, quota, FIXED_CREDITS);
        cli.run(&["usage", "refresh", "--json", "--account", &id])
            .await?
            .ok()?;
        let snapshot = cli.run(&["usage", "--json"]).await?;
        snapshot.ok()?;
        let snapshot: Value = serde_json::from_str(&snapshot.stdout)?;
        let resources = &snapshot["accounts"][0]["usage"]["resources"];
        assert_eq!(resources["balance"]["kind"], "consumption");
        assert_eq!(resources["balance"]["used"], json!(5.0));
        assert_eq!(resources["balance-2"]["kind"], "balance");
        assert_eq!(resources["balance-2"]["available"], 2550);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn team_credits_use_the_credits_currency() -> TestResult {
    guard(async {
        let (_world, cli, server, id) = connected("Europe", Some("eu")).await?;
        let credits = r#"{"balance":25.5,"currency":"eur","key":{"limit":null,"spent":0},"object":"credits","total_credits":25.5,"total_spent":0,"plan":{"allowance":0,"left":0,"overage":false,"percent":0,"name":"Team","period_end":"2027-01-29T08:40:14.000Z","price":0,"status":"active","team_credits":5,"tier":0,"used":0}}"#;
        serve(&server, FIXED_QUOTA, credits);
        cli.run(&["usage", "refresh", "--json", "--account", &id])
            .await?
            .ok()?;
        let details = cli.run(&["usage", "details", "--account", &id]).await?;
        details.ok()?;
        assert!(
            details.stdout.contains("team credits 5.00 EUR"),
            "{}",
            details.stdout
        );
        assert!(
            details.stdout.contains("25.50 EUR"),
            "{}",
            details.stdout
        );
        let details_json = cli
            .run(&["usage", "details", "--json", "--account", &id])
            .await?;
        details_json.ok()?;
        let details_json: Value = serde_json::from_str(&details_json.stdout)?;
        let lines = details_json["accounts"][0]["details"]
            .as_array()
            .ok_or("details lines")?;
        assert!(
            lines
                .iter()
                .any(|line| line == "Team credits · 5.00 EUR"),
            "{lines:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn host_usage_reads_boundless_from_env_without_leaking_the_key() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = host_harness(&world, &env_account("boundless", "BOUNDLESS_API_KEY")).await?;
        cli.env
            .push(("BOUNDLESS_API_KEY".to_owned(), KEY.to_owned()));
        let server = world.usage.get().await?;
        serve(server, FIXED_QUOTA, FIXED_CREDITS);
        let ran = cli.run(&["usage", "host"]).await?;
        ran.ok()?;
        assert!(
            ran.stdout
                .contains("boundless\tboundless\tUnlimited refill\t20% used\t80% left\t-\tresets 2027-01-29T08:40:14Z"),
            "{}",
            ran.stdout
        );
        assert!(
            ran.stdout
                .contains("boundless\tboundless\tBalance\t-\t25.50 USD left\t-\t-"),
            "{}",
            ran.stdout
        );
        assert!(!ran.stdout.contains(KEY) && !ran.stderr.contains(KEY));
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn host_usage_rejects_billing_keys_without_a_request() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = host_harness(&world, &env_account("billing", "BOUNDLESS_API_KEY")).await?;
        let billing = "sk-bill-SECRET_TOKEN_BOUNDLESS";
        cli.env
            .push(("BOUNDLESS_API_KEY".to_owned(), billing.to_owned()));
        let ran = cli.run(&["usage", "host"]).await?;
        ran.ok()?;
        assert!(
            ran.stdout.contains(
                "billing\tboundless\tunavailable\tnot supported: Boundless billing keys cannot read usage; use an inference key"
            ),
            "{}",
            ran.stdout
        );
        assert!(!ran.stdout.contains(billing) && !ran.stderr.contains(billing));
        let server = world.usage.get().await?;
        let mismatches = server.mismatches();
        assert!(mismatches.is_empty(), "{mismatches:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn host_usage_maps_401_to_an_expired_login() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = host_harness(&world, &env_account("boundless", "BOUNDLESS_API_KEY")).await?;
        cli.env
            .push(("BOUNDLESS_API_KEY".to_owned(), KEY.to_owned()));
        let server = world.usage.get().await?;
        server.serve(
            Provider::Boundless,
            Method::Get,
            QUOTA_PATH,
            Route::status(401),
        );
        let ran = cli.run(&["usage", "host"]).await?;
        ran.ok()?;
        assert!(
            ran.stdout
                .contains("boundless\tboundless\tunavailable\tlogin expired or rejected"),
            "{}",
            ran.stdout
        );
        assert!(!ran.stdout.contains(KEY) && !ran.stderr.contains(KEY));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn host_usage_reads_the_eu_region_from_config() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = host_harness(
            &world,
            &env_account_region("boundless", "BOUNDLESS_API_KEY", Some("eu")),
        )
        .await?;
        cli.env
            .push(("BOUNDLESS_API_KEY".to_owned(), KEY.to_owned()));
        let server = world.usage.get().await?;
        serve_for_host(
            server,
            FIXED_QUOTA,
            FIXED_CREDITS,
            Some("api.eu.inference.boundless.network"),
        );
        let ran = cli.run(&["usage", "host"]).await?;
        ran.ok()?;
        assert!(
            ran.stdout.contains(
                "boundless\tboundless\tUnlimited refill\t20% used\t80% left\t-\tresets 2027-01-29T08:40:14Z"
            ),
            "{}",
            ran.stdout
        );
        assert!(
            ran.stdout
                .contains("boundless\tboundless\tBalance\t-\t25.50 USD left\t-\t-"),
            "{}",
            ran.stdout
        );
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn host_usage_maps_429_to_a_retry_time() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = host_harness(&world, &env_account("boundless", "BOUNDLESS_API_KEY")).await?;
        cli.env
            .push(("BOUNDLESS_API_KEY".to_owned(), KEY.to_owned()));
        let server = world.usage.get().await?;
        server.serve(
            Provider::Boundless,
            Method::Get,
            QUOTA_PATH,
            Route::status(429).reply_header("Retry-After", "60"),
        );
        let ran = cli.run(&["usage", "host"]).await?;
        ran.ok()?;
        assert!(
            ran.stdout.contains(
                "boundless\tboundless\tunavailable\trate limited, retry at 2026-01-01T00:01:00Z"
            ),
            "{}",
            ran.stdout
        );
        assert!(!ran.stdout.contains(KEY) && !ran.stderr.contains(KEY));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn connected_refresh_failure_on_401_is_reported_and_keeps_the_key_out_of_output() -> TestResult
{
    guard(async {
        let (_world, cli, server, id) = connected("Mega", Some("us")).await?;
        server.serve(
            Provider::Boundless,
            Method::Get,
            QUOTA_PATH,
            Route::status(401),
        );
        let refreshed = cli
            .run(&["usage", "refresh", "--json", "--account", &id])
            .await?;
        assert_eq!(refreshed.exit, ExitClass::Failure, "{}", refreshed.stdout);
        assert!(
            !refreshed.stdout.contains(KEY) && !refreshed.stderr.contains(KEY),
            "stdout:\n{}\nstderr:\n{}",
            refreshed.stdout,
            refreshed.stderr
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn account_add_saves_the_boundless_region_and_rejects_other_providers() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let mut cli = host_harness(&world, "").await?;
        cli.env
            .push(("BOUNDLESS_API_KEY".to_owned(), KEY.to_owned()));
        cli.run(&[
            "account",
            "add",
            "boundless",
            "--name",
            "europe",
            "--region",
            "eu",
            "--credential",
            "env:BOUNDLESS_API_KEY",
        ])
        .await?
        .ok()?;
        let config = cli.stored().await?;
        let account = config
            .account(&AccountName::parse("europe")?)
            .ok_or("the account")?;
        assert_eq!(account.region(), Some(AccountRegion::Eu));
        let other = cli
            .run(&[
                "account",
                "add",
                "openrouter",
                "--name",
                "us",
                "--region",
                "us",
                "--credential",
                "env:BOUNDLESS_API_KEY",
            ])
            .await?;
        failed(
            &other,
            ExitClass::Usage,
            &["--region applies to boundless accounts"],
        )?;
        let invalid = cli
            .run(&[
                "account",
                "add",
                "boundless",
                "--name",
                "bad",
                "--region",
                "ap",
                "--credential",
                "env:BOUNDLESS_API_KEY",
            ])
            .await?;
        failed(&invalid, ExitClass::Usage, &["--region expected us or eu"])?;
        let config = cli.stored().await?;
        assert!(config.account(&AccountName::parse("us")?).is_none());
        assert!(config.account(&AccountName::parse("bad")?).is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn team_credits_round_fractional_cents_exactly() -> TestResult {
    guard(async {
        let (world, cli, server, id) = connected("Team", Some("eu")).await?;
        for (index, (raw, expected)) in [
            ("1.005", "1.01"),
            ("2.675", "2.68"),
            ("10.075", "10.08"),
        ]
        .into_iter()
        .enumerate()
        {
            if index > 0 {
                world.clock.advance(Duration::from_secs(31));
            }
            let credits = format!(
                r#"{{"balance":25.5,"currency":"usd","key":{{"limit":null,"spent":0}},"object":"credits","total_credits":25.5,"total_spent":0,"plan":{{"allowance":0,"left":0,"overage":false,"percent":0,"name":"Team","period_end":"2027-01-29T08:40:14.000Z","price":0,"status":"active","team_credits":{raw},"tier":0,"used":0}}}}"#
            );
            serve(&server, FIXED_QUOTA, &credits);
            cli.run(&["usage", "refresh", "--json", "--account", &id])
                .await?
                .ok()?;
            let details = cli.run(&["usage", "details", "--account", &id]).await?;
            details.ok()?;
            let expected_text = format!("team credits {expected} USD");
            assert!(
                details.stdout.contains(&expected_text),
                "{expected_text}\n{}",
                details.stdout
            );
            let details_json = cli
                .run(&["usage", "details", "--json", "--account", &id])
                .await?;
            details_json.ok()?;
            let details_json: Value = serde_json::from_str(&details_json.stdout)?;
            assert_eq!(
                details_json["accounts"][0]["usage"]["team_credits"].as_str(),
                Some(expected)
            );
            let lines = details_json["accounts"][0]["details"]
                .as_array()
                .ok_or("details lines")?;
            let expected_line = format!("Team credits · {expected} USD");
            assert!(
                lines
                    .iter()
                    .any(|line| line.as_str() == Some(expected_line.as_str())),
                "{expected_line}: {lines:?}"
            );
        }
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
}
