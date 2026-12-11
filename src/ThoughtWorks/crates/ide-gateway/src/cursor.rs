//! Cursor OAuth PKCE login and upstream execution for Model Gateway (unlocked by official
//! plugin `thoughtworks.cursor-provider`).
//!
//! At most one Cursor [`ModelProvider`] (`https://api2.cursor.sh`) may be bound at a time;
//! binding another account requires unbinding the existing Cursor provider first.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use ide_core::{IdeError, IdeResult, error::ErrorKind};
use parking_lot::Mutex;
use reqwest::{Client, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::timeout_at;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{CursorLoginPoll, CursorLoginStart, ModelProtocol, ModelProvider, ProviderProbe};

pub const CURSOR_BASE_URL: &str = "https://api2.cursor.sh";
const CURSOR_LOGIN_PAGE: &str = "https://cursor.com/loginDeepControl";
const CURSOR_POLL_URL: &str = "https://api2.cursor.sh/auth/poll";
const CURSOR_PROFILE_URL: &str = "https://api2.cursor.sh/auth/full_stripe_profile";
const CURSOR_ME_URL: &str = "https://www.cursor.com/api/auth/me";
const LOGIN_SESSION_TTL: Duration = Duration::from_secs(300);
const POLL_HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const PROFILE_HTTP_TIMEOUT: Duration = Duration::from_secs(6);
const MODEL_DISCOVER_TIMEOUT: Duration = Duration::from_secs(12);

/// Returns `true` when `provider.base_url` targets Cursor's API (`api2.cursor.sh` / `*.cursor.sh`).
pub(crate) fn is_cursor_provider(provider: &ModelProvider) -> bool {
    let Ok(url) = Url::parse(&provider.base_url) else {
        return false;
    };
    url.host_str().is_some_and(|h| {
        let lower = h.to_ascii_lowercase();
        lower == "api2.cursor.sh" || lower == "cursor.sh" || lower.ends_with(".cursor.sh")
    })
}

/// Returns `true` when `key` looks like a Cursor OAuth JWT (`header.payload.signature`).
pub(crate) fn is_jwt_token(key: &str) -> bool {
    let trimmed = key.trim();
    trimmed.starts_with("eyJ") && trimmed.matches('.').count() == 2
}

struct LoginSession {
    verifier: String,
    created: Instant,
}

/// In-memory manager of active PKCE browser OAuth sessions for adding Cursor accounts one by one.
#[derive(Default)]
pub(crate) struct CursorLoginManager {
    sessions: Mutex<HashMap<String, LoginSession>>,
}

impl CursorLoginManager {
    pub fn start(&self, open_browser: bool) -> IdeResult<CursorLoginStart> {
        let mut sessions = self.sessions.lock();
        let now = Instant::now();
        sessions.retain(|_, s| now.duration_since(s.created) < LOGIN_SESSION_TTL);

        let session_id = Uuid::new_v4().to_string();
        let verifier = generate_pkce_verifier();
        let challenge = pkce_challenge(&verifier);
        let login_url = build_login_url(&session_id, &challenge);

        sessions.insert(session_id.clone(), LoginSession { verifier, created: now });
        drop(sessions);

        if open_browser {
            let _ = open::that_detached(&login_url);
        }

        Ok(CursorLoginStart { session_id, login_url })
    }

    pub fn cancel(&self, session_id: &str) {
        self.sessions.lock().remove(session_id);
    }

    pub async fn poll(&self, client: &Client, session_id: &str) -> IdeResult<CursorLoginPoll> {
        let verifier = {
            let mut sessions = self.sessions.lock();
            let Some(session) = sessions.get(session_id) else {
                return Ok(CursorLoginPoll::Failed {
                    error: "Cursor login session expired or was cancelled.".into(),
                });
            };
            if session.created.elapsed() >= LOGIN_SESSION_TTL {
                sessions.remove(session_id);
                return Ok(CursorLoginPoll::Failed {
                    error: "Cursor login timed out. Start a new sign-in attempt.".into(),
                });
            }
            session.verifier.clone()
        };

        let mut poll_url = Url::parse(CURSOR_POLL_URL).expect("static Cursor poll URL");
        poll_url.query_pairs_mut().append_pair("uuid", session_id).append_pair("verifier", &verifier);

        let resp = match tokio::time::timeout(POLL_HTTP_TIMEOUT, client.get(poll_url).send()).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                return Ok(CursorLoginPoll::Failed {
                    error: format!("Failed to reach Cursor authentication service: {e}"),
                });
            }
            Err(_) => return Ok(CursorLoginPoll::Pending),
        };

        let status = resp.status().as_u16();
        if matches!(status, 202 | 204 | 404) {
            return Ok(CursorLoginPoll::Pending);
        }
        if !resp.status().is_success() {
            let detail = resp.text().await.unwrap_or_default();
            let detail = detail.trim();
            if status == 400 && detail.to_ascii_lowercase().contains("pending") {
                return Ok(CursorLoginPoll::Pending);
            }
            self.sessions.lock().remove(session_id);
            return Ok(CursorLoginPoll::Failed {
                error: if detail.is_empty() {
                    format!("Cursor login failed with HTTP {status}")
                } else {
                    format!("Cursor login failed (HTTP {status}): {detail}")
                },
            });
        }

        let body: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => return Ok(CursorLoginPoll::Pending),
        };
        let Some(access_token) = body
            .get("accessToken")
            .or_else(|| body.get("access_token"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        else {
            return Ok(CursorLoginPoll::Pending);
        };

        let auth_id = body
            .get("authId")
            .or_else(|| body.get("auth_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        self.sessions.lock().remove(session_id);

        let (jwt_email, jwt_sub) = parse_jwt_identity(&access_token);
        let (profile_email, tier) = fetch_cursor_profile(client, &access_token).await;
        let account = profile_email.or(jwt_email);
        let auth_id = auth_id.or(jwt_sub);

        let models = match probe_models_with_key(&access_token, MODEL_DISCOVER_TIMEOUT).await {
            Ok(found) if !found.models.is_empty() => found.models,
            _ => default_cursor_models(),
        };

        let suggested_name = build_suggested_name(account.as_deref(), tier.as_deref(), auth_id.as_deref());

        Ok(CursorLoginPoll::Completed {
            access_token,
            account,
            tier,
            auth_id,
            suggested_name,
            base_url: CURSOR_BASE_URL.to_owned(),
            models,
        })
    }
}

pub(crate) fn generate_pkce_verifier() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub(crate) fn build_login_url(uuid: &str, challenge: &str) -> String {
    let mut url = Url::parse(CURSOR_LOGIN_PAGE).expect("static Cursor login URL");
    url.query_pairs_mut()
        .append_pair("challenge", challenge)
        .append_pair("uuid", uuid)
        .append_pair("mode", "login")
        .append_pair("redirectTarget", "cli")
        .append_pair("supportsSelectedTeamLogin", "true");
    url.into()
}

pub(crate) fn parse_jwt_identity(token: &str) -> (Option<String>, Option<String>) {
    let mut parts = token.split('.');
    let Some(_header) = parts.next() else { return (None, None) };
    let Some(payload) = parts.next() else { return (None, None) };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload) else { return (None, None) };
    let Ok(json) = serde_json::from_slice::<Value>(&bytes) else { return (None, None) };
    let email = ["email", "user_email", "preferred_username"]
        .into_iter()
        .find_map(|k| json.get(k).and_then(Value::as_str).map(str::trim).filter(|s| s.contains('@')).map(str::to_owned));
    let sub = json.get("sub").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    (email, sub)
}

fn build_suggested_name(account: Option<&str>, tier: Option<&str>, auth_id: Option<&str>) -> String {
    match (account, tier) {
        (Some(email), Some(tier)) => format!("Cursor ({email} · {tier})"),
        (Some(email), None) => format!("Cursor ({email})"),
        (None, Some(tier)) => format!("Cursor ({tier})"),
        (None, None) => {
            if let Some(id) = auth_id {
                let short: String = id.chars().rev().take(6).collect::<String>().chars().rev().collect();
                format!("Cursor ({short})")
            } else {
                "Cursor Account".to_owned()
            }
        }
    }
}

fn normalize_tier(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("unknown") || s.eq_ignore_ascii_case("none") {
        return None;
    }
    let normalized = match s.to_ascii_lowercase().as_str() {
        "pro" => "Pro",
        "pro_plus" | "pro+" => "Pro+",
        "ultra" => "Ultra",
        "business" => "Business",
        "enterprise" => "Enterprise",
        "free" | "free_trial" => "Free",
        _ => return Some(s.to_owned()),
    };
    Some(normalized.to_owned())
}

async fn fetch_cursor_profile(client: &Client, access_token: &str) -> (Option<String>, Option<String>) {
    let bearer = format!("Bearer {access_token}");
    let mut email: Option<String> = None;
    let mut tier: Option<String> = None;

    if let Ok(Ok(resp)) = tokio::time::timeout(
        PROFILE_HTTP_TIMEOUT,
        client.get(CURSOR_PROFILE_URL).header("authorization", &bearer).send(),
    )
    .await
        && resp.status().is_success()
        && let Ok(v) = resp.json::<Value>().await
    {
        email = ["email", "userEmail", "customerEmail"]
            .into_iter()
            .find_map(|k| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| s.contains('@')).map(str::to_owned));
        tier = ["membershipType", "subscriptionTier", "plan", "tier"]
            .into_iter()
            .find_map(|k| normalize_tier(v.get(k).and_then(Value::as_str)));
    }

    if email.is_none()
        && let Ok(Ok(resp)) = tokio::time::timeout(
            PROFILE_HTTP_TIMEOUT,
            client.get(CURSOR_ME_URL).header("authorization", &bearer).send(),
        )
        .await
        && resp.status().is_success()
        && let Ok(v) = resp.json::<Value>().await
    {
        email = ["email", "userEmail"]
            .into_iter()
            .find_map(|k| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| s.contains('@')).map(str::to_owned));
    }

    (email, tier)
}

