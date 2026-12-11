//! Line-delimited JSON-RPC over a sidecar's stdio. Requests and notifications
//! share one writer, while the reader can service calls made during initialize.
use super::{Call, WindowSidecar, token};
use ide_core::error::ErrorKind;
use ide_core::{CancellationToken, IdeError, IdeResult, process};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

const MAX_LINE: usize = 2 << 20;
const INIT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PENDING: usize = 64;

pub(super) struct Peer {
    tx: mpsc::Sender<Vec<u8>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<IdeResult<Value>>>>,
    next: AtomicU64,
    supervised: AtomicBool,
    pub closed: CancellationToken,
}

impl Peer {
    pub(super) fn watch_media(self: &Arc<Self>, media: &super::Media) -> bool {
        if self.supervised.swap(true, Ordering::AcqRel) {
            return false;
        }
        let peer = self.clone();
        let mut visibility = media.visibility();
        tokio::spawn(async move {
            let mut previous = false;
            loop {
                let visible = *visibility.borrow_and_update();
                if visible != previous {
                    let params = json!({"data":{"type":"visibility","visible":visible}});
                    if peer.notify("view/message", params).await.is_err() {
                        peer.closed.cancel();
                        break;
                    }
                    previous = visible;
                }
                tokio::select! {
                    _ = peer.closed.cancelled() => break,
                    changed = visibility.changed() => if changed.is_err() { break; },
                }
            }
        });
        true
    }

    async fn send(&self, value: Value) -> IdeResult<()> {
        let mut bytes = serde_json::to_vec(&value).map_err(|e| IdeError::invalid(e.to_string()))?;
        if bytes.len() >= MAX_LINE {
            return Err(IdeError::invalid("sidecar JSON-RPC message exceeds 2 MiB"));
        }
        bytes.push(b'\n');
        tokio::select! {
            _ = self.closed.cancelled() => Err(IdeError::cancelled()),
            result = self.tx.send(bytes) => result.map_err(|_| IdeError::unavailable("sidecar exited")),
        }
    }

    pub(super) async fn notify(&self, method: &str, params: Value) -> IdeResult<()> {
        tokio::time::timeout(
            Duration::from_secs(5),
            self.send(json!({
                "jsonrpc": "2.0", "method": method, "params": params,
            })),
        )
        .await
        .map_err(|_| IdeError::unavailable("sidecar is not reading requests"))?
    }

    pub(super) async fn call(self: &Arc<Self>, call: Call<'_>) -> IdeResult<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock();
            if pending.len() >= MAX_PENDING {
                return Err(IdeError::unavailable("too many sidecar calls in flight"));
            }
            pending.insert(id, tx);
        }
        let mut guard = Pending { peer: self, id, call_id: None };
        let result = tokio::select! {
            biased;
            _ = call.cancel.cancelled() => return Err(IdeError::cancelled()),
            result = tokio::time::timeout(call.timeout, async {
                self.send(json!({"jsonrpc":"2.0", "id":id, "method":call.method, "params":call.params})).await?;
                guard.call_id = call.call_id;
                tokio::select! {
                    biased;
                    response = rx => response.map_err(|_| IdeError::unavailable("sidecar exited"))?,
                    _ = self.closed.cancelled() => Err(IdeError::unavailable("sidecar exited")),
                }
            }) => result.map_err(|_| IdeError::new(ErrorKind::TimedOut, "sidecar call timed out"))?,
        };
        result
    }

    fn respond(&self, id: u64, response: &Value) {
        let Some(sender) = self.pending.lock().remove(&id) else { return };
        let result = if let Some(error) = response.get("error") {
            let code = error["code"].as_i64().unwrap_or(-32603);
            let message = error["message"].as_str().unwrap_or("sidecar call failed");
            Err(IdeError::new(ErrorKind::Protocol, format!("sidecar JSON-RPC {code}: {message}")))
        } else {
            response
                .get("result")
                .cloned()
                .ok_or_else(|| IdeError::new(ErrorKind::Protocol, "sidecar response missing result"))
        };
        let _ = sender.send(result);
    }
}

struct Pending<'a> {
    peer: &'a Arc<Peer>,
    id: u64,
    call_id: Option<&'a str>,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.peer.pending.lock().remove(&self.id).is_some()
            && let Some(call_id) = self.call_id
        {
            let peer = self.peer.clone();
            let params = json!({"callId":call_id});
            tokio::spawn(async move {
                let _ = peer.notify("tool/cancel", params).await;
            });
        }
    }
}

