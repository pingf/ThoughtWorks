//! Native driver for external Nova (`esc-agent-os`) plugins (`driver = "nova"`).
//!
//! Directly spawns the plugin's `nova` binary (`<nova> serve --port <free_port>`) and
//! communicates natively over loopback HTTP `/api/v1/runs` + SSE `/api/v1/runs/{id}/events`
//! without any ACP CLI wrapper process:
//! - `session/prompt` -> `POST /api/v1/runs` + `GET /api/v1/runs/{run_id}/events` (SSE)
//! - `session/cancel` -> `POST /api/v1/runs/{run_id}/stop`
//! - **Always Allow** (`allow_all`) -> `PUT /api/v1/local-execution` + auto-submitting
//!   `POST /api/v1/runs/{run_id}/approval` (`submitApproval`), or interactive IDE approval cards
//! - **ThoughtWorks Gateway** -> when `NOVA_GATEWAY_URL`/`NOVA_GATEWAY_TOKEN`/`NOVA_GATEWAY_MODEL`
//!   are injected, automatically syncs `PATCH /api/v1/tenant/config` (`inference`).

use crate::native::Shim;
use crate::provider::ProviderSpec;
use ide_core::{IdeError, IdeResult};
use ide_jsonrpc::{Handler, Peer, RpcError, codes};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const ALLOW_ALL_ID: &str = "allow_all";
const MODEL_ID: &str = "model";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(15);
const HEALTH_POLL: Duration = Duration::from_millis(100);
const BUILTIN_MCP_TIMEOUT_SECS: u64 = 180;

/// Live ThoughtWorks built-in MCP Streamable HTTP injection parameters passed to `esc-agent-os serve -s ...`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BuiltinMcpInjection {
    pub(crate) url: String,
    pub(crate) token: String,
    pub(crate) disabled_tools: Vec<String>,
}

/// Builds `esc-agent-os serve` `-s` override arguments that register ThoughtWorks's own MCP server
/// over Streamable HTTP with Bearer authentication (and optional per-agent disabled tool header).
pub(crate) fn builtin_mcp_cli_args(injection: &BuiltinMcpInjection) -> Vec<String> {
    let prefix = format!("mcp_servers.{}", crate::mcp::BUILTIN_MCP_NAME);
    let mut args = vec![
        "-s".to_owned(),
        format!("{prefix}.url={}", injection.url),
        "-s".to_owned(),
        format!("{prefix}.transport=streamable"),
        "-s".to_owned(),
        format!("{prefix}.timeout={BUILTIN_MCP_TIMEOUT_SECS}"),
        "-s".to_owned(),
        format!("{prefix}.concurrent_safe=true"),
        "-s".to_owned(),
        format!("{prefix}.headers.Authorization=Bearer {}", injection.token),
    ];
    if !injection.disabled_tools.is_empty() {
        args.push("-s".to_owned());
        args.push(format!(
            "{prefix}.headers.X-ThoughtWorks-Disabled-Tools={}",
            injection.disabled_tools.join(",")
        ));
    }
    args
}

/// Ensures loopback addresses stay in `NO_PROXY` when a custom `THOUGHTWORKS_AGENT_PROXY` and
/// custom `THOUGHTWORKS_AGENT_NO_PROXY` are both set, so `nova serve` connects directly to
/// ThoughtWorks's local `127.0.0.1`/`localhost` MCP endpoint instead of via an external proxy.
fn ensure_loopback_no_proxy_for_builtin_mcp(cmd: &mut Command, env: &[(String, String)]) {
    let custom_proxy = env
        .iter()
        .rev()
        .find(|(k, _)| k == crate::AGENT_PROXY_ENV)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty());
    let Some(proxy) = custom_proxy else { return };
    if proxy.eq_ignore_ascii_case("direct")
        || proxy.eq_ignore_ascii_case("none")
        || proxy.eq_ignore_ascii_case("off")
    {
        return;
    }
    let Some(custom_no_proxy) = env
        .iter()
        .rev()
        .find(|(k, _)| k == crate::AGENT_NO_PROXY_ENV)
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
    else {
        return;
    };
    let mut entries: Vec<String> =
        custom_no_proxy.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
    let mut changed = false;
    for host in ["localhost", "127.0.0.1", "::1"] {
        if !entries.iter().any(|e| e.eq_ignore_ascii_case(host)) {
            entries.push(host.to_owned());
            changed = true;
        }
    }
    if changed {
        let joined = entries.join(",");
        for key in ["NO_PROXY", "no_proxy", "NO_GRPC_PROXY", "no_grpc_proxy"] {
            cmd.env(key, &joined);
        }
    }
}

/// Supported A2UI protocol versions rendered by ThoughtWorks via `dishui/a2ui`.
/// `v1.0`, `v0.9.1`, and `v0.9` are handled natively; `v0.8` is auto-normalized to `v1.0`.
pub(crate) const A2UI_SUPPORTED_VERSIONS: &[&str] = &["v1.0", "v0.9.1", "v0.9", "v0.8"];

/// Explicit A2UI delivery modes supported on Nova HTTP Server SSE streams:
/// - `approval.request`: interactive approval card parsed from event `schema` (A2UI standard content)
/// - `interaction.request`: interactive user input card parsed from event `schema` (A2UI standard content)
/// - `surface.stream`: inline A2UI surfaces streamed via `a2ui*`/`surface.update`/`ui.surface` SSE events
pub(crate) const A2UI_SUPPORTED_MODES: &[&str] = &[
    "approval.request",
    "interaction.request",
    "surface.stream",
];

const A2UI_ENVELOPE_KEYS: &[&str] = &[
    "createSurface",
    "updateComponents",
    "updateDataModel",
    "deleteSurface",
    "surfaceUpdate",
    "dataModelUpdate",
    "beginRendering",
];

/// Status of the singleton local (or external) Envision Nova server managed from Agent Setup.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NovaServerStatus {
    pub running: bool,
    pub base_url: Option<String>,
    pub external: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
struct ModelOption {
    value: String,
    name: String,
    description: Option<String>,
}

type RpcResult = Result<Value, (i64, String)>;

fn err_internal(msg: impl Into<String>) -> (i64, String) {
    (codes::INTERNAL_ERROR, msg.into())
}

fn err_invalid(msg: impl Into<String>) -> (i64, String) {
    (codes::INVALID_PARAMS, msg.into())
}

fn env_value(env: &[(String, String)], key: &str) -> Option<String> {
    env.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .or_else(|| ide_core::process::host_var_os(key).map(|v| v.to_string_lossy().into_owned()))
        .filter(|v| !v.trim().is_empty())
}

fn resolve_token(env: &[(String, String)]) -> Option<String> {
    for key in ["NOVA_TOKEN", "ESC_AGENT_TOKEN", "NOVA_JWT"] {
        if let Some(v) = env_value(env, key) {
            return Some(v.trim().trim_start_matches("Bearer ").to_owned());
        }
    }
    None
}

