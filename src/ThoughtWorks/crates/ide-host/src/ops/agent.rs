//! Agents tool window: coding agent tasks of the project (over ACP). In a remote
//! window they run on the host, next to the project they work on.
use super::{Channel, blocking};
use crate::Host;
use crate::agent_secrets::AgentSecrets;
use ide_agent::registry::{AgentRegistry, RegistryPaths};
use ide_agent::{
    AcpImportOutcome, AgentAcceptOutcome, AgentAccessInventory, AgentAccessMcpItem, AgentAccessSkillItem,
    AgentAccessToolItem, AgentAutomation, AgentBatchCreated, AgentChange, AgentChanges, AgentChangesView,
    AgentCliInstallResult, AgentCliOffer, AgentCliUpdateResult, AgentCommand, AgentContextUsage, AgentEntry,
    AgentEvent, AgentLoginEvent, AgentMarketplaceBrowseResult, AgentMemoryCatalog, AgentMemoryOverrides,
    AgentMemorySettings, AgentModelCatalog, AgentPluginCatalog, AgentPluginPreview, AgentPluginSettings, AgentProbe,
    AgentPrompt, AgentProvider, AgentProviderMemoryPolicy, AgentQueued, AgentRecoveryReport, AgentSkillMode,
    AgentSkillPolicy, AgentSkillSource, AgentSkillState, AgentTask, AutoMemoryMode, AutomationRun, AutomationRunsPage,
    AutomationSnapshot, AutomationTrigger, AutomationWorkspace, CopilotAuthStatus, CreateAgentMemoryInput,
    CreateSessionScheduleInput, CustomAgentInput, DispatchLogEntry, DispatchedTask, DispatchedWindow, ExternalSession,
    FeedbackKind, FeedbackSource, InstallAgentPluginRequest, InstallRemoteSkillRequest, Isolation, LoginLaunch,
    McpExternalSource, McpImportSelection, McpProbeResult, McpRegistryPage, McpScope, McpServer, McpServerInput,
    McpTransport, NewAgentBatch, NewAgentBatchTarget, NewAgentTask, PromoteAgentMemoryInput, RemoteSkillBrowseResult,
    RemoteSkillPreview, SaveAutomationInput, SessionSchedule, SkillsPolicy, ThoughtDispatchPolicy,
    WorkflowControlAction, WorkflowGraph,
};
use ide_command::command;
use ide_core::error::ErrorKind;
use ide_core::{IdeError, IdeEvent, IdeResult, IpcPath, RequestId, SharedSink, TaskId};
use ide_tools::InstallEvent;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

#[path = "agent_context.rs"]
mod context;
pub use context::{AgentContextHit, ConversationVectorHit, ConversationVectorItem, ConversationVectorResult};

/// Streams the project's agent events to `subscriber`, one of the project's windows (a remote
/// host sees them all as one `window`); returns every task.
#[command(trust = always)]
pub fn agent_subscribe(
    host: &Host,
    window: &str,
    on_event: Channel<AgentEvent>,
    subscriber: String,
) -> IdeResult<Vec<AgentTask>> {
    let sink: ide_agent::AgentSink = std::sync::Arc::new(move |e| {
        let _ = on_event.send(e);
    });
    let subscriber = subscriber_key(host, window, &subscriber);
    let scope = crate::automations::AutomationTaskScope::for_window(host, window);
    let mut by_id: std::collections::HashMap<String, AgentTask> = std::collections::HashMap::new();
    match host.project(window) {
        Ok(proj) => {
            for t in proj.agents.subscribe_as(&subscriber, sink.clone()) {
                by_id.insert(t.id.clone(), t);
            }
        }
        Err(e) => {
            // Without an open project, `scope.allowed_roots` is empty (no wildcard!) so ONLY
            // `ChatOnly` tasks may be subscribed if any exist.
            let extras = host.automations.subscribe_window_extras(host, &scope, &subscriber, sink);
            if extras.is_empty() {
                return Err(e);
            }
            for t in extras {
                by_id.insert(t.id.clone(), t);
            }
            let mut list: Vec<AgentTask> = by_id.into_values().collect();
            list.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms));
            return Ok(list);
        }
    }
    for extra in host.automations.subscribe_window_extras(host, &scope, &subscriber, sink) {
        by_id.insert(extra.id.clone(), extra);
    }
    let mut list: Vec<AgentTask> = by_id.into_values().collect();
    list.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms));
    Ok(list)
}

/// [`agent_subscribe`] for a phone link: `[tasks, commands, indices]` as gzip-compressed JSON, each
/// distinct slash command sent once and `indices[i]` naming task `i`'s.
#[command(trust = always)]
pub async fn agent_subscribe_mobile(
    host: &std::sync::Arc<Host>,
    window: &str,
    on_event: Channel<AgentEvent>,
    subscriber: String,
) -> IdeResult<String> {
    let host = host.clone();
    let window = window.to_owned();
    blocking(move || {
        let mut tasks = agent_subscribe(&host, &window, on_event, subscriber)?;
        // The same slash-command descriptions recur across sessions, farther apart than
        // gzip's history window. Send each distinct command once, preserving task order.
        let mut commands = Vec::new();
        let mut by_value = std::collections::HashMap::new();
        let mut indices = Vec::with_capacity(tasks.len());
        for task in &mut tasks {
            let mut row = Vec::with_capacity(task.commands.len());
            for command in std::mem::take(&mut task.commands) {
                let key = serde_json::to_string(&command).map_err(std::io::Error::other)?;
                let index = by_value.entry(key).or_insert_with(|| {
                    commands.push(command);
                    commands.len() - 1
                });
                row.push(*index);
            }
            indices.push(row);
        }
        gzip_json(&(tasks, commands, indices))
    })
    .await
}

/// What `subscriber` of `window` is subscribed as: the windows of a shared project, a phone's
/// among them, may each name themselves `main`.
fn subscriber_key(host: &Host, window: &str, subscriber: &str) -> String {
    let owner = host.owner_window(window);
    if subscriber == owner { subscriber.to_owned() } else { format!("{owner}/{subscriber}") }
}

/// Stops the events of a window that closed.
#[command(trust = always)]
pub fn agent_unsubscribe(host: &Host, window: &str, subscriber: String) -> IdeResult<()> {
    let subscriber = subscriber_key(host, window, &subscriber);
    host.automations.unsubscribe_window_extras(&subscriber);
    if let Ok(proj) = host.project(window) {
        proj.agents.unsubscribe(&subscriber);
    }
    Ok(())
}

/// Reads the ACP registry's install state for every provider from disk, so it runs on the
/// blocking pool.
#[command(trust = trusted)]
pub async fn agent_providers(host: &Host, window: &str) -> IdeResult<Vec<AgentProvider>> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    let paths = registry_paths(host);
    host.blocking(move || {
        let mut providers = agents.providers();
        ide_agent::registry::mark_updates(&paths, &mut providers);
        Ok(providers)
    })
    .await
}

/// Hermes Agent profiles on this machine (`default` first); empty without Hermes.
#[command(trust = trusted)]
pub async fn agent_hermes_profiles(host: &Host, window: &str) -> IdeResult<Vec<ide_agent::hermes::HermesProfile>> {
    host.require_trust(window)?;
    let root = ide_agent::hermes::root(dirs::home_dir().as_deref());
    tokio::task::spawn_blocking(move || root.map(|r| ide_agent::hermes::labeled_profiles(&r)).unwrap_or_default())
        .await
        .map_err(join_err)
}

/// Refreshes the model catalog; force bypasses freshness, not the cooldown.
/// Reads provider config and resolves the agent executable on PATH, so it runs on the
/// blocking pool.
#[command(trust = trusted)]
pub async fn agent_refresh_models(
    host: &Host,
    window: &str,
    provider: String,
    force: bool,
    model: Option<String>,
) -> IdeResult<AgentModelCatalog> {
    // Refreshes the selected agent's model catalog without sending a prompt.
    host.require_trust(window)?;
    let project = host.project(window)?;
    host.check_agent_gateway(&project.agents, &provider)?;
    let agents = project.agents.clone();
    host.blocking(move || agents.refresh_models(&provider, force, model.as_deref())).await
}

/// Returns the status of the singleton Nova HTTP server for agent `id`.
#[command(trust = trusted)]
pub fn agent_nova_server_status(host: &Host, window: &str, id: String) -> IdeResult<ide_agent::NovaServerStatus> {
    host.require_trust(window)?;
    Ok(host.project(window)?.agents.nova_server_status(&id))
}

/// Starts (or reuses) the singleton Nova HTTP server from Agent Setup for agent `id`.
const NOVA_HTTP_SERVER_PLUGIN_ID: &str = "envision.nova-http-server";

fn require_nova_plugin(host: &Host) -> IdeResult<()> {
    let enabled = host.plugin_host().is_some_and(|p| p.is_live(NOVA_HTTP_SERVER_PLUGIN_ID));
    if !enabled {
        return Err(IdeError::unavailable(
            "Nova HTTP Server requires the Envision partner plugin 'Nova HTTP Server' (envision.nova-http-server) to be installed and enabled.",
        ));
    }
    Ok(())
}

#[command(trust = trusted)]
pub fn agent_nova_server_start(host: &Host, window: &str, id: String) -> IdeResult<ide_agent::NovaServerStatus> {
    host.require_trust(window)?;
    require_nova_plugin(host)?;
    host.project(window)?.agents.start_nova_server(&id)
}

/// Stops the singleton Nova HTTP server from Agent Setup.
#[command(trust = trusted)]
pub fn agent_nova_server_stop(host: &Host, window: &str) -> IdeResult<ide_agent::NovaServerStatus> {
    host.require_trust(window)?;
    Ok(host.project(window)?.agents.stop_nova_server())
}

/// Lists shared DuckDB memories across all windows/projects (or only current project + global when `all_projects` is `false`).
#[command(trust = always)]
pub fn thought_agent_memory_list(
    host: &Host,
    window: &str,
    all_projects: Option<bool>,
) -> IdeResult<Vec<ide_agent::ThoughtMemoryItem>> {
    let store = ide_store::memory_store(&host.data_dir);
    let cwd = host.project(window).map(|p| p.root.clone()).unwrap_or_else(|_| host.data_dir.clone());
    Ok(ide_agent::memory::list_with_store(store, &cwd, all_projects.unwrap_or(true)))
}

/// Returns aggregate tier (L1/L2/L3), lineage edge, and confidence statistics from `memory.duckdb`.
#[command(trust = always)]
pub fn thought_agent_memory_stats(host: &Host, window: &str) -> IdeResult<ide_agent::MemoryTierStats> {
    let store = ide_store::memory_store(&host.data_dir);
    let cwd = host.project(window).map(|p| p.root.clone()).unwrap_or_else(|_| host.data_dir.clone());
    Ok(ide_agent::memory::stats_with_store(store, &cwd))
}

/// Runs adaptive intent-weighted search across tiered shared memories in `memory.duckdb`.
#[command(trust = always)]
#[allow(clippy::too_many_arguments)]
pub fn thought_agent_memory_search(
    host: &Host,
    window: &str,
    query: String,
    tier: Option<ide_agent::MemoryTier>,
    project: Option<String>,
    all_projects: Option<bool>,
    limit: Option<u32>,
) -> IdeResult<ide_agent::WeightedMemorySearchResult> {
    let store = ide_store::memory_store(&host.data_dir);
    let cwd = host.project(window).map(|p| p.root.clone()).unwrap_or_else(|_| host.data_dir.clone());
    Ok(ide_agent::memory::search_weighted_with_store(
        store,
        &cwd,
        &query,
        tier,
        None,
        None,
        None,
        project.as_deref(),
        all_projects.unwrap_or(true),
        limit.unwrap_or(40).clamp(1, 200) as usize,
    ))
}

/// Creates or updates a tiered shared DuckDB memory item (optionally renaming `previous_key`,
/// targeting `target_project` or `"__global__"`, and specifying L1/L2/L3 tier & lineage metadata).
#[command(trust = trusted)]
#[allow(clippy::too_many_arguments)]
pub fn thought_agent_memory_save(
    host: &Host,
    window: &str,
    key: String,
    content: String,
    tags: Vec<String>,
    previous_key: Option<String>,
    origin: Option<ide_agent::MemoryOrigin>,
    author: Option<String>,
    target_project: Option<String>,
    meta: Option<ide_agent::MemorySaveMeta>,
) -> IdeResult<ide_agent::ThoughtMemoryItem> {
    host.require_trust_if_project(window)?;
    let cwd = host.project(window).map(|p| p.root.clone()).unwrap_or_else(|_| host.data_dir.clone());
    let store = ide_store::memory_store(&host.data_dir);
    let resolved_origin = origin.unwrap_or(ide_agent::MemoryOrigin::Manual);
    let resolved_author = author.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(match resolved_origin {
        ide_agent::MemoryOrigin::Manual => "user",
        ide_agent::MemoryOrigin::Auto => "thought-agent",
    });
    let saved = ide_agent::memory::save_tiered_with_store(
        store,
        &cwd,
        target_project.as_deref(),
        &key,
        &content,
        tags,
        previous_key.as_deref(),
        resolved_origin,
        resolved_author,
        meta.unwrap_or_default(),
    )?;
    host.notify_memory_changed();
    Ok(saved)
}

/// Deletes a shared DuckDB memory item by `key` (and optional `project_key`, defaulting to the calling window's project).
#[command(trust = trusted)]
pub fn thought_agent_memory_delete(
    host: &Host,
    window: &str,
    key: String,
    project_key: Option<String>,
) -> IdeResult<bool> {
    host.require_trust_if_project(window)?;
    let cwd = host.project(window).map(|p| p.root.clone()).unwrap_or_else(|_| host.data_dir.clone());
    let store = ide_store::memory_store(&host.data_dir);
    let deleted = ide_agent::memory::delete_with_store(store, &cwd, project_key.as_deref(), &key)?;
    if deleted {
        host.notify_memory_changed();
    }
    Ok(deleted)
}

/// Lists all open IDE windows registered in the cross-window AgentDispatcher.
#[command(trust = always)]
pub async fn agent_dispatcher_windows(host: &Host, window: &str) -> IdeResult<Vec<DispatchedWindow>> {
    let dispatcher = host.agent_dispatcher.clone();
    let current = host.owner_window(window).to_owned();
    host.blocking(move || Ok(dispatcher.list_windows(Some(&current)))).await
}

/// Lists agent tasks across all open windows registered in the cross-window AgentDispatcher.
#[command(trust = always)]
pub fn agent_dispatcher_tasks(
    host: &Host,
    window: &str,
    include_archived: Option<bool>,
) -> IdeResult<Vec<DispatchedTask>> {
    let current = host.owner_window(window);
    host.agent_dispatcher.list_tasks(None, Some(current), true, None, None, include_archived.unwrap_or(false))
}

/// Spawns a new agent task in `target_window` (defaults to calling window) via the AgentDispatcher.
#[command(trust = trusted)]
pub async fn agent_dispatcher_spawn(
    host: &Host,
    window: &str,
    target_window: Option<String>,
    task: NewAgentTask,
) -> IdeResult<DispatchedTask> {
    host.require_trust(window)?;
    let current = host.owner_window(window);
    let (win, created) = host
        .agent_dispatcher
        .spawn(target_window.as_deref(), Some(current), Some(current), Some("ThoughtWorker"), task)
        .await?;
    Ok(DispatchedTask {
        window: win.window,
        project_name: win.project_name,
        project_root: win.project_root,
        current: win.current,
        task: created,
    })
}

/// Dispatches a follow-up prompt to a task in any open window via the AgentDispatcher.
#[command(trust = trusted)]
pub async fn agent_dispatcher_dispatch(
    host: &Host,
    window: &str,
    target_window: Option<String>,
    task: String,
    prompt: AgentPrompt,
    now: bool,
) -> IdeResult<()> {
    host.require_trust(window)?;
    let current = host.owner_window(window);
    host.agent_dispatcher
        .dispatch(&task, target_window.as_deref(), Some(current), Some(current), Some("ThoughtWorker"), prompt, now)
        .await?;
    Ok(())
}

/// Relays a message between agents (within one window or across different open windows).
#[command(trust = trusted)]
#[allow(clippy::too_many_arguments)]
pub async fn agent_dispatcher_relay(
    host: &Host,
    window: &str,
    to_window: Option<String>,
    to_task: String,
    from_window: Option<String>,
    from_task: Option<String>,
    from_name: Option<String>,
    message: String,
    now: bool,
) -> IdeResult<DispatchLogEntry> {
    host.require_trust(window)?;
    let current = host.owner_window(window);
    let (_, _, entry) = host
        .agent_dispatcher
        .relay(
            &to_task,
            to_window.as_deref(),
            from_task.as_deref(),
            from_window.as_deref(),
            from_name.as_deref(),
            Some(current),
            &message,
            now,
        )
        .await?;
    Ok(entry)
}

/// Stops (and optionally archives) a task in any open window via the AgentDispatcher.
#[command(trust = trusted)]
pub fn agent_dispatcher_stop(
    host: &Host,
    window: &str,
    target_window: Option<String>,
    task: String,
    archive: bool,
) -> IdeResult<()> {
    host.require_trust(window)?;
    let current = host.owner_window(window);
    host.agent_dispatcher.stop(&task, target_window.as_deref(), Some(current), Some(current), archive)?;
    Ok(())
}

/// Returns recent cross-window dispatcher coordination events (spawn/dispatch/relay/stop).
#[command(trust = always)]
pub fn agent_dispatcher_log(host: &Host, limit: Option<u32>) -> IdeResult<Vec<DispatchLogEntry>> {
    Ok(host.agent_dispatcher.recent_log(limit.unwrap_or(30) as usize))
}

/// Lists workflow execution graphs for an optional owner ThoughtWorker `task_id` (or all graphs).
#[command(trust = always)]
pub fn agent_workflow_list(host: &Host, task_id: Option<String>) -> IdeResult<Vec<WorkflowGraph>> {
    Ok(host.agent_dispatcher.workflows().list(task_id.as_deref()))
}

/// Returns the live state of a single workflow execution graph.
#[command(trust = always)]
pub fn agent_workflow_get(host: &Host, graph_id: String) -> IdeResult<WorkflowGraph> {
    host.agent_dispatcher
        .workflows()
        .get(&graph_id)
        .ok_or_else(|| IdeError::not_found(format!("workflow graph `{graph_id}` not found")))
}

/// Controls a workflow execution graph (`approve`, `execute`, `pause`, `resume`, `cancel`).
#[command(trust = trusted)]
pub fn agent_workflow_control(
    host: &Host,
    window: &str,
    graph_id: String,
    action: WorkflowControlAction,
) -> IdeResult<WorkflowGraph> {
    host.require_trust(window)?;
    let dispatcher = host.agent_dispatcher.clone();
    dispatcher.workflows().control(dispatcher.clone(), &graph_id, action)
}

/// Submits user feedback on a workflow node (approves/rejects feedback gates or triggers revision re-run).
#[command(trust = trusted)]
pub fn agent_workflow_submit_feedback(
    host: &Host,
    window: &str,
    graph_id: String,
    node_id: String,
    kind: FeedbackKind,
    message: String,
    rerun: bool,
) -> IdeResult<WorkflowGraph> {
    host.require_trust(window)?;
    let dispatcher = host.agent_dispatcher.clone();
    dispatcher.workflows().submit_feedback(
        dispatcher.clone(),
        &graph_id,
        &node_id,
        FeedbackSource::User,
        "User",
        kind,
        message,
        rerun,
    )
}

/// Re-runs a workflow node and its downstream subgraph with optional feedback note.
#[command(trust = trusted)]
pub fn agent_workflow_rerun_node(
    host: &Host,
    window: &str,
    graph_id: String,
    node_id: String,
    feedback: Option<String>,
) -> IdeResult<WorkflowGraph> {
    host.require_trust(window)?;
    let dispatcher = host.agent_dispatcher.clone();
    let msg = feedback.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Re-run requested by user");
    dispatcher.workflows().submit_feedback(
        dispatcher.clone(),
        &graph_id,
        &node_id,
        FeedbackSource::User,
        "User",
        FeedbackKind::RequestRevision,
        msg,
        true,
    )
}

/// Hybrid vectorized search across all agents' stored conversation context (inputs & outputs)
/// across all projects in the shared DuckDB context store.
#[command(trust = always)]
#[allow(clippy::too_many_arguments)]
pub async fn agent_context_search(
    host: &Host,
    window: &str,
    query: String,
    provider: Option<String>,
    project_scope: Option<String>,
    role: Option<String>,
    limit: Option<u32>,
) -> IdeResult<Vec<AgentContextHit>> {
    context::search(host, window, query, provider, project_scope, role, limit).await
}

