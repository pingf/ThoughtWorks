//! Native driver for the locally installed Antigravity CLI (`agy`).
//!
//! Spawns `agy acp --stdio` behind an in-process ACP shim so ThoughtWorks:
//! - uses the user's locally installed `agy` binary directly (no marketplace download);
//! - exposes all Antigravity models, per-model `thought_level`s and execution modes natively;
//! - fetches live 5-hour and weekly quota buckets via `agy --print "/usage" --output-format json`
//!   and emits them as [`crate::LIMITS_UPDATE`] events;
//! - supports in-IDE login (`authenticate`), logout (`logout`), and account/tier status checks.

pub(crate) mod quota;
#[cfg(test)]
mod tests;

use crate::model::{AgentAuthMethod, AgentAuthStatus, AgentLimit};
use crate::native::Shim;
use crate::provider::ProviderSpec;
use ide_core::{IdeError, IdeResult};
use ide_jsonrpc::{Framing, Handler, NoopHandler, Peer, RpcError, codes};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const AUTH_OP_TIMEOUT: Duration = Duration::from_secs(180);
const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
const ALLOW_ALL_ID: &str = "allow_all";

/// Dynamically resolves the provider's latest raw env (e.g. updated `THOUGHTWORKS_AGENT_PROXY`)
/// for on-demand child spawns such as quota refresh.
pub(crate) type LiveEnvFn = Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

/// Connects to the local `agy` binary through [`AntigravityShim`].
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn connect(
    spec: &ProviderSpec,
    cwd: &Path,
    client: Arc<dyn Handler>,
    on_stderr: Box<dyn Fn(String) + Send + Sync>,
) -> std::io::Result<Peer> {
    connect_with_env(spec, cwd, client, on_stderr, None)
}

/// Connects to the local `agy` binary through [`AntigravityShim`], optionally reading the
/// provider's latest raw `env` on each background quota refresh so per-agent proxy edits take
/// effect without restarting the session.
pub(crate) fn connect_with_env(
    spec: &ProviderSpec,
    cwd: &Path,
    client: Arc<dyn Handler>,
    on_stderr: Box<dyn Fn(String) + Send + Sync>,
    live_env: Option<LiveEnvFn>,
) -> std::io::Result<Peer> {
    let runtime = tokio::runtime::Handle::current();
    let shim = Arc::new(AntigravityShim {
        runtime: runtime.clone(),
        program: spec.command.clone(),
        env: spec.env.clone(),
        live_env,
        cwd: cwd.to_path_buf(),
        child: OnceLock::new(),
        client: OnceLock::new(),
        allow_all: Mutex::new(HashMap::new()),
        last_config_options: Mutex::new(HashMap::new()),
        active_session_id: Mutex::new(None),
    });
    let bridge = Arc::new(ChildBridge { shim: shim.clone() });
    let mut spawn_env = spec.env.clone();
    crate::apply_agent_proxy_env(&mut spawn_env);
    let stderr_shim = shim.clone();
    let wrapped_stderr: Box<dyn Fn(String) + Send + Sync> = Box::new(move |line| {
        if let Some(update) = parse_retry_from_stderr(&line)
            && let Some(sid) = stderr_shim.active_session_id.lock().clone()
            && let Some(client) = stderr_shim.client.get()
        {
            let _ = client.notify("session/update", json!({ "sessionId": sid, "update": update }));
        }
        on_stderr(line);
    });
    let child = Peer::spawn_framed(
        &spec.command,
        &spec.args,
        cwd,
        &spawn_env,
        bridge,
        wrapped_stderr,
        Framing::Lines,
    )?;
    let _ = shim.child.set(child.clone());
    let peer = crate::native::serve(shim.clone(), client);
    let watcher = shim.clone();
    runtime.spawn(async move {
        child.closed().await;
        if let Some(c) = watcher.client.get() {
            c.kill();
        }
    });
    Ok(peer)
}

