//! Independent built-in runtime for Thought Agent (`Engine = Independent`).
//!
//! Runs completely in-process without delegating to an external CLI agent:
//! - **Session**: independent multi-turn chat history per session with cancellation & usage tracking.
//! - **Context**: dynamically assembles orchestrator instructions, external `soul.md` / `agent.md`
//!   (`AGENTS.md`) config files, recalled memory, and `@file:` references, with automatic history
//!   compaction when approaching the context window budget.
//! - **Memory**: persistent workspace memory in `.thoughtworks/thought-agent/memory.{json,md}` with
//!   automatic per-turn recall and `memory_save` / `memory_search` / `memory_delete` tools.
//! - **Inference**: OpenAI-compatible streaming `/chat/completions` powered by ThoughtWorks Model
//!   Gateway (`Settings › Agents › Model Gateway › Thought Agent`) or `OPENAI_BASE_URL` /
//!   `OPENAI_API_KEY` / `THOUGHT_AGENT_*` env vars (or frontmatter in `agent.md` / `soul.md`).

pub(crate) mod config_files;
pub(crate) mod memory;

use crate::native::Shim;
use crate::provider::ProviderSpec;
use config_files::ExternalConfig;
use ide_core::CancellationToken;
use ide_jsonrpc::{Handler, Peer, RpcError, codes};
use memory::MemoryStore;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

const ALLOW_ALL_ID: &str = "allow_all";
const MODEL_ID: &str = "model";
const MAX_TOOL_ROUNDS: usize = 32;
const SHELL_STREAM_CAP_BYTES: usize = 64 * 1024;
const SHELL_STREAM_UI_CHARS: usize = 16_000;
const SHELL_STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(200);
const TOOL_BUDGET_EXHAUSTED_NOTE: &str = "<orchestrator_notice>The tool-call budget for this turn is exhausted. \
Tools are disabled for this reply. Using the information gathered so far (including any <worker_results>), give the user \
the final summary now and explicitly list anything that is still unfinished or unverified.</orchestrator_notice>";
const CONTEXT_BUDGET_CHARS: usize = 320_000; // ~80k tokens
/// Budget charge per attached image (roughly 1k tokens) in place of its base64 length.
const IMAGE_BUDGET_CHARS: usize = 4_000;
const KEEP_RECENT_MESSAGES: usize = 12;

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

struct InferenceEndpoint {
    base_url: String,
    api_key: String,
    model: String,
    is_loopback: bool,
}

fn resolve_endpoint(env: &[(String, String)], ext: &ExternalConfig) -> Result<InferenceEndpoint, (i64, String)> {
    // 1. ThoughtWorks Model Gateway binding (highest priority when bound)
    if let (Some(gw_url), Some(gw_token), Some(gw_model)) = (
        env_value(env, "THOUGHT_AGENT_GATEWAY_URL"),
        env_value(env, "THOUGHT_AGENT_GATEWAY_TOKEN").or_else(|| env_value(env, "THOUGHTWORKS_GATEWAY_TOKEN")),
        env_value(env, "THOUGHT_AGENT_GATEWAY_MODEL"),
    ) {
        return Ok(InferenceEndpoint {
            base_url: gw_url.trim_end_matches('/').to_owned(),
            api_key: gw_token,
            model: gw_model,
            is_loopback: true,
        });
    }

    // 2. Direct OpenAI-compatible env vars / frontmatter in `agent.md` or `soul.md`
    let base_url = env_value(env, "THOUGHT_AGENT_BASE_URL")
        .or_else(|| env_value(env, "OPENAI_BASE_URL"))
        .or_else(|| ext.meta("base_url").map(str::to_owned))
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned())
        .trim_end_matches('/')
        .to_owned();
    let api_key = env_value(env, "THOUGHT_AGENT_API_KEY")
        .or_else(|| env_value(env, "OPENAI_API_KEY"))
        .ok_or_else(|| {
            err_internal(
                "ThoughtWorker (ThoughtEngine) needs a model endpoint. Bind ThoughtWorker in Settings › Agents › Model Gateway, or set THOUGHT_AGENT_API_KEY / OPENAI_API_KEY (and optional THOUGHT_AGENT_BASE_URL / THOUGHT_AGENT_MODEL).",
            )
        })?;
    let model = env_value(env, "THOUGHT_AGENT_MODEL")
        .or_else(|| env_value(env, "OPENAI_MODEL"))
        .or_else(|| ext.meta("model").map(str::to_owned))
        .unwrap_or_else(|| "gpt-4o".to_owned());
    let is_loopback = base_url.contains("127.0.0.1") || base_url.contains("localhost") || base_url.contains("[::1]");
    Ok(InferenceEndpoint { base_url, api_key, model, is_loopback })
}

async fn fetch_models(
    http: &reqwest::Client,
    endpoint: &InferenceEndpoint,
) -> Vec<ModelOption> {
    let url = format!("{}/models", endpoint.base_url);
    let mut discovered = Vec::new();
    if let Ok(resp) = http
        .get(&url)
        .header("authorization", format!("Bearer {}", endpoint.api_key))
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
    if !endpoint.model.is_empty() && !discovered.iter().any(|m| m.value == endpoint.model) {
        discovered.insert(
            0,
            ModelOption {
                value: endpoint.model.clone(),
                name: endpoint.model.clone(),
                description: Some("Default".into()),
            },
        );
    }
    discovered
}

/// Pre-session model discovery for `ThoughtEngine` (used by composer model picker and Agent Setup).
pub(crate) async fn discover(spec: &ProviderSpec, cwd: &Path) -> Result<crate::catalogs::Discovered, String> {
    let ext = ExternalConfig::load(cwd);
    let mut opts = Vec::new();
    let mut levels = std::collections::BTreeMap::new();
    if let Ok(endpoint) = resolve_endpoint(&spec.env, &ext) {
        let http = if endpoint.is_loopback {
            crate::proxy::build_loopback_http_client()
        } else {
            crate::build_agent_http_client(&spec.env)
        };
        if let Ok(http) = http {
            let models = fetch_models(&http, &endpoint).await;
            if !models.is_empty() {
                let current = if endpoint.model.is_empty() {
                    models[0].value.as_str()
                } else {
                    endpoint.model.as_str()
                };
                for m in &models {
                    levels.insert(m.value.clone(), Vec::new());
                }
                levels.entry(current.to_owned()).or_default();
                opts.push(model_option(current, &models));
            }
        }
    }
    opts.push(allow_all_option(false));
    Ok(crate::catalogs::Discovered {
        commands: None,
        config: crate::config::options_of(&json!({ "configOptions": opts })),
        levels,
    })
}

pub(crate) fn connect(
    spec: &ProviderSpec,
    cwd: &Path,
    client: Arc<dyn Handler>,
    on_stderr: Box<dyn Fn(String) + Send + Sync>,
) -> std::io::Result<Peer> {
    connect_with_manager(spec, cwd, client, on_stderr, None)
}