/// Vector similarity matching across rows of the active agent conversation (neural embeddings when
/// configured in Model Gateway, with automatic local 256-dim vector fallback).
#[command(trust = always)]
pub async fn agent_conversation_vector_search(
    host: &Host,
    query: String,
    items: Vec<ConversationVectorItem>,
) -> IdeResult<ConversationVectorResult> {
    context::match_conversation(host, query, items).await
}

/// Returns per-agent DuckDB context storage usage and quota statistics across all projects.
#[command(trust = always)]
pub async fn agent_context_stats(host: &Host) -> IdeResult<ide_store::agent_context::AgentContextStats> {
    context::stats(host).await
}

/// Updates an agent provider's DuckDB context storage quota and immediately enforces eviction if needed.
#[command(trust = always)]
pub async fn agent_context_set_quota(
    host: &Host,
    provider: String,
    max_bytes: f64,
    max_chunks: u32,
) -> IdeResult<ide_store::agent_context::AgentQuotaUsage> {
    context::set_quota(host, provider, max_bytes, max_chunks).await
}

/// Rebinds a local agent task to a different workspace directory.
#[command(trust = trusted)]
pub fn agent_set_workspace(host: &Host, window: &str, task: String, workspace: String) -> IdeResult<()> {
    host.require_trust(window)?;
    let trimmed = workspace.trim();
    if trimmed.is_empty() {
        return Err(IdeError::invalid("workspace path must not be empty"));
    }
    host.project(window)?.agents.set_workspace(&task, std::path::PathBuf::from(trimmed))
}

/// Switches a custom or plugin-contributed agent's driver (`"acp"` or `"nova"`).
#[command(trust = trusted)]
pub fn agent_set_driver(host: &Host, window: &str, id: String, driver: String) -> IdeResult<()> {
    host.require_trust(window)?;
    if driver.trim() == "nova" {
        require_nova_plugin(host)?;
    }
    let project = host.project(window)?;
    project.agents.set_custom_driver(&id, &driver)?;
    project.agents.reload_providers();
    Ok(())
}

/// Probes Copilot's model catalog for a staged GitHub account without persisting until Apply.
#[command(trust = trusted)]
pub async fn agent_preview_copilot_models(
    host: &Host,
    window: &str,
    account: String,
    model: Option<String>,
) -> IdeResult<AgentModelCatalog> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    agents.preview_copilot_models(&account, model.as_deref()).await
}

/// Overrides built-in agent `id`'s command with `command` (its agent file keeps the
/// built-in's driver and arguments), or returns it to auto-detection with `None`.
#[command(trust = trusted)]
pub fn agent_set_command(host: &Host, window: &str, id: String, command: Option<String>) -> IdeResult<()> {
    host.require_trust(window)?;
    host.project(window)?.agents.set_builtin_command(&id, command)?;
    for project in host.projects() {
        project.agents.reload_providers();
    }
    Ok(())
}

/// Sets additional launch arguments for a built-in ACP agent; an empty list resets them.
#[command(trust = trusted)]
pub fn agent_set_additional_args(host: &Host, window: &str, id: String, args: Vec<String>) -> IdeResult<()> {
    host.require_trust(window)?;
    host.project(window)?.agents.set_builtin_additional_args(&id, args)
}

/// Environment variables built-in agent `id`, or an instance of one, starts with (saved in
/// its agent file); an empty map clears them.
#[command(trust = trusted)]
pub fn agent_set_env(
    host: &Host,
    window: &str,
    id: String,
    env: std::collections::BTreeMap<String, String>,
) -> IdeResult<()> {
    host.require_trust(window)?;
    host.project(window)?.agents.set_builtin_env(&id, env)?;
    for project in host.projects() {
        project.agents.reload_providers();
    }
    Ok(())
}

/// Default Copilot CLI sign-in status alongside authenticated `github.com` accounts in `gh`.
#[command(trust = outside_restricted)]
pub async fn agent_copilot_auth_status(host: &Host, window: &str) -> IdeResult<CopilotAuthStatus> {
    host.require_trust_if_project(window)?;
    match host.project(window) {
        Ok(project) => Ok(project.agents.copilot_auth_status().await),
        Err(_) => {
            let custom_dir = host.config_dir.join("agents");
            let cwd = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
            Ok(ide_agent::copilot_auth_status_with(Some(&custom_dir), None, &cwd).await)
        }
    }
}

const REMOTE_SESSION_ENV_VARS: [&str; 5] =
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "CODESPACES", "REMOTE_CONTAINERS"];

fn prepare_login_launch_env(
    is_remote: bool,
    target_is_gh: bool,
    env: &mut std::collections::BTreeMap<String, String>,
    host_has: impl Fn(&str) -> bool,
) {
    let has_non_empty = |env: &std::collections::BTreeMap<String, String>, key: &str| {
        env.get(key).is_some_and(|v| !v.is_empty()) || host_has(key)
    };
    // Skip `gh`'s `termenv` OSC 11 background-color probe during interactive login (`gh auth login`
    // renders no markdown); if an OSC 11 reply arrives late over a PTY or SSH link, `survey` aborts
    // with `unexpected escape sequence from terminal: ['\x1b' ']']`.
    if target_is_gh && !has_non_empty(env, "GLAMOUR_STYLE") {
        env.insert("GLAMOUR_STYLE".into(), "notty".into());
    }
    if !is_remote {
        return;
    }
    // `openidea-server` spawns sign-in commands in a real PTY even inside WSL, dev containers,
    // and `--web`, where `SSH_*` variables are absent; mark the session remote so CLIs such as
    // `copilot login` choose OAuth device-code sign-in over a remote-only loopback server.
    if !REMOTE_SESSION_ENV_VARS.iter().any(|key| has_non_empty(env, key)) {
        env.insert("REMOTE_CONTAINERS".into(), "1".into());
    }
    if target_is_gh && !has_non_empty(env, "GH_BROWSER") && !has_non_empty(env, "BROWSER") {
        env.insert("GH_BROWSER".into(), "true".into());
    }
}

/// `codex login` waits for the browser redirect on a loopback port of this host, which a browser on
/// the user's machine can't reach, and ignores the remote markers above.
fn use_device_auth(is_remote: bool, id: &str, args: &mut Vec<String>) {
    if is_remote && matches!(id, "codex" | "codex-acp") && *args == ["login"] {
        args.push("--device-auth".into());
    }
}

fn apply_remote_login_env(host: &Host, cwd: &std::path::Path, target_is_gh: bool, launch: &mut LoginLaunch) {
    let cwd = if cwd.is_dir() { cwd.to_path_buf() } else { dirs::home_dir().unwrap_or_else(std::env::temp_dir) };
    prepare_login_launch_env(host.environment.is_remote(), target_is_gh, &mut launch.env, |key| {
        ide_core::process::host_var_os_in(&cwd, key).is_some_and(|v| !v.is_empty())
    });
}

fn spawn_login_pty(
    host: &Host,
    window: &str,
    cwd: std::path::PathBuf,
    launch: LoginLaunch,
    cols: u16,
    rows: u16,
    on_event: Channel<AgentLoginEvent>,
) -> IdeResult<ide_terminal::TerminalInfo> {
    crate::ops::term::apply_output_rate(host, window);
    let cwd = if cwd.is_dir() { cwd } else { dirs::home_dir().unwrap_or_else(std::env::temp_dir) };
    let options = ide_terminal::TerminalOptions {
        cwd: cwd.into(),
        shell: Some(launch.program.to_string_lossy().into_owned()),
        args: launch.args,
        env: launch.env,
        cols: if cols == 0 { 80 } else { cols },
        rows: if rows == 0 { 20 } else { rows },
        shell_integration: false,
    };
    let exit_channel = on_event.clone();
    host.terminals.spawn_program(
        options,
        (format!("agent-login:{window}"), host.owner_window(window).to_owned()),
        host.window_sink(window),
        Box::new(move |data| {
            let _ = on_event.send(AgentLoginEvent::Output { data });
        }),
        Some(std::sync::Arc::new(move |code| {
            let _ = exit_channel.send(AgentLoginEvent::Exited { code });
        })),
    )
}

async fn resolve_login_launch(
    host: &Host,
    window: &str,
    id: &str,
) -> IdeResult<(std::path::PathBuf, LoginLaunch, String)> {
    let agent = id.to_owned();
    match host.project(window) {
        Ok(project) => {
            let root = project.root.clone();
            let agents = project.agents.clone();
            let base = agents.base_provider_id(&agent);
            let launch = host.blocking(move || agents.login_launch(&agent)).await?;
            Ok((root, launch, base))
        }
        Err(_) => {
            let custom_dir = host.config_dir.join("agents");
            let secrets = host.agent_secrets.clone();
            let cwd = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
            let cwd_for_lookup = cwd.clone();
            let (launch, base) = host
                .blocking(move || {
                    let base = ide_agent::base_provider_id_without_project(Some(&custom_dir), &agent);
                    ide_agent::login_launch_without_project(
                        Some(&custom_dir),
                        Some(secrets.as_ref()),
                        &cwd_for_lookup,
                        &agent,
                    )
                    .map(|launch| (launch, base))
                })
                .await?;
            Ok((cwd, launch, base))
        }
    }
}

/// Starts agent `id`'s interactive sign-in flow in an IDE-managed PTY and streams its output and exit code.
#[command(trust = outside_restricted)]
pub async fn agent_login_spawn(
    host: &Host,
    window: &str,
    id: String,
    cols: u16,
    rows: u16,
    on_event: Channel<AgentLoginEvent>,
) -> IdeResult<ide_terminal::TerminalInfo> {
    host.require_trust_if_project(window)?;
    let (cwd, mut launch, base) = resolve_login_launch(host, window, &id).await?;
    apply_remote_login_env(host, &cwd, false, &mut launch);
    use_device_auth(host.environment.is_remote(), &base, &mut launch.args);
    spawn_login_pty(host, window, cwd, launch, cols, rows, on_event)
}

/// Starts `gh auth login --hostname github.com` in an IDE-managed PTY (with ambient token
/// variables cleared) and streams its output and exit code.
#[command(trust = outside_restricted)]
pub async fn agent_gh_login_spawn(
    host: &Host,
    window: &str,
    cols: u16,
    rows: u16,
    on_event: Channel<AgentLoginEvent>,
) -> IdeResult<ide_terminal::TerminalInfo> {
    host.require_trust_if_project(window)?;
    let cwd = host
        .project(window)
        .map(|p| p.root.clone())
        .unwrap_or_else(|_| dirs::home_dir().unwrap_or_else(std::env::temp_dir));
    let mut launch = host.blocking(ide_agent::gh_login_launch).await?;
    apply_remote_login_env(host, &cwd, true, &mut launch);
    spawn_login_pty(host, window, cwd, launch, cols, rows, on_event)
}

/// Saves a new custom ACP agent, or an instance of a built-in agent, through its agent
/// file; refuses built-in and ACP Registry ids and taken ids.
#[command(trust = trusted)]
pub async fn agent_custom_save(host: &Host, window: &str, input: CustomAgentInput) -> IdeResult<()> {
    host.require_trust(window)?;
    if input.driver.as_deref() == Some("nova") {
        require_nova_plugin(host)?;
    }
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.save_custom_agent(input)).await
}

/// Removes a custom agent's file (registry installs go through `agent_registry_remove`).
#[command(trust = trusted)]
pub async fn agent_custom_remove(host: &Host, window: &str, id: String) -> IdeResult<()> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.remove_custom_agent(&id)).await
}

/// Imports a JetBrains `acp.json` file's `agent_servers` entries as custom agents.
#[command(trust = trusted)]
pub async fn agent_custom_import(host: &Host, window: &str, text: String) -> IdeResult<Vec<AcpImportOutcome>> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.import_acp_agents(&text)).await
}

/// Where ACP Registry agents are saved (`<config>/agents`, like the user's own) and installed.
pub(crate) fn registry_paths(host: &Host) -> RegistryPaths {
    RegistryPaths::new(&host.config_dir, &host.local_data_dir)
}

fn join_err(e: impl std::fmt::Display) -> IdeError {
    IdeError::internal(e.to_string())
}

/// Agents of the ACP Registry this machine can run, with what is installed; the list
/// saved earlier when the registry is unreachable. Cancel with `cancel_request(request)`.
#[command(trust = always)]
pub async fn agent_registry_list(host: &Host, request: RequestId) -> IdeResult<AgentRegistry> {
    let paths = registry_paths(host);
    let cancel = host.begin_request(request);
    let result =
        tokio::task::spawn_blocking(move || ide_agent::registry::list(&paths, &cancel)).await.map_err(join_err);
    host.end_request(request);
    let mut registry = result??;
    let installing = installing();
    for agent in &mut registry.agents {
        agent.installing = installing.contains(&agent.id);
    }
    Ok(registry)
}

/// Registry installs in progress, by agent id. An install outlives the Settings page
/// that started it, so a second one of the same agent is refused rather than racing it
/// for the same folder.
static INSTALLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn installing() -> std::sync::MutexGuard<'static, HashSet<String>> {
    INSTALLING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Marks agent `id` as installing until dropped.
struct Installing(String);

impl Installing {
    fn begin(id: &str) -> IdeResult<Self> {
        if !installing().insert(id.to_owned()) {
            return Err(IdeError::new(ErrorKind::AlreadyExists, format!("{id} is already being installed")));
        }
        Ok(Self(id.to_owned()))
    }
}

impl Drop for Installing {
    fn drop(&mut self) {
        installing().remove(&self.0);
    }
}

/// Installs the registry's current version of agent `id` (also to update it), streaming
/// progress through `on_event`. Cancel with `cancel_request(request)`.
#[command(trust = always)]
pub async fn agent_registry_install(
    host: &Host,
    id: String,
    request: RequestId,
    on_event: Channel<InstallEvent>,
) -> IdeResult<()> {
    // The agent then shows in `agent_providers`.
    let paths = registry_paths(host);
    let public_npm_fallback = !host.configured_registries_only();
    let downloads = host.tool_downloads();
    let installing = Installing::begin(&id)?;
    let cancel = host.begin_request(request);
    // Also a background task of every project window, so it stays visible and can be
    // stopped there once the Settings page is closed.
    let task = TaskId::next();
    let title = format!("Installing {id}");
    let sinks: Vec<SharedSink> = host.projects().iter().map(|p| p.sink.clone()).collect();
    let report = move |message: Option<String>, fraction: Option<f32>, done: bool| {
        for sink in &sinks {
            sink.emit(IdeEvent::Task {
                id: task,
                title: title.clone(),
                message: message.clone(),
                fraction,
                done,
                cancellable: !done,
            });
        }
    };
    let result = tokio::task::spawn_blocking(move || {
        let _installing = installing;
        let _cancel = ide_core::task::on_cancel(task, {
            let cancel = cancel.clone();
            move || cancel.cancel()
        });
        report(None, None, false);
        let result = ide_agent::registry::install(&paths, &id, &downloads, public_npm_fallback, &cancel, &|e| {
            match &e {
                InstallEvent::Line { text } => report(Some(text.clone()), None, false),
                InstallEvent::Progress { fraction, message } => {
                    report(Some(message.clone()), fraction.map(|f| f as f32), false)
                }
            }
            let _ = on_event.send(e);
        });
        report(None, Some(1.0), true);
        result
    })
    .await
    .map_err(join_err);
    host.end_request(request);
    result??;
    for project in host.projects() {
        project.agents.reload_providers();
    }
    Ok(())
}

/// Removes a registry agent: its agent file and installed files.
#[command(trust = always)]
pub async fn agent_registry_remove(host: &Host, id: String) -> IdeResult<()> {
    let paths = registry_paths(host);
    tokio::task::spawn_blocking(move || ide_agent::registry::remove(&paths, &id)).await.map_err(join_err)??;
    for project in host.projects() {
        project.agents.reload_providers();
    }
    Ok(())
}

/// Slash commands to complete for `provider` in `task`'s directory, or in the project
/// before a task exists (skills and custom commands on disk included).
#[command(trust = always)]
pub async fn agent_commands(
    host: &Host,
    window: &str,
    provider: String,
    task: Option<String>,
) -> IdeResult<Vec<AgentCommand>> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    // Before a task exists, command discovery can launch the native agent.
    if task.is_none() {
        host.check_agent_gateway(&project.agents, &provider)?;
    }
    project.agents.commands(&provider, task.as_deref()).await
}

/// Entries of `task`'s conversation, or of its subagent `subagent`'s. On the blocking pool:
/// the first read of a saved conversation parses its task file, and a long one is cloned
/// and serialised.
#[command(trust = always)]
pub async fn agent_entries(
    host: &Host,
    window: &str,
    task: String,
    subagent: Option<String>,
) -> IdeResult<Vec<AgentEntry>> {
    if let Some(mgr) = cross_window_swarm_task_manager(host, window, &task, false)? {
        return host.blocking(move || mgr.entries(&task, subagent)).await;
    }
    host.automations.route_entries(host, window, task, subagent).await
}

#[derive(serde::Serialize, specta::Type)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum MobileConversation {
    Recent(Vec<MobileChatMessage>),
    Gzip(String),
}

#[derive(serde::Serialize, specta::Type)]
pub struct MobileChatMessage {
    user: bool,
    text: String,
}

/// Sends recent conversation text ahead of a losslessly compressed snapshot over a phone link.
#[command(trust = always)]
pub async fn agent_entries_mobile(
    host: &Host,
    window: &str,
    task: String,
    subagent: Option<String>,
    recent: bool,
) -> IdeResult<MobileConversation> {
    let entries = host.automations.route_entries(host, window, task, subagent).await?;
    blocking(move || mobile_conversation(&entries, recent)).await
}

fn mobile_conversation(entries: &[AgentEntry], recent: bool) -> IdeResult<MobileConversation> {
    if recent && entries.len() > 32 {
        let mut preview: Vec<_> = entries
            .iter()
            .rev()
            .filter_map(|entry| {
                let (user, text) = match entry {
                    AgentEntry::User { text, .. } => (true, text),
                    AgentEntry::Agent { text } => (false, text),
                    _ => return None,
                };
                if text.trim().is_empty() {
                    return None;
                }
                let mut chars = text.chars();
                let mut snippet: String = chars.by_ref().take(2048).collect();
                if chars.next().is_some() {
                    snippet.push('…');
                }
                Some(MobileChatMessage { user, text: snippet })
            })
            .take(3)
            .collect();
        preview.reverse();
        if !preview.is_empty() {
            return Ok(MobileConversation::Recent(preview));
        }
    }

    gzip_json(entries).map(MobileConversation::Gzip)
}

fn gzip_json(value: &(impl serde::Serialize + ?Sized)) -> IdeResult<String> {
    use base64::Engine as _;
    use flate2::{Compression, write::GzEncoder};
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    {
        use std::io::Write as _;
        let mut buffer = std::io::BufWriter::new(&mut encoder);
        serde_json::to_writer(&mut buffer, value).map_err(std::io::Error::other)?;
        buffer.flush()?;
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(encoder.finish()?))
}

/// Sessions of the project on this machine that no task holds yet, newest first.
#[command(trust = trusted)]
pub async fn agent_external_sessions(host: &Host, window: &str) -> IdeResult<Vec<ExternalSession>> {
    // Reads transcripts from disk on the blocking pool.
    let agents = host.project(window)?.agents.clone();
    let mut sessions = tokio::task::spawn_blocking({
        let agents = agents.clone();
        move || agents.external_sessions()
    })
    .await
    .map_err(join_err)?;
    // Other ACP agents list their own sessions, which starts them: only in a trusted project.
    if host.require_trust(window).is_ok() {
        sessions.extend(agents.listed_sessions().await);
        sessions.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms));
    }
    Ok(sessions)
}

/// Imports an external session as a task: its first turn loads and replays it.
#[command(trust = trusted)]
pub async fn agent_import_session(
    host: &Host,
    window: &str,
    provider: String,
    session_id: String,
) -> IdeResult<AgentTask> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    tokio::task::spawn_blocking(move || agents.import_session(&provider, &session_id)).await.map_err(join_err)?
}

/// Forks a recorded external session into a new task: its first turn continues the recording
/// as the agent's own fork, under an id the host chooses. `cwd` must be where it was recorded.
#[command(trust = trusted)]
pub async fn agent_fork_session(
    host: &Host,
    window: &str,
    provider: String,
    session_id: String,
    cwd: String,
) -> IdeResult<AgentTask> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    blocking(move || agents.fork_session(&provider, &session_id, std::path::Path::new(&cwd))).await
}

