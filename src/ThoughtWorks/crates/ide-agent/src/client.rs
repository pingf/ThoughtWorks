//! ACP `Client` RPC handler, prompt encoding, MCP stdio helpers, and timeline event streaming.

use crate::conversation::Session;
use crate::*;
use ide_core::{IdeError, IdeResult};
use ide_jsonrpc::{Handler, RpcError, codes};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// Answers the agent's requests on behalf of one task.
pub(crate) struct Client {
    pub(crate) task: Weak<Task>,
    pub(crate) provider_generation: u64,
    pub(crate) epoch: u64,
    pub(crate) opening_config: Mutex<Option<OpeningConfig>>,
}

/// Config replays belong to the candidate connection until its model and settings are confirmed.
pub(crate) struct OpeningConfig {
    pub(crate) session: String,
    pub(crate) options: Option<Value>,
}

impl Client {
    pub(crate) fn new(task: &Arc<Task>, epoch: u64, opening_session: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            task: Arc::downgrade(task),
            provider_generation: task.provider_generation.load(Ordering::Acquire),
            epoch,
            opening_config: Mutex::new(
                opening_session.map(|id| OpeningConfig { session: id.to_owned(), options: None }),
            ),
        })
    }

    pub(crate) fn active_task(&self) -> Option<Arc<Task>> {
        self.task.upgrade().filter(|task| task.provider_generation.load(Ordering::Acquire) == self.provider_generation)
    }

    pub(crate) fn take_opening_config(&self) -> Option<Value> {
        self.opening_config.lock().as_mut()?.options.take()
    }
}

impl Handler for Client {
    fn on_notification(&self, method: &str, params: Value) {
        if method == WARNING_NOTIFICATION {
            if let Some(task) = self.active_task()
                && !task.shared.shut_down_since(self.epoch)
                && let Some(message) = params.get("message").and_then(Value::as_str).filter(|s| !s.trim().is_empty())
            {
                task.push_entry(AgentEntry::Error { message: message.to_owned() });
                task.persist_for_epoch(self.epoch);
            }
            return;
        }
        // The agent took a request back: ACP's `$/cancel_request`, or `$/cancelRequest` as a
        // `Peer` sends it (the native drivers' side of their connection).
        let withdrawn = match method {
            "$/cancel_request" => params.get("requestId"),
            "$/cancelRequest" => params.get("id"),
            _ => None,
        };
        if let Some(rpc_id) = withdrawn {
            if let Some(task) = self.active_task() {
                task.withdraw(rpc_id);
            }
            return;
        }
        if method == "session/update"
            && let (Some(task), Some(update)) = (self.active_task(), params.get("update"))
        {
            if task.shared.shut_down_since(self.epoch) {
                return;
            }
            if update.get("sessionUpdate").and_then(Value::as_str) == Some("config_option_update")
                && let Some(opening) = self.opening_config.lock().as_mut()
            {
                if params.get("sessionId").and_then(Value::as_str) == Some(opening.session.as_str()) {
                    opening.options = Some(update.clone());
                }
                return;
            }
            task.on_update_for_epoch(params.get("sessionId").and_then(Value::as_str), update, self.epoch);
        }
    }

    fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        let task = self.active_task().ok_or((codes::INTERNAL_ERROR, "task closed".to_owned()))?;
        match method {
            "session/request_permission" => Ok(task.ask_permission(&params, None, self.epoch)),
            "elicitation/create" => {
                task.elicit(&params, None, None, self.epoch).map_err(|e| (codes::INVALID_PARAMS, e))
            }
            _ => Err((codes::METHOD_NOT_FOUND, format!("unsupported method {method}"))),
        }
    }

    fn on_request_raw(&self, method: &str, params: Value, raw: &[u8]) -> Result<Value, (i64, String, Option<Value>)> {
        if !matches!(method, "session/request_permission" | "elicitation/create") {
            return self.on_request_with_data(method, params);
        }
        let task = self.active_task().ok_or((codes::INTERNAL_ERROR, "task closed".to_owned(), None))?;
        let rpc_id = request_id(raw);
        if method == "session/request_permission" {
            return Ok(task.ask_permission(&params, rpc_id, self.epoch));
        }
        task.elicit(&params, Some(raw), rpc_id, self.epoch).map_err(|e| (codes::INVALID_PARAMS, e, None))
    }
}

/// The JSON-RPC id of request `raw`, as the agent sent it.
fn request_id(raw: &[u8]) -> Option<Value> {
    #[derive(serde::Deserialize)]
    struct Request {
        id: Value,
    }
    serde_json::from_slice::<Request>(raw).ok().map(|request| request.id)
}