/// Checks Antigravity's authentication status, subscription tier, auth methods, CLI version, and quota.
pub(crate) async fn auth_status(spec: &ProviderSpec, cwd: &Path) -> IdeResult<AgentAuthStatus> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = {
        let s = spec.clone();
        let c = cwd.clone();
        tokio::task::spawn_blocking(move || s.resolve_for_launch(&c))
            .await
            .map_err(|e| IdeError::internal(e.to_string()))?
    };

    let (peer, _guard) = spawn_probe_peer(&resolved, &cwd)?;
    let init: Value = tokio::time::timeout(
        STATUS_TIMEOUT,
        peer.request("initialize", crate::acp::initialize_params(&crate::client_info()), None),
    )
    .await
    .map_err(|_| IdeError::internal("Timed out connecting to Antigravity CLI"))?
    .map_err(rpc_to_ide)?;

    let methods = parse_auth_methods(&init);
    let can_logout = init.pointer("/agentCapabilities/auth/logout").is_some();
    let version = init.pointer("/agentInfo/version").and_then(Value::as_str).map(str::to_owned);

    let cwd_s = cwd.to_string_lossy().into_owned();
    let session_res = tokio::time::timeout(
        STATUS_TIMEOUT,
        peer.request::<_, Value>("session/new", json!({ "cwd": cwd_s, "mcpServers": [] }), None),
    )
    .await
    .map_err(|_| IdeError::internal("Timed out checking Antigravity session status"))?;

    let (authenticated, tier) = match session_res {
        Ok(res) => {
            if let Some(sid) = res.get("sessionId").and_then(Value::as_str) {
                let _ = peer.request::<_, Value>("session/close", json!({ "sessionId": sid }), None).await;
            }
            let tier = res
                .pointer("/_meta/antigravity/tier/name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            (true, tier)
        }
        Err(RpcError::Server { code, ref message, .. }) if crate::acp::auth_required(code, message) => (false, None),
        Err(e) => return Err(rpc_to_ide(e)),
    };

    // Return cached quota immediately without blocking auth_status on `agy --print /usage`.
    // Callers can kick off `refresh_quota_auto` asynchronously in the background.
    let limits = if authenticated {
        quota::cached_limits(&resolved.command, &resolved.env)
    } else {
        Vec::new()
    };

    Ok(AgentAuthStatus {
        provider: resolved.id,
        authenticated,
        tier,
        account: None,
        version,
        can_logout,
        methods,
        limits,
    })
}

/// Runs Antigravity's ACP `authenticate` flow (e.g. Google OAuth browser sign-in) from inside the IDE.
pub(crate) async fn authenticate(spec: &ProviderSpec, cwd: &Path, method_id: &str) -> IdeResult<AgentAuthStatus> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = {
        let s = spec.clone();
        let c = cwd.clone();
        tokio::task::spawn_blocking(move || s.resolve_for_launch(&c))
            .await
            .map_err(|e| IdeError::internal(e.to_string()))?
    };

    let (peer, _guard) = spawn_probe_peer(&resolved, &cwd)?;
    let _init: Value = tokio::time::timeout(
        STATUS_TIMEOUT,
        peer.request("initialize", crate::acp::initialize_params(&crate::client_info()), None),
    )
    .await
    .map_err(|_| IdeError::internal("Timed out connecting to Antigravity CLI"))?
    .map_err(rpc_to_ide)?;

    tokio::time::timeout(
        AUTH_OP_TIMEOUT,
        peer.request::<_, Value>("authenticate", json!({ "methodId": method_id }), None),
    )
    .await
    .map_err(|_| IdeError::internal("Timed out waiting for Antigravity sign-in to complete"))?
    .map_err(rpc_to_ide)?;

    drop(_guard);
    quota::reset_cache();
    auth_status(&resolved, &cwd).await
}

/// Signs out of Antigravity via ACP `logout`.
pub(crate) async fn logout(spec: &ProviderSpec, cwd: &Path) -> IdeResult<()> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = {
        let s = spec.clone();
        let c = cwd.clone();
        tokio::task::spawn_blocking(move || s.resolve_for_launch(&c))
            .await
            .map_err(|e| IdeError::internal(e.to_string()))?
    };

    let (peer, _guard) = spawn_probe_peer(&resolved, &cwd)?;
    let _init: Value = tokio::time::timeout(
        STATUS_TIMEOUT,
        peer.request("initialize", crate::acp::initialize_params(&crate::client_info()), None),
    )
    .await
    .map_err(|_| IdeError::internal("Timed out connecting to Antigravity CLI"))?
    .map_err(rpc_to_ide)?;

    tokio::time::timeout(STATUS_TIMEOUT, peer.request::<_, Value>("logout", json!({}), None))
        .await
        .map_err(|_| IdeError::internal("Timed out signing out of Antigravity"))?
        .map_err(rpc_to_ide)?;
    quota::reset_cache();
    Ok(())
}