pub(crate) fn default_cursor_models() -> Vec<String> {
    vec![
        "auto".into(),
        "claude-4-sonnet".into(),
        "claude-4-opus".into(),
        "gpt-5".into(),
        "composer-1".into(),
    ]
}

fn find_cursor_agent_binary() -> IdeResult<PathBuf> {
    let path = ide_core::process::host_var_os("PATH")
        .or_else(|| ide_core::process::shell_env().find(|(k, _)| *k == "PATH").map(|(_, v)| v.to_owned()))
        .unwrap_or_default();
    let search = ide_core::process::with_user_path(&path);
    for name in ["cursor-agent", "agent"] {
        if let Some(found) = ide_core::process::find_executable(name, &search) {
            return Ok(found);
        }
    }
    Err(IdeError::unavailable(
        "Cursor CLI (`cursor-agent`) was not found on PATH. Install Cursor CLI to probe models and route Cursor accounts.",
    ))
}

/// Applies ONLY this Cursor provider's credential and safe HTTP(S) proxy env to `cursor-agent`.
fn configure_cursor_command(cmd: &mut tokio::process::Command, key: &str) {
    ide_core::process::prepare(cmd.as_std_mut());
    for (k, v) in ide_core::process::shell_env() {
        let key_str = k.to_string_lossy();
        // Never inherit global Cursor credentials or non-HTTP(S) proxies that break Node's global-agent.
        if key_str.eq_ignore_ascii_case("CURSOR_API_KEY") || key_str.eq_ignore_ascii_case("CURSOR_AUTH_TOKEN") {
            continue;
        }
        if matches!(
            key_str.to_ascii_uppercase().as_str(),
            "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "GLOBAL_AGENT_HTTP_PROXY" | "GLOBAL_AGENT_HTTPS_PROXY"
        ) {
            let val_str = v.to_string_lossy();
            let trimmed = val_str.trim();
            if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
                continue;
            }
        }
        cmd.env(k, v);
    }
    cmd.env_remove("CURSOR_API_KEY").env_remove("CURSOR_AUTH_TOKEN").env("NO_OPEN_BROWSER", "1");
    // Honor IDE Settings › HTTP Proxy › Agent scope (skipping non-HTTP(S) schemes that break Node's global-agent).
    for (k, v) in ide_core::proxy_settings::proxy().child_env_for_scope(ide_core::proxy_settings::ProxyScope::Agent) {
        match v {
            None => {
                cmd.env_remove(&k);
            }
            Some(val) => {
                let key_str = k.to_string_lossy();
                let is_proxy_url = matches!(
                    key_str.to_ascii_uppercase().as_str(),
                    "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY"
                );
                if is_proxy_url {
                    let val_str = val.to_string_lossy();
                    let trimmed = val_str.trim();
                    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
                        cmd.env_remove(&k);
                        continue;
                    }
                }
                cmd.env(&k, &val);
            }
        }
    }
    if is_jwt_token(key) {
        cmd.env("CURSOR_AUTH_TOKEN", key.trim());
    } else {
        cmd.env("CURSOR_API_KEY", key.trim());
    }
}