/// The prompt trimmed, or `None` when there is nothing to send.
pub(crate) fn clean(mut prompt: AgentPrompt) -> Option<AgentPrompt> {
    prompt.text = prompt.text.trim().to_owned();
    (!prompt.text.is_empty() || !prompt.images.is_empty() || !prompt.files.is_empty()).then_some(prompt)
}

pub(crate) fn permission_title(params: &Value) -> String {
    let call = &params["toolCall"];
    let title = call.get("title").and_then(Value::as_str).filter(|t| !t.is_empty());
    if call.get("kind").and_then(Value::as_str) == Some("execute") {
        if let Some(command) = call.pointer("/rawInput/command").and_then(Value::as_str).filter(|c| !c.is_empty()) {
            // Network approvals describe the host rather than approving command execution.
            if !title.is_some_and(|t| t.starts_with("Allow network access to ")) {
                return format!("Run {}", shell_script(command).unwrap_or_else(|| command.to_owned()));
            }
        }
        if title.is_none()
            && let Some(content) = call.get("content").and_then(Value::as_array)
            && let Some(text) = content.iter().find_map(|c| c.pointer("/content/text").and_then(Value::as_str))
        {
            return format!("Run {text}");
        }
    }
    title.unwrap_or("The agent asks for permission").to_owned()
}

/// A command as a permission card shows it: the script of a `<shell> -c <script>` line.
pub(crate) fn shown_command(command: &str) -> String {
    shell_script(command).unwrap_or_else(|| command.to_owned())
}

/// The script of a `<shell> -c <quoted script>` command line, when the whole line is exactly that.
pub(crate) fn shell_script(command: &str) -> Option<String> {
    let (shell, rest) = command.split_once(' ')?;
    if !matches!(shell.rsplit('/').next(), Some("sh" | "bash" | "zsh")) {
        return None;
    }
    let quoted = rest.strip_prefix("-lc ").or_else(|| rest.strip_prefix("-c "))?;
    let mut out = String::new();
    let mut chars = quoted.chars();
    // Adjacent quoted words, e.g. 'a'\''b' or "a \"b\"".
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => out.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => match chars.next()? {
                        c @ ('"' | '\\' | '$' | '`') => out.push(c),
                        '\n' => {}
                        c => {
                            out.push('\\');
                            out.push(c);
                        }
                    },
                    c => out.push(c),
                }
            },
            '\\' => out.push(chars.next()?),
            _ => return None,
        }
    }
    Some(out)
}

/// The questions a permission request asks, and whether they answer by question index.
/// The Claude Code adapter carries them as `_meta.questions`, answered as the option id;
/// Qwen Code (ACP) as `_meta.qwenQuestions`, answered with `answers` keyed by index beside
/// the id of its Submit option.
pub(crate) fn asked_questions(params: &Value) -> (Vec<AgentQuestion>, bool) {
    for (pointer, by_index) in [("/toolCall/_meta/questions", false), ("/toolCall/_meta/qwenQuestions", true)] {
        if let Some(questions) = params
            .pointer(pointer)
            .and_then(|questions| serde_json::from_value::<Vec<AgentQuestion>>(questions.clone()).ok())
            .filter(|questions| !questions.is_empty())
        {
            return (questions, by_index);
        }
    }
    (Vec::new(), false)
}

/// ACP content blocks, with text and inline images in prompt order. File references and
/// attachments without an inline label follow the prompt.
pub(crate) fn blocks(prompt: &AgentPrompt, contents: &[Option<String>]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut inline: HashMap<_, _> =
        prompt.images.iter().filter_map(|image| Some((image.inline_number?, image))).collect();
    let mut start = 0;
    const LABEL: &str = "[Image #";
    if !inline.is_empty() {
        for (at, _) in prompt.text.match_indices(LABEL) {
            let digits_start = at + LABEL.len();
            let tail = &prompt.text[digits_start..];
            let count = tail.bytes().take(10).take_while(u8::is_ascii_digit).count();
            if tail.starts_with('0') || tail.as_bytes().get(count) != Some(&b']') {
                continue;
            }
            let Ok(number) = tail[..count].parse::<u32>() else { continue };
            let Some(image) = inline.remove(&number) else { continue };
            if at > start {
                out.push(json!({ "type": "text", "text": &prompt.text[start..at] }));
            }
            let mut block = images::content(image);
            block["_meta"] = json!({ "openideaImageNumber": number });
            out.push(block);
            start = digits_start + count + 1;
        }
    }
    if start < prompt.text.len() {
        out.push(json!({ "type": "text", "text": &prompt.text[start..] }));
    }
    for (i, f) in prompt.files.iter().enumerate() {
        let uri = file_uri(&f.0);
        out.push(match contents.get(i).cloned().flatten() {
            Some(text) => json!({ "type": "resource", "resource": { "uri": uri, "text": text } }),
            None => json!({ "type": "resource_link", "uri": uri, "name": file_name(&f.0) }),
        });
    }
    out.extend(prompt.images.iter().filter(|i| i.inline_number.is_none()).map(images::content));
    out
}