pub(crate) fn connect_with_manager(
    spec: &ProviderSpec,
    cwd: &Path,
    client: Arc<dyn Handler>,
    on_stderr: Box<dyn Fn(String) + Send + Sync>,
    manager: Option<Arc<crate::AgentManager>>,
) -> std::io::Result<Peer> {
    connect_with_dispatcher(spec, cwd, client, on_stderr, manager, None, None, None, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn connect_with_dispatcher(
    spec: &ProviderSpec,
    cwd: &Path,
    client: Arc<dyn Handler>,
    _on_stderr: Box<dyn Fn(String) + Send + Sync>,
    manager: Option<Arc<crate::AgentManager>>,
    dispatcher: Option<(String, Arc<crate::AgentDispatcher>)>,
    app_store: Option<ide_store::Store>,
    data_dir: Option<PathBuf>,
    owner_task_id: Option<String>,
) -> std::io::Result<Peer> {
    let runtime = tokio::runtime::Handle::current();
    let http = crate::build_agent_http_client(&spec.env)
        .map_err(|e| std::io::Error::other(format!("failed to build HTTP client: {e}")))?;
    let loopback_http = crate::proxy::build_loopback_http_client()
        .map_err(|e| std::io::Error::other(format!("failed to build loopback HTTP client: {e}")))?;

    let shim = Arc::new(IndependentShim {
        runtime,
        http,
        loopback_http,
        cwd: cwd.to_path_buf(),
        env: spec.env.clone(),
        manager,
        dispatcher,
        app_store,
        data_dir,
        owner_task_id,
        client: OnceLock::new(),
        sessions: Mutex::new(HashMap::new()),
        models: Mutex::new(Vec::new()),
    });
    Ok(crate::native::serve(shim, client))
}

#[derive(Clone)]
struct ModelOption {
    value: String,
    name: String,
    description: Option<String>,
}

#[derive(Default)]
struct SessionState {
    allow_all: bool,
    model: Option<String>,
    instructions: Option<String>,
    skills: Vec<crate::skills::PromptSkill>,
    messages: Vec<Value>,
    cancel: Option<CancellationToken>,
    /// Worker tasks delegated by this session whose final result has not yet been delivered to the model.
    pending: Vec<PendingTask>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingTask {
    task_id: String,
    window: Option<String>,
}

struct IndependentShim {
    runtime: tokio::runtime::Handle,
    http: reqwest::Client,
    loopback_http: reqwest::Client,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    manager: Option<Arc<crate::AgentManager>>,
    dispatcher: Option<(String, Arc<crate::AgentDispatcher>)>,
    app_store: Option<ide_store::Store>,
    data_dir: Option<PathBuf>,
    owner_task_id: Option<String>,
    client: OnceLock<Peer>,
    sessions: Mutex<HashMap<String, SessionState>>,
    models: Mutex<Vec<ModelOption>>,
}

impl IndependentShim {
    fn dispatch_policy(&self) -> Option<crate::ThoughtDispatchPolicy> {
        let tid = self.owner_task_id.as_deref()?;
        if let Some(m) = &self.manager {
            return m.task_dispatch_policy(tid);
        }
        if let Some((win, disp)) = &self.dispatcher {
            return disp.task_dispatch_policy(tid, Some(win));
        }
        None
    }

    fn open_wiki(&self) -> Result<ide_store::wiki::WikiRepo, String> {
        let dir = self.data_dir.as_deref().ok_or_else(|| "LLM Wiki data directory is unavailable".to_owned())?;
        let store = ide_store::open_wiki(dir).map_err(|e| format!("failed to open LLM Wiki store: {e}"))?;
        Ok(ide_store::wiki::WikiRepo::new(store))
    }

    fn resolve_wiki_space(&self, raw: Option<&str>) -> String {
        match raw.map(str::trim) {
            Some("global") => "global".to_owned(),
            None | Some("") | Some("project") => format!("project:{}", ide_store::project_key(&self.cwd)),
            Some(other) => other.to_owned(),
        }
    }
    fn session_skill_dirs(&self, session_id: &str) -> Vec<PathBuf> {
        self.sessions
            .lock()
            .get(session_id)
            .map(|s| {
                s.skills
                    .iter()
                    .filter_map(|sk| sk.skill_file.parent().map(Path::to_path_buf))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn emit_update(&self, session_id: &str, update: Value) {
        if let Some(client) = self.client.get() {
            let _ = client.notify("session/update", json!({ "sessionId": session_id, "update": update }));
        }
    }

    async fn refresh_models(&self) -> Option<String> {
        let ext = ExternalConfig::load(&self.cwd);
        let endpoint = resolve_endpoint(&self.env, &ext).ok()?;
        let default_model = endpoint.model.clone();
        let http = if endpoint.is_loopback { &self.loopback_http } else { &self.http };
        let url = format!("{}/models", endpoint.base_url);
        let mut discovered = Vec::new();
        if let Ok(resp) = http
            .get(&url)
            .header("authorization", format!("Bearer {}", endpoint.api_key))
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
        if !default_model.is_empty() && !discovered.iter().any(|m| m.value == default_model) {
            discovered.insert(
                0,
                ModelOption {
                    value: default_model.clone(),
                    name: default_model.clone(),
                    description: Some("Default".into()),
                },
            );
        }
        *self.models.lock() = discovered;
        Some(default_model)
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

    async fn confirm_action(&self, session_id: &str, tool_id: &str, title: &str) -> bool {
        self.confirm_action_with_input(session_id, tool_id, title, None).await
    }

    async fn confirm_action_with_input(
        &self,
        session_id: &str,
        tool_id: &str,
        title: &str,
        raw_input: Option<Value>,
    ) -> bool {
        if self.sessions.lock().get(session_id).is_some_and(|s| s.allow_all) {
            return true;
        }
        let Some(client) = self.client.get().cloned() else { return false };
        let mut tool_call = json!({
            "toolCallId": tool_id,
            "kind": "execute",
            "title": title,
        });
        if let Some(raw) = raw_input {
            tool_call["rawInput"] = raw;
        }
        let params = json!({
            "sessionId": session_id,
            "toolCall": tool_call,
            "options": [
                { "optionId": "allow_once", "name": "Allow Once", "kind": "allow_once" },
                { "optionId": "allow_always", "name": "Always Allow", "kind": "allow_always" },
                { "optionId": "reject_once", "name": "Decline", "kind": "reject_once" }
            ]
        });
        let reply: Result<Value, RpcError> = client.request("session/request_permission", params, None).await;
        match reply.ok().and_then(|v| v.pointer("/outcome/optionId").and_then(Value::as_str).map(str::to_owned)).as_deref() {
            Some("allow_always") => {
                if let Some(s) = self.sessions.lock().get_mut(session_id) {
                    s.allow_all = true;
                }
                self.emit_update(
                    session_id,
                    json!({
                        "sessionUpdate": "config_option_update",
                        "configOptions": self.config_options(session_id),
                    }),
                );
                true
            }
            Some("allow_once") => true,
            _ => false,
        }
    }

    async fn handle_prompt(&self, params: Value) -> RpcResult {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| err_invalid("missing sessionId"))?
            .to_owned();

        let ext = ExternalConfig::load(&self.cwd);
        let endpoint = resolve_endpoint(&self.env, &ext)?;
        let memory = match &self.app_store {
            Some(store) => MemoryStore::with_store(store.clone(), &self.cwd),
            None => MemoryStore::for_workspace(&self.cwd),
        };

        let PromptInput { text: user_text, image_urls } = extract_prompt(&params, &self.cwd)?;
        let cancel = CancellationToken::new();

        let (instructions, selected_model, session_skills, mut history) = {
            let mut sessions = self.sessions.lock();
            let s = sessions.entry(session_id.clone()).or_default();
            s.cancel = Some(cancel.clone());
            strip_old_images(&mut s.messages);
            s.messages.push(user_message(&user_text, &image_urls));
            compact_messages(&mut s.messages, CONTEXT_BUDGET_CHARS);
            (s.instructions.clone(), s.model.clone(), s.skills.clone(), s.messages.clone())
        };
        let active_model = selected_model
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| endpoint.model.clone());

        let windows_section = self
            .dispatcher
            .as_ref()
            .and_then(|(w, d)| d.prompt_windows_section(Some(w)));
        let disabled_tools = crate::parse_disabled_list(&self.env, crate::AGENT_DISABLED_TOOLS_ENV);
        let plugin_mcp_bridge = self.manager.as_ref().and_then(|m| m.plugin_mcp_bridge());
        let plugin_mcp_tools = plugin_mcp_bridge.as_ref().map(|b| b.list_tools()).unwrap_or_default();
        let has_browser_pro = plugin_mcp_tools
            .iter()
            .any(|t| t.name.starts_with(crate::browser_pro::TOOL_PREFIX) && !disabled_tools.contains(t.name.as_str()));
        let mut system_prompt = build_system_prompt(
            &self.cwd,
            &ext,
            &memory,
            instructions.as_deref(),
            windows_section.as_deref(),
            &session_skills,
            &user_text,
        );
        if let Some(policy) = self.dispatch_policy() {
            let installed: Vec<(String, String)> = self
                .dispatcher
                .as_ref()
                .map(|(w, d)| d.installed_provider_pairs(Some(w)))
                .or_else(|| {
                    self.manager.as_ref().map(|m| {
                        m.providers()
                            .into_iter()
                            .filter(|p| p.installed && p.id != crate::thought_agent::PROVIDER_ID)
                            .map(|p| (p.id, p.name))
                            .collect()
                    })
                })
                .unwrap_or_default();
            let section = policy.render_prompt_section(&installed);
            if !section.is_empty() {
                system_prompt.push_str(&section);
            }
        }
        if has_browser_pro && !system_prompt.contains("<browser_pro_priority>") {
            system_prompt.push_str("\n\n");
            system_prompt.push_str(crate::browser_pro::PRIORITY_HINT);
        }
        let in_swarm = self.active_swarm_context().is_some();
        if in_swarm && !system_prompt.contains("<swarm_mode>") {
            system_prompt.push_str(
                "\n\n<swarm_mode>\nThis session is participating in an active Swarm. \
                 Use the Swarm board tools (`swarm`, `post_message`, `read_board`) as instructed by \
                 the Swarm guide instead of `workflow_plan_graph` or standalone `agent_spawn`.\n</swarm_mode>",
            );
        }
        let http = if endpoint.is_loopback { &self.loopback_http } else { &self.http };
        let mut all_tools = builtin_tools_schema();
        if let Some(arr) = all_tools.as_array_mut() {
            let mut seen: HashSet<String> = arr
                .iter()
                .filter_map(|v| v.pointer("/function/name").and_then(Value::as_str).map(str::to_owned))
                .collect();
            for tool in &plugin_mcp_tools {
                if !seen.insert(tool.name.clone()) {
                    continue;
                }
                arr.push(json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema,
                    }
                }));
            }
        }
        let mut tools_schema = filter_tools_schema(all_tools, &disabled_tools);
        if in_swarm && let Some(arr) = tools_schema.as_array_mut() {
            let mut seen: HashSet<String> = arr
                .iter()
                .filter_map(|v| v.pointer("/function/name").and_then(Value::as_str).map(str::to_owned))
                .collect();
            for (name, desc, input_schema, _read_only) in crate::swarm::tool_schemas() {
                if !seen.insert(name.to_owned()) {
                    continue;
                }
                arr.push(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": desc,
                        "parameters": input_schema,
                    }
                }));
            }
        }

        let mut total_input: u64 = 0;
        let mut total_output: u64 = 0;
        let mut total_cached: u64 = 0;
        let mut stop_reason = "end_turn";

        let mut round = 0usize;
        loop {
            if cancel.is_cancelled() {
                stop_reason = "cancelled";
                break;
            }
            // Out of tool rounds: collect every outstanding worker, then force a tool-free summary turn.
            let final_round = round >= MAX_TOOL_ROUNDS;
            if final_round {
                if let Some(report) = self.settle_pending(&session_id, &cancel).await {
                    history.push(json!({ "role": "user", "content": report }));
                }
                if cancel.is_cancelled() {
                    stop_reason = "cancelled";
                    break;
                }
                history.push(json!({ "role": "user", "content": TOOL_BUDGET_EXHAUSTED_NOTE }));
            }
            let mut api_messages = Vec::with_capacity(history.len() + 1);
            api_messages.push(json!({ "role": "system", "content": system_prompt }));
            api_messages.extend(history.iter().cloned());

            let mut req_body = json!({
                "model": active_model,
                "messages": api_messages,
                "stream": true,
                "stream_options": { "include_usage": true },
            });
            if !final_round {
                req_body["tools"] = tools_schema.clone();
            }
            let bytes = serde_json::to_vec(&req_body).map_err(|e| err_internal(e.to_string()))?;
            let url = format!("{}/chat/completions", endpoint.base_url);

            let send_fut = http
                .post(&url)
                .header("authorization", format!("Bearer {}", endpoint.api_key))
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .body(bytes)
                .timeout(Duration::from_secs(300))
                .send();
            let resp = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    stop_reason = "cancelled";
                    break;
                }
                res = send_fut => res.map_err(|e| err_internal(format!("ThoughtWorker inference request failed: {e}")))?,
            };

            if !resp.status().is_success() {
                let code = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                return Err(err_internal(format!("Inference HTTP {code}: {}", body.trim())));
            }

            let turn = self.consume_chat_stream(&session_id, resp, &cancel).await?;
            total_input += turn.input_tokens;
            total_output += turn.output_tokens;
            total_cached += turn.cached_tokens;

            if cancel.is_cancelled() {
                stop_reason = "cancelled";
                break;
            }

            if turn.tool_calls.is_empty() || final_round {
                if !turn.content.is_empty() {
                    history.push(json!({ "role": "assistant", "content": turn.content }));
                }
                // Completion gate: never end the turn while delegated workers are unfinished or
                // their results were never collected. Waits without a time limit until cancelled.
                if !final_round && let Some(report) = self.settle_pending(&session_id, &cancel).await {
                    if cancel.is_cancelled() {
                        stop_reason = "cancelled";
                        break;
                    }
                    history.push(json!({ "role": "user", "content": report }));
                    round += 1;
                    continue;
                }
                if cancel.is_cancelled() {
                    stop_reason = "cancelled";
                }
                break;
            }

            // Record assistant tool_calls message, execute each tool, append tool results.
            let assistant_msg = json!({
                "role": "assistant",
                "content": if turn.content.is_empty() { Value::Null } else { Value::String(turn.content) },
                "tool_calls": turn.tool_calls.iter().map(|tc| json!({
                    "id": tc.id,
                    "type": "function",
                    "function": { "name": tc.name, "arguments": tc.arguments }
                })).collect::<Vec<_>>(),
            });
            history.push(assistant_msg);

            for tc in turn.tool_calls {
                if cancel.is_cancelled() {
                    stop_reason = "cancelled";
                    break;
                }
                let result = self.execute_tool(&session_id, &tc, &memory).await;
                self.track_pending(&session_id, &tc.name, &tc.arguments, &result);
                history.push(json!({
                    "role": "tool",
                    "tool_call_id": tc.id,
                    "content": result,
                }));
            }
            compact_messages(&mut history, CONTEXT_BUDGET_CHARS);
            round += 1;
        }

        // Persist updated session history and clear active cancel token. A manual cancel also drops the
        // outstanding-worker list so the next turn is not blocked by workers the user stopped waiting on.
        if let Some(s) = self.sessions.lock().get_mut(&session_id) {
            s.messages = history;
            s.cancel = None;
            if stop_reason == "cancelled" {
                s.pending.clear();
            }
        }

        Ok(json!({
            "stopReason": stop_reason,
            "usage": {
                "inputTokens": total_input,
                "cachedReadTokens": total_cached,
                "outputTokens": total_output,
            }
        }))
    }

    async fn consume_chat_stream(
        &self,
        session_id: &str,
        mut resp: reqwest::Response,
        cancel: &CancellationToken,
    ) -> Result<StreamedTurn, (i64, String)> {
        let mut buf = String::new();
        let mut content = String::new();
        let mut tool_calls: Vec<AccumulatedToolCall> = Vec::new();
        let mut input_tokens = 0u64;
        let mut output_tokens = 0u64;
        let mut cached_tokens = 0u64;

        while let Some(chunk) = resp.chunk().await.map_err(|e| err_internal(format!("SSE stream error: {e}")))? {
            if cancel.is_cancelled() {
                break;
            }
            buf.push_str(&String::from_utf8_lossy(chunk.as_ref()));
            while let Some(line) = take_line(&mut buf) {
                let line = line.trim();
                let Some(data) = line.strip_prefix("data:") else { continue };
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let Ok(ev) = serde_json::from_str::<Value>(data) else { continue };
                if let Some(usage) = ev.get("usage").filter(|u| u.is_object()) {
                    input_tokens = usage.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(input_tokens);
                    output_tokens = usage.get("completion_tokens").and_then(Value::as_u64).unwrap_or(output_tokens);
                    cached_tokens = usage
                        .pointer("/prompt_tokens_details/cached_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(cached_tokens);
                }
                let Some(delta) = ev.pointer("/choices/0/delta") else { continue };
                if let Some(reasoning) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                    && !reasoning.is_empty()
                {
                    self.emit_update(
                        session_id,
                        json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "content": { "type": "text", "text": reasoning },
                        }),
                    );
                }
                if let Some(text) = delta.get("content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    content.push_str(text);
                    self.emit_update(
                        session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": text },
                        }),
                    );
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        while tool_calls.len() <= idx {
                            tool_calls.push(AccumulatedToolCall::default());
                        }
                        let slot = &mut tool_calls[idx];
                        if let Some(id) = tc.get("id").and_then(Value::as_str)
                            && !id.is_empty()
                        {
                            slot.id = id.to_owned();
                        }
                        if let Some(name) = tc.pointer("/function/name").and_then(Value::as_str) {
                            slot.name.push_str(name);
                        }
                        if let Some(args) = tc.pointer("/function/arguments").and_then(Value::as_str) {
                            slot.arguments.push_str(args);
                        }
                    }
                }
            }
        }

        for (i, tc) in tool_calls.iter_mut().enumerate() {
            if tc.id.is_empty() {
                tc.id = format!("call_{i}");
            }
        }
        tool_calls.retain(|tc| !tc.name.is_empty());

        Ok(StreamedTurn { content, tool_calls, input_tokens, output_tokens, cached_tokens })
    }

    async fn execute_tool(&self, session_id: &str, tc: &AccumulatedToolCall, memory: &MemoryStore) -> String {
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        let call_id = format!("ta-tool-{}", tc.id);
        let title = format!("{}({})", tc.name, summarize_args(&args));
        let kind = match tc.name.as_str() {
            "read_file" | "list_dir" | "macos_ui_inspect" | "wiki_read" | "wiki_index" | "memory_list" => "read",
            "memory_search" | "wiki_search" => "search",
            "write_file" | "memory_save" | "memory_delete" => "edit",
            "run_command" | "macos_ui_control" => "execute",
            n if n.starts_with("search_") || n.starts_with("find_") => "search",
            n if n.starts_with("get_") || n.starts_with("list_") || n.starts_with("read_") => "read",
            n if n.starts_with("create_") || n.starts_with("replace_") || n.starts_with("apply_") => "edit",
            n if n.starts_with("execute_") || n.starts_with("run_") => "execute",
            _ => "other",
        };
        let mut call_update = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call_id,
            "title": title,
            "kind": kind,
            "status": "in_progress",
        });
        if kind == "execute" {
            call_update["rawInput"] = args.clone();
        }
        self.emit_update(session_id, call_update);

        let disabled_tools = crate::parse_disabled_list(&self.env, crate::AGENT_DISABLED_TOOLS_ENV);
        let is_swarm_tool = matches!(tc.name.as_str(), "swarm" | "post_message" | "read_board");
        let result: Result<String, String> = if !is_swarm_tool && disabled_tools.contains(tc.name.as_str()) {
            Err(format!("tool `{}` is disabled for this agent", tc.name))
        } else {
            match tc.name.as_str() {
            "swarm" | "post_message" | "read_board" => self.tool_swarm(&tc.name, args).await,
            "memory_list" => {
                let tag = args.get("tag").and_then(Value::as_str);
                let author = args.get("author").and_then(Value::as_str);
                let project = args.get("project").and_then(Value::as_str);
                let all_projects = args.get("allProjects").and_then(Value::as_bool).unwrap_or(true);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 100) as usize;
                match args.get("origin").and_then(Value::as_str).map(crate::MemoryOrigin::parse).transpose() {
                    Ok(origin) => {
                        let hits = memory.search_filtered("", tag, author, origin, project, all_projects, limit);
                        Ok(serde_json::to_string_pretty(&hits).unwrap_or_else(|_| "[]".into()))
                    }
                    Err(e) => Err(e.message),
                }
            }
            "memory_save" => {
                let key = args.get("key").and_then(Value::as_str).unwrap_or("");
                let content = args.get("content").and_then(Value::as_str).unwrap_or("");
                let tags: Vec<String> = args
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                let previous_key = args.get("previousKey").and_then(Value::as_str);
                let target_project = args.get("scope").or_else(|| args.get("project")).and_then(Value::as_str);
                let tier = args
                    .get("tier")
                    .and_then(Value::as_str)
                    .and_then(|raw| crate::MemoryTier::parse(raw).ok())
                    .unwrap_or(crate::MemoryTier::L1);
                let generalizability = args
                    .get("generalizability")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let origin = args
                    .get("origin")
                    .and_then(Value::as_str)
                    .and_then(|raw| crate::MemoryOrigin::parse(raw).ok())
                    .unwrap_or(crate::MemoryOrigin::Auto);
                let author = args
                    .get("author")
                    .or_else(|| args.get("agent"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("thought-agent");
                if key.trim().is_empty() || content.trim().is_empty() {
                    Err("key and content are required".into())
                } else {
                    memory
                        .save_tiered(
                            target_project,
                            key,
                            content,
                            tags,
                            previous_key,
                            origin,
                            author,
                            crate::MemorySaveMeta {
                                tier,
                                generalizability,
                                ..Default::default()
                            },
                        )
                        .map(|item| serde_json::to_string(&item).unwrap_or_else(|_| "saved".into()))
                        .map_err(|e| e.message)
                }
            }
            "memory_search" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let tier = args
                    .get("tier")
                    .and_then(Value::as_str)
                    .and_then(|raw| crate::MemoryTier::parse(raw).ok());
                let tag = args.get("tag").and_then(Value::as_str);
                let author = args.get("author").and_then(Value::as_str);
                let project = args.get("project").and_then(Value::as_str);
                let all_projects = args.get("allProjects").and_then(Value::as_bool).unwrap_or(true);
                let origin = args
                    .get("origin")
                    .and_then(Value::as_str)
                    .and_then(|raw| crate::MemoryOrigin::parse(raw).ok());
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(15).clamp(1, 100) as usize;
                let res = memory.search_weighted(query, tier, tag, author, origin, project, all_projects, limit);
                Ok(serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into()))
            }
            "wiki_search" => {
                let query = args.get("q").or_else(|| args.get("query")).and_then(Value::as_str).unwrap_or("");
                let space_arg = args.get("space").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10).clamp(1, 50) as usize;
                let space = self.resolve_wiki_space(space_arg);
                self.open_wiki().and_then(|wiki| {
                    let mut hits = wiki.search(&space, query, None, limit).map_err(|e| e.to_string())?;
                    let mut used_space = space.clone();
                    if hits.is_empty() && space_arg.is_none() && space != "global" {
                        if let Ok(global_hits) = wiki.search("global", query, None, limit)
                            && !global_hits.is_empty()
                        {
                            hits = global_hits;
                            used_space = "global".to_owned();
                        }
                    }
                    Ok(serde_json::to_string_pretty(&json!({
                        "space": used_space,
                        "query": query,
                        "hits": hits,
                    }))
                    .unwrap_or_else(|_| "{}".into()))
                })
            }
            "wiki_read" => {
                let page_name = args.get("page").and_then(Value::as_str).unwrap_or("");
                let space_arg = args.get("space").and_then(Value::as_str);
                let space = self.resolve_wiki_space(space_arg);
                if page_name.trim().is_empty() {
                    Err("page is required".into())
                } else {
                    self.open_wiki().and_then(|wiki| {
                        let found = wiki
                            .resolve(&space, page_name)
                            .map_err(|e| e.to_string())?
                            .or_else(|| {
                                if space_arg.is_none() && space != "global" {
                                    wiki.resolve("global", page_name).ok().flatten()
                                } else {
                                    None
                                }
                            });
                        match found {
                            Some(page) => Ok(serde_json::to_string_pretty(&page).unwrap_or_else(|_| "{}".into())),
                            None => Err(format!("no wiki page `{page_name}` found")),
                        }
                    })
                }
            }
            "wiki_index" => {
                let space_arg = args.get("space").and_then(Value::as_str);
                let space = self.resolve_wiki_space(space_arg);
                self.open_wiki().and_then(|wiki| {
                    let pages = wiki.index(&space).map_err(|e| e.to_string())?;
                    Ok(serde_json::to_string_pretty(&json!({
                        "space": space,
                        "pages": pages,
                    }))
                    .unwrap_or_else(|_| "{}".into()))
                })
            }
            "memory_delete" => {
                let key = args.get("key").and_then(Value::as_str).unwrap_or("");
                let project = args.get("projectKey").or_else(|| args.get("project")).and_then(Value::as_str);
                memory
                    .delete(project, key)
                    .map(|deleted| json!({ "deleted": deleted }).to_string())
                    .map_err(|e| e.message)
            }
            "read_file" => {
                let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
                let skill_dirs = self.session_skill_dirs(session_id);
                let path = resolve_readable_path(&self.cwd, &skill_dirs, rel);
                match path {
                    Ok(p) => std::fs::read_to_string(&p)
                        .map(|s| truncate_chars(&s, 24_000))
                        .map_err(|e| format!("failed to read {}: {e}", p.display())),
                    Err(e) => Err(e),
                }
            }
            "list_dir" => {
                let rel = args.get("path").and_then(Value::as_str).unwrap_or(".");
                let skill_dirs = self.session_skill_dirs(session_id);
                match resolve_readable_path(&self.cwd, &skill_dirs, rel) {
                    Ok(p) => match std::fs::read_dir(&p) {
                        Ok(rd) => {
                            let mut names: Vec<String> = rd
                                .filter_map(Result::ok)
                                .map(|e| {
                                    let mut n = e.file_name().to_string_lossy().into_owned();
                                    if e.file_type().is_ok_and(|t| t.is_dir()) {
                                        n.push('/');
                                    }
                                    n
                                })
                                .collect();
                            names.sort();
                            Ok(names.into_iter().take(200).collect::<Vec<_>>().join("\n"))
                        }
                        Err(e) => Err(format!("failed to list {}: {e}", p.display())),
                    },
                    Err(e) => Err(e),
                }
            }
            "write_file" => {
                let rel = args.get("path").and_then(Value::as_str).unwrap_or("");
                let content = args.get("content").and_then(Value::as_str).unwrap_or("");
                if !self
                    .confirm_action_with_input(
                        session_id,
                        &call_id,
                        &format!("Write file `{rel}`"),
                        Some(json!({ "path": rel })),
                    )
                    .await
                {
                    Err("User declined write_file".into())
                } else {
                    match resolve_workspace_path(&self.cwd, rel) {
                        Ok(p) => {
                            if let Some(parent) = p.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            std::fs::write(&p, content)
                                .map(|()| format!("Wrote {} bytes to {}", content.len(), rel))
                                .map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            "run_command" => {
                let command = args.get("command").and_then(Value::as_str).unwrap_or("");
                if command.trim().is_empty() {
                    Err("command must not be empty".into())
                } else if !self
                    .confirm_action_with_input(
                        session_id,
                        &call_id,
                        &format!("Run command: {command}"),
                        Some(json!({ "command": command })),
                    )
                    .await
                {
                    Err("User declined run_command".into())
                } else {
                    let cancel = self.session_cancel(session_id);
                    run_shell_streaming(&self.cwd, command, &cancel, |snapshot| {
                        self.emit_update(
                            session_id,
                            json!({
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": call_id,
                                "status": "in_progress",
                                "content": [{ "type": "content", "content": { "type": "text", "text": snapshot } }],
                            }),
                        );
                    })
                    .await
                }
            }
            "agent_list_windows" => self.tool_agent_list_windows(),
            "agent_list_providers" => self.tool_agent_list_providers(&args),
            "agent_list_tasks" => self.tool_agent_list_tasks(&args),
            "agent_spawn" => self.tool_agent_spawn(&args, &self.session_cancel(session_id)).await,
            "agent_dispatch" => self.tool_agent_dispatch(&args, &self.session_cancel(session_id)).await,
            "agent_wait" => self.tool_agent_wait(&args, &self.session_cancel(session_id)).await,
            "agent_stop" => self.tool_agent_stop(&args),
            "agent_read_output" => self.tool_agent_read_output(&args),
            "agent_relay_message" => self.tool_agent_relay_message(&args, &self.session_cancel(session_id)).await,
            "workflow_plan_graph" => self.tool_workflow_plan_graph(&args),
            "workflow_execute_graph" => self.tool_workflow_execute_graph(&args, &self.session_cancel(session_id)).await,
            "workflow_get_graph" => self.tool_workflow_get_graph(&args),
            "workflow_node_feedback" => self.tool_workflow_node_feedback(&args),
            "workflow_control_graph" => self.tool_workflow_control_graph(&args),
            #[cfg(target_os = "macos")]
            "macos_ui_inspect" => match serde_json::from_value::<crate::macos_ui::InspectRequest>(args) {
                Err(e) => Err(format!("invalid macos_ui_inspect arguments: {e}")),
                Ok(req) => {
                    let cancel = self
                        .sessions
                        .lock()
                        .get(session_id)
                        .and_then(|s| s.cancel.clone())
                        .unwrap_or_default();
                    crate::macos_ui::inspect(req, cancel)
                        .await
                        .map(|v| serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()))
                        .map_err(|e| e.message)
                }
            },
            #[cfg(target_os = "macos")]
            "macos_ui_control" => match serde_json::from_value::<crate::macos_ui::ControlRequest>(args)
                .map_err(|e| format!("invalid macos_ui_control arguments: {e}"))
                .and_then(|req| req.validate_and_normalize().map_err(|e| e.message))
            {
                Err(e) => Err(e),
                Ok(normalized) => {
                    if !self.confirm_action(session_id, &call_id, &normalized.summary()).await {
                        Err("User declined macos_ui_control".into())
                    } else {
                        let cancel = self
                            .sessions
                            .lock()
                            .get(session_id)
                            .and_then(|s| s.cancel.clone())
                            .unwrap_or_default();
                        crate::macos_ui::control(normalized, cancel)
                            .await
                            .map(|v| serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()))
                            .map_err(|e| e.message)
                    }
                }
            },
            other => {
                if let Some(bridge) = self.manager.as_ref().and_then(|m| m.plugin_mcp_bridge())
                    && let Some(tool_def) = bridge.list_tools().into_iter().find(|t| t.name == other)
                {
                    if tool_def.destructive
                        && !self
                            .confirm_action(session_id, &call_id, &format!("Run tool `{other}`"))
                            .await
                    {
                        Err(format!("User declined {other}"))
                    } else {
                        let cancel = self
                            .sessions
                            .lock()
                            .get(session_id)
                            .and_then(|s| s.cancel.clone())
                            .unwrap_or_default();
                        let name = other.to_owned();
                        let args_str = args.to_string();
                        tokio::task::spawn_blocking(move || bridge.call_tool(&name, &args_str, &cancel))
                            .await
                            .map_err(|e| format!("bridged tool failed: {e}"))
                            .and_then(|res| res.map_err(|e| e.message))
                    }
                } else {
                    Err(format!("unknown tool `{other}`"))
                }
            }
            }
        };

        let (failed, text) = match result {
            Ok(out) => (false, out),
            Err(err) => (true, format!("Error: {err}")),
        };
        let ui_text = if tc.name == "run_command" {
            tail_chars(&text, SHELL_STREAM_UI_CHARS)
        } else {
            truncate_chars(&text, 4_000)
        };
        self.emit_update(
            session_id,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": call_id,
                "status": if failed { "failed" } else { "completed" },
                "content": [{ "type": "content", "content": { "type": "text", "text": ui_text } }],
            }),
        );
        text
    }

    fn require_manager(&self) -> Result<Arc<crate::AgentManager>, String> {
        self.manager
            .clone()
            .ok_or_else(|| "Multi-agent orchestration manager is not attached to this session.".to_owned())
    }

    fn active_swarm_context(&self) -> Option<(Arc<crate::AgentManager>, String)> {
        let manager = self.manager.as_ref()?;
        let task_id = self.owner_task_id.as_deref()?;
        manager.active_swarm_member(task_id).then(|| (Arc::clone(manager), task_id.to_owned()))
    }

    async fn tool_swarm(&self, name: &str, args: Value) -> Result<String, String> {
        let Some((manager, task_id)) = self.active_swarm_context() else {
            return Err("Swarm session expired".into());
        };
        manager.swarm_tool(&task_id, name, args).await.map_err(|e| e.message)
    }

    fn tool_agent_list_windows(&self) -> Result<String, String> {
        if let Some((current, dispatcher)) = &self.dispatcher {
            let windows = dispatcher.list_windows(Some(current));
            return Ok(serde_json::to_string_pretty(&json!({
                "currentWindow": current,
                "windows": windows,
            }))
            .unwrap_or_else(|_| "{}".into()));
        }
        let agents = self.require_manager()?;
        let tasks = agents.list_tasks();
        let active_tasks = tasks.iter().filter(|t| t.status != crate::AgentStatus::Archived).count();
        let busy_tasks = tasks
            .iter()
            .filter(|t| matches!(t.status, crate::AgentStatus::Starting | crate::AgentStatus::Running | crate::AgentStatus::NeedsInput))
            .count();
        let installed_providers = agents.providers().into_iter().filter(|p| p.installed).count();
        let project_name = self
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.cwd.to_string_lossy().into_owned());
        Ok(serde_json::to_string_pretty(&json!({
            "currentWindow": "current",
            "windows": [{
                "window": "current",
                "projectName": project_name,
                "projectRoot": self.cwd.to_string_lossy(),
                "current": true,
                "trusted": true,
                "light": false,
                "activeTasks": active_tasks,
                "busyTasks": busy_tasks,
                "installedProviders": installed_providers,
            }]
        }))
        .unwrap_or_else(|_| "{}".into()))
    }

    fn tool_agent_list_providers(&self, args: &Value) -> Result<String, String> {
        let window_arg = args.get("window").and_then(Value::as_str);
        let policy = self.dispatch_policy();
        if let Some((current, dispatcher)) = &self.dispatcher {
            let (win, raw) = dispatcher.list_providers(window_arg, Some(current)).map_err(|e| e.message)?;
            let providers: Vec<Value> = raw
                .into_iter()
                .map(|p| format_provider_info_with_policy(p, policy.as_ref()))
                .collect();
            return Ok(serde_json::to_string_pretty(&json!({
                "window": win.window,
                "projectName": win.project_name,
                "projectRoot": win.project_root,
                "providers": providers,
            }))
            .unwrap_or_else(|_| "{}".into()));
        }
        let agents = self.require_manager()?;
        let providers: Vec<Value> = agents
            .providers()
            .into_iter()
            .map(|p| format_provider_info_with_policy(p, policy.as_ref()))
            .collect();
        Ok(serde_json::to_string_pretty(&json!({ "providers": providers })).unwrap_or_else(|_| "{}".into()))
    }

    fn tool_agent_list_tasks(&self, args: &Value) -> Result<String, String> {
        let provider_filter = args.get("provider").and_then(Value::as_str);
        let status_filter = args.get("status").and_then(Value::as_str);
        let include_archived = args.get("includeArchived").and_then(Value::as_bool).unwrap_or(false);
        let window_arg = args.get("window").and_then(Value::as_str);
        let all_windows = args.get("allWindows").and_then(Value::as_bool).unwrap_or(window_arg.is_none());

        if let Some((current, dispatcher)) = &self.dispatcher {
            let items = dispatcher
                .list_tasks(window_arg, Some(current), all_windows, provider_filter, status_filter, include_archived)
                .map_err(|e| e.message)?;
            let tasks: Vec<Value> = items
                .into_iter()
                .map(|item| {
                    let t = item.task;
                    json!({
                        "id": t.id,
                        "window": item.window,
                        "projectName": item.project_name,
                        "projectRoot": item.project_root,
                        "currentWindow": item.current,
                        "provider": t.provider,
                        "title": t.title,
                        "status": t.status,
                        "model": t.model,
                        "isolation": t.isolation,
                        "error": t.error,
                    })
                })
                .collect();
            return Ok(serde_json::to_string_pretty(&json!({ "tasks": tasks })).unwrap_or_else(|_| "{}".into()));
        }

        let agents = self.require_manager()?;
        let tasks: Vec<Value> = agents
            .list_tasks()
            .into_iter()
            .filter(|t| {
                if !include_archived && matches!(t.status, crate::AgentStatus::Archived) {
                    return false;
                }
                if let Some(pf) = provider_filter
                    && !t.provider.eq_ignore_ascii_case(pf)
                {
                    return false;
                }
                if let Some(sf) = status_filter {
                    let s = serde_json::to_value(t.status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    if !s.eq_ignore_ascii_case(sf) {
                        return false;
                    }
                }
                true
            })
            .map(|t| {
                json!({
                    "id": t.id,
                    "provider": t.provider,
                    "title": t.title,
                    "status": t.status,
                    "model": t.model,
                    "isolation": t.isolation,
                    "error": t.error,
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&json!({ "tasks": tasks })).unwrap_or_else(|_| "{}".into()))
    }

    async fn wait_for_task(
        &self,
        agents: &crate::AgentManager,
        task_id: &str,
        timeout_secs: Option<u64>,
        cancel: &CancellationToken,
    ) -> Value {
        let started = std::time::Instant::now();
        let deadline = timeout_secs.map(|s| started + Duration::from_secs(s.max(1)));
        // Give the spawned turn a brief moment to enter Running before polling for completion.
        sleep_or_cancel(Duration::from_millis(250), cancel).await;
        loop {
            let (busy, snapshot) = local_task_snapshot(agents, task_id);
            if !busy || cancel.is_cancelled() || deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                return snapshot;
            }
            sleep_or_cancel(crate::wait_poll_interval(started.elapsed()), cancel).await;
        }
    }

    fn session_cancel(&self, session_id: &str) -> CancellationToken {
        self.sessions.lock().get(session_id).and_then(|s| s.cancel.clone()).unwrap_or_default()
    }

    /// Updates the session's outstanding-worker list from an `agent_*` tool result: tasks this
    /// session delegated are tracked until a completed result for them is returned to the model.
    fn track_pending(&self, session_id: &str, tool: &str, raw_args: &str, result: &str) {
        let Ok(out) = serde_json::from_str::<Value>(result) else { return };
        let args: Value = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
        let mut add: Vec<PendingTask> = Vec::new();
        let mut done: Vec<String> = Vec::new();
        let task_of = |v: &Value| {
            v.get("taskId").or_else(|| v.get("toTaskId")).and_then(Value::as_str).map(str::to_owned)
        };
        let completed = |v: &Value| v.get("completed").and_then(Value::as_bool).unwrap_or(false);
        match tool {
            "agent_spawn" | "agent_dispatch" | "agent_relay_message" => {
                if let Some(id) = task_of(&out) {
                    if completed(&out) {
                        done.push(id);
                    } else {
                        let window = out.get("window").and_then(Value::as_str).map(str::to_owned);
                        add.push(PendingTask { task_id: id, window });
                    }
                }
            }
            "agent_wait" => {
                for item in out.get("results").and_then(Value::as_array).into_iter().flatten() {
                    if let Some(id) = task_of(item)
                        && (completed(item) || item.get("status").is_none())
                    {
                        done.push(id);
                    }
                }
            }
            "agent_stop" => done.extend(task_of(&out).or_else(|| task_of(&args))),
            _ => return,
        }
        if let Some(s) = self.sessions.lock().get_mut(session_id) {
            s.pending.retain(|p| !done.contains(&p.task_id));
            for p in add {
                if !s.pending.iter().any(|q| q.task_id == p.task_id) {
                    s.pending.push(p);
                }
            }
        }
    }

    fn pending_snapshot(&self, task: &PendingTask) -> (bool, Value) {
        if let Some((current, dispatcher)) = &self.dispatcher {
            return match dispatcher.task_snapshot(&task.task_id, task.window.as_deref(), Some(current)) {
                Ok(res) => (!res.completed, format_wait_result(res)),
                Err(e) => (false, json!({ "taskId": task.task_id, "completed": false, "error": e.message })),
            };
        }
        match &self.manager {
            Some(agents) => local_task_snapshot(agents, &task.task_id),
            None => (false, json!({ "taskId": task.task_id, "completed": false, "error": "agent manager unavailable" })),
        }
    }

    /// Completion gate: blocks (with no time limit, polling with backoff) until every worker this
    /// session delegated has finished, then returns a `<worker_results>` report for the model.
    /// Returns `None` when nothing is outstanding or the wait was cancelled by the user.
    async fn settle_pending(&self, session_id: &str, cancel: &CancellationToken) -> Option<String> {
        let pending = self.sessions.lock().get(session_id).map(|s| s.pending.clone()).unwrap_or_default();
        if pending.is_empty() {
            return None;
        }
        let started = std::time::Instant::now();
        let call_id = format!("ta-await-{}", uuid::Uuid::new_v4());
        let mut announced = false;
        let mut last_busy: Vec<String> = Vec::new();
        let mut last_emit = started;
        let results = loop {
            let snaps: Vec<(bool, Value)> = pending.iter().map(|t| self.pending_snapshot(t)).collect();
            let busy: Vec<String> = snaps
                .iter()
                .filter(|(b, _)| *b)
                .map(|(_, v)| {
                    let id = v.get("taskId").and_then(Value::as_str).unwrap_or("?");
                    let title = v.get("title").and_then(Value::as_str).unwrap_or("");
                    let status = v.get("status").and_then(Value::as_str).unwrap_or("running");
                    format!("- {} [{status}] {}", short_id(id), truncate_chars(title, 60))
                })
                .collect();
            if busy.is_empty() || cancel.is_cancelled() {
                break snaps;
            }
            if !announced {
                announced = true;
                self.emit_update(
                    session_id,
                    json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": call_id,
                        "title": format!("Waiting for {} delegated worker(s) to finish", pending.len()),
                        "kind": "other",
                        "status": "in_progress",
                    }),
                );
            }
            if busy != last_busy || last_emit.elapsed() >= Duration::from_secs(15) {
                let text = format!(
                    "Waiting {} for {}/{} worker(s) (no time limit; cancel the turn to stop waiting):\n{}",
                    format_elapsed(started.elapsed()),
                    busy.len(),
                    pending.len(),
                    busy.join("\n")
                );
                self.emit_update(
                    session_id,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id,
                        "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
                    }),
                );
                last_busy = busy;
                last_emit = std::time::Instant::now();
            }
            sleep_or_cancel(crate::wait_poll_interval(started.elapsed()), cancel).await;
        };

        let cancelled = cancel.is_cancelled();
        if announced {
            self.emit_update(
                session_id,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": if cancelled { "failed" } else { "completed" },
                    "content": [{ "type": "content", "content": { "type": "text", "text": if cancelled {
                        format!("Stopped waiting after {} (cancelled by user).", format_elapsed(started.elapsed()))
                    } else {
                        format!("All {} worker(s) finished after {}.", pending.len(), format_elapsed(started.elapsed()))
                    } } }],
                }),
            );
        }
        if cancelled {
            return None;
        }
        if let Some(s) = self.sessions.lock().get_mut(session_id) {
            s.pending.retain(|p| !pending.contains(p));
        }
        let items: Vec<Value> = results
            .into_iter()
            .map(|(_, mut v)| {
                if let Some(reply) = v.get("reply").and_then(Value::as_str) {
                    v["reply"] = Value::String(truncate_chars(reply, 8_000));
                }
                // The full reply is included; drop the noisy entry log to save context.
                if let Some(obj) = v.as_object_mut() {
                    obj.remove("entries");
                }
                v
            })
            .collect();
        Some(format!(
            "<worker_results>\n{}\n</worker_results>\n<orchestrator_notice>Every worker you delegated in this turn has \
             now finished (results above). Verify them against the acceptance criteria, follow up with workers if \
             something is incomplete or failed, then give the user the final unified summary.</orchestrator_notice>",
            serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
        ))
    }

    async fn tool_agent_spawn(&self, args: &Value, cancel: &CancellationToken) -> Result<String, String> {
        let provider = args.get("provider").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        let mut prompt_text = args.get("prompt").and_then(Value::as_str).unwrap_or("").to_owned();
        if provider.is_empty() || prompt_text.trim().is_empty() {
            return Err("provider and prompt are required".into());
        }
        let policy = self.dispatch_policy();
        if let Some(pol) = &policy
            && !pol.is_provider_allowed(&provider)
        {
            return Err(format!(
                "agent `{provider}` is not enabled in ThoughtWorker's Dispatchable Agents policy"
            ));
        }
        let explicit_contract: Option<crate::AgentReturnContract> = args
            .get("returnContract")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok());
        let effective_contract = match &policy {
            Some(pol) => pol.effective_contract(Some(&provider), explicit_contract.as_ref()),
            None => explicit_contract.map(|c| c.normalized()).filter(|c| !c.is_empty()),
        };
        if let Some(contract) = &effective_contract {
            let contract_text = contract.render_prompt_instructions();
            if !contract_text.is_empty() {
                prompt_text.push_str("\n\n");
                prompt_text.push_str(&contract_text);
            }
        }
        let rule = policy.as_ref().and_then(|p| p.rule_for(&provider));
        let window_arg = args.get("window").and_then(Value::as_str);
        let instructions = args.get("instructions").and_then(Value::as_str).map(str::to_owned);
        let model = args
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| rule.and_then(|r| r.model.clone()));
        let isolation = match args.get("isolation").and_then(Value::as_str) {
            Some("worktree") => crate::Isolation::Worktree,
            Some("local") => crate::Isolation::Local,
            _ => rule.and_then(|r| r.isolation).unwrap_or(crate::Isolation::Local),
        };
        let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let timeout_secs = wait_timeout(args);

        if let Some((current, dispatcher)) = &self.dispatcher {
            let mut config = Vec::new();
            if let Some(model_val) = model.filter(|m| !m.trim().is_empty()) {
                let model_id = dispatcher
                    .list_providers(window_arg, Some(current))
                    .ok()
                    .and_then(|(_, ps)| {
                        ps.into_iter()
                            .find(|p| p.id == provider)
                            .and_then(|p| p.config.into_iter().find(|o| o.category.as_deref() == Some("model")))
                            .map(|o| o.id)
                    })
                    .unwrap_or_else(|| "model".to_owned());
                config.push(crate::AgentConfigChoice { id: model_id, value: model_val });
            }
            let req = crate::NewAgentTask {
                provider,
                prompt: crate::AgentPrompt { text: prompt_text, ..Default::default() },
                instructions,
                config,
                isolation,
                ..Default::default()
            };
            let (win, task) = dispatcher
                .spawn(window_arg, Some(current), Some(current), Some("ThoughtWorker"), req)
                .await
                .map_err(|e| e.message)?;
            if wait {
                let summary = dispatcher
                    .wait_for_task(&task.id, Some(&win.window), Some(current), timeout_secs, Some(cancel))
                    .await
                    .map_err(|e| e.message)?;
                let mut out = format_wait_result(summary);
                if let Some(contract) = &effective_contract
                    && let Some(raw) = out.get("reply").and_then(Value::as_str).map(str::to_owned)
                {
                    let (eff, val) = contract.validate_and_apply(&raw);
                    out["reply"] = Value::String(eff);
                    out["returnValidation"] = serde_json::to_value(val).unwrap_or(Value::Null);
                }
                return Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into()));
            }
            return Ok(serde_json::to_string_pretty(&json!({
                "window": win.window,
                "projectName": win.project_name,
                "projectRoot": win.project_root,
                "taskId": task.id,
                "provider": task.provider,
                "title": task.title,
                "status": task.status,
                "isolation": task.isolation,
            }))
            .unwrap_or_else(|_| "{}".into()));
        }

        let agents = self.require_manager()?;
        let mut config = Vec::new();
        if let Some(model_val) = model.filter(|m| !m.trim().is_empty()) {
            let model_id = agents
                .providers()
                .into_iter()
                .find(|p| p.id == provider)
                .and_then(|p| p.config.into_iter().find(|o| o.category.as_deref() == Some("model")))
                .map(|o| o.id)
                .unwrap_or_else(|| "model".to_owned());
            config.push(crate::AgentConfigChoice { id: model_id, value: model_val });
        }

        let req = crate::NewAgentTask {
            provider,
            prompt: crate::AgentPrompt { text: prompt_text, ..Default::default() },
            instructions,
            config,
            isolation,
            ..Default::default()
        };
        let task = agents.create(req).await.map_err(|e| e.to_string())?;
        if wait {
            let mut summary = self.wait_for_task(&agents, &task.id, timeout_secs, cancel).await;
            if let Some(contract) = &effective_contract
                && let Some(raw) = summary.get("reply").and_then(Value::as_str).map(str::to_owned)
            {
                let (eff, val) = contract.validate_and_apply(&raw);
                summary["reply"] = Value::String(eff);
                summary["returnValidation"] = serde_json::to_value(val).unwrap_or(Value::Null);
            }
            return Ok(serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into()));
        }
        Ok(serde_json::to_string_pretty(&json!({
            "taskId": task.id,
            "provider": task.provider,
            "title": task.title,
            "status": task.status,
            "isolation": task.isolation,
        }))
        .unwrap_or_else(|_| "{}".into()))
    }

    async fn tool_agent_dispatch(&self, args: &Value, cancel: &CancellationToken) -> Result<String, String> {
        let task_id = args.get("taskId").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        let prompt_text = args.get("prompt").and_then(Value::as_str).unwrap_or("").to_owned();
        if task_id.is_empty() || prompt_text.trim().is_empty() {
            return Err("taskId and prompt are required".into());
        }
        let window_arg = args.get("window").and_then(Value::as_str);
        let now = args.get("now").and_then(Value::as_bool).unwrap_or(false);
        let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let timeout_secs = wait_timeout(args);
        let prompt = crate::AgentPrompt { text: prompt_text, ..Default::default() };

        if let Some((current, dispatcher)) = &self.dispatcher {
            let (win, _) = dispatcher
                .dispatch(&task_id, window_arg, Some(current), Some(current), Some("ThoughtWorker"), prompt, now)
                .await
                .map_err(|e| e.message)?;
            if wait {
                let summary = dispatcher
                    .wait_for_task(&task_id, Some(&win.window), Some(current), timeout_secs, Some(cancel))
                    .await
                    .map_err(|e| e.message)?;
                return Ok(serde_json::to_string_pretty(&format_wait_result(summary)).unwrap_or_else(|_| "{}".into()));
            }
            return Ok(json!({
                "window": win.window,
                "projectName": win.project_name,
                "taskId": task_id,
                "dispatched": true,
                "now": now,
            })
            .to_string());
        }

        let agents = self.require_manager()?;
        agents.prompt(&task_id, prompt, now).await.map_err(|e| e.to_string())?;
        if wait {
            let summary = self.wait_for_task(&agents, &task_id, timeout_secs, cancel).await;
            return Ok(serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into()));
        }
        Ok(json!({ "taskId": task_id, "dispatched": true, "now": now }).to_string())
    }

    async fn tool_agent_wait(&self, args: &Value, cancel: &CancellationToken) -> Result<String, String> {
        let timeout_secs = wait_timeout(args);
        let default_window_arg = args.get("window").and_then(Value::as_str).map(str::to_owned);
        let mut targets: Vec<(String, Option<String>)> = Vec::new();
        if let Some(arr) = args.get("targets").and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item.get("taskId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    let w = item
                        .get("window")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| default_window_arg.clone());
                    targets.push((id.to_owned(), w));
                }
            }
        }
        if let Some(arr) = args.get("taskIds").and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    targets.push((id.to_owned(), default_window_arg.clone()));
                }
            }
        }
        if let Some(id) = args.get("taskId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            targets.push((id.to_owned(), default_window_arg.clone()));
        }
        if targets.is_empty() {
            return Err("provide `taskIds`, `taskId`, or `targets`".into());
        }

        if let Some((current, dispatcher)) = &self.dispatcher {
            let results: Vec<Value> = dispatcher
                .wait_for_tasks(&targets, Some(current), timeout_secs, Some(cancel))
                .await
                .into_iter()
                .map(|res| match res {
                    Ok(item) => format_wait_result(item),
                    Err((task_id, error)) => json!({ "taskId": task_id, "completed": false, "error": error }),
                })
                .collect();
            return Ok(serde_json::to_string_pretty(&json!({ "results": results })).unwrap_or_else(|_| "{}".into()));
        }

        let agents = self.require_manager()?;
        let mut results = Vec::with_capacity(targets.len());
        for (task_id, _) in targets {
            results.push(self.wait_for_task(&agents, &task_id, timeout_secs, cancel).await);
        }
        Ok(serde_json::to_string_pretty(&json!({ "results": results })).unwrap_or_else(|_| "{}".into()))
    }

    fn tool_agent_stop(&self, args: &Value) -> Result<String, String> {
        let task_id = args.get("taskId").and_then(Value::as_str).unwrap_or("").trim();
        if task_id.is_empty() {
            return Err("taskId is required".into());
        }
        let window_arg = args.get("window").and_then(Value::as_str);
        let archive = args.get("archive").and_then(Value::as_bool).unwrap_or(false);

        if let Some((current, dispatcher)) = &self.dispatcher {
            let (win, _) = dispatcher
                .stop(task_id, window_arg, Some(current), Some(current), archive)
                .map_err(|e| e.message)?;
            return Ok(json!({
                "window": win.window,
                "projectName": win.project_name,
                "taskId": task_id,
                "stopped": true,
                "archived": archive,
            })
            .to_string());
        }

        let agents = self.require_manager()?;
        agents.cancel(task_id, None).map_err(|e| e.to_string())?;
        if archive {
            agents.archive(task_id).map_err(|e| e.to_string())?;
        }
        Ok(json!({ "taskId": task_id, "stopped": true, "archived": archive }).to_string())
    }

    fn tool_agent_read_output(&self, args: &Value) -> Result<String, String> {
        let task_id = args.get("taskId").and_then(Value::as_str).unwrap_or("").trim();
        if task_id.is_empty() {
            return Err("taskId is required".into());
        }
        let window_arg = args.get("window").and_then(Value::as_str);
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(12).clamp(1, 40) as usize;

        if let Some((current, dispatcher)) = &self.dispatcher {
            let (win, task, total, entries) =
                dispatcher.read_output(task_id, window_arg, Some(current), limit).map_err(|e| e.message)?;
            let recent: Vec<Value> = entries.iter().map(format_agent_entry).collect();
            return Ok(serde_json::to_string_pretty(&json!({
                "window": win.window,
                "projectName": win.project_name,
                "projectRoot": win.project_root,
                "taskId": task.id,
                "provider": task.provider,
                "title": task.title,
                "status": task.status,
                "error": task.error,
                "totalEntries": total,
                "entries": recent,
            }))
            .unwrap_or_else(|_| "{}".into()));
        }

        let agents = self.require_manager()?;
        let task = agents
            .list_tasks()
            .into_iter()
            .find(|t| t.id == task_id)
            .ok_or_else(|| format!("agent task `{task_id}` not found"))?;
        let entries = agents.entries(task_id, None).map_err(|e| e.to_string())?;
        let total = entries.len();
        let start = total.saturating_sub(limit);
        let recent: Vec<Value> = entries[start..].iter().map(format_agent_entry).collect();
        Ok(serde_json::to_string_pretty(&json!({
            "taskId": task.id,
            "provider": task.provider,
            "title": task.title,
            "status": task.status,
            "error": task.error,
            "totalEntries": total,
            "entries": recent,
        }))
        .unwrap_or_else(|_| "{}".into()))
    }

    async fn tool_agent_relay_message(&self, args: &Value, cancel: &CancellationToken) -> Result<String, String> {
        let to_task_id = args.get("toTaskId").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        let message = args.get("message").and_then(Value::as_str).unwrap_or("").to_owned();
        if to_task_id.is_empty() || message.trim().is_empty() {
            return Err("toTaskId and message are required".into());
        }
        let to_window = args
            .get("toWindow")
            .or_else(|| args.get("window"))
            .and_then(Value::as_str);
        let from_task_id = args.get("fromTaskId").and_then(Value::as_str);
        let from_window = args.get("fromWindow").and_then(Value::as_str);
        let from_name = args.get("fromName").and_then(Value::as_str).filter(|s| !s.trim().is_empty());
        let now = args.get("now").and_then(Value::as_bool).unwrap_or(false);
        let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let timeout_secs = wait_timeout(args);

        if let Some((current, dispatcher)) = &self.dispatcher {
            let (win, _, entry) = dispatcher
                .relay(
                    &to_task_id,
                    to_window,
                    from_task_id,
                    from_window,
                    from_name,
                    Some(current),
                    &message,
                    now,
                )
                .await
                .map_err(|e| e.message)?;
            if wait {
                let summary = dispatcher
                    .wait_for_task(&to_task_id, Some(&win.window), Some(current), timeout_secs, Some(cancel))
                    .await
                    .map_err(|e| e.message)?;
                return Ok(serde_json::to_string_pretty(&format_wait_result(summary)).unwrap_or_else(|_| "{}".into()));
            }
            return Ok(json!({
                "window": win.window,
                "projectName": win.project_name,
                "toTaskId": to_task_id,
                "fromLabel": entry.from_label,
                "relayed": true,
            })
            .to_string());
        }

        let agents = self.require_manager()?;
        let sender = from_name.unwrap_or("ThoughtWorker");
        let text = format!("[Message from {sender}]\n{message}");
        let prompt = crate::AgentPrompt { text, ..Default::default() };
        agents.prompt(&to_task_id, prompt, now).await.map_err(|e| e.to_string())?;
        if wait {
            let summary = self.wait_for_task(&agents, &to_task_id, timeout_secs, cancel).await;
            return Ok(serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into()));
        }
        Ok(json!({ "toTaskId": to_task_id, "relayed": true }).to_string())
    }

    fn require_dispatcher(&self) -> Result<(String, Arc<crate::AgentDispatcher>), String> {
        self.dispatcher
            .clone()
            .ok_or_else(|| "Workflow graph engine requires the cross-window AgentDispatcher.".to_owned())
    }

    fn tool_workflow_plan_graph(&self, args: &Value) -> Result<String, String> {
        let (current, dispatcher) = self.require_dispatcher()?;
        let spec: crate::WorkflowPlanSpec =
            serde_json::from_value(args.clone()).map_err(|e| format!("invalid workflow plan spec: {e}"))?;
        let policy = self.dispatch_policy();
        let graph = dispatcher
            .workflows()
            .plan(&dispatcher, spec, self.owner_task_id.clone(), Some(current), policy.as_ref())
            .map_err(|e| e.message)?;
        Ok(serde_json::to_string_pretty(&json!({
            "graphId": graph.id,
            "title": graph.title,
            "status": graph.status,
            "requireApproval": graph.require_approval,
            "nodeCount": graph.nodes.len(),
            "edgeCount": graph.edges.len(),
            "graph": graph,
        }))
        .unwrap_or_else(|_| "{}".into()))
    }

    async fn tool_workflow_execute_graph(&self, args: &Value, cancel: &CancellationToken) -> Result<String, String> {
        let (_, dispatcher) = self.require_dispatcher()?;
        let graph_id = args.get("graphId").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        if graph_id.is_empty() {
            return Err("graphId is required".into());
        }
        let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let timeout_secs = wait_timeout(args);
        let started = dispatcher
            .workflows()
            .start_execution(dispatcher.clone(), &graph_id, false)
            .map_err(|e| e.message)?;
        if wait {
            let settled = dispatcher
                .workflows()
                .wait_until_settled(&graph_id, timeout_secs, Some(cancel))
                .await
                .map_err(|e| e.message)?;
            return Ok(serde_json::to_string_pretty(&json!({
                "graphId": settled.id,
                "status": settled.status,
                "feedbackSummary": settled.feedback_summary(),
                "nodes": settled.nodes.iter().map(|n| json!({
                    "id": n.id,
                    "title": n.title,
                    "status": n.status,
                    "provider": n.provider,
                    "taskId": n.task_id,
                    "output": n.output,
                    "returnValidation": n.return_validation,
                    "error": n.error,
                    "feedbackCount": n.feedback.len(),
                })).collect::<Vec<_>>(),
            }))
            .unwrap_or_else(|_| "{}".into()));
        }
        Ok(serde_json::to_string_pretty(&json!({
            "graphId": started.id,
            "status": started.status,
            "started": true,
        }))
        .unwrap_or_else(|_| "{}".into()))
    }

    fn tool_workflow_get_graph(&self, args: &Value) -> Result<String, String> {
        let (_, dispatcher) = self.require_dispatcher()?;
        if let Some(gid) = args.get("graphId").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            let graph = dispatcher
                .workflows()
                .get(gid.trim())
                .ok_or_else(|| format!("workflow graph `{gid}` not found"))?;
            return Ok(serde_json::to_string_pretty(&json!({
                "graph": graph,
                "feedbackSummary": graph.feedback_summary(),
            }))
            .unwrap_or_else(|_| "{}".into()));
        }
        let graphs = dispatcher.workflows().list(self.owner_task_id.as_deref());
        Ok(serde_json::to_string_pretty(&json!({ "graphs": graphs })).unwrap_or_else(|_| "{}".into()))
    }

    fn tool_workflow_node_feedback(&self, args: &Value) -> Result<String, String> {
        let (_, dispatcher) = self.require_dispatcher()?;
        let graph_id = args.get("graphId").and_then(Value::as_str).unwrap_or("").trim();
        let node_id = args.get("nodeId").and_then(Value::as_str).unwrap_or("").trim();
        if graph_id.is_empty() || node_id.is_empty() {
            return Err("graphId and nodeId are required".into());
        }
        let kind: crate::FeedbackKind = args
            .get("kind")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or(crate::FeedbackKind::Comment);
        let message = args.get("message").and_then(Value::as_str).unwrap_or("").to_owned();
        let author = args.get("author").and_then(Value::as_str).unwrap_or("ThoughtWorker");
        let rerun = args.get("rerun").and_then(Value::as_bool).unwrap_or(false);
        let graph = dispatcher
            .workflows()
            .submit_feedback(
                dispatcher.clone(),
                graph_id,
                node_id,
                crate::FeedbackSource::Orchestrator,
                author,
                kind,
                message,
                rerun,
            )
            .map_err(|e| e.message)?;
        Ok(serde_json::to_string_pretty(&json!({
            "graphId": graph.id,
            "status": graph.status,
            "feedbackSummary": graph.feedback_summary(),
        }))
        .unwrap_or_else(|_| "{}".into()))
    }

    fn tool_workflow_control_graph(&self, args: &Value) -> Result<String, String> {
        let (_, dispatcher) = self.require_dispatcher()?;
        let graph_id = args.get("graphId").and_then(Value::as_str).unwrap_or("").trim();
        let action: crate::WorkflowControlAction = args
            .get("action")
            .cloned()
            .ok_or_else(|| "action is required".to_owned())
            .and_then(|v| serde_json::from_value(v).map_err(|e| format!("invalid action: {e}")))?;
        let graph = dispatcher
            .workflows()
            .control(dispatcher.clone(), graph_id, action)
            .map_err(|e| e.message)?;
        Ok(serde_json::to_string_pretty(&json!({
            "graphId": graph.id,
            "status": graph.status,
        }))
        .unwrap_or_else(|_| "{}".into()))
    }
}