/// Strips ANSI CSI/OSC escape sequences so CLI model listings parse cleanly.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' || (ch == '\x1b' && chars.peek() == Some(&'\\')) {
                            if ch == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parses model IDs from `cursor-agent models` output (e.g. `claude-4-sonnet - Claude 4 Sonnet`).
pub(crate) fn parse_cursor_models_output(stdout: &str) -> Vec<String> {
    let clean = strip_ansi(stdout);
    let mut models = BTreeSet::new();
    for raw_line in clean.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with("Tip:")
            || line.starts_with("Available")
            || line.starts_with("Loading")
            || line.starts_with("Error")
            || line.starts_with("Warning")
            || line.starts_with('⚠')
            || line.starts_with('-')
            || line.starts_with('=')
        {
            continue;
        }
        // `cursor-agent models` prints lines like `claude-4-sonnet - Claude 4 Sonnet (default)`
        // or bulleted `- claude-4-sonnet - ...`
        let candidate = line
            .trim_start_matches(['*', '•', '▸', '>', ' '])
            .split(" - ")
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .trim();
        if !candidate.is_empty()
            && candidate.len() <= 128
            && candidate.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
            && candidate.bytes().any(|b| b.is_ascii_alphabetic())
            && !matches!(
                candidate.to_ascii_lowercase().as_str(),
                "id" | "model" | "models" | "name" | "default" | "current" | "tip" | "note" | "use"
            )
        {
            models.insert(candidate.to_owned());
        }
    }
    models.into_iter().collect()
}

/// Probes available models for a Cursor provider using its isolated authorization key.
pub(crate) async fn probe_models_with_key(key: &str, timeout: Duration) -> IdeResult<ProviderProbe> {
    let started = Instant::now();
    let binary = find_cursor_agent_binary()?;
    let mut cmd = tokio::process::Command::new(&binary);
    configure_cursor_command(&mut cmd, key);
    cmd.arg("models")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| IdeError::new(ErrorKind::TimedOut, "Cursor model discovery timed out"))?
        .map_err(|e| IdeError::unavailable(format!("Failed to run cursor-agent models: {e}")))?;

    let stdout = ide_core::output_encoding::decode_tool_output(&output.stdout);
    let stderr = ide_core::output_encoding::decode_tool_output(&output.stderr);
    if !output.status.success() {
        let detail = if !stderr.trim().is_empty() { stderr.trim() } else { stdout.trim() };
        return Err(IdeError::new(
            ErrorKind::Protocol,
            if detail.is_empty() {
                format!("cursor-agent models exited with {}", output.status)
            } else {
                detail.to_owned()
            },
        ));
    }

    let models = parse_cursor_models_output(&stdout);
    Ok(ProviderProbe { models, latency_ms: started.elapsed().as_millis() as u64 })
}

/// An attached base64 image decoded from an OpenAI / Responses / Anthropic request body so it can
/// be materialized in the isolated scratch workspace for CLI-backed providers (Cursor / Kiro).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExtractedImage {
    pub filename: String,
    pub bytes: Vec<u8>,
}

/// Flattened text prompt, declared tool names, and decoded attached images extracted from a request.
pub(crate) struct PromptBundle {
    pub prompt: String,
    pub allowed_tools: Vec<String>,
    pub images: Vec<ExtractedImage>,
}

const MAX_EXTRACTED_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Converts OpenAI Chat Completions, OpenAI Responses, or Anthropic Messages JSON bodies into
/// a plain text prompt suitable for `cursor-agent --print --mode ask`, together with the
/// declared tool names (if any) so structured tool calls can be parsed back out.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn prompt_from_request(protocol: ModelProtocol, body: &Value) -> IdeResult<(String, Vec<String>)> {
    let bundle = prompt_bundle_from_request(protocol, body)?;
    Ok((bundle.prompt, bundle.allowed_tools))
}