/// The text of a referenced file, when it is a small UTF-8 file.
pub(crate) fn embeddable(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_EMBED {
        return None;
    }
    String::from_utf8(std::fs::read(path).ok()?).ok()
}

pub(crate) enum NetworkWaitOutcome {
    Recovered { forced: bool },
    Expired,
    Cancelled,
    ShutDown,
}

/// Why a turn failed.
pub(crate) struct Failure {
    pub(crate) message: String,
    /// The usage limit was reached: `Some(when it resets, if known)`.
    pub(crate) limit: Option<Option<f64>>,
    /// Failed due to a transient outbound network / transport error.
    pub(crate) network: bool,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        let lower = message.to_lowercase();
        let network = is_transient_network_text(&lower);
        Self { message, limit: None, network }
    }
}

pub(crate) fn is_transient_network_error(e: &RpcError) -> bool {
    let RpcError::Server { code, message, data } = e else { return false };
    if acp::auth_required(*code, message) || usage_limit(e).is_some() {
        return false;
    }
    if let Some(d) = data.as_ref()
        && (d.pointer("/openidea/network").and_then(Value::as_bool) == Some(true)
            || d.pointer("/thoughtworks/network").and_then(Value::as_bool) == Some(true)
            || d.get("failureKind").and_then(Value::as_str) == Some("transport"))
    {
        return true;
    }
    let full = with_details(message.clone(), data.as_ref()).to_lowercase();
    is_transient_network_text(&full)
}

pub(crate) fn is_transient_network_text(lower: &str) -> bool {
    if ["400", "401", "403", "404", "422", "bad request", "unauthorized", "forbidden", "invalid model"]
        .iter()
        .any(|k| lower.contains(k))
    {
        return false;
    }
    [
        "network error",
        "network is unreachable",
        "connection reset",
        "connection refused",
        "connection closed",
        "connection timed out",
        "tls handshake",
        "enotfound",
        "eai_again",
        "econnreset",
        "econnrefused",
        "etimedout",
        "ehostunreach",
        "enetunreach",
        "temporary failure in name resolution",
        "failed to lookup address",
        "failed to connect",
        "transport error",
        "502 bad gateway",
        "503 service unavailable",
        "504 gateway timeout",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

pub(crate) fn default_network_probe(provider: &str) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};

    let timeout = Duration::from_secs(3);
    for key in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(raw) = std::env::var(key)
            && let Some(host_port) = proxy_host_port(&raw)
        {
            return tcp_reachable(&host_port, timeout);
        }
    }
    let targets: &[&str] = match provider {
        "copilot" => &["api.githubcopilot.com:443", "github.com:443"],
        "claude" | "claude-acp" => &["api.anthropic.com:443"],
        "codex" | "codex-acp" => &["api.openai.com:443"],
        _ => &["github.com:443", "1.1.1.1:443"],
    };
    fn tcp_reachable(target: &str, timeout: Duration) -> bool {
        let Ok(addrs) = target.to_socket_addrs() else { return false };
        for addr in addrs.take(3) {
            if TcpStream::connect_timeout(&addr, timeout).is_ok() {
                return true;
            }
        }
        false
    }
    targets.iter().any(|t| tcp_reachable(t, timeout))
}

pub(crate) fn proxy_host_port(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme.split('/').next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return None;
    }
    if host_port.contains(':') { Some(host_port.to_owned()) } else { Some(format!("{host_port}:80")) }
}

/// The `Error: RetriableError: …` line Cursor streamed at the end of `text`, if any.
pub(crate) fn cursor_error_line(text: &str) -> Option<&str> {
    let text = text.trim();
    let start = text.rfind(CURSOR_RETRIABLE_ERROR)?;
    let line = &text[start..];
    ((start == 0 || text[..start].ends_with('\n')) && !line.contains('\n')).then_some(line)
}

/// Matches Antigravity (`agy` / `daily-cloudcode-pa`) transient upstream 404 responses such as
/// `NOT_FOUND (code 404): Requested entity was not found.` that occur mid-session when a
/// server-side context cache or routing entity drops during a long turn.
pub(crate) fn is_antigravity_entity_not_found(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("requested entity was not found") && (lower.contains("not_found") || lower.contains("404"))
}

