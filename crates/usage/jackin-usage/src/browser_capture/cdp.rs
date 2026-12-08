// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

use std::collections::VecDeque;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use super::BrowserCaptureError;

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

#[derive(Clone, Debug, Deserialize)]
pub(super) struct TargetInfo {
    #[serde(rename = "targetId")]
    pub target_id: String,
    #[serde(rename = "type")]
    pub target_type: String,
    #[serde(rename = "browserContextId")]
    pub browser_context_id: Option<String>,
    pub url: String,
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
            CallError::Fatal(error) => error,
        }
    }
}

pub(super) struct CdpClient {
    stream: Box<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    next_id: u64,
    events: VecDeque<CdpEvent>,
}

impl CdpClient {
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
        let loopback = match parsed.host() {
            Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
            Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
            _ => false,
        };
        if !loopback || parsed.port().is_none_or(|port| port == 0) {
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
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Self, BrowserCaptureError> {
        let validated = Self::validate_ws_url(ws_url)?;
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(MAX_FRAME_BYTES);
        config.max_frame_size = Some(MAX_FRAME_BYTES);
        let connect =
            tokio_tungstenite::connect_async_with_config(validated.as_str(), Some(config), false);
        let (stream, _) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            result = tokio::time::timeout(timeout, connect) => match result {
                Ok(Ok(pair)) => pair,
                Ok(Err(tokio_tungstenite::tungstenite::Error::Io(ref io)))
                    if io.kind() == std::io::ErrorKind::ConnectionRefused =>
                {
                    return Err(BrowserCaptureError::BrowserNotConnected);
                }
                Ok(Err(error)) => return Err(BrowserCaptureError::Protocol(format!("failed to connect to Chrome DevTools WebSocket: {error}"))),
                Err(_) => return Err(BrowserCaptureError::Timeout),
            }
        };
        Ok(Self {
            stream: Box::new(stream),
            next_id: 1,
            events: VecDeque::new(),
        })
    }

    async fn send_payload(
        &mut self,
        payload: &Value,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), CallError> {
        let text = payload.to_string();
        let send = async {
            self.stream.send(Message::Text(text.into())).await?;
            self.stream.flush().await
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(CallError::Fatal(BrowserCaptureError::Cancelled)),
            result = tokio::time::timeout(timeout, send) => {
                let inner = result.map_err(|_| CallError::Fatal(BrowserCaptureError::Timeout))?;
                inner.map_err(|error| CallError::Fatal(BrowserCaptureError::Protocol(format!("CDP WebSocket send failed: {error}"))))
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
        let mut payload = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session_id {
            payload["sessionId"] = json!(session);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        self.send_payload(&payload, timeout, cancel).await?;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(CallError::Fatal(BrowserCaptureError::Timeout));
            }
            let message = match self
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
                ReadOutcome::Message(message) => message,
            };
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = message.get("error") {
                    return Err(CallError::Rpc(
                        error["message"]
                            .as_str()
                            .unwrap_or("unknown CDP error")
                            .to_owned(),
                    ));
                }
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
            self.push_if_event(message);
        }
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

    fn push_if_event(&mut self, message: Value) {
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            if self.events.len() >= MAX_BUFFERED_EVENTS {
                self.events.pop_front();
            }
            self.events.push_back(CdpEvent {
                method: method.to_owned(),
                params: message.get("params").cloned().unwrap_or(Value::Null),
                session_id: message
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            });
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
            ReadOutcome::Message(message) => {
                self.push_if_event(message);
                Ok(self.events.pop_front())
            }
            ReadOutcome::TimedOut => Ok(None),
            ReadOutcome::Closed => Err(BrowserCaptureError::Protocol(
                "browser closed DevTools connection".to_owned(),
            )),
        }
    }