fn format_provider_info_with_policy(
    p: crate::AgentProvider,
    policy: Option<&crate::ThoughtDispatchPolicy>,
) -> Value {
    let models: Vec<Value> = p
        .config
        .iter()
        .find(|o| o.category.as_deref() == Some("model"))
        .map(|o| o.values.iter().map(|v| json!({ "value": v.value, "name": v.name })).collect())
        .unwrap_or_default();
    let dispatchable = policy
        .map(|pol| pol.is_provider_allowed(&p.id))
        .unwrap_or(p.id != crate::thought_agent::PROVIDER_ID);
    let rule = policy.and_then(|pol| pol.rule_for(&p.id));
    let contract = policy.and_then(|pol| pol.effective_contract(Some(&p.id), None));
    json!({
        "id": p.id,
        "name": p.name,
        "driver": p.driver,
        "installed": p.installed,
        "dispatchable": dispatchable,
        "defaultModel": rule.and_then(|r| r.model.as_deref()),
        "roleHint": rule.and_then(|r| r.role_hint.as_deref()),
        "returnContract": contract,
        "models": models,
    })
}

/// Tool-call wait limit: absent or `0` means wait until finished or the user cancels the turn.
fn wait_timeout(args: &Value) -> Option<u64> {
    args.get("timeoutSecs").and_then(Value::as_u64).filter(|s| *s > 0)
}