/// Fetches the user's current Antigravity quota buckets directly (explicit manual refresh,
/// bypassing cache TTL and failure cooldowns).
pub(crate) async fn refresh_quota(spec: &ProviderSpec, cwd: &Path) -> IdeResult<Vec<AgentLimit>> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = {
        let s = spec.clone();
        let c = cwd.clone();
        tokio::task::spawn_blocking(move || s.resolve_for_launch(&c))
            .await
            .map_err(|e| IdeError::internal(e.to_string()))?
    };
    quota::fetch_quota_manual(&resolved.command, &resolved.env, &cwd)
        .await
        .map_err(IdeError::internal)
}

/// Background automatic quota refresh: respects cache TTL, in-flight dedup, and circuit-breaker
/// cooldowns so blocked networks do not repeatedly spawn `agy --print /usage`.
pub(crate) async fn refresh_quota_auto(spec: &ProviderSpec, cwd: &Path) -> Option<Vec<AgentLimit>> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = {
        let s = spec.clone();
        let c = cwd.clone();
        tokio::task::spawn_blocking(move || s.resolve_for_launch(&c)).await.ok()?
    };
    match quota::fetch_quota_auto(&resolved.command, &resolved.env, &cwd).await {
        quota::AutoQuotaOutcome::Limits(limits) => Some(limits),
        quota::AutoQuotaOutcome::Skipped => None,
        quota::AutoQuotaOutcome::Failed(e) => {
            tracing::warn!(error = %e, "Antigravity background quota fetch failed");
            None
        }
    }
}

fn spawn_probe_peer(spec: &ProviderSpec, cwd: &Path) -> IdeResult<(Peer, crate::catalogs::KillPeer)> {
    let mut env = spec.env.clone();
    crate::apply_agent_proxy_env(&mut env);
    let peer = Peer::spawn_framed(
        &spec.command,
        &spec.args,
        cwd,
        &env,
        Arc::new(NoopHandler),
        Box::new(|_| {}),
        Framing::Lines,
    )?;
    let guard = crate::catalogs::KillPeer(peer.clone());
    Ok((peer, guard))
}

fn parse_auth_methods(init: &Value) -> Vec<AgentAuthMethod> {
    init.get("authMethods")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m.get("id").or_else(|| m.get("methodId")).and_then(Value::as_str)?.to_owned();
            let name = m.get("name").and_then(Value::as_str).unwrap_or(&id).to_owned();
            let description = m.get("description").and_then(Value::as_str).map(str::to_owned);
            Some(AgentAuthMethod { id, name, description })
        })
        .collect()
}

fn rpc_to_ide(e: RpcError) -> IdeError {
    match e {
        RpcError::Server { message, .. } => IdeError::internal(message),
        other => IdeError::internal(other.to_string()),
    }
}

fn rpc_to_tuple(e: RpcError) -> (i64, String, Option<Value>) {
    match e {
        RpcError::Server { code, message, data } => (code, message, data),
        other => (codes::INTERNAL_ERROR, other.to_string(), None),
    }
}

struct AntigravityShim {
    runtime: tokio::runtime::Handle,
    program: String,
    env: Vec<(String, String)>,
    live_env: Option<LiveEnvFn>,
    cwd: PathBuf,
    child: OnceLock<Peer>,
    client: OnceLock<Peer>,
    /// Per-session "Always Allow" (`allow_all`) toggle state.
    allow_all: Mutex<HashMap<String, bool>>,
    /// Last configOptions array seen from `agy` per session (without the synthetic `allow_all` entry).
    last_config_options: Mutex<HashMap<String, Vec<Value>>>,
    /// Most recent active session id so stderr API retry notices can be routed to its timeline.
    active_session_id: Mutex<Option<String>>,
}

