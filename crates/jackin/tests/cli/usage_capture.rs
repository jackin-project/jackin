// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::{Arc, Mutex};

use futures::{SinkExt, StreamExt};
use jackin::ExitClass;
use jackin_testkit::{TestResult, World, guard};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, UsageProvider};
use jackin_usage::browser_capture::BrowserAttachDiscovery;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use super::support::{Harness, ScriptedTerminal, Step};

#[derive(Default)]
struct CliWsRecorder {
    created_targets: Mutex<Vec<String>>,
    closed_targets: Mutex<Vec<String>>,
    browser_closed: Mutex<bool>,
}

async fn handle_cli_eval(
    ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    sid: &str,
    expr: &str,
) -> Value {
    if expr.contains("data-controls/sharing") || expr.contains("share inputs") {
        return json!({
            "result": {
                "type": "object",
                "value": {
                    "url": "https://platform.openai.com/settings/organization/data-controls/sharing",
                    "title": "Data sharing",
                    "text": "Data sharing\nDisable sharing"
                }
            }
        });
    }
    for ev in [
        json!({
            "method": "Network.requestWillBeSent",
            "sessionId": sid,
            "params": {
                "requestId": "r1",
                "request": {
                    "url": "https://api.openai.com/v1/dashboard/billing/credit_grants",
                    "headers": {"OpenAI-Organization": "org-cli"}
                }
            }
        }),
        json!({
            "method": "Network.responseReceived",
            "sessionId": sid,
            "params": {"requestId": "r1", "response": {"status": 200}}
        }),
        json!({
            "method": "Network.loadingFinished",
            "sessionId": sid,
            "params": {"requestId": "r1"}
        }),
    ] {
        let _sent = ws.send(Message::Text(ev.to_string().into())).await;
    }
    json!({
        "result": {
            "type": "object",
            "value": {
                "url": "https://platform.openai.com/settings/organization/billing/overview",
                "title": "Billing",
                "text": "Credit balance\n$135.00"
            }
        }
    })
}

async fn serve_cli_ws_connection(
    stream: tokio::net::TcpStream,
    rec: Arc<CliWsRecorder>,
    seq: Arc<std::sync::atomic::AtomicU64>,
) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    while let Some(Ok(msg)) = ws.next().await {
        let Message::Text(text) = msg else {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            continue;
        };
        let Ok(req) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        let id = req["id"].as_u64().unwrap_or(0);
        let method = req["method"].as_str().unwrap_or_default();
        let sid = req["sessionId"].as_str().unwrap_or("s1");
        if method == "Browser.close" {
            *rec.browser_closed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            break;
        }
        let result = match method {
            "Target.createTarget" => {
                let next = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let tid = format!("cli-tab-{next}");
                rec.created_targets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(tid.clone());
                json!({"targetId": tid})
            }
            "Target.closeTarget" => {
                if let Some(tid) = req["params"]["targetId"].as_str() {
                    rec.closed_targets
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(tid.to_owned());
                }
                json!({"success": true})
            }
            "Target.getTargets" => json!({"targetInfos": []}),
            "Target.attachToTarget" => json!({"sessionId": "s1"}),
            "Page.navigate" => json!({"frameId": "f1"}),
            "Network.getResponseBody" => json!({
                "body": json!({
                    "total_available": 135.0,
                    "grants": {
                        "data": [{
                            "grant_amount": 135.0,
                            "used_amount": 0.0,
                            "expires_at": 2_000_000_000_i64
                        }]
                    }
                }).to_string(),
                "base64Encoded": false
            }),
            "Runtime.evaluate" => {
                let expr = req["params"]["expression"].as_str().unwrap_or_default();
                handle_cli_eval(&mut ws, sid, expr).await
            }
            _ => json!({}),
        };
        let resp = json!({"id": id, "result": result});
        if ws
            .send(Message::Text(resp.to_string().into()))
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn spawn_cli_ws_cdp() -> Result<(u16, String, Arc<CliWsRecorder>), Box<dyn std::error::Error>>
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let ws_path = "/devtools/browser/cli-attach".to_owned();
    let rec = Arc::new(CliWsRecorder::default());
    let rec_clone = Arc::clone(&rec);
    tokio::spawn(async move {
        let seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_cli_ws_connection(
                stream,
                Arc::clone(&rec_clone),
                Arc::clone(&seq),
            ));
        }
    });
    Ok((port, ws_path, rec))
}

#[tokio::test]
async fn usage_capture_attaches_to_running_chrome_and_connect_rejects_bad_identity() -> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let (port, ws_path, rec) = spawn_cli_ws_cdp().await?;

        let port_dir = tempfile::TempDir::new()?;
        let port_file = port_dir.path().join("DevToolsActivePort");
        std::fs::write(&port_file, format!("{port}\n{ws_path}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&port_file, std::fs::Permissions::from_mode(0o600))?;
        }

        let mut cli = Harness::new(&world);
        cli.usage_browser_attach =
            BrowserAttachDiscovery::default().with_devtools_active_port(port_file);

        let bad_connect_tty = ScriptedTerminal::new(vec![
            Step::Line("../evil?x=1".to_owned()),
            Step::Line("Bad".to_owned()),
        ])?
        .0
        .sized(80)?;
        let bad_connect = cli
            .command(&["account", "usage", "connect", "openai-platform"])
            .terminal(bad_connect_tty)
            .run()
            .await?;
        assert_ne!(bad_connect.exit, ExitClass::Ok);
        assert!(
            bad_connect.stderr.contains("invalid"),
            "{}",
            bad_connect.stderr
        );

        let path = cli
            .config_path
            .as_path()
            .parent()
            .ok_or("config dir")?
            .join(DATABASE_PATH);
        let mut db = AccountRegistry::with_vault(&path, Arc::clone(&cli.usage_vault))?;
        let id =
            db.add_browser_snapshot_account(UsageProvider::OpenAiPlatform, "Platform", "org-cli")?;
        drop(db);

        let terminal = ScriptedTerminal::new(Vec::new())?.0.sized(80)?;
        let attached = cli
            .command(&["usage", "capture", &id.to_string()])
            .terminal(terminal)
            .run()
            .await?;
        assert_eq!(attached.exit, ExitClass::Ok, "{}", attached.stderr);
        assert!(
            attached.stdout.contains(
                "jackin usage refresh will update this account when Chrome remote debugging is open"
            ),
            "{}",
            attached.stdout
        );
        assert_eq!(
            rec.created_targets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_slice(),
            ["cli-tab-1"]
        );
        assert_eq!(
            rec.closed_targets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_slice(),
            ["cli-tab-1"]
        );
        assert!(
            !*rec
                .browser_closed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        );

        Ok(())
    })
    .await
}
