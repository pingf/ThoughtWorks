//! Standalone ACP v1 stdio wrapper for the local Nova (`esc-agent-os`) binary.
//!
//! Speaks newline-delimited JSON-RPC 2.0 (ACP v1) on stdin/stdout and bridges every
//! session to Nova's local loopback HTTP/SSE API:
//! - spawns `<nova> serve --port <free_port>` and waits for `GET /api/v1/health`
//! - `session/prompt` -> `POST /api/v1/runs` + `GET /api/v1/runs/{run_id}/events` (SSE)
//! - `session/cancel` -> `POST /api/v1/runs/{run_id}/stop`
//! - `allow_all` ("Always Allow") -> `PUT /api/v1/local-execution` + automatic
//!   `POST /api/v1/runs/{run_id}/approval` (`submitApproval`), or interactive ACP
//!   `session/request_permission` cards when `allow_all` is off.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

const ALLOW_ALL_ID: &str = "allow_all";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(15);
const HEALTH_POLL: Duration = Duration::from_millis(100);

const ERR_INVALID_PARAMS: i64 = -32602;
const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INTERNAL: i64 = -32603;

type RpcResult = Result<Value, (i64, String)>;

#[derive(Clone, Default)]
struct SessionState {
    allow_all: bool,
    instructions: Option<String>,
    active_run_id: Option<String>,
}

struct GatewayOverride {
    base_url: String,
    token: String,
    model: String,
}

struct Server {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
    gateway: Option<GatewayOverride>,
    gateway_synced: Mutex<bool>,
    child: Mutex<Option<Child>>,
    ready: Mutex<bool>,
    sessions: Mutex<HashMap<String, SessionState>>,
    out_tx: mpsc::UnboundedSender<String>,
    next_id: AtomicI64,
    pending_client_requests: Mutex<HashMap<i64, oneshot::Sender<Result<Value, String>>>>,
}

impl Server {
    fn send_json(&self, value: &Value) {
        if let Ok(line) = serde_json::to_string(value) {
            let _ = self.out_tx.send(line);
        }
    }