/// Parses `X-Tenant-ID` from a JWT payload (base64url-encoded 2nd segment) per esc-agent-os
/// Local API §3.3, falling back across common tenant/identity claim names.
fn parse_tenant_id_from_jwt(token: &str) -> Option<String> {
    use base64::Engine as _;
    let payload_b64 = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(payload_b64))
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(payload_b64))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let obj = claims.as_object()?;
    for key in ["tenant_id", "tenantId", "sub", "user_id", "userId", "org_id", "orgId", "uid"] {
        if let Some(val) = obj.get(key) {
            let s = match val {
                Value::String(s) => s.trim().to_owned(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn resolve_tenant_id(env: &[(String, String)], token: Option<&str>) -> Option<String> {
    for key in ["NOVA_TENANT_ID", "X_TENANT_ID"] {
        if let Some(v) = env_value(env, key) {
            return Some(v.trim().to_owned());
        }
    }
    token.and_then(parse_tenant_id_from_jwt)
}

struct GatewayOverride {
    base_url: String,
    token: String,
    model: String,
}

fn resolve_gateway(env: &[(String, String)]) -> Option<GatewayOverride> {
    let base_url = env_value(env, "NOVA_GATEWAY_URL")?.trim().to_owned();
    let token = env_value(env, "NOVA_GATEWAY_TOKEN")
        .or_else(|| env_value(env, "THOUGHTWORKS_GATEWAY_TOKEN"))?
        .trim()
        .to_owned();
    let model = env_value(env, "NOVA_GATEWAY_MODEL")?.trim().to_owned();
    if base_url.is_empty() || token.is_empty() || model.is_empty() {
        return None;
    }
    Some(GatewayOverride { base_url, token, model })
}

fn resolve_binary(command: &str, env: &[(String, String)]) -> Option<PathBuf> {
    if let Some(p) = env_value(env, "NOVA_BIN") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    let cmd_path = Path::new(command);
    if cmd_path.is_file() {
        return Some(cmd_path.to_path_buf());
    }
    if let Some(path) = env_value(env, "PATH")
        && let Some(found) = ide_core::process::find_executable(command, std::ffi::OsStr::new(&path))
        && found.is_file()
    {
        return Some(found);
    }
    ide_core::process::find_executable(command, &ide_core::tool_path::search_path()).filter(|p| p.is_file())
}

fn pick_free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

struct ManagedNovaServer {
    bin: PathBuf,
    config: Option<String>,
    proxy_fingerprint: String,
    builtin_mcp: Option<BuiltinMcpInjection>,
    base_url: String,
    child: Child,
}

type ServerKey = (String, PathBuf);

static SHARED_SERVERS: OnceLock<Mutex<HashMap<ServerKey, ManagedNovaServer>>> = OnceLock::new();

fn shared_servers_slot() -> &'static Mutex<HashMap<ServerKey, ManagedNovaServer>> {
    SHARED_SERVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn server_key(agent_id: &str, cwd: Option<&Path>) -> ServerKey {
    let dir = cwd.map(|p| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())).unwrap_or_default();
    (agent_id.to_owned(), dir)
}

/// Ensures a `nova serve` daemon is running for `(agent_id, cwd)` with matching binary, config,
/// per-agent proxy settings, and ThoughtWorks built-in MCP injection, and returns its base URL.
///
/// If `NOVA_BASE_URL` is configured, connects directly to that external server without
/// spawning a child process. Otherwise, keeps one managed `nova serve --port <free_port>`
/// per `(agent_id, project_dir)` so each Nova agent keeps its own independent proxy configuration
/// and projects never share another's working directory; changing an agent's proxy or ThoughtWorks
/// MCP endpoint/token automatically restarts its managed daemon with the updated arguments.
fn ensure_shared_server(
    agent_id: &str,
    command: &str,
    env: &[(String, String)],
    cwd: Option<&Path>,
    builtin_mcp: Option<BuiltinMcpInjection>,
    on_stderr: Option<Box<dyn Fn(String) + Send + Sync>>,
) -> std::io::Result<(String, bool)> {
    if let Some(external) = env_value(env, "NOVA_BASE_URL") {
        return Ok((external.trim_end_matches('/').to_owned(), false));
    }
    let bin = resolve_binary(command, env).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Nova binary not found at `{command}` (or `NOVA_BIN`)."),
        )
    })?;
    let config = env_value(env, "NOVA_CONFIG");
    let proxy_fingerprint = crate::proxy::agent_proxy_fingerprint(env);
    let key = server_key(agent_id, cwd);
    let mut servers = shared_servers_slot().lock();
    if let Some(existing) = servers.get_mut(&key) {
        let alive = matches!(existing.child.try_wait(), Ok(None));
        if alive
            && existing.bin == bin
            && existing.config == config
            && existing.proxy_fingerprint == proxy_fingerprint
            && existing.builtin_mcp == builtin_mcp
        {
            return Ok((existing.base_url.clone(), true));
        }
        let _ = existing.child.kill();
        let _ = existing.child.wait();
        servers.remove(&key);
    }

    let port = pick_free_port()?;
    let mut cmd = Command::new(&bin);
    cmd.arg("serve").arg("--port").arg(port.to_string());
    if let Some(cfg) = config.as_deref() {
        cmd.arg("--config").arg(cfg);
    }
    if let Some(mcp) = builtin_mcp.as_ref() {
        cmd.args(builtin_mcp_cli_args(mcp));
        tracing::debug!(
            target: "ide_agent::nova",
            agent_id,
            mcp_url = %mcp.url,
            disabled_tools = mcp.disabled_tools.len(),
            "injecting ThoughtWorks built-in MCP server into nova serve"
        );
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    ide_core::process::prepare(&mut cmd);
    cmd.env("NO_COLOR", "1");
    for (k, v) in env {
        cmd.env(k, v);
    }
    crate::apply_agent_proxy_command(&mut cmd, env);
    if builtin_mcp.is_some() {
        ensure_loopback_no_proxy_for_builtin_mcp(&mut cmd, env);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let log_cb: Option<Arc<dyn Fn(String) + Send + Sync>> = on_stderr.map(Arc::from);
    if let Some(stderr) = child.stderr.take() {
        let cb = log_cb.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let clean = ide_core::output_encoding::strip_ansi(&line);
                tracing::debug!(target: "ide_agent::nova", "{clean}");
                if let Some(cb) = cb.as_ref() {
                    cb(clean);
                }
            }
        });
    }
    if let Some(stdout) = child.stdout.take() {
        let cb = log_cb;
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let clean = ide_core::output_encoding::strip_ansi(&line);
                tracing::debug!(target: "ide_agent::nova", "{clean}");
                if let Some(cb) = cb.as_ref() {
                    cb(clean);
                }
            }
        });
    }
    let base_url = format!("http://127.0.0.1:{port}");
    servers.insert(
        key,
        ManagedNovaServer { bin, config, proxy_fingerprint, builtin_mcp, base_url: base_url.clone(), child },
    );
    Ok((base_url, true))
}

/// Reports whether a managed local (or external `NOVA_BASE_URL`) Nova server for `agent_id` is running.
pub(crate) fn server_status(agent_id: &str, env: &[(String, String)]) -> NovaServerStatus {
    if let Some(external) = env_value(env, "NOVA_BASE_URL") {
        return NovaServerStatus {
            running: true,
            base_url: Some(external.trim_end_matches('/').to_owned()),
            external: true,
            error: None,
        };
    }
    let mut servers = shared_servers_slot().lock();
    let mut dead_keys = Vec::new();
    let mut last_error: Option<String> = None;
    for (key, existing) in servers.iter_mut() {
        if key.0 != agent_id {
            continue;
        }
        match existing.child.try_wait() {
            Ok(None) => {
                return NovaServerStatus {
                    running: true,
                    base_url: Some(existing.base_url.clone()),
                    external: false,
                    error: None,
                };
            }
            Ok(Some(status)) => {
                dead_keys.push(key.clone());
                last_error = Some(format!("Nova server exited with {status}"));
            }
            Err(err) => {
                last_error = Some(err.to_string());
            }
        }
    }
    for key in dead_keys {
        servers.remove(&key);
    }
    NovaServerStatus { running: false, base_url: None, external: false, error: last_error }
}

/// Starts (or reuses) a managed `nova serve` daemon for `agent_id` from Agent Setup.
pub(crate) fn start_shared_server(
    agent_id: &str,
    command: &str,
    env: &[(String, String)],
    cwd: Option<&Path>,
    builtin_mcp: Option<BuiltinMcpInjection>,
) -> IdeResult<NovaServerStatus> {
    let (base_url, managed) = ensure_shared_server(agent_id, command, env, cwd, builtin_mcp, None)
        .map_err(|e| IdeError::unavailable(format!("Could not start Nova server: {e}")))?;
    Ok(NovaServerStatus { running: true, base_url: Some(base_url), external: !managed, error: None })
}