/// Whether the conversation already contains substantive agent output (text, thought, plan,
/// subagent, or tool call), proving the model & session were valid before a mid-session error.
pub(crate) fn has_prior_agent_activity(entries: &[AgentEntry]) -> bool {
    entries.iter().any(|e| match e {
        AgentEntry::Agent { text } => !text.trim().is_empty() && cursor_error_line(text) != Some(text.trim()),
        AgentEntry::Thought { text, .. } => !text.trim().is_empty(),
        AgentEntry::Tool { .. } | AgentEntry::Plan { .. } | AgentEntry::Subagent { .. } => true,
        _ => false,
    })
}

/// The last prompt's text and images when nothing but failures followed it: no reply, thought,
/// tool call or plan. The agent may not have recorded such a prompt (the session existed, but
/// the request failed before the agent saved the turn), so a retry sends it again instead of
/// asking the agent to continue from a turn it never saw.
pub(crate) fn unanswered_prompt(entries: &[AgentEntry]) -> Option<(String, Vec<AgentImage>)> {
    let i = entries.iter().rposition(|e| matches!(e, AgentEntry::User { steered: false, .. }))?;
    let quiet = entries[i + 1..].iter().all(|e| match e {
        AgentEntry::Agent { text } => text.trim().is_empty() || cursor_error_line(text) == Some(text.trim()),
        AgentEntry::Error { .. } => true,
        _ => false,
    });
    match &entries[i] {
        AgentEntry::User { text, images, .. } if quiet => Some((text.clone(), images.clone())),
        _ => None,
    }
}

/// What an automatic retry sends: the same prompt when its turn produced nothing (`quiet`),
/// otherwise a request to continue the interrupted turn.
pub(crate) fn retry_prompt(prompt: AgentPrompt, quiet: bool, reason: InterruptionReason) -> AgentPrompt {
    if quiet {
        // A provider switch it asked for has already happened.
        AgentPrompt { target_provider: None, target_config: Vec::new(), ..prompt }
    } else {
        continuation_prompt_for(reason)
    }
}

/// Title to show once a custom name is cleared: the one captured when the user named the
/// task, else the first question.
pub(crate) fn automatic_title(s: &TaskState) -> Option<String> {
    if let Some(title) = s.auto_title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        return Some(title.to_owned());
    }
    let text = s.history.conversation.main.entries.iter().find_map(|entry| match entry {
        AgentEntry::User { text, steered: false, .. } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    })?;
    Some(title_of_text(text))
}

pub(crate) fn title_of_text(text: &str) -> String {
    title_of(&AgentPrompt {
        target_provider: None,
        target_config: Vec::new(),
        text: text.to_owned(),
        files: Vec::new(),
        images: Vec::new(),
    })
}

pub(crate) fn continuation_prompt_for(reason: InterruptionReason) -> AgentPrompt {
    let cause = match reason {
        InterruptionReason::WindowClose => "the project window was closed",
        InterruptionReason::Quit => "ThoughtWorks quit",
        InterruptionReason::Restart => "ThoughtWorks restarted",
        InterruptionReason::BackendUpgrade => "the ThoughtWorks backend upgraded",
        InterruptionReason::BackendStop => "the ThoughtWorks backend stopped",
        InterruptionReason::UnexpectedExit => "ThoughtWorks exited unexpectedly",
        InterruptionReason::NetworkTimeout => "the network connection dropped",
        InterruptionReason::CursorCapacity => "Cursor reported a capacity limit",
    };
    AgentPrompt {
        target_provider: None,
        target_config: Vec::new(),
        text: format!(
            "The previous turn was interrupted because {cause}. Inspect the current workspace and git state before repeating any side-effecting commands, then continue from where you left off."
        ),
        files: Vec::new(),
        images: Vec::new(),
    }
}

pub(crate) fn is_usage_limit_text(text: &str) -> bool {
    let m = text.to_lowercase();
    ["usage limit", "rate limit", "rate_limit", "quota", "too many requests", "429"].iter().any(|k| m.contains(k))
}

/// Whether `e` reports a usage or rate limit, and when it resets: as native agents report
/// it (`data.thoughtworks.usageLimit.resetsAtMs`), or as ACP agents word it.
pub(crate) fn usage_limit(e: &RpcError) -> Option<Option<f64>> {
    let RpcError::Server { message, data, .. } = e else { return None };
    if let Some(limit) = data.as_ref().and_then(|d| d.pointer("/thoughtworks/usageLimit")) {
        return Some(limit.get("resetsAtMs").and_then(Value::as_f64));
    }
    is_usage_limit_text(message).then_some(None)
}

