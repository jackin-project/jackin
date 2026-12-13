// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::io;
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use jackin::ExitClass;
use jackin_core::HostPath;
use jackin_testkit::{TestResult, World, guard};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, FailureKind, UsageProvider};
use jackin_usage::browser_bridge::{
    BridgeFailureCode, BridgeTargetResult, BridgeTargetStatus, BridgeToExtension, read_frame,
    write_frame,
};
use serde_json::{Value, json};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

use super::support::{Failure, Harness, ScriptedTerminal, Step};

pub(super) struct ConnectedExtension {
    input: ChildStdin,
    output: mpsc::Receiver<io::Result<String>>,
    host: Child,
}

impl ConnectedExtension {
    pub(super) async fn start(database: &Path, home: &Path) -> Result<Self, Failure> {
        let mut extension = Self::spawn(database, home, None)?;
        extension.hello(2).await?;
        if !matches!(
            extension.receive().await?,
            BridgeToExtension::HelloAck {
                protocol_version: 2
            }
        ) {
            return Err("native host did not accept the extension".into());
        }
        Ok(extension)
    }

    pub(super) fn spawn(
        database: &Path,
        home: &Path,
        runtime: Option<&Path>,
    ) -> Result<Self, Failure> {
        let mut command = Command::new("/usr/bin/env");
        command
            .arg(env!("CARGO_BIN_EXE_jackin"))
            .args(["usage", "browser-bridge", "--database"])
            .arg(database)
            .env_clear()
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(runtime) = runtime {
            command.env("XDG_RUNTIME_DIR", runtime);
        }
        let mut host = command.spawn()?;
        let input = host.stdin.take().ok_or("missing native host stdin")?;
        let mut stdout = host.stdout.take().ok_or("missing native host stdout")?;
        let (send, output) = mpsc::channel(8);
        drop(tokio::spawn(async move {
            while let Some(frame) = tokio::select! {
                () = send.closed() => None,
                frame = read_frame(&mut stdout) => frame.transpose(),
            } {
                let failed = frame.is_err();
                if send.send(frame).await.is_err() || failed {
                    break;
                }
            }
        }));
        Ok(Self {
            input,
            output,
            host,
        })
    }

    pub(super) fn pid(&self) -> Result<u32, Failure> {
        self.host
            .id()
            .ok_or_else(|| "missing native host pid".into())
    }

    pub(super) async fn hello(&mut self, version: u32) -> TestResult {
        self.send(&json!({
            "type": "hello",
            "protocol_version": version,
            "extension_version": "0.1.0",
            "browser": "chromium",
        }))
        .await
    }

    pub(super) async fn send(&mut self, message: &Value) -> TestResult {
        write_frame(&mut self.input, &message.to_string()).await?;
        Ok(())
    }

    async fn next_frame(&mut self) -> Result<String, Failure> {
        Ok(self
            .output
            .recv()
            .await
            .ok_or("native host closed the connection")??)
    }

    pub(super) async fn receive_next(&mut self) -> Result<BridgeToExtension, Failure> {
        Ok(serde_json::from_str(&self.next_frame().await?)?)
    }

    pub(super) async fn receive(&mut self) -> Result<BridgeToExtension, Failure> {
        tokio::time::timeout(Duration::from_secs(10), self.receive_next())
            .await
            .map_err(|_| "timed out waiting for the native host")?
    }

    pub(super) async fn receive_value(&mut self) -> Result<Value, Failure> {
        let frame = tokio::time::timeout(Duration::from_secs(10), self.next_frame())
            .await
            .map_err(|_| "timed out waiting for the native host")??;
        Ok(serde_json::from_str(&frame)?)
    }

    pub(super) async fn finish(self) -> TestResult {
        drop(self.input);
        successful_host_exit(wait_for_host(self.host).await?)
    }

    pub(super) async fn terminate(self) -> TestResult {
        let pid = rustix::process::Pid::from_raw(self.pid()?.try_into()?)
            .ok_or("invalid native host pid")?;
        rustix::process::kill_process(pid, rustix::process::Signal::TERM)?;
        let output = wait_for_host(self.host).await?;
        drop(self.input);
        successful_host_exit(output)
    }