/// Restarts an already-running idle managed `nova serve` daemon for `(agent_id, cwd)` when
/// ThoughtWorks's built-in MCP server endpoint/token or disabled tools changed.
pub(crate) fn refresh_shared_server_if_running(
    agent_id: &str,
    command: &str,
    env: &[(String, String)],
    cwd: Option<&Path>,
    builtin_mcp: Option<BuiltinMcpInjection>,
) {
    if env_value(env, "NOVA_BASE_URL").is_some() {
        return;
    }
    let key = server_key(agent_id, cwd);
    let needs_restart = {
        let mut servers = shared_servers_slot().lock();
        servers.retain(|_, s| matches!(s.child.try_wait(), Ok(None)));
        servers.get(&key).is_some_and(|s| s.builtin_mcp != builtin_mcp)
    };
    if needs_restart
        && let Err(err) = ensure_shared_server(agent_id, command, env, cwd, builtin_mcp, None)
    {
        tracing::warn!(target: "ide_agent::nova", agent_id, "failed to refresh Nova server after MCP change: {err}");
    }
}

/// Stops all managed `nova serve` daemons (from Agent Setup or ThoughtWorks exit).
pub(crate) fn shutdown_shared_server() -> NovaServerStatus {
    let drained: Vec<_> = shared_servers_slot().lock().drain().map(|(_, s)| s).collect();
    for mut server in drained {
        let _ = server.child.kill();
        let _ = server.child.wait();
    }
    NovaServerStatus { running: false, base_url: None, external: false, error: None }
}

async fn fetch_gateway_models(http: &reqwest::Client, gw: &GatewayOverride) -> Vec<ModelOption> {
    let url = format!("{}/models", gw.base_url.trim_end_matches('/'));
    let mut discovered = Vec::new();
    if let Ok(resp) = http
        .get(&url)
        .header("authorization", format!("Bearer {}", gw.token))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(body) = resp.json::<Value>().await
        && let Some(items) = body.get("data").and_then(Value::as_array)
    {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                continue;
            };
            if discovered.iter().any(|m: &ModelOption| m.value == id) {
                continue;
            }
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_owned();
            let owned_by = item
                .get("owned_by")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            discovered.push(ModelOption { value: id.to_owned(), name, description: owned_by });
        }
    }
    if !gw.model.is_empty() && !discovered.iter().any(|m| m.value == gw.model) {
        discovered.insert(
            0,
            ModelOption { value: gw.model.clone(), name: gw.model.clone(), description: Some("Default".into()) },
        );
    }
    discovered
}

fn model_option(current: &str, models: &[ModelOption]) -> Value {
    let mut options: Vec<Value> = models
        .iter()
        .map(|m| {
            let mut o = json!({ "value": m.value, "name": m.name });
            if let Some(d) = &m.description {
                o["description"] = json!(d);
            }
            o
        })
        .collect();
    if !models.iter().any(|m| m.value == current) {
        options.insert(0, json!({ "value": current, "name": current }));
    }
    json!({
        "id": MODEL_ID,
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": current,
        "options": options,
    })
}

/// Pre-session config discovery for Nova HTTP Server (Nova manages its own models).
pub(crate) async fn discover(_spec: &ProviderSpec) -> Result<crate::catalogs::Discovered, String> {
    Ok(crate::catalogs::Discovered {
        commands: None,
        config: crate::config::options_of(&json!({ "configOptions": [allow_all_option(false)] })),
        levels: Default::default(),
    })
}

/// Connects directly to the already-started `nova serve` daemon for `spec.id` (started in
/// Settings › Agents › Agent Setup) or external `NOVA_BASE_URL` over native HTTP/SSE
/// `/api/v1/runs`. Never spawns a new `nova` process per conversation.
///
/// Proxy behavior:
/// - External `NOVA_BASE_URL`: routes HTTP/SSE traffic via per-agent proxy settings
///   (`crate::build_agent_http_client(&spec.env)`), honoring `THOUGHTWORKS_AGENT_PROXY` /
///   `THOUGHTWORKS_AGENT_NO_PROXY` / `direct` / IDE global proxy.
/// - Local managed `nova serve`: IDE↔loopback control traffic bypasses proxy while the spawned
///   `nova serve` daemon inherits the agent's independent proxy configuration (and restarts
///   automatically if the agent's proxy setting changed).
pub(crate) fn connect(
    spec: &ProviderSpec,
    cwd: &Path,
    builtin_mcp: Option<BuiltinMcpInjection>,
    client: Arc<dyn Handler>,
    on_stderr: Box<dyn Fn(String) + Send + Sync>,
) -> std::io::Result<Peer> {
    let runtime = tokio::runtime::Handle::current();

    let (base_url, managed) = if let Some(external) = env_value(&spec.env, "NOVA_BASE_URL") {
        (external.trim_end_matches('/').to_owned(), false)
    } else {
        let key = server_key(&spec.id, Some(cwd));
        let desired_proxy = crate::proxy::agent_proxy_fingerprint(&spec.env);
        let desired_config = env_value(&spec.env, "NOVA_CONFIG");
        let (for_cwd, any_running_for_agent) = {
            let mut servers = shared_servers_slot().lock();
            servers.retain(|_, s| matches!(s.child.try_wait(), Ok(None)));
            let for_cwd = servers
                .get(&key)
                .filter(|s| {
                    s.proxy_fingerprint == desired_proxy
                        && s.config == desired_config
                        && s.builtin_mcp == builtin_mcp
                })
                .map(|s| s.base_url.clone());
            let any_running_for_agent = servers.keys().any(|(id, _)| id == &spec.id);
            (for_cwd, any_running_for_agent)
        };
        if let Some(url) = for_cwd {
            (url, true)
        } else if any_running_for_agent {
            // Nova is active in Agent Setup / another open project (or proxy/config/MCP changed):
            // ensure a dedicated server for `(spec.id, cwd)` with the latest proxy and MCP settings.
            ensure_shared_server(&spec.id, &spec.command, &spec.env, Some(cwd), builtin_mcp, Some(on_stderr))?
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "Nova server is not running. Start it in Settings › Agents › Agent Setup first.",
            ));
        }
    };

    let http = if managed {
        crate::proxy::build_loopback_http_client()
            .map_err(|e| std::io::Error::other(format!("failed to build loopback HTTP client: {e}")))?
    } else {
        crate::build_agent_http_client(&spec.env)
            .map_err(|e| std::io::Error::other(format!("failed to build agent HTTP client: {e}")))?
    };

    let token = resolve_token(&spec.env);
    let tenant_id = resolve_tenant_id(&spec.env, token.as_deref());
    let shim = Arc::new(NovaShim {
        runtime: runtime.clone(),
        http,
        base_url,
        cwd: cwd.to_path_buf(),
        env: spec.env.clone(),
        managed,
        token,
        tenant_id,
        gateway: resolve_gateway(&spec.env),
        gateway_synced: Mutex::new(false),
        client: OnceLock::new(),
        sessions: Mutex::new(HashMap::new()),
        models: Mutex::new(Vec::new()),
        ready: Mutex::new(false),
    });

    let peer = crate::native::serve(shim, client);
    Ok(peer)
}

#[derive(Clone, Default)]
struct SessionState {
    allow_all: bool,
    model: Option<String>,
    cwd: Option<String>,
    instructions: Option<String>,
    skills: Vec<crate::skills::PromptSkill>,
    active_run_id: Option<String>,
}

struct NovaShim {
    runtime: tokio::runtime::Handle,
    http: reqwest::Client,
    base_url: String,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    managed: bool,
    token: Option<String>,
    tenant_id: Option<String>,
    gateway: Option<GatewayOverride>,
    gateway_synced: Mutex<bool>,
    client: OnceLock<Peer>,
    sessions: Mutex<HashMap<String, SessionState>>,
    models: Mutex<Vec<ModelOption>>,
    ready: Mutex<bool>,
}

impl NovaShim {
    fn with_auth(&self, req: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
        let req = req.header("authorization", format!("Bearer {token}"));
        if let Some(tenant_id) = self.tenant_id.as_deref() {
            req.header("x-tenant-id", tenant_id)
        } else {
            req
        }
    }