    fn emit_update(&self, session_id: &str, update: Value) {
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": update,
            }
        }));
    }

    async fn request_client(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_client_requests.lock().unwrap().insert(id, tx);
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        match tokio::time::timeout(Duration::from_secs(600), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("client channel closed".into()),
            Err(_) => {
                self.pending_client_requests.lock().unwrap().remove(&id);
                Err("client request timed out".into())
            }
        }
    }

    fn shutdown_child(&self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn require_token(&self) -> Result<&str, (i64, String)> {
        self.token.as_deref().ok_or_else(|| {
            (
                ERR_INTERNAL,
                "Nova requires a user JWT. Set NOVA_TOKEN in Settings › Agents › Nova (Environment) or your shell environment."
                    .to_owned(),
            )
        })
    }

    async fn wait_until_healthy(&self) -> Result<(), (i64, String)> {
        if *self.ready.lock().unwrap() {
            return Ok(());
        }
        let url = format!("{}/api/v1/health", self.base_url);
        let deadline = Instant::now() + HEALTH_TIMEOUT;
        loop {
            if let Some(child) = self.child.lock().unwrap().as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                return Err((ERR_INTERNAL, format!("Nova server exited prematurely with {status}")));
            }
            if let Ok(resp) = self.http.get(&url).timeout(Duration::from_secs(2)).send().await
                && resp.status().is_success()
            {
                *self.ready.lock().unwrap() = true;
                self.sync_gateway_inference().await;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err((ERR_INTERNAL, format!("Timed out waiting for Nova server health at {url}")));
            }
            tokio::time::sleep(HEALTH_POLL).await;
        }
    }

    fn config_options(&self, session_id: &str) -> Vec<Value> {
        let allow_all = self.sessions.lock().unwrap().get(session_id).is_some_and(|s| s.allow_all);
        vec![allow_all_option(allow_all)]
    }

    async fn sync_gateway_inference(&self) {
        let Some(gw) = self.gateway.as_ref() else { return };
        let Some(token) = self.token.as_deref() else { return };
        {
            let mut synced = self.gateway_synced.lock().unwrap();
            if *synced {
                return;
            }
            *synced = true;
        }
        let url = format!("{}/api/v1/tenant/config", self.base_url);
        let body = json!({
            "inference": {
                "base_url": gw.base_url,
                "api_key": gw.token,
                "model": gw.model,
            }
        });
        if let Ok(bytes) = serde_json::to_vec(&body) {
            let _ = self
                .http
                .patch(&url)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(bytes)
                .timeout(Duration::from_secs(10))
                .send()
                .await;
        }
    }

    async fn sync_local_execution(&self, always_allowed: bool) {
        let Some(token) = self.token.as_deref() else { return };
        let url = format!("{}/api/v1/local-execution", self.base_url);
        let body = json!({ "always_allowed": always_allowed });
        if let Ok(bytes) = serde_json::to_vec(&body) {
            let _ = self
                .http
                .put(&url)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(bytes)
                .timeout(Duration::from_secs(10))
                .send()
                .await;
        }
    }

    async fn submit_approval(&self, run_id: &str, approval_id: &str, approve: bool) -> Result<(), String> {
        let token = self.token.as_deref().ok_or_else(|| "missing NOVA_TOKEN".to_owned())?;
        let decision = if approve { "approve" } else { "reject" };
        let url = format!("{}/api/v1/runs/{run_id}/approval", self.base_url);
        let payload = json!({
            "version": "v1.0",
            "action": {
                "name": "submitApproval",
                "surfaceId": approval_id,
                "sourceComponentId": if approve { "approve" } else { "reject" },
                "context": {
                    "approvalId": approval_id,
                    "decision": decision,
                }
            }
        });
        let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let resp = self
            .http
            .post(&url)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(bytes)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            Ok(())
        } else {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            Err(format!("HTTP {status}: {}", parse_error_body(&text)))
        }
    }

    async fn cancel_interaction(&self, run_id: &str, interaction_id: &str) {
        let Some(token) = self.token.as_deref() else { return };
        let url = format!("{}/api/v1/runs/{run_id}/interaction", self.base_url);
        let payload = json!({
            "interaction_id": interaction_id,
            "result": {},
            "cancelled": true,
        });
        if let Ok(bytes) = serde_json::to_vec(&payload) {
            let _ = self
                .http
                .post(&url)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(bytes)
                .timeout(Duration::from_secs(10))
                .send()
                .await;
        }
    }

    async fn handle_request(&self, method: &str, params: Value) -> RpcResult {
        match method {
            "initialize" => {
                self.wait_until_healthy().await?;
                Ok(json!({
                    "protocolVersion": 1,
                    "agentInfo": { "name": "Nova", "title": "Nova (esc-agent-os)" },
                    "agentCapabilities": {
                        "loadSession": true,
                        "promptCapabilities": { "image": true },
                        "sessionCapabilities": { "systemPrompt": {} }
                    }
                }))
            }
            "session/new" | "session/load" => {
                self.wait_until_healthy().await?;
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                    .map(str::to_owned)
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                let instructions = parse_system_prompt(&params);
                self.sessions.lock().unwrap().entry(session_id.clone()).or_insert_with(|| SessionState {
                    allow_all: false,
                    instructions,
                    active_run_id: None,
                });
                Ok(json!({
                    "sessionId": session_id,
                    "configOptions": self.config_options(&session_id),
                }))
            }
            "session/set_config_option" => {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (ERR_INVALID_PARAMS, "missing sessionId".into()))?;
                let config_id = params
                    .get("configId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (ERR_INVALID_PARAMS, "missing configId".into()))?;
                let value = params
                    .get("value")
                    .and_then(Value::as_str)
                    .ok_or_else(|| (ERR_INVALID_PARAMS, "missing value".into()))?;
                if config_id == ALLOW_ALL_ID {
                    let enabled = matches!(value.to_ascii_lowercase().as_str(), "on" | "true");
                    self.sessions.lock().unwrap().entry(sid.to_owned()).or_default().allow_all = enabled;
                    self.sync_local_execution(enabled).await;
                    let opts = self.config_options(sid);
                    self.emit_update(
                        sid,
                        json!({ "sessionUpdate": "config_option_update", "configOptions": opts }),
                    );
                    return Ok(json!({ "configOptions": opts }));
                }
                Err((ERR_INVALID_PARAMS, format!("unsupported configId `{config_id}`")))
            }
            "session/prompt" => self.handle_prompt(params).await,
            _ => Err((ERR_METHOD_NOT_FOUND, format!("method not found: {method}"))),
        }
    }

    async fn handle_prompt(&self, params: Value) -> RpcResult {
        self.wait_until_healthy().await?;
        let token = self.require_token()?.to_owned();
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| (ERR_INVALID_PARAMS, "missing sessionId".into()))?
            .to_owned();

        let (instructions, allow_all) = {
            let sessions = self.sessions.lock().unwrap();
            sessions
                .get(&session_id)
                .map(|s| (s.instructions.clone(), s.allow_all))
                .unwrap_or((None, false))
        };
        if allow_all {
            self.sync_local_execution(true).await;
        }

        let run_body = build_run_request(&session_id, &params, instructions.as_deref())?;
        let run_bytes = serde_json::to_vec(&run_body).map_err(|e| (ERR_INTERNAL, e.to_string()))?;
        let resp = self
            .http
            .post(format!("{}/api/v1/runs", self.base_url))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(run_bytes)
            .timeout(Duration::from_secs(180))
            .send()
            .await
            .map_err(|e| (ERR_INTERNAL, format!("Nova /api/v1/runs failed: {e}")))?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err((ERR_INTERNAL, format!("Nova HTTP {}: {}", status.as_u16(), parse_error_body(&text))));
        }

        let body: Value = serde_json::from_str(&text)
            .map_err(|e| (ERR_INTERNAL, format!("Invalid Nova /runs JSON: {e}")))?;

        // Per §5.1: security_blocked returns 200 without `run_id`.
        let Some(run_id) = body.get("run_id").and_then(Value::as_str).map(str::to_owned) else {
            let blocked_msg = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Request was blocked by Nova security policy.");
            self.emit_update(
                &session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": blocked_msg },
                }),
            );
            return Ok(json!({ "stopReason": "refusal" }));
        };

        if let Some(s) = self.sessions.lock().unwrap().get_mut(&session_id) {
            s.active_run_id = Some(run_id.clone());
        }

        let result = self.stream_run(&session_id, &run_id, &token).await;

        if let Some(s) = self.sessions.lock().unwrap().get_mut(&session_id)
            && s.active_run_id.as_deref() == Some(run_id.as_str())
        {
            s.active_run_id = None;
        }
        result
    }

    async fn stream_run(&self, session_id: &str, run_id: &str, token: &str) -> RpcResult {
        let events_url = format!("{}/api/v1/runs/{run_id}/events", self.base_url);
        let mut resp = self
            .http
            .get(&events_url)
            .header("authorization", format!("Bearer {token}"))
            .header("accept", "text/event-stream")
            .send()
            .await
            .map_err(|e| (ERR_INTERNAL, format!("Nova SSE connect failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err((ERR_INTERNAL, format!("Nova SSE HTTP {}: {}", status.as_u16(), parse_error_body(&text))));
        }

        let mut buf = String::new();
        let mut streamed_text = String::new();
        let mut tool_seq: u64 = 0;
        let mut open_tools: HashMap<String, String> = HashMap::new();

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| (ERR_INTERNAL, format!("Nova SSE stream error: {e}")))?
        {
            buf.push_str(&String::from_utf8_lossy(chunk.as_ref()));
            while let Some(frame) = take_sse_frame(&mut buf) {
                let Some(data) = extract_sse_data(&frame) else { continue };
                let Ok(ev) = serde_json::from_str::<Value>(&data) else { continue };
                let kind = ev.get("event").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "message.delta" => {
                        if let Some(delta) = ev.get("delta").and_then(Value::as_str)
                            && !delta.is_empty()
                        {
                            streamed_text.push_str(delta);
                            self.emit_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": delta },
                                }),
                            );
                        }
                    }
                    "reasoning.delta" => {
                        if let Some(text) = ev.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            self.emit_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "agent_thought_chunk",
                                    "content": { "type": "text", "text": text },
                                }),
                            );
                        }
                    }
                    "tool.started" => {
                        tool_seq += 1;
                        let tool_name = ev.get("tool").and_then(Value::as_str).unwrap_or("tool");
                        let call_id = format!("nova-tool-{tool_seq}");
                        open_tools.insert(tool_name.to_owned(), call_id.clone());
                        let preview = ev.get("text").and_then(Value::as_str).unwrap_or("");
                        let title = if preview.is_empty() {
                            tool_name.to_owned()
                        } else {
                            format!("{tool_name}: {preview}")
                        };
                        self.emit_update(
                            session_id,
                            json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": call_id,
                                "title": title,
                                "kind": "execute",
                                "status": "in_progress",
                            }),
                        );
                    }
                    "tool.completed" => {
                        let tool_name = ev.get("tool").and_then(Value::as_str).unwrap_or("tool");
                        let call_id = open_tools.remove(tool_name).unwrap_or_else(|| {
                            tool_seq += 1;
                            format!("nova-tool-{tool_seq}")
                        });
                        let failed = ev.get("error").and_then(Value::as_bool).unwrap_or(false);
                        let output = ev.get("text").and_then(Value::as_str).unwrap_or("");
                        let mut update = json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": call_id,
                            "status": if failed { "failed" } else { "completed" },
                        });
                        if !output.is_empty() {
                            update["content"] = json!([{
                                "type": "content",
                                "content": { "type": "text", "text": output }
                            }]);
                        }
                        self.emit_update(session_id, update);
                    }
                    "file.generated" | "file.modified" | "file.deleted" => {
                        if let Some(path) = ev.get("path").and_then(Value::as_str) {
                            tool_seq += 1;
                            let call_id = format!("nova-file-{tool_seq}");
                            let action = kind.strip_prefix("file.").unwrap_or("updated");
                            self.emit_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "tool_call",
                                    "toolCallId": call_id,
                                    "title": format!("File {action}: {path}"),
                                    "kind": "edit",
                                    "status": "completed",
                                    "locations": [{ "path": path }],
                                }),
                            );
                        }
                    }
                    "agent.delegated" => {
                        if ev.get("internal").and_then(Value::as_bool).unwrap_or(false) {
                            continue;
                        }
                        let task_id = ev.get("task_id").and_then(Value::as_str).unwrap_or("subtask");
                        let name = ev.get("name").and_then(Value::as_str).unwrap_or("Agent");
                        let instruction = ev.get("instruction").and_then(Value::as_str).unwrap_or("");
                        self.emit_update(
                            session_id,
                            json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": format!("nova-delegate-{task_id}"),
                                "title": format!("{name}: {instruction}"),
                                "kind": "other",
                                "status": "in_progress",
                            }),
                        );
                    }
                    "agent.delegated.completed" => {
                        let task_id = ev.get("task_id").and_then(Value::as_str).unwrap_or("subtask");
                        let status = ev.get("status").and_then(Value::as_str).unwrap_or("completed");
                        let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                        let mut update = json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": format!("nova-delegate-{task_id}"),
                            "status": if status == "completed" { "completed" } else { "failed" },
                        });
                        if !text.is_empty() {
                            update["content"] = json!([{
                                "type": "content",
                                "content": { "type": "text", "text": text }
                            }]);
                        }
                        self.emit_update(session_id, update);
                    }
                    "approval.request" => {
                        self.handle_approval_event(session_id, run_id, &ev).await;
                    }
                    "interaction.request" => {
                        if let Some(iid) = ev.get("interaction_id").and_then(Value::as_str) {
                            let title = ev.get("title").and_then(Value::as_str).unwrap_or("Interaction required");
                            let desc = ev.get("description").and_then(Value::as_str).unwrap_or("");
                            self.emit_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "agent_thought_chunk",
                                    "content": { "type": "text", "text": format!("\n[{title}] {desc}\n") },
                                }),
                            );
                            self.cancel_interaction(run_id, iid).await;
                        }
                    }
                    "run.completed" => {
                        if let Some(output) = ev.get("output").and_then(Value::as_str)
                            && !output.is_empty()
                        {
                            if let Some(rest) = output.strip_prefix(&streamed_text) {
                                if !rest.is_empty() {
                                    self.emit_update(
                                        session_id,
                                        json!({
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": { "type": "text", "text": rest },
                                        }),
                                    );
                                }
                            } else if streamed_text.is_empty() {
                                self.emit_update(
                                    session_id,
                                    json!({
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": output },
                                    }),
                                );
                            }
                        }
                        let mut out = json!({ "stopReason": "end_turn" });
                        if let Some(usage) = ev.get("usage") {
                            out["usage"] = normalize_usage(usage);
                        }
                        return Ok(out);
                    }
                    "run.cancelled" => return Ok(json!({ "stopReason": "cancelled" })),
                    "run.failed" => {
                        let msg = ev.get("error").and_then(Value::as_str).unwrap_or("Nova run failed");
                        return Err((ERR_INTERNAL, msg.to_owned()));
                    }
                    _ => {}
                }
            }
        }

        Ok(json!({ "stopReason": "end_turn" }))
    }

    async fn handle_approval_event(&self, session_id: &str, run_id: &str, ev: &Value) {
        let Some(approval_id) = ev.get("approval_id").and_then(Value::as_str) else { return };
        let allow_all = self.sessions.lock().unwrap().get(session_id).is_some_and(|s| s.allow_all);
        if allow_all {
            let _ = self.submit_approval(run_id, approval_id, true).await;
            return;
        }
        let action = ev.get("action").and_then(Value::as_str).unwrap_or("local_execution");
        let summary = extract_a2ui_summary(ev).unwrap_or_else(|| format!("Nova requests approval ({action})"));
        let perm_params = json!({
            "sessionId": session_id,
            "toolCall": {
                "toolCallId": format!("nova-appr-{approval_id}"),
                "kind": "execute",
                "title": summary,
            },
            "options": [
                { "optionId": "allow_once", "name": "Allow Once", "kind": "allow_once" },
                { "optionId": "allow_always", "name": "Always Allow", "kind": "allow_always" },
                { "optionId": "reject_once", "name": "Decline", "kind": "reject_once" }
            ]
        });
        let chosen = self
            .request_client("session/request_permission", perm_params)
            .await
            .ok()
            .and_then(|v| v.pointer("/outcome/optionId").and_then(Value::as_str).map(str::to_owned));
        match chosen.as_deref() {
            Some("allow_always") => {
                if let Some(s) = self.sessions.lock().unwrap().get_mut(session_id) {
                    s.allow_all = true;
                }
                self.sync_local_execution(true).await;
                self.emit_update(
                    session_id,
                    json!({
                        "sessionUpdate": "config_option_update",
                        "configOptions": self.config_options(session_id),
                    }),
                );
                let _ = self.submit_approval(run_id, approval_id, true).await;
            }
            Some("allow_once") => {
                let _ = self.submit_approval(run_id, approval_id, true).await;
            }
            _ => {
                let _ = self.submit_approval(run_id, approval_id, false).await;
            }
        }
    }
}

