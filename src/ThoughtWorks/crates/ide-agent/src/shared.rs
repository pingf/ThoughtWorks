//! Shared per-project agent state, hooks, provider resolution, and standalone auth helpers.

use crate::*;
use ide_core::{IdeError, IdeResult};
use ide_jsonrpc::{Handler, Peer};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// Resolves agent `id`'s interactive sign-in command without an open project.
pub fn login_launch_without_project(
    custom_agents_dir: Option<&Path>,
    secrets: Option<&dyn EnvSecrets>,
    cwd: &Path,
    id: &str,
) -> IdeResult<LoginLaunch> {
    let spec = provider::load(custom_agents_dir, secrets)
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| IdeError::not_found(format!("unknown agent '{id}'")))?;
    spec.login_launch(cwd, None)
}

/// Queries Copilot's default CLI sign-in status alongside authenticated `gh` accounts.
pub async fn copilot_auth_status_with(
    custom_agents_dir: Option<&Path>,
    secrets: Option<&dyn EnvSecrets>,
    cwd: &Path,
) -> CopilotAuthStatus {
    let copilot_spec = provider::load(custom_agents_dir, secrets).into_iter().find(|p| p.id == "copilot");
    copilot_auth_status_for(copilot_spec, cwd).await
}

pub(crate) async fn copilot_auth_status_for(
    copilot_spec: Option<provider::ProviderSpec>,
    cwd: &Path,
) -> CopilotAuthStatus {
    let cwd_buf = cwd.to_path_buf();
    let cli_fut = async move {
        let spec = copilot_spec?;
        native::copilot::probe_auth_status(spec, cwd_buf).await
    };
    let gh_fut = tokio::task::spawn_blocking(provider::gh_authenticated_accounts);
    let (cli, gh) = tokio::join!(cli_fut, gh_fut);
    let (gh_installed, gh_accounts) = gh.unwrap_or((false, Vec::new()));
    match cli {
        Some(cli) => CopilotAuthStatus {
            authenticated: cli.authenticated,
            login: cli.login,
            auth_type: cli.auth_type,
            status_message: cli.status_message,
            gh_installed,
            gh_accounts,
        },
        None => CopilotAuthStatus { gh_installed, gh_accounts, ..CopilotAuthStatus::default() },
    }
}

/// Receives the events of one project's tasks.
pub type AgentSink = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// Returns the active command execution security policy for the project.
pub type SecurityHook = Arc<dyn Fn() -> ide_core::settings::AgentSecuritySettings + Send + Sync>;

/// Returns the user's choice of the approvals new tasks start with.
pub type NewTaskApprovalsHook = Arc<dyn Fn() -> ide_core::settings::NewTaskApprovals + Send + Sync>;

/// Checks whether a canonical Git repository root is trusted before creating a worktree in it.
pub type RepoTrustHook = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// Re-checks persisted workspace/repo trust right before a scheduled turn dispatches (including
/// when popped from `AgentTask::queue` after waiting behind an active turn).
pub type DispatchTrustHook = Arc<dyn Fn(&Path, Isolation) -> Result<(), String> + Send + Sync>;

/// Notified when a queued scheduled turn is blocked at dispatch time (e.g. Restricted Mode or
/// unconfirmed approval ceiling) so the host can pause the owning schedule and surface why.
pub type ScheduledBlockedHook = Arc<dyn Fn(&ScheduledTurnMeta, &str) + Send + Sync>;

/// Returns the roots of the project's workspace an agent may work in: the project and the
/// attached projects the user trusts.
pub type WorkspaceRootsHook = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

/// Returns the project's git executable (`None`: the default), which the tasks' git runs.
pub type GitExecutableHook = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;

/// Whether the project's Git integration is on (Settings › Version Control › Git).
pub type GitEnabledHook = Arc<dyn Fn() -> bool + Send + Sync>;

/// Returns the user's transient network retry window and cold-reopen recovery policy.
pub type RecoverySettingsHook = Arc<
    dyn Fn() -> (ide_core::settings::NetworkRetryWindow, ide_core::settings::ResumeInterruptedPolicy) + Send + Sync,
>;

pub(crate) type NetworkProbeFn = dyn Fn(&str) -> bool + Send + Sync;

pub(crate) const NETWORK_PROBE_INITIAL_MS: u64 = 5_000;
pub(crate) const NETWORK_PROBE_MAX_MS: u64 = 60_000;
pub(crate) const MAX_NETWORK_RESUMES_PER_TURN: u32 = 2;
pub(crate) const MAX_AUTO_RESUMES_PER_WINDOW: usize = 3;
pub(crate) const AUTO_RESUME_SLIDING_WINDOW_MS: f64 = 5.0 * 60_000.0;
pub(crate) const MAX_CONCURRENT_AUTO_RESUMES: usize = 3;

/// Metadata for one live plugin MCP tool exposed on ThoughtWorks' built-in MCP server.
#[derive(Clone, Debug)]
pub struct PluginMcpToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub read_only: bool,
    pub destructive: bool,
}

/// Bridge letting agents (including built-in ThoughtEngine) inspect and invoke live plugin MCP tools
/// (such as Browser Pro) registered on ThoughtWorks' built-in MCP server.
pub trait PluginMcpBridge: Send + Sync {
    fn list_tools(&self) -> Vec<PluginMcpToolDef>;
    fn call_tool(&self, name: &str, arguments: &str, cancel: &ide_core::CancellationToken) -> IdeResult<String>;
    fn has_browser_pro(&self) -> bool {
        self.list_tools().iter().any(|t| t.name.starts_with(crate::browser_pro::TOOL_PREFIX))
    }
}