    fn require_token(&self) -> Result<&str, (i64, String)> {
        self.token.as_deref().ok_or_else(|| {
            err_internal(
                "Envision Nova requires a user JWT. Set NOVA_TOKEN in Settings › Agents › Envision Nova (Environment) or your shell environment.",
            )
        })
    }

    async fn wait_until_healthy(&self) -> Result<(), (i64, String)> {
        if *self.ready.lock() {
            return Ok(());
        }
        let url = format!("{}/api/v1/health", self.base_url);
        let deadline = Instant::now() + HEALTH_TIMEOUT;
        loop {
            if self.managed
                && let Some(server) =
                    shared_servers_slot().lock().values_mut().find(|s| s.base_url == self.base_url)
                && let Ok(Some(status)) = server.child.try_wait()
            {
                return Err(err_internal(format!("Nova server exited prematurely with {status}")));
            }
            if let Ok(resp) = self.http.get(&url).timeout(Duration::from_secs(2)).send().await
                && resp.status().is_success()
            {
                *self.ready.lock() = true;
                self.sync_gateway_inference().await;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(err_internal(format!("Timed out waiting for Nova server health at {url}")));
            }
            tokio::time::sleep(HEALTH_POLL).await;
        }
    }

    async fn sync_gateway_inference(&self) {
        let Some(gw) = self.gateway.as_ref() else { return };
        {
            let mut synced = self.gateway_synced.lock();
            if *synced {
                return;
            }
            *synced = true;
        }
        self.push_gateway_inference_model(&gw.model).await;
    }

    async fn push_gateway_inference_model(&self, model: &str) {
        let Some(gw) = self.gateway.as_ref() else { return };
        let Some(token) = self.token.as_deref() else { return };
        let url = format!("{}/api/v1/tenant/config", self.base_url);
        let body = json!({
            "inference": {
                "base_url": gw.base_url,
                "api_key": gw.token,
                "model": model,
            }
        });
        if let Ok(bytes) = serde_json::to_vec(&body) {
            let _ = self
                .with_auth(self.http.patch(&url), token)
                .header("content-type", "application/json")
                .body(bytes)
                .timeout(Duration::from_secs(10))
                .send()
                .await;
        }
    }

    async fn refresh_models(&self) -> Option<String> {
        let gw = self.gateway.as_ref()?;
        let discovered = fetch_gateway_models(&self.http, gw).await;
        *self.models.lock() = discovered;
        Some(gw.model.clone())
    }

    fn config_options(&self, session_id: &str) -> Vec<Value> {
        let (allow_all, selected_model) = {
            let sessions = self.sessions.lock();
            match sessions.get(session_id) {
                Some(s) => (s.allow_all, s.model.clone()),
                None => (false, None),
            }
        };
        let mut opts = Vec::new();
        let models = self.models.lock().clone();
        if !models.is_empty() {
            let current = selected_model
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| models[0].value.clone());
            opts.push(model_option(&current, &models));
        }
        opts.push(allow_all_option(allow_all));
        opts
    }

    fn emit_update(&self, session_id: &str, update: Value) {
        if let Some(client) = self.client.get() {
            let _ = client.notify("session/update", json!({ "sessionId": session_id, "update": update }));
        }
    }

    async fn sync_local_execution(&self, always_allowed: bool) {
        let Some(token) = self.token.as_deref() else { return };
        let url = format!("{}/api/v1/local-execution", self.base_url);
        let body = json!({ "always_allowed": always_allowed });
        if let Ok(bytes) = serde_json::to_vec(&body) {
            let _ = self
                .with_auth(self.http.put(&url), token)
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
                    "remember": approve,
                }
            }
        });
        let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let resp = self
            .with_auth(self.http.post(&url), token)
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
                .with_auth(self.http.post(&url), token)
                .header("content-type", "application/json")
                .body(bytes)
                .timeout(Duration::from_secs(10))
                .send()
                .await;
        }
    }

    async fn handle_prompt(&self, params: Value) -> RpcResult {
        self.wait_until_healthy().await?;
        let token = self.require_token()?.to_owned();
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| err_invalid("missing sessionId"))?
            .to_owned();

        let (instructions, allow_all, session_cwd, session_skills) = {
            let sessions = self.sessions.lock();
            sessions
                .get(&session_id)
                .map(|s| (s.instructions.clone(), s.allow_all, s.cwd.clone(), s.skills.clone()))
                .unwrap_or((None, false, None, Vec::new()))
        };
        if allow_all {
            self.sync_local_execution(true).await;
        }
        let workspace_dir = session_cwd
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.cwd.to_string_lossy().into_owned());
        let user_prompt_text = extract_prompt_plain_text(&params);
        let effective_instructions = compose_nova_instructions(
            &workspace_dir,
            instructions.as_deref(),
            &session_skills,
            &user_prompt_text,
        );

        let run_body = build_run_request(&session_id, &params, Some(effective_instructions.as_str()))?;
        let run_bytes = serde_json::to_vec(&run_body).map_err(|e| err_internal(e.to_string()))?;
        let resp = self
            .with_auth(self.http.post(format!("{}/api/v1/runs", self.base_url)), &token)
            .header("content-type", "application/json")
            .body(run_bytes)
            .timeout(Duration::from_secs(180))
            .send()
            .await
            .map_err(|e| err_internal(format!("Nova /api/v1/runs failed: {e}")))?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(err_internal(format!("Nova HTTP {}: {}", status.as_u16(), parse_error_body(&text))));
        }

        let body: Value =
            serde_json::from_str(&text).map_err(|e| err_internal(format!("Invalid Nova /runs JSON: {e}")))?;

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

        if let Some(s) = self.sessions.lock().get_mut(&session_id) {
            s.active_run_id = Some(run_id.clone());
        }

        let result = self.stream_run(&session_id, &run_id, &token).await;

        if let Some(s) = self.sessions.lock().get_mut(&session_id)
            && s.active_run_id.as_deref() == Some(run_id.as_str())
        {
            s.active_run_id = None;
        }
        result
    }

    async fn stream_run(&self, session_id: &str, run_id: &str, token: &str) -> RpcResult {
        let events_url = format!("{}/api/v1/runs/{run_id}/events", self.base_url);
        let mut resp = self
            .with_auth(self.http.get(&events_url), token)
            .header("accept", "text/event-stream")
            .send()
            .await
            .map_err(|e| err_internal(format!("Nova SSE connect failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(err_internal(format!("Nova SSE HTTP {}: {}", status.as_u16(), parse_error_body(&text))));
        }

        let mut buf = String::new();
        let mut streamed_text = String::new();
        let mut tool_seq: u64 = 0;
        let mut open_tools: HashMap<String, String> = HashMap::new();

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| err_internal(format!("Nova SSE stream error: {e}")))?
        {
            buf.push_str(&String::from_utf8_lossy(chunk.as_ref()));
            while let Some(frame) = take_sse_frame(&mut buf) {
                let (sse_event, Some(data)) = parse_sse_frame(&frame) else { continue };
                let Ok(ev) = serde_json::from_str::<Value>(&data) else { continue };
                let kind = ev
                    .get("event")
                    .and_then(Value::as_str)
                    .or_else(|| ev.get("type").and_then(Value::as_str))
                    .or(sse_event.as_deref())
                    .unwrap_or("");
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
                        if let Some(iid) = extract_interaction_id(&ev) {
                            self.handle_interaction_event(session_id, run_id, &iid, &ev).await;
                        }
                    }
                    "a2ui" | "a2ui.surface" | "a2ui.update" | "surface.update" | "ui.surface" => {
                        if let Some(jsonl) = extract_a2ui_jsonl_with_fallback(&ev, "nova-surface") {
                            let block = format!("\n```a2ui\n{jsonl}\n```\n");
                            streamed_text.push_str(&block);
                            self.emit_update(
                                session_id,
                                json!({
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": block },
                                }),
                            );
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
                        return Err(err_internal(msg));
                    }
                    _ => {}
                }
            }
        }

        Ok(json!({ "stopReason": "end_turn" }))
    }

    async fn submit_a2ui_payload(&self, endpoint_path: &str, action: &Value) -> Result<(), String> {
        let token = self.token.as_deref().ok_or_else(|| "missing NOVA_TOKEN".to_owned())?;
        let url = format!("{}{endpoint_path}", self.base_url);
        let payload = json!({
            "version": "v1.0",
            "action": action,
        });
        let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let resp = self
            .with_auth(self.http.post(&url), token)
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
            Err(format!("Nova A2UI submit HTTP {}: {}", status.as_u16(), text.trim()))
        }
    }

    async fn handle_interaction_event(&self, session_id: &str, run_id: &str, interaction_id: &str, ev: &Value) {
        let title = event_str(ev, &["title", "label"])
            .or_else(|| extract_a2ui_summary(ev))
            .unwrap_or_else(|| "Interaction required".to_owned());
        let desc = event_str(ev, &["description", "message"]).unwrap_or_default();
        let a2ui_jsonl = extract_a2ui_jsonl_with_fallback(ev, interaction_id);
        let Some(client) = self.client.get().cloned() else {
            self.cancel_interaction(run_id, interaction_id).await;
            return;
        };
        let Some(jsonl) = a2ui_jsonl else {
            self.emit_update(
                session_id,
                json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": format!("\n[{title}] {desc}\n") },
                }),
            );
            self.cancel_interaction(run_id, interaction_id).await;
            return;
        };
        let summary = if desc.is_empty() { title } else { format!("{title}: {desc}") };
        let perm_params = json!({
            "sessionId": session_id,
            "toolCall": {
                "toolCallId": format!("nova-int-{interaction_id}"),
                "kind": "other",
                "title": summary,
                "rawInput": { "a2ui": jsonl },
            },
            "options": [
                { "optionId": "cancel", "name": "Cancel", "kind": "reject_once" }
            ]
        });
        let reply: Result<Value, RpcError> = client.request("session/request_permission", perm_params, None).await;
        if let Ok(val) = reply
            && let Some(action) = val.pointer("/outcome/a2uiAction")
        {
            if let Err(err) = self.submit_a2ui_payload(&format!("/api/v1/runs/{run_id}/interaction"), action).await {
                tracing::warn!(%err, run_id, interaction_id, "failed to submit Nova A2UI interaction");
            }
            return;
        }
        self.cancel_interaction(run_id, interaction_id).await;
    }

    async fn handle_approval_event(&self, session_id: &str, run_id: &str, ev: &Value) {
        let Some(approval_id) = extract_approval_id(ev) else { return };
        let allow_all = self.sessions.lock().get(session_id).is_some_and(|s| s.allow_all);
        if allow_all {
            let _ = self.submit_approval(run_id, &approval_id, true).await;
            return;
        }
        let Some(client) = self.client.get().cloned() else {
            let _ = self.submit_approval(run_id, &approval_id, false).await;
            return;
        };
        let action = event_str(ev, &["action"]).unwrap_or_else(|| "local_execution".to_owned());
        let summary = extract_a2ui_summary(ev).unwrap_or_else(|| format!("Nova requests approval ({action})"));
        let mut tool_call = json!({
            "toolCallId": format!("nova-appr-{approval_id}"),
            "kind": "execute",
            "title": summary,
        });
        if let Some(jsonl) = extract_a2ui_jsonl_with_fallback(ev, &approval_id) {
            tool_call["rawInput"] = json!({ "a2ui": jsonl });
        }
        let perm_params = json!({
            "sessionId": session_id,
            "toolCall": tool_call,
            "options": [
                { "optionId": "allow_once", "name": "Allow Once", "kind": "allow_once" },
                { "optionId": "allow_always", "name": "Always Allow", "kind": "allow_always" },
                { "optionId": "reject_once", "name": "Decline", "kind": "reject_once" }
            ]
        });
        let reply: Result<Value, RpcError> = client.request("session/request_permission", perm_params, None).await;
        if let Ok(ref val) = reply
            && let Some(a2ui_action) = val.pointer("/outcome/a2uiAction")
        {
            let _ = self.submit_a2ui_payload(&format!("/api/v1/runs/{run_id}/approval"), a2ui_action).await;
            return;
        }
        let chosen = reply
            .ok()
            .and_then(|v| v.pointer("/outcome/optionId").and_then(Value::as_str).map(str::to_owned));
        match chosen.as_deref() {
            Some("allow_always") => {
                if let Some(s) = self.sessions.lock().get_mut(session_id) {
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
                let _ = self.submit_approval(run_id, &approval_id, true).await;
            }
            Some("allow_once") => {
                let _ = self.submit_approval(run_id, &approval_id, true).await;
            }
            _ => {
                let _ = self.submit_approval(run_id, &approval_id, false).await;
            }
        }
    }
}