async fn sleep_or_cancel(duration: Duration, cancel: &CancellationToken) {
    tokio::select! {
        _ = cancel.cancelled() => {}
        _ = tokio::time::sleep(duration) => {}
    }
}

fn local_task_snapshot(agents: &crate::AgentManager, task_id: &str) -> (bool, Value) {
    let task = agents.list_tasks().into_iter().find(|t| t.id == task_id);
    let busy = task.as_ref().is_some_and(|t| crate::status_is_busy(t.status));
    let entries = agents.entries(task_id, None).unwrap_or_default();
    let start = entries.len().saturating_sub(12);
    let recent: Vec<Value> = entries[start..].iter().map(format_agent_entry).collect();
    let last_reply = entries.iter().rev().find_map(|e| match e {
        crate::AgentEntry::Agent { text, .. } if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    });
    let snapshot = json!({
        "taskId": task_id,
        "provider": task.as_ref().map(|t| t.provider.clone()),
        "title": task.as_ref().map(|t| t.title.clone()),
        "status": task.as_ref().map(|t| t.status),
        "error": task.as_ref().and_then(|t| t.error.clone()),
        "completed": !busy,
        "reply": last_reply,
        "entries": recent,
    });
    (busy, snapshot)
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn format_elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 { format!("{secs}s") } else if secs < 3_600 { format!("{}m{:02}s", secs / 60, secs % 60) } else {
        format!("{}h{:02}m", secs / 3_600, (secs % 3_600) / 60)
    }
}