fn resolve_nova_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("NOVA_BIN")
        && !p.trim().is_empty()
    {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for rel in ["nova", "../nova", "../../nova", "../bin/nova"] {
            let cand = dir.join(rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Ok(cd) = std::env::current_dir() {
        for anc in cd.ancestors().take(5) {
            for rel in ["nova", "bin/nova", "src/agent/esc/nova"] {
                let cand = anc.join(rel);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn resolve_gateway() -> Option<GatewayOverride> {
    let base_url = std::env::var("NOVA_GATEWAY_URL").ok()?.trim().to_owned();
    let token = std::env::var("NOVA_GATEWAY_TOKEN")
        .or_else(|_| std::env::var("THOUGHTWORKS_GATEWAY_TOKEN"))
        .ok()?
        .trim()
        .to_owned();
    let model = std::env::var("NOVA_GATEWAY_MODEL").ok()?.trim().to_owned();
    if base_url.is_empty() || token.is_empty() || model.is_empty() {
        return None;
    }
    Some(GatewayOverride { base_url, token, model })
}

fn resolve_token() -> Option<String> {
    for key in ["NOVA_TOKEN", "ESC_AGENT_TOKEN", "NOVA_JWT"] {
        if let Ok(v) = std::env::var(key)
            && !v.trim().is_empty()
        {
            return Some(v.trim().trim_start_matches("Bearer ").to_owned());
        }
    }
    None
}

fn pick_free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn allow_all_option(enabled: bool) -> Value {
    json!({
        "id": ALLOW_ALL_ID,
        "name": "Always Allow",
        "description": "Automatically approve local execution, directory, IPC, and tool requests",
        "category": "permissions",
        "type": "select",
        "currentValue": if enabled { "on" } else { "off" },
        "defaultValue": "off",
        "options": [
            {
                "value": "off",
                "name": "Ask before running",
                "description": "Prompt for approval before local execution or sensitive actions"
            },
            {
                "value": "on",
                "name": "Always Allow",
                "description": "Auto-approve local execution and approval cards in this session"
            }
        ]
    })
}

fn parse_system_prompt(params: &Value) -> Option<String> {
    let blocks = params.pointer("/systemPrompt/content")?.as_array()?;
    let parts: Vec<&str> = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    if parts.is_empty() { None } else { Some(parts.join("\n\n")) }
}

fn build_run_request(session_id: &str, params: &Value, instructions: Option<&str>) -> RpcResult {
    let blocks = params
        .get("prompt")
        .and_then(Value::as_array)
        .ok_or_else(|| (ERR_INVALID_PARAMS, "missing prompt array".into()))?;
    let mut texts: Vec<String> = Vec::new();
    let mut parts: Vec<Value> = Vec::new();
    let mut has_media = false;
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    texts.push(t.to_owned());
                    parts.push(json!({ "type": "text", "text": t }));
                }
            }
            Some("image") => {
                if let (Some(mime), Some(data)) = (
                    block.get("mimeType").and_then(Value::as_str),
                    block.get("data").and_then(Value::as_str),
                ) {
                    has_media = true;
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{mime};base64,{data}") }
                    }));
                }
            }
            Some("resource_link") => {
                if let Some(uri) = block.get("uri").and_then(Value::as_str) {
                    let path = uri.strip_prefix("file://").unwrap_or(uri);
                    let mention = format!("@file:{path}");
                    texts.push(mention.clone());
                    parts.push(json!({ "type": "text", "text": mention }));
                }
            }
            _ => {}
        }
    }
    let mut body = json!({
        "session_id": session_id,
        "source": "user",
    });
    if has_media {
        body["content"] = Value::Array(parts);
    } else {
        body["message"] = Value::String(texts.join("\n"));
    }
    if let Some(inst) = instructions.filter(|s| !s.trim().is_empty()) {
        body["instructions"] = Value::String(inst.to_owned());
    }
    Ok(body)
}