fn event_field<'a>(ev: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(v) = ev.get(*key)
            && !v.is_null()
        {
            return Some(v);
        }
    }
    if let Some(data) = ev.get("data").and_then(Value::as_object) {
        for key in keys {
            if let Some(v) = data.get(*key)
                && !v.is_null()
            {
                return Some(v);
            }
        }
    }
    None
}

fn event_str(ev: &Value, keys: &[&str]) -> Option<String> {
    event_field(ev, keys)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn extract_approval_id(ev: &Value) -> Option<String> {
    event_str(ev, &["approval_id", "approvalId", "id"])
}

fn extract_interaction_id(ev: &Value) -> Option<String> {
    event_str(ev, &["interaction_id", "interactionId", "id"])
}

fn is_a2ui_envelope(val: &Value) -> bool {
    let Some(obj) = val.as_object() else { return false };
    A2UI_ENVELOPE_KEYS.iter().any(|k| obj.get(*k).is_some_and(Value::is_object))
}

fn is_a2ui_component(val: &Value) -> bool {
    let Some(obj) = val.as_object() else { return false };
    let has_id = obj.get("id").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    if !has_id {
        return false;
    }
    match obj.get("component") {
        // A2UI v1.0 / v0.9 flat component (`{ "id": "c1", "component": "Button", ... }`)
        Some(Value::String(s)) => !s.trim().is_empty(),
        // A2UI v0.8 tagged component (`{ "id": "c1", "component": { "Button": { ... } } }`)
        Some(Value::Object(map)) => map.len() == 1,
        _ => false,
    }
}

fn strip_markdown_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```")
        && let Some(nl) = rest.find('\n')
        && let Some(inner) = rest[nl + 1..].trim_end().strip_suffix("```")
    {
        return inner.trim();
    }
    trimmed
}

fn convert_a2ui_components_to_jsonl(
    components: &[Value],
    surface_id: &str,
    version: Option<&str>,
    catalog_id: Option<&str>,
    root: Option<&str>,
    data_model: Option<&Value>,
) -> Option<String> {
    if components.is_empty() || !components.iter().all(is_a2ui_component) {
        return None;
    }
    let is_v08 = components.iter().any(|c| c.get("component").is_some_and(Value::is_object));
    let mut lines = Vec::new();
    if is_v08 {
        lines.push(
            serde_json::to_string(&json!({
                "surfaceUpdate": {
                    "surfaceId": surface_id,
                    "components": components,
                }
            }))
            .ok()?,
        );
        if let Some(dm) = data_model
            && !dm.is_null()
        {
            let mut dmu = json!({ "surfaceId": surface_id, "path": "/" });
            if dm.is_array() {
                dmu["contents"] = dm.clone();
            } else {
                dmu["value"] = dm.clone();
            }
            lines.push(serde_json::to_string(&json!({ "dataModelUpdate": dmu })).ok()?);
        }
        let mut br = json!({ "surfaceId": surface_id });
        if let Some(r) = root.filter(|s| !s.trim().is_empty()) {
            br["root"] = json!(r);
        }
        lines.push(serde_json::to_string(&json!({ "beginRendering": br })).ok()?);
    } else {
        let ver = version.filter(|v| !v.trim().is_empty()).unwrap_or("v1.0");
        let mut create = json!({ "surfaceId": surface_id });
        if let Some(cat) = catalog_id.filter(|s| !s.trim().is_empty()) {
            create["catalogId"] = json!(cat);
        }
        lines.push(
            serde_json::to_string(&json!({
                "version": ver,
                "createSurface": create,
            }))
            .ok()?,
        );
        lines.push(
            serde_json::to_string(&json!({
                "version": ver,
                "updateComponents": {
                    "surfaceId": surface_id,
                    "components": components,
                }
            }))
            .ok()?,
        );
        if let Some(dm) = data_model
            && !dm.is_null()
        {
            lines.push(
                serde_json::to_string(&json!({
                    "version": ver,
                    "updateDataModel": {
                        "surfaceId": surface_id,
                        "path": "/",
                        "value": dm,
                    }
                }))
                .ok()?,
            );
        }
    }
    Some(lines.join("\n"))
}