/// An error's message with the detail ACP agents put in `data` (`{"details": …}` or a string):
/// generic codes such as "Internal error" say nothing without it.
pub(crate) fn with_details(message: String, data: Option<&Value>) -> String {
    let details = match data {
        Some(Value::String(text)) => text.as_str(),
        Some(data) => data.get("details").and_then(Value::as_str).unwrap_or_default(),
        None => "",
    }
    .trim();
    if details.is_empty() || message.contains(details) {
        message
    } else if message.trim().is_empty() {
        details.to_owned()
    } else {
        format!("{message}: {details}")
    }
}

pub(crate) fn client_info() -> Value {
    json!({ "name": "ThoughtWorks", "version": env!("CARGO_PKG_VERSION") })
}

/// What the agent said it can do, and whether it takes embedded files.
pub(crate) fn shown_background(tasks: &[Value], known: &[AgentBackgroundTask]) -> Vec<AgentBackgroundTask> {
    let now = now_ms();
    tasks
        .iter()
        .filter_map(|task| {
            let id = task.get("task_id")?.as_str()?.to_owned();
            let started_ms = known.iter().find(|seen| seen.id == id).map_or(now, |seen| seen.started_ms);
            let text = |key: &str| task.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
            Some(AgentBackgroundTask { id, kind: text("task_type"), description: text("description"), started_ms })
        })
        .collect()
}

/// The method that adds a message to the running turn: ThoughtWorks's own, or the
/// `_session/steering` extension an agent advertises in the response's top-level `_meta`
/// (OMP).
pub(crate) fn steer_method(init: &acp::Negotiated) -> Option<&'static str> {
    let supported = |v: Option<&Value>| v.and_then(Value::as_bool) == Some(true);
    if supported(init.meta("/thoughtworks/steer")) {
        Some("_thoughtworks/steer")
    } else if supported(init.meta.as_ref().and_then(|m| m.pointer("/steering/supported"))) {
        Some("_session/steering")
    } else {
        None
    }
}

pub(crate) fn capabilities_of(init: &acp::Negotiated) -> (AgentCapabilities, bool) {
    let meta = |p: &str| init.meta(p).and_then(Value::as_bool) == Some(true);
    let capabilities = AgentCapabilities {
        images: init.prompt("image"),
        fork: init.session("fork"),
        rollback: meta("/thoughtworks/rollback"),
        steer: steer_method(init).is_some(),
        background_tasks: meta("/thoughtworks/backgroundTasks") || meta("/openidea/backgroundTasks"),
        context_usage: meta("/thoughtworks/contextUsage") || meta("/openidea/contextUsage"),
    };
    (capabilities, init.prompt("embeddedContext"))
}

/// The turns of a conversation: the user's messages that started one.
pub(crate) fn turn_starts(entries: &[AgentEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, AgentEntry::User { steered: false, .. }))
        .map(|(i, _)| i)
        .collect()
}

/// The turn running now: the last message that started one, until the turn ends.
pub(crate) fn running_turn(entries: &[AgentEntry]) -> Option<usize> {
    let last = *turn_starts(entries).last()?;
    matches!(entries[last], AgentEntry::User { done_ms: None, .. }).then_some(last)
}

/// The source turns a `session/fork` kept, when the agent cut the copy itself.
pub(crate) fn forked_turns(reply: &Value) -> Option<u32> {
    reply
        .pointer("/_meta/openidea/forkTurns")
        .or_else(|| reply.pointer("/_meta/thoughtworks/forkTurns"))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

/// Sets `_meta.openidea.<key>` on request params.
pub(crate) fn set_openidea_meta(params: &mut Value, key: &str, value: Value) {
    if !params["_meta"].is_object() {
        params["_meta"] = json!({});
    }
    if !params["_meta"]["openidea"].is_object() {
        params["_meta"]["openidea"] = json!({});
    }
    params["_meta"]["openidea"][key] = value;
}

/// The MCP servers of a session, and the names of the ones off for it.
pub(crate) struct McpForSession {
    pub(crate) servers: Vec<Value>,
    pub(crate) off: Vec<String>,
}

/// The driver a session's staged skills are staged for (`skills::stage` matches on it):
/// the native CLIs take the farm, everything else (an ACP agent) gets the `/` menu filter.
pub(crate) fn stage_key(driver: provider::Driver) -> &'static str {
    match driver {
        provider::Driver::Claude => "claude",
        provider::Driver::Codex => "codex",
        provider::Driver::Copilot => "copilot",
        provider::Driver::Cursor => "cursor",
        provider::Driver::Acp => "acp",
        provider::Driver::Antigravity => "antigravity",
        provider::Driver::Nova => "nova",
        provider::Driver::ThoughtAgent => "thought-agent",
    }
}