/// Entry changes are batched for this long before they are sent.
pub(crate) const FLUSH_DELAY: Duration = Duration::from_millis(40);
/// Streaming updates commit after at most 500 ms or 64 notifications.
pub(crate) const PERSIST_DELAY: Duration = Duration::from_millis(500);
pub(crate) const PERSIST_MESSAGES: u32 = 64;
/// Minimum interval between `agent-context.duckdb` vector re-indexing passes while a turn streams.
/// Settled turns (idle / done / failed / needs-input) enqueue immediately on the background worker.
pub(crate) const CONTEXT_SYNC_DELAY: Duration = Duration::from_secs(5);
/// Updates that arrive this late after `session/load` returns are still replayed history.
pub(crate) const REPLAY_GRACE: Duration = Duration::from_millis(300);
/// Agents whose recorded sessions can become tasks (import, fork).
pub(crate) const RECORDED_SESSION_AGENTS: [&str; 4] = ["claude", "codex", "copilot", "jcode"];
/// Notifications are delivered on their own thread: the last `session/update`s of a turn
/// can trail its `session/prompt` response by this much.
pub(crate) const TURN_GRACE: Duration = Duration::from_millis(100);
/// Cursor ACP streams a failed model request as the turn's last reply line and ends the turn
/// normally: `Error: RetriableError: [resource_exhausted] Error`, `… Connection stalled`, ….
pub(crate) const CURSOR_RETRIABLE_ERROR: &str = "Error: RetriableError:";
pub(crate) const CURSOR_RETRY_DELAYS: [Duration; 3] =
    [Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(30)];
/// A session open can arrive before the agent finishes activating its plugins and MCP
/// servers (OpenCode: "Location plugins did not finish activating"). That is a transient
/// startup race. The window bounds the session-open requests and the waits between them.
pub(crate) const WARMUP_WINDOW: Duration = Duration::from_secs(30);
/// First wait before retrying a session open the agent answered with "still starting up".
pub(crate) const WARMUP_DELAY: Duration = Duration::from_millis(500);
/// Backoff cap between those startup retries.
pub(crate) const WARMUP_MAX_DELAY: Duration = Duration::from_secs(4);
pub(crate) const STDERR_LINES: usize = 20;
/// An agent idle this long after its turn is stopped when it can reload its session
/// (`session/load`): the next message starts it again where it left off.
pub(crate) const IDLE_RELEASE: Duration = Duration::from_secs(5 * 60);
/// Updates of a session's state rather than its conversation.
pub(crate) const SESSION_STATE: [&str; 6] = [
    "session_info_update",
    "config_option_update",
    "current_mode_update",
    "available_commands_update",
    "usage_update",
    "prompt_suggestions_update",
];
/// A native agent's own update: it is about to retry a failed API request (see [`AgentRetry`]).
pub(crate) const RETRY_UPDATE: &str = "thoughtworks_retry";
/// A native agent's own update: the usage limits of its account (see [`AgentLimit`]).
pub(crate) const LIMITS_UPDATE: &str = "thoughtworks_limits";
/// A native agent's own update: the background tasks its session runs
/// (see [`TaskState::background_tasks`]).
pub(crate) const BACKGROUND_TASKS_UPDATE: &str = "thoughtworks_background_tasks";
/// A native agent's diagnostic, including warnings emitted before a session exists.
pub(crate) const WARNING_NOTIFICATION: &str = "_thoughtworks/warning";
/// Referenced files up to this size are embedded in the prompt (when the agent takes it).
pub(crate) const MAX_EMBED: u64 = 256 * 1024;
/// How long a probe waits for the agent to answer `initialize`.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the session import waits for an ACP agent to start and list its sessions.
pub(crate) const SESSION_LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// Pages of `session/list` read from one agent.
pub(crate) const SESSION_LIST_PAGES: usize = 10;
/// How long deleting a task waits for its agent to exit before removing the worktree.
pub(crate) const EXIT_WAIT: Duration = Duration::from_secs(5);
/// Change lists can each open several Git pipes; leave room for interactive VCS operations.
pub(crate) const MAX_CHANGE_READS: usize = 4;
pub(crate) const MAX_BATCH_TARGETS: usize = 8;

pub struct AgentPaths {
    pub project_root: PathBuf,
    /// Legacy task JSON and the task's saved worktree snapshots.
    pub store_dir: PathBuf,
    /// Parent of the tasks' worktrees.
    pub worktrees_dir: PathBuf,
    /// Legacy model-cache file; imported into the app database beside its `agents` directory.
    /// Settings each agent offered last time (shared by all projects), and its commands per project.
    pub models_file: PathBuf,
    /// Host-local npm prefixes for the IDE's built-in agent CLI installs.
    pub cli_dir: PathBuf,
    /// Shared by every project/window on this backend.
    pub catalogs: Arc<AgentCatalogs>,
    /// `<config>/agents`: user-defined agents are stored in the app database of `<config>`
    /// (`name`, `command`, `args`, `env`); agent files found here are imported once.
    pub custom_agents_dir: Option<PathBuf>,
    /// The user's home: its `.claude` holds their own skills and commands.
    pub home_dir: Option<PathBuf>,
    /// Where the values of the agent files' environment variables are kept; without it they stay in the files.
    pub env_secrets: Option<Arc<dyn EnvSecrets>>,
}

impl AgentPaths {
    pub(crate) fn provider_specs(&self) -> Vec<provider::ProviderSpec> {
        let mut specs = provider::load(self.custom_agents_dir.as_deref(), self.env_secrets.as_deref());
        for spec in &mut specs {
            // An instance launching its base's command shares the base's managed install.
            let base = spec.base_id().to_owned();
            if (spec.source == AgentSource::Builtin || spec.base.is_some())
                && let Some(pkg) = cli_update::package(&base)
                && let Some(builtin) = provider::builtin_spec(&base)
                && spec.command == builtin.command
                && let Some(link) = cli_update::managed_cli(&self.cli_dir.join(&base), pkg, &spec.command)
            {
                spec.managed_cli = link.to_str().map(str::to_owned);
            }
        }
        specs
    }
}