fn format_wait_result(res: crate::WaitTaskResult) -> Value {
    let recent: Vec<Value> = res.entries.iter().map(format_agent_entry).collect();
    json!({
        "window": res.window,
        "projectName": res.project_name,
        "projectRoot": res.project_root,
        "taskId": res.task_id,
        "provider": res.provider,
        "title": res.title,
        "status": res.status,
        "error": res.error,
        "completed": res.completed,
        "reply": res.reply,
        "entries": recent,
    })
}

fn format_agent_entry(entry: &crate::AgentEntry) -> Value {
    match entry {
        crate::AgentEntry::User { text, steered, .. } => json!({
            "type": "user",
            "steered": steered,
            "text": truncate_chars(text, 2_000),
        }),
        crate::AgentEntry::Agent { text, .. } => json!({
            "type": "agent",
            "text": truncate_chars(text, 4_000),
        }),
        crate::AgentEntry::Thought { text, .. } => json!({
            "type": "thought",
            "text": truncate_chars(text, 500),
        }),
        crate::AgentEntry::Tool { title, kind, status, .. } => json!({
            "type": "tool",
            "title": title,
            "kind": kind,
            "status": status,
        }),
        crate::AgentEntry::Error { message } => json!({
            "type": "error",
            "message": truncate_chars(message, 1_000),
        }),
        other => json!({
            "type": format!("{other:?}").split([' ', '{', '(']).next().unwrap_or("other"),
        }),
    }
}

