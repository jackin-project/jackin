// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::sync::{Arc, Mutex};

use futures::{SinkExt, StreamExt};
use jackin::ExitClass;
use jackin_core::{Clock, SecretBytes};
use jackin_testkit::{TestResult, World, guard};
use jackin_usage::accounts::{AccountRegistry, DATABASE_PATH, UsageProvider};
use jackin_usage::browser_capture::{BrowserSessionState, SystemBrowserLauncher};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::net::unix::pipe::{OpenOptions, Receiver, Sender};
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
    if expr.contains("window.localStorage") {
        return json!({"result": {"type": "object", "value": Value::Null}});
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
            "Target.attachToTarget" => json!({"sessionId": "s1"}),
            "Page.navigate" => json!({"frameId": "f1"}),
            "Network.getAllCookies" => json!({
                "cookies": [{
                    "name": "__Secure-next-auth.session-token",
                    "value": "cli-secret",
                    "domain": ".openai.com",
                    "path": "/",
                    "httpOnly": true,
                    "secure": true
                }]
            }),
            "Network.getResponseBody" => json!({
                "body": json!({"total_available": 135.0}).to_string(),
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

async fn read_pipe_req(rx: &mut Receiver, buf: &mut Vec<u8>) -> Option<Value> {
    let mut chunk = [0_u8; 8192];
    loop {
        if let Some(pos) = buf.iter().position(|&b| b == 0) {
            let frame: Vec<u8> = buf.drain(..=pos).collect();
            if let Ok(val) = serde_json::from_slice::<Value>(&frame[..pos]) {
                return Some(val);
            }
            continue;
        }
        match rx.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

async fn send_pipe_msg(tx: &mut Sender, value: &Value) -> std::io::Result<()> {
    let mut bytes = value.to_string().into_bytes();
    bytes.push(0);
    tx.write_all(&bytes).await?;
    tx.flush().await
}

async fn serve_cli_pipe_cdp(mut rx: Receiver, mut tx: Sender) {
    let mut buf = Vec::new();
    while let Some(req) = read_pipe_req(&mut rx, &mut buf).await {
        let id = req["id"].as_u64().unwrap_or(0);
        let method = req["method"].as_str().unwrap_or_default();
        let sid = req["sessionId"].as_str().unwrap_or("s1");
        if method == "Browser.close" {
            let _sent = send_pipe_msg(&mut tx, &json!({"id": id, "result": {}})).await;
            break;
        }
        let result = match method {
            "Target.createTarget" => json!({"targetId": "h1"}),
            "Target.attachToTarget" => json!({"sessionId": "s1"}),
            "Page.navigate" => json!({"frameId": "f1"}),
            "Network.getAllCookies" => json!({"cookies": []}),
            "Network.getResponseBody" => json!({
                "body": json!({"total_available": 140.0}).to_string(),
                "base64Encoded": false
            }),
            "Runtime.evaluate" => {
                let expr = req["params"]["expression"].as_str().unwrap_or_default();
                if expr.contains("window.localStorage") {
                    json!({"result": {"type": "object", "value": Value::Null}})
                } else {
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
                        let _sent = send_pipe_msg(&mut tx, &ev).await;
                    }
                    json!({
                        "result": {
                            "type": "object",
                            "value": {
                                "url": "https://platform.openai.com/settings/organization/billing/overview",
                                "title": "Billing",
                                "text": "Credit balance\n$140.00"
                            }
                        }
                    })
                }
            }
            _ => json!({}),
        };
        if send_pipe_msg(&mut tx, &json!({"id": id, "result": result}))
            .await
            .is_err()
        {
            break;
        }
    }
}

async fn write_cli_headless_stub(dir: &std::path::Path) -> TestResult {
    let to_server = dir.join("to_server.fifo");
    let from_server = dir.join("from_server.fifo");
    let mkfifo_status = tokio::process::Command::new("mkfifo")
        .arg(&to_server)
        .arg(&from_server)
        .spawn()?
        .wait()
        .await?;
    assert!(mkfifo_status.success());
    let to_clone = to_server.clone();
    let from_clone = from_server.clone();
    tokio::spawn(async move {
        let Ok(rx) = OpenOptions::new().open_receiver(&to_clone) else {
            return;
        };
        let tx = loop {
            match OpenOptions::new().open_sender(&from_clone) {
                Ok(tx) => break tx,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        };
        serve_cli_pipe_cdp(rx, tx).await;
    });
    let stub = dir.join("chromium");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\nexec 5>\"{}\"\ncat <&3 >&5 &\nP=$!\ntrap 'kill \"$P\" 2>/dev/null; wait \"$P\" 2>/dev/null; exit 0' TERM INT\ncat < \"{}\" >&4\nkill \"$P\" 2>/dev/null\nwait \"$P\" 2>/dev/null\n",
            to_server.display(),
            from_server.display(),
        ),
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[tokio::test]
async fn usage_capture_headless_and_attach_run_without_tty_and_connect_rejects_bad_identity()
-> TestResult {
    guard(async {
        let world = World::builder().build()?;
        let now = world.clock.now().0;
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
        cli.usage_browser_launcher =
            SystemBrowserLauncher::default().with_devtools_active_port(port_file);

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

        let attached = cli
            .run(&["usage", "capture", &id.to_string(), "--attach"])
            .await?;
        assert_eq!(attached.exit, ExitClass::Ok, "{}", attached.stderr);
        assert!(
            attached
                .stdout
                .contains("jackin usage refresh will now update this account automatically"),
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

        let conflict = cli
            .run(&["usage", "capture", &id.to_string(), "--login", "--attach"])
            .await?;
        assert_eq!(conflict.exit, ExitClass::Usage);

        let headless_dir = tempfile::TempDir::new()?;
        write_cli_headless_stub(headless_dir.path()).await?;
        let db = AccountRegistry::with_vault(&path, Arc::clone(&cli.usage_vault))?;
        let ver = db.version(id)?;
        let secret = SecretBytes::new(serde_json::to_vec(&BrowserSessionState::default())?);
        let mut db = db;
        db.store_browser_session(
            &jackin_core::CriticalWrite::begin(),
            id,
            ver,
            &secret,
            (now, &json!({"source": "browser-snapshot", "resources": {}})),
            Some((now, "chromium")),
        )?;
        drop(db);

        cli.usage_browser_launcher =
            SystemBrowserLauncher::with_path_only(headless_dir.path().to_path_buf());
        let headless_no_tty = cli
            .run(&["usage", "capture", &id.to_string(), "--headless"])
            .await?;
        assert_eq!(
            headless_no_tty.exit,
            ExitClass::Ok,
            "{}",
            headless_no_tty.stderr
        );
        assert!(
            headless_no_tty.stdout.contains("snapshot captured"),
            "{}",
            headless_no_tty.stdout
        );
        Ok(())
    })
    .await
}
