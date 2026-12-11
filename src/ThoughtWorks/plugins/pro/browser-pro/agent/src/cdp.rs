//! CDP client over Chrome's `--remote-debugging-pipe` (fd 3 in, fd 4 out, NUL framed).
//!
//! chromiumoxide's own `Browser` only speaks WebSocket, so this client reuses its
//! generated protocol types (`chromiumoxide_cdp`) for typed commands and keeps
//! responses and events as JSON to stay tolerant of newer Chrome enum values.
use anyhow::{Context, Result, anyhow, bail};
use chromiumoxide_types::Command;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// CDP messages such as screenshots or AX trees can be large.
pub const MAX_MESSAGE: usize = 256 << 20;

#[derive(Debug, Clone)]
pub struct Event {
    pub method: String,
    pub session_id: Option<String>,
    pub params: Value,
}

type Reply = oneshot::Sender<Result<Value, String>>;

pub struct Cdp {
    out: mpsc::UnboundedSender<String>,
    pending: Mutex<HashMap<u64, Reply>>,
    next: AtomicU64,
    events: broadcast::Sender<Arc<Event>>,
    closed: AtomicBool,
    closed_tx: tokio::sync::watch::Sender<bool>,
}

impl Cdp {
    /// Creates a client. Feed incoming messages to [`Cdp::dispatch`] and forward
    /// `outgoing` to the transport; call [`Cdp::close`] when the transport ends.
    pub fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        let (out, outgoing) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(512);
        let (closed_tx, _) = tokio::sync::watch::channel(false);
        let cdp = Arc::new(Self {
            out,
            pending: Mutex::default(),
            next: AtomicU64::new(1),
            events,
            closed: AtomicBool::new(false),
            closed_tx,
        });
        (cdp, outgoing)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.events.subscribe()
    }

    pub fn closed(&self) -> tokio::sync::watch::Receiver<bool> {
        self.closed_tx.subscribe()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Sends a typed command and returns its raw `result`.
    pub async fn send<C: Command>(&self, command: C, session: Option<&str>) -> Result<Value> {
        let method = command.identifier();
        let params = serde_json::to_value(&command)?;
        self.call(&method, params, session, DEFAULT_TIMEOUT).await
    }

    pub async fn call(&self, method: &str, params: Value, session: Option<&str>, timeout: Duration) -> Result<Value> {
        if self.is_closed() {
            bail!("the browser connection is closed");
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("cdp pending").insert(id, tx);
        // Dropping this future (cancellation) must not leak the pending entry.
        let _guard = PendingGuard { cdp: self, id };
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        self.out.send(message.to_string()).map_err(|_| anyhow!("the browser connection is closed"))?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => Err(anyhow!("{method}: {error}")),
            Ok(Err(_)) => bail!("the browser connection is closed"),
            Err(_) => bail!("{method} timed out after {}s", timeout.as_secs()),
        }
    }

    /// Routes one message received from Chrome.
    pub fn dispatch(&self, text: &str) {
        let Ok(mut message) = serde_json::from_str::<Value>(text) else {
            eprintln!("cdp: ignoring malformed message");
            return;
        };
        if let Some(id) = message.get("id").and_then(Value::as_u64) {
            let Some(reply) = self.pending.lock().expect("cdp pending").remove(&id) else {
                return;
            };
            let result = match message.get("error") {
                Some(error) => Err(error["message"].as_str().unwrap_or("CDP error").to_owned()),
                None => Ok(message.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
            };
            let _ = reply.send(result);
        } else if let Some(method) = message.get("method").and_then(Value::as_str) {
            let event = Event {
                method: method.to_owned(),
                session_id: message["sessionId"].as_str().map(str::to_owned),
                params: message.get_mut("params").map(Value::take).unwrap_or(Value::Null),
            };
            let _ = self.events.send(Arc::new(event));
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.pending.lock().expect("cdp pending").clear();
        self.closed_tx.send_replace(true);
    }
}

struct PendingGuard<'a> {
    cdp: &'a Cdp,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.cdp.pending.lock().expect("cdp pending").remove(&self.id);
    }
}

/// Splits a NUL-delimited byte stream into messages.
#[derive(Default)]
pub struct NulFramer {
    buffer: Vec<u8>,
}

impl NulFramer {
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>> {
        self.buffer.extend_from_slice(bytes);
        let mut messages = Vec::new();
        while let Some(end) = self.buffer.iter().position(|&b| b == 0) {
            let frame: Vec<u8> = self.buffer.drain(..=end).collect();
            messages.push(String::from_utf8(frame[..end].to_vec()).context("CDP message is not UTF-8")?);
        }
        if self.buffer.len() > MAX_MESSAGE {
            bail!("CDP message exceeds {} MiB", MAX_MESSAGE >> 20);
        }
        Ok(messages)
    }
}