#[command(trust = trusted)]
pub async fn agent_create(host: &Host, window: &str, request: NewAgentTask) -> IdeResult<AgentTask> {
    host.require_trust(window)?;
    let mut request = request;
    let project = host.project(window)?;
    let root = project.root.clone();
    let requested = request.project_root.take();
    request.project_root = Some(IpcPath(
        host.blocking(move || validate_project_root(&root, requested.as_ref().map(|p| p.0.as_path()))).await?,
    ));
    host.check_agent_gateway(&project.agents, &request.provider)?;
    project.agents.create(request).await
}

#[command(trust = trusted)]
pub async fn agent_create_batch(host: &Host, window: &str, request: NewAgentBatch) -> IdeResult<AgentBatchCreated> {
    host.require_trust(window)?;
    let mut request = request;
    let project = host.project(window)?;
    let root = project.root.clone();
    let requested = request.project_root.take();
    request.project_root = Some(IpcPath(
        host.blocking(move || validate_project_root(&root, requested.as_ref().map(|p| p.0.as_path()))).await?,
    ));
    project.agents.create_batch(request).await
}

/// Evaluates finished parallel attempts in `batch_id` using `target` (or the batch's pre-configured judge).
#[command(trust = trusted)]
pub async fn agent_judge_batch(
    host: &Host,
    window: &str,
    batch_id: String,
    target: Option<NewAgentBatchTarget>,
) -> IdeResult<AgentTask> {
    host.require_trust(window)?;
    host.project(window)?.agents.judge_batch(&batch_id, target).await
}

/// Checks out (or creates and checks out) a Git branch in an idle task's working directory.
#[command(trust = trusted)]
pub async fn agent_checkout_branch(
    host: &Host,
    window: &str,
    task: String,
    branch: String,
    create: bool,
) -> IdeResult<ide_vcs::CheckoutOutcome> {
    host.require_trust(window)?;
    host.project(window)?.agents.checkout_branch(&task, &branch, create).await
}

/// Sends a message; while the agent works it is queued, or with `now` it interrupts the turn.
#[command(trust = trusted)]
pub async fn agent_prompt(host: &Host, window: &str, task: String, prompt: AgentPrompt, now: bool) -> IdeResult<()> {
    host.require_trust_if_project(window)?;
    if let Some(mgr) = cross_window_swarm_task_manager(host, window, &task, true)? {
        if let Ok(provider) = mgr.task_provider(&task) {
            host.check_agent_gateway(&mgr, &provider)?;
        }
        return mgr.prompt(&task, prompt, now).await;
    }
    if let Ok(project) = host.project(window)
        && let Ok(provider) = project.agents.task_provider(&task)
    {
        host.check_agent_gateway(&project.agents, &provider)?;
    }
    host.automations.route_prompt(host, window, task, prompt, now).await
}

/// Runs a `!` line of the composer in the task's folder with the user's shell, without
/// starting a turn; its output goes to the agent with the next message.
#[command(trust = trusted)]
pub async fn agent_shell(
    host: &Host,
    window: &str,
    task: String,
    command: String,
    request: RequestId,
) -> IdeResult<()> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    let cancel = host.begin_request(request);
    let result = agents.run_shell(&task, &command, cancel).await;
    host.end_request(request);
    result
}

/// Answers a non-blocking question, without cancelling the current turn.
#[command(trust = trusted)]
pub async fn agent_answer_question(
    host: &Host,
    window: &str,
    task: String,
    question: String,
    answer: Option<String>,
) -> IdeResult<()> {
    host.require_trust_if_project(window)?;
    host.automations.route_answer_question(host, window, task, question, answer).await
}

/// Drops a queued message and returns it (to edit it).
#[command(trust = always)]
pub fn agent_unqueue(host: &Host, window: &str, task: String, queued: String) -> IdeResult<AgentQueued> {
    host.project(window)?.agents.unqueue(&task, &queued)
}

/// Sends a queued message now, interrupting the current turn.
#[command(trust = trusted)]
pub async fn agent_send_queued_now(host: &Host, window: &str, task: String, queued: String) -> IdeResult<()> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    host.check_agent_gateway(&project.agents, &project.agents.task_provider(&task)?)?;
    project.agents.send_queued_now(&task, &queued).await
}

/// Changes a session setting (model, mode, thinking effort…).
#[command(trust = trusted)]
pub async fn agent_set_config(host: &Host, window: &str, task: String, option: String, value: String) -> IdeResult<()> {
    host.require_trust(window)?;
    host.project(window)?.agents.set_config(&task, &option, value).await
}

/// Copies the task's conversation into a new task, up to its first `turns` turns (all when `None`).
#[command(trust = trusted)]
pub async fn agent_fork(host: &Host, window: &str, task: String, turns: Option<u32>) -> IdeResult<AgentTask> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    host.check_agent_gateway(&project.agents, &project.agents.task_provider(&task)?)?;
    project.agents.fork(&task, turns).await
}

/// Drops the task's turns after its first `turns`; returns the message of the first dropped one.
/// With `files`, the files those turns changed go back as they were before them.
#[command(trust = trusted)]
pub async fn agent_rollback(
    host: &Host,
    window: &str,
    task: String,
    turns: u32,
    files: bool,
) -> IdeResult<Option<AgentPrompt>> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    host.check_agent_gateway(&project.agents, &project.agents.task_provider(&task)?)?;
    project.agents.rollback(&task, turns, files).await
}

/// Checks the selected installation without modifying it.
#[command(trust = trusted)]
pub async fn agent_cli_update_check(
    host: &Host,
    window: &str,
    provider: String,
    request: RequestId,
) -> IdeResult<AgentCliUpdateResult> {
    cli_update(host, window, provider, None, request).await
}

/// Installs a missing built-in CLI on the project host using the command shown in Agent Setup.
#[command(trust = trusted)]
pub async fn agent_cli_install(
    host: &Host,
    window: &str,
    provider: String,
    approved_command: String,
    request: RequestId,
) -> IdeResult<AgentCliInstallResult> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    let installing = Installing::begin(&provider)?;
    let cancel = host.begin_project_request(window, request);
    let projects = host.projects();
    let result = blocking(move || {
        let _installing = installing;
        let result = project.agents.cli_install(&provider, &approved_command, &cancel)?;
        if result == AgentCliInstallResult::Installed {
            for project in projects {
                project.agents.reload_providers();
            }
        }
        Ok(result)
    })
    .await;
    host.end_request(request);
    result
}

/// Installs the exact version offered if the selected installation still matches.
#[command(trust = trusted)]
pub async fn agent_cli_update(
    host: &Host,
    window: &str,
    provider: String,
    offer: AgentCliOffer,
    request: RequestId,
) -> IdeResult<AgentCliUpdateResult> {
    cli_update(host, window, provider, Some(offer), request).await
}

/// Removes the IDE-managed CLI prefix for a built-in agent so it falls back to PATH.
#[command(trust = trusted)]
pub async fn agent_cli_remove_managed(host: &Host, window: &str, provider: String) -> IdeResult<()> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    let installing = Installing::begin(&provider)?;
    let projects = host.projects();
    blocking(move || {
        let _installing = installing;
        project.agents.cli_remove_managed(&provider)?;
        for project in projects {
            project.agents.reload_providers();
        }
        Ok(())
    })
    .await
}

async fn cli_update(
    host: &Host,
    window: &str,
    provider: String,
    offer: Option<AgentCliOffer>,
    request: RequestId,
) -> IdeResult<AgentCliUpdateResult> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    let installing = offer.as_ref().map(|_| Installing::begin(&provider)).transpose()?;
    let cancel = host.begin_project_request(window, request);
    let projects = host.projects();
    let result = blocking(move || {
        let _installing = installing;
        let result = project.agents.cli_update(&provider, offer.as_ref(), &cancel)?;
        if matches!(result, AgentCliUpdateResult::Updated { .. }) {
            for project in projects {
                project.agents.reload_providers();
            }
        }
        Ok(result)
    })
    .await;
    host.end_request(request);
    result
}

/// What the agent reports about itself when it starts (no session: no MCP servers, hooks
/// or sign-in run). Remembered until `refresh`.
#[command(trust = trusted)]
pub async fn agent_probe(host: &Host, window: &str, provider: String, refresh: bool) -> IdeResult<AgentProbe> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    host.check_agent_gateway(&project.agents, &provider)?;
    project.agents.probe(&provider, refresh).await
}

/// Reads the running session's context categories without sending a prompt.
#[command(trust = trusted)]
pub async fn agent_context_usage(host: &Host, window: &str, task: String) -> IdeResult<AgentContextUsage> {
    host.require_trust(window)?;
    host.project(window)?.agents.context_usage(&task).await
}

/// Stops the task's current turn, or with `subagent` only that subagent's work.
#[command(trust = always)]
pub fn agent_cancel(host: &Host, window: &str, task: String, subagent: Option<String>) -> IdeResult<()> {
    if let Some(mgr) = cross_window_swarm_task_manager(host, window, &task, false)? {
        return mgr.cancel(&task, subagent);
    }
    host.automations.route_cancel(host, window, task, subagent)
}

/// Resumes an interrupted task with a continuation turn (or immediately wakes a task waiting
/// in the transient network outage retry loop).
#[command(trust = trusted)]
pub async fn agent_resume_task(host: &Host, window: &str, task: String) -> IdeResult<()> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.resume(&task)).await
}

/// Resumes all interrupted tasks in the project and returns their IDs.
#[command(trust = trusted)]
pub async fn agent_resume_all_interrupted(host: &Host, window: &str) -> IdeResult<Vec<String>> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.resume_all_interrupted()).await
}

/// Clears a task's interrupted state without sending a continuation prompt.
#[command(trust = always)]
pub async fn agent_dismiss_interrupted(host: &Host, window: &str, task: String) -> IdeResult<()> {
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.dismiss_interrupted(&task)).await
}

/// Marks a task as read (`unread = false`) when viewed by the user.
#[command(trust = always)]
pub async fn agent_mark_read(host: &Host, window: &str, task: String) -> IdeResult<()> {
    let agents = match host.automations.authorized_local_manager(host, window, &task, false)? {
        Some(mgr) => mgr,
        None => host.project(window)?.agents.clone(),
    };
    host.blocking(move || agents.mark_read(&task)).await
}

/// Overrides the recovery / network auto-retry window (`None` = global default,
/// `Some(0)` = Off / Ask, `Some(minutes)` = override) for `task`.
#[command(trust = trusted)]
pub async fn agent_set_recovery_window(host: &Host, window: &str, task: String, minutes: Option<u32>) -> IdeResult<()> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.set_recovery_window(&task, minutes)).await
}

/// Arms or clears the one-shot auto-resume flag on active/interrupted tasks before window close.
#[command(trust = trusted)]
pub async fn agent_set_auto_resume_once(host: &Host, window: &str, tasks: Vec<String>, enabled: bool) -> IdeResult<()> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || {
        agents.set_auto_resume_once(&tasks, enabled);
        Ok(())
    })
    .await
}

/// Wakes any task waiting in the transient network outage loop so reachability is probed now.
#[command(trust = always)]
pub fn agent_poke_network(host: &Host, window: &str) -> IdeResult<()> {
    host.project(window)?.agents.poke_network();
    Ok(())
}

/// Reconciles interrupted tasks once per `AgentManager` incarnation according to the user's
/// recovery policy and safety guardrails.
#[command(trust = trusted)]
pub async fn agent_reconcile_interrupted(host: &Host, window: &str) -> IdeResult<AgentRecoveryReport> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || Ok(agents.reconcile_interrupted())).await
}

/// Stops one of the task's background tasks.
#[command(trust = always)]
pub async fn agent_stop_background(host: &Host, window: &str, task: String, background: String) -> IdeResult<()> {
    host.automations.route_stop_background(host, window, task, background).await
}

/// Answers a permission request; `option: null` cancels it.
#[command(trust = trusted)]
pub fn agent_respond(
    host: &Host,
    window: &str,
    task: String,
    permission: u32,
    option: Option<String>,
) -> IdeResult<()> {
    host.require_trust_if_project(window)?;
    host.automations.route_respond(host, window, task, permission, option)
}

#[command(trust = always)]
pub fn agent_archive(host: &Host, window: &str, task: String) -> IdeResult<()> {
    match host.automations.authorized_local_manager(host, window, &task, false)? {
        Some(mgr) => mgr.archive(&task),
        None => host.project(window)?.agents.archive(&task),
    }
}

#[command(trust = always)]
pub fn agent_unarchive(host: &Host, window: &str, task: String) -> IdeResult<()> {
    match host.automations.authorized_local_manager(host, window, &task, false)? {
        Some(mgr) => mgr.unarchive(&task),
        None => host.project(window)?.agents.unarchive(&task),
    }
}

#[command(trust = trusted)]
pub fn agent_rename(host: &Host, window: &str, task: String, title: String) -> IdeResult<()> {
    host.require_trust_if_project(window)?;
    match host.automations.authorized_local_manager(host, window, &task, true)? {
        Some(mgr) => mgr.rename(&task, &title),
        None => {
            host.require_trust(window)?;
            host.project(window)?.agents.rename(&task, &title)
        }
    }
}

/// Renames every attempt and judge in comparison batch `batch_id`. A blank title restores the
/// batch's original automatic title.
#[command(trust = trusted)]
pub async fn agent_rename_batch(host: &Host, window: &str, batch_id: String, title: String) -> IdeResult<()> {
    host.require_trust(window)?;
    let agents = host.project(window)?.agents.clone();
    host.blocking(move || agents.rename_batch(&batch_id, &title)).await
}

/// `delete_session`: also move the agent CLI's own record of the session to the trash.
#[command(trust = trusted)]
pub async fn agent_delete(
    host: &Host,
    window: &str,
    task: String,
    remove_worktree: bool,
    delete_session: Option<bool>,
) -> IdeResult<()> {
    host.require_trust_if_project(window)?;
    let delete_session = delete_session.unwrap_or(false);
    match host.automations.authorized_local_manager(host, window, &task, true)? {
        Some(mgr) => mgr.delete(&task, remove_worktree, delete_session).await,
        None => {
            host.require_trust(window)?;
            host.project(window)?.agents.delete(&task, remove_worktree, delete_session).await
        }
    }
}

/// Summary returned after clearing one coding agent's sessions, conversation context,
/// and optionally its authored shared memories from DuckDB.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentClearOutcome {
    pub provider: String,
    pub removed_sessions: u32,
    pub removed_context_sessions: u32,
    pub removed_memories: u32,
}

/// Independently clears all sessions (`thoughtworks.duckdb`) and vectorized conversation context
/// (`agent-context.duckdb`), and optionally shared memories authored by this agent (`memory.duckdb`),
/// for a single `provider`.
///
/// When `all_projects` is `true`, clears across every project stored in DuckDB;
/// otherwise clears only for the calling window's project. Workspace files and git branches are kept.
#[command(trust = trusted)]
pub async fn agent_clear_provider(
    host: &Host,
    window: &str,
    provider: String,
    all_projects: Option<bool>,
    include_memory: Option<bool>,
) -> IdeResult<AgentClearOutcome> {
    let provider = provider.trim().to_owned();
    if provider.is_empty() {
        return Err(IdeError::invalid("provider id must not be empty"));
    }
    let all_projects = all_projects.unwrap_or(false);
    let include_memory = include_memory.unwrap_or(false);

    let scoped_project_key: Option<String> = if all_projects {
        host.require_trust_if_project(window)?;
        None
    } else {
        host.require_trust(window)?;
        let project = host.project(window)?;
        let canonical = dunce::canonicalize(&project.root).unwrap_or_else(|_| project.root.clone());
        Some(ide_store::project_key(&canonical))
    };

    // 1. Stop live processes and clear in-memory sessions in open windows (emitting `AgentEvent::Removed`).
    let mut removed_in_memory = 0usize;
    if all_projects {
        for project in host.projects() {
            if !project.light {
                removed_in_memory += project.agents.clear_provider(&provider)?;
            }
        }
    } else if let Ok(project) = host.project(window) {
        removed_in_memory += project.agents.clear_provider(&provider)?;
    }

    // 2. Sweep remaining persisted sessions (`thoughtworks.duckdb`), context vectors (`agent-context.duckdb`),
    //    and optional authored memories (`memory.duckdb`).
    let app_store = ide_store::app_store(&host.data_dir);
    let mem_store = ide_store::memory_store(&host.data_dir);
    let context_repo = host.agent_context().clone();
    let provider_for_db = provider.clone();
    let project_key_for_db = scoped_project_key.clone();
    let (db_sessions, db_context, db_memories) = host
        .blocking(move || {
            let db_sessions = ide_store::sessions::SessionsRepo::delete_by_provider(
                &app_store,
                &provider_for_db,
                project_key_for_db.as_deref(),
            )
            .map_err(|e| IdeError::internal(format!("clearing agent sessions failed: {e}")))?;

            let db_context = context_repo
                .delete_provider(&provider_for_db, project_key_for_db.as_deref())
                .map_err(|e| IdeError::internal(format!("clearing agent context failed: {e}")))?;

            let db_memories = if include_memory {
                let mem_repo = ide_store::memory::MemoryRepo::new(mem_store);
                let mut count = mem_repo
                    .delete_by_author(&provider_for_db, project_key_for_db.as_deref())
                    .map_err(|e| IdeError::internal(format!("clearing agent memories failed: {e}")))?;
                if provider_for_db.eq_ignore_ascii_case("thought-agent") {
                    count += mem_repo
                        .delete_by_author("thoughtworker", project_key_for_db.as_deref())
                        .map_err(|e| IdeError::internal(format!("clearing agent memories failed: {e}")))?;
                }
                count
            } else {
                0
            };

            Ok((db_sessions, db_context, db_memories))
        })
        .await?;

    if db_memories > 0 {
        host.notify_memory_changed();
    }

    Ok(AgentClearOutcome {
        provider,
        removed_sessions: (removed_in_memory + db_sessions) as u32,
        removed_context_sessions: db_context as u32,
        removed_memories: db_memories as u32,
    })
}

/// The task's changed files as `view` compares them (without: since it started).
#[command(trust = trusted)]
pub async fn agent_changes(
    host: &Host,
    window: &str,
    task: String,
    view: Option<AgentChangesView>,
) -> IdeResult<Vec<AgentChange>> {
    host.require_trust(window)?;
    let agents = &host.project(window)?.agents;
    match view.unwrap_or_default() {
        AgentChangesView::SinceStart => agents.changes(&task).await,
        AgentChangesView::Group => Ok(agents.grouped_changes(&task).await?.uncommitted),
        AgentChangesView::LastTurn => agents.turn_changes(&task).await,
    }
}

/// The task's uncommitted changes and the commits made since it started.
#[command(trust = trusted)]
pub async fn agent_grouped_changes(host: &Host, window: &str, task: String) -> IdeResult<AgentChanges> {
    host.require_trust(window)?;
    host.project(window)?.agents.grouped_changes(&task).await
}

/// Content of `path` as `view` compares it (without: when the task started), the left side of its diff.
#[command(trust = trusted)]
pub async fn agent_base_text(
    host: &Host,
    window: &str,
    task: String,
    path: IpcPath,
    view: Option<AgentChangesView>,
) -> IdeResult<Option<String>> {
    host.require_trust(window)?;
    host.project(window)?.agents.base_text(&task, path.into_path_buf(), view.unwrap_or_default()).await
}

/// Rollback: the task's changed files among `paths` (all without) back as `view` compares them.
#[command(trust = trusted)]
pub async fn agent_rollback_changes(
    host: &Host,
    window: &str,
    task: String,
    paths: Option<Vec<String>>,
    view: Option<AgentChangesView>,
) -> IdeResult<()> {
    host.require_trust(window)?;
    host.project(window)?.agents.rollback_changes(&task, paths, view.unwrap_or_default()).await
}

/// Accept: copies a worktree task's changed files among `paths` (all without) into the
/// local checkout, uncommitted; files the checkout changed itself are left alone and reported.
#[command(trust = trusted)]
pub async fn agent_accept_changes(
    host: &Host,
    window: &str,
    task: String,
    paths: Option<Vec<String>>,
) -> IdeResult<AgentAcceptOutcome> {
    host.require_trust(window)?;
    host.project(window)?.agents.accept_changes(&task, paths).await
}

/// Undo Accept: puts back the bytes `agent_accept_changes` replaced in the local checkout,
/// leaving untouched any file edited by the user afterwards.
#[command(trust = trusted)]
pub async fn agent_unaccept_changes(host: &Host, window: &str, task: String) -> IdeResult<AgentAcceptOutcome> {
    host.require_trust(window)?;
    host.project(window)?.agents.unaccept_changes(&task).await
}