/// The session parameters `session/new`, `session/load` and `session/fork` share: the MCP
/// servers, and the ones off for this session, so an agent that also loads its own
/// configuration (Claude Code) can keep a same-named server of it off too — plus the
/// session's staged skills for the drivers that take them, and the workspace's other roots.
pub(crate) fn session_params(
    cwd: &str,
    mcp: &McpForSession,
    skills: Option<&skills::Delivery>,
    memory: Option<&memory::Delivery>,
    roots: &[String],
) -> Value {
    let mut params = json!({ "cwd": cwd, "mcpServers": mcp.servers });
    if !roots.is_empty() {
        params["additionalDirectories"] = json!(roots);
    }
    let mut meta = json!({});
    if !mcp.off.is_empty() {
        meta["mcpServersOff"] = json!(mcp.off);
    }
    if let Some(skills) = skills
        && let Ok(v) = serde_json::to_value(skills)
    {
        meta["skills"] = v;
    }
    if let Some(memory) = memory
        && let Ok(v) = serde_json::to_value(memory)
        && v.as_object().is_some_and(|m| !m.is_empty())
    {
        meta["memory"] = v;
    }
    if !meta.is_null() && meta.as_object().is_some_and(|m| !m.is_empty()) {
        params["_meta"] = json!({ "thoughtworks": meta, "openidea": meta });
    }
    params
}

/// `_meta.openidea.ephemeral` of `session/new`: the native drivers start the session without
/// saving it (Claude Code `--no-session-persistence`, Codex `ephemeral` threads).
pub(crate) fn mark_ephemeral(params: &mut Value) {
    if !params["_meta"]["openidea"].is_object() {
        params["_meta"]["openidea"] = json!({});
    }
    params["_meta"]["openidea"]["ephemeral"] = json!(true);
}

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}

pub(crate) fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The retry a [`RETRY_UPDATE`] announces, timed from `now`.
pub(crate) fn retry_of(update: &Value, now: f64) -> Option<AgentRetry> {
    let n = |k: &str| update.get(k).and_then(Value::as_u64);
    Some(AgentRetry {
        attempt: u32::try_from(n("attempt")?).unwrap_or(u32::MAX),
        max_retries: n("maxRetries").and_then(|m| u32::try_from(m).ok()),
        retry_at_ms: now + n("retryDelayMs").unwrap_or(0) as f64,
        error: update.get("error").and_then(Value::as_str).filter(|e| !e.is_empty()).map(str::to_owned),
        deadline_ms: None,
    })
}

pub(crate) fn restore_config_choice(
    task: &Task,
    target: &AgentConfigOption,
    value: &str,
    previous: Option<&str>,
    model_choice: u64,
    previous_levels: Option<Vec<AgentConfigOption>>,
) {
    let option = target.id.as_str();
    let is_model = target.category.as_deref() == Some("model");
    let mut s = task.state.lock();
    if (is_model && s.model_choice != model_choice)
        || !s.task.config.iter().any(|o| o.id == option && o.current.as_deref() == Some(value))
    {
        return;
    }
    s.wanted.retain(|c| c.id != option);
    if let Some(previous) = previous {
        s.wanted.push(AgentConfigChoice { id: option.to_owned(), value: previous.to_owned() });
    }
    if let Some(o) = s.task.config.iter_mut().find(|o| o.id == option) {
        o.current = previous.map(str::to_owned);
    }
    if let Some(levels) = previous_levels {
        s.task.config.retain(|o| !config::is_per_model_option(o));
        s.task.config.extend(levels);
    }
    s.task.model = model_of(&s.task.config).or(s.task.model.take());
}

pub(crate) fn model_of(config: &[AgentConfigOption]) -> Option<String> {
    config.iter().find(|o| o.category.as_deref() == Some("model")).and_then(|o| o.current.clone())
}

/// Commands the agent implements on its own and never lists in `availableCommands`.
pub(crate) fn builtin_commands(provider: &str) -> Vec<AgentCommand> {
    match provider {
        // Codex app-server has no command-list API, so the native adapter supplies its
        // stable builtins and merges the session's dynamic skills separately.
        "codex" => native::codex::builtin_commands(),
        // OpenCode ACP handles `/compact` via session.summarize but omits it from its command list.
        "opencode" => vec![AgentCommand {
            name: "compact".into(),
            description: "compact the conversation".into(),
            hint: None,
            source: AgentCommandSource::Command,
            choices: Vec::new(),
        }],
        _ => Vec::new(),
    }
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

/// `file://` URI of an absolute path, percent-encoded.
pub(crate) fn file_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from(if s.starts_with('/') { "file://" } else { "file:///" });
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn title_of(prompt: &AgentPrompt) -> String {
    let line = prompt.text.lines().map(str::trim).find(|l| !l.is_empty());
    let line = match line {
        Some(l) => l.to_owned(),
        None => prompt.files.first().map(|f| file_name(&f.0)).unwrap_or_else(|| "Image".into()),
    };
    match line.char_indices().nth(60) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line,
    }
}