/// Same as [`prompt_from_request`], also returning decoded inline images for scratch materialization.
pub(crate) fn prompt_bundle_from_request(protocol: ModelProtocol, body: &Value) -> IdeResult<PromptBundle> {
    let mut sections: Vec<String> = Vec::new();
    let mut images: Vec<ExtractedImage> = Vec::new();
    let tool_names = extract_tool_names(body);
    if !tool_names.is_empty()
        && let Some(tools) = body.get("tools").and_then(Value::as_array)
    {
        let mut tool_docs = String::from(
            "Available tools (you do NOT have direct filesystem/shell access in this mode; to invoke one of the client's tools, emit one or more blocks in this exact format and nothing else after them):\n\
             <thoughtworks_tool_call>{\"name\":\"TOOL_NAME\",\"arguments\":{...}}</thoughtworks_tool_call>\n\
             If no tool is needed, reply normally in plain text.\n\nTools:\n",
        );
        for tool in tools {
            let (name, desc, params) = if let Some(func) = tool.get("function") {
                (
                    func.get("name").and_then(Value::as_str),
                    func.get("description").and_then(Value::as_str).unwrap_or_default(),
                    func.get("parameters"),
                )
            } else {
                (
                    tool.get("name").and_then(Value::as_str),
                    tool.get("description").and_then(Value::as_str).unwrap_or_default(),
                    tool.get("input_schema").or_else(|| tool.get("parameters")),
                )
            };
            if let Some(name) = name {
                tool_docs.push_str(&format!("- {name}: {desc}"));
                if let Some(p) = params {
                    tool_docs.push_str(&format!(" | schema: {p}"));
                }
                tool_docs.push('\n');
            }
        }
        sections.push(tool_docs);
    }

    match protocol {
        ModelProtocol::Anthropic => {
            if let Some(sys) = body.get("system") {
                let text = flatten_content_with_images(sys, &mut images);
                if !text.is_empty() {
                    sections.push(format!("System:\n{text}"));
                }
            }
            if let Some(messages) = body.get("messages").and_then(Value::as_array) {
                for msg in messages {
                    let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
                    let text = msg
                        .get("content")
                        .map(|v| flatten_content_with_images(v, &mut images))
                        .unwrap_or_default();
                    if !text.is_empty() {
                        sections.push(format!("{role}:\n{text}"));
                    }
                }
            }
        }
        ModelProtocol::OpenAi | ModelProtocol::Gemini => {
            if let Some(instructions) = body.get("instructions").and_then(Value::as_str)
                && !instructions.trim().is_empty()
            {
                sections.push(format!("System:\n{}", instructions.trim()));
            }
            if let Some(messages) = body.get("messages").and_then(Value::as_array) {
                for msg in messages {
                    let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
                    let mut parts = Vec::new();
                    if let Some(text) = msg
                        .get("content")
                        .map(|v| flatten_content_with_images(v, &mut images))
                        .filter(|t| !t.is_empty())
                    {
                        parts.push(text);
                    }
                    if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                        for call in calls {
                            let name = call.pointer("/function/name").and_then(Value::as_str).unwrap_or("tool");
                            let args = call.pointer("/function/arguments").and_then(Value::as_str).unwrap_or("{}");
                            let id = call.get("id").and_then(Value::as_str).unwrap_or_default();
                            parts.push(format!("[tool_call id={id} name={name} arguments={args}]"));
                        }
                    }
                    if !parts.is_empty() {
                        let label = if role == "tool" {
                            let call_id = msg.get("tool_call_id").and_then(Value::as_str).unwrap_or_default();
                            format!("tool(tool_call_id={call_id})")
                        } else {
                            role.to_owned()
                        };
                        sections.push(format!("{label}:\n{}", parts.join("\n")));
                    }
                }
            } else if let Some(input) = body.get("input") {
                let text = flatten_content_with_images(input, &mut images);
                if !text.is_empty() {
                    sections.push(text);
                }
            }
        }
    }

    if !images.is_empty() {
        let names = images.iter().map(|i| i.filename.as_str()).collect::<Vec<_>>().join(", ");
        sections.insert(
            0,
            format!(
                "Attached image files are saved in your current workspace directory: {names}. Inspect them directly when answering."
            ),
        );
    }

    let joined = sections.join("\n\n").trim().to_owned();
    if joined.is_empty() {
        return Err(IdeError::invalid("request contains no text messages"));
    }
    Ok(PromptBundle { prompt: joined, allowed_tools: tool_names, images })
}