/// Keeps the values of agent files' environment variables (`agent/<id>/env/<name>`) out of
/// the files, which keep only the names; the app keeps them in the OS credential store.
pub trait EnvSecrets: Send + Sync {
    fn get(&self, key: &str) -> Option<String>;
    fn set(&self, key: &str, value: &str) -> IdeResult<()>;
    fn delete(&self, key: &str);
    /// The keys that start with `prefix`.
    fn keys(&self, prefix: &str) -> Vec<String>;
}

pub(crate) fn app_state_dir(paths: &AgentPaths) -> &Path {
    let parent = paths.models_file.parent().unwrap_or(Path::new("."));
    if parent.file_name().is_some_and(|name| name == "agents") { parent.parent().unwrap_or(parent) } else { parent }
}

pub(crate) fn model_state(paths: &AgentPaths) -> ide_store::kv::KvRepo {
    ide_store::kv::KvRepo::new(ide_store::app_store(app_state_dir(paths)))
}

/// Starts the ACP server of a provider in a directory, speaking to `client`.
pub(crate) type Connector = Arc<
    dyn Fn(&provider::ProviderSpec, &Path, Arc<dyn Handler>, Box<dyn Fn(String) + Send + Sync>) -> std::io::Result<Peer>
        + Send
        + Sync,
>;

/// Returns the configured MCP servers (User and Workspace) for this project.
pub type McpServersFn = dyn Fn() -> Vec<McpServer> + Send + Sync;

/// Returns the executable of the running built-in MCP server, if any.
pub type McpExecutableFn = dyn Fn() -> Option<PathBuf> + Send + Sync;

/// Live Streamable HTTP endpoint of ThoughtWorks's built-in IDE MCP server (`url` + Bearer `token`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltinMcpHttpEndpoint {
    pub url: String,
    pub token: String,
}

/// Returns the running built-in IDE MCP HTTP endpoint for `project_root`, if any.
pub type McpHttpEndpointFn = dyn Fn(&Path) -> Option<BuiltinMcpHttpEndpoint> + Send + Sync;

pub(crate) fn resolve_builtin_mcp_http(
    hook: &RwLock<Option<Arc<McpHttpEndpointFn>>>,
    project_root: &Path,
    env: &[(String, String)],
) -> Option<native::nova::BuiltinMcpInjection> {
    let disabled_mcps = parse_disabled_list(env, AGENT_DISABLED_MCPS_ENV);
    if disabled_mcps.contains(mcp::BUILTIN_MCP_NAME) {
        return None;
    }
    let endpoint = hook.read().as_ref().and_then(|f| f(project_root))?;
    if endpoint.url.trim().is_empty() || endpoint.token.trim().is_empty() {
        return None;
    }
    let disabled_tools: Vec<String> = parse_disabled_list(env, AGENT_DISABLED_TOOLS_ENV).into_iter().collect();
    Some(native::nova::BuiltinMcpInjection { url: endpoint.url, token: endpoint.token, disabled_tools })
}

/// The `[agents.skills.<name>]` policies a session resolves against: the user's (global
/// `settings.toml`), the workspace's (`.thoughtworks/settings.toml`), and whether the workspace
/// is trusted (an untrusted one can only turn skills off).
#[derive(Clone, Debug)]
pub struct SkillsPolicy {
    pub user: BTreeMap<String, AgentSkillPolicy>,
    pub workspace: BTreeMap<String, AgentSkillPolicy>,
    pub workspace_trusted: bool,
    /// All workspace folders (the project root plus any multi-repo workspace members).
    pub workspace_roots: Vec<PathBuf>,
    /// Validated `<dir>` folders contributed by live ThoughtWorks plugins (`[[contributes.skills]]`).
    pub plugin_dirs: Vec<PathBuf>,
    /// Non-ignored `SKILL.md` file paths surfaced by the project file index, enabling discovery
    /// of deeply nested workspace skills beyond the 2-level direct directory walk.
    pub indexed_skill_files: Vec<PathBuf>,
}

impl Default for SkillsPolicy {
    fn default() -> Self {
        Self {
            user: BTreeMap::new(),
            workspace: BTreeMap::new(),
            workspace_trusted: true,
            workspace_roots: Vec::new(),
            plugin_dirs: Vec::new(),
            indexed_skill_files: Vec::new(),
        }
    }
}

/// Returns the skill policies for this project.
pub type SkillsPolicyFn = dyn Fn() -> SkillsPolicy + Send + Sync;

/// Returns the memory policies for this project.
pub type MemoryPolicyFn = dyn Fn() -> memory::MemoryPolicy + Send + Sync;

/// Returns the agent plugin policies for this project.
pub type PluginsPolicyFn = dyn Fn() -> plugins::PluginsPolicy + Send + Sync;

/// Verified caller identity resolved from a live per-session MCP capability nonce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpCallerSession {
    pub task_id: Option<String>,
    pub is_automation_session: bool,
    /// `true` while the task is actively executing an unattended scheduled turn
    /// (`AgentAutomation`, `Send Later`, or `/loop`).
    pub in_scheduled_turn: bool,
    /// Set ONLY while the task is actively executing a scheduled turn of an [`AgentAutomation`].
    /// `None` during interactive user turns, idle sessions, forks, or `Send Later` / `/loop` turns.
    pub active_automation_id: Option<String>,
}

pub(crate) struct McpNonceOwner {
    pub(crate) task_id: String,
    pub(crate) peer: Peer,
}

pub(crate) struct McpSessionNonceGuard {
    pub(crate) nonces: Arc<Mutex<HashMap<String, McpNonceOwner>>>,
    pub(crate) nonce: String,
}

impl McpSessionNonceGuard {
    pub(crate) fn issue(
        nonces: &Arc<Mutex<HashMap<String, McpNonceOwner>>>,
        task: &str,
        peer: &Peer,
    ) -> std::io::Result<Arc<Self>> {
        let nonce = ide_mcp::mint_session_nonce()?;
        nonces.lock().insert(nonce.clone(), McpNonceOwner { task_id: task.into(), peer: peer.clone() });
        Ok(Arc::new(Self { nonces: nonces.clone(), nonce }))
    }
}

