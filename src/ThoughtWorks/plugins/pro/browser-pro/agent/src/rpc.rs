//! Line-delimited JSON-RPC 2.0 over stdio (plan §1.2). stdout carries only protocol lines.
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// The host rejects lines of 2 MiB or more and drops the transport.
pub const MAX_LINE: usize = (2 << 20) - 1;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const REQUEST_CANCELLED: i64 = -32800;
pub const TOOL_FAILED: i64 = -32000;
pub const USER_TAKEOVER: i64 = -32010;
pub const PAUSED_BY_USER: i64 = -32011;
pub const LICENSE_REQUIRED: i64 = -32012;
pub const BROWSER_BUSY: i64 = -32013;

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    pub fn tool(message: impl Into<String>) -> Self {
        Self::new(TOOL_FAILED, message)
    }

    pub fn user_takeover() -> Self {
        Self::new(USER_TAKEOVER, "USER_TAKEOVER: 用户已强制接管浏览器，本次操作已中止。请停止浏览器操作并询问用户。")
    }

    pub fn paused_by_user() -> Self {
        Self::new(
            PAUSED_BY_USER,
            "PAUSED_BY_USER: 用户已接管浏览器。请停止浏览器操作并询问用户；用户明确要求继续后调用 resume。",
        )
    }

    pub fn license_required(reason: impl std::fmt::Display) -> Self {
        Self::new(LICENSE_REQUIRED, format!("LICENSE_REQUIRED: {reason}"))
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl From<anyhow::Error> for RpcError {
    fn from(error: anyhow::Error) -> Self {
        Self::tool(format!("{error:#}"))
    }
}

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    Response { id: u64, result: Result<Value, RpcError> },
}

/// Parses one line. `Err` carries the response to send back (with `id` when known).
pub fn parse(line: &[u8]) -> Result<Incoming, (Value, RpcError)> {
    let value: Value =
        serde_json::from_slice(line).map_err(|e| (Value::Null, RpcError::new(PARSE_ERROR, e.to_string())))?;
    let id = value.get("id").cloned().filter(|id| id.is_string() || id.is_number());
    if value["jsonrpc"] != "2.0" {
        let error = RpcError::new(INVALID_REQUEST, "jsonrpc must be \"2.0\"");
        return Err((id.unwrap_or(Value::Null), error));
    }
    if let Some(method) = value.get("method") {
        let Some(method) = method.as_str() else {
            return Err((id.unwrap_or(Value::Null), RpcError::new(INVALID_REQUEST, "method must be a string")));
        };
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        let method = method.to_owned();
        return Ok(match id {
            Some(id) => Incoming::Request { id, method, params },
            None => Incoming::Notification { method, params },
        });
    }
    let Some(id) = value["id"].as_u64() else {
        return Err((Value::Null, RpcError::new(INVALID_REQUEST, "missing method")));
    };
    let result = match value.get("error") {
        Some(error) => Err(RpcError::new(
            error["code"].as_i64().unwrap_or(INTERNAL_ERROR),
            error["message"].as_str().unwrap_or("request failed"),
        )),
        None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
    };
    Ok(Incoming::Response { id, result })
}

pub fn response(id: &Value, result: Result<Value, RpcError>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": error.code, "message": error.message},
        }),
    }
}

/// Serializes a message as one line, replacing oversized responses by an error.
pub fn encode(message: &Value) -> String {
    let mut line = message.to_string();
    if line.len() > MAX_LINE {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        line =
            response(&id, Err(RpcError::new(INTERNAL_ERROR, "response exceeds the 2 MiB protocol limit"))).to_string();
    }
    line.push('\n');
    line
}

/// Writer half: sends lines to stdout and correlates responses to our own requests.
#[derive(Clone)]
pub struct Rpc {
    out: mpsc::UnboundedSender<String>,
    pending: std::sync::Arc<Pending>,
}

#[derive(Default)]
struct Pending {
    next: AtomicU64,
    calls: Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>,
}