/// Swaps accepted changes in the local checkout from `from_task` to `to_task`.
#[command(trust = trusted)]
pub async fn agent_swap_accepted_changes(
    host: &Host,
    window: &str,
    from_task: String,
    to_task: String,
    paths: Option<Vec<String>>,
) -> IdeResult<AgentAcceptOutcome> {
    host.require_trust(window)?;
    host.project(window)?.agents.swap_accepted_changes(&from_task, &to_task, paths).await
}

type McpServerMap = std::collections::BTreeMap<String, ide_core::settings::AgentMcpServer>;

/// Legacy user MCP values in [`AgentSecrets`]. Current settings in both scopes
/// keep immutable keychain references so revisions and undo retain their values.
const USER_MCP_VALUES: &str = "mcp/user/";

/// Every environment variable and header value of `map`, by its key in [`AgentSecrets`].
fn mcp_values(map: &mut McpServerMap) -> Vec<(String, &mut String)> {
    let part = |s: &str| s.replace('%', "%25").replace('/', "%2F");
    let mut values = Vec::new();
    for (server, cfg) in map.iter_mut() {
        for (kind, entries) in [("env", &mut cfg.env), ("header", &mut cfg.headers)] {
            for (name, value) in entries.iter_mut() {
                values.push((format!("{USER_MCP_VALUES}{}/{kind}/{}", part(server), part(name)), value));
            }
        }
    }
    values
}

/// Fills in the saved values. A value written in the settings file wins: an empty one stands for the saved one.
fn fill_mcp_values(secrets: &AgentSecrets, map: &mut McpServerMap) {
    for (key, value) in mcp_values(map) {
        if value.is_empty()
            && let Some(saved) = secrets.get(&key)
        {
            *value = saved;
        }
    }
}

/// Imports legacy user MCP values into the settings store's immutable secret references.
pub fn move_user_mcp_values(host: &Host) {
    let original = host.global_settings.effective().agents.mcp_servers;
    let mut user = original.clone();
    fill_mcp_values(&host.agent_secrets, &mut user);
    if user != original
        && let Err(e) = persist_mcp_map(host, None, McpScope::User, &user)
    {
        tracing::warn!("MCP servers: could not migrate legacy user values: {}", e.message);
    }
}

fn mcp_maps(host: &Host, window: &str) -> (McpServerMap, McpServerMap, Option<std::sync::Arc<crate::Project>>) {
    move_user_mcp_values(host);
    let mut user = host.global_settings.effective().agents.mcp_servers;
    fill_mcp_values(&host.agent_secrets, &mut user);
    let project = host.project(window).ok().filter(|p| !p.light);
    let workspace = project
        .as_ref()
        .map(|p| p.settings.layer(ide_workspace::settings::SettingsScope::Project).agents.mcp_servers)
        .unwrap_or_default();
    (user, workspace, project)
}

fn persist_mcp_map(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
    scope: McpScope,
    map: &McpServerMap,
) -> IdeResult<()> {
    let value = if map.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::to_value(map).map_err(|e| IdeError::invalid(e.to_string()))?
    };
    let event = IdeEvent::SettingsChanged { key: "agents.mcpServers".into() };
    match scope {
        McpScope::User => {
            host.global_settings.set(ide_workspace::settings::SettingsScope::Global, "agents.mcpServers", value)?;
            // Only retire the mutable legacy keys after the reference-bearing layer commits.
            for key in host.agent_secrets.keys(USER_MCP_VALUES) {
                host.agent_secrets.delete(&key);
            }
            for p in host.projects() {
                p.settings.reload();
                p.agents.notify_mcp_servers_changed();
                p.sink.emit(event.clone());
            }
        }
        McpScope::Workspace => {
            let p = project.ok_or_else(|| IdeError::invalid("Open a project to configure workspace MCP servers"))?;
            p.settings.set(ide_workspace::settings::SettingsScope::Project, "agents.mcpServers", value)?;
            p.agents.notify_mcp_servers_changed();
            p.sink.emit(event);
        }
    }
    Ok(())
}

fn update_mcp_maps<F>(host: &Host, window: &str, approve: &[String], f: F) -> IdeResult<Vec<McpServer>>
where
    F: FnOnce(&mut McpServerMap, &mut McpServerMap, Option<&std::path::Path>) -> Result<Vec<String>, String>,
{
    let (mut user, mut workspace, project) = mcp_maps(host, window);
    let prev_user = user.clone();
    let prev_workspace = workspace.clone();
    let project_root = project.as_ref().map(|p| p.root.as_path());
    let extra_approved = f(&mut user, &mut workspace, project_root).map_err(IdeError::invalid)?;
    if workspace != prev_workspace {
        persist_mcp_map(host, project.as_ref(), McpScope::Workspace, &workspace)?;
    }
    if user != prev_user {
        persist_mcp_map(host, project.as_ref(), McpScope::User, &user)?;
    }
    // Fingerprint the committed references, not plaintext that storage replaces with a reference.
    let (user, workspace, _) = mcp_maps(host, window);
    if let Some(p) = &project {
        for name in approve.iter().chain(extra_approved.iter()) {
            if let Some(server) = workspace.get(name.as_str()) {
                host.mcp_approvals.approve(&p.root, name, server)?;
            }
        }
    }
    Ok(listed(host, project.as_ref(), &user, workspace))
}

/// Workspace servers the user hasn't turned on in Settings are listed as off: agents don't start them.
fn listed(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
    user: &McpServerMap,
    workspace: McpServerMap,
) -> Vec<McpServer> {
    let raw_workspace = workspace.clone();
    let workspace = match project {
        Some(p) => host.mcp_approvals.apply(&p.root, workspace),
        None => workspace,
    };
    let mut out = ide_agent::mcp::servers_from_settings(user, &workspace);
    if let Some(p) = project {
        for srv in &mut out {
            if srv.scope == McpScope::Workspace
                && let Some(raw) = raw_workspace.get(&srv.name)
            {
                srv.unapproved = !host.mcp_approvals.approved(&p.root, &srv.name, raw);
            }
        }
    }
    let plug_policy = host_plugins_policy(host, project.map(|p| p.as_ref()));
    let home = host.home_dir();
    let plug_states = ide_agent::plugins::resolve_plugins(
        ide_agent::plugins::discover_plugins(&plug_policy.workspace_roots, home.as_deref()),
        &plug_policy,
        Some(&*host.agent_secrets),
    );
    let projected = ide_agent::plugins::projected_mcp_servers(
        &plug_states,
        &plug_policy,
        home.as_deref(),
        Some(&*host.agent_secrets),
    );
    ide_agent::mcp::merge_projected_servers(out, projected)
}

/// The MCP servers agent sessions of the project at `root` get: the user's, values filled in, and
/// the project's the user turned on.
pub(crate) fn session_mcp_servers(
    settings: &ide_workspace::SettingsStore,
    approvals: &crate::trust::McpServerApprovals,
    secrets: &AgentSecrets,
    root: &std::path::Path,
) -> Vec<McpServer> {
    use ide_workspace::settings::SettingsScope;
    let mut user = settings.layer(SettingsScope::Global).agents.mcp_servers;
    fill_mcp_values(secrets, &mut user);
    let raw_workspace = settings.layer(SettingsScope::Project).agents.mcp_servers;
    let workspace = approvals.apply(root, raw_workspace.clone());
    let mut out = ide_agent::mcp::servers_from_settings(&user, &workspace);
    for srv in &mut out {
        if srv.scope == McpScope::Workspace
            && let Some(raw) = raw_workspace.get(&srv.name)
        {
            srv.unapproved = !approvals.approved(root, &srv.name, raw);
        }
    }
    out
}

fn default_driver_for_provider(provider_id: &str) -> &'static str {
    match provider_id {
        "thought-agent" => "thought-agent",
        "claude" => "claude",
        "codex" => "codex",
        "copilot" => "copilot",
        "cursor" => "cursor",
        "antigravity" => "antigravity",
        "nova" => "nova",
        _ => "acp",
    }
}

fn classify_access_tool_group(name: &str, plugin_id: Option<&str>) -> &'static str {
    if name.starts_with(ide_agent::browser_pro::TOOL_PREFIX) {
        return "browser";
    }
    if plugin_id.is_some() {
        return "plugin";
    }
    if name.starts_with("memory_") {
        return "memory";
    }
    if name.starts_with("wiki_") {
        return "wiki";
    }
    if name.starts_with("agent_") {
        return "multiAgent";
    }
    if name.starts_with("macos_ui_") {
        return "macosUi";
    }
    if name.starts_with("xdebug_") {
        return "debug";
    }
    if name.starts_with("devcontainer_") {
        return "devcontainer";
    }
    if name.contains("automation") || name == "schedule_next_run" {
        return "automations";
    }
    if name.starts_with("db_") {
        return "database";
    }
    if name.starts_with("http_") {
        return "http";
    }
    if name.starts_with("git_") || name == "get_repositories" {
        return "vcs";
    }
    if matches!(
        name,
        "get_symbol_info"
            | "find_references"
            | "get_call_hierarchy"
            | "search_symbol"
            | "rename_refactoring"
            | "check_files"
            | "get_file_problems"
            | "get_project_problems"
            | "build_project"
    ) {
        return "symbols";
    }
    if name.starts_with("run_")
        || name.starts_with("execute_")
        || matches!(
            name,
            "get_run_status"
                | "send_run_input"
                | "stop_run"
                | "list_runs"
                | "wait_for_run"
                | "read_run_output"
                | "get_run_configurations"
        )
    {
        return "shell";
    }
    if matches!(
        name,
        "get_current_file" | "get_all_open_file_paths" | "open_file_in_editor" | "reformat_file" | "optimize_imports"
    ) {
        return "editors";
    }
    if name.starts_with("search_") || name.starts_with("find_files") {
        return "search";
    }
    if matches!(
        name,
        "get_workspace_roots"
            | "read_file"
            | "get_file_text_by_path"
            | "write_file"
            | "create_new_file"
            | "replace_text_in_file"
            | "apply_patch"
            | "list_dir"
            | "list_directory_tree"
    ) {
        return "files";
    }
    "other"
}

fn skill_source_label(source: AgentSkillSource) -> &'static str {
    match source {
        AgentSkillSource::Workspace => "workspace",
        AgentSkillSource::User => "user",
        AgentSkillSource::Plugin => "plugin",
        AgentSkillSource::ClaudeWorkspace => "claudeWorkspace",
        AgentSkillSource::ClaudeUser => "claudeUser",
        AgentSkillSource::GithubWorkspace => "githubWorkspace",
        AgentSkillSource::CopilotUser => "copilotUser",
        AgentSkillSource::CodexWorkspace => "codexWorkspace",
        AgentSkillSource::CodexUser => "codexUser",
        AgentSkillSource::CursorWorkspace => "cursorWorkspace",
        AgentSkillSource::CursorUser => "cursorUser",
    }
}

fn is_native_skill_for_driver(driver: &str, source: AgentSkillSource) -> bool {
    match driver {
        "claude" => matches!(source, AgentSkillSource::ClaudeWorkspace | AgentSkillSource::ClaudeUser),
        "codex" => matches!(source, AgentSkillSource::CodexWorkspace | AgentSkillSource::CodexUser),
        _ => false,
    }
}