impl Drop for McpSessionNonceGuard {
    fn drop(&mut self) {
        self.nonces.lock().remove(&self.nonce);
    }
}

/// An external agent contributed by an installed IDE plugin (`[[contributes.agents]]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginAgentSpec {
    pub id: String,
    pub name: String,
    /// Protocol driver: `None` / `Some("acp")` for ACP stdio, or `Some("nova")` for native Nova HTTP/SSE `/api/v1/runs`.
    pub driver: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub login_hint: String,
}

/// Returns external ACP agents contributed by live IDE plugins.
pub type PluginAgentsFn = dyn Fn() -> Vec<PluginAgentSpec> + Send + Sync;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CopilotBinaryKey {
    pub(crate) command: String,
    pub(crate) github_account: Option<String>,
    pub(crate) modified: Option<std::time::SystemTime>,
    pub(crate) len: Option<u64>,
}

/// Workspace-session one-time authorization state for ThoughtWorks Browser Pro MCP tools.
#[derive(Default)]
pub(crate) struct BrowserProAuthState {
    /// True once the user has granted one-time Browser Pro authorization in this workspace session.
    pub(crate) authorized: bool,
    /// True while a single consolidated Browser Pro authorization prompt is awaiting user input.
    pub(crate) prompting: bool,
}

pub(crate) type TaskRegistry = RwLock<HashMap<String, Arc<Task>>>;

/// A [`AgentManager::providers`] listing in progress, which later callers wait for.
pub(crate) type ProvidersFlight = Arc<(Mutex<Option<Vec<AgentProvider>>>, parking_lot::Condvar)>;

pub(crate) struct Shared {
    /// Shared lease on the checkpoint store; held for the manager's life (#9613).
    pub(crate) checkpoint_store: Mutex<Option<crate::checkpoint_retention::StoreLease>>,
    pub(crate) providers_flight: Mutex<Option<ProvidersFlight>>,
    pub(crate) paths: AgentPaths,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) connector: Connector,
    pub(crate) sinks: RwLock<HashMap<String, AgentSink>>,
    pub(crate) security: RwLock<Option<SecurityHook>>,
    pub(crate) new_task_approvals: RwLock<Option<NewTaskApprovalsHook>>,
    pub(crate) repo_trust: RwLock<Option<RepoTrustHook>>,
    pub(crate) dispatch_trust: RwLock<Option<DispatchTrustHook>>,
    pub(crate) scheduled_blocked: RwLock<Option<ScheduledBlockedHook>>,
    pub(crate) externally_live_tasks: Mutex<HashSet<String>>,
    /// Per-session capability nonces (`nonce -> task_id`) minted for built-in MCP stdio entries;
    /// each entry is automatically dropped when its owning [`Live`] session closes.
    pub(crate) mcp_session_nonces: Arc<Mutex<HashMap<String, McpNonceOwner>>>,
    pub(crate) swarm_mcp: swarm_mcp::SwarmMcp,
    pub(crate) recovery_settings: RwLock<Option<RecoverySettingsHook>>,
    pub(crate) network_probe_hook: RwLock<Option<Arc<NetworkProbeFn>>>,
    pub(crate) network_probe_initial_ms: AtomicU64,
    pub(crate) network_probe_max_ms: AtomicU64,
    pub(crate) instance_id: String,
    pub(crate) reconciled: AtomicBool,
    pub(crate) carry_compact_history: RwLock<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
    pub(crate) workspace_roots: RwLock<Option<WorkspaceRootsHook>>,
    pub(crate) git_executable: RwLock<Option<GitExecutableHook>>,
    pub(crate) git_enabled: RwLock<Option<GitEnabledHook>>,
    pub(crate) change_reads: Arc<tokio::sync::Semaphore>,
    /// Change reads of the same task and view in progress: one runs at a time, and the
    /// requests that wait for it share the next one (`ReadFlights`).
    pub(crate) change_flights: ReadFlights<Vec<AgentChange>>,
    pub(crate) grouped_flights: ReadFlights<AgentChanges>,
    pub(crate) turn_flights: ReadFlights<Vec<AgentChange>>,
    pub(crate) known: Arc<Mutex<HashMap<String, Known>>>,
    pub(crate) model_state: ide_store::kv::KvRepo,
    pub(crate) model_load_error: Option<String>,
    pub(crate) sessions: ide_store::sessions::SessionsRepo,
    pub(crate) providers: Arc<RwLock<Vec<provider::ProviderSpec>>>,
    pub(crate) gateway: Mutex<gateway::State>,
    /// Last probe of each provider.
    pub(crate) probes: Mutex<HashMap<String, AgentProbe>>,
    /// ACP agents that answered `initialize` without `session/list` + `session/load`: the session
    /// import doesn't start them again.
    pub(crate) no_session_list: Mutex<HashSet<String>>,
    /// What the ACP agents listed last (`session/list`), which an import picks from.
    pub(crate) listed_sessions: Mutex<Vec<ExternalSession>>,
    /// `type: "terminal"` login arguments reported during `initialize`, by provider id.
    pub(crate) terminal_auth_args: RwLock<HashMap<String, Vec<String>>>,
    /// Copilot CLI installs where `--headless` failed and fell back to `--acp`.
    pub(crate) copilot_acp_fallback: Mutex<HashSet<CopilotBinaryKey>>,
    /// [`IDLE_RELEASE`], in milliseconds (shorter in tests).
    pub(crate) idle_release_ms: AtomicU64,
    pub(crate) mcp_servers_hook: RwLock<Option<Arc<McpServersFn>>>,
    pub(crate) mcp_executable_hook: RwLock<Option<Arc<McpExecutableFn>>>,
    pub(crate) mcp_http_endpoint_hook: Arc<RwLock<Option<Arc<McpHttpEndpointFn>>>>,
    /// Other machines swarm members can run on.
    pub(crate) machines: RwLock<Option<Arc<dyn machines::Machines>>>,
    pub(crate) skills_policy_hook: RwLock<Option<Arc<SkillsPolicyFn>>>,
    pub(crate) memory_policy_hook: RwLock<Option<Arc<MemoryPolicyFn>>>,
    pub(crate) plugins_policy_hook: RwLock<Option<Arc<PluginsPolicyFn>>>,
    pub(crate) plugin_agents_hook: RwLock<Option<Arc<PluginAgentsFn>>>,
    /// Bridge to live plugin MCP tools (e.g. Browser Pro) registered on ThoughtWorks' MCP server.
    pub(crate) plugin_mcp_bridge: RwLock<Option<Arc<dyn PluginMcpBridge>>>,
    /// Weak back-reference to the owning `AgentManager` so built-in `ThoughtEngine` can orchestrate other agents.
    pub(crate) orchestrator: RwLock<Weak<AgentManager>>,
    /// Cross-window `AgentDispatcher` and owning window label for multi-window ThoughtWorker orchestration.
    pub(crate) dispatcher: RwLock<Option<(String, Arc<dispatcher::AgentDispatcher>)>>,
    /// Unified cross-window DuckDB vectorized agent context store.
    pub(crate) agent_context: RwLock<Option<ide_store::agent_context::AgentContextRepo>>,
    /// Shared host-level LLM Wiki store for fast pre-turn knowledge recall across all agents.
    pub(crate) wiki: RwLock<Option<ide_store::wiki::WikiRepo>>,
    /// Coalesced latest pending `agent-context.duckdb` sync payload per task (`None` = delete).
    /// Lock order: acquire `context_sync_pending` before `context_sync_active`.
    pub(crate) context_sync_pending: Mutex<HashMap<String, Option<ide_store::agent_context::SessionContextInput>>>,
    /// Task ids that currently have a background `agent-context.duckdb` sync worker running.
    pub(crate) context_sync_active: Mutex<HashSet<String>>,
    /// Monotonic id for [`AgentEvent::Attention`] episodes.
    pub(crate) attention_seq: AtomicU64,
    /// Weak reference back to [`AgentManager::tasks`] so background turns can coordinate
    /// batch-level follow-ups (such as spawning a pre-configured Judge once all attempts finish).
    pub(crate) all_tasks: std::sync::OnceLock<Weak<TaskRegistry>>,
    /// Serializes claiming `pending_judge` across concurrent attempt completions or deletions.
    pub(crate) judge_claim_lock: Mutex<()>,
    /// Bumped on every [`AgentManager::shutdown`]: in-flight turns, session opens,
    /// permissions, notifications and delayed saves started before a shutdown check
    /// their captured epoch and exit quietly instead of failing the task or overwriting
    /// what shutdown persisted.
    pub(crate) shutdown_epoch: AtomicU64,
    /// One-time consolidated authorization state for Browser Pro MCP tools across tasks in this workspace.
    pub(crate) browser_pro_auth: Mutex<BrowserProAuthState>,
    /// Condition variable waking concurrent Browser Pro tool permission requests once the single prompt settles.
    pub(crate) browser_pro_auth_cv: parking_lot::Condvar,
}