/// Validates and converts an A2UI-standard JSON value (from `schema` / `a2ui` / `surface` /
/// `surfaces` / `messages`) into a canonical A2UI JSONL stream suitable for `dishui/a2ui`.
///
/// Rejects arbitrary non-A2UI JSON (such as plain JSON Schema `{ "type": "object", "properties": ... }`).
fn parse_a2ui_value(raw: &Value, fallback_surface_id: &str) -> Option<String> {
    match raw {
        Value::String(s) => {
            let cleaned = strip_markdown_fence(s);
            if cleaned.is_empty() {
                return None;
            }
            // Handle JSON-encoded A2UI object or array string (`schema: "{...}"` or `schema: "[...]"`).
            if let Ok(parsed) = serde_json::from_str::<Value>(cleaned) {
                return parse_a2ui_value(&parsed, fallback_surface_id);
            }
            // Handle JSONL stream where each non-empty line is a valid A2UI envelope.
            let mut lines = Vec::new();
            for line in cleaned.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let parsed: Value = serde_json::from_str(line).ok()?;
                if !is_a2ui_envelope(&parsed) {
                    return None;
                }
                lines.push(serde_json::to_string(&parsed).ok()?);
            }
            (!lines.is_empty()).then(|| lines.join("\n"))
        }
        Value::Array(items) => {
            if items.is_empty() {
                return None;
            }
            // Case 1: array of A2UI envelopes (objects or JSON envelope strings).
            let mut env_lines = Vec::with_capacity(items.len());
            let mut all_envelopes = true;
            for item in items {
                match item {
                    Value::String(s) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(s.trim())
                            && is_a2ui_envelope(&parsed)
                            && let Ok(serialized) = serde_json::to_string(&parsed)
                        {
                            env_lines.push(serialized);
                        } else {
                            all_envelopes = false;
                            break;
                        }
                    }
                    other if is_a2ui_envelope(other) => {
                        if let Ok(serialized) = serde_json::to_string(other) {
                            env_lines.push(serialized);
                        } else {
                            all_envelopes = false;
                            break;
                        }
                    }
                    _ => {
                        all_envelopes = false;
                        break;
                    }
                }
            }
            if all_envelopes && !env_lines.is_empty() {
                return Some(env_lines.join("\n"));
            }
            // Case 2: array of A2UI components.
            convert_a2ui_components_to_jsonl(items, fallback_surface_id, None, None, None, None)
        }
        Value::Object(map) => {
            // Case 1: single standard A2UI envelope object.
            if is_a2ui_envelope(raw) {
                return serde_json::to_string(raw).ok();
            }
            // Case 2: container object wrapping A2UI envelopes (`messages` / `envelopes` / `surfaces` / `events` / `a2ui`).
            for key in ["messages", "envelopes", "surfaces", "events", "a2ui"] {
                if let Some(inner) = map.get(key)
                    && let Some(jsonl) = parse_a2ui_value(inner, fallback_surface_id)
                {
                    return Some(jsonl);
                }
            }
            // Case 3: bundled A2UI surface document (`{ surfaceId?, catalogId?, version?, root?, components: [...], dataModel? }`).
            if let Some(Value::Array(components)) = map.get("components") {
                let surface_id = map
                    .get("surfaceId")
                    .or_else(|| map.get("surface_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(fallback_surface_id);
                let version = map.get("version").and_then(Value::as_str);
                let catalog_id = map
                    .get("catalogId")
                    .or_else(|| map.get("catalog_id"))
                    .and_then(Value::as_str);
                let root = map.get("root").and_then(Value::as_str);
                let data_model = map
                    .get("dataModel")
                    .or_else(|| map.get("data_model"))
                    .or_else(|| map.get("data"));
                return convert_a2ui_components_to_jsonl(
                    components,
                    surface_id,
                    version,
                    catalog_id,
                    root,
                    data_model,
                );
            }
            None
        }
        _ => None,
    }
}

/// Extracts and validates an A2UI JSONL stream from a Nova SSE event.
///
/// Prioritizes `schema` (and `data.schema`) for `approval.request` and `interaction.request`,
/// then falls back to `a2ui`, `surface`, `surfaces`, `messages`, or the event payload itself.
fn extract_a2ui_jsonl_with_fallback(ev: &Value, fallback_surface_id: &str) -> Option<String> {
    for key in ["schema", "a2ui", "surface", "surfaces", "messages"] {
        if let Some(raw) = event_field(ev, &[key])
            && let Some(jsonl) = parse_a2ui_value(raw, fallback_surface_id)
        {
            return Some(jsonl);
        }
    }
    parse_a2ui_value(ev, fallback_surface_id)
}

impl Shim for NovaShim {
    fn attach(&self, client: Peer) {
        let _ = self.client.set(client);
    }
}

