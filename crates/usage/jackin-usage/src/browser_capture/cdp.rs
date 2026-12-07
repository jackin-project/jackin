// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use super::{BrowserCaptureError, CaptureMode};

const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESOURCE_BUFFER_SIZE: usize = 4_194_304;
const MAX_TOTAL_BUFFER_SIZE: usize = 33_554_432;
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_BUFFERED_EVENTS: usize = 2048;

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

enum CdpTransport {
    Pipe {
        tx: Sender,
        rx: Receiver,
        read_buf: Vec<u8>,
    },
    WebSocket {
        stream: Box<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    },
}

pub(super) struct CdpClient {
    transport: CdpTransport,
    next_id: u64,
    events: VecDeque<CdpEvent>,
    created_target_id: Option<String>,
}

impl CdpClient {
    pub(super) const fn from_pipes(tx: Sender, rx: Receiver) -> Self {
        Self {
            transport: CdpTransport::Pipe {
                tx,
                rx,
                read_buf: Vec::new(),
            },
            next_id: 1,
            events: VecDeque::new(),
            created_target_id: None,
        }
    }

    pub(super) fn validate_ws_url(ws_url: &str) -> Result<Url, BrowserCaptureError> {
        let parsed = Url::parse(ws_url).map_err(|_| {
            BrowserCaptureError::Protocol("DevTools WebSocket URL is invalid".to_owned())
        })?;
        if parsed.scheme() != "ws"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(BrowserCaptureError::Protocol(
                "DevTools WebSocket URL must be an unauthenticated ws:// URL".to_owned(),
            ));
        }
        let is_loopback = match parsed.host() {
            Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
            Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
            _ => false,
        };
        if !is_loopback || parsed.port().is_none_or(|p| p == 0) {
            return Err(BrowserCaptureError::Protocol(
                "DevTools WebSocket URL must target a loopback port".to_owned(),
            ));
        }
        let path = parsed.path();
        if !path.starts_with("/devtools/")
            || path.contains("..")
            || path.contains('\\')
            || path.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(BrowserCaptureError::Protocol(
                "DevTools WebSocket URL path is invalid".to_owned(),
            ));
        }
        Ok(parsed)
    }

    pub(super) async fn connect_websocket(
        ws_url: &str,
        cancel: &CancellationToken,
    ) -> Result<Self, BrowserCaptureError> {
        let validated = Self::validate_ws_url(ws_url)?;
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(MAX_FRAME_BYTES);
        config.max_frame_size = Some(MAX_FRAME_BYTES);
        let connect_fut =
            tokio_tungstenite::connect_async_with_config(validated.as_str(), Some(config), false);
        let (stream, _) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            res = tokio::time::timeout(CALL_TIMEOUT, connect_fut) => {
                match res {
                    Ok(Ok(pair)) => pair,
                    Ok(Err(error)) => {
                        return Err(BrowserCaptureError::Protocol(format!(
                            "failed to connect to Chrome DevTools WebSocket (ensure chrome://inspect/#remote-debugging is enabled): {error}"
                        )));
                    }
                    Err(_) => return Err(BrowserCaptureError::Timeout),
                }
            }
        };
        Ok(Self {
            transport: CdpTransport::WebSocket {
                stream: Box::new(stream),
            },
            next_id: 1,
            events: VecDeque::new(),
            created_target_id: None,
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

    pub(super) async fn call_optional(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, BrowserCaptureError> {
        match self
            .call_within(session_id, method, params, CALL_TIMEOUT, cancel)
            .await
        {
            Ok(value) => Ok(Some(value)),
            Err(CallError::Rpc(_)) => Ok(None),
            Err(CallError::Fatal(error)) => Err(error),
        }
    }

    async fn send_payload(
        &mut self,
        payload: &Value,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), CallError> {
        let text = payload.to_string();
        match &mut self.transport {
            CdpTransport::Pipe { tx, .. } => {
                let mut frame = text.into_bytes();
                frame.push(0);
                let send_fut = async {
                    tx.write_all(&frame).await?;
                    tx.flush().await
                };
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err(CallError::Fatal(BrowserCaptureError::Cancelled)),
                    res = tokio::time::timeout(timeout, send_fut) => {
                        let inner = res.map_err(|_| CallError::Fatal(BrowserCaptureError::Timeout))?;
                        inner.map_err(|error| {
                            CallError::Fatal(BrowserCaptureError::Protocol(format!(
                                "CDP send failed: {error}"
                            )))
                        })
                    }
                }
            }
            CdpTransport::WebSocket { stream } => {
                let send_fut = async {
                    stream.send(Message::Text(text.into())).await?;
                    stream.flush().await
                };
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err(CallError::Fatal(BrowserCaptureError::Cancelled)),
                    res = tokio::time::timeout(timeout, send_fut) => {
                        let inner = res.map_err(|_| CallError::Fatal(BrowserCaptureError::Timeout))?;
                        inner.map_err(|error| {
                            CallError::Fatal(BrowserCaptureError::Protocol(format!(
                                "CDP WebSocket send failed: {error}"
                            )))
                        })
                    }
                }
            }
        }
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
        let deadline = tokio::time::Instant::now() + timeout;
        self.send_payload(&payload, timeout, cancel).await?;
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

    pub(super) fn next_queued_event(&mut self) -> Option<CdpEvent> {
        self.events.pop_front()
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
        match &mut self.transport {
            CdpTransport::Pipe { rx, read_buf, .. } => {
                read_pipe_raw(rx, read_buf, deadline, cancel).await
            }
            CdpTransport::WebSocket { stream } => read_ws_raw(stream, deadline, cancel).await,
        }
    }

    pub(super) async fn attach_page(
        &mut self,
        mode: CaptureMode,
        cancel: &CancellationToken,
    ) -> Result<(String, String), BrowserCaptureError> {
        let existing_target = if mode == CaptureMode::InteractiveLogin {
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
        let target_id = if let Some(id) = existing_target {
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
            let id = created["targetId"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| {
                    BrowserCaptureError::Protocol(
                        "Target.createTarget returned no targetId".to_owned(),
                    )
                })?;
            self.created_target_id = Some(id.clone());
            id
        };
        let attached = self
            .call(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                cancel,
            )
            .await?;
        let session_id = attached["sessionId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| {
                BrowserCaptureError::Protocol(
                    "Target.attachToTarget returned no sessionId".to_owned(),
                )
            })?;
        Ok((session_id, target_id))
    }

    pub(super) async fn attach_target_optional(
        &mut self,
        target_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, BrowserCaptureError> {
        let Some(attached) = self
            .call_optional(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                cancel,
            )
            .await?
        else {
            return Ok(None);
        };
        Ok(attached["sessionId"].as_str().map(str::to_owned))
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
        self.call_optional(
            Some(session_id),
            "Target.setAutoAttach",
            json!({
                "autoAttach": true,
                "waitForDebuggerOnStart": false,
                "flatten": true,
            }),
            cancel,
        )
        .await?;
        self.call_optional(
            None,
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            cancel,
        )
        .await?;
        Ok(())
    }

    pub(super) async fn enable_child_domains(
        &mut self,
        session_id: &str,
        cancel: &CancellationToken,
    ) -> Result<(), BrowserCaptureError> {
        self.call_optional(Some(session_id), "Page.enable", json!({}), cancel)
            .await?;
        self.call_optional(
            Some(session_id),
            "Network.enable",
            json!({
                "maxResourceBufferSize": MAX_RESOURCE_BUFFER_SIZE,
                "maxTotalBufferSize": MAX_TOTAL_BUFFER_SIZE,
            }),
            cancel,
        )
        .await?;
        self.call_optional(Some(session_id), "Runtime.enable", json!({}), cancel)
            .await?;
        self.call_optional(
            Some(session_id),
            "Target.setAutoAttach",
            json!({
                "autoAttach": true,
                "waitForDebuggerOnStart": false,
                "flatten": true,
            }),
            cancel,
        )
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

    pub(super) async fn evaluate_json_optional(
        &mut self,
        session_id: &str,
        expression: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<Value>, BrowserCaptureError> {
        match self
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
            .await
        {
            Ok(result) => Ok(Some(result["result"]["value"].clone())),
            Err(CallError::Rpc(_)) => Ok(None),
            Err(CallError::Fatal(error)) => Err(error),
        }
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

    pub(super) async fn close_attached_tab(&mut self) {
        let cancel = CancellationToken::new();
        if let Some(target_id) = self.created_target_id.take() {
            let _closed = tokio::time::timeout(
                CLOSE_TIMEOUT,
                self.call_optional(
                    None,
                    "Target.closeTarget",
                    json!({ "targetId": target_id }),
                    &cancel,
                ),
            )
            .await;
        }
        if let CdpTransport::WebSocket { stream } = &mut self.transport {
            let _closed = tokio::time::timeout(CLOSE_TIMEOUT, stream.close()).await;
        }
    }

    pub(super) async fn close_browser(&mut self) {
        let cancel = CancellationToken::new();
        let _closed = tokio::time::timeout(
            CLOSE_TIMEOUT,
            self.call(None, "Browser.close", json!({}), &cancel),
        )
        .await;
        match &mut self.transport {
            CdpTransport::Pipe { tx, .. } => {
                let _shutdown = tokio::time::timeout(CLOSE_TIMEOUT, tx.shutdown()).await;
            }
            CdpTransport::WebSocket { stream } => {
                let _closed = tokio::time::timeout(CLOSE_TIMEOUT, stream.close()).await;
            }
        }
    }
}

async fn read_pipe_raw(
    rx: &mut Receiver,
    read_buf: &mut Vec<u8>,
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> Result<ReadOutcome, BrowserCaptureError> {
    let mut chunk = [0_u8; 8192];
    loop {
        if let Some(pos) = read_buf.iter().position(|&b| b == 0) {
            let frame: Vec<u8> = read_buf.drain(..=pos).collect();
            let body = &frame[..pos];
            if !body.is_empty()
                && let Ok(value) = serde_json::from_slice::<Value>(body)
            {
                return Ok(ReadOutcome::Message(value));
            }
            continue;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(ReadOutcome::TimedOut);
        }
        let read_len = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            res = tokio::time::timeout(remaining, rx.read(&mut chunk)) => {
                match res {
                    Ok(Ok(0)) => return Ok(ReadOutcome::Closed),
                    Ok(Ok(n)) => n,
                    Ok(Err(error)) => {
                        return Err(BrowserCaptureError::Protocol(format!(
                            "CDP read failed: {error}"
                        )));
                    }
                    Err(_) => return Ok(ReadOutcome::TimedOut),
                }
            }
        };
        if read_buf.len().saturating_add(read_len) > MAX_FRAME_BYTES {
            return Err(BrowserCaptureError::Protocol(
                "CDP message exceeded maximum size".to_owned(),
            ));
        }
        read_buf.extend_from_slice(&chunk[..read_len]);
    }
}

fn parse_ws_payload(bytes: &[u8]) -> Result<Option<Value>, BrowserCaptureError> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(BrowserCaptureError::Protocol(
            "CDP message exceeded maximum size".to_owned(),
        ));
    }
    Ok(serde_json::from_slice::<Value>(bytes).ok())
}

async fn read_ws_raw(
    stream: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> Result<ReadOutcome, BrowserCaptureError> {
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Ok(ReadOutcome::TimedOut);
        }
        let next_msg = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            res = tokio::time::timeout(remaining, stream.next()) => {
                match res {
                    Ok(Some(Ok(msg))) => msg,
                    Ok(Some(Err(error))) => {
                        return Err(BrowserCaptureError::Protocol(format!(
                            "CDP WebSocket read failed: {error}"
                        )));
                    }
                    Ok(None) => return Ok(ReadOutcome::Closed),
                    Err(_) => return Ok(ReadOutcome::TimedOut),
                }
            }
        };
        match next_msg {
            Message::Text(text) => {
                if let Some(value) = parse_ws_payload(text.as_bytes())? {
                    return Ok(ReadOutcome::Message(value));
                }
            }
            Message::Binary(bytes) => {
                if let Some(value) = parse_ws_payload(&bytes)? {
                    return Ok(ReadOutcome::Message(value));
                }
            }
            Message::Close(_) => return Ok(ReadOutcome::Closed),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}