/// Wires `cdp` to a pipe pair: `write` goes to Chrome's fd 3, `read` comes from fd 4.
#[cfg(unix)]
pub fn attach_pipe(
    cdp: Arc<Cdp>,
    mut outgoing: mpsc::UnboundedReceiver<String>,
    write: std::os::fd::OwnedFd,
    read: std::os::fd::OwnedFd,
) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::unix::pipe;

    let mut writer = pipe::Sender::from_owned_fd(write)?;
    let mut reader = pipe::Receiver::from_owned_fd(read)?;
    let reader_cdp = cdp.clone();
    tokio::spawn(async move {
        let mut framer = NulFramer::default();
        let mut chunk = vec![0; 64 * 1024];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => match framer.push(&chunk[..n]) {
                    Ok(messages) => messages.iter().for_each(|m| reader_cdp.dispatch(m)),
                    Err(error) => {
                        eprintln!("cdp: {error:#}");
                        break;
                    }
                },
            }
        }
        reader_cdp.close();
    });
    tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            let mut bytes = message.into_bytes();
            bytes.push(0);
            if writer.write_all(&bytes).await.is_err() {
                break;
            }
        }
        cdp.close();
    });
    Ok(())
}

/// Windows has no fd 3/4 inheritance from Rust's `Command`, so it connects to the
/// loopback DevTools WebSocket announced in `DevToolsActivePort`.
#[cfg(windows)]
pub async fn attach_websocket(cdp: Arc<Cdp>, mut outgoing: mpsc::UnboundedReceiver<String>, url: &str) -> Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let mut config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
    config.max_message_size = Some(MAX_MESSAGE);
    config.max_frame_size = Some(MAX_MESSAGE);
    let (socket, _) = tokio_tungstenite::connect_async_with_config(url, Some(config), false).await?;
    let (mut sink, mut stream) = socket.split();
    let reader_cdp = cdp.clone();
    tokio::spawn(async move {
        while let Some(Ok(message)) = stream.next().await {
            if let Message::Text(text) = message {
                reader_cdp.dispatch(&text);
            }
        }
        reader_cdp.close();
    });
    tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            if sink.send(Message::Text(message.into())).await.is_err() {
                break;
            }
        }
        cdp.close();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_nul_framed_messages_across_chunks() {
        let mut framer = NulFramer::default();
        assert!(framer.push(b"{\"id\":1").unwrap().is_empty());
        let messages = framer.push(b"}\0{\"id\":2}\0{\"id\"").unwrap();
        assert_eq!(messages, vec!["{\"id\":1}", "{\"id\":2}"]);
        assert_eq!(framer.push(b":3}\0").unwrap(), vec!["{\"id\":3}"]);
    }

    #[tokio::test]
    async fn correlates_responses_and_broadcasts_events() {
        let (cdp, mut outgoing) = Cdp::new();
        let mut events = cdp.subscribe();
        let caller = cdp.clone();
        let call = tokio::spawn(async move {
            caller
                .send(
                    chromiumoxide_cdp::cdp::browser_protocol::page::NavigateParams::new("https://example.com"),
                    Some("S1"),
                )
                .await
        });
        let sent: Value = serde_json::from_str(&outgoing.recv().await.unwrap()).unwrap();
        assert_eq!(sent["method"], "Page.navigate");
        assert_eq!(sent["params"]["url"], "https://example.com");
        assert_eq!(sent["sessionId"], "S1");

        cdp.dispatch(r#"{"method":"Page.loadEventFired","sessionId":"S1","params":{"timestamp":1}}"#);
        let event = events.recv().await.unwrap();
        assert_eq!((event.method.as_str(), event.session_id.as_deref()), ("Page.loadEventFired", Some("S1")));

        let id = sent["id"].as_u64().unwrap();
        cdp.dispatch(&format!(r#"{{"id":{id},"result":{{"frameId":"F"}}}}"#));
        assert_eq!(call.await.unwrap().unwrap()["frameId"], "F");
    }

    #[tokio::test]
    async fn reports_cdp_errors_and_closed_connections() {
        let (cdp, mut outgoing) = Cdp::new();
        let caller = cdp.clone();
        let call = tokio::spawn(async move { caller.call("X.y", json!({}), None, DEFAULT_TIMEOUT).await });
        let sent: Value = serde_json::from_str(&outgoing.recv().await.unwrap()).unwrap();
        cdp.dispatch(&format!(r#"{{"id":{},"error":{{"code":-32000,"message":"No node"}}}}"#, sent["id"]));
        assert!(call.await.unwrap().unwrap_err().to_string().contains("No node"));

        let caller = cdp.clone();
        let call = tokio::spawn(async move { caller.call("X.z", json!({}), None, DEFAULT_TIMEOUT).await });
        outgoing.recv().await.unwrap();
        cdp.close();
        assert!(call.await.unwrap().is_err());
        assert!(cdp.call("X.w", json!({}), None, DEFAULT_TIMEOUT).await.is_err());
    }

    #[tokio::test]
    async fn cancelled_calls_release_their_slot() {
        let (cdp, _outgoing) = Cdp::new();
        let call = cdp.call("X.y", json!({}), None, DEFAULT_TIMEOUT);
        let _ = tokio::time::timeout(Duration::from_millis(10), call).await;
        assert!(cdp.pending.lock().unwrap().is_empty());
    }
}