impl Handler for NovaShim {
    fn on_request(&self, method: &str, params: Value) -> RpcResult {
        self.runtime.block_on(async move {
            match method {
                "initialize" => {
                    self.wait_until_healthy().await?;
                    Ok(json!({
                        "protocolVersion": 1,
                        "agentInfo": { "name": "Envision Nova", "title": "Envision Nova (esc-agent-os)" },
                        "agentCapabilities": {
                            "loadSession": true,
                            "mcpCapabilities": { "stdio": false, "http": false, "sse": false },
                            "promptCapabilities": { "image": true },
                            "sessionCapabilities": { "systemPrompt": {} },
                            "_meta": {
                                "a2ui": {
                                    "versions": A2UI_SUPPORTED_VERSIONS,
                                    "modes": A2UI_SUPPORTED_MODES,
                                }
                            }
                        }
                    }))
                }
                "session/new" | "session/load" => {
                    self.wait_until_healthy().await?;
                    let default_model = self.refresh_models().await;
                    let session_id = params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                        .map(str::to_owned)
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    let instructions = crate::native::instructions(&params).map_err(err_invalid)?;
                    let session_cwd = params
                        .get("cwd")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned);
                    let skill_cwd = session_cwd
                        .as_deref()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| self.cwd.clone());
                    let disabled_skills = crate::parse_disabled_list(&self.env, crate::AGENT_DISABLED_SKILLS_ENV);
                    let skills = crate::skills::prompt_skills_from_params_or_disk(
                        &params,
                        &skill_cwd,
                        dirs::home_dir().as_deref(),
                        &disabled_skills,
                    );
                    let skill_commands = crate::skills::available_commands_from_prompt_skills(&skills);
                    {
                        let mut sessions = self.sessions.lock();
                        let entry = sessions.entry(session_id.clone()).or_insert_with(|| SessionState {
                            allow_all: false,
                            model: default_model,
                            cwd: session_cwd.clone(),
                            instructions: instructions.clone(),
                            skills: skills.clone(),
                            active_run_id: None,
                        });
                        entry.cwd = session_cwd;
                        entry.instructions = instructions;
                        entry.skills = skills;
                    }
                    if !skill_commands.is_empty() {
                        self.emit_update(
                            &session_id,
                            json!({
                                "sessionUpdate": "available_commands_update",
                                "availableCommands": skill_commands,
                            }),
                        );
                    }
                    Ok(json!({
                        "sessionId": session_id,
                        "configOptions": self.config_options(&session_id),
                    }))
                }
                "session/set_config_option" => {
                    let sid = params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err_invalid("missing sessionId"))?;
                    let config_id = params
                        .get("configId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err_invalid("missing configId"))?;
                    let value = params
                        .get("value")
                        .and_then(Value::as_str)
                        .ok_or_else(|| err_invalid("missing value"))?;
                    if config_id == ALLOW_ALL_ID {
                        let enabled = matches!(value.to_ascii_lowercase().as_str(), "on" | "true");
                        self.sessions.lock().entry(sid.to_owned()).or_default().allow_all = enabled;
                        self.sync_local_execution(enabled).await;
                        let opts = self.config_options(sid);
                        self.emit_update(
                            sid,
                            json!({ "sessionUpdate": "config_option_update", "configOptions": opts }),
                        );
                        return Ok(json!({ "configOptions": opts }));
                    }
                    if config_id == MODEL_ID {
                        if value.trim().is_empty() {
                            return Err(err_invalid("model value must not be empty"));
                        }
                        self.sessions.lock().entry(sid.to_owned()).or_default().model = Some(value.to_owned());
                        self.push_gateway_inference_model(value).await;
                        let opts = self.config_options(sid);
                        self.emit_update(
                            sid,
                            json!({ "sessionUpdate": "config_option_update", "configOptions": opts }),
                        );
                        return Ok(json!({ "configOptions": opts }));
                    }
                    Err(err_invalid(format!("unsupported configId `{config_id}`")))
                }
                "session/prompt" => self.handle_prompt(params).await,
                _ => Err((codes::METHOD_NOT_FOUND, format!("method not found: {method}"))),
            }
        })
    }

    fn on_notification(&self, method: &str, params: Value) {
        if method == "session/cancel"
            && let Some(sid) = params.get("sessionId").and_then(Value::as_str)
        {
            let run_id = self.sessions.lock().get(sid).and_then(|s| s.active_run_id.clone());
            if let (Some(run_id), Some(token)) = (run_id, self.token.clone()) {
                let http = self.http.clone();
                let tenant_id = self.tenant_id.clone();
                let url = format!("{}/api/v1/runs/{run_id}/stop", self.base_url);
                self.runtime.spawn(async move {
                    let mut req = http
                        .post(&url)
                        .header("authorization", format!("Bearer {token}"))
                        .timeout(Duration::from_secs(10));
                    if let Some(tid) = tenant_id.as_deref() {
                        req = req.header("x-tenant-id", tid);
                    }
                    let _ = req.send().await;
                });
            }
        }
    }
}