pub(crate) fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

/// The user's home, for tools that keep state there (Codex sessions).
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> IdeResult<T> + Send + 'static) -> IdeResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| IdeError::internal(e.to_string()))?
}

pub(crate) fn git_enabled(shared: &Shared) -> bool {
    shared.git_enabled.read().as_ref().is_none_or(|hook| hook())
}

/// [`blocking`] for work that runs git: the repositories it opens run the project's git.
/// Fails without running it while Git integration is off.
pub(crate) async fn vcs<T: Send + 'static>(
    shared: &Shared,
    f: impl FnOnce() -> IdeResult<T> + Send + 'static,
) -> IdeResult<T> {
    if !git_enabled(shared) {
        return Err(IdeError::unavailable("Git integration is disabled"));
    }
    let git = shared.git_executable.read().as_ref().and_then(|hook| hook());
    blocking(move || ide_vcs::with_git_executable(git.as_deref(), f)).await
}

pub(crate) async fn read_changes<T: Send + 'static>(
    shared: &Shared,
    f: impl FnOnce() -> IdeResult<T> + Send + 'static,
) -> IdeResult<T> {
    let permit = shared.change_reads.clone().acquire_owned().await.map_err(|e| IdeError::internal(e.to_string()))?;
    vcs(shared, move || {
        // Dropping the caller doesn't cancel a blocking job. Keep the slot with the work.
        let _permit = permit;
        f()
    })
    .await
}

/// The name agents know the built-in server by (its tools are `mcp__ThoughtWorks__…` in Claude Code).
pub(crate) const BUILTIN_SERVER: &str = "ThoughtWorks";

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn stdio_mcp_servers(
    executable: Option<&std::path::Path>,
    supported: bool,
    root: &std::path::Path,
    session_nonce: Option<&str>,
) -> Vec<Value> {
    stdio_mcp_servers_with_disabled(executable, supported, root, &std::collections::BTreeSet::new(), session_nonce)
}

pub(crate) fn stdio_mcp_servers_with_disabled(
    executable: Option<&std::path::Path>,
    supported: bool,
    root: &std::path::Path,
    disabled_tools: &std::collections::BTreeSet<String>,
    session_nonce: Option<&str>,
) -> Vec<Value> {
    let Some(executable) = executable.filter(|_| supported) else { return Vec::new() };
    let command = ide_mcp::stdio_command(executable, root);
    let mut env: Vec<Value> = [
        "THOUGHTWORKS_DATA_DIR",
        "THOUGHTWORKS_CONFIG_DIR",
        "THOUGHTWORKS_LOCAL_DATA_DIR",
        "OPENIDEA_SERVER_HOME",
        "OPENIDEA_DATA_DIR",
    ]
    .into_iter()
    .filter_map(|name| std::env::var(name).ok().map(|value| json!({ "name": name, "value": value })))
    .collect();
    if !disabled_tools.is_empty() {
        let joined = disabled_tools.iter().cloned().collect::<Vec<_>>().join(",");
        env.push(json!({ "name": crate::AGENT_DISABLED_TOOLS_ENV, "value": joined }));
    }
    if let Some(nonce) = session_nonce.filter(|s| !s.is_empty()) {
        env.push(json!({ "name": ide_mcp::SESSION_NONCE_ENV, "value": nonce }));
    }
    vec![json!({ "name": BUILTIN_SERVER, "command": command[0], "args": command[1..], "env": env })]
}

/// What was sent of a streaming text: its first `bytes` (`utf16` UTF-16 units), hashed. The
/// text only grows while it streams; the hash tells one that went on from one that was replaced
/// (at its end or anywhere before) without keeping a copy of it.
pub(crate) struct Sent {
    pub(crate) index: usize,
    pub(crate) bytes: usize,
    pub(crate) utf16: usize,
    pub(crate) hash: u64,
}

impl Sent {
    pub(crate) fn new(index: usize, text: &str) -> Self {
        Self { index, bytes: text.len(), utf16: text.encode_utf16().count(), hash: Self::digest(text) }
    }

    pub(crate) fn digest(text: &str) -> u64 {
        use std::hash::{DefaultHasher, Hasher};
        let mut hasher = DefaultHasher::new();
        hasher.write(text.as_bytes());
        hasher.finish()
    }