    async fn read_raw(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ReadOutcome, BrowserCaptureError> {
        read_ws_raw(
            &mut self.stream,
            tokio::time::Instant::now() + timeout,
            cancel,
        )
        .await
    }

    pub(super) async fn list_targets(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<Vec<TargetInfo>, BrowserCaptureError> {
        let result = self
            .call(None, "Target.getTargets", json!({}), cancel)
            .await?;
        serde_json::from_value(result["targetInfos"].clone()).map_err(|_| {
            BrowserCaptureError::Protocol(
                "Target.getTargets returned invalid target info".to_owned(),
            )
        })
    }

    pub(super) async fn create_target(
        &mut self,
        url: &str,
        browser_context_id: Option<&str>,
        background: bool,
        cancel: &CancellationToken,
    ) -> Result<String, BrowserCaptureError> {
        if cancel.is_cancelled() {
            return Err(BrowserCaptureError::Cancelled);
        }
        let mut params = json!({"url": url, "background": background});
        if let Some(context) = browser_context_id {
            params["browserContextId"] = json!(context);
        }
        let uncancelled = CancellationToken::new();
        let result = self
            .call_within(
                None,
                "Target.createTarget",
                params,
                CALL_TIMEOUT,
                &uncancelled,
            )
            .await?;
        result["targetId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| {
                BrowserCaptureError::Protocol("Target.createTarget returned no targetId".to_owned())
            })
    }

    pub(super) async fn attach_target(
        &mut self,
        target_id: &str,
        cancel: &CancellationToken,
    ) -> Result<String, BrowserCaptureError> {
        let result = self
            .call(
                None,
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
                cancel,
            )
            .await?;
        result["sessionId"]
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
        self.call(Some(session_id), "Network.enable", json!({"maxResourceBufferSize": MAX_RESOURCE_BUFFER_SIZE, "maxTotalBufferSize": MAX_TOTAL_BUFFER_SIZE}), cancel).await?;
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
            json!({"url": url}),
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
        let Some(result) = self
            .call_optional(
                Some(session_id),
                "Network.getResponseBody",
                json!({"requestId": request_id}),
                cancel,
            )
            .await?
        else {
            return Ok(None);
        };
        let Some(body) = result["body"].as_str() else {
            return Ok(None);
        };
        if result["base64Encoded"].as_bool().unwrap_or(false) {
            return Ok(base64::engine::general_purpose::STANDARD
                .decode(body)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok()));
        }
        Ok(Some(body.to_owned()))
    }

    pub(super) async fn evaluate_json_async(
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
                json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
                timeout,
                cancel,
            )
            .await?;
        Ok(result["result"]["value"].clone())
    }

    pub(super) async fn close_attached_tab(&mut self, target_id: &str) {
        let cancel = CancellationToken::new();
        let close = self.call_optional(
            None,
            "Target.closeTarget",
            json!({"targetId": target_id}),
            &cancel,
        );
        let _closed = tokio::time::timeout(CLOSE_TIMEOUT, close).await;
    }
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
        let next = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(BrowserCaptureError::Cancelled),
            result = tokio::time::timeout(remaining, stream.next()) => match result {
                Ok(result) => result,
                Err(_) => return Ok(ReadOutcome::TimedOut),
            }
        };
        let Some(message) = next else {
            return Ok(ReadOutcome::Closed);
        };
        match message.map_err(|error| {
            BrowserCaptureError::Protocol(format!("CDP WebSocket read failed: {error}"))
        })? {
            Message::Text(text) => return parse_ws_payload(text.as_bytes()),
            Message::Binary(bytes) => return parse_ws_payload(&bytes),
            Message::Ping(payload) => {
                stream.send(Message::Pong(payload)).await.map_err(|error| {
                    BrowserCaptureError::Protocol(format!("CDP WebSocket pong failed: {error}"))
                })?;
            }
            Message::Pong(_) | Message::Frame(_) => {}
            Message::Close(_) => return Ok(ReadOutcome::Closed),
        }
    }
}

fn parse_ws_payload(bytes: &[u8]) -> Result<ReadOutcome, BrowserCaptureError> {
    let value = serde_json::from_slice(bytes).map_err(|_| {
        BrowserCaptureError::Protocol("CDP WebSocket returned invalid JSON".to_owned())
    })?;
    Ok(ReadOutcome::Message(value))
}

#[cfg(test)]
mod tests {
    use super::CdpClient;

    #[test]
    fn validate_ws_url_rejects_non_loopback_hosts() {
        let error =
            CdpClient::validate_ws_url("ws://192.0.2.1:9222/devtools/browser/id").unwrap_err();
        assert!(matches!(error, super::BrowserCaptureError::Protocol(_)));
        let url = CdpClient::validate_ws_url("ws://127.0.0.1:9222/devtools/browser/id").unwrap();
        assert_eq!(url.host_str(), Some("127.0.0.1"));
    }
}