/// Returns the real, live inventory of Tools, MCP servers, and Skills actually injected by
/// ThoughtWorks for `provider_id` in the current window (never hardcoded guesses).
#[command(trust = always)]
pub async fn agent_access_inventory(
    host: &Host,
    window: &str,
    provider_id: String,
    driver: Option<String>,
    env: Option<std::collections::BTreeMap<String, String>>,
) -> IdeResult<AgentAccessInventory> {
    let project = host.project(window).ok().filter(|p| !p.light);
    let provider_record =
        project.as_ref().and_then(|p| p.agents.providers().into_iter().find(|item| item.id == provider_id));
    let effective_driver = driver
        .filter(|d| !d.trim().is_empty())
        .or_else(|| provider_record.as_ref().map(|p| p.driver.clone()))
        .unwrap_or_else(|| default_driver_for_provider(&provider_id).to_owned());

    let effective_env: Vec<(String, String)> = match env {
        Some(map) => map.into_iter().collect(),
        None => provider_record
            .as_ref()
            .map(|p| p.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default(),
    };
    let disabled_tools = ide_agent::parse_disabled_list(&effective_env, ide_agent::AGENT_DISABLED_TOOLS_ENV);
    let disabled_mcps = ide_agent::parse_disabled_list(&effective_env, ide_agent::AGENT_DISABLED_MCPS_ENV);
    let disabled_skills = ide_agent::parse_disabled_list(&effective_env, ide_agent::AGENT_DISABLED_SKILLS_ENV);

    let nova_external =
        effective_driver == "nova" && effective_env.iter().any(|(k, v)| k == "NOVA_BASE_URL" && !v.trim().is_empty());
    let supports_builtin_mcp_only = effective_driver == "nova" && !nova_external;
    let (supports_mcp, supports_http_sse) = match effective_driver.as_str() {
        "claude" | "copilot" | "cursor" | "antigravity" | "acp" => (true, true),
        "codex" => (true, false),
        "nova" | "thought-agent" => (false, false),
        _ => (true, true),
    };
    let supports_skills =
        matches!(effective_driver.as_str(), "claude" | "codex" | "copilot" | "thought-agent" | "nova");
    let builtin_mcp_enabled = host.global_settings.effective().mcp_server.enabled;
    let trusted = project.as_ref().is_none_or(|p| p.is_trusted());
    let root = project.as_ref().map(|p| p.root.clone()).unwrap_or_default();

    // Live plugin MCP tools on ThoughtWorks' built-in MCP server (and ThoughtAgent's PluginMcpBridge).
    let mut plugin_mcp_entries: Vec<(String, String, ide_mcp::Tool)> = Vec::new();
    let mut plugin_tool_origin: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
    if let Some(plugins) = host.plugin_host() {
        let plugin_names: std::collections::HashMap<String, String> = plugins
            .registered_mcp_plugins(&root)
            .into_iter()
            .map(|summary| (summary.plugin_id, summary.plugin_name))
            .collect();
        for (plugin_id, _short_name, tool) in plugins.mcp_tools(&root) {
            if !trusted && !tool.read_only {
                continue;
            }
            let plugin_name = plugin_names.get(&plugin_id).cloned().unwrap_or_else(|| plugin_id.clone());
            plugin_tool_origin.insert(tool.name.clone(), (plugin_id.clone(), plugin_name.clone()));
            plugin_mcp_entries.push((plugin_id, plugin_name, tool));
        }
    }

    // Live ThoughtWorks built-in IDE MCP tools (matching `crate::mcp::Registry::tools`).
    let mut ide_mcp_tools: Vec<ide_mcp::Tool> =
        crate::mcp::builtin_tool_metadata().into_iter().filter(|t| trusted || t.read_only).collect();
    for (_, _, tool) in &plugin_mcp_entries {
        ide_mcp_tools.push(tool.clone());
    }

    // 1. Live injected MCP servers.
    let mut mcps: Vec<AgentAccessMcpItem> = Vec::new();
    if supports_mcp || supports_builtin_mcp_only {
        if builtin_mcp_enabled {
            mcps.push(AgentAccessMcpItem {
                id: ide_agent::mcp::BUILTIN_MCP_NAME.to_owned(),
                label: "ThoughtWorks".to_owned(),
                scope: "builtin".to_owned(),
                transport: if supports_builtin_mcp_only { "streamable".to_owned() } else { "stdio".to_owned() },
                builtin: true,
                tool_count: Some(ide_mcp_tools.len() as u32),
                disabled: disabled_mcps.contains(ide_agent::mcp::BUILTIN_MCP_NAME),
            });
        }
    }
    if supports_mcp {
        let (user, workspace, proj_opt) = mcp_maps(host, window);
        let configured = listed(host, proj_opt.as_ref(), &user, workspace);
        let ordered = configured
            .iter()
            .filter(|s| s.scope == McpScope::Workspace)
            .chain(configured.iter().filter(|s| s.scope == McpScope::User));
        let mut seen = HashSet::new();
        let mut extra_mcps = Vec::new();
        for srv in ordered {
            if srv.unapproved || !srv.enabled {
                continue;
            }
            if !ide_agent::mcp::matches_agent(&srv.agents, &provider_id) {
                continue;
            }
            let transport_ok = match srv.transport {
                McpTransport::Stdio => srv.command.as_deref().is_some_and(|c| !c.trim().is_empty()),
                McpTransport::Http | McpTransport::Sse => {
                    supports_http_sse && srv.url.as_deref().is_some_and(|u| !u.trim().is_empty())
                }
            };
            if !transport_ok || !seen.insert(srv.name.clone()) {
                continue;
            }
            let scope = match srv.scope {
                McpScope::User => "user",
                McpScope::Workspace => "workspace",
            };
            let transport = match srv.transport {
                McpTransport::Stdio => "stdio",
                McpTransport::Http => "http",
                McpTransport::Sse => "sse",
            };
            extra_mcps.push(AgentAccessMcpItem {
                id: srv.name.clone(),
                label: srv.name.clone(),
                scope: scope.to_owned(),
                transport: transport.to_owned(),
                builtin: false,
                tool_count: None,
                disabled: disabled_mcps.contains(&srv.name),
            });
        }
        extra_mcps.sort_by(|a, b| a.label.cmp(&b.label));
        mcps.extend(extra_mcps);
    }

    // 2. Live injected Tools.
    let builtin_mcp_active_for_agent = (supports_mcp || supports_builtin_mcp_only)
        && builtin_mcp_enabled
        && !disabled_mcps.contains(ide_agent::mcp::BUILTIN_MCP_NAME);
    let receives_builtin_tools = effective_driver == "thought-agent" || builtin_mcp_active_for_agent;
    let mut tools: Vec<AgentAccessToolItem> = Vec::new();
    if effective_driver == "thought-agent" {
        let mut seen = HashSet::new();
        for (name, description) in ide_agent::thought_agent_builtin_tools() {
            if !seen.insert(name.clone()) {
                continue;
            }
            tools.push(AgentAccessToolItem {
                group: classify_access_tool_group(&name, None).to_owned(),
                disabled: disabled_tools.contains(&name),
                id: name.clone(),
                label: name,
                description,
                source_label: "ThoughtWorks".to_owned(),
                builtin: true,
                plugin_id: None,
            });
        }
        // ThoughtWorker also bridges all built-in IDE MCP tools + plugin MCP tools in-process.
        for tool in &ide_mcp_tools {
            if !seen.insert(tool.name.clone()) {
                continue;
            }
            let (plugin_id, source_label) = match plugin_tool_origin.get(&tool.name) {
                Some((pid, pname)) => (Some(pid.clone()), pname.clone()),
                None => (None, "ThoughtWorks".to_owned()),
            };
            tools.push(AgentAccessToolItem {
                group: classify_access_tool_group(&tool.name, plugin_id.as_deref()).to_owned(),
                disabled: disabled_tools.contains(&tool.name),
                id: tool.name.clone(),
                label: tool.name.clone(),
                description: tool.description.clone(),
                source_label,
                builtin: true,
                plugin_id,
            });
        }
    } else if builtin_mcp_active_for_agent {
        let mut seen = HashSet::new();
        for tool in &ide_mcp_tools {
            if !seen.insert(tool.name.clone()) {
                continue;
            }
            let (plugin_id, source_label) = match plugin_tool_origin.get(&tool.name) {
                Some((pid, pname)) => (Some(pid.clone()), pname.clone()),
                None => (None, "ThoughtWorks".to_owned()),
            };
            tools.push(AgentAccessToolItem {
                group: classify_access_tool_group(&tool.name, plugin_id.as_deref()).to_owned(),
                disabled: disabled_tools.contains(&tool.name),
                id: tool.name.clone(),
                label: tool.name.clone(),
                description: tool.description.clone(),
                source_label,
                builtin: true,
                plugin_id,
            });
        }
    }

    // 3. Live staged/delivered Skills.
    let skills: Vec<AgentAccessSkillItem> = if supports_skills {
        let policy = host_skills_policy(host, project.as_deref());
        let home = dirs::home_dir();
        let driver_for_skills = effective_driver.clone();
        let disabled_skills_for_task = disabled_skills.clone();
        tokio::task::spawn_blocking(move || {
            let resolved = ide_agent::skills::resolve(
                ide_agent::skills::discover_skills_with_plugins(
                    &policy.workspace_roots,
                    home.as_deref(),
                    &policy.plugin_dirs,
                ),
                None,
                &policy.workspace,
                &policy.user,
                policy.workspace_trusted,
            );
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for state in resolved {
                let file_name = state.skill.path.0.file_name().and_then(|n| n.to_str());
                if file_name == Some("skills") && !state.skill.valid {
                    continue;
                }
                let active = match driver_for_skills.as_str() {
                    "claude" | "thought-agent" | "nova" => {
                        state.mode == AgentSkillMode::Auto
                            || (state.mode == AgentSkillMode::SlashOnly && state.skill.user_invocable)
                    }
                    "codex" | "copilot" => state.mode == AgentSkillMode::Auto,
                    _ => false,
                };
                if !active || !seen.insert(state.skill.name.clone()) {
                    continue;
                }
                let delivery = if is_native_skill_for_driver(&driver_for_skills, state.skill.source) {
                    "native"
                } else {
                    "staged"
                };
                out.push(AgentAccessSkillItem {
                    id: state.skill.name.clone(),
                    label: state.skill.name.clone(),
                    source: skill_source_label(state.skill.source).to_owned(),
                    builtin: state.skill.source == AgentSkillSource::Plugin,
                    delivery: delivery.to_owned(),
                    mode: state.mode,
                    disabled: disabled_skills_for_task.contains(&state.skill.name),
                });
            }
            out.sort_by(|a, b| a.label.cmp(&b.label));
            out
        })
        .await
        .map_err(|e| IdeError::internal(e.to_string()))?
    } else {
        Vec::new()
    };

    Ok(AgentAccessInventory {
        provider_id,
        driver: effective_driver,
        supports_mcp,
        builtin_mcp_enabled,
        receives_builtin_tools,
        supports_skills,
        tools,
        mcps,
        skills,
    })
}

/// Lists configured and discovered MCP servers across User, Workspace, Plugin, and Built-In scopes.
#[command(trust = always)]
pub fn agent_mcp_list(host: &Host, window: &str) -> IdeResult<Vec<McpServer>> {
    // Configured servers of the User and Workspace database settings layers.
    let (user, workspace, project) = mcp_maps(host, window);
    Ok(listed(host, project.as_ref(), &user, workspace))
}

/// Creates or updates a User or Workspace MCP server and returns the updated list.
#[command(trust = always)]
pub fn agent_mcp_save(host: &Host, window: &str, input: McpServerInput) -> IdeResult<Vec<McpServer>> {
    // A Workspace server saved here is one the user turned on.
    let approve: Vec<String> =
        (input.scope == McpScope::Workspace).then(|| input.name.trim().to_owned()).into_iter().collect();
    update_mcp_maps(host, window, &approve, |user, workspace, project_root| {
        ide_agent::mcp::apply_save(user, workspace, project_root.is_some(), input).map(|()| Vec::new())
    })
}

/// Parses and saves one or more MCP servers from a pasted JSON snippet (`{"mcpServers": {...}}` or
/// single server object).
#[command(trust = always)]
pub fn agent_mcp_save_json(
    host: &Host,
    window: &str,
    scope: McpScope,
    raw_json: String,
    fallback_name: Option<String>,
    agents: Vec<String>,
) -> IdeResult<Vec<McpServer>> {
    // Workspace servers explicitly saved here by the user are approved.
    update_mcp_maps(host, window, &[], |user, workspace, project_root| {
        let saved = ide_agent::mcp::apply_save_json(
            user,
            workspace,
            project_root.is_some(),
            scope,
            &raw_json,
            fallback_name.as_deref(),
            agents,
        )?;
        Ok(if scope == McpScope::Workspace { saved } else { Vec::new() })
    })
}

/// Enables or disables an MCP server and returns the updated list.
#[command(trust = always)]
pub fn agent_mcp_set_enabled(host: &Host, window: &str, id: String, enabled: bool) -> IdeResult<Vec<McpServer>> {
    let approve: Vec<String> = ide_agent::mcp::parse_server_id(&id)
        .filter(|(scope, _)| enabled && *scope == McpScope::Workspace)
        .map(|(_, name)| name.to_owned())
        .into_iter()
        .collect();
    update_mcp_maps(host, window, &approve, |user, workspace, _| {
        ide_agent::mcp::apply_set_enabled(user, workspace, &id, enabled).map(|_| Vec::new())
    })
}

/// Removes a User or Workspace MCP server and returns the updated list.
#[command(trust = always)]
pub fn agent_mcp_remove(host: &Host, window: &str, id: String) -> IdeResult<Vec<McpServer>> {
    update_mcp_maps(host, window, &[], |user, workspace, _| {
        ide_agent::mcp::apply_remove(user, workspace, &id).map(|_| Vec::new())
    })
}

/// Copies MCP servers from `.mcp.json` and `.vscode/mcp.json` into the workspace settings once.
#[command(trust = always)]
pub fn agent_mcp_import(host: &Host, window: &str) -> IdeResult<Vec<McpServer>> {
    // They stay off until the user turns them on.
    update_mcp_maps(host, window, &[], |_, workspace, project_root| {
        let root = project_root.ok_or_else(|| "Open a project to import workspace MCP servers".to_string())?;
        ide_agent::mcp::apply_import(workspace, root);
        Ok(Vec::new())
    })
}

/// Discovers external MCP configuration files on disk (CLI user configs + workspace `.mcp.json`).
#[command(trust = always)]
pub async fn agent_mcp_discover_sources(host: &Host, window: &str) -> IdeResult<Vec<McpExternalSource>> {
    let project_root = host.project(window).ok().filter(|p| !p.light).map(|p| p.root.clone());
    let home = dirs::home_dir();
    tokio::task::spawn_blocking(move || {
        ide_agent::mcp::discover_external_sources(home.as_deref(), project_root.as_deref())
    })
    .await
    .map_err(|e| IdeError::internal(e.to_string()))
}

/// Imports selected servers from discovered external MCP configuration files into User or Workspace scope.
#[command(trust = always)]
pub async fn agent_mcp_import_selected(
    host: &Host,
    window: &str,
    scope: McpScope,
    selections: Vec<McpImportSelection>,
    overwrite: bool,
) -> IdeResult<Vec<McpServer>> {
    // Imported Workspace entries remain unapproved (disabled) until the user explicitly enables them.
    let home = dirs::home_dir();
    update_mcp_maps(host, window, &[], move |user, workspace, project_root| {
        ide_agent::mcp::apply_import_selected(
            user,
            workspace,
            home.as_deref(),
            project_root,
            scope,
            &selections,
            overwrite,
        )?;
        Ok(Vec::new())
    })
}

/// Searches or lists MCP servers from an open MCP Registry (`v0.1` / `v0`).
/// When `registry_url` is omitted or blank, uses `agents.mcpRegistryUrl` or GitHub's MCP Registry.
#[command(trust = always)]
pub async fn agent_mcp_registry_search(
    host: &Host,
    registry_url: Option<String>,
    query: Option<String>,
    cursor: Option<String>,
    limit: Option<u32>,
    request: RequestId,
) -> IdeResult<McpRegistryPage> {
    let effective_url =
        registry_url.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).or_else(|| {
            let configured = host.global_settings.effective().agents.mcp_registry_url;
            let trimmed = configured.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
    let cancel = host.begin_request(request);
    let search_path = ide_core::tool_path::search_path();
    let res = blocking(move || {
        let fetcher = ide_agent::mcp_registry::HttpMcpRegistryFetcher::new(&search_path)?;
        ide_agent::mcp_registry::search_registry(
            &fetcher,
            effective_url.as_deref(),
            query.as_deref(),
            cursor.as_deref(),
            limit,
            &search_path,
            &cancel,
        )
    })
    .await;
    host.end_request(request);
    res
}

/// Tests an MCP server by connecting (`initialize`) and listing its tools (`tools/list`).
#[command(trust = trusted)]
pub async fn agent_mcp_test(host: &Host, window: &str, id: String) -> IdeResult<McpProbeResult> {
    host.require_trust(window)?;
    let (user, workspace, project) = mcp_maps(host, window);
    let (scope, name) = ide_agent::mcp::parse_server_id(&id)
        .ok_or_else(|| IdeError::not_found(format!("MCP server `{id}` not found")))?;
    let server = match scope {
        McpScope::User => user.get(name),
        McpScope::Workspace => workspace.get(name),
    }
    .cloned()
    .ok_or_else(|| IdeError::not_found(format!("MCP server `{name}` not found")))?;
    if scope == McpScope::Workspace {
        let p = project.as_ref().ok_or_else(|| IdeError::invalid("Open a project to test workspace MCP servers"))?;
        if !host.mcp_approvals.approved(&p.root, name, &server) {
            return Err(IdeError::invalid("Enable this workspace MCP server first before testing it"));
        }
    }
    let cwd = project.as_ref().map(|p| p.root.clone()).or_else(dirs::home_dir).unwrap_or_else(std::env::temp_dir);
    match server.transport {
        McpTransport::Stdio => Ok(ide_agent::mcp::probe_stdio_server(&server, &cwd).await),
        McpTransport::Http | McpTransport::Sse => {
            Ok(probe_http_mcp_server(&server, &ide_core::proxy_settings::proxy()).await)
        }
    }
}

async fn probe_http_mcp_server(
    server: &ide_core::settings::AgentMcpServer,
    proxy: &ide_core::proxy_settings::ProxySettings,
) -> McpProbeResult {
    let started = std::time::Instant::now();
    let elapsed_ms = || u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
    let Some(url) = server.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) else {
        return McpProbeResult {
            ok: false,
            server_name: None,
            server_version: None,
            protocol_version: None,
            tools: Vec::new(),
            duration_ms: elapsed_ms(),
            error: Some("URL is empty".into()),
        };
    };
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/json, text/event-stream"),
    );
    let vault = ide_ssh::secrets::SecretReferences::new("mcp");
    for (k, v) in &server.headers {
        let resolved = match ide_ssh::secrets::SecretRef::parse(v) {
            Some(reference) => match vault.resolve(&reference) {
                Ok(val) => val,
                Err(e) => {
                    return McpProbeResult {
                        ok: false,
                        server_name: None,
                        server_version: None,
                        protocol_version: None,
                        tools: Vec::new(),
                        duration_ms: elapsed_ms(),
                        error: Some(e.message),
                    };
                }
            },
            None => v.clone(),
        };
        if let (Ok(name), Ok(val)) =
            (reqwest::header::HeaderName::from_bytes(k.as_bytes()), reqwest::header::HeaderValue::from_str(&resolved))
        {
            headers.insert(name, val);
        }
    }
    let client = match ide_http::client::build(proxy) {
        Ok(c) => c,
        Err(e) => {
            return McpProbeResult {
                ok: false,
                server_name: None,
                server_version: None,
                protocol_version: None,
                tools: Vec::new(),
                duration_ms: elapsed_ms(),
                error: Some(format!("HTTP client error: {}", e.message)),
            };
        }
    };

    // The shared client has no MCP headers or 12 s limit of its own. The protocol's headers win over the
    // configured ones, as they did over the client's default headers.
    let post = |client: &reqwest::Client, url: &str, session_id: Option<&str>| {
        let mut headers = headers.clone();
        headers.insert(reqwest::header::CONTENT_TYPE, reqwest::header::HeaderValue::from_static("application/json"));
        if let Some(value) = session_id.and_then(|sid| reqwest::header::HeaderValue::from_str(sid).ok()) {
            headers.insert("mcp-session-id", value);
        }
        client.post(url).headers(headers).timeout(std::time::Duration::from_secs(12))
    };
    let post_rpc = |session_id: Option<String>, body: serde_json::Value| {
        let client = client.clone();
        let url = url.to_owned();
        async move {
            let req = post(&client, &url, session_id.as_deref()).body(body.to_string());
            let resp = req
                .send()
                .await
                .map_err(|e| format!("Request to `{url}` failed: {}", ide_http::client::describe(&e.without_url())))?;
            let status = resp.status();
            let next_session =
                resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(str::to_owned).or(session_id);
            let text = resp.text().await.map_err(|e| format!("Failed reading response: {e}"))?;
            if !status.is_success() {
                let detail = text.trim();
                let msg = if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {}", detail.chars().take(240).collect::<String>())
                };
                return Err(msg);
            }
            Ok((next_session, parse_mcp_http_response(&text)?))
        }
    };

    let init_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "ThoughtWorks", "version": env!("CARGO_PKG_VERSION") },
        }
    });

    let (session_id, init_res) = match post_rpc(None, init_req).await {
        Ok(v) => v,
        Err(err) => {
            return McpProbeResult {
                ok: false,
                server_name: None,
                server_version: None,
                protocol_version: None,
                tools: Vec::new(),
                duration_ms: elapsed_ms(),
                error: Some(err),
            };
        }
    };

    // Best-effort `notifications/initialized` + `tools/list`.
    let not_req = post(&client, url, session_id.as_deref()).body(
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {},
        })
        .to_string(),
    );
    let _ = not_req.send().await;

    let tools_res = post_rpc(
        session_id,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        }),
    )
    .await
    .map(|(_, v)| v)
    .unwrap_or_else(|_| serde_json::json!({}));

    ide_agent::mcp::parse_probe_payloads(&init_res, &tools_res, elapsed_ms())
}

fn parse_mcp_http_response(body: &str) -> Result<serde_json::Value, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(serde_json::json!({}));
    }
    if let Ok(msg) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(err) = msg.get("error") {
            let em = err.get("message").and_then(serde_json::Value::as_str).unwrap_or("JSON-RPC error");
            return Err(em.to_owned());
        }
        return Ok(msg.get("result").cloned().unwrap_or(msg));
    }
    // Streamable HTTP SSE frames (`data: {...}`).
    for line in trimmed.lines() {
        if let Some(rest) = line.strip_prefix("data:")
            && let Ok(msg) = serde_json::from_str::<serde_json::Value>(rest.trim())
            && (msg.get("result").is_some() || msg.get("error").is_some())
        {
            if let Some(err) = msg.get("error") {
                let em = err.get("message").and_then(serde_json::Value::as_str).unwrap_or("JSON-RPC error");
                return Err(em.to_owned());
            }
            return Ok(msg.get("result").cloned().unwrap_or(msg));
        }
    }
    Err("Unexpected non-JSON MCP response".into())
}

/// Updates per-session MCP server enable/disable overrides on `task`.
#[command(trust = always)]
pub fn agent_set_mcp_overrides(
    host: &Host,
    window: &str,
    task: String,
    overrides: std::collections::BTreeMap<String, bool>,
) -> IdeResult<AgentTask> {
    host.project(window)?.agents.set_mcp_overrides(&task, overrides)
}

/// Checks authentication, subscription tier, auth methods, and live quota for a native agent provider.
#[command(trust = always)]
pub async fn agent_auth_status(host: &Host, window: &str, provider: String) -> IdeResult<ide_agent::AgentAuthStatus> {
    let agents = host.project(window)?.agents.clone();
    agents.auth_status(&provider).await
}

/// Starts in-IDE authentication (e.g. Google OAuth) for a native agent provider.
#[command(trust = always)]
pub async fn agent_authenticate(
    host: &Host,
    window: &str,
    provider: String,
    method_id: String,
) -> IdeResult<ide_agent::AgentAuthStatus> {
    let agents = host.project(window)?.agents.clone();
    agents.authenticate(&provider, &method_id).await
}

/// Signs out of a native agent provider from inside the IDE.
#[command(trust = always)]
pub async fn agent_logout(host: &Host, window: &str, provider: String) -> IdeResult<()> {
    let agents = host.project(window)?.agents.clone();
    agents.logout(&provider).await
}

/// Refreshes and broadcasts live usage limits / quota for a native agent provider.
#[command(trust = always)]
pub async fn agent_refresh_limits(
    host: &Host,
    window: &str,
    provider: String,
) -> IdeResult<Vec<ide_agent::AgentLimit>> {
    let agents = host.project(window)?.agents.clone();
    agents.refresh_limits(&provider).await
}

/// Updates per-session skill modes on `task`.
#[command(trust = always)]
pub fn agent_set_skill_overrides(
    host: &Host,
    window: &str,
    task: String,
    overrides: std::collections::BTreeMap<String, AgentSkillMode>,
) -> IdeResult<AgentTask> {
    host.project(window)?.agents.set_skill_overrides(&task, overrides)
}

/// Updates per-session memory overrides (auto-memory mode and per-entry modes) on `task`.
#[command(trust = always)]
pub fn agent_set_memory_overrides(
    host: &Host,
    window: &str,
    task: String,
    overrides: AgentMemoryOverrides,
) -> IdeResult<AgentTask> {
    host.project(window)?.agents.set_memory_overrides(&task, overrides)
}

/// Updates ThoughtWorker's per-session dispatchable agents & return contract policy on `task`.
#[command(trust = always)]
pub fn agent_set_dispatch_policy(
    host: &Host,
    window: &str,
    task: String,
    policy: ThoughtDispatchPolicy,
) -> IdeResult<AgentTask> {
    host.project(window)?.agents.set_dispatch_policy(&task, policy)
}

fn resolve_skills_with_host_plugins(
    policy: &SkillsPolicy,
    plug_policy: &ide_agent::plugins::PluginsPolicy,
    home: Option<&std::path::Path>,
    secrets: Option<&dyn ide_agent::EnvSecrets>,
) -> Vec<AgentSkillState> {
    let plug_states = ide_agent::plugins::resolve_plugins(
        ide_agent::plugins::discover_plugins(&policy.workspace_roots, home),
        plug_policy,
        secrets,
    );
    let projected = ide_agent::plugins::projected_skill_roots(&plug_states, None);
    ide_agent::skills::resolve(
        ide_agent::skills::discover_skills_with_indexed_files(
            &policy.workspace_roots,
            home,
            &policy.plugin_dirs,
            &projected,
            &policy.indexed_skill_files,
        ),
        None,
        &policy.workspace,
        &policy.user,
        policy.workspace_trusted,
    )
}

/// Every skill discovered in the project, the user's folders and enabled plugins, with
/// the mode a session runs it with (without any session's own overrides).
#[command(trust = always)]
pub async fn agent_skills_list(host: &Host, window: &str) -> IdeResult<Vec<AgentSkillState>> {
    let project = host.project(window).ok().filter(|p| !p.light);
    let policy = host_skills_policy(host, project.as_deref());
    let plug_policy = host_plugins_policy(host, project.as_deref());
    let home = host.home_dir();
    let secrets = host.agent_secrets.clone();
    blocking(move || Ok(resolve_skills_with_host_plugins(&policy, &plug_policy, home.as_deref(), Some(&*secrets))))
        .await
}

/// Sets how `name` may run in `scope`, in the settings file of that scope, and returns the
/// updated list. `SKILL.md` files are never touched; the default `auto` removes the entry.
#[command(trust = always)]
pub fn agent_skills_set_mode(
    host: &Host,
    window: &str,
    name: String,
    scope: McpScope,
    mode: AgentSkillMode,
) -> IdeResult<Vec<AgentSkillState>> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(IdeError::invalid("a skill needs a name"));
    }
    let project = host.project(window).ok().filter(|p| !p.light);
    let (mut user, mut workspace) = skills_maps(host, project.as_ref());
    match scope {
        McpScope::User => {
            let changed = if mode == AgentSkillMode::Auto {
                user.remove(&name).is_some()
            } else {
                user.insert(name, AgentSkillPolicy { mode }).map(|p| p.mode) != Some(mode)
            };
            if changed {
                persist_skills_map(host, None, scope, &user)?;
            }
        }
        McpScope::Workspace => {
            let map =
                workspace.as_mut().ok_or_else(|| IdeError::invalid("Open a project to configure workspace skills"))?;
            let changed = if mode == AgentSkillMode::Auto {
                map.remove(&name).is_some()
            } else {
                map.insert(name, AgentSkillPolicy { mode }).map(|p| p.mode) != Some(mode)
            };
            if changed {
                let map = map.clone();
                persist_skills_map(host, project.as_ref(), scope, &map)?;
            }
        }
    }
    let policy = host_skills_policy(host, project.as_deref());
    let plug_policy = host_plugins_policy(host, project.as_deref());
    let home = host.home_dir();
    Ok(resolve_skills_with_host_plugins(&policy, &plug_policy, home.as_deref(), Some(&*host.agent_secrets)))
}

/// Resolves a GitHub `owner/repo[/path][@ref]` source and lists the `SKILL.md` skills in it.
#[command(trust = always)]
pub async fn agent_skills_browse(
    host: &Host,
    source: String,
    request: RequestId,
) -> IdeResult<RemoteSkillBrowseResult> {
    let cancel = host.begin_request(request);
    let search_path = ide_core::tool_path::search_path();
    let res = tokio::task::spawn_blocking(move || {
        let fetcher = ide_agent::skill_installer::GitHubHttpFetcher::new(&search_path)?;
        ide_agent::skill_installer::browse_skills(&fetcher, &source, &cancel)
    })
    .await
    .map_err(join_err);
    host.end_request(request);
    res?
}

