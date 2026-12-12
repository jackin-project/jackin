// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use jackin::ExitClass;
use jackin_core::Provider;
use jackin_testkit::{Method, Route, TestResult, UsageServer, World, guard};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH};
use serde_json::Value;

use super::support::{Harness, ScriptedTerminal, Step};

#[tokio::test]
async fn connect_user_provider_requires_email_on_tty_and_rejects_non_tty() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let server = UsageServer::start().await?;
        let mut cli = Harness::new(&world);
        cli.usage_endpoints = server.endpoints();
        server.serve(
            Provider::Openrouter,
            Method::Get,
            "/api/v1/key",
            Route::json(
                200,
                r#"{"data":{"is_management_key":false,"limit":10.0,"limit_remaining":9.0,"usage_daily":0.1,"usage_weekly":0.2,"usage_monthly":0.3}}"#,
            )
            .requires_header("authorization", "Bearer sk-test"),
        );

        let bad_terminal =
            ScriptedTerminal::new(vec![Step::Line("bad-email".to_owned())])?
                .0
                .sized(80)?;
        let bad = cli
            .command(&["account", "usage", "connect", "openrouter"])
            .terminal(bad_terminal)
            .run()
            .await?;
        assert_ne!(bad.exit, ExitClass::Ok);

        let non_tty = cli.run(&["account", "usage", "connect", "zai"]).await?;
        assert_ne!(non_tty.exit, ExitClass::Ok);

        let root = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config directory")?;
        let db = AccountRegistry::with_vault(
            &root.join(DATABASE_PATH),
            Arc::clone(&cli.usage_vault),
        )?;
        assert!(db.list()?.is_empty());
        drop(db);

        let ok_terminal = ScriptedTerminal::new(vec![
            Step::Line("user@example.com".to_owned()),
            Step::Bytes(b"sk-test\n".to_vec()),
        ])?
        .0
        .sized(80)?;
        let connected = cli
            .command(&["account", "usage", "connect", "openrouter"])
            .terminal(ok_terminal)
            .run()
            .await?;
        connected.ok()?;
        let id = connected
            .stdout
            .lines()
            .last()
            .map(str::trim)
            .ok_or("missing account id")?;

        let ls_json = cli.run(&["account", "usage", "ls", "--json"]).await?;
        ls_json.ok()?;
        let doc: Value = serde_json::from_str(&ls_json.stdout)?;
        let row = doc
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == id))
            .ok_or("missing connected openrouter")?;
        assert_eq!(row["email"], "user@example.com");
        assert_eq!(row["email_source"], "user");
        assert_eq!(row["label"], "");
        assert!(server.mismatches().is_empty(), "{:?}", server.mismatches());
        Ok(())
    })
    .await
}
