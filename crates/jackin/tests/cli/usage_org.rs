// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use jackin::ExitClass;
use jackin_core::{Clock, Provider, Secret};
use jackin_testkit::{Method, Route, TestResult, UsageServer, guard};
use jackin_usage::accounts::{AccountRegistry, CredentialVault};
use jackin_usage::onboarding::OwnedLogin;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::org::{ALPHA, BETA, Fleet, LONER, key_of};
use super::support::Failure;

const KEY_BODY: &str = r#"{"data":{"is_management_key":false,"limit":100.0,"limit_remaining":40.0,
"usage_daily":1.0,"usage_weekly":2.0,"usage_monthly":3.0}}"#;
const LISTING: &str = "/v0/management/auth-files";

fn emails(report: &Value) -> Vec<String> {
    let mut emails: Vec<String> = report["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|account| account["account"]["email"].as_str().map(str::to_owned))
        .collect();
    emails.sort();
    emails
}

fn resource_names(report: &Value, email: &str) -> Vec<String> {
    report["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|account| account["account"]["email"] == email)
        .and_then(|account| account["usage"]["resources"].as_object())
        .map_or_else(Vec::new, |map| map.keys().cloned().collect())
}

#[tokio::test]
async fn organization_scope_rewrites_expired_credit_renew_commands() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.organize().await?;
        let root = fleet
            .cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let shared = Arc::clone(&fleet.vault);
        let stored: Arc<dyn CredentialVault> = shared;
        let db = AccountRegistry::with_vault(&root.join("usage/accounts.sqlite3"), stored)?;
        let id = fleet.ids["alpha"];
        let now = Clock::now(fleet.world.clock.as_ref()).0;
        db.put_snapshot(
            id,
            db.version(id)?,
            now,
            &json!({
                "plan": "Seeded",
                "resources": {
                    "platformCredits": {
                        "kind": "balance",
                        "label": "API credit balance",
                        "unit": "usd",
                        "exponent": 2,
                        "available": 100.0,
                        "expires_at": now - 60,
                        "fetched_at": now - 2 * 86_400
                    }
                }
            }),
        )?;
        drop(db);
        let scoped = fleet
            .run_ok(&["usage", "--org", "alpha", "--json"])
            .await?
            .value()?;
        let account = scoped["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["account"]["id"] == json!(id))
            .ok_or("missing scoped account")?;
        let expected = "jackin usage refresh --org alpha";
        assert_eq!(
            account["usage"]["resources"]["platformCredits"]["renew_command"], expected,
            "{account}"
        );
        assert_eq!(
            account["usage"]["credit_balances"][0]["renew_command"], expected,
            "{account}"
        );
        assert_eq!(
            account["usage"]["expired_credits"][0]["renew_command"], expected,
            "{account}"
        );
        let unscoped = fleet.run_ok(&["usage", "--json"]).await?.value()?;
        let account = unscoped["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["account"]["id"] == json!(id))
            .ok_or("missing unscoped account")?;
        assert_eq!(
            account["usage"]["expired_credits"][0]["renew_command"], "jackin usage refresh",
            "{account}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_organization_field_appears_only_when_a_report_is_filtered() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.organize().await?;
        for args in [
            &["usage", "--json"][..],
            &["usage", "snapshot", "--json"],
            &["usage", "details", "--json"],
            &["usage", "plan", "--json"],
            &["usage", "providers", "--json"],
        ] {
            let plain = fleet.run_ok(args).await?.value()?;
            assert!(plain.get("organization").is_none(), "{args:?}");
        }
        for args in [
            &["usage", "--org", "alpha", "--json"][..],
            &["usage", "--org", "alpha", "snapshot", "--json"],
            &["usage", "snapshot", "--org", "alpha", "--json"],
            &["usage", "details", "--org", "alpha", "--json"],
            &["usage", "plan", "--org", "alpha", "--json"],
            &["usage", "providers", "--org", "alpha", "--json"],
        ] {
            let scoped = fleet.run_ok(args).await?.value()?;
            assert_eq!(scoped["organization"], "alpha", "{args:?}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn json_reports_hold_only_the_accounts_of_the_organization() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.organize().await?;
        let all = fleet.run_ok(&["usage", "--json"]).await?.value()?;
        assert_eq!(emails(&all), [ALPHA, BETA, LONER]);
        for args in [
            &["usage", "--org", "alpha", "--json"][..],
            &["usage", "snapshot", "--org", "alpha", "--json"],
            &["usage", "details", "--org", "alpha", "--json"],
        ] {
            let scoped = fleet.run_ok(args).await?.value()?;
            assert_eq!(emails(&scoped), [ALPHA], "{args:?}");
            assert!(!scoped.to_string().contains("beta") && !scoped.to_string().contains("loner"));
        }
        let plan = fleet
            .run_ok(&["usage", "--org", "alpha", "--json"])
            .await?
            .value()?;
        for step in plan["spend_priority"].as_array().into_iter().flatten() {
            assert_eq!(step["account"], ALPHA);
        }
        let both = fleet
            .run_ok(&[
                "usage",
                "--org",
                "beta",
                "snapshot",
                "--provider",
                "openrouter",
                "--json",
            ])
            .await?
            .value()?;
        assert_eq!(emails(&both), [BETA]);
        let providers = |report: &Value| -> Option<u64> {
            report["providers"]
                .as_array()?
                .iter()
                .find(|row| row["id"] == "openrouter")?["account_count"]
                .as_u64()
        };
        assert_eq!(providers(&all), Some(3));
        assert_eq!(
            providers(
                &fleet
                    .run_ok(&["usage", "--org", "alpha", "--json"])
                    .await?
                    .value()?
            ),
            Some(1)
        );
        let catalog = fleet
            .run_ok(&["usage", "providers", "--org", "alpha", "--json"])
            .await?
            .value()?;
        assert_eq!(providers(&catalog), Some(1));
        let total = fleet
            .run_ok(&["usage", "providers", "--json"])
            .await?
            .value()?;
        assert_eq!(providers(&total), Some(3));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn text_reports_name_the_organization_and_hide_the_others() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.organize().await?;
        for args in [
            &["usage", "--org", "alpha"][..],
            &["usage", "snapshot", "--org", "alpha"],
            &["usage", "details", "--org", "alpha"],
            &["usage", "plan", "--org", "alpha"],
            &["usage", "providers", "--org", "alpha"],
        ] {
            let ran = fleet.run_ok(args).await?;
            let named = args.last() == Some(&"alpha");
            assert!(named);
            for foreign in ["beta", "loner", "example-b", "example-c"] {
                assert!(
                    !ran.stdout.contains(foreign),
                    "{args:?} names {foreign}:\n{}",
                    ran.stdout
                );
            }
            if args[1] != "plan" {
                assert!(
                    ran.stdout.contains("organization alpha"),
                    "{args:?}:\n{}",
                    ran.stdout
                );
            }
        }
        let providers = fleet
            .run_ok(&["usage", "providers", "--org", "alpha"])
            .await?;
        assert!(
            providers
                .stdout
                .contains("jackin usage details --provider <id> --org alpha"),
            "{}",
            providers.stdout
        );
        let report = fleet.run_ok(&["usage", "--org", "alpha"]).await?;
        assert!(report.stdout.contains(ALPHA) && report.stdout.contains("1 account"));
        let everyone = fleet.run_ok(&["usage"]).await?;
        assert!(!everyone.stdout.contains("organization"));
        assert!(everyone.stdout.contains(BETA) && everyone.stdout.contains(LONER));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn share_counts_only_the_accounts_of_the_organization() -> TestResult {
    guard(async {
        let fleet = Fleet::new(None)?;
        fleet.organize().await?;
        let rows = |value: Value| value["rows"].as_array().map_or(0, Vec::len);
        let all = rows(fleet.run_ok(&["usage", "share"]).await?.value()?);
        let alpha = rows(
            fleet
                .run_ok(&["usage", "share", "--org", "alpha"])
                .await?
                .value()?,
        );
        let via_flag = rows(
            fleet
                .run_ok(&["usage", "--org", "alpha", "share"])
                .await?
                .value()?,
        );
        assert!(alpha > 0);
        assert_eq!(all, alpha * 3);
        assert_eq!(via_flag, alpha);
        Ok(())
    })
    .await
}

fn serve_key(server: &UsageServer, email: &str, status: u16) {
    server.serve(
        Provider::Openrouter,
        Method::Get,
        "/api/v1/key",
        Route::json(status, KEY_BODY)
            .requires_header("authorization", &format!("Bearer {}", key_of(email))),
    );
}

#[tokio::test]
async fn refresh_requests_only_the_accounts_of_the_organization_and_syncs_no_hub() -> TestResult {
    guard(async {
        let server = UsageServer::start().await?;
        let fleet = Fleet::new(Some(&server))?;
        fleet.organize().await?;
        let root = fleet.cli.config_path.as_path().parent().ok_or("config directory")?.to_path_buf();
        let shared = Arc::clone(&fleet.vault);
        let vault: Arc<dyn CredentialVault> = shared;
        let shared = Arc::clone(&fleet.world.clock);
        let clock: Arc<dyn Clock> = shared;
        let login = OwnedLogin::new(
            root.join("usage/accounts.sqlite3"),
            server.endpoints(),
            clock,
            Arc::clone(&vault),
        );
        server.serve(
            Provider::Claude,
            Method::Get,
            LISTING,
            Route::json(
                200,
                r#"{"files":[{"id":"m1","provider":"claude","auth_index":"1","email":"hub-mirror@example-h.com"}]}"#,
            )
            .requires_header("authorization", "Bearer hubkey"),
        );
        login
            .connect_hub(
                &format!("{}/management.html", server.provider_base(Provider::Claude)),
                &Secret::new("hubkey".to_owned()),
                None,
                &CancellationToken::new(),
            )
            .await?;
        let mirrors = || -> Result<usize, Failure> {
            let registry = AccountRegistry::open_read_only_with_vault(
                &root.join("usage/accounts.sqlite3"),
                Arc::clone(&vault),
            )?
            .ok_or("registry")?;
            Ok(registry
                .list()?
                .iter()
                .filter(|account| account.email_str() == Some("hub-mirror@example-h.com"))
                .count())
        };
        assert_eq!(mirrors()?, 1);
        server.replace(
            Provider::Claude,
            Method::Get,
            LISTING,
            Route::json(200, r#"{"files":[]}"#).requires_header("authorization", "Bearer never"),
        );
        serve_key(&server, ALPHA, 200);

        let scoped = fleet.cli.run(&["usage", "refresh", "--org", "alpha", "--json"]).await?;
        scoped.ok()?;
        let report = scoped.value()?;
        assert_eq!(report["organization"], "alpha");
        assert_eq!(report["summary"]["total"], 1);
        assert_eq!(report["summary"]["refreshed"], 1);
        assert_eq!(report["summary"]["hubs_failed"], 0);
        assert_eq!(emails(&report), [ALPHA]);
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        assert_eq!(mirrors()?, 1);
        let after = fleet.run_ok(&["usage", "--json"]).await?.value()?;
        assert!(resource_names(&after, ALPHA).contains(&"keyLimit".to_owned()), "{after}");
        assert_eq!(resource_names(&after, BETA), ["session"]);
        assert_eq!(resource_names(&after, LONER), ["session"]);

        let outer = fleet.cli.run(&["usage", "--org", "alpha", "refresh", "--json"]).await?;
        outer.ok()?;
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        assert_eq!(mirrors()?, 1);

        server.replace(
            Provider::Claude,
            Method::Get,
            LISTING,
            Route::json(200, r#"{"files":[]}"#).requires_header("authorization", "Bearer hubkey"),
        );
        let _everyone = fleet.cli.run(&["usage", "refresh", "--json"]).await?;
        assert_eq!(mirrors()?, 0, "an unfiltered refresh syncs the hub");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refresh_failures_and_summaries_name_only_the_organization() -> TestResult {
    guard(async {
        let server = UsageServer::start().await?;
        let fleet = Fleet::new(Some(&server))?;
        fleet.organize().await?;
        serve_key(&server, ALPHA, 500);
        let alpha = fleet.ids["alpha"].to_string();
        let others = [
            fleet.ids["beta"].to_string(),
            fleet.ids["loner"].to_string(),
        ];

        let json = fleet
            .cli
            .run(&["usage", "refresh", "--org", "alpha", "--json"])
            .await?;
        assert_eq!(json.exit, ExitClass::Failure);
        assert!(json.stderr.contains(&alpha), "{}", json.stderr);
        let report = json.value()?;
        assert_eq!(report["summary"]["total"], 1);
        assert_eq!(report["summary"]["failed"], 1);
        assert_eq!(emails(&report), [ALPHA]);

        let text = fleet
            .cli
            .run(&["usage", "refresh", "--org", "alpha"])
            .await?;
        assert_eq!(text.exit, ExitClass::Failure);
        assert!(
            text.stderr.contains("refresh failed for 1 account"),
            "{}",
            text.stderr
        );
        assert!(
            text.stdout.contains("Refreshed 0 of 1 accounts") && text.stdout.contains(ALPHA),
            "{}",
            text.stdout
        );
        assert!(
            text.stdout.contains("jackin usage --org alpha")
                && text.stdout.contains("jackin usage details --org alpha")
                && text
                    .stdout
                    .contains("jackin usage refresh --json --org alpha"),
            "{}",
            text.stdout
        );
        for hidden in [BETA, LONER, "beta", "loner"] {
            assert!(
                !text.stdout.contains(hidden) && !text.stderr.contains(hidden),
                "{hidden}"
            );
        }
        for id in &others {
            assert!(
                !json.stderr.contains(id) && !text.stderr.contains(id) && !text.stdout.contains(id)
            );
        }
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
}