fn initialize_response() -> Value {
    json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "ThoughtWorker", "title": "ThoughtWorker (ThoughtEngine)" },
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": { "image": true, "embeddedContext": true },
            "mcpCapabilities": { "stdio": false, "http": false, "sse": false },
            "sessionCapabilities": { "systemPrompt": {} }
        }
    })
}

impl Shim for IndependentShim {
    fn attach(&self, client: Peer) {
        let _ = self.client.set(client);
    }
}

impl Handler for IndependentShim {
    fn on_request(&self, method: &str, params: Value) -> RpcResult {
        self.runtime.block_on(async move {
            match method {
                "initialize" => Ok(initialize_response()),
                "session/new" | "session/load" => {
                    let default_model = self.refresh_models().await;
                    let session_id = params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    let instructions = crate::native::instructions(&params).map_err(err_invalid)?;
                    let disabled_skills = crate::parse_disabled_list(&self.env, crate::AGENT_DISABLED_SKILLS_ENV);
                    let skills = crate::skills::prompt_skills_from_params_or_disk(
                        &params,
                        &self.cwd,
                        dirs::home_dir().as_deref(),
                        &disabled_skills,
                    );
                    let skill_commands = crate::skills::available_commands_from_prompt_skills(&skills);
                    {
                        let mut sessions = self.sessions.lock();
                        let entry = sessions.entry(session_id.clone()).or_insert_with(|| SessionState {
                            allow_all: false,
                            model: default_model,
                            instructions: instructions.clone(),
                            skills: skills.clone(),
                            messages: Vec::new(),
                            cancel: None,
                            pending: Vec::new(),
                        });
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
            && let Some(cancel) = self.sessions.lock().get(sid).and_then(|s| s.cancel.clone())
        {
            cancel.cancel();
        }
    }
}

#[derive(Default)]
struct AccumulatedToolCall {
    id: String,
    name: String,
    arguments: String,
}

struct StreamedTurn {
    content: String,
    tool_calls: Vec<AccumulatedToolCall>,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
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

fn allow_all_option(enabled: bool) -> Value {
    json!({
        "id": ALLOW_ALL_ID,
        "name": "Always Allow",
        "description": "Automatically approve write_file and run_command tool calls",
        "category": "permissions",
        "type": "select",
        "currentValue": if enabled { "on" } else { "off" },
        "defaultValue": "off",
        "options": [
            { "value": "off", "name": "Ask before running", "description": "Prompt before writing files or running commands" },
            { "value": "on", "name": "Always Allow", "description": "Auto-approve tool calls in this session" }
        ]
    })
}

fn build_system_prompt(
    cwd: &Path,
    ext: &ExternalConfig,
    memory: &MemoryStore,
    task_instructions: Option<&str>,
    windows_section: Option<&str>,
    skills: &[crate::skills::PromptSkill],
    user_prompt: &str,
) -> String {
    let mut out = String::from(crate::thought_agent::SYSTEM_PROMPT);
    #[cfg(target_os = "macos")]
    {
        out.push_str("\n\n");
        out.push_str(crate::macos_ui::MCP_INSTRUCTIONS_SUFFIX.trim());
    }
    out.push_str(&format!("\n\nWorkspace directory: `{}`", cwd.display()));
    if let Some(section) = windows_section {
        out.push_str(section);
    }
    out.push_str(&ext.render_prompt_sections());
    if let Some(skills_section) = crate::skills::render_prompt_skills_section(skills, user_prompt) {
        out.push_str(&skills_section);
    }
    if let Some(mem) = memory.recall_prompt_section(user_prompt) {
        out.push_str(&mem);
    }
    if let Some(extra) = task_instructions.filter(|s| !s.trim().is_empty())
        && !extra.contains("ThoughtWorker**, the central planning")
        && !extra.contains("Thought Agent**, the central planning")
    {
        out.push_str("\n\n");
        out.push_str(extra.trim());
    }
    out
}

struct PromptInput {
    text: String,
    /// `data:<mime>;base64,<data>` URLs of attached images, in prompt order.
    image_urls: Vec<String>,
}

fn extract_prompt(params: &Value, cwd: &Path) -> Result<PromptInput, (i64, String)> {
    let blocks = params
        .get("prompt")
        .and_then(Value::as_array)
        .ok_or_else(|| err_invalid("missing prompt array"))?;
    let mut parts = Vec::new();
    let mut image_urls = Vec::new();
    for b in blocks {
        if let Some(image) = crate::images::from_content(b) {
            image_urls.push(format!("data:{};base64,{}", image.media_type(), image.data));
            continue;
        }
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    parts.push(t.to_owned());
                }
            }
            Some("resource") => {
                if let Some(res) = b.get("resource")
                    && let Some(content) = res.get("text").and_then(Value::as_str)
                {
                    let uri = res.get("uri").and_then(Value::as_str).unwrap_or("attachment");
                    let path = uri.strip_prefix("file://").unwrap_or(uri);
                    parts.push(format!(
                        "<attached_file path=\"{path}\">\n{}\n</attached_file>",
                        truncate_chars(content, 8_000)
                    ));
                }
            }
            Some("resource_link") => {
                if let Some(uri) = b.get("uri").and_then(Value::as_str) {
                    let path = uri.strip_prefix("file://").unwrap_or(uri);
                    if let Ok(resolved) = resolve_workspace_path(cwd, path)
                        && let Ok(content) = std::fs::read_to_string(&resolved)
                    {
                        parts.push(format!(
                            "<attached_file path=\"{path}\">\n{}\n</attached_file>",
                            truncate_chars(&content, 8_000)
                        ));
                    } else {
                        parts.push(format!("@file:{path}"));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(PromptInput { text: parts.join("\n"), image_urls })
}

/// An OpenAI chat user message: plain string content, or multimodal parts when images are attached.
fn user_message(text: &str, image_urls: &[String]) -> Value {
    if image_urls.is_empty() {
        return json!({ "role": "user", "content": text });
    }
    let mut parts = Vec::with_capacity(image_urls.len() + 1);
    let label = if text.trim().is_empty() { "Please inspect the attached image(s)." } else { text };
    parts.push(json!({ "type": "text", "text": label }));
    parts.extend(image_urls.iter().map(|url| json!({ "type": "image_url", "image_url": { "url": url } })));
    json!({ "role": "user", "content": parts })
}

/// The text of a message's `content`, whether a string or an array of parts; images become `[image]`.
fn message_text(msg: &Value) -> String {
    match msg.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| match p.get("type").and_then(Value::as_str) {
                Some("text") => p.get("text").and_then(Value::as_str).map(str::to_owned),
                Some("image_url") => Some("[image]".to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Base64 images are only sent with the turn that attached them: older image parts become a
/// `[image omitted]` text part so they don't eat CONTEXT_BUDGET_CHARS or get re-uploaded every turn.
fn strip_old_images(messages: &mut [Value]) {
    for msg in messages {
        let Some(parts) = msg.get_mut("content").and_then(Value::as_array_mut) else { continue };
        for part in parts.iter_mut() {
            if part.get("type").and_then(Value::as_str) == Some("image_url") {
                *part = json!({ "type": "text", "text": "[image omitted]" });
            }
        }
    }
}

/// Characters a message counts against the context budget; an image part counts as a flat
/// `IMAGE_BUDGET_CHARS` instead of its base64 length.
fn message_chars(msg: &Value) -> usize {
    match msg.get("content").and_then(Value::as_array) {
        Some(parts) if parts.iter().any(|p| p.get("type").and_then(Value::as_str) == Some("image_url")) => {
            let mut m = msg.clone();
            let mut images = 0;
            if let Some(parts) = m.get_mut("content").and_then(Value::as_array_mut) {
                parts.retain(|p| {
                    let is_image = p.get("type").and_then(Value::as_str) == Some("image_url");
                    images += usize::from(is_image);
                    !is_image
                });
            }
            m.to_string().len() + images * IMAGE_BUDGET_CHARS
        }
        _ => msg.to_string().len(),
    }
}

/// Compacts older turns into a single summary message when total context exceeds `budget_chars`.
pub(crate) fn compact_messages(messages: &mut Vec<Value>, budget_chars: usize) {
    let total: usize = messages.iter().map(message_chars).sum();
    if total <= budget_chars || messages.len() <= KEEP_RECENT_MESSAGES + 1 {
        return;
    }
    let split = messages.len().saturating_sub(KEEP_RECENT_MESSAGES);
    let mut summary = String::from("<compacted_session_context>\n");
    for msg in &messages[..split] {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("unknown");
        let text = message_text(msg);
        if !text.trim().is_empty() {
            summary.push_str(&format!("[{role}]: {}\n", truncate_chars(text.trim(), 300)));
        }
    }
    summary.push_str("</compacted_session_context>");
    let tail = messages.split_off(split);
    messages.clear();
    messages.push(json!({ "role": "user", "content": summary }));
    messages.extend(tail);
}

fn filter_tools_schema(mut tools: Value, disabled: &std::collections::BTreeSet<String>) -> Value {
    if disabled.is_empty() {
        return tools;
    }
    if let Some(arr) = tools.as_array_mut() {
        arr.retain(|entry| {
            let name = entry.pointer("/function/name").and_then(Value::as_str).unwrap_or("");
            !disabled.contains(name)
        });
    }
    tools
}

/// Returns the live `(name, description)` list of built-in function tools exposed by `ThoughtAgent`.
pub fn builtin_tool_definitions() -> Vec<(String, String)> {
    builtin_tools_schema()
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.pointer("/function/name").and_then(Value::as_str)?.trim();
            if name.is_empty() {
                return None;
            }
            let desc = entry
                .pointer("/function/description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            Some((name.to_owned(), desc))
        })
        .collect()
}

fn builtin_tools_schema() -> Value {
    let mut tools = json!([
        {
            "type": "function",
            "function": {
                "name": "memory_list",
                "description": "List shared cross-window memories stored in ThoughtWorks DuckDB with key, content, tags, project, origin (`manual` or `auto`), and author.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "allProjects": { "type": "boolean", "description": "Include memories across all projects/windows (default true)" },
                        "project": { "type": "string", "description": "Optional project name, root path, `current`, or `global`" },
                        "tag": { "type": "string" },
                        "author": { "type": "string" },
                        "origin": { "type": "string", "enum": ["manual", "auto"] },
                        "limit": { "type": "integer" }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "memory_save",
                "description": "Persist reusable, transferable technical knowledge (framework/library integration recipes like FastAPI + SQLAlchemy session management, durable workflows, or generalizable pitfalls—NOT ephemeral already-fixed bug changelogs) into ThoughtWorks cross-window DuckDB shared memory. Prefer scope=`global` for cross-project stack knowledge.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string", "description": "Short unique snake_case memory key without `qa_` prefix (e.g. `fastapi_sqlalchemy_session_management`)" },
                        "content": { "type": "string", "description": "Reusable Q&A or concise technical recipe to store" },
                        "tags": { "type": "array", "items": { "type": "string" } },
                        "tier": { "type": "string", "enum": ["l1", "l2", "l3"], "description": "Memory abstraction tier (default `l1`)" },
                        "generalizability": { "type": "string", "description": "Concise applicability boundary stating which stack/context this applies to" },
                        "previousKey": { "type": "string", "description": "Optional previous key when renaming" },
                        "scope": { "type": "string", "enum": ["global", "project"], "description": "`global` (recommended for reusable framework/library knowledge) or `project` (current workspace only)" },
                        "project": { "type": "string", "description": "Optional target project root path or `global`" },
                        "author": { "type": "string", "description": "Agent or user recording this memory (defaults to `thought-agent`)" },
                        "origin": { "type": "string", "enum": ["auto", "manual"], "description": "`auto` (default) or `manual`" }
                    },
                    "required": ["key", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "memory_search",
                "description": "Search ThoughtWorks cross-window DuckDB shared memory by keywords and optional project/tag/author/origin filters.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "allProjects": { "type": "boolean", "description": "Search across all projects/windows (default true)" },
                        "project": { "type": "string", "description": "Optional project name, root path, `current`, or `global`" },
                        "tag": { "type": "string" },
                        "author": { "type": "string" },
                        "origin": { "type": "string", "enum": ["manual", "auto"] },
                        "limit": { "type": "integer" }
                    },
                    "required": ["query"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "memory_delete",
                "description": "Delete an outdated memory entry by key (and optional projectKey or `global`).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string" },
                        "projectKey": { "type": "string", "description": "Optional projectKey or `global` (defaults to current project)" }
                    },
                    "required": ["key"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "wiki_search",
                "description": "Search ThoughtWorks LLM Wiki knowledge base (full-text and semantic matches) across project or global space.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "q": { "type": "string", "description": "Search query" },
                        "space": { "type": "string", "enum": ["project", "global"], "description": "`project` (default) or `global`" },
                        "limit": { "type": "integer" }
                    },
                    "required": ["q"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "wiki_read",
                "description": "Read a specific LLM Wiki page by id, title, slug, or alias.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "page": { "type": "string", "description": "Page id, title, slug, or alias" },
                        "space": { "type": "string", "enum": ["project", "global"] }
                    },
                    "required": ["page"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "wiki_index",
                "description": "List LLM Wiki pages with their kind and one-line summary.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "space": { "type": "string", "enum": ["project", "global"] }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a text file inside the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "list_dir",
                "description": "List files and folders inside a workspace directory.",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Write or update a file inside the workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "run_command",
                "description": "Execute a shell command in the workspace directory.",
                "parameters": {
                    "type": "object",
                    "properties": { "command": { "type": "string" } },
                    "required": ["command"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_list_windows",
                "description": "List all open ThoughtWorks IDE windows registered in the cross-window AgentDispatcher (window label, project name, root path, trust status, and active/busy task counts).",
                "parameters": { "type": "object", "properties": {} }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_list_providers",
                "description": "List all configured coding agents in a window (e.g. antigravity, claude, codex, cursor, kiro, nova) with their id, name, installed status, and available models.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string", "description": "Optional target window label, project name, or project root path (defaults to current window)" }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_list_tasks",
                "description": "List agent tasks across all open windows (default) or within a specific window, including each task's window, projectName, id, provider, title, status, and error.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string", "description": "Optional window label, project name, project root path, or 'all'" },
                        "allWindows": { "type": "boolean", "description": "When true (default if `window` is omitted), list tasks across every open window" },
                        "provider": { "type": "string" },
                        "status": { "type": "string" },
                        "includeArchived": { "type": "boolean" }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_spawn",
                "description": "Start a new worker agent task in the current window or another open trusted window (`window`). When wait=true (default), waits for the turn to complete and returns the agent's reply directly.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string", "description": "Optional target window label, project name, or project root path (defaults to current window)" },
                        "provider": { "type": "string", "description": "Provider id from agent_list_providers" },
                        "prompt": { "type": "string", "description": "Initial prompt/instruction for the agent" },
                        "instructions": { "type": "string" },
                        "model": { "type": "string" },
                        "isolation": { "type": "string", "enum": ["local", "worktree"] },
                        "wait": { "type": "boolean", "description": "Wait for the agent's reply before returning (default true)" },
                        "timeoutSecs": { "type": "integer", "description": "Optional max seconds to wait when wait=true. Omit or 0 = wait until finished (no limit; only user cancel stops it)" }
                    },
                    "required": ["provider", "prompt"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_dispatch",
                "description": "Send a follow-up prompt to an existing agent task (`taskId`) in the current window or any other open window (auto-resolved by taskId if `window` is omitted). When wait=true (default), waits for its reply.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string", "description": "Optional target window label, project name, or project root path" },
                        "taskId": { "type": "string" },
                        "prompt": { "type": "string" },
                        "now": { "type": "boolean" },
                        "wait": { "type": "boolean" },
                        "timeoutSecs": { "type": "integer" }
                    },
                    "required": ["taskId", "prompt"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_wait",
                "description": "Wait concurrently for one or more agent tasks across any open windows to finish their active turns and return their statuses and replies.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "taskIds": { "type": "array", "items": { "type": "string" }, "description": "Task IDs to wait for (auto-resolved across open windows)" },
                        "targets": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "taskId": { "type": "string" },
                                    "window": { "type": "string" }
                                },
                                "required": ["taskId"]
                            },
                            "description": "Explicit list of { taskId, window? } targets to wait for"
                        },
                        "taskId": { "type": "string", "description": "Single task ID shorthand" },
                        "window": { "type": "string", "description": "Optional default window hint" },
                        "timeoutSecs": { "type": "integer", "description": "Optional max seconds to wait. Omit or 0 = wait until all finish (no limit; only user cancel stops it)" }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_stop",
                "description": "Cancel a running agent task (`taskId`) in any open window, optionally archiving it.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string", "description": "Optional target window label, project name, or project root path" },
                        "taskId": { "type": "string" },
                        "archive": { "type": "boolean" }
                    },
                    "required": ["taskId"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_read_output",
                "description": "Read the status and recent conversation entries/replies of an agent task in any open window.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string", "description": "Optional target window label, project name, or project root path" },
                        "taskId": { "type": "string" },
                        "limit": { "type": "integer" }
                    },
                    "required": ["taskId"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "agent_relay_message",
                "description": "Relay a message from one agent to another agent task (`toTaskId`), supporting cross-window handoffs across open IDE windows.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "toTaskId": { "type": "string" },
                        "toWindow": { "type": "string", "description": "Optional target window label, project name, or project root path" },
                        "fromTaskId": { "type": "string", "description": "Optional source agent task ID" },
                        "fromWindow": { "type": "string", "description": "Optional source window label, project name, or project root path" },
                        "message": { "type": "string" },
                        "fromName": { "type": "string" },
                        "now": { "type": "boolean" },
                        "wait": { "type": "boolean" },
                        "timeoutSecs": { "type": "integer" }
                    },
                    "required": ["toTaskId", "message"]
                }
            }
        }
    ]);
    if let Some(arr) = tools.as_array_mut() {
        arr.push(json!({
            "type": "function",
            "function": {
                "name": "workflow_plan_graph",
                "description": "Plan and validate a formal execution dataflow graph with nodes, directed dataflow edges, explicit wait conditions (`all`, `any`, `quorum`, `allSettled`, `feedbackApproved`), and return contracts. Enforces ThoughtWorker's Dispatchable Agents policy and streams the planned graph live to the UI.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "Short graph title" },
                        "goal": { "type": "string", "description": "Overall objective of this execution graph" },
                        "requireApproval": { "type": "boolean", "description": "Optional override: wait for user approval before executing" },
                        "nodes": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "title": { "type": "string" },
                                    "description": { "type": "string" },
                                    "kind": { "type": "string", "enum": ["agent", "synthesize", "feedbackGate", "condition"] },
                                    "provider": { "type": "string", "description": "Allowed dispatchable agent provider id (required when kind=`agent`)" },
                                    "window": { "type": "string" },
                                    "model": { "type": "string" },
                                    "isolation": { "type": "string", "enum": ["local", "worktree"] },
                                    "prompt": { "type": "string", "description": "Node prompt supporting {{inputs.<dataKey>}}, {{nodes.<id>.output}}, and {{feedback}}" },
                                    "waitCondition": { "type": "object", "description": "{\"type\":\"all\"|\"any\"|\"allSettled\"|\"feedbackApproved\"} or {\"type\":\"quorum\",\"count\":2}" },
                                    "returnContract": { "type": "object", "description": "Optional return contract override: {format, requiredFields, schema, maxChars, instructions, strict}" },
                                    "maxRetries": { "type": "integer" },
                                    "timeoutSecs": { "type": "integer" }
                                },
                                "required": ["id", "title"]
                            }
                        },
                        "edges": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": { "type": "string" },
                                    "from": { "type": "string" },
                                    "to": { "type": "string" },
                                    "label": { "type": "string" },
                                    "dataKey": { "type": "string" },
                                    "extractField": { "type": "string", "description": "Optional JSON dot-path extracted from source output" },
                                    "condition": { "type": "object", "description": "{\"type\":\"onSuccess\"|\"onFailure\"|\"always\"|\"onFeedbackApproved\"|\"onFeedbackRejected\"} or {\"type\":\"fieldEquals\",\"field\":\"...\",\"value\":\"...\"}" },
                                    "isFeedbackEdge": { "type": "boolean", "description": "True for bounded rework loops back to an upstream node" }
                                },
                                "required": ["from", "to"]
                            }
                        }
                    },
                    "required": ["title", "nodes"]
                }
            }
        }));
        arr.push(json!({
            "type": "function",
            "function": {
                "name": "workflow_execute_graph",
                "description": "Execute a planned workflow graph strictly via the underlying graph state machine. Parallelizes ready branches, enforces wait conditions and return contracts, streams live status updates, and collects node feedback.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "graphId": { "type": "string" },
                        "wait": { "type": "boolean", "description": "Wait until the graph settles (default true)" },
                        "timeoutSecs": { "type": "integer", "description": "Optional wait timeout in seconds (0 = unlimited)" }
                    },
                    "required": ["graphId"]
                }
            }
        }));
        arr.push(json!({
            "type": "function",
            "function": {
                "name": "workflow_get_graph",
                "description": "Inspect live state, node outputs, return validations, edge transfers, and collected node feedback for a workflow graph (or list all graphs for this session).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "graphId": { "type": "string" }
                    }
                }
            }
        }));
        arr.push(json!({
            "type": "function",
            "function": {
                "name": "workflow_node_feedback",
                "description": "Submit structured feedback (`approve`, `requestRevision`, `reject`, `comment`, `warning`) on a workflow node to unblock feedback gates, annotate downstream nodes, or trigger rework.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "graphId": { "type": "string" },
                        "nodeId": { "type": "string" },
                        "kind": { "type": "string", "enum": ["approve", "requestRevision", "reject", "comment", "warning"] },
                        "message": { "type": "string" },
                        "author": { "type": "string" },
                        "rerun": { "type": "boolean", "description": "Re-run this node and its downstream subgraph with the feedback attached" }
                    },
                    "required": ["graphId", "nodeId", "kind", "message"]
                }
            }
        }));
        arr.push(json!({
            "type": "function",
            "function": {
                "name": "workflow_control_graph",
                "description": "Control an execution graph (`pause`, `resume`, `cancel`).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "graphId": { "type": "string" },
                        "action": { "type": "string", "enum": ["pause", "resume", "cancel"] }
                    },
                    "required": ["graphId", "action"]
                }
            }
        }));
    }
    #[cfg(target_os = "macos")]
    if let Some(arr) = tools.as_array_mut() {
        arr.push(json!({
            "type": "function",
            "function": {
                "name": "macos_ui_inspect",
                "description": "PREFERRED macOS-only read-only tool to quickly inspect local desktop apps and UI components via osascript (System Events / Accessibility). Use this FIRST for local macOS UI inspection instead of shell osascript.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "mode": { "type": "string", "enum": ["tree", "apps", "windows", "menus", "focused"] },
                        "app": { "type": "string" },
                        "windowIndex": { "type": "integer" },
                        "windowTitle": { "type": "string" },
                        "maxDepth": { "type": "integer" },
                        "maxNodes": { "type": "integer" },
                        "role": { "type": "string" },
                        "query": { "type": "string" },
                        "interactiveOnly": { "type": "boolean" },
                        "timeoutMs": { "type": "integer" }
                    }
                }
            }
        }));
        arr.push(json!({
            "type": "function",
            "function": {
                "name": "macos_ui_control",
                "description": "PREFERRED macOS-only tool to control local desktop apps and UI components via osascript (System Events / Accessibility). Strictly scoped to activate, click, set_value, focus, menu_click, keystroke, perform_action.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["activate", "click", "set_value", "focus", "menu_click", "keystroke", "perform_action"] },
                        "app": { "type": "string" },
                        "windowIndex": { "type": "integer" },
                        "windowTitle": { "type": "string" },
                        "path": { "type": "string" },
                        "role": { "type": "string" },
                        "query": { "type": "string" },
                        "matchIndex": { "type": "integer" },
                        "value": { "type": "string" },
                        "keyCode": { "type": "integer" },
                        "modifiers": { "type": "array", "items": { "type": "string" } },
                        "menuPath": { "type": "array", "items": { "type": "string" } },
                        "axAction": { "type": "string" },
                        "activateFirst": { "type": "boolean" },
                        "timeoutMs": { "type": "integer" }
                    },
                    "required": ["action"]
                }
            }
        }));
    }
    tools
}