impl Rpc {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<String>) {
        let (out, rx) = mpsc::unbounded_channel();
        (Self { out, pending: Default::default() }, rx)
    }

    pub fn send(&self, message: &Value) {
        let _ = self.out.send(encode(message));
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    pub fn respond(&self, id: &Value, result: Result<Value, RpcError>) {
        self.send(&response(id, result));
    }

    /// Calls a host method (e.g. `media/open`).
    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        let id = self.pending.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.pending.calls.lock().expect("rpc pending").insert(id, tx);
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let result = tokio::time::timeout(timeout, rx).await;
        self.pending.calls.lock().expect("rpc pending").remove(&id);
        match result {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(RpcError::new(INTERNAL_ERROR, "host closed")),
            Err(_) => Err(RpcError::new(INTERNAL_ERROR, format!("{method} timed out"))),
        }
    }

    pub fn resolve(&self, id: u64, result: Result<Value, RpcError>) {
        if let Some(tx) = self.pending.calls.lock().expect("rpc pending").remove(&id) {
            let _ = tx.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests_notifications_and_responses() {
        let request = br#"{"jsonrpc":"2.0","id":7,"method":"tool/call","params":{"name":"status"}}"#;
        assert_eq!(
            parse(request).unwrap(),
            Incoming::Request { id: json!(7), method: "tool/call".into(), params: json!({"name": "status"}) }
        );
        let string_id = br#"{"jsonrpc":"2.0","id":"a","method":"initialize"}"#;
        assert!(matches!(parse(string_id).unwrap(), Incoming::Request { id, params: Value::Null, .. } if id == "a"));

        let notification = br#"{"jsonrpc":"2.0","method":"tool/cancel","params":{"callId":"c1"}}"#;
        assert_eq!(
            parse(notification).unwrap(),
            Incoming::Notification { method: "tool/cancel".into(), params: json!({"callId": "c1"}) }
        );

        let ok = br#"{"jsonrpc":"2.0","id":3,"result":{"port":4100}}"#;
        assert_eq!(parse(ok).unwrap(), Incoming::Response { id: 3, result: Ok(json!({"port": 4100})) });
        let failed = br#"{"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"no subscriber"}}"#;
        assert_eq!(
            parse(failed).unwrap(),
            Incoming::Response { id: 4, result: Err(RpcError::new(-32000, "no subscriber")) }
        );
    }

    #[test]
    fn rejects_invalid_messages() {
        assert_eq!(parse(b"{nope").unwrap_err().1.code, PARSE_ERROR);
        let (id, error) = parse(br#"{"jsonrpc":"1.0","id":1,"method":"x"}"#).unwrap_err();
        assert_eq!((id, error.code), (json!(1), INVALID_REQUEST));
        assert_eq!(parse(br#"{"jsonrpc":"2.0","id":1,"method":5}"#).unwrap_err().1.code, INVALID_REQUEST);
        assert_eq!(parse(br#"{"jsonrpc":"2.0"}"#).unwrap_err().1.code, INVALID_REQUEST);
    }

    #[test]
    fn encodes_responses_as_single_lines() {
        let line = encode(&response(&json!(1), Ok(json!({"text": "a\nb"}))));
        assert_eq!(line, "{\"id\":1,\"jsonrpc\":\"2.0\",\"result\":{\"text\":\"a\\nb\"}}\n");
        assert_eq!(line.matches('\n').count(), 1);

        let error = encode(&response(&json!("x"), Err(RpcError::paused_by_user())));
        let value: Value = serde_json::from_str(&error).unwrap();
        assert_eq!(value["error"]["code"], PAUSED_BY_USER);
        assert!(value["error"]["message"].as_str().unwrap().contains("调用 resume"));
    }

    #[test]
    fn replaces_oversized_responses() {
        let big = "x".repeat(MAX_LINE);
        let line = encode(&response(&json!(9), Ok(json!({"text": big}))));
        assert!(line.len() < 200);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["id"], 9);
        assert_eq!(value["error"]["code"], INTERNAL_ERROR);
    }

    #[tokio::test]
    async fn correlates_host_responses() {
        let (rpc, mut rx) = Rpc::new();
        let caller = rpc.clone();
        let task = tokio::spawn(async move {
            caller.request("media/open", json!({"channel": "live"}), Duration::from_secs(5)).await
        });
        let line = rx.recv().await.unwrap();
        let sent: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(sent["method"], "media/open");
        rpc.resolve(sent["id"].as_u64().unwrap(), Ok(json!({"port": 1})));
        assert_eq!(task.await.unwrap().unwrap(), json!({"port": 1}));
    }
}