/// Fetches one skill's `SKILL.md`, file list, and static security scan warnings before installation.
#[command(trust = always)]
pub async fn agent_skills_preview(
    host: &Host,
    window: &str,
    owner: String,
    repo: String,
    git_ref: String,
    subpath: String,
    request: RequestId,
) -> IdeResult<RemoteSkillPreview> {
    let cancel = host.begin_request(request);
    let ws_root = host.project(window).ok().filter(|p| !p.light).map(|p| p.root.clone());
    let home = dirs::home_dir();
    let search_path = ide_core::tool_path::search_path();
    let res = tokio::task::spawn_blocking(move || {
        let fetcher = ide_agent::skill_installer::GitHubHttpFetcher::new(&search_path)?;
        ide_agent::skill_installer::preview_skill(
            &fetcher,
            ide_agent::skill_installer::RepoRef { owner: &owner, repo: &repo, git_ref: &git_ref },
            &subpath,
            home.as_deref(),
            ws_root.as_deref(),
            &cancel,
        )
    })
    .await
    .map_err(join_err);
    host.end_request(request);
    res?
}

/// Installs the selected skill subtree into `~/.agents/skills` (User) or `<workspace>/.agents/skills` (Workspace).
#[command(trust = always)]
pub async fn agent_skills_install(
    host: &Host,
    window: &str,
    input: InstallRemoteSkillRequest,
    request: RequestId,
) -> IdeResult<Vec<AgentSkillState>> {
    let project = host.project(window).ok().filter(|p| !p.light);
    if input.scope == McpScope::Workspace {
        host.require_trust(window)?;
    }
    let ws_root = project.as_ref().map(|p| p.root.clone());
    let home = dirs::home_dir();
    let cancel = host.begin_request(request);
    let search_path = ide_core::tool_path::search_path();
    let install_home = home.clone();
    let install_ws = ws_root.clone();
    let res = tokio::task::spawn_blocking(move || {
        let fetcher = ide_agent::skill_installer::GitHubHttpFetcher::new(&search_path)?;
        ide_agent::skill_installer::install_skill(
            &fetcher,
            &input,
            install_home.as_deref(),
            install_ws.as_deref(),
            &cancel,
        )
    })
    .await
    .map_err(join_err);
    host.end_request(request);
    res??;

    let event = IdeEvent::SettingsChanged { key: "agents.skills".into() };
    for p in host.projects() {
        p.agents.notify_mcp_servers_changed();
        p.sink.emit(event.clone());
    }

    let policy = host_skills_policy(host, project.as_deref());
    let plug_policy = host_plugins_policy(host, project.as_deref());
    let secrets = host.agent_secrets.clone();
    blocking(move || Ok(resolve_skills_with_host_plugins(&policy, &plug_policy, home.as_deref(), Some(&*secrets))))
        .await
}

/// The user's and the workspace's skill policies (`[agents.skills.<name>]`).
fn skills_maps(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
) -> (std::collections::BTreeMap<String, AgentSkillPolicy>, Option<std::collections::BTreeMap<String, AgentSkillPolicy>>)
{
    let user = host.global_settings.effective().agents.skills.clone();
    let workspace =
        project.map(|p| p.settings.layer(ide_workspace::settings::SettingsScope::Project).agents.skills.clone());
    (user, workspace)
}

/// Saves `map` into its scope's settings and tells the windows.
fn persist_skills_map(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
    scope: McpScope,
    map: &std::collections::BTreeMap<String, AgentSkillPolicy>,
) -> IdeResult<()> {
    let value = if map.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::to_value(map).map_err(|e| IdeError::invalid(e.to_string()))?
    };
    let event = IdeEvent::SettingsChanged { key: "agents.skills".into() };
    match scope {
        McpScope::User => {
            host.global_settings.set(ide_workspace::settings::SettingsScope::Global, "agents.skills", value)?;
            for p in host.projects() {
                p.settings.reload();
                p.agents.notify_mcp_servers_changed();
                p.sink.emit(event.clone());
            }
        }
        McpScope::Workspace => {
            let p = project.ok_or_else(|| IdeError::invalid("Open a project to configure workspace skills"))?;
            p.settings.set(ide_workspace::settings::SettingsScope::Project, "agents.skills", value)?;
            p.agents.notify_mcp_servers_changed();
            p.sink.emit(event);
        }
    }
    Ok(())
}

/// Workspace folders to scan for skills: the project root plus any multi-repo workspace members.
pub(crate) fn workspace_skill_roots(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut roots = vec![root.to_path_buf()];
    if let Ok(Some(ws)) = ide_workspace::workspace::Workspace::load(root) {
        for member in ws.projects {
            if member.exists() && !roots.contains(&member) {
                roots.push(member);
            }
        }
    }
    roots
}

/// Non-ignored `SKILL.md` files currently known to `index`, used to discover deeply nested
/// workspace skills without walking the filesystem again.
pub(crate) fn indexed_skill_files(index: &ide_index::ProjectIndex) -> Vec<std::path::PathBuf> {
    let names = std::collections::HashSet::from([std::ffi::OsStr::new("SKILL.md")]);
    index.files_with_names(&names)
}

/// The skill policies a session of `project` (or global Settings without a project) resolves against.
fn host_skills_policy(host: &Host, project: Option<&crate::Project>) -> SkillsPolicy {
    match project {
        Some(project) => {
            let workspace_trusted = project.trusted.load(std::sync::atomic::Ordering::Acquire);
            let plugin_dirs = host
                .plugin_host()
                .map(|plugins| plugins.skill_dirs(Some(&project.root), workspace_trusted))
                .unwrap_or_default();
            SkillsPolicy {
                user: project.settings.layer(ide_workspace::settings::SettingsScope::Global).agents.skills.clone(),
                workspace: project
                    .settings
                    .layer(ide_workspace::settings::SettingsScope::Project)
                    .agents
                    .skills
                    .clone(),
                workspace_trusted,
                workspace_roots: workspace_skill_roots(&project.root),
                plugin_dirs,
                indexed_skill_files: indexed_skill_files(&project.index),
            }
        }
        None => {
            let plugin_dirs = host.plugin_host().map(|plugins| plugins.skill_dirs(None, true)).unwrap_or_default();
            SkillsPolicy {
                user: host.global_settings.effective().agents.skills.clone(),
                workspace: Default::default(),
                workspace_trusted: true,
                workspace_roots: Vec::new(),
                plugin_dirs,
                indexed_skill_files: Vec::new(),
            }
        }
    }
}

fn host_memory_policy(host: &Host, project: Option<&crate::Project>) -> ide_agent::memory::MemoryPolicy {
    match project {
        Some(project) => ide_agent::memory::MemoryPolicy {
            user: project.settings.layer(ide_workspace::settings::SettingsScope::Global).agents.memory.clone(),
            workspace: project.settings.layer(ide_workspace::settings::SettingsScope::Project).agents.memory.clone(),
            workspace_trusted: project.trusted.load(std::sync::atomic::Ordering::Acquire),
            workspace_roots: workspace_skill_roots(&project.root),
        },
        None => ide_agent::memory::MemoryPolicy {
            user: host.global_settings.effective().agents.memory.clone(),
            workspace: Default::default(),
            workspace_trusted: true,
            workspace_roots: Vec::new(),
        },
    }
}

fn memory_settings_layers(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
) -> (AgentMemorySettings, Option<AgentMemorySettings>) {
    let user = host.global_settings.effective().agents.memory.clone();
    let workspace =
        project.map(|p| p.settings.layer(ide_workspace::settings::SettingsScope::Project).agents.memory.clone());
    (user, workspace)
}

fn is_default_memory_settings(s: &AgentMemorySettings) -> bool {
    s.providers.is_empty()
}

fn persist_memory_settings(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
    scope: McpScope,
    settings: &AgentMemorySettings,
) -> IdeResult<()> {
    let value = if is_default_memory_settings(settings) {
        serde_json::Value::Null
    } else {
        serde_json::to_value(settings).map_err(|e| IdeError::invalid(e.to_string()))?
    };
    let event = IdeEvent::SettingsChanged { key: "agents.memory".into() };
    match scope {
        McpScope::User => {
            host.global_settings.set(ide_workspace::settings::SettingsScope::Global, "agents.memory", value)?;
            for p in host.projects() {
                p.settings.reload();
                p.agents.notify_mcp_servers_changed();
                p.sink.emit(event.clone());
            }
        }
        McpScope::Workspace => {
            let p = project.ok_or_else(|| IdeError::invalid("Open a project to configure workspace memory"))?;
            p.settings.set(ide_workspace::settings::SettingsScope::Project, "agents.memory", value)?;
            p.agents.notify_mcp_servers_changed();
            p.sink.emit(event);
        }
    }
    Ok(())
}

async fn current_memory_catalog(host: &Host, project: Option<&crate::Project>) -> IdeResult<AgentMemoryCatalog> {
    let policy = host_memory_policy(host, project);
    let plug_policy = host_plugins_policy(host, project);
    let home = host.home_dir();
    let secrets = host.agent_secrets.clone();
    blocking(move || {
        let plug_states = ide_agent::plugins::resolve_plugins(
            ide_agent::plugins::discover_plugins(&policy.workspace_roots, home.as_deref()),
            &plug_policy,
            Some(&*secrets),
        );
        let projected = ide_agent::plugins::projected_memory_entries(&plug_states);
        let entries =
            ide_agent::memory::discover_memories_with_plugins(&policy.workspace_roots, home.as_deref(), projected);
        Ok(ide_agent::memory::resolve_catalog(entries, None, &policy, home.as_deref()))
    })
    .await
}

/// Discovers every agent instruction file, path-scoped rule, and learned auto-memory note
/// with resolved modes and per-provider auto-memory statuses.
#[command(trust = always)]
pub async fn agent_memory_list(host: &Host, window: &str) -> IdeResult<AgentMemoryCatalog> {
    let project = host.project(window).ok().filter(|p| !p.light);
    current_memory_catalog(host, project.as_deref()).await
}

/// Sets the cross-session auto-memory policy for one `provider` in `scope`.
/// For native-config providers (Hermes), writes the agent's own config file directly.
#[command(trust = always)]
pub async fn agent_memory_set_auto(
    host: &Host,
    window: &str,
    scope: McpScope,
    provider: String,
    mode: AutoMemoryMode,
) -> IdeResult<AgentMemoryCatalog> {
    let raw_provider = provider.trim();
    if raw_provider.is_empty() {
        return Err(IdeError::invalid("a provider id is required to configure auto-memory"));
    }
    let project = host.project(window).ok().filter(|p| !p.light);
    let base = project.as_ref().map(|p| p.agents.base_provider_id(raw_provider));
    let resolved_provider = base.as_deref().unwrap_or(raw_provider);
    let supported = ide_agent::memory::supported_auto_memory_modes(resolved_provider);
    if supported.is_empty() {
        return Err(IdeError::invalid(format!("Auto-memory control is not supported for `{raw_provider}`")));
    }
    if !supported.contains(&mode) {
        return Err(IdeError::invalid(format!("Auto-memory mode `{mode:?}` is not supported for `{raw_provider}`")));
    }

    if ide_agent::memory::is_native_config_auto_memory(resolved_provider) {
        let provider_owned = resolved_provider.to_owned();
        let home = host.home_dir();
        blocking(move || {
            ide_agent::memory::set_hermes_auto_memory(&provider_owned, mode, home.as_deref()).map_err(IdeError::invalid)
        })
        .await?;
        let event = IdeEvent::SettingsChanged { key: "agents.memory".into() };
        for p in host.projects() {
            p.sink.emit(event.clone());
        }
        return current_memory_catalog(host, project.as_deref()).await;
    }

    let key = ide_agent::memory::provider_key(resolved_provider).to_owned();
    let (mut user, mut workspace) = memory_settings_layers(host, project.as_ref());
    let apply = |layer: &mut AgentMemorySettings| -> bool {
        if mode == AutoMemoryMode::Inherit {
            layer.providers.remove(&key).is_some()
        } else {
            let next = AgentProviderMemoryPolicy { auto_memory: mode };
            layer.providers.insert(key.clone(), next.clone()).as_ref() != Some(&next)
        }
    };
    match scope {
        McpScope::User => {
            if apply(&mut user) {
                persist_memory_settings(host, None, scope, &user)?;
            }
        }
        McpScope::Workspace => {
            let ws =
                workspace.as_mut().ok_or_else(|| IdeError::invalid("Open a project to configure workspace memory"))?;
            if apply(ws) {
                let updated = ws.clone();
                persist_memory_settings(host, project.as_ref(), scope, &updated)?;
            }
        }
    }
    current_memory_catalog(host, project.as_deref()).await
}

/// Creates a new instruction or path-scoped rule file on disk.
#[command(trust = always)]
pub async fn agent_memory_create(
    host: &Host,
    window: &str,
    input: CreateAgentMemoryInput,
) -> IdeResult<AgentMemoryCatalog> {
    let project = host.project(window).ok().filter(|p| !p.light);
    if input.scope == McpScope::Workspace {
        host.require_trust(window)?;
    }
    let ws_root = project.as_ref().map(|p| p.root.clone());
    let home = host.home_dir();
    blocking(move || {
        ide_agent::memory::create_memory(&input, ws_root.as_deref(), home.as_deref()).map_err(IdeError::invalid)
    })
    .await?;
    let event = IdeEvent::SettingsChanged { key: "agents.memory".into() };
    for p in host.projects() {
        p.agents.notify_mcp_servers_changed();
        p.sink.emit(event.clone());
    }
    current_memory_catalog(host, project.as_deref()).await
}

/// Promotes a learned auto-memory note into `<workspace>/AGENTS.md`.
#[command(trust = trusted)]
pub async fn agent_memory_promote(
    host: &Host,
    window: &str,
    input: PromoteAgentMemoryInput,
) -> IdeResult<AgentMemoryCatalog> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    let ws_root = project.root.clone();
    let roots = workspace_skill_roots(&ws_root);
    let home = host.home_dir();
    blocking(move || {
        let entries = ide_agent::memory::discover_memories(&roots, home.as_deref());
        ide_agent::memory::promote_memory(&input, &entries, &ws_root).map_err(IdeError::invalid)
    })
    .await?;
    let event = IdeEvent::SettingsChanged { key: "agents.memory".into() };
    for p in host.projects() {
        p.agents.notify_mcp_servers_changed();
        p.sink.emit(event.clone());
    }
    current_memory_catalog(host, Some(&project)).await
}

/// Deletes a writable memory entry (learned auto-memory note or OpenIDEA shared memory file).
#[command(trust = always)]
pub async fn agent_memory_delete(host: &Host, window: &str, id: String) -> IdeResult<AgentMemoryCatalog> {
    let project = host.project(window).ok().filter(|p| !p.light);
    if id.starts_with("workspace::") {
        host.require_trust(window)?;
    }
    let roots = project.as_ref().map(|p| workspace_skill_roots(&p.root)).unwrap_or_default();
    let home = host.home_dir();
    blocking(move || {
        let entries = ide_agent::memory::discover_memories(&roots, home.as_deref());
        ide_agent::memory::delete_memory(&id, &entries).map_err(IdeError::invalid)
    })
    .await?;
    let event = IdeEvent::SettingsChanged { key: "agents.memory".into() };
    for p in host.projects() {
        p.agents.notify_mcp_servers_changed();
        p.sink.emit(event.clone());
    }
    current_memory_catalog(host, project.as_deref()).await
}

/// Clears local auto-memory files for `provider` (`claude`, `codex`, or `hermes`).
#[command(trust = always)]
pub async fn agent_memory_reset_provider(host: &Host, window: &str, provider: String) -> IdeResult<AgentMemoryCatalog> {
    let project = host.project(window).ok().filter(|p| !p.light);
    let roots = project.as_ref().map(|p| workspace_skill_roots(&p.root)).unwrap_or_default();
    let home = host.home_dir();
    blocking(move || {
        ide_agent::memory::reset_provider_memory(&provider, &roots, home.as_deref()).map_err(IdeError::invalid)
    })
    .await?;
    let event = IdeEvent::SettingsChanged { key: "agents.memory".into() };
    for p in host.projects() {
        p.agents.notify_mcp_servers_changed();
        p.sink.emit(event.clone());
    }
    current_memory_catalog(host, project.as_deref()).await
}

fn host_plugins_policy(host: &Host, project: Option<&crate::Project>) -> ide_agent::plugins::PluginsPolicy {
    match project {
        Some(project) => ide_agent::plugins::PluginsPolicy {
            user: project.settings.layer(ide_workspace::settings::SettingsScope::Global).agents.plugins.clone(),
            workspace: project.settings.layer(ide_workspace::settings::SettingsScope::Project).agents.plugins.clone(),
            workspace_trusted: project.trusted.load(std::sync::atomic::Ordering::Acquire),
            workspace_roots: workspace_skill_roots(&project.root),
            approved_capabilities: host.plugin_approvals.snapshot(),
        },
        None => ide_agent::plugins::PluginsPolicy {
            user: host.global_settings.effective().agents.plugins.clone(),
            workspace: Default::default(),
            workspace_trusted: true,
            workspace_roots: Vec::new(),
            approved_capabilities: host.plugin_approvals.snapshot(),
        },
    }
}

fn plugins_settings_layers(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
) -> (AgentPluginSettings, Option<AgentPluginSettings>) {
    let user = host.global_settings.effective().agents.plugins.clone();
    let workspace =
        project.map(|p| p.settings.layer(ide_workspace::settings::SettingsScope::Project).agents.plugins.clone());
    (user, workspace)
}

fn is_default_plugin_settings(s: &AgentPluginSettings) -> bool {
    s.marketplaces.is_empty() && s.entries.is_empty()
}

fn persist_plugin_settings(
    host: &Host,
    project: Option<&std::sync::Arc<crate::Project>>,
    scope: McpScope,
    settings: &AgentPluginSettings,
) -> IdeResult<()> {
    let value = if is_default_plugin_settings(settings) {
        serde_json::Value::Null
    } else {
        serde_json::to_value(settings).map_err(|e| IdeError::invalid(e.to_string()))?
    };
    match scope {
        McpScope::User => {
            host.global_settings.set(ide_workspace::settings::SettingsScope::Global, "agents.plugins", value)?;
            for p in host.projects() {
                p.settings.reload();
                p.agents.notify_mcp_servers_changed();
                emit_plugin_projection_events(&p.sink);
            }
        }
        McpScope::Workspace => {
            let p = project.ok_or_else(|| IdeError::invalid("Open a project to configure workspace agent plugins"))?;
            p.settings.set(ide_workspace::settings::SettingsScope::Project, "agents.plugins", value)?;
            p.agents.notify_mcp_servers_changed();
            emit_plugin_projection_events(&p.sink);
        }
    }
    Ok(())
}

fn emit_plugin_projection_events(sink: &SharedSink) {
    for key in ["agents.plugins", "agents.skills", "agents.mcpServers", "agents.memory"] {
        sink.emit(IdeEvent::SettingsChanged { key: key.into() });
    }
}

async fn current_plugins_catalog(host: &Host, project: Option<&crate::Project>) -> IdeResult<AgentPluginCatalog> {
    let policy = host_plugins_policy(host, project);
    let home = host.home_dir();
    let secrets = host.agent_secrets.clone();
    blocking(move || {
        let discovered = ide_agent::plugins::discover_plugins(&policy.workspace_roots, home.as_deref());
        Ok(ide_agent::plugins::resolve_catalog(discovered, &policy, home.as_deref(), Some(&*secrets)))
    })
    .await
}

/// Lists all discovered agent plugin bundles, registered/discovered marketplaces, and projection counts.
#[command(trust = always)]
pub async fn agent_plugins_list(host: &Host, window: &str) -> IdeResult<AgentPluginCatalog> {
    let project = host.project(window).ok().filter(|p| !p.light);
    current_plugins_catalog(host, project.as_deref()).await
}

