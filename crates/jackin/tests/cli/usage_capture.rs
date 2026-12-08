// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use jackin::ExitClass;
use jackin_core::HostPath;
use jackin_testkit::{TestResult, World, guard};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, UsageProvider};
use jackin_usage::browser_bridge::{
    BridgeTargetResult, BridgeTargetStatus, BridgeToExtension, read_frame, write_frame,
};
use serde_json::{Value, json};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::support::{Failure, Harness, ScriptedTerminal, Step};

pub(super) struct ConnectedExtension {
    input: ChildStdin,
    output: ChildStdout,
    _host: Child,
}

impl ConnectedExtension {
    pub(super) async fn start(database: &Path, home: &Path) -> Result<Self, Failure> {
        let mut host = Command::new("/usr/bin/env")
            .arg(env!("CARGO_BIN_EXE_jackin"))
            .args(["usage", "browser-bridge", "--database"])
            .arg(database)
            .env_clear()
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut extension = Self {
            input: host.stdin.take().ok_or("missing native host stdin")?,
            output: host.stdout.take().ok_or("missing native host stdout")?,
            _host: host,
        };
        extension
            .send(&json!({
                "type": "hello",
                "protocol_version": 1,
                "extension_version": "0.1.0",
                "browser": "chromium",
            }))
            .await?;
        if !matches!(
            extension.receive().await?,
            BridgeToExtension::HelloAck { .. }
        ) {
            return Err("native host did not accept the extension".into());
        }
        Ok(extension)
    }

    async fn send(&mut self, message: &Value) -> TestResult {
        write_frame(&mut self.input, &message.to_string()).await?;
        Ok(())
    }

    async fn receive(&mut self) -> Result<BridgeToExtension, Failure> {
        let frame = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut self.output))
            .await
            .map_err(|_| "timed out waiting for the native host")??
            .ok_or("native host closed the connection")?;
        Ok(serde_json::from_str(&frame)?)
    }

    pub(super) async fn answer_refresh(&mut self, captures: &[Value]) -> TestResult {
        let BridgeToExtension::Refresh {
            request_id,
            targets,
        } = self.receive().await?
        else {
            return Err("expected refresh from the native host".into());
        };
        let mut results = Vec::new();
        for target in targets {
            let capture = captures
                .iter()
                .find(|page| page["identity"] == target.identity);
            let status = if let Some(mut capture) = capture.cloned() {
                capture["type"] = json!("capture");
                capture["request_id"] = json!(request_id);
                self.send(&capture).await?;
                BridgeTargetStatus::Captured
            } else {
                BridgeTargetStatus::NotSignedIn
            };
            results.push(BridgeTargetResult {
                account_id: target.account_id,
                status,
            });
        }
        self.send(&json!({
            "type": "refresh_done",
            "request_id": request_id,
            "results": results,
        }))
        .await
    }
}

pub(super) fn platform_capture(identity: &str) -> Value {
    json!({
        "provider": "openai-platform",
        "identity": identity,
        "page": {
            "url": "https://platform.openai.com/settings/organization/billing/overview",
            "title": "Billing",
            "text": "Credit balance\n$135.00",
        },
        "responses": [{
            "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
            "status": 200,
            "request_org_header": identity,
            "body": json!({"total_available": 135, "grants": []}).to_string(),
        }],
        "observed_orgs": [identity],
    })
}

#[tokio::test]
async fn usage_capture_through_connected_extension_saves_snapshot_and_guides_sign_in() -> TestResult
{
    guard(async {
        let world = World::builder().build()?;
        let dir = tempfile::tempdir_in("/tmp")?;
        let mut cli = Harness::new(&world);
        cli.config_path = HostPath::parse(&dir.path().join("config.toml"))?;
        let path = dir.path().join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, Arc::clone(&cli.usage_vault))?;
        let id =
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Platform", "org-cli")?;

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let account = id.to_string();
        let disconnected = cli.command(&["usage", "capture", &account]).terminal(terminal).run().await?;
        assert_ne!(disconnected.exit, ExitClass::Ok);
        assert!(disconnected.stderr.contains("browser extension bridge is not connected"), "{}", disconnected.stderr);
        assert!(disconnected.stderr.contains("usage browser-bridge install"), "{}", disconnected.stderr);
        assert!(db.failure(id)?.is_none());

        let mut extension = ConnectedExtension::start(&path, world.home().as_path()).await?;
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let invocation = cli.command(&["usage", "capture", &account]).terminal(terminal);
        let captures = [platform_capture("org-cli")];
        let (captured, ()) = tokio::try_join!(invocation.run(), extension.answer_refresh(&captures))?;
        captured.ok()?;
        assert!(
            captured.stdout.contains(
                "jackin usage refresh will update this account while the browser extension is connected"
            ),
            "{}",
            captured.stdout
        );
        let snapshots = db.snapshots()?;
        let snapshot = snapshots[0].2.as_ref().ok_or("missing saved snapshot")?;
        assert_eq!(snapshot["resources"]["platformCredits"]["available"], 13500.0);

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let invocation = cli.command(&["usage", "capture", &account]).terminal(terminal);
        let (signed_out, ()) = tokio::try_join!(invocation.run(), extension.answer_refresh(&[]))?;
        assert_ne!(signed_out.exit, ExitClass::Ok);
        assert!(signed_out.stderr.contains("sign in to the provider in your browser"), "{}", signed_out.stderr);
        assert_eq!(db.snapshots()?[0].2.as_ref(), Some(snapshot));
        assert!(db.failure(id)?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn browser_account_connect_rejects_invalid_identity() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        let terminal = ScriptedTerminal::new(vec![
            Step::Line("../evil?x=1".to_owned()),
            Step::Line("Bad".to_owned()),
        ])?
        .0
        .sized(80)?;
        let ran = cli
            .command(&["account", "usage", "connect", "openai-platform"])
            .terminal(terminal)
            .run()
            .await?;
        assert_ne!(ran.exit, ExitClass::Ok);
        assert!(ran.stderr.contains("invalid"), "{}", ran.stderr);
        Ok(())
    })
    .await
}