    pub(super) async fn expect_rejection(mut self, message: &str) -> TestResult {
        let output = wait_for_host(self.host).await?;
        let stderr = String::from_utf8(output.stderr)?;
        assert!(!output.status.success(), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
        assert!(self.output.recv().await.is_none());
        Ok(())
    }

    pub(super) async fn answer_refresh(&mut self, captures: &[Value]) -> TestResult {
        self.answer_refresh_with_status(captures, BridgeTargetStatus::NotSignedIn)
            .await
    }

    async fn answer_refresh_with_status(
        &mut self,
        captures: &[Value],
        missing_capture: BridgeTargetStatus,
    ) -> TestResult {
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
                missing_capture
            };
            results.push(BridgeTargetResult {
                account_id: target.account_id,
                status,
                code: (status == BridgeTargetStatus::Error).then_some(BridgeFailureCode::Network),
                retry_after_seconds: None,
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

async fn wait_for_host(host: Child) -> Result<Output, Failure> {
    Ok(
        tokio::time::timeout(Duration::from_secs(10), host.wait_with_output())
            .await
            .map_err(|_| "timed out waiting for the native host to exit")??,
    )
}

fn successful_host_exit(output: Output) -> TestResult {
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "native host exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into())
    }
}

pub(super) fn platform_capture(identity: &str) -> Value {
    json!({
        "provider": "openai-platform",
        "identity": identity,
        "observed_at_ms": 1_767_225_600_000_i64,
        "page": {"url": "https://platform.openai.com/settings/organization/billing/overview"},
        "responses": [{
            "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
            "status": 200,
            "request_method": "GET",
            "request_org_header": identity,
            "request_billing_account_id": null,
            "body": json!({"total_available": 135, "grants": []}).to_string(),
        }],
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
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "Platform",
            "org-cli",
        )?;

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

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let invocation = cli.command(&["usage", "capture", &account]).terminal(terminal);
        let (failed, ()) = tokio::try_join!(
            invocation.run(),
            extension.answer_refresh_with_status(&[], BridgeTargetStatus::Error),
        )?;
        assert_eq!(failed.exit, ExitClass::Failure);
        assert!(failed.stderr.contains(&BridgeFailureCode::Network.to_string()), "{}", failed.stderr);
        assert_eq!(db.failure(id)?.ok_or("missing recorded network failure")?.kind, FailureKind::Network);
        assert_eq!(db.snapshots()?[0].2.as_ref(), Some(snapshot));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn browser_account_connect_validates_and_normalizes_provider_ids() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let cli = Harness::new(&world);
        for (provider, input, expected) in [
            ("openai-platform", "../evil?x=1", None),
            ("openai-platform", "workspace", None),
            ("openai-platform", "org-", None),
            ("google-cloud-billing", "012345-ABCDEF-GHIJKL", None),
            ("google-cloud-billing", "012345-abcdef-678901", None),
            ("openai-platform", "org-platform", Some("org-platform")),
            (
                "google-cloud-billing",
                "billingAccounts/012345-ABCDEF-678901",
                Some("012345-ABCDEF-678901"),
            ),
        ] {
            let terminal = ScriptedTerminal::new(vec![
                Step::Line("billing@example.com".to_owned()),
                Step::Line(input.to_owned()),
                Step::Line("Billing".to_owned()),
            ])?
            .0
            .sized(80)?;
            let ran = cli
                .command(&["account", "usage", "connect", provider])
                .terminal(terminal)
                .run()
                .await?;
            if let Some(expected) = expected {
                ran.ok()?;
                let db = AccountRegistry::with_vault(
                    &cli.config_path.as_path().with_file_name(DATABASE_PATH),
                    Arc::clone(&cli.usage_vault),
                )?;
                let id = ran.stdout.trim().parse()?;
                assert_eq!(
                    db.identities()?.get(&id).map(String::as_str),
                    Some(expected)
                );
            } else {
                assert_ne!(ran.exit, ExitClass::Ok);
                assert!(ran.stderr.contains("invalid"), "{}: {}", input, ran.stderr);
            }
        }
        let db = AccountRegistry::with_vault(
            &cli.config_path.as_path().with_file_name(DATABASE_PATH),
            Arc::clone(&cli.usage_vault),
        )?;
        assert_eq!(db.list()?.len(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn capture_uses_only_successful_billing_request_headers_as_org_evidence() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let dir = tempfile::tempdir_in("/tmp")?;
        let mut cli = Harness::new(&world);
        cli.config_path = HostPath::parse(&dir.path().join("config.toml"))?;
        let path = dir.path().join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, Arc::clone(&cli.usage_vault))?;
        let id = db.add_browser_snapshot_account(
            UsageProvider::OpenAiPlatform,
            None,
            "Platform",
            "org-cli",
        )?;
        let mut extension = ConnectedExtension::start(&path, world.home().as_path()).await?;
        let account = id.to_string();

        let mut page = platform_capture("org-cli");
        let responses = page["responses"].as_array_mut().ok_or("missing responses")?;
        responses.push(json!({
            "url": "https://api.openai.com/v1/models",
            "status": 200,
            "request_method": "GET",
            "request_org_header": "org-other",
            "request_billing_account_id": null,
            "body": "{}",
        }));
        responses.push(json!({
            "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
            "status": 403,
            "request_method": "GET",
            "request_org_header": "org-other",
            "request_billing_account_id": null,
            "body": "{}",
        }));
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let invocation = cli.command(&["usage", "capture", &account]).terminal(terminal);
        let pages = [page];
        let (captured, ()) = tokio::try_join!(invocation.run(), extension.answer_refresh(&pages))?;
        captured.ok()?;
        let snapshot = db.snapshots()?;
        assert_eq!(
            snapshot[0].2.as_ref().ok_or("missing snapshot")?["resources"]["platformCredits"]["available"],
            13500.0
        );

        let mut conflicting = platform_capture("org-cli");
        let other = platform_capture("org-other");
        conflicting["responses"]
            .as_array_mut()
            .ok_or("missing responses")?
            .insert(0, other["responses"][0].clone());
        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(100)?;
        let invocation = cli.command(&["usage", "capture", &account]).terminal(terminal);
        let pages = [conflicting];
        let (rejected, ()) = tokio::try_join!(invocation.run(), extension.answer_refresh(&pages))?;
        assert_ne!(rejected.exit, ExitClass::Ok);
        let after = db.snapshots()?;
        assert_eq!((&after[0].1, &after[0].2), (&snapshot[0].1, &snapshot[0].2));
        Ok(())
    })
    .await
}