fn resolve_readable_path(cwd: &Path, skill_dirs: &[PathBuf], raw: &str) -> Result<PathBuf, String> {
    if let Ok(path) = resolve_workspace_path(cwd, raw) {
        return Ok(path);
    }
    let p = Path::new(raw);
    if !p.is_absolute() {
        return Err(format!("path `{raw}` is outside the workspace"));
    }
    let check_target = dunce::canonicalize(p).map_err(|_| format!("path `{raw}` is outside the workspace"))?;
    for dir in skill_dirs {
        let canon_dir = dunce::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if check_target.starts_with(&canon_dir) {
            return Ok(check_target);
        }
    }
    Err(format!("path `{raw}` is outside the workspace"))
}

fn resolve_workspace_path(cwd: &Path, raw: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    let candidate = if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) };
    let canon_cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let check_target = if candidate.exists() {
        dunce::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone())
    } else if let Some(parent) = candidate.parent() {
        dunce::canonicalize(parent)
            .map(|p| p.join(candidate.file_name().unwrap_or_default()))
            .unwrap_or_else(|_| candidate.clone())
    } else {
        candidate.clone()
    };
    if !check_target.starts_with(&canon_cwd) {
        return Err(format!("path `{raw}` is outside the workspace"));
    }
    Ok(candidate)
}

struct Utf8ChunkDecoder {
    pending: Vec<u8>,
}

impl Utf8ChunkDecoder {
    fn new() -> Self {
        Self { pending: Vec::new() }
    }

    fn push(&mut self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }
        let mut combined;
        let data: &[u8] = if self.pending.is_empty() {
            bytes
        } else {
            combined = std::mem::take(&mut self.pending);
            combined.extend_from_slice(bytes);
            &combined
        };
        let mut out = String::new();
        let mut rest = data;
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0
                        && let Ok(valid) = std::str::from_utf8(&rest[..valid_len])
                    {
                        out.push_str(valid);
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            out.push('\u{FFFD}');
                            rest = &rest[valid_len + invalid_len..];
                        }
                        None => {
                            self.pending.extend_from_slice(&rest[valid_len..]);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let rem = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&rem).into_owned()
    }
}

fn append_rolling_tail(buf: &mut String, chunk: &str, cap_bytes: usize) {
    if chunk.is_empty() {
        return;
    }
    if chunk.contains('\r') {
        buf.push_str(&chunk.replace("\r\n", "\n"));
    } else {
        buf.push_str(chunk);
    }
    if buf.len() > cap_bytes {
        let mut cut = buf.len() - cap_bytes;
        while cut < buf.len() && !buf.is_char_boundary(cut) {
            cut += 1;
        }
        if let Some(nl) = buf[cut..].find('\n')
            && nl < 256
        {
            cut += nl + 1;
        }
        buf.replace_range(..cut, "…\n");
    }
}

fn spawn_pipe_reader<R>(mut reader: R, tx: tokio::sync::mpsc::Sender<String>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        let mut decoder = Utf8ChunkDecoder::new();
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    let text = decoder.push(&buf[..n]);
                    if !text.is_empty() && tx.send(text).await.is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let tail = decoder.finish();
        if !tail.is_empty() {
            let _ = tx.send(tail).await;
        }
    });
}

