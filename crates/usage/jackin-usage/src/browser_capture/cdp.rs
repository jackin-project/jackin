// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::time::Duration;

use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{BrowserCaptureError, CaptureMode};

const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESOURCE_BUFFER_SIZE: usize = 2_097_152;
const MAX_TOTAL_BUFFER_SIZE: usize = 8_388_608;

#[derive(Clone, Debug)]
pub(super) struct CdpEvent {
    pub(super) method: String,
    pub(super) params: Value,
    pub(super) session_id: Option<String>,
}

pub(super) struct CdpClient {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    events: VecDeque<CdpEvent>,
}

impl CdpClient {
    pub(super) async fn connect(
        ws_url: &Url,
        cancel: &CancellationToken,
    ) -> Result<Self, BrowserCaptureError> {
        let connect_fut = tokio_tungstenite::connect_async(ws_url.as_str());
        let (socket, _) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            res = tokio::time::timeout(CALL_TIMEOUT, connect_fut) => {
                let inner = res.map_err(|_| BrowserCaptureError::Timeout)?;
                inner.map_err(|error| BrowserCaptureError::Protocol(format!("CDP connect failed: {error}")))?
            }
        };
        Ok(Self {
            socket,
            next_id: 1,
            events: VecDeque::new(),
        })
    }

    pub(super) async fn call(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, BrowserCaptureError> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = json!(sid);
        }
        let text = payload.to_string();
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            res = tokio::time::timeout(CALL_TIMEOUT, self.socket.send(Message::Text(text.into()))) => {
                let inner = res.map_err(|_| BrowserCaptureError::Timeout)?;
                inner.map_err(|error| BrowserCaptureError::Protocol(format!("CDP send failed: {error}")))?;
            }
        }
        let deadline = tokio::time::Instant::now() + CALL_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(BrowserCaptureError::Timeout);
            }
            let Some(msg) = self.read_raw(remaining, cancel).await? else {
                return Err(BrowserCaptureError::Protocol(
                    "browser closed DevTools connection".to_owned(),
                ));
            };
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = msg.get("error") {
                    let message = error["message"]
                        .as_str()
                        .unwrap_or("unknown CDP error")
                        .to_owned();
                    return Err(BrowserCaptureError::Protocol(format!(
                        "{method}: {message}"
                    )));
                }
                return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
            self.push_if_event(msg);
        }
    }

    pub(super) async fn next_event(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<CdpEvent>, BrowserCaptureError> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        let Some(msg) = self.read_raw(timeout, cancel).await? else {
            return Ok(None);
        };
        self.push_if_event(msg);
        Ok(self.events.pop_front())
    }

    fn push_if_event(&mut self, msg: Value) {
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let session_id = msg
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            self.events.push_back(CdpEvent {
                method: method.to_owned(),
                params,
                session_id,
            });
        }
    }

    async fn read_raw(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, BrowserCaptureError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let frame = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
                res = tokio::time::timeout(remaining, self.socket.next()) => {
                    match res {
                        Ok(Some(Ok(frame))) => frame,
                        Ok(Some(Err(error))) => {
                            return Err(BrowserCaptureError::Protocol(format!("CDP read failed: {error}")));
                        }
                        Ok(None) => return Ok(None),
                        Err(_) => return Ok(None),
                    }
                }
            };
            match frame {
                Message::Text(text) => {
                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                        return Ok(Some(value));
                    }
                }
                Message::Binary(bytes) => {
                    if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                        return Ok(Some(value));
                    }
                }
                Message::Ping(data) => {
                    let _pong = self.socket.send(Message::Pong(data)).await;
                }
                Message::Close(_) => return Ok(None),
                Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }

    pub(super) async fn attach_page(
        &mut self,
        mode: CaptureMode,
        cancel: &CancellationToken,
    ) -> Result<String, BrowserCaptureError> {
        let target_id = if mode == CaptureMode::InteractiveLogin {
            let targets = self
                .call(None, "Target.getTargets", json!({}), cancel)
                .await?;
            targets["targetInfos"].as_array().and_then(|infos| {
                infos
                    .iter()
                    .find(|info| info["type"].as_str() == Some("page"))
                    .and_then(|info| info["targetId"].as_str())
                    .map(str::to_owned)
            })
        } else {
            None
        };
        let target_id = if let Some(id) = target_id {
            id
        } else {
            let created = self
                .call(
                    None,
                    "Target.createTarget",
                    json!({ "url": "about:blank" }),
                    cancel,
                )
                .await?;
            created["targetId"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| {
                    BrowserCaptureError::Protocol(
                        "Target.createTarget returned no targetId".to_owned(),
                    )
                })?
        };
        let attached = self
            .call(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                cancel,
            )
            .await?;
        attached["sessionId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| {
                BrowserCaptureError::Protocol(
                    "Target.attachToTarget returned no sessionId".to_owned(),
                )
            })
    }

    pub(super) async fn enable_domains(
        &mut self,
        session_id: &str,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        self.call(Some(session_id), "Page.enable", json!({}), cancel)
            .await?;
        self.call(
            Some(session_id),
            "Network.enable",
            json!({
                "maxResourceBufferSize": MAX_RESOURCE_BUFFER_SIZE,
                "maxTotalBufferSize": MAX_TOTAL_BUFFER_SIZE,
            }),
            cancel,
        )
        .await?;
        self.call(Some(session_id), "Runtime.enable", json!({}), cancel)
            .await?;
        Ok(())
    }

    pub(super) async fn navigate(
        &mut self,
        session_id: &str,
        url: &str,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        self.call(
            Some(session_id),
            "Page.navigate",
            json!({ "url": url }),
            cancel,
        )
        .await?;
        Ok(())
    }

    pub(super) async fn get_response_body(
        &mut self,
        session_id: &str,
        request_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, BrowserCaptureError> {
        let Ok(result) = self
            .call(
                Some(session_id),
                "Network.getResponseBody",
                json!({ "requestId": request_id }),
                cancel,
            )
            .await
        else {
            return Ok(None);
        };
        let Some(body) = result["body"].as_str() else {
            return Ok(None);
        };
        if result["base64Encoded"].as_bool().unwrap_or(false) {
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(body) else {
                return Ok(None);
            };
            return Ok(String::from_utf8(bytes).ok());
        }
        Ok(Some(body.to_owned()))
    }

    pub(super) async fn evaluate_json(
        &mut self,
        session_id: &str,
        expression: &str,
        cancel: &CancellationToken,
    ) -> Result<Value, BrowserCaptureError> {
        let result = self
            .call(
                Some(session_id),
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": false,
                }),
                cancel,
            )
            .await?;
        Ok(result["result"]["value"].clone())
    }

    pub(super) async fn close_browser(&mut self) {
        let cancel = CancellationToken::new();
        let _closed = tokio::time::timeout(
            CLOSE_TIMEOUT,
            self.call(None, "Browser.close", json!({}), &cancel),
        )
        .await;
        let _ws = tokio::time::timeout(CLOSE_TIMEOUT, self.socket.close(None)).await;
    }
}
