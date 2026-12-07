// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::time::Duration;

use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use super::{BrowserCaptureError, CaptureMode};

const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESOURCE_BUFFER_SIZE: usize = 2_097_152;
const MAX_TOTAL_BUFFER_SIZE: usize = 8_388_608;
const MAX_WS_MESSAGE_SIZE: usize = 8 * 1024 * 1024;
const MAX_WS_FRAME_SIZE: usize = 4 * 1024 * 1024;
const MAX_BUFFERED_EVENTS: usize = 512;

#[derive(Clone, Debug)]
pub(super) struct CdpEvent {
    pub(super) method: String,
    pub(super) params: Value,
    pub(super) session_id: Option<String>,
}

enum ReadOutcome {
    Message(Value),
    TimedOut,
    Closed,
}

enum CallError {
    Rpc(String),
    Fatal(BrowserCaptureError),
}

impl From<CallError> for BrowserCaptureError {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Rpc(message) => Self::Protocol(message),
            CallError::Fatal(err) => err,
        }
    }
}

pub(super) fn validate_loopback_ws_url(ws_url: &Url) -> Result<(), BrowserCaptureError> {
    if ws_url.scheme() != "ws" || !ws_url.username().is_empty() || ws_url.password().is_some() {
        return Err(BrowserCaptureError::Protocol(
            "CDP WebSocket URL must use plain ws:// without credentials".to_owned(),
        ));
    }
    let is_loopback = match ws_url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if !is_loopback {
        return Err(BrowserCaptureError::Protocol(
            "CDP WebSocket URL must target loopback".to_owned(),
        ));
    }
    Ok(())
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
        validate_loopback_ws_url(ws_url)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_WS_MESSAGE_SIZE))
            .max_frame_size(Some(MAX_WS_FRAME_SIZE));
        let connect_fut =
            tokio_tungstenite::connect_async_with_config(ws_url.as_str(), Some(config), false);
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
        self.call_within(session_id, method, params, CALL_TIMEOUT, cancel)
            .await
            .map_err(Into::into)
    }

    async fn call_within(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Value, CallError> {
        let timeout = timeout.min(CALL_TIMEOUT);
        if timeout.is_zero() {
            return Err(CallError::Fatal(BrowserCaptureError::Timeout));
        }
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
        let deadline = tokio::time::Instant::now() + timeout;
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CallError::Fatal(BrowserCaptureError::Cancelled)),
            res = tokio::time::timeout(timeout, self.socket.send(Message::Text(text.into()))) => {
                let inner = res.map_err(|_| CallError::Fatal(BrowserCaptureError::Timeout))?;
                inner.map_err(|error| CallError::Fatal(BrowserCaptureError::Protocol(format!("CDP send failed: {error}"))))?;
            }
        }
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(CallError::Fatal(BrowserCaptureError::Timeout));
            }
            let msg = match self
                .read_raw(remaining, cancel)
                .await
                .map_err(CallError::Fatal)?
            {
                ReadOutcome::TimedOut => {
                    return Err(CallError::Fatal(BrowserCaptureError::Timeout));
                }
                ReadOutcome::Closed => {
                    return Err(CallError::Fatal(BrowserCaptureError::Protocol(
                        "browser closed DevTools connection".to_owned(),
                    )));
                }
                ReadOutcome::Message(msg) => msg,
            };
            if msg.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = msg.get("error") {
                    let message = error["message"]
                        .as_str()
                        .unwrap_or("unknown CDP error")
                        .to_owned();
                    return Err(CallError::Rpc(format!("{method}: {message}")));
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
        match self.read_raw(timeout, cancel).await? {
            ReadOutcome::Message(msg) => {
                self.push_if_event(msg);
                Ok(self.events.pop_front())
            }
            ReadOutcome::TimedOut => Ok(None),
            ReadOutcome::Closed => Err(BrowserCaptureError::Protocol(
                "browser closed DevTools connection".to_owned(),
            )),
        }
    }

    fn push_if_event(&mut self, msg: Value) {
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let session_id = msg
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if self.events.len() >= MAX_BUFFERED_EVENTS {
                let _dropped = self.events.pop_front();
            }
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
    ) -> Result<ReadOutcome, BrowserCaptureError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(ReadOutcome::TimedOut);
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
                        Ok(None) => return Ok(ReadOutcome::Closed),
                        Err(_) => return Ok(ReadOutcome::TimedOut),
                    }
                }
            };
            match frame {
                Message::Text(text) => {
                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                        return Ok(ReadOutcome::Message(value));
                    }
                }
                Message::Binary(bytes) => {
                    if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                        return Ok(ReadOutcome::Message(value));
                    }
                }
                Message::Ping(data) => {
                    let pong_wait = deadline.saturating_duration_since(tokio::time::Instant::now());
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
                        _ = tokio::time::timeout(pong_wait, self.socket.send(Message::Pong(data))) => {}
                    }
                }
                Message::Close(_) => return Ok(ReadOutcome::Closed),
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
    ) -> Result<Option<String>, BrowserCaptureError> {
        let result = self
            .call(
                Some(session_id),
                "Page.navigate",
                json!({ "url": url }),
                cancel,
            )
            .await?;
        Ok(result["frameId"].as_str().map(str::to_owned))
    }

    pub(super) async fn get_response_body(
        &mut self,
        session_id: &str,
        request_id: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, BrowserCaptureError> {
        let result = match self
            .call_within(
                Some(session_id),
                "Network.getResponseBody",
                json!({ "requestId": request_id }),
                timeout,
                cancel,
            )
            .await
        {
            Ok(result) => result,
            Err(CallError::Rpc(_)) => return Ok(None),
            Err(CallError::Fatal(error)) => return Err(error),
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
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Value, BrowserCaptureError> {
        let result = self
            .call_within(
                Some(session_id),
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": false,
                }),
                timeout,
                cancel,
            )
            .await?;
        Ok(result["result"]["value"].clone())
    }

    pub(super) async fn set_cookies(
        &mut self,
        session_id: &str,
        cookies: &[Value],
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        if cookies.is_empty() {
            return Ok(());
        }
        self.call(
            Some(session_id),
            "Network.setCookies",
            json!({ "cookies": cookies }),
            cancel,
        )
        .await?;
        Ok(())
    }

    pub(super) async fn get_all_cookies(
        &mut self,
        session_id: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>, BrowserCaptureError> {
        let result = self
            .call_within(
                Some(session_id),
                "Network.getAllCookies",
                json!({}),
                timeout,
                cancel,
            )
            .await?;
        Ok(result["cookies"].as_array().cloned().unwrap_or_default())
    }

    pub(super) async fn add_script_on_new_document(
        &mut self,
        session_id: &str,
        source: &str,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        self.call(
            Some(session_id),
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source }),
            cancel,
        )
        .await?;
        Ok(())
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