fn extract_tool_names(body: &Value) -> Vec<String> {
    body.get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            t.pointer("/function/name")
                .or_else(|| t.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Extracts validated `<thoughtworks_tool_call>...</thoughtworks_tool_call>` blocks when
/// the caller supplied tool definitions, returning remaining text and parsed calls.
pub(crate) fn extract_tool_calls(text: &str, allowed_tools: &[String]) -> (String, Vec<ParsedToolCall>) {
    if allowed_tools.is_empty() || !text.contains("<thoughtworks_tool_call>") {
        return (text.to_owned(), Vec::new());
    }
    const OPEN: &str = "<thoughtworks_tool_call>";
    const CLOSE: &str = "</thoughtworks_tool_call>";
    let mut remaining = String::with_capacity(text.len());
    let mut calls = Vec::new();
    let mut rest = text;

    while let Some(start) = rest.find(OPEN) {
        remaining.push_str(&rest[..start]);
        let after_open = &rest[start + OPEN.len()..];
        let Some(end) = after_open.find(CLOSE) else {
            remaining.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let raw_json = after_open[..end].trim();
        let mut matched = false;
        if let Ok(val) = serde_json::from_str::<Value>(raw_json)
            && let Some(name) = val.get("name").and_then(Value::as_str)
            && allowed_tools.iter().any(|t| t == name)
        {
            let arguments = match val.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "{}".to_owned(),
            };
            calls.push(ParsedToolCall {
                id: format!("call_{}", Uuid::new_v4().simple()),
                name: name.to_owned(),
                arguments,
            });
            matched = true;
        }
        if !matched {
            remaining.push_str(&rest[start..start + OPEN.len() + end + CLOSE.len()]);
        }
        rest = &after_open[end + CLOSE.len()..];
    }
    remaining.push_str(rest);
    (remaining.trim().to_owned(), calls)
}

fn image_ext_for_mime(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        "image/svg+xml" => Some("svg"),
        _ => None,
    }
}

fn decode_data_uri_image(uri: &str, images: &mut Vec<ExtractedImage>) -> Option<String> {
    use base64::Engine as _;
    let rest = uri.strip_prefix("data:")?;
    let (mime, b64) = rest.split_once(";base64,")?;
    let ext = image_ext_for_mime(mime)?;
    if b64.is_empty() || b64.len() > MAX_EXTRACTED_IMAGE_BYTES * 2 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_EXTRACTED_IMAGE_BYTES {
        return None;
    }
    let filename = format!("attached-image-{}.{ext}", images.len() + 1);
    images.push(ExtractedImage { filename: filename.clone(), bytes });
    Some(format!("[Attached image: {filename}]"))
}

fn extract_image_part(map: &serde_json::Map<String, Value>, images: &mut Vec<ExtractedImage>) -> Option<String> {
    use base64::Engine as _;
    let kind = map.get("type").and_then(Value::as_str);
    match kind {
        Some("image_url" | "input_image") => {
            let url = map
                .get("image_url")
                .and_then(|v| v.as_str().or_else(|| v.get("url").and_then(Value::as_str)))?;
            decode_data_uri_image(url, images).or_else(|| Some(format!("[Image URL: {url}]")))
        }
        Some("image") => {
            if let Some(source) = map.get("source").and_then(Value::as_object)
                && source.get("type").and_then(Value::as_str) == Some("base64")
                && let (Some(mime), Some(data)) = (
                    source.get("media_type").and_then(Value::as_str),
                    source.get("data").and_then(Value::as_str),
                )
                && let Some(ext) = image_ext_for_mime(mime)
                && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.trim())
                && !bytes.is_empty()
                && bytes.len() <= MAX_EXTRACTED_IMAGE_BYTES
            {
                let filename = format!("attached-image-{}.{ext}", images.len() + 1);
                images.push(ExtractedImage { filename: filename.clone(), bytes });
                return Some(format!("[Attached image: {filename}]"));
            }
            None
        }
        _ => None,
    }
}

