//! Native driver for the locally installed Cursor Agent CLI (`cursor-agent`).
//!
//! Spawns `cursor-agent acp` behind an in-process ACP shim so ThoughtWorks:
//! - uses the user's locally installed `cursor-agent` binary directly (resolved to the newest
//!   install via [`crate::native::newest_install`], without downloading from the ACP Registry);
//! - supports native account status inspection (`cursor-agent status --format json` and
//!   `cursor-agent about --format json`), exposing signed-in state, account email, subscription
//!   tier, and CLI version;
//! - supports in-IDE browser sign-in (`cursor-agent login`) and sign-out (`cursor-agent logout`).

#[cfg(test)]
mod tests;

use crate::model::{AgentAuthMethod, AgentAuthStatus};
use crate::native::Shim;
use crate::provider::ProviderSpec;
use ide_core::{IdeError, IdeResult};
use ide_jsonrpc::{Framing, Handler, Peer, RpcError, codes};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const AUTH_OP_TIMEOUT: Duration = Duration::from_secs(180);
const STATUS_TIMEOUT: Duration = Duration::from_secs(30);
const CURSOR_LOGIN_METHOD: &str = "cursor_login";

/// Connects to the local `cursor-agent` binary through [`CursorShim`].
pub(crate) fn connect(
    spec: &ProviderSpec,
    cwd: &Path,
    client: Arc<dyn Handler>,
    on_stderr: Box<dyn Fn(String) + Send + Sync>,
) -> std::io::Result<Peer> {
    let runtime = tokio::runtime::Handle::current();
    let shim = Arc::new(CursorShim {
        runtime: runtime.clone(),
        child: OnceLock::new(),
        client: OnceLock::new(),
    });
    let bridge = Arc::new(ChildBridge { shim: shim.clone() });
    // Prevent background ACP connections / model discovery from unexpectedly opening a browser
    // window if the user is signed out. Explicit `authenticate()` runs `cursor-agent login`
    // without `NO_OPEN_BROWSER` so browser sign-in works normally.
    let mut env = spec.env.clone();
    if !env.iter().any(|(k, _)| k.eq_ignore_ascii_case("NO_OPEN_BROWSER")) {
        env.push(("NO_OPEN_BROWSER".into(), "1".into()));
    }
    let child = Peer::spawn_framed(
        &spec.command,
        &spec.args,
        cwd,
        &env,
        bridge,
        on_stderr,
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

/// Checks Cursor's authentication status, account email, subscription tier, and CLI version.
pub(crate) async fn auth_status(spec: &ProviderSpec, cwd: &Path) -> IdeResult<AgentAuthStatus> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = resolve_spec(spec, &cwd).await?;

    let (status_res, about_res) = tokio::join!(
        run_cursor_cli(&resolved.command, &["status", "--format", "json"], &resolved.env, &cwd, STATUS_TIMEOUT),
        run_cursor_cli(&resolved.command, &["about", "--format", "json"], &resolved.env, &cwd, STATUS_TIMEOUT),
    );

    let status_info = match status_res {
        Ok(out) => parse_status_output(&out),
        Err(e) => {
            // If `about` also failed, surface the error (e.g. binary not found / cannot execute).
            if let Err(about_err) = about_res {
                return Err(IdeError::internal(format!("{e} ({about_err})")));
            }
            ParsedStatus::default()
        }
    };
    let about_info = match about_res {
        Ok(out) => parse_about_output(&out),
        Err(e) => {
            tracing::debug!(error = %e, "Cursor `about --format json` failed");
            ParsedAbout::default()
        }
    };

    Ok(build_auth_status(&resolved.id, &status_info, &about_info))
}

/// Runs Cursor's interactive browser sign-in flow (`cursor-agent login`) from inside the IDE.
pub(crate) async fn authenticate(spec: &ProviderSpec, cwd: &Path, method_id: &str) -> IdeResult<AgentAuthStatus> {
    if !method_id.is_empty() && method_id != CURSOR_LOGIN_METHOD {
        return Err(IdeError::invalid(format!("unsupported Cursor auth method: {method_id}")));
    }
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = resolve_spec(spec, &cwd).await?;

    // Strip any NO_OPEN_BROWSER override so the user's browser opens for Cursor OAuth login.
    let mut env = resolved.env.clone();
    env.retain(|(k, _)| !k.eq_ignore_ascii_case("NO_OPEN_BROWSER"));

    run_cursor_cli(&resolved.command, &["login"], &env, &cwd, AUTH_OP_TIMEOUT)
        .await
        .map_err(IdeError::internal)?;

    auth_status(&resolved, &cwd).await
}

/// Signs out of Cursor via `cursor-agent logout`.
pub(crate) async fn logout(spec: &ProviderSpec, cwd: &Path) -> IdeResult<()> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved = resolve_spec(spec, &cwd).await?;

    run_cursor_cli(&resolved.command, &["logout"], &resolved.env, &cwd, STATUS_TIMEOUT)
        .await
        .map_err(IdeError::internal)?;
    Ok(())
}