/// What an agent offered, for the New Task page.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Known {
    /// By project root: skills and custom commands differ per project.
    #[serde(default, rename = "projectCommands")]
    pub(crate) commands: HashMap<String, Vec<AgentCommand>>,
    /// Model catalogs by project root, valid for the launch context they were read with.
    #[serde(default, rename = "projectCatalogs")]
    pub(crate) catalogs: HashMap<String, catalogs::SavedCatalog>,
}

impl Shared {
    /// The workspace roots offered to a session besides its own directory and project, for an
    /// agent that takes them (`sessionCapabilities.additionalDirectories`).
    pub(crate) fn additional_directories(
        &self,
        init: &acp::Negotiated,
        cwd: &Path,
        project_root: Option<&Path>,
    ) -> Vec<String> {
        let Some(hook) = self.workspace_roots.read().clone().filter(|_| init.session("additionalDirectories")) else {
            return Vec::new();
        };
        let canonical = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let own: Vec<PathBuf> = std::iter::once(cwd).chain(project_root).map(canonical).collect();
        let mut roots = Vec::new();
        for root in hook().iter().map(|r| canonical(r)) {
            let root = root.to_string_lossy().into_owned();
            if !own.iter().any(|o| o.to_string_lossy() == root) && !roots.contains(&root) {
                roots.push(root);
            }
        }
        roots
    }

    pub(crate) fn apply_gateway(&self, mut spec: provider::ProviderSpec) -> Option<provider::ProviderSpec> {
        if let Some(binding) = self.gateway.lock().bindings.get(&spec.id) {
            // A reload may replace a native provider with an ACP agent. Fail closed:
            // never pass a native gateway's credentials to a different driver.
            if !AgentGatewayBinding::supports(&spec) {
                return None;
            }
            binding.apply(&mut spec);
        }
        Some(spec)
    }

    pub(crate) fn spec(&self, id: &str) -> Option<provider::ProviderSpec> {
        let spec = self.providers.read().iter().find(|p| p.id == id).cloned()?;
        self.apply_gateway(spec)
    }

    /// The built-in id agent `id` is an instance of, or else `id` itself.
    pub(crate) fn base_id(&self, id: &str) -> String {
        self.providers.read().iter().find(|p| p.id == id).map_or(id, |p| p.base_id()).to_owned()
    }

    pub(crate) fn env_secrets(&self) -> Option<&dyn EnvSecrets> {
        self.paths.env_secrets.as_deref()
    }