/// Enables or disables an installed plugin in that harness's native configuration.
#[command(trust = always)]
pub async fn agent_plugins_set_enabled(
    host: &Host,
    window: &str,
    id: String,
    scope: McpScope,
    enabled: bool,
    approve_capabilities: bool,
    capability_hash: Option<String>,
) -> IdeResult<AgentPluginCatalog> {
    let id = id.trim().to_owned();
    if id.is_empty() {
        return Err(IdeError::invalid("Plugin ID is required"));
    }
    let project = host.project(window).ok().filter(|p| !p.light);
    let project_root = project.as_ref().map(|p| p.root.clone());
    let policy = host_plugins_policy(host, project.as_deref());
    let home = host.home_dir();
    let lookup_id = id.clone();
    let home_for_discovery = home.clone();
    let found_plugin = blocking(move || {
        let discovered = ide_agent::plugins::discover_plugins(&policy.workspace_roots, home_for_discovery.as_deref());
        // Ids are owner-qualified and stable, so only an exact match may be toggled.
        Ok(discovered.into_iter().find(|p| p.scope == scope && p.id == lookup_id))
    })
    .await?;

    let plugin = found_plugin.ok_or_else(|| IdeError::not_found(format!("Plugin `{id}` not found")))?;
    if plugin.scope == McpScope::Workspace {
        host.require_trust(window)?;
    }
    let approval_key = ide_agent::plugins::capability_approval_key(&plugin);
    let already_approved = approval_key.as_ref().is_some_and(|key| host.plugin_approvals.snapshot().contains(key));
    if enabled && plugin.capabilities.requires_consent && !approve_capabilities && !already_approved {
        return Err(IdeError::invalid("Approve the plugin's executable capabilities before enabling it"));
    }
    if approve_capabilities && let Some(key) = approval_key {
        // Approve only the capabilities the user was shown; re-inspection may have found others.
        if capability_hash.as_deref() != plugin.capabilities.capability_hash.as_deref() {
            return Err(IdeError::invalid(
                "The plugin's executable capabilities changed since they were shown; review them again",
            ));
        }
        host.plugin_approvals.approve(key)?;
    }
    let plugin_for_write = plugin.clone();
    let home_for_write = home.clone();
    blocking(move || {
        ide_agent::plugins::set_plugin_enabled(
            &plugin_for_write,
            enabled,
            home_for_write.as_deref(),
            project_root.as_deref(),
        )
    })
    .await?;

    for p in host.projects() {
        p.agents.notify_mcp_servers_changed();
        emit_plugin_projection_events(&p.sink);
    }
    current_plugins_catalog(host, project.as_deref()).await
}

/// Registers a marketplace source (`owner/repo[#ref]`, GitHub URL, or local path) in `scope`.
#[command(trust = always)]
pub async fn agent_plugins_add_marketplace(
    host: &Host,
    window: &str,
    scope: McpScope,
    source: String,
) -> IdeResult<AgentPluginCatalog> {
    let clean = source.trim().to_owned();
    if clean.is_empty() {
        return Err(IdeError::invalid("Enter a marketplace repository or local path"));
    }
    if scope == McpScope::Workspace {
        host.require_trust(window)?;
    }
    let project = host.project(window).ok().filter(|p| !p.light);
    let (mut user, mut workspace) = plugins_settings_layers(host, project.as_ref());
    let target = match scope {
        McpScope::User => &mut user,
        McpScope::Workspace => {
            workspace.as_mut().ok_or_else(|| IdeError::invalid("Open a project to configure workspace marketplaces"))?
        }
    };
    if !target.marketplaces.iter().any(|m| m == &clean) {
        target.marketplaces.push(clean);
        let to_save = target.clone();
        persist_plugin_settings(host, project.as_ref(), scope, &to_save)?;
    }
    current_plugins_catalog(host, project.as_deref()).await
}

/// Removes a registered marketplace source from `scope`.
#[command(trust = always)]
pub async fn agent_plugins_remove_marketplace(
    host: &Host,
    window: &str,
    scope: McpScope,
    source: String,
) -> IdeResult<AgentPluginCatalog> {
    let clean = source.trim();
    if scope == McpScope::Workspace {
        host.require_trust(window)?;
    }
    let project = host.project(window).ok().filter(|p| !p.light);
    let (mut user, mut workspace) = plugins_settings_layers(host, project.as_ref());
    let target = match scope {
        McpScope::User => &mut user,
        McpScope::Workspace => {
            workspace.as_mut().ok_or_else(|| IdeError::invalid("Open a project to configure workspace marketplaces"))?
        }
    };
    let before = target.marketplaces.len();
    target.marketplaces.retain(|m| m != clean);
    if target.marketplaces.len() != before {
        let to_save = target.clone();
        persist_plugin_settings(host, project.as_ref(), scope, &to_save)?;
    }
    current_plugins_catalog(host, project.as_deref()).await
}

/// Browses installable plugins inside a marketplace (`owner/repo[#ref]`, GitHub URL, or local directory/manifest).
#[command(trust = always)]
pub async fn agent_plugins_browse_marketplace(
    host: &Host,
    window: &str,
    source: String,
    request: RequestId,
) -> IdeResult<AgentMarketplaceBrowseResult> {
    let cancel = host.begin_request(request);
    let ws_root = host.project(window).ok().filter(|p| !p.light).map(|p| p.root.clone());
    let home = host.home_dir();
    let search_path = ide_core::tool_path::search_path();
    let res = blocking(move || {
        let fetcher = ide_agent::skill_installer::GitHubHttpFetcher::new(&search_path)?;
        ide_agent::plugins::browse_marketplace(&fetcher, &source, home.as_deref(), ws_root.as_deref(), &cancel)
    })
    .await;
    host.end_request(request);
    res
}

/// Previews an agent plugin bundle from GitHub or a local folder before installation, scanning files and capabilities.
#[command(trust = always)]
pub async fn agent_plugins_preview(
    host: &Host,
    window: &str,
    source: String,
    subpath: Option<String>,
    marketplace: Option<String>,
    request: RequestId,
) -> IdeResult<AgentPluginPreview> {
    let cancel = host.begin_request(request);
    let ws_root = host.project(window).ok().filter(|p| !p.light).map(|p| p.root.clone());
    let home = host.home_dir();
    let search_path = ide_core::tool_path::search_path();
    let res = blocking(move || {
        let fetcher = ide_agent::skill_installer::GitHubHttpFetcher::new(&search_path)?;
        ide_agent::plugins::preview_plugin(
            &fetcher,
            &source,
            subpath.as_deref(),
            marketplace.as_deref(),
            home.as_deref(),
            ws_root.as_deref(),
            &cancel,
        )
    })
    .await;
    host.end_request(request);
    res
}

/// Atomically installs a previewed agent plugin into the selected harness's native plugin directory.
#[command(trust = always)]
pub async fn agent_plugins_install(
    host: &Host,
    window: &str,
    input: InstallAgentPluginRequest,
    request: RequestId,
) -> IdeResult<AgentPluginCatalog> {
    let project = host.project(window).ok().filter(|p| !p.light);
    if input.scope == McpScope::Workspace || input.source_kind == "local" {
        host.require_trust(window)?;
    }
    let ws_root = project.as_ref().map(|p| p.root.clone());
    let home = host.home_dir();
    let cancel = host.begin_request(request);
    let search_path = ide_core::tool_path::search_path();
    let req_clone = input.clone();
    let install_res = blocking(move || {
        let fetcher = ide_agent::skill_installer::GitHubHttpFetcher::new(&search_path)?;
        ide_agent::plugins::install_plugin(&fetcher, &req_clone, home.as_deref(), ws_root.as_deref(), &cancel)
    })
    .await;
    host.end_request(request);
    let (_, approval_key) = install_res?;
    if input.approve_capabilities
        && let Some(key) = approval_key
    {
        host.plugin_approvals.approve(key)?;
    }
    for p in host.projects() {
        p.agents.notify_mcp_servers_changed();
        emit_plugin_projection_events(&p.sink);
    }

    current_plugins_catalog(host, project.as_deref()).await
}

fn validate_project_root(root: &std::path::Path, requested: Option<&std::path::Path>) -> IdeResult<std::path::PathBuf> {
    let Some(requested) = requested else {
        return Ok(root.to_path_buf());
    };
    if !requested.is_absolute() {
        return Err(IdeError::invalid("Choose an absolute project root"));
    }
    let requested = dunce::canonicalize(requested)?;
    let window_root = dunce::canonicalize(root)?;
    if requested == window_root
        || ide_workspace::workspace::Workspace::load(root)?.is_some_and(|w| w.projects.contains(&requested))
    {
        return Ok(requested);
    }
    Err(IdeError::invalid("Agent project must be the window project or a workspace member"))
}

// ---------------------------------------------------------------------------
// Agent Automations & In-Session Schedules
// ---------------------------------------------------------------------------

fn host_label_for(remote: bool) -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| if remote { "Remote Server".into() } else { "Local Host".into() })
}

fn window_automation_scope(host: &Host, window: &str) -> (Option<Vec<std::path::PathBuf>>, bool) {
    if let Some(p) = host.project(window).ok().filter(|p| !p.light) {
        let trusted = host.trust.window_trusted(&p.root).unwrap_or(false);
        let mut roots = vec![dunce::canonicalize(&p.root).unwrap_or_else(|_| p.root.clone())];
        if let Ok(Some(ws)) = ide_workspace::workspace::Workspace::load(&p.root) {
            for member in ws.projects {
                let canon = dunce::canonicalize(&member).unwrap_or(member);
                if !roots.contains(&canon) {
                    roots.push(canon);
                }
            }
        }
        (Some(roots), trusted)
    } else {
        (Some(Vec::new()), true)
    }
}

fn require_window_trust_if_project(host: &Host, window: &str) -> IdeResult<()> {
    if let Some(p) = host.project(window).ok().filter(|p| !p.light) {
        p.require_trust()?;
    }
    Ok(())
}

fn ensure_window_owns_automation(host: &Host, window: &str, id: &str) -> IdeResult<AgentAutomation> {
    require_window_trust_if_project(host, window)?;
    let auto = host.automations.get(id).ok_or_else(|| IdeError::not_found(format!("unknown automation '{id}'")))?;
    let (allowed_roots, include_chat_only) = window_automation_scope(host, window);
    if let Some(roots) = allowed_roots {
        match &auto.workspace {
            AutomationWorkspace::ChatOnly if include_chat_only => {}
            AutomationWorkspace::ChatOnly => {
                return Err(IdeError::invalid("Trust the project before accessing automations"));
            }
            AutomationWorkspace::Project { root, .. } => {
                let cand = dunce::canonicalize(&root.0).unwrap_or_else(|_| root.0.clone());
                if !roots.contains(&cand) {
                    return Err(IdeError::invalid("Automation belongs to a different project"));
                }
            }
        }
    }
    Ok(auto)
}

fn ensure_window_owns_session_schedule(host: &Host, window: &str, id: &str) -> IdeResult<()> {
    host.require_trust(window)?;
    let (allowed_roots, _) = window_automation_scope(host, window);
    if let Some(roots) = allowed_roots {
        let schedules = host.automations.list_session_schedules_scoped(Some(&roots), None);
        if !schedules.iter().any(|s| s.id == id) {
            return Err(IdeError::not_found(format!("unknown session schedule '{id}'")));
        }
    }
    Ok(())
}

/// Returns the current project's automations, first page of run history, active session schedules,
/// and scheduler/boot-service status.
#[command(trust = always)]
pub async fn agent_automation_snapshot(
    host: &std::sync::Arc<Host>,
    window: &str,
    remote: bool,
) -> IdeResult<AutomationSnapshot> {
    let (allowed_roots, include_chat_only) = window_automation_scope(host, window);
    let h = host.clone();
    host.blocking(move || {
        Ok(h.automations.snapshot_scoped(
            &h,
            allowed_roots.as_deref(),
            include_chat_only,
            remote,
            host_label_for(remote),
        ))
    })
    .await
}

/// Creates or updates an [`AgentAutomation`]. Project-scoped automations require a trusted project.
#[command(trust = trusted)]
pub async fn agent_automation_save(
    host: &std::sync::Arc<Host>,
    window: &str,
    mut input: SaveAutomationInput,
) -> IdeResult<AgentAutomation> {
    require_window_trust_if_project(host, window)?;
    if let Some(existing_id) = input.id.as_deref() {
        let _ = ensure_window_owns_automation(host, window, existing_id)?;
    }
    if let AutomationWorkspace::Project { root, isolation, base, auto_clean_worktree } = input.workspace {
        let project = host.project(window).ok().filter(|p| !p.light);
        let validated = match &project {
            Some(p) => {
                p.require_trust()?;
                validate_project_root(&p.root, Some(&root.0))?
            }
            None => {
                if !host.trust.window_trusted(&root.0)? {
                    return Err(IdeError::invalid("Trust the project before creating an automation in it"));
                }
                dunce::canonicalize(&root.0)?
            }
        };
        input.workspace =
            AutomationWorkspace::Project { root: IpcPath(validated), isolation, base, auto_clean_worktree };
    }
    let h = host.clone();
    host.blocking(move || h.automations.save(&h, input)).await
}

/// Enables or pauses an automation schedule.
#[command(trust = trusted)]
pub async fn agent_automation_set_enabled(
    host: &std::sync::Arc<Host>,
    window: &str,
    id: String,
    enabled: bool,
) -> IdeResult<AgentAutomation> {
    let _ = ensure_window_owns_automation(host, window, &id)?;
    let h = host.clone();
    host.blocking(move || h.automations.set_enabled(&h, &id, enabled)).await
}

/// Pauses all enabled schedules (for the current window's project, or across all projects when `all_projects` is true).
#[command(trust = trusted)]
pub async fn agent_automation_pause_all(
    host: &std::sync::Arc<Host>,
    window: &str,
    all_projects: bool,
) -> IdeResult<u32> {
    require_window_trust_if_project(host, window)?;
    let (allowed_roots, include_chat_only) =
        if all_projects { (None, true) } else { window_automation_scope(host, window) };
    let h = host.clone();
    host.blocking(move || h.automations.pause_all_scoped(&h, allowed_roots.as_deref(), include_chat_only)).await
}

/// Deletes an automation and its run history entries.
#[command(trust = trusted)]
pub async fn agent_automation_delete(host: &std::sync::Arc<Host>, window: &str, id: String) -> IdeResult<()> {
    let _ = ensure_window_owns_automation(host, window, &id)?;
    let h = host.clone();
    host.blocking(move || h.automations.delete(&h, &id)).await
}

/// Immediately triggers a manual run of automation `id`.
#[command(trust = trusted)]
pub async fn agent_automation_run_now(
    host: &std::sync::Arc<Host>,
    window: &str,
    id: String,
) -> IdeResult<AutomationRun> {
    let _ = ensure_window_owns_automation(host, window, &id)?;
    host.automations.clone().run_now(host, &id).await
}

/// Lists paginated automation run history.
#[command(trust = always)]
pub async fn agent_automation_runs(
    host: &std::sync::Arc<Host>,
    window: &str,
    automation_id: Option<String>,
    cursor: Option<u32>,
    limit: Option<u32>,
) -> IdeResult<AutomationRunsPage> {
    let (allowed_roots, include_chat_only) = window_automation_scope(host, window);
    let h = host.clone();
    host.blocking(move || {
        Ok(h.automations.runs_scoped(
            allowed_roots.as_deref(),
            include_chat_only,
            automation_id.as_deref(),
            cursor,
            limit,
        ))
    })
    .await
}

/// Marks one run, one automation's runs, or all runs in the current window's scope as read.
#[command(trust = trusted)]
pub async fn agent_automation_mark_read(
    host: &std::sync::Arc<Host>,
    window: &str,
    run_id: Option<String>,
    automation_id: Option<String>,
) -> IdeResult<()> {
    require_window_trust_if_project(host, window)?;
    let (allowed_roots, include_chat_only) = window_automation_scope(host, window);
    let h = host.clone();
    host.blocking(move || {
        h.automations.mark_read_scoped(
            &h,
            allowed_roots.as_deref(),
            include_chat_only,
            run_id.as_deref(),
            automation_id.as_deref(),
        )
    })
    .await
}

/// Previews the next `count` firing timestamps (epoch ms) for a schedule trigger.
#[command(trust = always)]
pub async fn agent_automation_preview_schedule(
    host: &std::sync::Arc<Host>,
    trigger: AutomationTrigger,
    count: Option<u32>,
) -> IdeResult<Vec<f64>> {
    let h = host.clone();
    host.blocking(move || h.automations.preview_schedule(&trigger, count)).await
}

/// Exports automation `id` into portable `.automation.md` text.
#[command(trust = trusted)]
pub async fn agent_automation_export_markdown(
    host: &std::sync::Arc<Host>,
    window: &str,
    id: String,
) -> IdeResult<String> {
    let _ = ensure_window_owns_automation(host, window, &id)?;
    let h = host.clone();
    host.blocking(move || h.automations.export_markdown(&id)).await
}

/// Imports a `.automation.md` template into the current project (or as ChatOnly) with `enabled = false`.
#[command(trust = trusted)]
pub async fn agent_automation_import_markdown(
    host: &std::sync::Arc<Host>,
    window: &str,
    markdown: String,
    chat_only: bool,
    provider: String,
) -> IdeResult<AgentAutomation> {
    require_window_trust_if_project(host, window)?;
    let workspace = if chat_only {
        AutomationWorkspace::ChatOnly
    } else {
        host.require_trust(window)?;
        let project = host.project(window)?;
        AutomationWorkspace::Project {
            root: IpcPath(project.root.clone()),
            isolation: Isolation::Worktree,
            base: None,
            auto_clean_worktree: true,
        }
    };
    let h = host.clone();
    host.blocking(move || h.automations.import_markdown(&h, &markdown, workspace, provider)).await
}

/// Attaches a `Send Later` one-shot or `/loop` recurring schedule to an existing task session.
#[command(trust = trusted)]
pub async fn agent_session_schedule_create(
    host: &std::sync::Arc<Host>,
    window: &str,
    input: CreateSessionScheduleInput,
) -> IdeResult<SessionSchedule> {
    host.require_trust(window)?;
    let project = host.project(window)?;
    let root = project.root.clone();
    let h = host.clone();
    host.blocking(move || h.automations.create_session_schedule(&h, root, input)).await
}

/// Pauses or resumes an in-session `/loop` or `Send Later` schedule.
#[command(trust = trusted)]
pub async fn agent_session_schedule_set_paused(
    host: &std::sync::Arc<Host>,
    window: &str,
    id: String,
    paused: bool,
) -> IdeResult<SessionSchedule> {
    ensure_window_owns_session_schedule(host, window, &id)?;
    let h = host.clone();
    host.blocking(move || h.automations.set_session_schedule_paused(&h, &id, paused)).await
}

/// Sends a queued `Send Later` prompt or fires a `/loop` iteration immediately.
#[command(trust = trusted)]
pub async fn agent_session_schedule_run_now(host: &std::sync::Arc<Host>, window: &str, id: String) -> IdeResult<()> {
    ensure_window_owns_session_schedule(host, window, &id)?;
    host.automations.clone().run_session_schedule_now(host, &id).await
}