async fn resolve_spec(spec: &ProviderSpec, cwd: &Path) -> IdeResult<ProviderSpec> {
    let s = spec.clone();
    let c = cwd.to_path_buf();
    tokio::task::spawn_blocking(move || s.resolve_for_launch(&c))
        .await
        .map_err(|e| IdeError::internal(e.to_string()))
}

async fn run_cursor_cli(
    program: &str,
    args: &[&str],
    env: &[(String, String)],
    cwd: &Path,
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    ide_core::process::prepare(cmd.as_std_mut());
    cmd.envs(ide_core::process::shell_env_in(cwd))
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    crate::apply_agent_proxy_command(cmd.as_std_mut(), env);

    let sub = args.first().copied().unwrap_or_default();
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| format!("Timed out running `cursor-agent {sub}`"))?
        .map_err(|e| format!("Failed to run `{program} {sub}`: {e}"))?;

    let stdout = ide_core::output_encoding::decode_tool_output(&output.stdout);
    let stderr = ide_core::output_encoding::decode_tool_output(&output.stderr);
    if !output.status.success() {
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        return Err(if detail.is_empty() {
            format!("`cursor-agent {sub}` exited with {}", output.status)
        } else {
            detail.to_owned()
        });
    }
    Ok(stdout)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedStatus {
    pub authenticated: Option<bool>,
    pub account: Option<String>,
    pub tier: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedAbout {
    pub version: Option<String>,
    pub tier: Option<String>,
    pub account: Option<String>,
}

fn extract_json_object(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed)
        && v.is_object()
    {
        return Some(v);
    }
    // Scan for a multi-line or trailing JSON object in case tips/spinners preceded it.
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && end >= start
        && let Ok(v) = serde_json::from_str::<Value>(&trimmed[start..=end])
        && v.is_object()
    {
        return Some(v);
    }
    None
}

fn normalize_text_field(val: Option<&str>) -> Option<String> {
    let s = val?.trim();
    if s.is_empty()
        || s.eq_ignore_ascii_case("unknown")
        || s.eq_ignore_ascii_case("not logged in")
        || s.eq_ignore_ascii_case("none")
        || s.eq_ignore_ascii_case("n/a")
    {
        return None;
    }
    Some(s.to_owned())
}

/// Parses output from `cursor-agent status --format json` (with text fallback).
pub(crate) fn parse_status_output(stdout: &str) -> ParsedStatus {
    if let Some(v) = extract_json_object(stdout) {
        let authenticated = v.get("isAuthenticated").and_then(Value::as_bool).or_else(|| {
            v.get("status").and_then(Value::as_str).and_then(|s| match s.to_ascii_lowercase().as_str() {
                "authenticated" | "logged_in" | "ok" => Some(true),
                "unauthenticated" | "logged_out" | "not_logged_in" => Some(false),
                _ => None,
            })
        });
        let account = ["email", "userEmail", "account", "username", "user"]
            .into_iter()
            .find_map(|k| normalize_text_field(v.get(k).and_then(Value::as_str)));
        let tier = ["subscriptionTier", "tier", "plan", "planName"]
            .into_iter()
            .find_map(|k| normalize_text_field(v.get(k).and_then(Value::as_str)));
        return ParsedStatus { authenticated, account, tier };
    }

    // Fallback for older CLI versions that ignore `--format json`.
    let lower = stdout.to_ascii_lowercase();
    let authenticated = if lower.contains("not logged in") || lower.contains("unauthenticated") {
        Some(false)
    } else if lower.contains("logged in") || lower.contains("authenticated") {
        Some(true)
    } else {
        None
    };
    ParsedStatus { authenticated, account: None, tier: None }
}