pub(super) async fn start(session: &Arc<WindowSidecar>) -> IdeResult<Arc<Peer>> {
    let program = session.program.clone();
    let data_dir = session.data_dir.clone();
    let (mut command, data_dir) = tokio::task::spawn_blocking(move || -> IdeResult<_> {
        let path = program.verified_path()?;
        let parent = data_dir.parent().expect("plugin data parent");
        std::fs::create_dir_all(parent.parent().expect("plugins data parent"))?;
        ide_vfs::create_private_dir(parent)?;
        ide_vfs::create_private_dir(&data_dir)?;
        let data_dir = dunce::canonicalize(data_dir)?;
        let mut command = std::process::Command::new(path);
        process::own_group(process::prepare(&mut command));
        command.args(&program.args);
        Ok((command, data_dir))
    })
    .await
    .map_err(|e| IdeError::internal(e.to_string()))??;
    if session.stop.is_cancelled() {
        return Err(IdeError::cancelled());
    }

    let token = token()?;
    command
        .current_dir(&session.data_dir)
        .env("TW_PLUGIN_DATA_DIR", &session.data_dir)
        .env("TW_WINDOW", &session.window)
        .env("TW_SIDECAR_TOKEN", &token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Command::from(command).kill_on_drop(true).spawn()?;
    let pid = child.id().expect("new child has a pid");
    #[cfg(windows)]
    let job = process::Job::for_pid(pid);
    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let closed = session.stop.child_token();
    let start_guard = closed.clone().drop_guard();
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(32);
    let peer = Arc::new(Peer {
        tx,
        pending: Mutex::default(),
        next: AtomicU64::new(1),
        supervised: AtomicBool::new(false),
        closed: closed.clone(),
    });
    let task_peer = peer.clone();
    let plugin = session.plugin.clone();
    let window = session.window.clone();
    let sidecar = session.id.clone();
    let sink = session.sink.clone();
    let ui = session.ui.clone();
    let weak_session = Arc::downgrade(session);

    let killer = ProcessGroup {
        pid,
        #[cfg(windows)]
        job,
    };
    tokio::spawn(async move {
        let _guard = closed.clone().drop_guard();
        let read = async {
            let mut lines = BufReader::new(stdout);
            while let Some(bytes) = line(&mut lines).await? {
                let message: Value = serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
                if message["jsonrpc"] != "2.0" {
                    return Err(std::io::Error::other("sidecar sent an invalid JSON-RPC version"));
                }
                if let Some(method) = message["method"].as_str() {
                    let params = &message["params"];
                    let result = match method {
                        "media/open" => match params["channel"].as_str() {
                            Some(name) => {
                                let media = weak_session.upgrade().and_then(|session| session.media.get().cloned());
                                match media {
                                    Some(media) => {
                                        media.open(name, &token, &closed).await.map(|port| json!({"port":port}))
                                    }
                                    None => Err(IdeError::unavailable("media channel has no subscribers")),
                                }
                            }
                            None => Err(IdeError::invalid("media/open requires channel")),
                        },
                        "view/post" if params.get("data").is_some() => {
                            let text = params["data"].to_string();
                            for item in ui.items("views", Some(&plugin)) {
                                if item.decl["sidecar"].as_str() == Some(&sidecar) {
                                    sink.emit(
                                        Some(&window),
                                        super::super::PluginEvent::ViewMessage {
                                            plugin_id: plugin.clone(),
                                            view: item.key,
                                            message: text.clone(),
                                        },
                                    );
                                }
                            }
                            Ok(Value::Null)
                        }
                        _ => Err(IdeError::invalid(format!("unknown sidecar method {method}"))),
                    };
                    if let Some(id) = message.get("id").filter(|id| id.is_string() || id.is_number()) {
                        let value = match result {
                            Ok(data) => json!({"jsonrpc":"2.0", "id":id, "result":data}),
                            Err(e) => json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32000,"message":e.message}}),
                        };
                        task_peer.send(value).await.map_err(std::io::Error::other)?;
                    }
                } else if let Some(id) = message["id"].as_u64() {
                    task_peer.respond(id, &message);
                }
            }
            Ok::<(), std::io::Error>(())
        };
        let write = async {
            while let Some(bytes) = rx.recv().await {
                stdin.write_all(&bytes).await?;
            }
            Ok(())
        };
        let stderr_task = tokio::spawn(log_stderr(stderr, plugin.clone(), window.clone(), sidecar.clone()));
        let result = tokio::select! {
            _ = closed.cancelled() => Ok(()),
            result = read => result,
            result = write => result,
            result = child.wait() => result.map(|_| ()),
        };
        // Close the group even when its leader exited first and left children behind.
        drop(killer);
        let _ = child.start_kill();
        let _ = child.wait().await;
        stderr_task.abort();
        if let Err(error) = result {
            tracing::warn!(%plugin, %window, %sidecar, "sidecar transport: {error}");
        }
    });

    let result = peer
        .call(Call {
            method: "initialize",
            params: json!({"window":session.window, "dataDir":data_dir, "apiVersion":ide_plugin::API_VERSION}),
            cancel: &session.stop,
            timeout: INIT_TIMEOUT,
            call_id: None,
        })
        .await?;
    if !result.get("capabilities").is_some_and(|caps| caps.is_object() || caps.is_array()) {
        return Err(IdeError::new(ErrorKind::Protocol, "sidecar initialize response needs capabilities"));
    }
    let _ = start_guard.disarm();

    Ok(peer)
}

struct ProcessGroup {
    pid: u32,
    #[cfg(windows)]
    job: Option<process::Job>,
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            job.terminate();
            return;
        }
        process::kill_tree_of(self.pid);
    }
}

async fn line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let size = reader.take(MAX_LINE as u64 + 1).read_until(b'\n', &mut bytes).await?;
    if size == 0 {
        Ok(None)
    } else if size > MAX_LINE {
        Err(std::io::Error::other("sidecar line exceeds 2 MiB"))
    } else {
        Ok(Some(bytes))
    }
}

async fn log_stderr(stderr: impl AsyncRead + Unpin, plugin: String, window: String, sidecar: String) {
    let mut reader = BufReader::new(stderr);
    loop {
        match line(&mut reader).await {
            Ok(Some(bytes)) => {
                tracing::info!(%plugin, %window, %sidecar, "{}", String::from_utf8_lossy(&bytes).trim_end())
            }
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(%plugin, %window, %sidecar, "sidecar stderr: {error}");
                break;
            }
        }
    }
}