impl AntigravityShim {
    fn current_env(&self) -> Vec<(String, String)> {
        self.live_env.as_ref().map(|lookup| lookup()).unwrap_or_else(|| self.env.clone())
    }
    fn child(&self) -> Result<&Peer, (i64, String, Option<Value>)> {
        self.child
            .get()
            .ok_or_else(|| (codes::INTERNAL_ERROR, "Antigravity process not attached".to_owned(), None))
    }

    fn is_allow_all(&self, session_id: &str) -> bool {
        self.allow_all.lock().get(session_id).copied().unwrap_or(false)
    }

    fn set_allow_all(&self, session_id: &str, enabled: bool) -> Vec<Value> {
        self.allow_all.lock().insert(session_id.to_owned(), enabled);
        let mut opts = self.last_config_options.lock().get(session_id).cloned().unwrap_or_default();
        inject_allow_all_option(&mut opts, enabled);
        opts
    }

    fn decorate_config_options(&self, session_id: &str, options: &mut Vec<Value>) {
        // Remember upstream options (excluding our synthetic entry) so toggling `allow_all`
        // can return the complete, up-to-date `configOptions` list immediately.
        let upstream: Vec<Value> = options
            .iter()
            .filter(|o| o.get("id").and_then(Value::as_str) != Some(ALLOW_ALL_ID))
            .cloned()
            .collect();
        self.last_config_options.lock().insert(session_id.to_owned(), upstream);
        inject_allow_all_option(options, self.is_allow_all(session_id));
    }

    fn spawn_quota_refresh(&self, session_id: String) {
        let program = self.program.clone();
        let env = self.current_env();
        let cwd = self.cwd.clone();
        let client = self.client.get().cloned();
        self.runtime.spawn(async move {
            match quota::fetch_quota_auto(&program, &env, &cwd).await {
                quota::AutoQuotaOutcome::Limits(limits) if !limits.is_empty() => {
                    if let Some(client) = client {
                        let _ = client.notify(
                            "session/update",
                            json!({
                                "sessionId": session_id,
                                "update": quota::limits_update_value(&limits),
                            }),
                        );
                    }
                }
                quota::AutoQuotaOutcome::Limits(_) => {
                    tracing::debug!("Antigravity quota fetch returned no buckets");
                }
                quota::AutoQuotaOutcome::Skipped => {}
                quota::AutoQuotaOutcome::Failed(e) => {
                    tracing::warn!(error = %e, "Antigravity quota fetch failed");
                }
            }
        });
    }
}

impl Shim for AntigravityShim {
    fn attach(&self, client: Peer) {
        let _ = self.client.set(client.clone());
        let child = self.child.get().cloned();
        self.runtime.spawn(async move {
            client.closed().await;
            if let Some(c) = child {
                c.kill();
            }
        });
    }
}

impl Handler for AntigravityShim {
    fn on_notification(&self, method: &str, params: Value) {
        if let Some(child) = self.child.get() {
            let _ = child.notify(method, params);
        }
    }

    fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        self.on_request_with_data(method, params).map_err(|(code, message, _)| (code, message))
    }

    fn on_request_with_data(&self, method: &str, params: Value) -> Result<Value, (i64, String, Option<Value>)> {
        if method == "session/set_config_option"
            && params.get("configId").and_then(Value::as_str) == Some(ALLOW_ALL_ID)
        {
            let sid = params.get("sessionId").and_then(Value::as_str).unwrap_or_default();
            let val = params.get("value").and_then(Value::as_str).unwrap_or("off");
            let enabled = val.eq_ignore_ascii_case("on") || val.eq_ignore_ascii_case("true");
            let opts = self.set_allow_all(sid, enabled);
            return Ok(json!({ "configOptions": opts }));
        }

        if method == "session/prompt"
            && let Some(sid) = params.get("sessionId").and_then(Value::as_str).map(str::to_owned)
        {
            *self.active_session_id.lock() = Some(sid);
        }

        let child = self.child()?.clone();
        let mut result: Value =
            self.runtime.block_on(child.request(method, params.clone(), None)).map_err(rpc_to_tuple)?;

        if method == "initialize" {
            enhance_initialize_capabilities(&mut result);
        } else if matches!(method, "session/new" | "session/load" | "session/resume" | "session/set_config_option") {
            let sid = result
                .get("sessionId")
                .and_then(Value::as_str)
                .or_else(|| params.get("sessionId").and_then(Value::as_str))
                .map(str::to_owned);
            if let Some(ref sid) = sid {
                *self.active_session_id.lock() = Some(sid.clone());
                if let Some(opts) = result.get_mut("configOptions").and_then(Value::as_array_mut) {
                    self.decorate_config_options(sid, opts);
                }
                if method != "session/set_config_option" {
                    self.spawn_quota_refresh(sid.clone());
                }
            }
        } else if method == "session/close" {
            if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                self.allow_all.lock().remove(sid);
                self.last_config_options.lock().remove(sid);
                let mut active = self.active_session_id.lock();
                if active.as_deref() == Some(sid) {
                    *active = None;
                }
            }
        } else if method == "session/prompt"
            && let Some(sid) = params.get("sessionId").and_then(Value::as_str).map(str::to_owned)
        {
            self.spawn_quota_refresh(sid);
        }

        Ok(result)
    }
}

/// Appends the `allow_all` ("Always Allow") permission switch to `configOptions` when `agy`
/// does not already advertise a `permissions` category option.
pub(crate) fn inject_allow_all_option(options: &mut Vec<Value>, enabled: bool) {
    let has_native_permissions = options.iter().any(|o| {
        o.get("category").and_then(Value::as_str) == Some("permissions")
            && o.get("id").and_then(Value::as_str) != Some(ALLOW_ALL_ID)
    });
    if has_native_permissions {
        return;
    }
    options.retain(|o| o.get("id").and_then(Value::as_str) != Some(ALLOW_ALL_ID));
    options.push(json!({
        "id": ALLOW_ALL_ID,
        "name": "Always Allow",
        "category": "permissions",
        "type": "select",
        "currentValue": if enabled { "on" } else { "off" },
        "options": [
            { "value": "on", "name": "On", "description": "Automatically approve all tool, file, and command requests" },
            { "value": "off", "name": "Off", "description": "Ask for confirmation before running tools or commands" },
        ],
    }));
}

/// Picks the best allow `optionId` from a `session/request_permission` request's `options` array.
pub(crate) fn pick_allow_option_id(params: &Value) -> Option<String> {
    let arr = params.get("options").and_then(Value::as_array)?;
    let chosen = arr
        .iter()
        .find(|o| o.get("kind").and_then(Value::as_str) == Some("allow_always"))
        .or_else(|| {
            arr.iter()
                .find(|o| o.get("kind").and_then(Value::as_str).is_some_and(|k| k.starts_with("allow")))
        })
        .or_else(|| arr.first())?;
    chosen.get("optionId").and_then(Value::as_str).map(str::to_owned)
}

/// Ensures `sessionCapabilities.systemPrompt` is advertised when `agy` reports `_meta.antigravity.systemPrompt.append`.
pub(crate) fn enhance_initialize_capabilities(result: &mut Value) {
    let append_ok = result
        .pointer("/agentCapabilities/_meta/antigravity/systemPrompt/append")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !append_ok {
        return;
    }
    if let Some(caps) = result.get_mut("agentCapabilities").and_then(Value::as_object_mut) {
        let sess = caps.entry("sessionCapabilities").or_insert_with(|| json!({}));
        if let Some(obj) = sess.as_object_mut() {
            obj.entry("systemPrompt").or_insert_with(|| json!({}));
        }
    }
}