/// Parses output from `cursor-agent about --format json`.
pub(crate) fn parse_about_output(stdout: &str) -> ParsedAbout {
    let Some(v) = extract_json_object(stdout) else {
        return ParsedAbout::default();
    };
    let version = ["cliVersion", "version"]
        .into_iter()
        .find_map(|k| normalize_text_field(v.get(k).and_then(Value::as_str)));
    let tier = ["subscriptionTier", "tier", "plan"]
        .into_iter()
        .find_map(|k| normalize_text_field(v.get(k).and_then(Value::as_str)));
    let account = ["userEmail", "email", "account"]
        .into_iter()
        .find_map(|k| normalize_text_field(v.get(k).and_then(Value::as_str)));
    ParsedAbout { version, tier, account }
}

pub(crate) fn build_auth_status(provider_id: &str, status: &ParsedStatus, about: &ParsedAbout) -> AgentAuthStatus {
    let account = status.account.clone().or_else(|| about.account.clone());
    let tier = status.tier.clone().or_else(|| about.tier.clone());
    let authenticated = status.authenticated.unwrap_or_else(|| account.is_some());
    AgentAuthStatus {
        provider: provider_id.to_owned(),
        authenticated,
        tier: if authenticated { tier } else { None },
        account: if authenticated { account } else { None },
        version: about.version.clone(),
        can_logout: true,
        methods: default_auth_methods(),
        limits: Vec::new(),
    }
}

pub(crate) fn default_auth_methods() -> Vec<AgentAuthMethod> {
    vec![AgentAuthMethod {
        id: CURSOR_LOGIN_METHOD.to_owned(),
        name: "Log in with Cursor".to_owned(),
        description: Some("Sign in with your Cursor account in a browser".to_owned()),
    }]
}

/// Ensures `agentInfo` is populated on `initialize` responses from `cursor-agent acp`,
/// which omits `agentInfo` in some CLI builds.
pub(crate) fn enhance_initialize_result(result: &mut Value) {
    if let Some(obj) = result.as_object_mut()
        && obj.get("agentInfo").is_none_or(Value::is_null)
    {
        obj.insert("agentInfo".to_owned(), json!({ "name": "cursor-agent" }));
    }
}

fn rpc_to_tuple(e: RpcError) -> (i64, String, Option<Value>) {
    match e {
        RpcError::Server { code, message, data } => (code, message, data),
        other => (codes::INTERNAL_ERROR, other.to_string(), None),
    }
}

struct CursorShim {
    runtime: tokio::runtime::Handle,
    child: OnceLock<Peer>,
    client: OnceLock<Peer>,
}

impl CursorShim {
    fn child(&self) -> Result<&Peer, (i64, String, Option<Value>)> {
        self.child
            .get()
            .ok_or_else(|| (codes::INTERNAL_ERROR, "Cursor process not attached".to_owned(), None))
    }
}

impl Shim for CursorShim {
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

impl Handler for CursorShim {
    fn on_notification(&self, method: &str, params: Value) {
        if let Some(child) = self.child.get() {
            let _ = child.notify(method, params);
        }
    }

    fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        self.on_request_with_data(method, params).map_err(|(code, message, _)| (code, message))
    }

    fn on_request_with_data(&self, method: &str, params: Value) -> Result<Value, (i64, String, Option<Value>)> {
        let child = self.child()?.clone();
        let mut result: Value =
            self.runtime.block_on(child.request(method, params, None)).map_err(rpc_to_tuple)?;
        if method == "initialize" {
            enhance_initialize_result(&mut result);
        }
        Ok(result)
    }
}

/// Forwards agent → client requests (`session/request_permission`, `elicitation/create`, etc.)
/// and notifications (`session/update`) from `cursor-agent acp` straight to ThoughtWorks.
struct ChildBridge {
    shim: Arc<CursorShim>,
}

impl Handler for ChildBridge {
    fn on_notification(&self, method: &str, params: Value) {
        if let Some(client) = self.shim.client.get() {
            let _ = client.notify(method, params);
        }
    }

    fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        self.on_request_with_data(method, params).map_err(|(code, message, _)| (code, message))
    }

    fn on_request_with_data(&self, method: &str, params: Value) -> Result<Value, (i64, String, Option<Value>)> {
        let client = self
            .shim
            .client
            .get()
            .ok_or_else(|| (codes::INTERNAL_ERROR, "client not attached".to_owned(), None))?
            .clone();
        self.shim.runtime.block_on(client.request(method, params, None)).map_err(rpc_to_tuple)
    }
}