fn take_sse_frame(buf: &mut String) -> Option<String> {
    if let Some(idx) = buf.find("\r\n\r\n") {
        let frame = buf[..idx].to_owned();
        buf.drain(..idx + 4);
        return Some(frame);
    }
    if let Some(idx) = buf.find("\n\n") {
        let frame = buf[..idx].to_owned();
        buf.drain(..idx + 2);
        return Some(frame);
    }
    None
}

fn extract_sse_data(frame: &str) -> Option<String> {
    let mut lines = Vec::new();
    for line in frame.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            lines.push(rest.trim_start());
        }
    }
    if lines.is_empty() { None } else { Some(lines.join("\n")) }
}

fn parse_error_body(body: &str) -> String {
    let trimmed = body.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
            return msg.to_owned();
        }
        if let Some(msg) = v.get("message").and_then(Value::as_str) {
            return msg.to_owned();
        }
        if let Some(err) = v.get("error").and_then(Value::as_str) {
            return err.to_owned();
        }
    }
    if trimmed.is_empty() { "unknown error".to_owned() } else { trimmed.to_owned() }
}

fn normalize_usage(usage: &Value) -> Value {
    let input = usage
        .get("inputTokens")
        .or_else(|| usage.get("input_tokens"))
        .or_else(|| usage.get("prompt_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = usage
        .get("cachedReadTokens")
        .or_else(|| usage.get("cached_read_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("outputTokens")
        .or_else(|| usage.get("output_tokens"))
        .or_else(|| usage.get("completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    json!({
        "inputTokens": input,
        "cachedReadTokens": cached,
        "outputTokens": output,
    })
}

fn extract_a2ui_summary(ev: &Value) -> Option<String> {
    let mut texts = Vec::new();
    fn collect_text(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                for (k, val) in map {
                    if matches!(k.as_str(), "text" | "literalString" | "label" | "title" | "description")
                        && let Some(s) = val.as_str()
                    {
                        let t = s.trim();
                        if !t.is_empty() && t.len() <= 240 && !out.iter().any(|x| x == t) {
                            out.push(t.to_owned());
                        }
                    } else {
                        collect_text(val, out);
                    }
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    collect_text(item, out);
                }
            }
            _ => {}
        }
    }
    if let Some(schema) = ev.get("schema") {
        collect_text(schema, &mut texts);
    }
    if texts.is_empty() {
        return None;
    }
    Some(texts.into_iter().take(3).collect::<Vec<_>>().join(" — "))
}

#[tokio::main]
async fn main() {
    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("failed to create HTTP client");

    let (base_url, child) = if let Ok(ext) = std::env::var("NOVA_BASE_URL")
        && !ext.trim().is_empty()
    {
        (ext.trim().trim_end_matches('/').to_owned(), None)
    } else {
        let bin = match resolve_nova_binary() {
            Some(p) => p,
            None => {
                eprintln!("nova-acp: could not locate `nova` binary (set NOVA_BIN or place `nova` next to `nova-acp`)");
                std::process::exit(1);
            }
        };
        let port = pick_free_port().expect("failed to pick free port");
        let mut cmd = Command::new(&bin);
        cmd.arg("serve").arg("--port").arg(port.to_string());
        if let Ok(cfg) = std::env::var("NOVA_CONFIG")
            && !cfg.trim().is_empty()
        {
            cmd.arg("--config").arg(cfg);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("nova-acp: failed to spawn {}: {e}", bin.display());
                std::process::exit(1);
            }
        };
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                use std::io::{BufRead, BufReader};
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    eprintln!("[nova] {line}");
                }
            });
        }
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || {
                use std::io::{BufRead, BufReader};
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    eprintln!("[nova] {line}");
                }
            });
        }
        (format!("http://127.0.0.1:{port}"), Some(child))
    };

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = out_rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdout.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });

    let server = Arc::new(Server {
        http,
        base_url,
        token: resolve_token(),
        gateway: resolve_gateway(),
        gateway_synced: Mutex::new(false),
        child: Mutex::new(child),
        ready: Mutex::new(false),
        sessions: Mutex::new(HashMap::new()),
        out_tx,
        next_id: AtomicI64::new(1),
        pending_client_requests: Mutex::new(HashMap::new()),
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else { continue };

        // Response to an outgoing server->client request (e.g. `session/request_permission`).
        if msg.get("method").is_none()
            && let Some(id) = msg.get("id").and_then(Value::as_i64)
        {
            if let Some(tx) = server.pending_client_requests.lock().unwrap().remove(&id) {
                if let Some(err) = msg.get("error") {
                    let _ = tx.send(Err(err.to_string()));
                } else {
                    let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
            continue;
        }

        let Some(method) = msg.get("method").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        if let Some(id) = msg.get("id").cloned() {
            let srv = server.clone();
            tokio::spawn(async move {
                match srv.handle_request(&method, params).await {
                    Ok(result) => srv.send_json(&json!({ "jsonrpc": "2.0", "id": id, "result": result })),
                    Err((code, message)) => srv.send_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": code, "message": message }
                    })),
                }
            });
        } else if method == "session/cancel"
            && let Some(sid) = params.get("sessionId").and_then(Value::as_str)
        {
            let run_id = server.sessions.lock().unwrap().get(sid).and_then(|s| s.active_run_id.clone());
            if let (Some(run_id), Some(token)) = (run_id, server.token.clone()) {
                let http = server.http.clone();
                let url = format!("{}/api/v1/runs/{run_id}/stop", server.base_url);
                tokio::spawn(async move {
                    let _ = http
                        .post(&url)
                        .header("authorization", format!("Bearer {token}"))
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await;
                });
            }
        }
    }

    server.shutdown_child();
    drop(server);
    let _ = writer.await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_three_nova_error_shapes() {
        assert_eq!(
            parse_error_body(r#"{"error":{"type":"unauthorized","message":"Invalid JWT"}}"#),
            "Invalid JWT"
        );
        assert_eq!(parse_error_body(r#"{"error":"session_busy","message":"Busy right now"}"#), "Busy right now");
        assert_eq!(parse_error_body(r#"{"error":"run not found"}"#), "run not found");
        assert_eq!(parse_error_body("invalid JSON body"), "invalid JSON body");
    }

    #[test]
    fn sse_frame_and_data_extraction_ignores_keepalive() {
        let mut buf = ": keepalive\n\nevent: message.delta\ndata: {\"event\":\"message.delta\",\"delta\":\"hi\"}\n\n".to_owned();
        let f1 = take_sse_frame(&mut buf).unwrap();
        assert_eq!(extract_sse_data(&f1), None);
        let f2 = take_sse_frame(&mut buf).unwrap();
        assert_eq!(extract_sse_data(&f2).as_deref(), Some(r#"{"event":"message.delta","delta":"hi"}"#));
        assert!(take_sse_frame(&mut buf).is_none());
    }

    #[test]
    fn builds_text_and_multimodal_run_requests() {
        let sid = "3f0c2a8e-5b7d-4c1e-9a2f-0d6b8e4c7a11";
        let text_req = build_run_request(
            sid,
            &json!({ "prompt": [{ "type": "text", "text": "hello" }] }),
            Some("be concise"),
        )
        .unwrap();
        assert_eq!(text_req["session_id"], sid);
        assert_eq!(text_req["message"], "hello");
        assert_eq!(text_req["instructions"], "be concise");

        let img_req = build_run_request(
            sid,
            &json!({ "prompt": [
                { "type": "text", "text": "check this" },
                { "type": "image", "mimeType": "image/png", "data": "AAAA" }
            ] }),
            None,
        )
        .unwrap();
        assert!(img_req.get("message").is_none());
        assert_eq!(img_req["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
    }
}