/// Cancels and deletes an in-session `Send Later` or `/loop` schedule.
#[command(trust = trusted)]
pub async fn agent_session_schedule_delete(host: &std::sync::Arc<Host>, window: &str, id: String) -> IdeResult<()> {
    ensure_window_owns_session_schedule(host, window, &id)?;
    let h = host.clone();
    host.blocking(move || h.automations.delete_session_schedule(&h, &id)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_history_previews_recent_messages_and_preserves_the_full_transcript() {
        use base64::Engine as _;
        use flate2::read::GzDecoder;

        let mut entries: Vec<_> = (0..40).map(|i| AgentEntry::Agent { text: i.to_string() }).collect();
        entries.push(AgentEntry::Agent { text: "好".repeat(3000) });
        entries.push(AgentEntry::Thought { text: "hidden details".into(), started_ms: None });
        let MobileConversation::Recent(messages) = mobile_conversation(&entries, true).unwrap() else {
            panic!("a long conversation should return recent messages first")
        };
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].text, "38");
        assert_eq!(messages[1].text, "39");
        assert_eq!(messages[2].text, format!("{}…", "好".repeat(2048)));
        for (history, recent) in [(&entries[..], false), (&entries[..1], true), (&entries[..0], true)] {
            let MobileConversation::Gzip(data) = mobile_conversation(history, recent).unwrap() else {
                panic!("expected a complete conversation")
            };
            let compressed = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
            let full: serde_json::Value = serde_json::from_reader(GzDecoder::new(compressed.as_slice())).unwrap();
            assert_eq!(full, serde_json::to_value(history).unwrap());
        }
    }

    #[tokio::test]
    async fn the_mcp_probe_goes_through_the_manual_proxy_and_keeps_its_headers() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let settings = ide_core::proxy_settings::ProxySettings {
            mode: ide_core::proxy_settings::ProxyMode::Manual,
            host: "127.0.0.1".into(),
            port: address.port(),
            ..Default::default()
        };
        let proxy = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if reader.read_line(&mut head).unwrap() == 0 {
                    break;
                }
            }
            let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            head
        });
        let server = ide_core::settings::AgentMcpServer {
            transport: McpTransport::Http,
            url: Some("http://mcp-target.invalid/mcp".into()),
            headers: [("X-Test".to_owned(), "1".to_owned())].into(),
            ..Default::default()
        };
        let result = probe_http_mcp_server(&server, &settings).await;
        assert!(!result.ok);
        // A probe that bypassed the proxy leaves it waiting in `accept`; a dummy connection releases it.
        let _ = std::net::TcpStream::connect(address);
        let head = proxy.join().unwrap().to_ascii_lowercase();
        assert!(head.starts_with("post http://mcp-target.invalid/mcp http/1.1"), "{head}");
        assert!(head.contains("accept: application/json, text/event-stream"), "{head}");
        assert!(head.contains("x-test: 1"), "{head}");
    }

    #[tokio::test]
    async fn mcp_protocol_headers_win_over_configured_ones_in_all_three_requests() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut heads = Vec::new();
            for reply in [
                r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"t","version":"1"}}}"#,
                "",
                r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#,
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut raw = Vec::new();
                let mut byte = [0u8; 1];
                while !raw.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    raw.push(byte[0]);
                }
                let head = String::from_utf8(raw).unwrap().to_ascii_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |value| value.trim().parse().unwrap());
                let mut body = vec![0u8; length];
                stream.read_exact(&mut body).unwrap();
                heads.push(head);
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nMcp-Session-Id: s1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    )
                    .as_bytes(),
                );
            }
            heads
        });
        let settings = ide_core::proxy_settings::ProxySettings {
            mode: ide_core::proxy_settings::ProxyMode::None,
            ..Default::default()
        };
        let server_config = ide_core::settings::AgentMcpServer {
            transport: McpTransport::Http,
            url: Some(format!("http://127.0.0.1:{port}/mcp")),
            headers: [
                ("Content-Type".to_owned(), "text/plain".to_owned()),
                ("Mcp-Session-Id".to_owned(), "configured".to_owned()),
                ("Accept".to_owned(), "text/x-configured".to_owned()),
            ]
            .into(),
            ..Default::default()
        };
        let result = probe_http_mcp_server(&server_config, &settings).await;
        assert!(result.ok, "{:?}", result.error);
        let heads = server.join().unwrap();
        let values = |head: &str, name: &str| -> Vec<String> {
            head.lines().filter_map(|line| line.strip_prefix(name)).map(|v| v.trim().to_owned()).collect()
        };
        for (i, head) in heads.iter().enumerate() {
            assert_eq!(values(head, "content-type:"), ["application/json"], "request {i}: {head}");
            assert_eq!(values(head, "accept:"), ["text/x-configured"], "request {i}: {head}");
            // The first request has no session yet, so the configured value stands.
            let session = if i == 0 { "configured" } else { "s1" };
            assert_eq!(values(head, "mcp-session-id:"), [session], "request {i}: {head}");
        }
    }

    #[test]
    fn an_agent_installs_once_at_a_time() {
        let first = Installing::begin("test-agent").unwrap();
        assert!(installing().contains("test-agent"));
        let again = Installing::begin("test-agent").err().unwrap();
        assert_eq!(again.kind, ErrorKind::AlreadyExists);
        let other = Installing::begin("test-other-agent").unwrap();
        drop(first);
        assert!(!installing().contains("test-agent"));
        drop(Installing::begin("test-agent").unwrap());
        drop(other);
    }

    #[test]
    fn agent_roots_are_exact_window_or_workspace_members() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        let member = tmp.path().join("member");
        let other = tmp.path().join("other");
        for dir in [&root, &member, &other, &member.join("child")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        assert_eq!(validate_project_root(&root, None).unwrap(), root);
        assert_eq!(validate_project_root(&root, Some(&root)).unwrap(), dunce::canonicalize(&root).unwrap());
        assert!(validate_project_root(&root, Some(&member)).is_err());
        ide_workspace::workspace::Workspace::save(&root, "Workspace", vec![member.clone()], true).unwrap();
        assert_eq!(validate_project_root(&root, Some(&member)).unwrap(), dunce::canonicalize(&member).unwrap());
        for rejected in [other, member.join("child"), member.join("../other"), "relative".into()] {
            assert!(validate_project_root(&root, Some(&rejected)).is_err(), "{rejected:?}");
        }
    }

    #[test]
    fn sessions_get_the_users_servers_and_the_projects_turned_on_ones() {
        ide_ssh::secrets::testing::use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let (config, root) = (tmp.path().join("config"), tmp.path().join("project"));
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(root.join(".thoughtworks")).unwrap();
        std::fs::write(config.join("settings.toml"), "[agents.mcpServers.shared]\ncommand = \"user-cmd\"\n").unwrap();
        std::fs::write(
            root.join(".thoughtworks/settings.toml"),
            "[agents.mcpServers.shared]\ncommand = \"project-cmd\"\n\n[agents.mcpServers.extra]\ncommand = \"extra\"\n",
        )
        .unwrap();
        let settings = ide_workspace::SettingsStore::load(&config, Some(&root));
        let approvals = crate::trust::McpServerApprovals::load(&tmp.path().join("data"));
        let secrets = AgentSecrets::new(&tmp.path().join("data"));
        let on = |servers: Vec<McpServer>| -> Vec<(McpScope, String, String)> {
            servers
                .into_iter()
                .filter(|s| s.enabled)
                .map(|s| (s.scope, s.name, s.command.unwrap_or_default()))
                .collect()
        };
        assert_eq!(
            on(session_mcp_servers(&settings, &approvals, &secrets, &root)),
            [(McpScope::User, "shared".to_owned(), "user-cmd".to_owned())]
        );

        // Legacy saved values reach the session; edits use the authoritative database layer.
        settings
            .set(
                ide_workspace::settings::SettingsScope::Global,
                "agents.mcpServers",
                serde_json::json!({
                    "keyed": { "command": "k", "env": { "TOKEN": "" } }
                }),
            )
            .unwrap();
        secrets.set("mcp/user/keyed/env/TOKEN", "saved-user").unwrap();
        settings.reload();
        let keyed = session_mcp_servers(&settings, &approvals, &secrets, &root);
        let keyed = keyed.iter().find(|s| s.name == "keyed").unwrap();
        assert_eq!(keyed.env[0].value, "saved-user");
        settings
            .set(
                ide_workspace::settings::SettingsScope::Global,
                "agents.mcpServers",
                serde_json::json!({
                    "shared": { "command": "user-cmd" }
                }),
            )
            .unwrap();

        let extra = settings.layer(ide_workspace::settings::SettingsScope::Project).agents.mcp_servers["extra"].clone();
        approvals.approve(&root, "extra", &extra).unwrap();
        assert!(on(session_mcp_servers(&settings, &approvals, &secrets, &root)).contains(&(
            McpScope::Workspace,
            "extra".to_owned(),
            "extra".to_owned()
        )));
        // Remembered across restarts, and only for this project.
        let reloaded = crate::trust::McpServerApprovals::load(&tmp.path().join("data"));
        assert!(reloaded.approved(&root, "extra", &extra));
        assert!(!reloaded.approved(&tmp.path().join("other"), "extra", &extra));
    }

    #[test]
    fn codex_signs_in_with_a_device_code_only_on_a_remote_host() {
        let args = |is_remote, id, args: &[&str]| {
            let mut args = args.iter().map(|a| (*a).to_owned()).collect();
            use_device_auth(is_remote, id, &mut args);
            args
        };
        assert_eq!(args(true, "codex", &["login"]), ["login", "--device-auth"]);
        assert_eq!(args(true, "codex-acp", &["login"]), ["login", "--device-auth"]);
        assert_eq!(args(false, "codex", &["login"]), ["login"]);
        assert_eq!(args(true, "copilot", &["login"]), ["login"]);
    }

    #[test]
    fn prepare_login_launch_env_marks_remote_sessions_for_device_code_auth() {
        let mut desktop_agent_env = std::collections::BTreeMap::new();
        prepare_login_launch_env(false, false, &mut desktop_agent_env, |_| false);
        assert!(desktop_agent_env.is_empty());

        let mut desktop_gh_env = std::collections::BTreeMap::new();
        prepare_login_launch_env(false, true, &mut desktop_gh_env, |_| false);
        assert_eq!(desktop_gh_env.get("GLAMOUR_STYLE").map(String::as_str), Some("notty"));
        assert!(!desktop_gh_env.contains_key("REMOTE_CONTAINERS"));
        assert!(!desktop_gh_env.contains_key("GH_BROWSER"));

        let mut remote_agent_env = std::collections::BTreeMap::new();
        prepare_login_launch_env(true, false, &mut remote_agent_env, |_| false);
        assert_eq!(remote_agent_env.get("REMOTE_CONTAINERS").map(String::as_str), Some("1"));
        assert!(!remote_agent_env.contains_key("GH_BROWSER"));
        assert!(!remote_agent_env.contains_key("GLAMOUR_STYLE"));

        let mut remote_gh_env = std::collections::BTreeMap::new();
        prepare_login_launch_env(true, true, &mut remote_gh_env, |_| false);
        assert_eq!(remote_gh_env.get("REMOTE_CONTAINERS").map(String::as_str), Some("1"));
        assert_eq!(remote_gh_env.get("GH_BROWSER").map(String::as_str), Some("true"));
        assert_eq!(remote_gh_env.get("GLAMOUR_STYLE").map(String::as_str), Some("notty"));

        // Preserves existing SSH/remote indicators, browser settings, and GLAMOUR_STYLE.
        let mut ssh_env = std::collections::BTreeMap::new();
        prepare_login_launch_env(true, true, &mut ssh_env, |k| {
            matches!(k, "SSH_CONNECTION" | "BROWSER" | "GLAMOUR_STYLE")
        });
        assert!(!ssh_env.contains_key("REMOTE_CONTAINERS"));
        assert!(!ssh_env.contains_key("GH_BROWSER"));
        assert!(!ssh_env.contains_key("GLAMOUR_STYLE"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resolve_login_launch_without_project_reads_instance_env_from_secrets() {
        ide_ssh::secrets::testing::use_memory_store();
        let tmp = tempfile::tempdir().unwrap();
        let host = Host::new(crate::HostConfig {
            config_dir: tmp.path().join("config"),
            data_dir: tmp.path().join("data"),
            local_data_dir: tmp.path().join("data"),
            languages: std::sync::Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
            syntax: std::sync::Arc::default(),
            sink_for: Box::new(|_| std::sync::Arc::new(ide_core::NullSink)),
            owner: |w| w,
            runtime: tokio::runtime::Handle::current(),
            project_environment: false,
        });
        let bin = tmp.path().join(if cfg!(windows) { "claude.cmd" } else { "claude" });
        std::fs::write(&bin, if cfg!(windows) { "@echo off\r\n" } else { "#!/bin/sh\n" }).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let agents_dir = host.config_dir.join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("claude.toml"),
            format!("driver = \"claude\"\ncommand = {:?}\n", bin.to_string_lossy()),
        )
        .unwrap();
        std::fs::write(agents_dir.join("claude-work.toml"), "base = \"claude\"\n[env]\nCLAUDE_CONFIG_DIR = \"\"\n")
            .unwrap();
        host.agent_secrets.set("agent/claude-work/env/CLAUDE_CONFIG_DIR", "/home/me/.claude-work").unwrap();

        let (_, launch, base) = resolve_login_launch(&host, "no-project", "claude-work").await.unwrap();
        assert_eq!(base, "claude");
        assert_eq!(launch.program, bin);
        assert_eq!(launch.env.get("CLAUDE_CONFIG_DIR").map(String::as_str), Some("/home/me/.claude-work"));
    }
}

/// Resolves the [`ide_agent::AgentManager`] owning `swarm`: `window`'s project if it holds the
/// swarm, otherwise the swarm's home window via [`Host::agent_dispatcher`].
fn swarm_owner(
    host: &Host,
    window: &str,
    swarm: &str,
    require_trust: bool,
) -> IdeResult<std::sync::Arc<ide_agent::AgentManager>> {
    if let Ok(project) = host.project(window)
        && project.agents.has_swarm(swarm)
    {
        if require_trust {
            host.require_trust(window)?;
        }
        return Ok(project.agents.clone());
    }
    if let Some(home) = host.agent_dispatcher.swarm_home_window(swarm) {
        if require_trust {
            home.require_trust()?;
        }
        return Ok(home.manager);
    }
    if require_trust {
        host.require_trust(window)?;
    }
    Ok(host.project(window)?.agents.clone())
}

/// If `task` is a cross-window member of a swarm owned by `window`, resolves its owning manager.
fn cross_window_swarm_task_manager(
    host: &Host,
    window: &str,
    task: &str,
    require_trust: bool,
) -> IdeResult<Option<std::sync::Arc<ide_agent::AgentManager>>> {
    let Ok(project) = host.project(window) else { return Ok(None) };
    let Some(target_window) = project.agents.swarm_member_window_for_task(task) else {
        return Ok(None);
    };
    let win = host.agent_dispatcher.resolve_window(Some(&target_window), None)?;
    if require_trust {
        win.require_trust()?;
    }
    Ok(Some(win.manager))
}

/// The project's swarms, newest first.
#[command(trust = always)]
pub fn agent_swarm_list(host: &Host, window: &str) -> IdeResult<Vec<ide_agent::swarm::AgentSwarm>> {
    Ok(host.project(window)?.agents.swarms())
}

/// A swarm and its board.
#[command(trust = always)]
pub fn agent_swarm_get(host: &Host, window: &str, swarm: String) -> IdeResult<ide_agent::swarm::AgentSwarmBoard> {
    swarm_owner(host, window, &swarm, false)?.swarm(&swarm)
}

/// Stops every member's turn; nobody is woken until the swarm is resumed.
#[command(trust = always)]
pub fn agent_swarm_stop(host: &Host, window: &str, swarm: String) -> IdeResult<()> {
    swarm_owner(host, window, &swarm, false)?.swarm_stop(&swarm)
}

#[command(trust = trusted)]
pub fn agent_swarm_resume(host: &Host, window: &str, swarm: String) -> IdeResult<()> {
    host.require_trust(window)?;
    swarm_owner(host, window, &swarm, true)?.swarm_resume(&swarm)
}

/// Takes a member off the swarm. Its task and branch stay.
#[command(trust = always)]
pub fn agent_swarm_remove_member(host: &Host, window: &str, swarm: String, member: String) -> IdeResult<()> {
    swarm_owner(host, window, &swarm, false)?.swarm_remove_member(&swarm, &member)
}

/// Moves a member to another machine (`machine`: its handle or id, or anywhere with room).
#[command(trust = trusted)]
pub async fn agent_swarm_move_member(
    host: &Host,
    window: &str,
    swarm: String,
    member: String,
    machine: Option<String>,
) -> IdeResult<()> {
    host.require_trust(window)?;
    swarm_owner(host, window, &swarm, true)?.swarm_move_member(&swarm, &member, machine.as_deref()).await
}

/// This computer and the SSH configurations swarm members may run on.
#[command(trust = always)]
pub fn agent_swarm_machines(host: &Host, window: &str) -> IdeResult<Vec<ide_agent::swarm::SwarmMachineInfo>> {
    Ok(host.project(window)?.agents.swarm_machines())
}

/// The agents installed on a machine (connecting to it over SSH).
#[command(trust = trusted)]
pub async fn agent_swarm_machine_agents(host: &Host, window: &str, machine: String) -> IdeResult<Vec<String>> {
    host.require_trust(window)?;
    host.project(window)?.agents.swarm_machine_agents(&machine).await
}

/// Whether the project can start a Swarm.
#[command(trust = always)]
pub fn agent_swarm_available(host: &Host, window: &str) -> IdeResult<bool> {
    Ok(host.project(window)?.agents.swarm_available())
}

/// Enables Swarm coordinator mode on an existing task, switches its coordination mode, or disables
/// an empty coordinator swarm before any worker members are added.
#[command(trust = trusted)]
pub fn agent_set_swarm(
    host: &Host,
    window: &str,
    task: String,
    enabled: bool,
    mode: Option<ide_agent::swarm::SwarmMode>,
    pdca: Option<ide_agent::swarm::SwarmPdcaConfig>,
) -> IdeResult<ide_agent::AgentTask> {
    host.require_trust(window)?;
    host.project(window)?.agents.set_task_swarm(&task, enabled, mode, pdca)
}

ide_command::domain!(
    agent:
    agent_accept_changes,
    agent_swap_accepted_changes,
    agent_unaccept_changes,
    agent_answer_question,
    agent_archive,
    agent_auth_status,
    agent_authenticate,
    agent_base_text,
    agent_cancel,
    agent_context_usage,
    agent_changes,
    agent_cli_install,
    agent_cli_remove_managed,
    agent_cli_update,
    agent_automation_delete,
    agent_automation_export_markdown,
    agent_automation_import_markdown,
    agent_automation_mark_read,
    agent_automation_pause_all,
    agent_automation_preview_schedule,
    agent_automation_run_now,
    agent_automation_runs,
    agent_automation_save,
    agent_automation_set_enabled,
    agent_automation_snapshot,
    agent_checkout_branch,
    agent_cli_update_check,
    agent_commands,
    agent_context_search,
    agent_context_set_quota,
    agent_context_stats,
    agent_conversation_vector_search,
    agent_copilot_auth_status,
    agent_create,
    agent_clear_provider,
    agent_create_batch,
    agent_custom_import,
    agent_custom_remove,
    agent_custom_save,
    agent_delete,
    agent_dismiss_interrupted,
    agent_dispatcher_dispatch,
    agent_dispatcher_log,
    agent_dispatcher_relay,
    agent_dispatcher_spawn,
    agent_dispatcher_stop,
    agent_dispatcher_tasks,
    agent_dispatcher_windows,
    agent_entries,
    agent_entries_mobile,
    agent_external_sessions,
    agent_fork,
    agent_fork_session,
    agent_gh_login_spawn,
    agent_grouped_changes,
    agent_hermes_profiles,
    agent_logout,
    agent_refresh_limits,
    agent_import_session,
    agent_judge_batch,
    agent_login_spawn,
    agent_access_inventory,
    agent_mark_read,
    agent_mcp_discover_sources,
    agent_mcp_import,
    agent_mcp_import_selected,
    agent_mcp_list,
    agent_mcp_registry_search,
    agent_mcp_remove,
    agent_mcp_save,
    agent_mcp_save_json,
    agent_mcp_set_enabled,
    agent_mcp_test,
    agent_memory_create,
    agent_memory_delete,
    agent_memory_list,
    agent_memory_promote,
    agent_memory_reset_provider,
    agent_memory_set_auto,
    agent_nova_server_start,
    agent_nova_server_status,
    agent_nova_server_stop,
    agent_plugins_add_marketplace,
    agent_plugins_browse_marketplace,
    agent_plugins_install,
    agent_plugins_list,
    agent_plugins_preview,
    agent_plugins_remove_marketplace,
    agent_plugins_set_enabled,
    agent_poke_network,
    agent_preview_copilot_models,
    agent_probe,
    agent_prompt,
    agent_providers,
    agent_reconcile_interrupted,
    agent_refresh_models,
    agent_registry_install,
    agent_registry_list,
    agent_registry_remove,
    agent_rename,
    agent_rename_batch,
    agent_respond,
    agent_resume_all_interrupted,
    agent_resume_task,
    agent_rollback,
    agent_rollback_changes,
    agent_send_queued_now,
    agent_session_schedule_create,
    agent_session_schedule_delete,
    agent_session_schedule_run_now,
    agent_session_schedule_set_paused,
    agent_set_additional_args,
    agent_set_auto_resume_once,
    agent_set_command,
    agent_set_driver,
    agent_shell,
    agent_set_config,
    agent_set_dispatch_policy,
    agent_set_env,
    agent_set_mcp_overrides,
    agent_set_memory_overrides,
    agent_set_recovery_window,
    agent_set_skill_overrides,
    agent_set_swarm,
    agent_set_workspace,
    agent_skills_browse,
    agent_skills_install,
    agent_skills_list,
    agent_skills_preview,
    agent_skills_set_mode,
    agent_stop_background,
    agent_subscribe,
    agent_subscribe_mobile,
    agent_swarm_available,
    agent_swarm_get,
    agent_swarm_list,
    agent_swarm_machine_agents,
    agent_swarm_machines,
    agent_swarm_move_member,
    agent_swarm_remove_member,
    agent_swarm_resume,
    agent_swarm_stop,
    agent_unarchive,
    agent_unqueue,
    agent_unsubscribe,
    agent_workflow_control,
    agent_workflow_get,
    agent_workflow_list,
    agent_workflow_rerun_node,
    agent_workflow_submit_feedback,
    thought_agent_memory_delete,
    thought_agent_memory_list,
    thought_agent_memory_save,
    thought_agent_memory_search,
    thought_agent_memory_stats,
);