    pub(crate) fn shutdown_epoch(&self) -> u64 {
        self.shutdown_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn shut_down_since(&self, epoch: u64) -> bool {
        self.shutdown_epoch.load(Ordering::Acquire) != epoch
    }

    pub(crate) fn recovery_settings(
        &self,
    ) -> (ide_core::settings::NetworkRetryWindow, ide_core::settings::ResumeInterruptedPolicy) {
        self.recovery_settings.read().as_ref().map(|hook| hook()).unwrap_or((
            ide_core::settings::NetworkRetryWindow::Hour1,
            ide_core::settings::ResumeInterruptedPolicy::Ask,
        ))
    }

    pub(crate) async fn probe_network(&self, provider: &str) -> bool {
        let hook = self.network_probe_hook.read().clone();
        let provider = self.base_id(provider);
        tokio::task::spawn_blocking(move || match hook {
            Some(hook) => hook(&provider),
            None => default_network_probe(&provider),
        })
        .await
        .unwrap_or(false)
    }

    pub(crate) fn context_project_key(&self) -> String {
        let root = dunce::canonicalize(&self.paths.project_root).unwrap_or_else(|_| self.paths.project_root.clone());
        ide_store::project_key(&root)
    }

    pub(crate) fn has_context_store(&self) -> bool {
        self.agent_context.read().is_some()
    }

    pub(crate) fn sync_task_context(
        &self,
        input: Option<ide_store::agent_context::SessionContextInput>,
        task_id: &str,
    ) {
        let Some(repo) = self.agent_context.read().clone() else {
            return;
        };
        let res = match input {
            Some(session) => repo.upsert_session(&session).map(|_| ()),
            None => repo.delete_session(&self.context_project_key(), task_id).map(|_| ()),
        };
        if let Err(e) = res {
            tracing::warn!("syncing agent context for task {task_id}: {e}");
        }
    }

    /// Enqueues a per-task coalesced `agent-context.duckdb` update onto a blocking worker so
    /// streaming session persistence never blocks waiting on vectorization or cross-DB writes.
    pub(crate) fn enqueue_context_sync(
        self: &Arc<Self>,
        task_id: String,
        input: Option<ide_store::agent_context::SessionContextInput>,
    ) {
        if !self.has_context_store() {
            return;
        }
        let spawn = {
            let mut pending = self.context_sync_pending.lock();
            pending.insert(task_id.clone(), input);
            let mut active = self.context_sync_active.lock();
            active.insert(task_id.clone())
        };
        if !spawn {
            return;
        }
        let shared = Arc::clone(self);
        self.runtime.spawn_blocking(move || {
            loop {
                let next = {
                    let mut pending = shared.context_sync_pending.lock();
                    match pending.remove(&task_id) {
                        Some(payload) => Some(payload),
                        None => {
                            shared.context_sync_active.lock().remove(&task_id);
                            None
                        }
                    }
                };
                let Some(payload) = next else {
                    break;
                };
                shared.sync_task_context(payload, &task_id);
            }
        });
    }

    pub(crate) fn delete_task_context(&self, task_id: &str) {
        let Some(repo) = self.agent_context.read().clone() else {
            return;
        };
        if let Err(e) = repo.delete_session(&self.context_project_key(), task_id) {
            tracing::warn!("deleting agent context for task {task_id}: {e}");
        }
    }

    pub(crate) fn copilot_binary_key(&self, spec: &provider::ProviderSpec) -> CopilotBinaryKey {
        let resolved = spec.clone().resolve_for_launch(&self.paths.project_root);
        let executable = dunce::canonicalize(&resolved.command).unwrap_or_else(|_| PathBuf::from(&resolved.command));
        let metadata = std::fs::metadata(&executable).ok();
        CopilotBinaryKey {
            command: executable.to_string_lossy().into_owned(),
            github_account: provider::copilot_github_account(&spec.env),
            modified: metadata.as_ref().and_then(|m| m.modified().ok()),
            len: metadata.as_ref().map(std::fs::Metadata::len),
        }
    }

    pub(crate) fn uses_copilot_acp_fallback(&self, spec: &provider::ProviderSpec) -> bool {
        let key = self.copilot_binary_key(spec);
        self.copilot_acp_fallback.lock().contains(&key)
    }

    pub(crate) fn mark_copilot_acp_fallback(&self, spec: &provider::ProviderSpec) {
        let key = self.copilot_binary_key(spec);
        if self.copilot_acp_fallback.lock().insert(key) {
            self.paths.catalogs.evict_if_idle(self, &spec.id);
        }
    }

    pub(crate) fn emit(&self, event: AgentEvent) {
        let mut sinks: Vec<_> = self.sinks.read().values().cloned().collect();
        let Some(last) = sinks.pop() else { return };
        for sink in sinks {
            sink(event.clone());
        }
        last(event);
    }

    /// The MCP servers passed to a session, and the names of the ones off for it.
    pub(crate) fn disabled_for_provider(&self, provider: &str, key: &str) -> BTreeSet<String> {
        self.providers
            .read()
            .iter()
            .find(|p| p.id == provider)
            .map(|p| parse_disabled_list(&p.env, key))
            .unwrap_or_default()
    }

    pub(crate) fn effective_mcp_overrides(
        &self,
        provider: &str,
        overrides: &BTreeMap<String, bool>,
    ) -> BTreeMap<String, bool> {
        let mut merged = BTreeMap::new();
        for name in self.disabled_for_provider(provider, AGENT_DISABLED_MCPS_ENV) {
            merged.insert(name, false);
        }
        for (k, v) in overrides {
            merged.insert(k.clone(), *v);
        }
        merged
    }

    pub(crate) fn builtin_mcp_http_for(
        &self,
        project_root: &Path,
        env: &[(String, String)],
    ) -> Option<native::nova::BuiltinMcpInjection> {
        resolve_builtin_mcp_http(&self.mcp_http_endpoint_hook, project_root, env)
    }

    pub(crate) fn mcp_servers_for_session(
        &self,
        provider: &str,
        init: &acp::Negotiated,
        overrides: &BTreeMap<String, bool>,
        project_root: Option<&Path>,
        session_nonce: Option<&str>,
    ) -> IdeResult<McpForSession> {
        let effective = self.effective_mcp_overrides(provider, overrides);
        let builtin_off = effective.get(mcp::BUILTIN_MCP_NAME) == Some(&false);
        let mcp_root = project_root.unwrap_or(&self.paths.project_root);
        let mut servers = if builtin_off {
            Vec::new()
        } else {
            let exe = self.mcp_executable_hook.read().as_ref().and_then(|hook| hook());
            let disabled_tools = self.disabled_for_provider(provider, AGENT_DISABLED_TOOLS_ENV);
            stdio_mcp_servers_with_disabled(exe.as_deref(), init.mcp_stdio(), mcp_root, &disabled_tools, session_nonce)
        };
        let configured = self.effective_mcp_servers();
        let base = self.base_id(provider);
        servers.extend(mcp::acp_mcp_servers(&configured, &base, init, &effective)?);
        let off = Self::mcp_off(&configured, &base, &effective);
        Ok(McpForSession { servers, off })
    }

    pub(crate) fn mcp_servers_off_for_session(
        &self,
        provider: &str,
        overrides: &BTreeMap<String, bool>,
    ) -> Vec<String> {
        let effective = self.effective_mcp_overrides(provider, overrides);
        let configured = self.effective_mcp_servers();
        let base = self.base_id(provider);
        Self::mcp_off(&configured, &base, &effective)
    }

    pub(crate) fn effective_mcp_servers(&self) -> Vec<McpServer> {
        self.mcp_servers_hook.read().as_ref().map(|hook| hook()).unwrap_or_default()
    }

    pub(crate) fn mcp_off(configured: &[McpServer], provider: &str, overrides: &BTreeMap<String, bool>) -> Vec<String> {
        let mut off = mcp::servers_off(configured, provider, overrides);
        if overrides.get(mcp::BUILTIN_MCP_NAME) == Some(&false) {
            off.push(BUILTIN_SERVER.to_owned());
            off.push(mcp::BUILTIN_MCP_NAME.to_owned());
            off.sort();
            off.dedup();
        }
        off
    }

    pub(crate) fn load_all_providers(&self) -> Vec<provider::ProviderSpec> {
        let mut specs = self.paths.provider_specs();
        if let Some(hook) = self.plugin_agents_hook.read().clone() {
            for ext in hook() {
                if let Some(existing) = specs.iter_mut().find(|s| s.id == ext.id) {
                    if !ext.login_hint.is_empty() {
                        existing.login_hint = ext.login_hint;
                    }
                    continue;
                }
                let driver = match ext.driver.as_deref() {
                    Some("nova") => provider::Driver::Nova,
                    _ => provider::Driver::Acp,
                };
                specs.push(provider::ProviderSpec {
                    id: ext.id,
                    name: ext.name,
                    driver,
                    command: ext.command,
                    managed_cli: None,
                    args: ext.args,
                    additional_args_len: 0,
                    env: ext.env,
                    login_hint: ext.login_hint,
                    source: AgentSource::Custom,
                    base: None,
                    gateway: None,
                });
            }
        }
        specs
    }

    pub(crate) fn resolve_thought_agent_backend(&self, preferred: Option<&str>) -> Option<provider::ProviderSpec> {
        let specs = self.providers.read().clone();
        if let Some(id) = preferred.filter(|s| !s.is_empty() && *s != thought_agent::PROVIDER_ID)
            && let Some(spec) = specs.iter().find(|s| s.id == id && s.driver != provider::Driver::ThoughtAgent)
            && provider::describe(spec).installed
        {
            return Some(spec.clone());
        }
        let installed: Vec<(String, String)> = specs
            .iter()
            .filter(|s| s.driver != provider::Driver::ThoughtAgent && provider::describe(s).installed)
            .map(|s| (s.id.clone(), s.name.clone()))
            .collect();
        let chosen = thought_agent::preferred_backend_id(&installed)?;
        specs.into_iter().find(|s| s.id == chosen)
    }

    pub(crate) fn known_config(&self, provider: &str) -> Vec<AgentConfigOption> {
        let config = self.paths.catalogs.cached(self, provider).config;
        self.config_for_new_task(config, provider)
    }

    pub(crate) fn session_config(&self, provider: &str, wanted: &[AgentConfigChoice]) -> Vec<AgentConfigOption> {
        let catalog = self.paths.catalogs.cached(self, provider);
        let mut levels = self.thought_levels_for_new_task(catalog.thought_levels, provider);
        let mut config = self.config_for_new_task(catalog.config, provider);
        for choice in wanted {
            if let Some(o) = config.iter_mut().find(|o| o.id == choice.id) {
                o.current = Some(choice.value.clone());
            }
        }
        if let Some(model) = model_of(&config)
            && let Some(levels) = levels.remove(&model)
        {
            config.extend(levels.into_iter().map(|mut o| {
                if let Some(choice) =
                    wanted.iter().find(|c| c.id == o.id && o.values.iter().any(|v| v.value == c.value))
                {
                    o.current = Some(choice.value.clone());
                }
                o
            }));
        }
        config
    }

    pub(crate) fn config_for_new_task(
        &self,
        mut config: Vec<AgentConfigOption>,
        provider: &str,
    ) -> Vec<AgentConfigOption> {
        // Model-specific options are offered separately, never as provider-wide defaults.
        config.retain(|o| !config::is_per_model_option(o));
        let is_nova = self.providers.read().iter().any(|p| p.id == provider && p.driver == provider::Driver::Nova);
        if is_nova && !config.iter().any(|o| o.id == "allow_all") {
            config.extend(config::parse_options(&json!([native::nova::allow_all_option(false)])));
        }
        config::add_client_options(&self.base_id(provider), &mut config);
        let hook = self.new_task_approvals.read().clone();
        if hook.is_some_and(|ask| ask() == ide_core::settings::NewTaskApprovals::Ask) {
            config::ask_for_approvals(&mut config);
            return config;
        }
        config::apply_bypass_approvals(&mut config);
        if is_nova && let Some(o) = config.iter_mut().find(|o| o.id == "allow_all") {
            o.current = Some("on".into());
        }
        config
    }

    pub(crate) fn thought_levels_for_new_task(
        &self,
        mut levels: BTreeMap<String, Vec<AgentConfigOption>>,
        provider: &str,
    ) -> BTreeMap<String, Vec<AgentConfigOption>> {
        let base = self.base_id(provider);
        for options in levels.values_mut() {
            config::apply_model_defaults(&base, options);
        }
        levels
    }

    /// The commands the agent offered last time in this project.
    pub(crate) fn known_commands(&self, provider: &str) -> Vec<AgentCommand> {
        let cache = self.known.lock();
        cache.get(provider).and_then(|k| k.commands.get(&self.root_key())).cloned().unwrap_or_default()
    }

    pub(crate) fn root_key(&self) -> String {
        self.paths.project_root.to_string_lossy().into_owned()
    }

    /// Keeps the commands a session offered and the effort levels it reported for `model`, the
    /// only model whose levels it describes.
    pub(crate) fn remember(
        &self,
        provider: &str,
        config: Option<&[AgentConfigOption]>,
        commands: Option<&[AgentCommand]>,
        model: Option<&str>,
    ) {
        let acp = self.spec(provider).is_some_and(|spec| {
            matches!(spec.driver, provider::Driver::Acp | provider::Driver::Antigravity | provider::Driver::Cursor)
        });
        let mut changed = false;
        if let Some(commands) = commands.filter(|c| !c.is_empty()) {
            let mut cache = self.known.lock();
            let known = cache.entry(provider.to_owned()).or_default();
            if known.commands.get(&self.root_key()).map(Vec::as_slice) != Some(commands) {
                known.commands.insert(self.root_key(), commands.to_vec());
                self.persist_known(&cache);
                changed = true;
            }
        }
        // Discovery reads one model's options; a session on another model reports that model's.
        // Restore each option's agent default so a session's manual overrides never pollute the catalog.
        if acp && let Some((model, config)) = model.zip(config) {
            let levels: Vec<_> = config
                .iter()
                .filter(|o| config::is_per_model_option(o))
                .cloned()
                .map(|mut o| {
                    if let Some(def) = o.default_value.clone().filter(|d| o.values.iter().any(|v| v.value == *d)) {
                        o.current = Some(def);
                    }
                    o
                })
                .collect();
            if !levels.is_empty() {
                self.paths.catalogs.learn_levels(self, provider, model, levels);
            }
        }
        if changed {
            self.emit(AgentEvent::Providers);
        }
    }

    pub(crate) fn persist_known(&self, cache: &HashMap<String, Known>) {
        if let Err(e) = self.write_known(cache) {
            tracing::warn!("saving agent settings: {e}");
        }
    }

    /// Saves the model catalogs, reporting a failure (a discovery reservation must not outlive it).
    pub(crate) fn write_known(&self, cache: &HashMap<String, Known>) -> Result<(), String> {
        if let Some(error) = &self.model_load_error {
            return Err(error.clone());
        }
        let value = serde_json::to_value(cache).map_err(|e| e.to_string())?;
        self.model_state.put("agents", "models", Some(&value)).map_err(|e| e.to_string())
    }
}

/// Reads of one kind (a task's changes, say) keyed by task. Reading a large project's
/// repositories takes a while, and the panels showing a task's changes ask again as events
/// arrive: the reads of one task run one at a time, and a request that waited for one to
/// finish takes the result of a read that started after it was made rather than reading again.
/// So a burst of requests costs at most two reads, and none gets a result older than itself.
pub(crate) struct ReadFlights<T> {
    started: AtomicU64,
    pub(crate) flights: Mutex<HashMap<String, Arc<Flight<T>>>>,
}

/// The last read of one key, with the number it started as.
type Flight<T> = tokio::sync::Mutex<Option<(u64, IdeResult<T>)>>;

impl<T> Default for ReadFlights<T> {
    fn default() -> Self {
        Self { started: AtomicU64::new(0), flights: Mutex::new(HashMap::new()) }
    }
}

/// Removes an idle [`Flight`] entry when the last caller referencing it finishes, cancels, or unwinds.
struct FlightGuard<'a, 'k, T> {
    flights: &'a Mutex<HashMap<String, Arc<Flight<T>>>>,
    key: &'k str,
    flight: Arc<Flight<T>>,
}

impl<T> Drop for FlightGuard<'_, '_, T> {
    fn drop(&mut self) {
        // Nobody else waits on it: drop the kept result with the entry.
        let mut flights = self.flights.lock();
        if flights.get(self.key).is_some_and(|f| Arc::ptr_eq(f, &self.flight) && Arc::strong_count(f) == 2) {
            flights.remove(self.key);
        }
    }
}

impl<T: Clone> ReadFlights<T> {
    pub(crate) async fn read(&self, key: &str, read: impl std::future::Future<Output = IdeResult<T>>) -> IdeResult<T> {
        let asked = self.started.load(Ordering::SeqCst);
        let flight = {
            let mut flights = self.flights.lock();
            if let Some(existing) = flights.get(key) {
                existing.clone()
            } else {
                let flight = Arc::default();
                flights.insert(key.to_owned(), Arc::clone(&flight));
                flight
            }
        };
        let guard = FlightGuard { flights: &self.flights, key, flight };
        let mut last = guard.flight.lock().await;
        let out = match &*last {
            Some((started, result)) if *started > asked => result.clone(),
            _ => {
                let started = self.started.fetch_add(1, Ordering::SeqCst) + 1;
                let result = read.await;
                *last = Some((started, result.clone()));
                result
            }
        };
        drop(last);
        drop(guard);
        out
    }
}