async fn run_shell_streaming<F>(
    cwd: &Path,
    command: &str,
    cancel: &CancellationToken,
    mut on_output: F,
) -> Result<String, String>
where
    F: FnMut(&str),
{
    if cancel.is_cancelled() {
        return Err("Command cancelled by user".into());
    }
    let mut cmd = if cfg!(windows) {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", command]);
        c
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    ide_core::process::prepare(cmd.as_std_mut());
    ide_core::process::own_session(cmd.as_std_mut());

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(64);
    if let Some(stdout) = child.stdout.take() {
        spawn_pipe_reader(stdout, tx.clone());
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_pipe_reader(stderr, tx.clone());
    }
    drop(tx);

    let mut combined = String::new();
    let mut dirty = false;
    let mut last_flush = Instant::now().checked_sub(SHELL_STREAM_FLUSH_INTERVAL).unwrap_or_else(Instant::now);
    let mut flush_tick = tokio::time::interval(SHELL_STREAM_FLUSH_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut exit_status: Option<std::io::Result<std::process::ExitStatus>> = None;
    let mut pipe_closed = false;

    loop {
        if exit_status.is_some() && pipe_closed {
            break;
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                if let Some(pid) = child.id() {
                    ide_core::process::kill_tree_of(pid);
                }
                let _ = child.kill().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                while let Ok(chunk) = rx.try_recv() {
                    append_rolling_tail(&mut combined, &chunk, SHELL_STREAM_CAP_BYTES);
                }
                let trimmed = combined.trim();
                return Err(if trimmed.is_empty() {
                    "Command cancelled by user".into()
                } else {
                    format!("Command cancelled by user\n{}", tail_chars(trimmed, 6_000))
                });
            }
            maybe_chunk = rx.recv(), if !pipe_closed => {
                match maybe_chunk {
                    Some(chunk) => {
                        append_rolling_tail(&mut combined, &chunk, SHELL_STREAM_CAP_BYTES);
                        dirty = true;
                        if last_flush.elapsed() >= SHELL_STREAM_FLUSH_INTERVAL {
                            let snap = tail_chars(&combined, SHELL_STREAM_UI_CHARS);
                            on_output(&snap);
                            dirty = false;
                            last_flush = Instant::now();
                        }
                    }
                    None => {
                        pipe_closed = true;
                    }
                }
            }
            status = child.wait(), if exit_status.is_none() => {
                exit_status = Some(status);
                // Drain remaining buffered pipe output briefly without hanging if a background
                // grandchild kept stdout/stderr open after the shell exited.
                let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
                while !pipe_closed {
                    match tokio::time::timeout_at(drain_deadline, rx.recv()).await {
                        Ok(Some(chunk)) => {
                            append_rolling_tail(&mut combined, &chunk, SHELL_STREAM_CAP_BYTES);
                        }
                        Ok(None) | Err(_) => {
                            pipe_closed = true;
                        }
                    }
                }
                break;
            }
            _ = flush_tick.tick(), if dirty => {
                let snap = tail_chars(&combined, SHELL_STREAM_UI_CHARS);
                on_output(&snap);
                dirty = false;
                last_flush = Instant::now();
            }
        }
    }

    let status = match exit_status {
        Some(res) => res.map_err(|e| e.to_string())?,
        None => child.wait().await.map_err(|e| e.to_string())?,
    };
    if status.success() {
        Ok(tail_chars(&combined, 12_000))
    } else if combined.trim().is_empty() {
        Err(format!("exit {status}"))
    } else {
        Err(format!("exit {status}: {}", tail_chars(&combined, 6_000)))
    }
}

fn take_line(buf: &mut String) -> Option<String> {
    let idx = buf.find('\n')?;
    let line = buf[..idx].trim_end_matches('\r').to_owned();
    buf.drain(..idx + 1);
    Some(line)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}…")
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let skip = count - max_chars;
    let mut start = text.char_indices().nth(skip).map_or(text.len(), |(idx, _)| idx);
    if let Some(nl) = text[start..].find('\n')
        && nl < 256
    {
        start += nl + 1;
    }
    format!("…\n{}", &text[start..])
}

fn summarize_args(args: &Value) -> String {
    let raw = args.to_string();
    truncate_chars(&raw, 80)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_advertises_image_prompts() {
        let caps = &initialize_response()["agentCapabilities"]["promptCapabilities"];
        assert_eq!(caps["image"], true);
        assert_eq!(caps["embeddedContext"], true);
    }

    #[test]
    fn image_block_becomes_image_url_data_url() {
        let params = json!({ "prompt": [
            { "type": "text", "text": "what is this?" },
            { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" },
        ]});
        let input = extract_prompt(&params, Path::new("/nonexistent")).unwrap();
        assert_eq!(input.text, "what is this?");
        let msg = user_message(&input.text, &input.image_urls);
        assert_eq!(msg["content"][0], json!({ "type": "text", "text": "what is this?" }));
        assert_eq!(msg["content"][1]["type"], "image_url");
        assert_eq!(msg["content"][1]["image_url"]["url"], "data:image/png;base64,iVBORw0KGgo=");
    }

    #[test]
    fn text_only_prompt_stays_string_content() {
        let params = json!({ "prompt": [{ "type": "text", "text": "hi" }] });
        let input = extract_prompt(&params, Path::new("/nonexistent")).unwrap();
        assert!(input.image_urls.is_empty());
        assert_eq!(user_message(&input.text, &input.image_urls)["content"], "hi");
    }

    #[test]
    fn image_only_prompt_includes_fallback_text_part() {
        let params = json!({ "prompt": [
            { "type": "image", "mimeType": "image/jpeg", "data": "/9j/4AAQ" },
        ]});
        let input = extract_prompt(&params, Path::new("/nonexistent")).unwrap();
        assert!(input.text.is_empty());
        assert_eq!(input.image_urls, vec!["data:image/jpeg;base64,/9j/4AAQ"]);
        let msg = user_message(&input.text, &input.image_urls);
        assert_eq!(msg["content"][0]["type"], "text");
        assert!(!msg["content"][0]["text"].as_str().unwrap().is_empty());
        assert_eq!(msg["content"][1]["type"], "image_url");
        assert_eq!(msg["content"][1]["image_url"]["url"], "data:image/jpeg;base64,/9j/4AAQ");
    }

    #[test]
    fn compaction_summarizes_array_content_without_base64() {
        let big = "A".repeat(50_000);
        let mut msgs = vec![user_message("look at this", &[format!("data:image/png;base64,{big}")])];
        msgs.extend((0..20).map(|i| json!({ "role": "assistant", "content": format!("turn-{i}: {}", "x".repeat(200)) })));
        compact_messages(&mut msgs, 1_000);
        let summary = msgs[0]["content"].as_str().unwrap();
        assert!(summary.contains("look at this") && summary.contains("[image]"));
        assert!(!summary.contains(&big[..100]));
    }

    #[test]
    fn older_images_are_omitted_and_budget_ignores_base64() {
        let big = "A".repeat(500_000);
        let mut msgs = vec![user_message("old", &[format!("data:image/png;base64,{big}")])];
        assert!(message_chars(&msgs[0]) < 10_000);
        strip_old_images(&mut msgs);
        assert_eq!(msgs[0]["content"][1], json!({ "type": "text", "text": "[image omitted]" }));
        assert!(!msgs[0].to_string().contains("AAAA"));
    }

    #[test]
    fn compacts_old_messages_when_over_budget() {
        let mut msgs: Vec<Value> = (0..20)
            .map(|i| json!({ "role": if i % 2 == 0 { "user" } else { "assistant" }, "content": format!("turn-{i}: {}", "x".repeat(200)) }))
            .collect();
        compact_messages(&mut msgs, 1_000);
        assert_eq!(msgs.len(), KEEP_RECENT_MESSAGES + 1);
        assert!(msgs[0]["content"].as_str().unwrap().contains("<compacted_session_context>"));
    }

    #[test]
    fn wait_poll_interval_backs_off_with_elapsed_time() {
        let at = |s| crate::wait_poll_interval(Duration::from_secs(s));
        assert_eq!(at(0), Duration::from_millis(400));
        assert_eq!(at(30), Duration::from_secs(1));
        assert_eq!(at(120), Duration::from_secs(2));
        assert_eq!(at(600), Duration::from_secs(5));
        assert_eq!(at(7_200), Duration::from_secs(10));
    }

    #[test]
    fn wait_timeout_defaults_to_unbounded() {
        assert_eq!(wait_timeout(&json!({})), None);
        assert_eq!(wait_timeout(&json!({ "timeoutSecs": 0 })), None);
        assert_eq!(wait_timeout(&json!({ "timeoutSecs": 30 })), Some(30));
    }

    fn shim() -> IndependentShim {
        crate::proxy::ensure_rustls_provider();
        IndependentShim {
            runtime: tokio::runtime::Handle::current(),
            http: reqwest::Client::new(),
            loopback_http: reqwest::Client::new(),
            cwd: std::env::temp_dir(),
            env: Vec::new(),
            manager: None,
            dispatcher: None,
            app_store: None,
            data_dir: None,
            owner_task_id: None,
            client: OnceLock::new(),
            sessions: Mutex::new(HashMap::from([("s".to_owned(), SessionState::default())])),
            models: Mutex::new(Vec::new()),
        }
    }

    fn pending_ids(shim: &IndependentShim) -> Vec<String> {
        shim.sessions.lock()["s"].pending.iter().map(|p| p.task_id.clone()).collect()
    }

    #[tokio::test]
    async fn tracks_delegated_workers_until_completed_result_is_seen() {
        let shim = shim();
        shim.track_pending("s", "agent_spawn", "{}", r#"{"taskId":"a","status":"running"}"#);
        shim.track_pending("s", "agent_spawn", "{}", r#"{"taskId":"b","completed":false,"window":"w2"}"#);
        shim.track_pending("s", "agent_spawn", "{}", r#"{"taskId":"c","completed":true}"#);
        assert_eq!(pending_ids(&shim), ["a", "b"]);

        // A still-running wait result keeps the task pending; a completed one clears it.
        shim.track_pending("s", "agent_wait", "{}", r#"{"results":[{"taskId":"a","completed":false,"status":"running"},{"taskId":"b","completed":true,"status":"ready"}]}"#);
        assert_eq!(pending_ids(&shim), ["a"]);

        shim.track_pending("s", "agent_stop", r#"{"taskId":"a"}"#, r#"{"taskId":"a","stopped":true}"#);
        assert!(pending_ids(&shim).is_empty());

        // Errors (non-JSON tool output) never change tracking.
        shim.track_pending("s", "agent_spawn", "{}", "Error: boom");
        assert!(pending_ids(&shim).is_empty());
    }

    #[tokio::test]
    async fn settle_pending_returns_none_when_nothing_outstanding_or_cancelled() {
        let shim = shim();
        let cancel = CancellationToken::new();
        assert!(shim.settle_pending("s", &cancel).await.is_none());

        shim.track_pending("s", "agent_spawn", "{}", r#"{"taskId":"gone","status":"running"}"#);
        cancel.cancel();
        assert!(shim.settle_pending("s", &cancel).await.is_none());
        assert_eq!(pending_ids(&shim), ["gone"], "cancel must not silently mark workers as collected");

        // Unresolvable task (no manager) is treated as finished and reported, clearing the list.
        let report = shim.settle_pending("s", &CancellationToken::new()).await.expect("report");
        assert!(report.contains("<worker_results>") && report.contains("gone"));
        assert!(pending_ids(&shim).is_empty());
    }

    #[test]
    fn builtin_tools_include_memory_and_wiki_lookup() {
        let schema = builtin_tools_schema();
        let names: Vec<&str> = schema
            .as_array()
            .expect("tool schema array")
            .iter()
            .filter_map(|t| t.get("function")?.get("name")?.as_str())
            .collect();
        for required in ["memory_search", "memory_list", "memory_save", "wiki_search", "wiki_read", "wiki_index"] {
            assert!(names.contains(&required), "missing built-in tool `{required}`");
        }
        assert!(crate::thought_agent::KNOWLEDGE_LOOKUP_INSTRUCTIONS.contains("memory_search"));
        assert!(crate::thought_agent::KNOWLEDGE_LOOKUP_INSTRUCTIONS.contains("wiki_search"));
    }

    #[test]
    fn readable_path_allows_active_claude_and_codex_skill_dirs_but_blocks_unrelated_outside_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(tmp.path()).unwrap();
        let ws = root.join("workspace");
        let claude_skill = root.join("home/.claude/skills/deploy-app");
        let outside_secret = root.join("secret.txt");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&claude_skill).unwrap();
        let skill_md = claude_skill.join("SKILL.md");
        std::fs::write(&skill_md, "# deploy").unwrap();
        std::fs::write(&outside_secret, "top-secret").unwrap();

        let skill_dirs = vec![claude_skill.clone()];
        assert_eq!(resolve_readable_path(&ws, &skill_dirs, &skill_md.to_string_lossy()).unwrap(), skill_md);
        assert!(resolve_readable_path(&ws, &skill_dirs, &outside_secret.to_string_lossy()).is_err());
    }

    #[test]
    fn utf8_chunk_decoder_reassembles_split_multibyte_chars() {
        let sample = "编译中: cargo build 完成\n";
        let bytes = sample.as_bytes();
        let mut decoder = Utf8ChunkDecoder::new();
        let mut decoded = String::new();
        // Split right inside a 3-byte Chinese character.
        decoded.push_str(&decoder.push(&bytes[..2]));
        decoded.push_str(&decoder.push(&bytes[2..7]));
        decoded.push_str(&decoder.push(&bytes[7..]));
        decoded.push_str(&decoder.finish());
        assert_eq!(decoded, sample);
    }

    #[test]
    fn rolling_tail_keeps_latest_lines_within_cap() {
        let mut buf = String::new();
        for i in 1..=20 {
            append_rolling_tail(&mut buf, &format!("line-{i:02}\n"), 48);
        }
        assert!(buf.starts_with("…\n"), "expected ellipsis prefix, got: {buf:?}");
        assert!(buf.contains("line-20\n"), "expected latest line, got: {buf:?}");
        assert!(!buf.contains("line-01"), "expected oldest line evicted, got: {buf:?}");
    }

    #[tokio::test]
    async fn run_shell_streaming_emits_live_snapshots_before_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let mut snapshots: Vec<String> = Vec::new();
        let cmd = if cfg!(windows) {
            "echo step-1 & ping -n 2 127.0.0.1 >nul & echo step-2 1>&2"
        } else {
            "printf 'step-1\\n'; sleep 0.3; printf 'step-2\\n' >&2"
        };
        let out = run_shell_streaming(tmp.path(), cmd, &cancel, |snap| {
            snapshots.push(snap.to_owned());
        })
        .await
        .expect("command should succeed");

        assert!(
            snapshots.iter().any(|s| s.contains("step-1") && !s.contains("step-2")),
            "expected an intermediate snapshot containing step-1 before step-2, got: {snapshots:?}"
        );
        assert!(out.contains("step-1") && out.contains("step-2"), "final output: {out:?}");
    }

    #[tokio::test]
    async fn run_shell_streaming_cancels_running_command_and_keeps_partial_output() {
        let tmp = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let cmd = if cfg!(windows) {
            "echo started & ping -n 15 127.0.0.1 >nul & echo finished"
        } else {
            "printf 'started\\n'; sleep 10; printf 'finished\\n'"
        };
        let started = Instant::now();
        let err = run_shell_streaming(tmp.path(), cmd, &cancel, |snap| {
            if snap.contains("started") {
                cancel_trigger.cancel();
            }
        })
        .await
        .expect_err("cancelled command should error");

        assert!(started.elapsed() < Duration::from_secs(5), "cancel took too long: {:?}", started.elapsed());
        assert!(err.contains("Command cancelled by user"), "unexpected error: {err:?}");
        assert!(err.contains("started"), "expected partial output before cancel: {err:?}");
        assert!(!err.contains("finished"), "process should not have finished: {err:?}");
    }
}