/// Parses upstream API error / retry lines emitted on `agy` stderr into a ThoughtWorks
/// [`crate::RETRY_UPDATE`] payload so the UI shows live retry progress instead of a silent spinner.
pub(crate) fn parse_retry_from_stderr(line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let has_retry_signal = lower.contains("api error")
        || lower.contains("retrying")
        || lower.contains("retry in")
        || lower.contains("retry after");
    if !has_retry_signal {
        return None;
    }

    let (attempt, max_retries) = parse_attempt_pair(&lower).unwrap_or((1, None));
    let retry_delay_ms = parse_retry_delay_ms(&lower).unwrap_or(0);
    let error = summarize_stderr_error(trimmed);

    let mut payload = json!({
        "sessionUpdate": crate::RETRY_UPDATE,
        "attempt": attempt,
        "retryDelayMs": retry_delay_ms,
    });
    if let Some(max) = max_retries {
        payload["maxRetries"] = json!(max);
    }
    if let Some(err) = error {
        payload["error"] = json!(err);
    }
    Some(payload)
}

fn parse_attempt_pair(lower: &str) -> Option<(u64, Option<u64>)> {
    let idx = lower.find("attempt")?;
    let rest = lower[idx + "attempt".len()..].trim_start_matches([' ', ':', '#']);
    let digits_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if digits_end == 0 {
        return None;
    }
    let attempt = rest[..digits_end].parse::<u64>().ok()?.max(1);
    let after = rest[digits_end..].trim_start();
    let max_retries = if let Some(rem) = after.strip_prefix('/').or_else(|| after.strip_prefix("of ")) {
        let rem = rem.trim_start();
        let end = rem.find(|c: char| !c.is_ascii_digit()).unwrap_or(rem.len());
        (end > 0).then(|| rem[..end].parse::<u64>().ok()).flatten().filter(|m| *m >= attempt)
    } else {
        None
    };
    Some((attempt, max_retries))
}

fn parse_retry_delay_ms(lower: &str) -> Option<u64> {
    let marker = ["retrying in ", "retry in ", "retry after "]
        .into_iter()
        .find_map(|m| lower.find(m).map(|idx| &lower[idx + m.len()..]))?;
    let rem = marker.trim_start();
    let num_end = rem.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rem.len());
    if num_end == 0 {
        return None;
    }
    let value = rem[..num_end].parse::<f64>().ok()?;
    let unit = rem[num_end..].trim_start();
    let ms = if unit.starts_with("ms") {
        value
    } else if unit.starts_with('m') && !unit.starts_with("ms") {
        value * 60_000.0
    } else {
        value * 1000.0
    };
    Some(ms.max(0.0).round() as u64)
}

fn summarize_stderr_error(line: &str) -> Option<String> {
    let summary = if let Some((_, tail)) = line.rsplit_once("\": ") {
        tail.trim()
    } else if let Some((_, tail)) = line.split_once("): ") {
        tail.trim()
    } else {
        line.trim()
    };
    let clean: String = summary.chars().take(160).collect();
    (!clean.is_empty()).then_some(clean)
}

/// Forwards agent → client requests (`session/request_permission`, `elicitation/create`, etc.)
/// and notifications (`session/update`) from `agy acp --stdio` straight to ThoughtWorks.
struct ChildBridge {
    shim: Arc<AntigravityShim>,
}

impl Handler for ChildBridge {
    fn on_notification(&self, method: &str, mut params: Value) {
        if method == "session/update"
            && let Some(sid) = params.get("sessionId").and_then(Value::as_str).map(str::to_owned)
            && let Some(opts) = params.pointer_mut("/update/configOptions").and_then(Value::as_array_mut)
        {
            self.shim.decorate_config_options(&sid, opts);
        }
        if let Some(client) = self.shim.client.get() {
            let _ = client.notify(method, params);
        }
    }

    fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        self.on_request_with_data(method, params).map_err(|(code, message, _)| (code, message))
    }

    fn on_request_with_data(&self, method: &str, params: Value) -> Result<Value, (i64, String, Option<Value>)> {
        if method == "session/request_permission"
            && let Some(sid) = params.get("sessionId").and_then(Value::as_str)
            && self.shim.is_allow_all(sid)
            && let Some(option_id) = pick_allow_option_id(&params)
        {
            return Ok(json!({ "outcome": { "outcome": "selected", "optionId": option_id } }));
        }
        let client = self
            .shim
            .client
            .get()
            .ok_or_else(|| (codes::INTERNAL_ERROR, "client not attached".to_owned(), None))?
            .clone();
        self.shim.runtime.block_on(client.request(method, params, None)).map_err(rpc_to_tuple)
    }
}