    /// `text` at `index` as sent after this, when it is this text with more at the end.
    pub(crate) fn extended(&self, index: usize, text: &str) -> Option<Self> {
        use std::hash::{DefaultHasher, Hasher};
        if self.index != index || text.len() <= self.bytes || !text.is_char_boundary(self.bytes) {
            return None;
        }
        let mut hasher = DefaultHasher::new();
        hasher.write(&text.as_bytes()[..self.bytes]);
        if hasher.finish() != self.hash {
            return None;
        }
        let more = &text[self.bytes..];
        hasher.write(more.as_bytes());
        Some(Self { index, bytes: text.len(), utf16: self.utf16 + more.encode_utf16().count(), hash: hasher.finish() })
    }

    /// Whether `text` is exactly what was sent.
    pub(crate) fn is(&self, text: &str) -> bool {
        text.len() == self.bytes && Self::digest(text) == self.hash
    }
}

/// A running tool call as last sent: the entry without its output, and what was sent of that.
pub(crate) struct SentTool {
    pub(crate) call: AgentEntry,
    pub(crate) output: Sent,
}

/// What each window was last sent of the entries that stream, so the next flush sends the rest.
#[derive(Default)]
pub(crate) struct Streamed {
    /// The message each session streams now.
    pub(crate) messages: HashMap<Session, Sent>,
    /// The tool calls still running, by session and entry index.
    pub(crate) tools: HashMap<(Session, usize), SentTool>,
}

impl Streamed {
    pub(crate) fn clear(&mut self) {
        self.messages.clear();
        self.tools.clear();
    }
}

/// The event that brings the UI's copy of entry `i` up to date: only the new text when
/// it extends the message (or the tool output) last sent, else the whole entry; `None`
/// when the UI's copy of a tool already is the entry.
pub(crate) fn entry_event(
    task: &str,
    streamed: &mut Streamed,
    subagent: Session,
    i: usize,
    entry: &AgentEntry,
) -> Option<AgentEvent> {
    let whole = |subagent| AgentEvent::Entry { task: task.to_owned(), subagent, index: i as u32, entry: entry.clone() };
    let text = match entry {
        AgentEntry::Agent { text } | AgentEntry::Thought { text, .. } => Some(text),
        AgentEntry::Tool { .. } => return tool_event(task, streamed, subagent, i, entry),
        _ => None,
    };
    let Some(text) = text else {
        if streamed.messages.get(&subagent).is_some_and(|sent| sent.index == i) {
            streamed.messages.remove(&subagent);
        }
        return Some(whole(subagent));
    };
    match streamed.messages.get(&subagent).and_then(|sent| Some((sent.bytes, sent.utf16, sent.extended(i, text)?))) {
        Some((bytes, from, sent)) => {
            streamed.messages.insert(subagent.clone(), sent);
            Some(AgentEvent::Append {
                task: task.to_owned(),
                subagent,
                index: i as u32,
                from: from as u32,
                text: text[bytes..].to_owned(),
            })
        }
        None => {
            streamed.messages.insert(subagent.clone(), Sent::new(i, text));
            Some(whole(subagent))
        }
    }
}

/// [`entry_event`] for a tool call: the output it grew by while the rest of it is unchanged.
pub(crate) fn tool_event(
    task: &str,
    streamed: &mut Streamed,
    subagent: Session,
    i: usize,
    entry: &AgentEntry,
) -> Option<AgentEvent> {
    let AgentEntry::Tool {
        id,
        title,
        kind,
        status,
        locations,
        images,
        output,
        diffs,
        started_ms,
        ended_ms,
        command,
        description,
    } = entry
    else {
        return None;
    };
    let call = AgentEntry::Tool {
        id: id.clone(),
        title: title.clone(),
        kind: kind.clone(),
        status: *status,
        locations: locations.clone(),
        images: images.clone(),
        output: None,
        diffs: diffs.clone(),
        started_ms: *started_ms,
        ended_ms: *ended_ms,
        command: command.clone(),
        description: description.clone(),
    };
    let text = output.as_deref().unwrap_or_default();
    let key = (subagent, i);
    if let Some(sent) = streamed.tools.get_mut(&key).filter(|sent| sent.call == call) {
        if let Some(output) = sent.output.extended(i, text) {
            let (bytes, from) = (sent.output.bytes, sent.output.utf16);
            sent.output = output;
            return Some(AgentEvent::ToolOutput {
                task: task.to_owned(),
                subagent: key.0,
                index: i as u32,
                from: from as u32,
                text: text[bytes..].to_owned(),
            });
        }
        if sent.output.is(text) {
            return None;
        }
    }
    if matches!(status, AgentToolStatus::Pending | AgentToolStatus::Running) {
        streamed.tools.insert(key.clone(), SentTool { call, output: Sent::new(i, text) });
    } else {
        streamed.tools.remove(&key);
    }
    Some(AgentEvent::Entry { task: task.to_owned(), subagent: key.0, index: i as u32, entry: entry.clone() })
}