fn flatten_content_with_images(value: &Value, images: &mut Vec<ExtractedImage>) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.clone()),
                Value::Object(map) => {
                    if let Some(img_marker) = extract_image_part(map, images) {
                        Some(img_marker)
                    } else if let Some(text) = map.get("text").and_then(Value::as_str) {
                        Some(text.to_owned())
                    } else if let Some(content) = map.get("content") {
                        let inner = flatten_content_with_images(content, images);
                        (!inner.is_empty()).then_some(inner)
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(map) => {
            if let Some(img_marker) = extract_image_part(map, images) {
                img_marker
            } else if let Some(text) = map.get("text").and_then(Value::as_str) {
                text.to_owned()
            } else if let Some(content) = map.get("content") {
                flatten_content_with_images(content, images)
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

pub(crate) fn write_scratch_images(dir: &std::path::Path, images: &[ExtractedImage]) -> Result<(), CursorExecError> {
    for img in images {
        let dest = dir.join(&img.filename);
        std::fs::write(&dest, &img.bytes).map_err(|e| CursorExecError {
            status: 500,
            message: format!("failed to write attached image {}: {e}", img.filename),
        })?;
    }
    Ok(())
}

pub(crate) struct CursorCompletion {
    pub text: String,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

pub(crate) struct CursorExecError {
    pub status: u16,
    pub message: String,
}

/// Runs a single isolated `cursor-agent --print` completion using the provider's saved credential.
pub(crate) async fn run_completion(
    key: &str,
    model: &str,
    prompt: &str,
    images: &[ExtractedImage],
    deadline: tokio::time::Instant,
    cancel: &CancellationToken,
) -> Result<CursorCompletion, CursorExecError> {
    let binary = find_cursor_agent_binary().map_err(|e| CursorExecError { status: 503, message: e.message })?;
    let scratch = tempfile::tempdir()
        .map_err(|e| CursorExecError { status: 500, message: format!("failed to create scratch workspace: {e}") })?;
    write_scratch_images(scratch.path(), images)?;

    let mut cmd = tokio::process::Command::new(&binary);
    configure_cursor_command(&mut cmd, key);
    cmd.args([
        "--print",
        "--trust",
        "--output-format",
        "stream-json",
        "--stream-partial-output",
        "--mode",
        "ask",
        "--model",
        model,
        "--workspace",
    ])
    .arg(scratch.path())
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| CursorExecError { status: 502, message: format!("failed to launch cursor-agent: {e}") })?;

    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CursorExecError { status: 502, message: "cursor-agent stdout unavailable".into() })?;
    let stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        if let Some(mut err) = stderr {
            use tokio::io::AsyncReadExt;
            let _ = err.read_to_string(&mut buf).await;
        }
        buf
    });

    let mut reader = BufReader::new(stdout).lines();
    let mut accumulated = String::new();
    let mut final_result: Option<String> = None;
    let mut stream_error: Option<String> = None;
    let mut input_tokens: Option<u64> = None;
    let mut output_tokens: Option<u64> = None;

    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(CursorExecError { status: 503, message: "gateway stopped".into() });
            }
            line = timeout_at(deadline, reader.next_line()) => match line {
                Ok(Ok(l)) => l,
                Ok(Err(e)) => {
                    let _ = child.kill().await;
                    return Err(CursorExecError { status: 502, message: format!("cursor-agent read failed: {e}") });
                }
                Err(_) => {
                    let _ = child.kill().await;
                    return Err(CursorExecError { status: 504, message: "cursor-agent request timed out".into() });
                }
            }
        };
        let Some(line) = next else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Value>(trimmed) {
            let kind = event.get("type").and_then(Value::as_str).unwrap_or_default();
            match kind {
                "assistant" => {
                    if let Some(parts) = event.pointer("/message/content").and_then(Value::as_array) {
                        let chunk: String = parts
                            .iter()
                            .filter_map(|p| p.get("text").and_then(Value::as_str))
                            .collect();
                        if !chunk.is_empty() {
                            if event.get("timestamp_ms").is_none() && !accumulated.is_empty() {
                                // Final complete assistant message supersedes incremental deltas.
                                accumulated = chunk;
                            } else {
                                accumulated.push_str(&chunk);
                            }
                        }
                    } else if let Some(text) = event.get("text").and_then(Value::as_str) {
                        accumulated.push_str(text);
                    }
                }
                "result" => {
                    if event.get("is_error").and_then(Value::as_bool) == Some(true) {
                        stream_error = event
                            .get("result")
                            .or_else(|| event.get("error"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                    } else if let Some(res) = event.get("result").and_then(Value::as_str) {
                        final_result = Some(res.to_owned());
                    }
                    if let Some(usage) = event.get("usage") {
                        input_tokens = usage
                            .get("input_tokens")
                            .or_else(|| usage.get("prompt_tokens"))
                            .and_then(Value::as_u64);
                        output_tokens = usage
                            .get("output_tokens")
                            .or_else(|| usage.get("completion_tokens"))
                            .and_then(Value::as_u64);
                    }
                }
                "error" => {
                    stream_error = event
                        .get("message")
                        .or_else(|| event.get("error"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    let exit = tokio::select! {
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            return Err(CursorExecError { status: 503, message: "gateway stopped".into() });
        }
        r = timeout_at(deadline, child.wait()) => match r {
            Ok(Ok(status)) => status,
            Ok(Err(e)) => return Err(CursorExecError { status: 502, message: format!("cursor-agent wait failed: {e}") }),
            Err(_) => {
                let _ = child.kill().await;
                return Err(CursorExecError { status: 504, message: "cursor-agent request timed out".into() });
            }
        }
    };
    let stderr_text = stderr_task.await.unwrap_or_default();

    if let Some(err) = stream_error {
        return Err(classify_cursor_error(&err));
    }
    if !exit.success() {
        let detail = if !stderr_text.trim().is_empty() {
            stderr_text.trim().to_owned()
        } else if !accumulated.trim().is_empty() {
            accumulated.trim().to_owned()
        } else {
            format!("cursor-agent exited with {exit}")
        };
        return Err(classify_cursor_error(&detail));
    }

    let text = match final_result {
        Some(res) if !res.is_empty() => res,
        _ => accumulated,
    };

    Ok(CursorCompletion { text, input_tokens, output_tokens })
}

pub(crate) fn classify_cursor_error(message: &str) -> CursorExecError {
    let lower = message.to_ascii_lowercase();
    let status = if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("quota")
        || lower.contains("too many requests")
        || lower.contains("usage limit")
    {
        429
    } else if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("unauthenticated")
        || lower.contains("invalid") && lower.contains("key")
        || lower.contains("not logged in")
        || lower.contains("authentication required")
    {
        401
    } else {
        502
    };
    CursorExecError { status, message: message.to_owned() }
}

/// Formats a [`CursorCompletion`] into an OpenAI Chat Completions, OpenAI Responses, or
/// Anthropic Messages response body (either JSON or SSE stream bytes).
pub(crate) fn format_completion_response(
    kind: &str,
    model: &str,
    stream: bool,
    completion: &CursorCompletion,
    allowed_tools: &[String],
) -> (&'static str, Bytes) {
    let id = format!("cursor-{}", Uuid::new_v4().simple());
    let created = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let input = completion.input_tokens.unwrap_or(0);
    let output = completion.output_tokens.unwrap_or(0);
    let (clean_text, tool_calls) = extract_tool_calls(&completion.text, allowed_tools);
    let has_tools = !tool_calls.is_empty();

    match (kind, stream) {
        ("messages", false) => {
            let mut content = Vec::new();
            if !clean_text.is_empty() || !has_tools {
                content.push(json!({ "type": "text", "text": clean_text }));
            }
            for tc in &tool_calls {
                let parsed_input: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                content.push(json!({
                    "type": "tool_use",
                    "id": tc.id,
                    "name": tc.name,
                    "input": parsed_input,
                }));
            }
            let body = json!({
                "id": format!("msg_{id}"),
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": content,
                "stop_reason": if has_tools { "tool_use" } else { "end_turn" },
                "stop_sequence": null,
                "usage": { "input_tokens": input, "output_tokens": output },
            });
            ("application/json", Bytes::from(body.to_string()))
        }
        ("messages", true) => {
            let msg_id = format!("msg_{id}");
            let mut sse = String::new();
            sse.push_str(&format!(
                "event: message_start\ndata: {}\n\n",
                json!({
                    "type": "message_start",
                    "message": {
                        "id": msg_id,
                        "type": "message",
                        "role": "assistant",
                        "model": model,
                        "content": [],
                        "stop_reason": null,
                        "stop_sequence": null,
                        "usage": { "input_tokens": input, "output_tokens": 0 }
                    }
                })
            ));
            let mut block_idx = 0usize;
            if !clean_text.is_empty() || !has_tools {
                sse.push_str(&format!(
                    "event: content_block_start\ndata: {}\n\n",
                    json!({ "type": "content_block_start", "index": block_idx, "content_block": { "type": "text", "text": "" } })
                ));
                if !clean_text.is_empty() {
                    sse.push_str(&format!(
                        "event: content_block_delta\ndata: {}\n\n",
                        json!({ "type": "content_block_delta", "index": block_idx, "delta": { "type": "text_delta", "text": clean_text } })
                    ));
                }
                sse.push_str(&format!(
                    "event: content_block_stop\ndata: {}\n\n",
                    json!({ "type": "content_block_stop", "index": block_idx })
                ));
                block_idx += 1;
            }
            for tc in &tool_calls {
                sse.push_str(&format!(
                    "event: content_block_start\ndata: {}\n\n",
                    json!({ "type": "content_block_start", "index": block_idx, "content_block": { "type": "tool_use", "id": tc.id, "name": tc.name, "input": {} } })
                ));
                sse.push_str(&format!(
                    "event: content_block_delta\ndata: {}\n\n",
                    json!({ "type": "content_block_delta", "index": block_idx, "delta": { "type": "input_json_delta", "partial_json": tc.arguments } })
                ));
                sse.push_str(&format!(
                    "event: content_block_stop\ndata: {}\n\n",
                    json!({ "type": "content_block_stop", "index": block_idx })
                ));
                block_idx += 1;
            }
            sse.push_str(&format!(
                "event: message_delta\ndata: {}\n\n",
                json!({
                    "type": "message_delta",
                    "delta": { "stop_reason": if has_tools { "tool_use" } else { "end_turn" }, "stop_sequence": null },
                    "usage": { "output_tokens": output }
                })
            ));
            sse.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
            ("text/event-stream", Bytes::from(sse))
        }
        ("responses", false) => {
            let body = json!({
                "id": format!("resp_{id}"),
                "object": "response",
                "created_at": created,
                "status": "completed",
                "model": model,
                "output": [{
                    "id": format!("msg_{id}"),
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": clean_text, "annotations": [] }]
                }],
                "usage": { "input_tokens": input, "output_tokens": output, "total_tokens": input + output }
            });
            ("application/json", Bytes::from(body.to_string()))
        }
        ("responses", true) => {
            let resp_id = format!("resp_{id}");
            let mut sse = String::new();
            sse.push_str(&format!(
                "event: response.output_text.delta\ndata: {}\n\n",
                json!({ "type": "response.output_text.delta", "delta": clean_text })
            ));
            sse.push_str(&format!(
                "event: response.completed\ndata: {}\n\n",
                json!({
                    "type": "response.completed",
                    "response": {
                        "id": resp_id,
                        "object": "response",
                        "status": "completed",
                        "model": model,
                        "output": [{
                            "type": "message",
                            "role": "assistant",
                            "content": [{ "type": "output_text", "text": clean_text }]
                        }],
                        "usage": { "input_tokens": input, "output_tokens": output, "total_tokens": input + output }
                    }
                })
            ));
            ("text/event-stream", Bytes::from(sse))
        }
        (_, false) => {
            let mut msg = json!({
                "role": "assistant",
                "content": if clean_text.is_empty() && has_tools { Value::Null } else { Value::String(clean_text) },
            });
            if has_tools {
                msg["tool_calls"] = Value::Array(
                    tool_calls
                        .iter()
                        .map(|tc| {
                            json!({
                                "id": tc.id,
                                "type": "function",
                                "function": { "name": tc.name, "arguments": tc.arguments }
                            })
                        })
                        .collect(),
                );
            }
            let body = json!({
                "id": format!("chatcmpl-{id}"),
                "object": "chat.completion",
                "created": created,
                "model": model,
                "choices": [{
                    "index": 0,
                    "message": msg,
                    "finish_reason": if has_tools { "tool_calls" } else { "stop" }
                }],
                "usage": {
                    "prompt_tokens": input,
                    "completion_tokens": output,
                    "total_tokens": input + output
                }
            });
            ("application/json", Bytes::from(body.to_string()))
        }
        (_, true) => {
            let chat_id = format!("chatcmpl-{id}");
            let mut sse = String::new();
            if !clean_text.is_empty() || !has_tools {
                sse.push_str(&format!(
                    "data: {}\n\n",
                    json!({
                        "id": chat_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{ "index": 0, "delta": { "role": "assistant", "content": clean_text }, "finish_reason": null }]
                    })
                ));
            }
            if has_tools {
                let tc_deltas: Vec<Value> = tool_calls
                    .iter()
                    .enumerate()
                    .map(|(idx, tc)| {
                        json!({
                            "index": idx,
                            "id": tc.id,
                            "type": "function",
                            "function": { "name": tc.name, "arguments": tc.arguments }
                        })
                    })
                    .collect();
                sse.push_str(&format!(
                    "data: {}\n\n",
                    json!({
                        "id": chat_id,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [{ "index": 0, "delta": { "role": "assistant", "tool_calls": tc_deltas }, "finish_reason": null }]
                    })
                ));
            }
            sse.push_str(&format!(
                "data: {}\n\n",
                json!({
                    "id": chat_id,
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model,
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": if has_tools { "tool_calls" } else { "stop" } }],
                    "usage": { "prompt_tokens": input, "completion_tokens": output, "total_tokens": input + output }
                })
            ));
            sse.push_str("data: [DONE]\n\n");
            ("text/event-stream", Bytes::from(sse))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_and_login_url_are_valid() {
        let verifier = generate_pkce_verifier();
        assert_eq!(verifier.len(), 43);
        let challenge = pkce_challenge(&verifier);
        assert_eq!(challenge.len(), 43);
        let url = build_login_url("test-uuid-123", &challenge);
        assert!(url.starts_with("https://cursor.com/loginDeepControl?"));
        assert!(url.contains("uuid=test-uuid-123"));
        assert!(url.contains(&format!("challenge={challenge}")));
        assert!(url.contains("redirectTarget=cli"));
    }

    #[test]
    fn detects_cursor_provider_and_jwt_vs_api_key() {
        let p = ModelProvider {
            id: "c1".into(),
            name: "Cursor 1".into(),
            protocol: ModelProtocol::OpenAi,
            base_url: "https://api2.cursor.sh".into(),
            enabled: true,
            models: vec![],
            has_api_key: true,
        };
        assert!(is_cursor_provider(&p));

        let payload = URL_SAFE_NO_PAD.encode(r#"{"email":"alice@example.com","sub":"auth0|12345"}"#);
        let jwt = format!("eyJhbGciOiJIUzI1NiJ9.{payload}.sig");
        assert!(is_jwt_token(&jwt));
        assert!(!is_jwt_token("key_abc123"));
        assert_eq!(parse_jwt_identity(&jwt), (Some("alice@example.com".into()), Some("auth0|12345".into())));
    }

    #[test]
    fn parses_cursor_models_output_and_strips_ansi() {
        let raw = "\x1b[36mAvailable models:\x1b[0m\n\
                   Tip: use --model\n\
                   auto - Auto (default)\n\
                   claude-4-sonnet - Claude 4 Sonnet\n\
                   gpt-5 - GPT-5\n";
        let models = parse_cursor_models_output(raw);
        assert_eq!(models, vec!["auto", "claude-4-sonnet", "gpt-5"]);
    }

    #[test]
    fn formats_suggested_provider_names() {
        assert_eq!(
            build_suggested_name(Some("alice@example.com"), Some("Pro"), None),
            "Cursor (alice@example.com · Pro)"
        );
        assert_eq!(build_suggested_name(Some("bob@example.com"), None, None), "Cursor (bob@example.com)");
        assert_eq!(build_suggested_name(None, None, Some("auth0|987654321")), "Cursor (654321)");
    }

    #[test]
    fn classifies_auth_and_rate_limit_errors_for_failover() {
        assert_eq!(classify_cursor_error("HTTP 429 rate limit exceeded").status, 429);
        assert_eq!(classify_cursor_error("The provided API key is invalid").status, 401);
        assert_eq!(classify_cursor_error("Authentication required").status, 401);
        assert_eq!(classify_cursor_error("unexpected crash").status, 502);
    }

    #[test]
    fn login_manager_starts_and_cancels_sessions() {
        let mgr = CursorLoginManager::default();
        let started = mgr.start(false).unwrap();
        assert!(!started.session_id.is_empty());
        assert!(started.login_url.contains(&started.session_id));
        mgr.cancel(&started.session_id);
        assert!(mgr.sessions.lock().is_empty());
    }

    #[test]
    fn parses_thought_agent_tool_calls_and_formats_openai_sse() {
        let req = json!({
            "messages": [
                { "role": "system", "content": "You are ThoughtWorker." },
                { "role": "user", "content": "Read Cargo.toml" }
            ],
            "tools": [
                { "type": "function", "function": { "name": "read_file", "description": "Read a file", "parameters": { "type": "object" } } }
            ]
        });
        let (prompt, tools) = prompt_from_request(ModelProtocol::OpenAi, &req).unwrap();
        assert_eq!(tools, vec!["read_file"]);
        assert!(prompt.contains("<thoughtworks_tool_call>"));

        let completion = CursorCompletion {
            text: "Let me check.\n<thoughtworks_tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"Cargo.toml\"}}</thoughtworks_tool_call>".into(),
            input_tokens: Some(12),
            output_tokens: Some(8),
        };
        let (ct, bytes) = format_completion_response("chat", "auto", true, &completion, &tools);
        assert_eq!(ct, "text/event-stream");
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains("\"name\":\"read_file\""));
        assert!(body.contains("\"finish_reason\":\"tool_calls\""));
    }

    #[test]
    fn config_validation_allows_at_most_one_cursor_provider() {
        let mk = |id: &str| ModelProvider {
            id: id.into(),
            name: format!("Cursor {id}"),
            protocol: ModelProtocol::OpenAi,
            base_url: CURSOR_BASE_URL.into(),
            enabled: true,
            models: vec![],
            has_api_key: true,
        };
        let one = crate::GatewayConfig { providers: vec![mk("c1")], ..Default::default() };
        assert!(crate::config::validate(&one).is_ok());

        let two = crate::GatewayConfig { providers: vec![mk("c1"), mk("c2")], ..Default::default() };
        let err = crate::config::validate(&two).unwrap_err();
        assert!(err.message.contains("only one Cursor provider"), "unexpected error: {}", err.message);
    }

    #[test]
    fn extracts_openai_and_anthropic_images_without_failing_image_only_requests() {
        let req = json!({
            "messages": [
                {
                    "role": "user",
                    "content": [
                        { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgo=" } }
                    ]
                }
            ]
        });
        let bundle = prompt_bundle_from_request(ModelProtocol::OpenAi, &req).unwrap();
        assert_eq!(bundle.images.len(), 1);
        assert_eq!(bundle.images[0].filename, "attached-image-1.png");
        assert!(!bundle.images[0].bytes.is_empty());
        assert!(bundle.prompt.contains("attached-image-1.png"));

        let anth = json!({
            "messages": [
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": "describe" },
                        { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": "/9j/4AAQ" } }
                    ]
                }
            ]
        });
        let anth_bundle = prompt_bundle_from_request(ModelProtocol::Anthropic, &anth).unwrap();
        assert_eq!(anth_bundle.images.len(), 1);
        assert_eq!(anth_bundle.images[0].filename, "attached-image-1.jpg");
        assert!(anth_bundle.prompt.contains("describe"));
        assert!(anth_bundle.prompt.contains("attached-image-1.jpg"));
    }
}