pub(crate) fn allow_all_option(enabled: bool) -> Value {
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

fn extract_prompt_plain_text(params: &Value) -> String {
    params
        .get("prompt")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| {
                    if b.get("type").and_then(Value::as_str) == Some("text") {
                        b.get("text").and_then(Value::as_str)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn compose_nova_instructions(
    workspace_dir: &str,
    extra: Option<&str>,
    skills: &[crate::skills::PromptSkill],
    user_prompt: &str,
) -> String {
    let mut out = format!(
        "Current project workspace directory on the local machine: `{workspace_dir}`.\n\
When the user asks about the project, codebase, files, or structure without specifying a path, \
inspect files directly inside `{workspace_dir}` using your local file or shell tools instead of asking the user to upload files."
    );
    if let Some(skills_section) = crate::skills::render_prompt_skills_section(skills, user_prompt) {
        out.push_str(&skills_section);
    }
    if let Some(inst) = extra.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("\n\n");
        out.push_str(inst);
    }
    out
}

fn build_run_request(session_id: &str, params: &Value, instructions: Option<&str>) -> RpcResult {
    let blocks = params
        .get("prompt")
        .and_then(Value::as_array)
        .ok_or_else(|| err_invalid("missing prompt array"))?;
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

fn parse_sse_frame(frame: &str) -> (Option<String>, Option<String>) {
    let mut event_name: Option<String> = None;
    let mut data_lines = Vec::new();
    for line in frame.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("event:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                event_name = Some(trimmed.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    let data = if data_lines.is_empty() { None } else { Some(data_lines.join("\n")) };
    (event_name, data)
}

pub(crate) fn parse_error_body(body: &str) -> String {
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
    if let Some(schema) = event_field(ev, &["schema", "a2ui", "surface", "surfaces", "messages"]) {
        if let Some(s) = schema.as_str() {
            for line in strip_markdown_fence(s).lines().map(str::trim).filter(|l| !l.is_empty()) {
                if let Ok(parsed) = serde_json::from_str::<Value>(line) {
                    collect_text(&parsed, &mut texts);
                }
            }
        } else {
            collect_text(schema, &mut texts);
        }
    }
    if texts.is_empty() {
        return None;
    }
    Some(texts.into_iter().take(3).collect::<Vec<_>>().join(" — "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sse_frame_event_header_and_multiline_data() {
        let frame = "event: approval.request\nid: 42\ndata: {\"approval_id\":\"a1\",\ndata: \"schema\":{\"version\":\"v1.0\",\"createSurface\":{\"surfaceId\":\"a1\"}}}";
        let (event_name, data) = parse_sse_frame(frame);
        assert_eq!(event_name.as_deref(), Some("approval.request"));
        let ev: Value = serde_json::from_str(&data.expect("data")).expect("json");
        assert_eq!(extract_approval_id(&ev).as_deref(), Some("a1"));
        let jsonl = extract_a2ui_jsonl_with_fallback(&ev, "a1").expect("a2ui jsonl");
        assert!(jsonl.contains("\"createSurface\""));
    }

    #[test]
    fn extracts_a2ui_schema_from_approval_and_interaction_requests() {
        // 1. Array of A2UI v1.0 envelopes inside `schema`
        let approval_ev = json!({
            "event": "approval.request",
            "approval_id": "appr-1",
            "action": "local_execution",
            "schema": [
                { "version": "v1.0", "createSurface": { "surfaceId": "appr-1" } },
                {
                    "version": "v1.0",
                    "updateComponents": {
                        "surfaceId": "appr-1",
                        "components": [
                            { "id": "root", "component": "Column", "children": ["t1"] },
                            { "id": "t1", "component": "Text", "text": "Approve running npm test?" }
                        ]
                    }
                }
            ]
        });
        let jsonl = extract_a2ui_jsonl_with_fallback(&approval_ev, "appr-1").expect("v1.0 schema array");
        assert_eq!(jsonl.lines().count(), 2);
        assert!(jsonl.contains("\"createSurface\""));
        assert!(jsonl.contains("\"updateComponents\""));
        assert_eq!(extract_a2ui_summary(&approval_ev).as_deref(), Some("Approve running npm test?"));

        // 2. JSONL string inside `schema` on `interaction.request` (v0.8 envelopes)
        let interaction_ev = json!({
            "event": "interaction.request",
            "interaction_id": "int-9",
            "title": "Select environment",
            "schema": "{\"surfaceUpdate\":{\"surfaceId\":\"int-9\",\"components\":[{\"id\":\"root\",\"component\":{\"Text\":{\"text\":{\"literalString\":\"Pick target\"}}}}]}}\n{\"beginRendering\":{\"surfaceId\":\"int-9\",\"root\":\"root\"}}"
        });
        let jsonl = extract_a2ui_jsonl_with_fallback(&interaction_ev, "int-9").expect("v0.8 schema jsonl");
        assert_eq!(jsonl.lines().count(), 2);
        assert!(jsonl.contains("\"surfaceUpdate\""));
        assert!(jsonl.contains("\"beginRendering\""));

        // 3. Bundled A2UI surface object `{ surfaceId, components, dataModel }` inside `data.schema`
        let bundled_ev = json!({
            "event": "interaction.request",
            "data": {
                "interactionId": "int-10",
                "schema": {
                    "version": "v0.9.1",
                    "surfaceId": "int-10",
                    "components": [
                        { "id": "root", "component": "Column", "children": ["q1"] },
                        { "id": "q1", "component": "Text", "text": "Confirm deploy?" }
                    ],
                    "dataModel": { "env": "staging" }
                }
            }
        });
        assert_eq!(extract_interaction_id(&bundled_ev).as_deref(), Some("int-10"));
        let jsonl = extract_a2ui_jsonl_with_fallback(&bundled_ev, "int-10").expect("bundled surface");
        assert_eq!(jsonl.lines().count(), 3);
        assert!(jsonl.contains("\"createSurface\""));
        assert!(jsonl.contains("\"updateComponents\""));
        assert!(jsonl.contains("\"updateDataModel\""));
    }

    #[test]
    fn rejects_non_a2ui_json_schema_in_schema_field() {
        let plain_json_schema = json!({
            "event": "interaction.request",
            "interaction_id": "int-json-schema",
            "schema": {
                "type": "object",
                "properties": {
                    "confirm": { "type": "boolean" }
                },
                "required": ["confirm"]
            }
        });
        assert!(extract_a2ui_jsonl_with_fallback(&plain_json_schema, "int-json-schema").is_none());
    }

    #[test]
    fn server_key_isolates_multiple_nova_agents_for_independent_proxy_settings() {
        let dir = Path::new("/tmp/project-a");
        assert_ne!(server_key("nova-work", Some(dir)), server_key("nova-personal", Some(dir)));
    }

    #[test]
    fn nova_instructions_include_claude_and_codex_skills_and_expand_slash_invocations() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let skill_md = root.join(".claude/skills/api-audit/SKILL.md");
        std::fs::create_dir_all(skill_md.parent().unwrap()).unwrap();
        std::fs::write(&skill_md, "---\nname: api-audit\ndescription: Audit REST endpoints\n---\n\nCheck auth headers.\n").unwrap();

        let skills = vec![crate::skills::PromptSkill {
            name: "api-audit".into(),
            description: "Audit REST endpoints".into(),
            skill_file: skill_md.clone(),
            source: crate::AgentSkillSource::ClaudeWorkspace,
            mode: crate::AgentSkillMode::Auto,
            user_invocable: true,
        }];
        let rendered = compose_nova_instructions("/tmp/ws", Some("Extra rule"), &skills, "/api-audit check /users");
        assert!(rendered.contains("<available_skills>"));
        assert!(rendered.contains("api-audit"));
        assert!(rendered.contains(&skill_md.display().to_string()));
        assert!(rendered.contains("<invoked_skill name=\"api-audit\""));
        assert!(rendered.contains("Check auth headers."));
        assert!(rendered.contains("Extra rule"));
    }

    #[test]
    fn builtin_mcp_cli_args_injects_streamable_endpoint_and_auth_headers() {
        let base = BuiltinMcpInjection {
            url: "http://127.0.0.1:43210/mcp?project=/tmp/demo".into(),
            token: "secret-tok-123".into(),
            disabled_tools: Vec::new(),
        };
        assert_eq!(
            builtin_mcp_cli_args(&base),
            vec![
                "-s",
                "mcp_servers.thoughtworks.url=http://127.0.0.1:43210/mcp?project=/tmp/demo",
                "-s",
                "mcp_servers.thoughtworks.transport=streamable",
                "-s",
                "mcp_servers.thoughtworks.timeout=180",
                "-s",
                "mcp_servers.thoughtworks.concurrent_safe=true",
                "-s",
                "mcp_servers.thoughtworks.headers.Authorization=Bearer secret-tok-123",
            ]
        );

        let with_disabled = BuiltinMcpInjection {
            disabled_tools: vec!["run_command".into(), "write_file".into()],
            ..base
        };
        let args = builtin_mcp_cli_args(&with_disabled);
        assert_eq!(
            &args[args.len() - 2..],
            &["-s", "mcp_servers.thoughtworks.headers.X-ThoughtWorks-Disabled-Tools=run_command,write_file"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn ensure_shared_server_injects_builtin_mcp_args_and_restarts_on_token_change() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("fake-nova.sh");
        let args_log = tmp.path().join("args.log");
        let no_proxy_log = tmp.path().join("no_proxy.log");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf '%s' \"$NO_PROXY\" > \"{}\"\nexec sleep 30\n",
            args_log.display(),
            no_proxy_log.display(),
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let agent_id = format!("nova-mcp-test-{}", uuid::Uuid::new_v4().simple());
        let env = vec![
            (crate::AGENT_PROXY_ENV.to_owned(), "http://127.0.0.1:7890".to_owned()),
            (crate::AGENT_NO_PROXY_ENV.to_owned(), "*.corp.internal".to_owned()),
        ];
        let mcp_v1 = BuiltinMcpInjection {
            url: "http://127.0.0.1:45678/mcp?project=/tmp/proj".into(),
            token: "tok-v1".into(),
            disabled_tools: vec!["run_command".into()],
        };

        let (url1, managed1) = ensure_shared_server(
            &agent_id,
            &script.to_string_lossy(),
            &env,
            Some(tmp.path()),
            Some(mcp_v1.clone()),
            None,
        )
        .unwrap();
        assert!(managed1);

        let wait_for_file = |path: &Path, expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(text) = std::fs::read_to_string(path)
                    && text.contains(expected)
                {
                    return text;
                }
                assert!(Instant::now() < deadline, "timed out waiting for `{expected}` in {}", path.display());
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        let recorded1 = wait_for_file(&args_log, "Bearer tok-v1");
        let lines1: Vec<&str> = recorded1.lines().collect();
        assert!(lines1.contains(&"serve"));
        assert!(lines1.contains(&"mcp_servers.thoughtworks.url=http://127.0.0.1:45678/mcp?project=/tmp/proj"));
        assert!(lines1.contains(&"mcp_servers.thoughtworks.transport=streamable"));
        assert!(lines1.contains(&"mcp_servers.thoughtworks.timeout=180"));
        assert!(lines1.contains(&"mcp_servers.thoughtworks.concurrent_safe=true"));
        assert!(lines1.contains(&"mcp_servers.thoughtworks.headers.Authorization=Bearer tok-v1"));
        assert!(lines1.contains(&"mcp_servers.thoughtworks.headers.X-ThoughtWorks-Disabled-Tools=run_command"));

        let no_proxy = wait_for_file(&no_proxy_log, "127.0.0.1");
        assert!(no_proxy.contains("*.corp.internal"), "no_proxy={no_proxy}");
        assert!(no_proxy.contains("localhost"), "no_proxy={no_proxy}");
        assert!(no_proxy.contains("::1"), "no_proxy={no_proxy}");

        // Unchanged MCP config reuses the same daemon.
        let (url1_again, _) = ensure_shared_server(
            &agent_id,
            &script.to_string_lossy(),
            &env,
            Some(tmp.path()),
            Some(mcp_v1.clone()),
            None,
        )
        .unwrap();
        assert_eq!(url1, url1_again);

        // Rotating the token restarts the managed daemon with the new Bearer header.
        let mcp_v2 = BuiltinMcpInjection { token: "tok-v2".into(), ..mcp_v1 };
        let _ = std::fs::remove_file(&args_log);
        let (url2, managed2) = ensure_shared_server(
            &agent_id,
            &script.to_string_lossy(),
            &env,
            Some(tmp.path()),
            Some(mcp_v2),
            None,
        )
        .unwrap();
        assert!(managed2);
        assert_ne!(url1, url2);
        let recorded2 = wait_for_file(&args_log, "Bearer tok-v2");
        assert!(recorded2.contains("mcp_servers.thoughtworks.headers.Authorization=Bearer tok-v2"));

        // Clean up only this test's child process.
        let key = server_key(&agent_id, Some(tmp.path()));
        if let Some(mut srv) = shared_servers_slot().lock().remove(&key) {
            let _ = srv.child.kill();
            let _ = srv.child.wait();
        }
    }
}
