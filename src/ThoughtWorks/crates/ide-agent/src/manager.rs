//! `AgentManager`: per-project coding agent lifecycle, providers, tasks, skills, and MCP.

use crate::conversation::Conversation;
use crate::*;
use ide_core::{IdeError, IdeResult, IpcPath};
use ide_jsonrpc::{Framing, Peer, RpcError};
use ide_vcs::Repo;
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
#[cfg(test)]
use std::time::Duration;

/// The agent tasks of one project.
pub struct AgentManager {
    pub(crate) shared: Arc<Shared>,
    pub(crate) tasks: Arc<RwLock<HashMap<String, Arc<Task>>>>,
    pub(crate) swarms: swarm::Swarms,
}

fn is_task_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl AgentManager {
    #[cfg(test)]
    pub(crate) fn set_idle_release(&self, delay: Duration) {
        self.shared.idle_release_ms.store(delay.as_millis() as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn set_network_probe(&self, probe: impl Fn(&str) -> bool + Send + Sync + 'static) {
        *self.shared.network_probe_hook.write() = Some(Arc::new(probe));
    }

    #[cfg(test)]
    pub(crate) fn set_network_probe_delays(&self, initial_ms: u64, max_ms: u64) {
        self.shared.network_probe_initial_ms.store(initial_ms, Ordering::Relaxed);
        self.shared.network_probe_max_ms.store(max_ms, Ordering::Relaxed);
    }

    /// Loads the project's saved tasks. Spawned work runs on `runtime`.
    pub fn new(paths: AgentPaths, runtime: tokio::runtime::Handle) -> Self {
        Self::new_with_live_tasks(paths, runtime, &HashSet::new())
    }

    /// Loads the project's saved tasks, leaving `externally_live` tasks (currently running in
    /// another ThoughtWorks worker process) untouched instead of marking them interrupted.
    pub fn new_with_live_tasks(
        paths: AgentPaths,
        runtime: tokio::runtime::Handle,
        externally_live: &HashSet<String>,
    ) -> Self {
        let providers = Arc::new(RwLock::new(paths.provider_specs()));
        let providers_weak = Arc::downgrade(&providers);
        let mcp_http_endpoint_hook: Arc<RwLock<Option<Arc<McpHttpEndpointFn>>>> = Arc::new(RwLock::new(None));
        let nova_mcp_hook = mcp_http_endpoint_hook.clone();
        let nova_project_root = paths.project_root.clone();
        let copilot_catalogs = paths.catalogs.copilot_catalogs().clone();
        let connector: Connector = Arc::new(move |spec, cwd, client, on_stderr| {
            // Antigravity and Claude spawn child processes on demand (quota refresh / per-turn CLI)
            // and resolve live proxy settings themselves from raw `spec.env`.
            if matches!(spec.driver, provider::Driver::Antigravity | provider::Driver::Claude) {
                return match spec.driver {
                    provider::Driver::Antigravity => {
                        let provider_id = spec.id.clone();
                        let fallback_env = spec.env.clone();
                        let weak = providers_weak.clone();
                        let live_env: native::antigravity::LiveEnvFn = Arc::new(move || {
                            weak.upgrade()
                                .and_then(|list| {
                                    list.read().iter().find(|p| p.id == provider_id).map(|p| p.env.clone())
                                })
                                .unwrap_or_else(|| fallback_env.clone())
                        });
                        native::antigravity::connect_with_env(spec, cwd, client, on_stderr, Some(live_env))
                    }
                    provider::Driver::Claude => native::claude::connect(spec, cwd, client, on_stderr),
                    _ => unreachable!(),
                };
            }
            let mut spec = spec.clone();
            apply_agent_proxy_env(&mut spec.env);
            match spec.driver {
                provider::Driver::Acp => {
                    Peer::spawn_framed(spec.executable(), &spec.args, cwd, &spec.env, client, on_stderr, Framing::Lines)
                }
                provider::Driver::Codex => native::codex::connect(&spec, cwd, client, on_stderr),
                provider::Driver::Claude => native::claude::connect(&spec, cwd, client, on_stderr),
                provider::Driver::Copilot => {
                    native::copilot::connect(&spec, cwd, client, on_stderr, copilot_catalogs.clone())
                }
                provider::Driver::Cursor => native::cursor::connect(&spec, cwd, client, on_stderr),
                provider::Driver::Antigravity => unreachable!(),
                provider::Driver::Nova => {
                    let builtin_mcp = shared::resolve_builtin_mcp_http(&nova_mcp_hook, &nova_project_root, &spec.env);
                    native::nova::connect(&spec, cwd, builtin_mcp, client, on_stderr)
                }
                provider::Driver::ThoughtAgent => native::thought_agent::connect(&spec, cwd, client, on_stderr),
            }
        });
        Self::with_connector_and_providers(
            paths,
            runtime,
            connector,
            providers,
            mcp_http_endpoint_hook,
            externally_live,
        )
    }

    #[cfg(test)]
    pub(crate) fn with_connector(paths: AgentPaths, runtime: tokio::runtime::Handle, connector: Connector) -> Self {
        let providers = Arc::new(RwLock::new(paths.provider_specs()));
        Self::with_connector_and_providers(
            paths,
            runtime,
            connector,
            providers,
            Arc::new(RwLock::new(None)),
            &HashSet::new(),
        )
    }

    /// [`Self::with_connector`], leaving `externally_live` tasks running as another worker would.
    #[cfg(test)]
    pub(crate) fn with_connector_and_live(
        paths: AgentPaths,
        runtime: tokio::runtime::Handle,
        connector: Connector,
        externally_live: &HashSet<String>,
    ) -> Self {
        let providers = Arc::new(RwLock::new(paths.provider_specs()));
        Self::with_connector_and_providers(
            paths,
            runtime,
            connector,
            providers,
            Arc::new(RwLock::new(None)),
            externally_live,
        )
    }

    pub(crate) fn with_connector_and_providers(
        paths: AgentPaths,
        runtime: tokio::runtime::Handle,
        connector: Connector,
        providers: Arc<RwLock<Vec<provider::ProviderSpec>>>,
        mcp_http_endpoint_hook: Arc<RwLock<Option<Arc<McpHttpEndpointFn>>>>,
        externally_live: &HashSet<String>,
    ) -> Self {
        let (known, model_state, model_load_error) = paths.catalogs.store(&paths);
        let sessions = ide_store::sessions::SessionsRepo::new(
            ide_store::app_store(app_state_dir(&paths)),
            ide_store::project_key(&paths.project_root),
        );
        let checkpoint_store = checkpoint_retention::StoreLease::open(&paths.store_dir)
            .map_err(|error| tracing::warn!("opening agent checkpoint store: {error}"))
            .ok();
        let shared = Arc::new(Shared {
            checkpoint_store: Mutex::new(checkpoint_store),
            providers_flight: Mutex::new(None),
            paths,
            runtime,
            connector,
            sinks: RwLock::new(HashMap::new()),
            security: RwLock::new(None),
            new_task_approvals: RwLock::new(None),
            repo_trust: RwLock::new(None),
            dispatch_trust: RwLock::new(None),
            scheduled_blocked: RwLock::new(None),
            externally_live_tasks: Mutex::new(externally_live.clone()),
            mcp_session_nonces: Arc::new(Mutex::new(HashMap::new())),
            swarm_mcp: Default::default(),
            recovery_settings: RwLock::new(None),
            network_probe_hook: RwLock::new(None),
            network_probe_initial_ms: AtomicU64::new(NETWORK_PROBE_INITIAL_MS),
            network_probe_max_ms: AtomicU64::new(NETWORK_PROBE_MAX_MS),
            instance_id: uuid::Uuid::new_v4().simple().to_string(),
            reconciled: AtomicBool::new(false),
            carry_compact_history: RwLock::new(None),
            workspace_roots: RwLock::new(None),
            git_executable: RwLock::new(None),
            git_enabled: RwLock::new(None),
            change_reads: Arc::new(tokio::sync::Semaphore::new(MAX_CHANGE_READS)),
            change_flights: ReadFlights::default(),
            grouped_flights: ReadFlights::default(),
            turn_flights: ReadFlights::default(),
            known,
            model_state,
            model_load_error,
            sessions,
            providers,
            gateway: Mutex::new(gateway::State::default()),
            probes: Mutex::new(HashMap::new()),
            no_session_list: Mutex::default(),
            listed_sessions: Mutex::default(),
            terminal_auth_args: RwLock::new(HashMap::new()),
            copilot_acp_fallback: Mutex::new(HashSet::new()),
            idle_release_ms: AtomicU64::new(IDLE_RELEASE.as_millis() as u64),
            mcp_servers_hook: RwLock::new(None),
            mcp_executable_hook: RwLock::new(None),
            mcp_http_endpoint_hook,
            machines: RwLock::new(None),
            skills_policy_hook: RwLock::new(None),
            memory_policy_hook: RwLock::new(None),
            plugins_policy_hook: RwLock::new(None),
            plugin_agents_hook: RwLock::new(None),
            plugin_mcp_bridge: RwLock::new(None),
            orchestrator: RwLock::new(Weak::new()),
            dispatcher: RwLock::new(None),
            agent_context: RwLock::new(None),
            wiki: RwLock::new(None),
            context_sync_pending: Mutex::new(HashMap::new()),
            context_sync_active: Mutex::new(HashSet::new()),
            attention_seq: AtomicU64::new(0),
            all_tasks: std::sync::OnceLock::new(),
            judge_claim_lock: Mutex::new(()),
            shutdown_epoch: AtomicU64::new(0),
            browser_pro_auth: Mutex::new(shared::BrowserProAuthState::default()),
            browser_pro_auth_cv: parking_lot::Condvar::new(),
        });
        import_task_files(&shared);
        shared.paths.catalogs.subscribe(&shared);
        let mut tasks = HashMap::new();
        let stored = shared.sessions.list_metadata().unwrap_or_else(|e| {
            tracing::warn!("loading agent tasks: {e}");
            Vec::new()
        });
        let mut saved = Vec::new();
        let mut all_readable = true;
        for row in stored {
            let id = row.id.clone();
            match serde_json::from_value::<TaskFile>(upgrade(row.metadata.clone())) {
                Ok(mut file) => {
                    file.task.normalize_after_restart(externally_live.contains(&file.task.id));
                    saved.push(checkpoint_retention::SavedTask {
                        file,
                        has_entries: row.has_entries,
                        metadata: row.metadata,
                    });
                }
                Err(e) => {
                    all_readable = false;
                    tracing::warn!("skipping agent task {id}: {e}");
                }
            }
        }
        // Expire file checkpoints of tasks inactive for 30 days (#9613), before any task is shared.
        {
            let mut guard = shared.checkpoint_store.lock();
            if let Some(lease) = guard.as_mut()
                && lease.can_sweep()
            {
                checkpoint_retention::sweep(
                    &shared.paths.store_dir,
                    &shared.sessions,
                    &mut saved,
                    all_readable,
                    externally_live,
                    now_ms(),
                );
                // An exclusive lease that can't be downgraded would block every later opener: drop it.
                if let Err(error) = lease.finish_sweep() {
                    tracing::warn!("finishing agent checkpoint sweep: {error}");
                    *guard = None;
                }
            }
        }
        for checkpoint_retention::SavedTask { file, has_entries, .. } in saved {
            let task = Task::restore_lazy(file, has_entries, shared.clone());
            tasks.insert(task.id.clone(), task);
        }
        let swarms = swarm::Swarms::load(swarm::dir_for(&shared.paths.store_dir));
        let tasks = Arc::new(RwLock::new(tasks));
        let _ = shared.all_tasks.set(Arc::downgrade(&tasks));
        let mgr = Self { shared, tasks, swarms };
        mgr.prune_all_sessions();
        mgr.sweep_orphan_store_dirs();
        mgr
    }

    /// Routes events to `sink` (replacing the previous subscriber); returns every task.
    pub fn subscribe(&self, sink: AgentSink) -> Vec<AgentTask> {
        self.subscribe_as("", sink)
    }

    /// Routes events to `sink` too, replacing only the sink `subscriber` (a view of the project) had.
    pub fn subscribe_as(&self, subscriber: &str, sink: AgentSink) -> Vec<AgentTask> {
        self.shared.sinks.write().insert(subscriber.to_owned(), sink);
        self.list_tasks()
    }

    /// Returns a snapshot of every user-visible task in this project, newest updated first.
    pub fn list_tasks(&self) -> Vec<AgentTask> {
        let mut tasks: Vec<AgentTask> = self
            .tasks
            .read()
            .values()
            .filter_map(|t| {
                let s = t.state.lock();
                (!s.hidden).then(|| s.snapshot())
            })
            .collect();
        tasks.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms));
        tasks
    }

    /// Returns a snapshot of a single task by `id`, including hidden background tasks.
    pub fn task_snapshot(&self, id: &str) -> Option<AgentTask> {
        let task = self.tasks.read().get(id).cloned()?;
        let s = task.state.lock();
        Some(s.snapshot())
    }

    /// Collects live in-memory non-hidden, non-ephemeral, unarchived sessions from this window
    /// for cross-window ThoughtReverie scanning (captures freshly updated turns even before
    /// DuckDB persistence finishes).
    pub fn live_unarchived_sessions(&self, since_ms: f64) -> Vec<ide_store::sessions::CrossProjectTaskRow> {
        let project_key = self.shared.context_project_key();
        let handles: Vec<Arc<Task>> = self.tasks.read().values().cloned().collect();
        let mut out = Vec::new();
        for handle in handles {
            let s = handle.state.lock();
            if s.hidden || s.ephemeral || s.task.status == AgentStatus::Archived || s.task.updated_ms < since_ms {
                continue;
            }
            if !s.history.is_loaded() {
                continue;
            }
            let Ok(task_val) = serde_json::to_value(&s.task) else {
                continue;
            };
            let mut entries = Vec::new();
            for (seq, entry) in s.history.conversation.main.entries.iter().enumerate() {
                match entry {
                    AgentEntry::User { text, sent_ms, .. } if !text.trim().is_empty() => {
                        entries.push(ide_store::sessions::AgentEntryRow {
                            session_ord: 0,
                            seq: seq as u64,
                            kind: "user".into(),
                            role: Some("user".into()),
                            text: Some(text.clone()),
                            payload: Value::Null,
                            at: *sent_ms,
                        });
                    }
                    AgentEntry::Agent { text } if !text.trim().is_empty() => {
                        entries.push(ide_store::sessions::AgentEntryRow {
                            session_ord: 0,
                            seq: seq as u64,
                            kind: "agent".into(),
                            role: Some("agent".into()),
                            text: Some(text.clone()),
                            payload: Value::Null,
                            at: Some(s.task.updated_ms),
                        });
                    }
                    _ => {}
                }
            }
            if entries.is_empty() {
                continue;
            }
            let mut meta = serde_json::Map::with_capacity(1);
            meta.insert("task".to_owned(), task_val);
            out.push(ide_store::sessions::CrossProjectTaskRow {
                project_key: project_key.clone(),
                id: s.task.id.clone(),
                updated_ms: s.task.updated_ms,
                metadata: Value::Object(meta),
                entries,
            });
        }
        out
    }

    /// A closed view releases its sink, never the task or its agent process.
    pub fn unsubscribe(&self, subscriber: &str) {
        self.shared.sinks.write().remove(subscriber);
    }

    /// Who [`Self::subscribe_as`] subscribed.
    pub fn subscribers(&self) -> Vec<String> {
        self.shared.sinks.read().keys().cloned().collect()
    }

    /// Sets the callback used to read the active command execution security policy.
    pub fn has_live_work(&self) -> bool {
        self.tasks.read().values().any(|task| {
            let state = task.state.lock();
            if state.hidden {
                return false;
            }
            state.busy
                || !state.background_tasks.is_empty()
                || matches!(state.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput)
        })
    }

    pub fn set_security_hook(&self, hook: SecurityHook) {
        *self.shared.security.write() = Some(hook);
    }

    /// Sets the callback that reads which approvals new tasks start with.
    pub fn set_new_task_approvals_hook(&self, hook: NewTaskApprovalsHook) {
        *self.shared.new_task_approvals.write() = Some(hook);
    }

    /// Sets the callback that verifies whether a canonical Git repository root is trusted
    /// before creating a worktree in it.
    pub fn set_repo_trust_hook(&self, hook: RepoTrustHook) {
        *self.shared.repo_trust.write() = Some(hook);
    }

    /// Sets the callback that re-checks persisted trust right before dispatching a scheduled turn.
    pub fn set_dispatch_trust_hook(&self, hook: DispatchTrustHook) {
        *self.shared.dispatch_trust.write() = Some(hook);
    }

    /// Sets the callback invoked when a queued scheduled turn is blocked at dispatch time.
    pub fn set_scheduled_blocked_hook(&self, hook: ScheduledBlockedHook) {
        *self.shared.scheduled_blocked.write() = Some(hook);
    }

    /// Sets the callback that reads session recovery and transient network retry settings.
    pub fn set_recovery_settings_hook(&self, hook: RecoverySettingsHook) {
        *self.shared.recovery_settings.write() = Some(hook);
    }

    /// Unique identifier for this `AgentManager` process incarnation.
    pub fn instance_id(&self) -> &str {
        &self.shared.instance_id
    }

    /// Sets the callback that reads whether resuming a saved conversation in a new backend
    /// session should prepend a compact summary of prior turns on the first prompt.
    pub fn set_carry_compact_history_hook(&self, hook: Arc<dyn Fn() -> bool + Send + Sync>) {
        *self.shared.carry_compact_history.write() = Some(hook);
    }

    /// Sets the callback that lists the workspace roots offered to agents besides a task's own.
    pub fn set_workspace_roots_hook(&self, hook: WorkspaceRootsHook) {
        *self.shared.workspace_roots.write() = Some(hook);
    }

    /// Sets the callback that reads the project's git executable.
    pub fn set_git_executable_hook(&self, hook: GitExecutableHook) {
        *self.shared.git_executable.write() = Some(hook);
    }

    /// Sets the callback that tells whether Git integration is on; off, tasks run no git.
    pub fn set_git_enabled_hook(&self, hook: GitEnabledHook) {
        *self.shared.git_enabled.write() = Some(hook);
    }

    /// Directory holding linked Git worktrees created for agent tasks of this project.
    pub fn worktrees_dir(&self) -> &Path {
        &self.shared.paths.worktrees_dir
    }

    /// The agents (custom ones re-read), whether each is installed, and what they offered last time.
    /// Callers that ask while a listing runs share it: each one resolves every agent's
    /// programs on `PATH`, and windows ask together (a project opening, a phone joining).
    pub fn providers(&self) -> Vec<AgentProvider> {
        let (flight, leader) = {
            let mut running = self.shared.providers_flight.lock();
            match running.as_ref() {
                Some(flight) => (flight.clone(), false),
                None => {
                    let flight: ProvidersFlight = Arc::default();
                    *running = Some(flight.clone());
                    (flight, true)
                }
            }
        };
        let (result, done) = &*flight;
        if !leader {
            let mut result = result.lock();
            while result.is_none() {
                done.wait(&mut result);
            }
            return result.clone().unwrap_or_default();
        }
        struct Finish<'a>(&'a Shared, &'a ProvidersFlight);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                let mut result = self.1.0.lock();
                // A listing that panicked leaves the waiters an empty list rather than waiting forever.
                result.get_or_insert_with(Vec::new);
                self.1.1.notify_all();
                drop(result);
                self.0.providers_flight.lock().take();
            }
        }
        let finish = Finish(&self.shared, &flight);
        let providers = ide_core::process::with_lookup_cache(|| self.list_providers());
        *result.lock() = Some(providers.clone());
        drop(finish);
        providers
    }

    fn list_providers(&self) -> Vec<AgentProvider> {
        let specs = self.shared.load_all_providers();
        {
            let mut prev = self.shared.providers.write();
            let mut probes = self.shared.probes.lock();
            probes.retain(|id, _| {
                let old = prev.iter().find(|p| &p.id == id);
                let new = specs.iter().find(|p| &p.id == id);
                matches!((old, new), (Some(a), Some(b)) if a.executable() == b.executable() && a.args == b.args && a.env == b.env)
            });
            *prev = specs.clone();
        }
        let in_use: std::collections::HashSet<String> = self
            .tasks
            .read()
            .values()
            .filter_map(|t| {
                let s = t.state.lock();
                (!s.hidden).then(|| s.task.provider.clone())
            })
            .collect();
        let terminal_auth = self.shared.terminal_auth_args.read();
        let mut list: Vec<AgentProvider> = specs
            .iter()
            .filter(|p| !provider::is_unlisted(p) || in_use.contains(&p.id))
            .map(|p| {
                let mut info = provider::describe_with_login(
                    p,
                    &self.shared.paths.project_root,
                    terminal_auth.get(&p.id).map(Vec::as_slice),
                );
                if !info.installed
                    && !info.command_overridden
                    && info.can_check_cli_update
                    && let Some(pkg) = cli_update::package(&p.id)
                {
                    info.cli_install_command = cli_update::install_command(&self.shared.paths.cli_dir.join(&p.id), pkg);
                }
                let catalog = self.shared.paths.catalogs.cached(&self.shared, &p.id);
                info.config = self.shared.config_for_new_task(catalog.config, &p.id);
                info.thought_levels = self.shared.thought_levels_for_new_task(catalog.thought_levels, &p.id);
                info.commands = self.shared.known_commands(&p.id);
                info
            })
            .collect();
        drop(terminal_auth);
        let installed_backends: Vec<(String, String)> = list
            .iter()
            .filter(|p| p.id != thought_agent::PROVIDER_ID && p.installed)
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        if let Some(ta) = list.iter_mut().find(|p| p.id == thought_agent::PROVIDER_ID) {
            ta.installed = true;
            ta.config.retain(|o| o.id != thought_agent::BACKEND_OPTION);
            ta.config.insert(
                0,
                thought_agent::backend_config_option(&installed_backends, thought_agent::INDEPENDENT_BACKEND),
            );
        }
        list
    }

    /// The built-in id agent `id` is an instance of, or else `id` itself.
    pub fn base_provider_id(&self, id: &str) -> String {
        self.shared.base_id(id)
    }

    /// Resolves the interactive sign-in command for agent `id`.
    pub fn login_launch(&self, id: &str) -> IdeResult<LoginLaunch> {
        let specs = self.shared.load_all_providers();
        let spec = specs
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| IdeError::not_found(format!("unknown agent '{id}'")))?;
        let terminal_args = self.shared.terminal_auth_args.read().get(id).cloned();
        let launch = spec.login_launch(&self.shared.paths.project_root, terminal_args.as_deref())?;
        self.shared.paths.catalogs.clear_failed_cooldown(&self.shared, id);
        Ok(launch)
    }

    /// Queries Copilot's default CLI sign-in status alongside authenticated `gh` accounts.
    pub async fn copilot_auth_status(&self) -> CopilotAuthStatus {
        let spec = self.shared.paths.provider_specs().into_iter().find(|p| p.id == "copilot");
        let status = copilot_auth_status_for(spec, &self.shared.paths.project_root).await;
        if status.authenticated || !status.gh_accounts.is_empty() {
            self.shared.paths.catalogs.clear_failed_cooldown(&self.shared, "copilot");
        }
        status
    }

    /// Overrides `id`'s command through its agent file, or returns a built-in agent to
    /// auto-detection with `None`. Supports built-in, custom, and plugin-contributed agents.
    pub fn set_builtin_command(&self, id: &str, command: Option<String>) -> IdeResult<()> {
        let Some(dir) = self.shared.paths.custom_agents_dir.clone() else {
            return Err(IdeError::unavailable("there is no custom agents directory"));
        };
        let fallback = self.shared.providers.read().iter().find(|s| s.id == id).cloned();
        provider::set_command_with_fallback(&dir, self.shared.env_secrets(), id, command.as_deref(), fallback.as_ref())
    }

    /// Atomically replaces this manager's runtime gateway bindings (missing ids are unbound).
    /// Only native `claude` and `codex` are accepted. No files or parent environment are changed.
    ///
    /// Returns `Unavailable`, without changing anything, if an affected provider has a
    /// connected session (including idle sessions), a starting connection or an in-flight
    /// probe. Identical bindings and changes to other providers are allowed. The host can
    /// ask the user to close/archive affected sessions and retry; this method never kills
    /// a task. Call it before starting or restoring sessions, on each project manager.
    /// Successful changes invalidate affected probe caches and emit `Providers`.
    pub fn set_gateway_bindings(&self, bindings: HashMap<String, AgentGatewayBinding>) -> IdeResult<()> {
        self.prepare_gateway_bindings(bindings)?.commit();
        Ok(())
    }

    /// Validates a replacement without applying it and blocks new starts/changes
    /// until the returned guard is committed or dropped. Uses the same validation
    /// and live/starting-session checks as [`Self::set_gateway_bindings`].
    ///
    /// For multiple projects, hold the host's synchronous gateway-control mutex,
    /// prepare each distinct manager, save the gateway configuration, then commit
    /// all guards. Dropping guards on any error leaves every manager unchanged.
    /// New project initialization must use that same host mutex. Do not hold the
    /// guards across `.await` or re-enter a guarded manager before commit/drop.
    pub fn prepare_gateway_bindings(
        &self,
        bindings: HashMap<String, AgentGatewayBinding>,
    ) -> IdeResult<PreparedGatewayBindings<'_>> {
        PreparedGatewayBindings::new(&self.shared, bindings)
    }

    /// Sets the extra arguments of a directly launched built-in ACP agent; empty resets them.
    pub fn set_builtin_additional_args(&self, id: &str, args: Vec<String>) -> IdeResult<()> {
        let Some(dir) = self.shared.paths.custom_agents_dir.as_deref() else {
            return Err(IdeError::unavailable("there is no custom agents directory"));
        };
        provider::set_builtin_additional_args(dir, self.shared.env_secrets(), id, args)
    }

    /// Sets the environment variables `id` starts with; empty clears them.
    /// Supports built-in, custom, and plugin-contributed agents.
    pub fn set_builtin_env(&self, id: &str, env: std::collections::BTreeMap<String, String>) -> IdeResult<()> {
        let Some(dir) = self.shared.paths.custom_agents_dir.clone() else {
            return Err(IdeError::unavailable("there is no custom agents directory"));
        };
        let fallback = self.shared.providers.read().iter().find(|s| s.id == id).cloned();
        provider::set_env_with_fallback(&dir, self.shared.env_secrets(), id, env, fallback.as_ref())?;
        self.shared.paths.catalogs.evict_if_idle(&self.shared, id);
        self.shared.paths.catalogs.copilot_catalogs().clear();
        *self.shared.providers.write() = self.shared.load_all_providers();
        self.shared.emit(AgentEvent::Providers);
        Ok(())
    }

    /// Saves a new custom ACP agent, or an instance of a built-in agent, through its agent file.
    pub fn save_custom_agent(&self, input: CustomAgentInput) -> IdeResult<()> {
        let Some(dir) = self.shared.paths.custom_agents_dir.clone() else {
            return Err(IdeError::unavailable("there is no custom agents directory"));
        };
        provider::save_custom(&dir, self.shared.env_secrets(), &input)?;
        *self.shared.providers.write() = self.shared.load_all_providers();
        Ok(())
    }

    /// Removes a custom agent's file (registry installs go through `registry_remove`).
    pub fn remove_custom_agent(&self, id: &str) -> IdeResult<()> {
        let Some(dir) = self.shared.paths.custom_agents_dir.clone() else {
            return Err(IdeError::unavailable("there is no custom agents directory"));
        };
        provider::remove_custom(&dir, self.shared.env_secrets(), id)?;
        *self.shared.providers.write() = self.shared.load_all_providers();
        self.shared.paths.catalogs.evict_if_idle(&self.shared, id);
        Ok(())
    }

    /// Imports a JetBrains `acp.json` file's `agent_servers` entries as custom agents.
    pub fn import_acp_agents(&self, text: &str) -> IdeResult<Vec<AcpImportOutcome>> {
        let Some(dir) = self.shared.paths.custom_agents_dir.clone() else {
            return Err(IdeError::unavailable("there is no custom agents directory"));
        };
        provider::import_acp(&dir, self.shared.env_secrets(), text)
    }

    /// Registers this `AgentManager` so `ThoughtEngine` sessions can discover, spawn, dispatch, and read other agents.
    pub fn attach_orchestrator(self: &Arc<Self>) {
        *self.shared.orchestrator.write() = Arc::downgrade(self);
    }

    /// Attaches the shared host-level [`AgentDispatcher`] for `window`, enabling ThoughtWorker
    /// to coordinate agents across all open IDE windows.
    pub fn attach_dispatcher(
        self: &Arc<Self>,
        window: impl Into<String>,
        dispatcher: Arc<dispatcher::AgentDispatcher>,
    ) {
        *self.shared.orchestrator.write() = Arc::downgrade(self);
        *self.shared.dispatcher.write() = Some((window.into(), dispatcher));
    }

    /// Attaches the shared host-level LLM Wiki repository so every agent turn can perform
    /// fast pre-turn wiki recall without opening duplicate index threads.
    pub fn attach_wiki(&self, repo: ide_store::wiki::WikiRepo) {
        *self.shared.wiki.write() = Some(repo);
    }

    /// Attaches the shared cross-window DuckDB vectorized agent context store and schedules
    /// an asynchronous reconciliation pass (indexing active sessions not yet up-to-date and
    /// purging archived/deleted ones without loading already-indexed conversations into RAM).
    pub fn attach_context_store(self: &Arc<Self>, repo: ide_store::agent_context::AgentContextRepo) {
        *self.shared.agent_context.write() = Some(repo.clone());
        let project_key = self.shared.context_project_key();
        let project_root = self.shared.paths.project_root.clone();
        let sessions_repo = self.shared.sessions.clone();
        let mut tasks: Vec<(f64, Arc<Task>)> =
            self.tasks.read().values().map(|t| (t.state.lock().task.updated_ms, Arc::clone(t))).collect();
        // Index newest sessions first so the most recent conversations across all projects
        // always take priority during startup reconciliation.
        tasks.sort_by(|a, b| b.0.total_cmp(&a.0));
        self.shared.runtime.spawn_blocking(move || {
            let indexed = repo.indexed_timestamps(&project_key).unwrap_or_default();
            let mut active_ids = Vec::new();
            let mut to_index = Vec::new();
            for (_, task) in tasks {
                let s = task.state.lock();
                if s.ephemeral || s.hidden || s.task.status == AgentStatus::Archived {
                    continue;
                }
                active_ids.push(s.task.id.clone());
                let up_to_date = indexed.get(&s.task.id).is_some_and(|&ts| (ts - s.task.updated_ms).abs() < 1.0);
                if up_to_date {
                    continue;
                }
                let was_loaded = s.history.is_loaded();
                let ctx = crate::context_store::extract_session_context(&project_root, &s);
                let task_id = s.task.id.clone();
                drop(s);
                // If we only loaded this task to index it, release its history back out of RAM.
                if !was_loaded {
                    task.state.lock().history.evict(sessions_repo.clone(), task_id);
                }
                if let Some(ctx) = ctx {
                    to_index.push(ctx);
                }
            }
            if let Err(e) = repo.reconcile_project_sessions(&project_key, &active_ids) {
                tracing::warn!("reconciling agent context store for {project_key}: {e}");
            }
            for snapshot in to_index {
                if let Err(e) = repo.upsert_session(&snapshot) {
                    tracing::warn!("indexing agent session {} into context store: {e}", snapshot.task_id);
                }
            }
        });
    }

    /// Switches a custom or plugin-contributed agent's driver (`"acp"` or `"nova"`).
    pub fn set_custom_driver(&self, id: &str, driver: &str) -> IdeResult<()> {
        let Some(dir) = self.shared.paths.custom_agents_dir.clone() else {
            return Err(IdeError::unavailable("there is no custom agents directory"));
        };
        let fallback = self.shared.providers.read().iter().find(|s| s.id == id).cloned();
        provider::set_driver_with_fallback(&dir, self.shared.env_secrets(), id, driver, fallback.as_ref())
    }

    /// Returns the status of the Nova HTTP server for agent `id`.
    pub fn nova_server_status(&self, id: &str) -> NovaServerStatus {
        let env = self.shared.providers.read().iter().find(|s| s.id == id).map(|s| s.env.clone()).unwrap_or_default();
        native::nova::server_status(id, &env)
    }

    /// Starts (or reuses) the managed Nova HTTP server using the configured agent spec `id`.
    pub fn start_nova_server(&self, id: &str) -> IdeResult<NovaServerStatus> {
        *self.shared.providers.write() = self.shared.load_all_providers();
        let spec = self
            .shared
            .providers
            .read()
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or_else(|| IdeError::not_found(format!("Agent '{id}' is not configured")))?;
        let builtin_mcp = self.shared.builtin_mcp_http_for(&self.shared.paths.project_root, &spec.env);
        native::nova::start_shared_server(
            &spec.id,
            &spec.command,
            &spec.env,
            Some(&self.shared.paths.project_root),
            builtin_mcp,
        )
    }

    /// Stops the singleton Envision Nova server.
    pub fn stop_nova_server(&self) -> NovaServerStatus {
        native::nova::shutdown_shared_server()
    }

    /// Re-reads configured/installed agents, drops cached probes, and notifies subscribers.
    pub fn reload_providers(&self) {
        let specs = self.shared.load_all_providers();
        *self.shared.providers.write() = specs;
        self.shared.probes.lock().clear();
        self.shared.copilot_acp_fallback.lock().clear();
        self.shared.paths.catalogs.copilot_catalogs().clear();
        self.prune_all_sessions();
        self.shared.emit(AgentEvent::Providers);
    }

    /// Maximum number of recent sessions retained for `provider` (1..=100, default 10).
    pub fn max_sessions_for_provider(&self, provider: &str) -> usize {
        self.shared
            .providers
            .read()
            .iter()
            .find(|p| p.id == provider)
            .map(|p| max_sessions_for_env(&p.env))
            .unwrap_or(DEFAULT_MAX_SESSIONS_PER_AGENT)
    }

    /// Prunes the oldest inactive sessions for `provider` when total sessions exceed its retention limit.
    pub fn prune_sessions_for(&self, provider: &str) -> usize {
        let limit = self.max_sessions_for_provider(provider);
        let mut total = 0usize;
        let mut candidates: Vec<(String, f64, f64)> = Vec::new();
        {
            let tasks = self.tasks.read();
            for task in tasks.values() {
                let s = task.state.lock();
                if s.task.provider != provider {
                    continue;
                }
                total += 1;
                let active = s.busy
                    || matches!(s.task.status, AgentStatus::Running | AgentStatus::Starting | AgentStatus::NeedsInput);
                if !active {
                    candidates.push((task.id.clone(), s.task.updated_ms, s.task.created_ms));
                }
            }
        }
        if total <= limit || candidates.is_empty() {
            return 0;
        }
        candidates.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)).then_with(|| a.0.cmp(&b.0)));
        let to_remove = (total - limit).min(candidates.len());
        let mut removed = 0usize;
        for (id, _, _) in candidates.into_iter().take(to_remove) {
            let Some(task) = self.tasks.read().get(&id).cloned() else { continue };
            let _ = task.kill();
            {
                let mut deleted = task.deleted.lock();
                if let Err(e) = self.shared.sessions.delete(&id) {
                    tracing::warn!("pruning old agent session {id}: {e}");
                    continue;
                }
                *deleted = true;
                self.shared.delete_task_context(&id);
            }
            self.tasks.write().remove(&id);
            let _ = std::fs::remove_dir_all(task.turn_dir());
            let _ = std::fs::remove_dir_all(self.shared.paths.store_dir.join(format!("{id}.applied")));
            skills::remove_farm(&self.shared.paths.store_dir, &id);
            let saved = task.state.lock().saved.clone();
            if let Some(saved) = saved
                && !self.tasks.read().values().any(|t| t.state.lock().saved.as_ref() == Some(&saved))
            {
                let _ = std::fs::remove_dir_all(self.shared.paths.store_dir.join(saved));
            }
            self.shared.emit(AgentEvent::Removed { id });
            removed += 1;
        }
        if removed > 0 {
            let _ = worktree::gc_unused_blobs(&self.shared.paths.store_dir, None);
        }
        removed
    }

    /// Prunes excess old sessions across all providers that currently have tasks.
    pub fn prune_all_sessions(&self) {
        let providers: BTreeSet<String> = {
            let tasks = self.tasks.read();
            tasks.values().map(|t| t.state.lock().task.provider.clone()).collect()
        };
        for provider in providers {
            self.prune_sessions_for(&provider);
        }
    }

    /// Provides external ACP agents contributed by live IDE plugins (`[[contributes.agents]]`).
    pub fn set_plugin_agents_hook(&self, hook: Box<PluginAgentsFn>) {
        *self.shared.plugin_agents_hook.write() = Some(Arc::from(hook));
        let specs = self.shared.load_all_providers();
        *self.shared.providers.write() = specs;
    }

    /// Attaches the host bridge for live plugin MCP tools (such as Browser Pro).
    pub fn set_plugin_mcp_bridge(&self, bridge: Arc<dyn PluginMcpBridge>) {
        *self.shared.plugin_mcp_bridge.write() = Some(bridge);
    }

    /// Returns the attached plugin MCP bridge, if any.
    pub fn plugin_mcp_bridge(&self) -> Option<Arc<dyn PluginMcpBridge>> {
        self.shared.plugin_mcp_bridge.read().clone()
    }

    /// Provides the user and workspace MCP servers configured in settings.
    pub fn set_mcp_servers_hook(&self, hook: Box<McpServersFn>) {
        *self.shared.mcp_servers_hook.write() = Some(Arc::from(hook));
    }

    /// Provides the executable of the running built-in MCP server for this host.
    pub fn set_mcp_executable_hook(&self, hook: Box<McpExecutableFn>) {
        *self.shared.mcp_executable_hook.write() = Some(Arc::from(hook));
    }

    /// Provides the live Streamable HTTP endpoint (`url` + Bearer `token`) of the running
    /// built-in IDE MCP server for this host (injected into managed Nova servers at startup).
    pub fn set_mcp_http_endpoint_hook(&self, hook: Box<McpHttpEndpointFn>) {
        *self.shared.mcp_http_endpoint_hook.write() = Some(Arc::from(hook));
    }

    /// Lets swarm members run on other machines.
    pub fn set_machines(&self, machines: Arc<dyn machines::Machines>) {
        *self.shared.machines.write() = Some(machines);
    }

    /// Provides the user and workspace skill policies and the workspace's trust.
    pub fn set_skills_policy_hook(&self, hook: Box<SkillsPolicyFn>) {
        *self.shared.skills_policy_hook.write() = Some(Arc::from(hook));
    }

    /// Provides the user and workspace memory policies and the workspace's trust.
    pub fn set_memory_policy_hook(&self, hook: Box<MemoryPolicyFn>) {
        *self.shared.memory_policy_hook.write() = Some(Arc::from(hook));
    }

    /// Provides the user and workspace agent plugin policies and the workspace's trust.
    pub fn set_plugins_policy_hook(&self, hook: Box<PluginsPolicyFn>) {
        *self.shared.plugins_policy_hook.write() = Some(Arc::from(hook));
    }

    /// The slash commands to complete for `provider`, in `task`'s directory or (without one)
    /// in the project: what the agent offered last time there, unadvertised builtins,
    /// for Claude Code the skills and custom commands on disk it has not listed (for
    /// Hermes, its profile's skills), and the skills hub's active skills for every agent.
    pub async fn commands(&self, provider: &str, task: Option<&str>) -> IdeResult<Vec<AgentCommand>> {
        let (provider, offered, cwd) = match task {
            Some(id) => {
                let task = self.task(id)?;
                let s = task.state.lock();
                // A task without a session's list yet (archived, or just unarchived) offers
                // what its agent offered last time in the project.
                let offered = if s.task.commands.is_empty() {
                    self.shared.known_commands(&s.task.provider)
                } else {
                    s.task.commands.clone()
                };
                (s.task.provider.clone(), offered, s.task.cwd.0.clone())
            }
            None => (provider.to_owned(), self.shared.known_commands(provider), self.shared.paths.project_root.clone()),
        };
        // Commands the agent implements itself and never lists (its CLI builtins):
        // merged without duplicating what `availableCommands` or the disk offer.
        let mut offered = offered;
        if task.is_none() {
            let shared = self.shared.clone();
            let provider_id = provider.clone();
            let flight = blocking(move || {
                *shared.providers.write() = shared.load_all_providers();
                Ok(shared
                    .spec(&provider_id)
                    .and_then(|spec| shared.paths.catalogs.request(&shared, spec, false, None).1))
            })
            .await?;
            if let Some(mut ready) = flight {
                while !*ready.borrow_and_update() {
                    if ready.changed().await.is_err() {
                        break;
                    }
                }
            }
            offered = self.shared.known_commands(&provider);
        }
        let base_id = self.shared.base_id(&provider);
        for command in builtin_commands(&base_id) {
            if !offered.iter().any(|c| c.name == command.name) {
                offered.push(command);
            }
        }
        let home = self.shared.paths.home_dir.clone();
        if base_id == "hermes" || provider.starts_with("hermes-") {
            let hermes_home = home.clone();
            let hermes_provider = provider.clone();
            let hermes_base = base_id.clone();
            let found = blocking(move || {
                let profile = hermes::root(hermes_home.as_deref()).and_then(|root| {
                    hermes::profile_home(&root, &hermes_provider).or_else(|| hermes::profile_home(&root, &hermes_base))
                });
                Ok(profile.map(|p| skills::hermes(&p)).unwrap_or_default())
            })
            .await?;
            offered = skills::merge(offered, found);
        } else if base_id == "claude" || base_id == "claude-acp" {
            let claude_cwd = cwd.clone();
            let found = blocking(move || Ok(skills::discover(&claude_cwd, home.as_deref()))).await?;
            offered = skills::merge(offered, found);
        }
        // The hub's active skills complete on every agent; its `off` ones drop out here
        // (including entries `offered` already held), which is all the enforcement an ACP agent gets.
        let holder = self.task_for_commands(&provider, task);
        let states = match holder {
            Some(holder) => holder.skill_states().await,
            None => {
                let (skills_hook, plugins_hook, root, home) = {
                    let shared = &self.shared;
                    (
                        shared.skills_policy_hook.read().clone(),
                        shared.plugins_policy_hook.read().clone(),
                        shared.paths.project_root.clone(),
                        shared.paths.home_dir.clone(),
                    )
                };
                let cmd_provider = base_id.clone();
                blocking(move || {
                    let policy = skills_hook.as_ref().map(|hook| hook()).unwrap_or_default();
                    let mut p_pol = plugins_hook.as_ref().map(|hook| hook()).unwrap_or_default();
                    let roots = if policy.workspace_roots.is_empty() { vec![root] } else { policy.workspace_roots };
                    if p_pol.workspace_roots.is_empty() {
                        p_pol.workspace_roots = roots.clone();
                    }
                    let p_states =
                        plugins::resolve_plugins(plugins::discover_plugins(&roots, home.as_deref()), &p_pol, None);
                    let projected = plugins::projected_skill_roots(&p_states, Some(&cmd_provider));
                    Ok(skills::resolve(
                        skills::discover_skills_with_indexed_files(
                            &roots,
                            home.as_deref(),
                            &policy.plugin_dirs,
                            &projected,
                            &policy.indexed_skill_files,
                        ),
                        None,
                        &policy.workspace,
                        &policy.user,
                        policy.workspace_trusted,
                    ))
                })
                .await
                .unwrap_or_default()
            }
        };
        Ok(skills::menu_commands(offered, &states))
    }

    /// The task to resolve skills for, when the commands are for one and its provider matches.
    pub(crate) fn task_for_commands(&self, provider: &str, task: Option<&str>) -> Option<Arc<Task>> {
        let task = self.task(task?).ok()?;
        let matches = task.state.lock().task.provider == provider;
        matches.then_some(task)
    }

    pub(crate) fn task(&self, id: &str) -> IdeResult<Arc<Task>> {
        self.tasks.read().get(id).cloned().ok_or_else(|| IdeError::not_found(format!("no agent task {id}")))
    }

    /// The execution provider of a saved task, including a task not yet resumed.
    pub fn task_provider(&self, id: &str) -> IdeResult<String> {
        Ok(self.task(id)?.state.lock().task.provider.clone())
    }

    /// The entries of the task's conversation, or of its subagent `subagent`'s. A task that
    /// holds a recorded session without its history starts loading it.
    pub fn entries(&self, id: &str, subagent: Option<String>) -> IdeResult<Vec<AgentEntry>> {
        let task = self.task(id)?;
        if subagent.is_none() && task.awaits_recorded_history() {
            task.load_recorded_session(self.shared.shutdown_epoch());
        }
        let s = task.state.lock();
        let timeline =
            s.history.conversation.timeline(&subagent).ok_or_else(|| IdeError::not_found("no such subagent"))?;
        Ok(timeline.entries.clone())
    }

    /// Session ids the tasks already hold (native drivers reuse the CLI's own id).
    pub(crate) fn imported_session_ids(&self) -> HashSet<String> {
        self.tasks.read().values().filter_map(|t| t.state.lock().session_id.clone()).collect()
    }

    /// Sessions of this project on this machine that no task holds yet, newest first. Reads
    /// transcripts from disk: call it off the UI and command threads.
    pub fn external_sessions(&self) -> Vec<ExternalSession> {
        let mut out = Vec::new();
        let root = self.shared.paths.project_root.clone();
        if let Some(spec) = self.shared.spec("claude")
            && let Some(dir) = native::claude::cli::config_dir(&spec.env)
        {
            out.extend(external::claude_sessions(&dir, &root));
        }
        let home = self.shared.paths.home_dir.clone().or_else(home_dir);
        if let Some(home) = home.as_deref() {
            out.extend(external::codex_sessions(&home.join(".codex"), &root));
        }
        if let Some(spec) = self.shared.spec("copilot")
            && let Some(dir) = native::copilot::config_dir(&spec.env, home.as_deref())
        {
            out.extend(external::copilot_sessions(&dir, home.as_deref(), &root));
        }
        if let Some(home) = home.as_deref() {
            out.extend(external::jcode_sessions(&home.join(".jcode"), &root));
        }
        let known = self.imported_session_ids();
        out.retain(|s| {
            !known.contains(&s.session_id)
                && !AgentCatalogs::is_reserved_session(&self.shared, &s.provider, &s.session_id)
        });
        out.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms));
        out
    }

    /// Sessions of this project that ACP agents list themselves (`session/list`) and can load
    /// again (`session/load`), for the agents the transcript scanners of [`Self::external_sessions`]
    /// don't cover; none a task holds yet. Starts each such agent for its listing.
    pub async fn listed_sessions(&self) -> Vec<ExternalSession> {
        let mut out = Vec::new();
        for spec in self.session_list_agents() {
            out.extend(self.list_agent_sessions(&spec).await);
        }
        let known = self.imported_session_ids();
        out.retain(|s| {
            !known.contains(&s.session_id)
                && !AgentCatalogs::is_reserved_session(&self.shared, &s.provider, &s.session_id)
        });
        self.shared.listed_sessions.lock().clone_from(&out);
        out
    }

    /// The ACP agents [`Self::listed_sessions`] asks: installed, not covered by a transcript
    /// scanner, and not known to lack `session/list`. One launched through a package runner
    /// (`npx`, `uvx`) is asked only once this project used or probed it, so listing never
    /// downloads an agent.
    fn session_list_agents(&self) -> Vec<provider::ProviderSpec> {
        let used: HashSet<String> = self.tasks.read().values().map(|t| t.state.lock().task.provider.clone()).collect();
        let probed: HashSet<String> = self.shared.probes.lock().keys().cloned().collect();
        let unsupported = self.shared.no_session_list.lock().clone();
        self.shared
            .providers
            .read()
            .iter()
            .filter(|p| {
                p.driver == provider::Driver::Acp
                    && !RECORDED_SESSION_AGENTS.contains(&p.base_id())
                    && !unsupported.contains(&p.id)
                    && (used.contains(&p.id)
                        || probed.contains(&p.id)
                        || (!provider::is_unlisted(p)
                            && !provider::uses_package_runner(&p.command)
                            && provider::installed_with_env(p.executable(), &p.env)))
            })
            .cloned()
            .collect()
    }

    async fn list_agent_sessions(&self, spec: &provider::ProviderSpec) -> Vec<ExternalSession> {
        let root = self.shared.paths.project_root.clone();
        let launch = {
            let (spec, cwd) = (spec.clone(), root.clone());
            match tokio::task::spawn_blocking(move || spec.resolve_for_launch(&cwd).prepare_node(&cwd)).await {
                Ok(Ok(launch)) => launch,
                _ => return Vec::new(),
            }
        };
        let peer = match (self.shared.connector)(&launch, &root, Arc::new(ide_jsonrpc::NoopHandler), Box::new(|_| {})) {
            Ok(peer) => peer,
            Err(e) => {
                tracing::debug!("listing {} sessions: {e}", spec.id);
                return Vec::new();
            }
        };
        let listed = tokio::time::timeout(SESSION_LIST_TIMEOUT, list_sessions(&peer, &spec.id, &root)).await;
        peer.kill();
        match listed {
            Ok(Ok(Some(sessions))) => sessions,
            Ok(Ok(None)) => {
                self.shared.no_session_list.lock().insert(spec.id.clone());
                Vec::new()
            }
            Ok(Err(e)) => {
                tracing::debug!("listing {} sessions: {e}", spec.id);
                Vec::new()
            }
            Err(_) => Vec::new(),
        }
    }

    /// The files the CLI of `provider` (or of the built-in agent it is an instance of) keeps of
    /// `session`; none for agents whose sessions live elsewhere.
    fn agent_session_files(&self, provider: &str, session: &str, cwd: &Path) -> Vec<PathBuf> {
        let env = self.shared.spec(provider).map(|s| s.env).unwrap_or_default();
        let home = self.shared.paths.home_dir.clone().or_else(home_dir);
        match self.shared.base_id(provider).as_str() {
            "claude" => native::claude::cli::config_dir(&env)
                .map(|dir| external::claude_session_files(&dir, cwd, session))
                .unwrap_or_default(),
            "codex" => home.map(|h| external::codex_session_files(&h.join(".codex"), session)).unwrap_or_default(),
            "copilot" => native::copilot::config_dir(&env, home.as_deref())
                .map(|dir| external::copilot_session_files(&dir, session))
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// Imports an external session as a task, loading it in the background to show its history (#312).
    pub fn import_session(&self, provider: &str, session_id: &str) -> IdeResult<AgentTask> {
        if AgentCatalogs::is_reserved_session(&self.shared, provider, session_id) {
            return Err(IdeError::not_found(format!("unknown {provider} session {session_id}")));
        }
        let listed = self.shared.listed_sessions.lock().iter().any(|s| s.provider == provider);
        if !RECORDED_SESSION_AGENTS.contains(&provider) && !listed {
            return Err(IdeError::invalid(format!("cannot import {provider} sessions")));
        }
        let spec = self.shared.spec(provider).ok_or_else(|| IdeError::invalid(format!("unknown agent {provider}")))?;
        if self.imported_session_ids().contains(session_id) {
            return Err(IdeError::invalid("that session is already a task"));
        }
        let found = if listed {
            self.shared
                .listed_sessions
                .lock()
                .iter()
                .find(|s| s.provider == provider && s.session_id == session_id)
                .cloned()
        } else {
            self.external_sessions().into_iter().find(|s| s.provider == provider && s.session_id == session_id)
        };
        let found = found.ok_or_else(|| IdeError::not_found(format!("unknown {provider} session {session_id}")))?;
        let root = self.shared.paths.project_root.clone();
        let cwd = found.cwd.map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| root.clone());
        let config = self.shared.known_config(&spec.id);
        let now = now_ms();
        let id = uuid::Uuid::new_v4().simple().to_string();
        let task = AgentTask {
            expired_checkpoints: None,
            previous_agents: Box::default(),
            project_root: Some(IpcPath(root)),
            instructions: None,
            id,
            title: found.title,
            provider: spec.id.clone(),
            model: model_of(&config),
            status: AgentStatus::Ready,
            isolation: Isolation::Local,
            cwd: IpcPath(cwd),
            branch: None,
            base: None,
            base_commit: None,
            error: None,
            created_ms: now,
            updated_ms: now,
            config,
            commands: self.shared.known_commands(&spec.id),
            usage: None,
            queue: Vec::new(),
            capabilities: self.shared.probes.lock().get(&spec.id).map(|p| p.capabilities).unwrap_or_default(),
            resets_ms: None,
            retry: None,
            background: Box::default(),
            mcp_overrides: BTreeMap::new(),
            skill_overrides: BTreeMap::new(),
            memory_overrides: None,
            dispatch_policy: None,
            stats: Box::default(),
            interrupted: None,
            unread: false,
            recovery_window_mins: None,
            automation: None,
            batch: None,
            applied: false,
            prompt_suggestions: Box::default(),
            swarm: None,
            remote: None,
        };
        let file = TaskFile {
            task: task.clone(),
            session_id: Some(session_id.to_owned()),
            entries: Vec::new(),
            wanted: Vec::new(),
            pending_model: None,
            pending_switch: None,
            before: BTreeMap::new(),
            saved: None,
            touched: Some(BTreeSet::new()),
            turn: None,
            turns: Vec::new(),
            subagents: Vec::new(),
            pending_rollback: 0,
            title_renamed: true,
            auto_title: None,
            ephemeral: false,
            hidden: false,
            pending_native_fork: None,
            needs_handoff: false,
            applied_files: BTreeMap::new(),
            pending_judge: None,
        };
        let handle = Task::restore(file, self.shared.clone());
        let epoch = {
            let mut tasks = self.tasks.write();
            let epoch = self.shared.shutdown_epoch();
            tasks.insert(task.id.clone(), handle.clone());
            epoch
        };
        handle.emit_task();
        handle.persist();
        handle.load_recorded_session(epoch);
        Ok(task)
    }

    /// Forks a recorded external session into a new task: its first turn continues the
    /// recording as the agent's own fork, under an id the host chooses. The session must
    /// belong to this project and have been recorded in `cwd`.
    pub fn fork_session(&self, provider: &str, session_id: &str, cwd: &Path) -> IdeResult<AgentTask> {
        if !RECORDED_SESSION_AGENTS.contains(&provider) {
            return Err(IdeError::invalid(format!("cannot fork {provider} sessions")));
        }
        if !canonical_uuid(session_id) {
            return Err(IdeError::invalid("the recorded session has no canonical id"));
        }
        let spec = self.shared.spec(provider).ok_or_else(|| IdeError::invalid(format!("unknown agent {provider}")))?;
        if self.imported_session_ids().contains(session_id) {
            return Err(IdeError::invalid("that session is already a task"));
        }
        let found = self
            .external_sessions()
            .into_iter()
            .find(|s| s.provider == provider && s.session_id == session_id)
            .ok_or_else(|| IdeError::not_found(format!("unknown {provider} session {session_id}")))?;
        let recorded = found
            .cwd
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| IdeError::invalid("the recorded session has no working directory"))?;
        let canonical = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if canonical(cwd) != canonical(&recorded) {
            return Err(IdeError::invalid("the session was recorded in another directory"));
        }
        let root = self.shared.paths.project_root.clone();
        let config = self.shared.known_config(&spec.id);
        let now = now_ms();
        let id = uuid::Uuid::new_v4().simple().to_string();
        // The host names the fork's session id for claude; codex and Copilot assign their own.
        let target = (provider == "claude").then(|| uuid::Uuid::new_v4().to_string());
        let task = AgentTask {
            expired_checkpoints: None,
            previous_agents: Box::default(),
            project_root: Some(IpcPath(root)),
            instructions: None,
            id,
            title: found.title,
            provider: spec.id.clone(),
            model: model_of(&config),
            status: AgentStatus::Ready,
            isolation: Isolation::Local,
            cwd: IpcPath(recorded),
            branch: None,
            base: None,
            base_commit: None,
            error: None,
            created_ms: now,
            updated_ms: now,
            config,
            commands: self.shared.known_commands(&spec.id),
            usage: None,
            queue: Vec::new(),
            capabilities: self.shared.probes.lock().get(&spec.id).map(|p| p.capabilities).unwrap_or_default(),
            resets_ms: None,
            retry: None,
            background: Box::default(),
            mcp_overrides: BTreeMap::new(),
            skill_overrides: BTreeMap::new(),
            memory_overrides: None,
            dispatch_policy: None,
            stats: Box::default(),
            interrupted: None,
            unread: false,
            recovery_window_mins: None,
            automation: None,
            batch: None,
            applied: false,
            prompt_suggestions: Box::default(),
            swarm: None,
            remote: None,
        };
        let file = TaskFile {
            task: task.clone(),
            session_id: target.clone(),
            entries: Vec::new(),
            wanted: Vec::new(),
            pending_model: None,
            pending_switch: None,
            before: BTreeMap::new(),
            saved: None,
            touched: Some(BTreeSet::new()),
            turn: None,
            turns: Vec::new(),
            subagents: Vec::new(),
            pending_rollback: 0,
            title_renamed: true,
            auto_title: None,
            ephemeral: false,
            hidden: false,
            pending_native_fork: Some(ForkStart { source: session_id.to_owned(), target, turns: None }),
            needs_handoff: false,
            applied_files: BTreeMap::new(),
            pending_judge: None,
        };
        let handle = Task::restore(file, self.shared.clone());
        let epoch = {
            let mut tasks = self.tasks.write();
            let epoch = self.shared.shutdown_epoch();
            tasks.insert(task.id.clone(), handle.clone());
            epoch
        };
        handle.emit_task();
        handle.persist();
        handle.load_recorded_session(epoch);
        Ok(task)
    }

    /// Creates the task (and its worktree) and sends `req.prompt` as its first message, unless
    /// `req.idle`.
    pub async fn create(&self, req: NewAgentTask) -> IdeResult<AgentTask> {
        if req.swarm {
            return self.create_swarm_coordinator(req).await;
        }
        self.create_internal(req, false, None, None, None).await
    }

    /// Creates an automated task with an explicit display title and [`automation::AgentTaskAutomation`] provenance.
    pub async fn create_automated(
        &self,
        req: NewAgentTask,
        title: String,
        automation: automation::AgentTaskAutomation,
    ) -> IdeResult<AgentTask> {
        self.create_internal(req, false, Some(title), Some(automation), None).await
    }

    /// Creates an internal hidden background task (e.g. ThoughtReverie AgentProxy) that never
    /// persists to DuckDB, never appears in `list_tasks()` or Multi-Agent views, and never emits
    /// UI task/entry/attention events.
    pub async fn create_hidden(&self, mut req: NewAgentTask) -> IdeResult<AgentTask> {
        req.ephemeral = true;
        self.create_internal(req, true, None, None, None).await
    }

    pub(crate) async fn create_with_meta(
        &self,
        req: NewAgentTask,
        explicit_title: Option<String>,
        automation_meta: Option<automation::AgentTaskAutomation>,
        seat: Option<swarm::Seat>,
    ) -> IdeResult<AgentTask> {
        self.create_internal(req, false, explicit_title, automation_meta, seat).await
    }

    async fn create_internal(
        &self,
        req: NewAgentTask,
        hidden: bool,
        explicit_title: Option<String>,
        automation_meta: Option<automation::AgentTaskAutomation>,
        seat: Option<swarm::Seat>,
    ) -> IdeResult<AgentTask> {
        let spec = self
            .shared
            .spec(&req.provider)
            .ok_or_else(|| IdeError::invalid(format!("unknown agent {}", req.provider)))?;
        let mut prompt = clean(req.prompt).ok_or_else(|| IdeError::invalid("describe the task first"))?;
        prompt.target_config.clear();
        prompt.target_provider = None; // The new task's provider is selected by the create request.
        let custom_title = explicit_title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let title_renamed = custom_title.is_some();
        let title = custom_title.unwrap_or_else(|| title_of(&prompt));
        let root = req.project_root.clone().map(|p| p.0).unwrap_or_else(|| self.shared.paths.project_root.clone());
        let project_root = Some(IpcPath(root.clone()));
        let id = uuid::Uuid::new_v4().simple().to_string();
        let scratch = seat.as_ref().is_some_and(|s| s.workspace == swarm::SwarmWorkspace::Scratch);
        let (cwd, branch, base, base_commit, before) = match req.isolation {
            Isolation::Local if scratch => {
                let cwd = self.shared.paths.store_dir.join("scratch").join(&id);
                tokio::fs::create_dir_all(&cwd).await?;
                (cwd, None, None, None, BTreeMap::new())
            }
            Isolation::Worktree => {
                if !git_enabled(&self.shared) {
                    return Err(IdeError::invalid(
                        "worktrees need Git, which is disabled: run the task in the local checkout",
                    ));
                }
                // The UI offers worktrees for git projects only; state it when it isn't one.
                let Some(repo) = Repo::discover(&root)? else {
                    return Err(IdeError::invalid(
                        "worktrees need a git repository: run the task in the local checkout",
                    ));
                };
                let canon_repo = dunce::canonicalize(repo.root())?;
                if let Some(check) = self.shared.repo_trust.read().clone()
                    && !check(&canon_repo)
                {
                    return Err(IdeError::invalid(format!(
                        "Git repository {} is not trusted: trust the repository root before creating a worktree",
                        canon_repo.display()
                    )));
                }
                let dir = self.shared.paths.worktrees_dir.clone();
                if let Some(wt_path) = req.worktree_path.map(|p| p.0) {
                    let (c, before) = vcs(&self.shared, move || {
                        let c = worktree::reuse_for_task(&root, &dir, &wt_path)?;
                        let before = worktree::snapshot(&c.cwd).unwrap_or_default();
                        Ok((c, before))
                    })
                    .await?;
                    (c.cwd, Some(c.branch), Some(c.base), Some(c.base_commit), before)
                } else {
                    let (t, b, task_id) = (title.clone(), req.base.clone(), id.clone());
                    let c =
                        vcs(&self.shared, move || worktree::create_for_task(&root, &dir, &task_id, &t, b.as_deref()))
                            .await?;
                    (c.cwd, Some(c.branch), Some(c.base), Some(c.base_commit), BTreeMap::new())
                }
            }
            Isolation::Local => {
                let r = root.clone();
                let skip_snapshot = req.ephemeral || hidden;
                let (head, before) = if git_enabled(&self.shared) {
                    vcs(&self.shared, move || {
                        let head = worktree::head_of(&r).ok();
                        let before =
                            if skip_snapshot { BTreeMap::new() } else { worktree::snapshot(&r).unwrap_or_default() };
                        Ok((head, before))
                    })
                    .await?
                } else {
                    (None, BTreeMap::new())
                };
                let (base, commit) = head.unzip();
                (root, None, base, commit, before)
            }
        };
        // A member on another machine works in a checkout of its branch there.
        let remote = match seat.as_ref().and_then(|seat| seat.machine.clone()) {
            Some(machine) => {
                let machines = self
                    .shared
                    .machines
                    .read()
                    .clone()
                    .ok_or_else(|| IdeError::unavailable("other machines can't be reached from here"))?;
                let remote_cwd = if scratch {
                    match machines.scratch_dir(&machine.id, &id).await {
                        Ok(dir) => dir,
                        Err(e) => {
                            let _ = tokio::fs::remove_dir(&cwd).await;
                            return Err(e);
                        }
                    }
                } else {
                    let branch = branch
                        .clone()
                        .ok_or_else(|| IdeError::invalid("an agent on another machine needs a branch of its own"))?;
                    match machines.checkout(&machine.id, &cwd, &branch).await {
                        Ok(dir) => dir,
                        Err(e) => {
                            // Nothing was done in the worktree made for it: it goes, with its branch.
                            let root = project_root
                                .as_ref()
                                .map_or_else(|| self.shared.paths.project_root.clone(), |p| p.0.clone());
                            let (dir, at) = (self.shared.paths.worktrees_dir.clone(), cwd.clone());
                            let cleaned = vcs(&self.shared, move || {
                                worktree::remove(&root, &dir, &at)?;
                                match Repo::discover(&root)? {
                                    Some(repo) => repo.delete_branch(&branch, true),
                                    None => Ok(()),
                                }
                            })
                            .await;
                            if let Err(cleanup) = cleaned {
                                tracing::warn!("removing the worktree of a member that didn't start: {cleanup}");
                            }
                            return Err(e);
                        }
                    }
                };
                Some(Box::new(TaskRemote { machine: machine.id, label: machine.label, cwd: remote_cwd }))
            }
            None => None,
        };
        // Until the session reports its own, show what the agent offered last time with the choices applied.
        let mut wanted = req.config;
        let mut config = self.shared.session_config(&spec.id, &wanted);
        if let Some(meta) = &automation_meta {
            let interactive = self
                .shared
                .new_task_approvals
                .read()
                .as_ref()
                .map(|h| h())
                .unwrap_or(ide_core::settings::NewTaskApprovals::Bypass);
            let mode = Some(meta.permissions.unwrap_or_default());
            config::clamp_automation_permissions(spec.base_id(), mode, interactive, &mut config, &mut wanted);
        }
        let now = now_ms();
        // Copies of the files the user had changed already, for rolling back the task's changes to them.
        // Ephemeral / hidden background tasks never expose rollback UI and skip disk snapshots.
        let saved = if before.is_empty() || req.ephemeral || hidden {
            None
        } else {
            let name = format!("{id}.before");
            let (dir, at, files) = (self.shared.paths.store_dir.join(&name), cwd.clone(), before.clone());
            let sessions = self.shared.sessions.clone();
            let tid = id.clone();
            match vcs(&self.shared, move || {
                let saved = worktree::save_before(&at, &files, &dir)?;
                if saved {
                    let refs = worktree::manifest_entries_with_sizes(&dir);
                    let _ = sessions.replace_snapshot_refs(&tid, "before", &refs, now);
                }
                Ok(saved)
            })
            .await
            {
                Ok(saved) => saved.then_some(name),
                Err(e) => {
                    tracing::warn!("saving the changed files of agent task {id}: {e}");
                    None
                }
            }
        };
        let task = AgentTask {
            expired_checkpoints: None,
            previous_agents: Box::default(),
            project_root,
            instructions: req.instructions.filter(|value| !value.trim().is_empty()),
            id,
            title,
            provider: spec.id.clone(),
            model: model_of(&config),
            status: if req.idle { AgentStatus::Ready } else { AgentStatus::Starting },
            isolation: req.isolation,
            cwd: IpcPath(cwd),
            branch,
            base,
            base_commit,
            error: None,
            created_ms: now,
            updated_ms: now,
            config,
            commands: self.shared.known_commands(&spec.id),
            usage: None,
            queue: Vec::new(),
            capabilities: self.shared.probes.lock().get(&spec.id).map(|p| p.capabilities).unwrap_or_default(),
            resets_ms: None,
            retry: None,
            background: Box::default(),
            mcp_overrides: req.mcp_overrides,
            skill_overrides: req.skill_overrides,
            memory_overrides: req.memory_overrides.filter(|m| !m.is_empty()).map(Box::new),
            dispatch_policy: req.dispatch_policy.map(|p| p.normalized()).filter(|p| !p.is_empty()).map(Box::new),
            stats: Box::default(),
            interrupted: None,
            unread: false,
            recovery_window_mins: None,
            automation: automation_meta.clone().map(Box::new),
            batch: None,
            applied: false,
            prompt_suggestions: Box::default(),
            swarm: seat.as_ref().map(|seat| Box::new(seat.meta.clone())),
            remote,
        };
        let initial_scheduled = automation_meta.as_ref().map(|m| ScheduledTurnMeta {
            permissions: m.permissions,
            extra_choices: wanted.clone(),
            automation_id: Some(m.automation_id.clone()),
            session_schedule_id: None,
        });
        let file = TaskFile {
            task: task.clone(),
            session_id: None,
            entries: Vec::new(),
            wanted,
            pending_model: None,
            pending_switch: None,
            before,
            saved,
            touched: (req.isolation == Isolation::Local).then(BTreeSet::new),
            turn: None,
            turns: Vec::new(),
            subagents: Vec::new(),
            pending_rollback: 0,
            title_renamed,
            auto_title: None,
            ephemeral: req.ephemeral || hidden,
            hidden,
            pending_native_fork: None,
            needs_handoff: false,
            applied_files: BTreeMap::new(),
            pending_judge: None,
        };
        let handle = Task::restore(file, self.shared.clone());
        {
            let mut s = handle.state.lock();
            s.busy = !req.idle;
            if !req.idle {
                s.pending_prompt = Some(prompt.clone());
                s.active_scheduled_turn = initial_scheduled.clone();
            }
            if let Some(seat) = seat {
                s.shell_context.push(swarm::fill_branch(&seat.preface, task.branch.as_deref()));
            }
        }
        let epoch = {
            let mut tasks = self.tasks.write();
            let epoch = self.shared.shutdown_epoch();
            tasks.insert(task.id.clone(), handle.clone());
            epoch
        };
        if !hidden {
            handle.emit_task();
            handle.persist();
            self.prune_sessions_for(&task.provider);
        }
        if !req.idle {
            self.shared.runtime.spawn(async move { handle.run_scheduled(prompt, initial_scheduled, epoch).await });
        }
        Ok(task)
    }

    /// Creates a batch of parallel comparison tasks for `req.targets`, pinning a single shared
    /// `base_commit` when `req.isolation == Isolation::Worktree` so each attempt starts from an
    /// identical repository tree in its own disambiguated worktree.
    pub async fn create_batch(&self, req: NewAgentBatch) -> IdeResult<AgentBatchCreated> {
        if req.targets.is_empty() {
            return Err(IdeError::invalid("select at least one agent target"));
        }
        if req.targets.len() > MAX_BATCH_TARGETS {
            return Err(IdeError::invalid(format!(
                "at most {MAX_BATCH_TARGETS} parallel attempts can be started at once"
            )));
        }
        let mut prompt = clean(req.prompt).ok_or_else(|| IdeError::invalid("describe the task first"))?;
        prompt.target_config.clear();
        prompt.target_provider = None;

        // Validate every target provider (and optional Judge provider) up front before touching Git.
        let mut resolved_specs = Vec::with_capacity(req.targets.len());
        for target in &req.targets {
            let spec = self
                .shared
                .spec(&target.provider)
                .ok_or_else(|| IdeError::invalid(format!("unknown agent {}", target.provider)))?;
            resolved_specs.push(spec);
        }
        if let Some(judge) = &req.judge {
            let _ = self
                .shared
                .spec(&judge.provider)
                .ok_or_else(|| IdeError::invalid(format!("unknown judge agent {}", judge.provider)))?;
        }

        let title = title_of(&prompt);
        let root = req.project_root.clone().map(|p| p.0).unwrap_or_else(|| self.shared.paths.project_root.clone());
        let project_root = Some(IpcPath(root.clone()));

        let pinned_worktree_base = match req.isolation {
            Isolation::Worktree => {
                if !git_enabled(&self.shared) {
                    return Err(IdeError::invalid(
                        "worktrees need Git, which is disabled: run the task in the local checkout",
                    ));
                }
                let Some(repo) = Repo::discover(&root)? else {
                    return Err(IdeError::invalid(
                        "worktrees need a git repository: run the task in the local checkout",
                    ));
                };
                let canon_repo = dunce::canonicalize(repo.root())?;
                if let Some(check) = self.shared.repo_trust.read().clone()
                    && !check(&canon_repo)
                {
                    return Err(IdeError::invalid(format!(
                        "Git repository {} is not trusted: trust the repository root before creating a worktree",
                        canon_repo.display()
                    )));
                }
                let r = root.clone();
                let base_opt = req.base.clone();
                Some(vcs(&self.shared, move || worktree::resolve_base(&r, base_opt.as_deref())).await?)
            }
            Isolation::Local => None,
        };

        let local_baseline = if req.isolation == Isolation::Local {
            let r = root.clone();
            let (head, before) = if git_enabled(&self.shared) {
                vcs(&self.shared, move || Ok((worktree::head_of(&r).ok(), worktree::snapshot(&r).unwrap_or_default())))
                    .await?
            } else {
                (None, BTreeMap::new())
            };
            let (base, commit) = head.unzip();
            Some((base, commit, before))
        } else {
            None
        };

        let configs: Vec<Vec<AgentConfigOption>> = req
            .targets
            .iter()
            .zip(&resolved_specs)
            .map(|(t, spec)| self.shared.session_config(&spec.id, &t.config))
            .collect();
        let disambiguators = compute_batch_disambiguators(&resolved_specs, &configs);
        let batch_id = uuid::Uuid::new_v4().simple().to_string();
        let is_multi = req.targets.len() > 1 || req.judge.is_some();

        struct PreparedAttempt {
            orig_index: u32,
            id: String,
            spec: provider::ProviderSpec,
            target: NewAgentBatchTarget,
            config: Vec<AgentConfigOption>,
            label: String,
            cwd: PathBuf,
            branch: Option<String>,
            base: Option<String>,
            base_commit: Option<String>,
            before: BTreeMap<String, worktree::Stamp>,
            saved: Option<String>,
        }

        let mut prepared = Vec::with_capacity(req.targets.len());
        let mut failures = Vec::new();

        for (i, ((target, spec), (config, (label, slug_suffix)))) in
            req.targets.into_iter().zip(resolved_specs).zip(configs.into_iter().zip(disambiguators)).enumerate()
        {
            let id = uuid::Uuid::new_v4().simple().to_string();
            let setup = match req.isolation {
                Isolation::Worktree => {
                    let (base_label, commit_sha) = pinned_worktree_base.as_ref().expect("resolved above").clone();
                    let dir = self.shared.paths.worktrees_dir.clone();
                    let r = root.clone();
                    let t = title.clone();
                    let tid = id.clone();
                    let suffix = is_multi.then_some(slug_suffix);
                    vcs(&self.shared, move || {
                        worktree::create_for_task_with_options(
                            &r,
                            &dir,
                            worktree::CreateWorktreeOptions {
                                task_id: &tid,
                                title: &t,
                                slug_suffix: suffix.as_deref(),
                                base: None,
                                resolved_base: Some((&base_label, &commit_sha)),
                            },
                        )
                    })
                    .await
                    .map(|c| (c.cwd, Some(c.branch), Some(c.base), Some(c.base_commit), BTreeMap::new()))
                }
                Isolation::Local => {
                    let (base, commit, before) = local_baseline.as_ref().expect("resolved above").clone();
                    Ok((root.clone(), None, base, commit, before))
                }
            };
            let (cwd, branch, base, base_commit, before) = match setup {
                Ok(v) => v,
                Err(e) => {
                    failures.push(AgentBatchFailure { index: i as u32, provider: spec.id, error: e.to_string() });
                    continue;
                }
            };
            let saved = if before.is_empty() {
                None
            } else {
                let name = format!("{id}.before");
                let (dir, at, files) = (self.shared.paths.store_dir.join(&name), cwd.clone(), before.clone());
                let sessions = self.shared.sessions.clone();
                let tid = id.clone();
                let ts = now_ms();
                match vcs(&self.shared, move || {
                    let ok = worktree::save_before(&at, &files, &dir)?;
                    if ok {
                        let refs = worktree::manifest_entries_with_sizes(&dir);
                        let _ = sessions.replace_snapshot_refs(&tid, "before", &refs, ts);
                    }
                    Ok(ok)
                })
                .await
                {
                    Ok(ok) => ok.then_some(name),
                    Err(e) => {
                        tracing::warn!("saving the changed files of agent task {id}: {e}");
                        None
                    }
                }
            };
            prepared.push(PreparedAttempt {
                orig_index: i as u32,
                id,
                spec,
                target,
                config,
                label,
                cwd,
                branch,
                base,
                base_commit,
                before,
                saved,
            });
        }

        if prepared.is_empty() {
            let msg = failures.first().map_or_else(|| "could not start parallel tasks".to_owned(), |f| f.error.clone());
            return Err(IdeError::invalid(msg));
        }

        let count = prepared.len() as u32;
        let now = now_ms();
        let mut created_tasks = Vec::with_capacity(prepared.len());
        let mut handles_to_spawn = Vec::with_capacity(prepared.len());
        let pending_judge = req.judge;

        for (slot_idx, item) in prepared.into_iter().enumerate() {
            let _ = item.orig_index;
            let batch_meta = is_multi.then(|| {
                Box::new(AgentTaskBatch {
                    id: batch_id.clone(),
                    role: AgentBatchRole::Attempt,
                    index: slot_idx as u32,
                    count,
                    label: Some(item.label),
                })
            });
            let task = AgentTask {
                expired_checkpoints: None,
                previous_agents: Box::default(),
                project_root: project_root.clone(),
                instructions: None,
                id: item.id,
                title: title.clone(),
                provider: item.spec.id.clone(),
                model: model_of(&item.config),
                status: if req.idle { AgentStatus::Ready } else { AgentStatus::Starting },
                isolation: req.isolation,
                cwd: IpcPath(item.cwd),
                branch: item.branch,
                base: item.base,
                base_commit: item.base_commit,
                error: None,
                created_ms: now,
                updated_ms: now,
                config: item.config,
                commands: self.shared.known_commands(&item.spec.id),
                usage: None,
                queue: Vec::new(),
                capabilities: self.shared.probes.lock().get(&item.spec.id).map(|p| p.capabilities).unwrap_or_default(),
                resets_ms: None,
                retry: None,
                background: Box::default(),
                mcp_overrides: item.target.mcp_overrides,
                skill_overrides: item.target.skill_overrides,
                memory_overrides: item.target.memory_overrides.filter(|m| !m.is_empty()).map(Box::new),
                dispatch_policy: None,
                stats: Box::default(),
                interrupted: None,
                unread: false,
                recovery_window_mins: None,
                automation: None,
                batch: batch_meta,
                applied: false,
                prompt_suggestions: Box::default(),
                swarm: None,
                remote: None,
            };
            let file = TaskFile {
                task: task.clone(),
                session_id: None,
                entries: Vec::new(),
                wanted: item.target.config,
                pending_model: None,
                pending_switch: None,
                before: item.before,
                saved: item.saved,
                touched: (req.isolation == Isolation::Local).then(BTreeSet::new),
                turn: None,
                turns: Vec::new(),
                subagents: Vec::new(),
                pending_rollback: 0,
                // Keep a stable shared title across every attempt in the comparison batch.
                title_renamed: is_multi,
                auto_title: None,
                ephemeral: false,
                hidden: false,
                pending_native_fork: None,
                needs_handoff: false,
                applied_files: BTreeMap::new(),
                pending_judge: pending_judge.clone(),
            };
            let handle = Task::restore(file, self.shared.clone());
            {
                let mut s = handle.state.lock();
                s.busy = !req.idle;
                if !req.idle {
                    s.pending_prompt = Some(prompt.clone());
                }
            }
            created_tasks.push(task);
            handles_to_spawn.push(handle);
        }

        let epoch = {
            let mut tasks = self.tasks.write();
            let epoch = self.shared.shutdown_epoch();
            for handle in &handles_to_spawn {
                tasks.insert(handle.id.clone(), handle.clone());
            }
            epoch
        };

        for handle in handles_to_spawn {
            handle.emit_task();
            handle.persist();
            if !req.idle {
                let p = prompt.clone();
                self.shared.runtime.spawn(async move { handle.run_scheduled(p, None, epoch).await });
            }
        }

        Ok(AgentBatchCreated { batch_id, tasks: created_tasks, failures })
    }

    /// Sends a message. While the agent works it is queued, or with `now` the current turn
    /// is cancelled and the message goes next.
    pub async fn prompt(&self, id: &str, prompt: AgentPrompt, now: bool) -> IdeResult<()> {
        self.prompt_inner(id, prompt, now, None).await
    }

    /// Sends or queues a scheduled turn (`SameTask`, `Send Later`, or `/loop`), carrying its
    /// provenance through `AgentTask::queue` so trust, worktree confinement, and the interactive
    /// approval ceiling are re-verified right before dispatch.
    pub async fn prompt_scheduled(&self, id: &str, prompt: AgentPrompt, mut meta: ScheduledTurnMeta) -> IdeResult<()> {
        let task = self.task(id)?;
        task.verify_worktree_cwd_confined()?;
        if prompt.target_provider.is_some() {
            meta.extra_choices.extend(prompt.target_config.iter().cloned());
        }
        let check_current = {
            let s = task.state.lock();
            !s.busy && prompt.target_provider.as_ref().is_none_or(|target| target == &s.task.provider)
        };
        if check_current {
            self.enforce_scheduled_turn_permissions(id, meta.permissions, &meta.extra_choices).await?;
        }
        self.prompt_inner(id, prompt, false, Some(meta)).await
    }

    async fn prompt_inner(
        &self,
        id: &str,
        prompt: AgentPrompt,
        now: bool,
        scheduled: Option<ScheduledTurnMeta>,
    ) -> IdeResult<()> {
        let task = self.task(id)?;
        task.verify_worktree_cwd_confined()?;
        let prompt = clean(prompt).ok_or_else(|| IdeError::invalid("empty message"))?;
        if let Some(provider) = &prompt.target_provider
            && self.shared.spec(provider).is_none()
        {
            return Err(IdeError::invalid(format!("unknown agent {provider}")));
        }
        // An agent that takes messages mid-turn gets it right away (never for scheduled turns,
        // which must run their own dispatch trust and permission checks).
        let prompt = match now && scheduled.is_none() {
            true => match task.steer(prompt).await {
                Ok(()) => return Ok(()),
                Err(prompt) => prompt,
            },
            false => prompt,
        };
        let start = {
            let mut s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            if s.discovering_model.is_some() {
                return Err(IdeError::unavailable("Model settings are still loading"));
            }
            if s.busy {
                let mut prompt = prompt;
                prompt.target_provider.get_or_insert_with(|| s.task.provider.clone());
                let item = AgentQueued { id: uuid::Uuid::new_v4().simple().to_string(), prompt, scheduled };
                if now {
                    s.task.queue.insert(0, item);
                } else {
                    s.task.queue.push(item);
                }
                None
            } else {
                let epoch = self.shared.shutdown_epoch();
                s.busy = true;
                s.task.prompt_suggestions.clear();
                s.pending_prompt = Some(prompt.clone());
                s.active_scheduled_turn = scheduled.clone();
                // A run watcher reads the status before the spawned turn shows its prompt, and
                // would take the previous turn's `Ready` for the end of this one.
                if scheduled.is_some() {
                    s.change_status(AgentStatus::Starting, None);
                }
                Some((prompt, scheduled, epoch))
            }
        };
        match start {
            Some((prompt, sched, epoch)) => {
                self.shared.runtime.spawn(async move { task.run_scheduled(prompt, sched, epoch).await });
            }
            None => {
                task.persist();
                task.emit_task();
                if now {
                    task.send_now.store(true, Ordering::Release);
                    task.cancel();
                }
            }
        }
        Ok(())
    }

    /// Runs `command` (a composer line starting with `!`) in the task's folder with the user's
    /// shell, without starting a turn: it shows as one entry with its output and exit code,
    /// and goes to the agent with the next message.
    pub async fn run_shell(&self, id: &str, command: &str, cancel: ide_core::CancellationToken) -> IdeResult<()> {
        let task = self.task(id)?;
        let command = command.trim();
        if command.is_empty() {
            return Err(IdeError::invalid("empty command"));
        }
        let cwd = {
            let s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            s.task.cwd.0.clone()
        };
        task.shell(command, &cwd, &cancel).await;
        Ok(())
    }

    /// Drops a queued message.
    pub fn unqueue(&self, id: &str, queued: &str) -> IdeResult<AgentQueued> {
        self.task(id)?.take_queued(queued, false).map(|(item, _, _)| item)
    }

    /// Sends queued message `queued` now: into the running turn when the agent takes
    /// messages mid-turn, else next, cancelling the current turn if there is one.
    pub async fn send_queued_now(&self, id: &str, queued: &str) -> IdeResult<()> {
        let task = self.task(id)?;
        let (item, busy, epoch) = task.take_queued(queued, true)?;
        let scheduled = item.scheduled;
        if !busy {
            task.state.lock().active_scheduled_turn = scheduled.clone();
            self.shared.runtime.spawn(async move { task.run_scheduled(item.prompt, scheduled, epoch).await });
            return Ok(());
        }
        // Out of the queue while it is steered, so the turn ending meanwhile doesn't send it twice.
        // Scheduled items never steer mid-turn so their dispatch trust & ceiling checks run first.
        let prompt = if scheduled.is_none() {
            match task.steer(item.prompt).await {
                Ok(()) => return Ok(()),
                Err(prompt) => prompt,
            }
        } else {
            item.prompt
        };
        let start = {
            let mut s = task.state.lock();
            if s.busy {
                s.task.queue.insert(0, AgentQueued { id: item.id, prompt, scheduled });
                None
            } else {
                // The turn ended while steering was tried: nothing is left to interrupt.
                let epoch = self.shared.shutdown_epoch();
                s.busy = true;
                s.active_scheduled_turn = scheduled.clone();
                Some((prompt, scheduled, epoch))
            }
        };
        match start {
            Some((prompt, sched, epoch)) => {
                self.shared.runtime.spawn(async move { task.run_scheduled(prompt, sched, epoch).await });
            }
            None => {
                task.persist();
                task.emit_task();
                task.send_now.store(true, Ordering::Release);
                task.cancel();
            }
        }
        Ok(())
    }

    /// Changes a session setting (model, mode…): right away when the agent runs, else when it next starts.
    pub async fn set_config(&self, id: &str, option: &str, value: String) -> IdeResult<()> {
        Self::set_task_config(self.task(id)?, option, value).await
    }

    pub(crate) async fn set_task_config(task: Arc<Task>, option: &str, value: String) -> IdeResult<()> {
        let provider = task.state.lock().task.provider.clone();
        let discovered = task
            .shared
            .paths
            .catalogs
            .cached(&task.shared, &provider)
            .config
            .iter()
            .find(|o| o.id == option && o.category.as_deref() == Some("model"))
            .cloned();
        let (target, change) = {
            let mut s = task.state.lock();
            let busy = s.busy;
            let archived = s.task.status == AgentStatus::Archived;
            if let Some(pending) = &mut s.pending_model
                && let Some(target) = pending.options.iter().find(|o| o.id == option)
            {
                if archived || busy {
                    return Err(IdeError::invalid("The pending model settings cannot be changed now"));
                }
                if !target.values.iter().any(|v| v.value == value) {
                    return Err(IdeError::invalid(format!("{} has no value {value}", target.name)));
                }
                pending.choices.retain(|c| c.id != option);
                pending.choices.push(AgentConfigChoice { id: option.to_owned(), value });
                drop(s);
                task.persist();
                task.emit_task();
                return Ok(());
            }
            let session_target = s.task.config.iter().find(|o| o.id == option).cloned();
            let recovered_model = session_target.is_none();
            let target = match session_target {
                Some(target) => target,
                None if discovered.is_some() => discovered.unwrap(),
                None => return Err(IdeError::not_found("no such setting")),
            };
            if s.pending_model.is_some() && config::is_per_model_option(&target) {
                return Err(IdeError::invalid("This setting is not available on the selected model"));
            }
            if recovered_model {
                (target, None)
            } else if !target.values.iter().any(|v| v.value == value) {
                if target.category.as_deref() != Some("model") {
                    return Err(IdeError::invalid(format!("{} has no value {value}", target.name)));
                }
                (target, None)
            } else {
                let switching_model = target.category.as_deref() == Some("model");
                if switching_model {
                    if s.pending_model.is_some() && s.busy {
                        return Err(IdeError::invalid("The pending model settings cannot be changed now"));
                    }
                    s.model_choice += 1;
                    s.pending_model = None;
                    s.discovering_model = None;
                }
                let previous_levels = (switching_model && target.current.as_deref() != Some(value.as_str()))
                    .then(|| s.task.config.extract_if(.., |o| config::is_per_model_option(o)).collect::<Vec<_>>());
                s.wanted.retain(|c| c.id != option);
                s.wanted.push(AgentConfigChoice { id: option.to_owned(), value: value.clone() });
                s.task.config.iter_mut().find(|o| o.id == option).expect("selected setting").current =
                    Some(value.clone());
                s.task.model = model_of(&s.task.config).or(s.task.model.take());
                (target, Some((s.model_choice, previous_levels)))
            }
        };
        let Some((model_choice, previous_levels)) = change else {
            return task.switch_discovered_model(target, value).await;
        };
        let previous = target.current.clone();
        // Cursor's `session/set_config_option` (Fast, effort) can take seconds. Show the
        // choice first so the switch and slider move immediately.
        task.persist();
        task.emit_task();

        let live = task.live.lock().clone().filter(|l| !l.peer.is_closed());
        // The task's copy holds its model's per-model options unless a model switch the agent
        // never reported dropped them: caching that copy would erase the model's known levels.
        let mut model_options = (target.category.as_deref() != Some("model")
            || previous.as_deref() == Some(value.as_str()))
            && task.state.lock().task.config.iter().any(config::is_per_model_option);
        if live.is_none()
            && target.category.as_deref() == Some("model")
            && (previous.as_deref() != Some(value.as_str()) || !model_options)
        {
            let provider = task.state.lock().task.provider.clone();
            let levels = task.shared.paths.catalogs.load_levels(&task.shared, &provider, &value).await;
            // Another selection may have superseded this discovery while it was waiting.
            if task.state.lock().model_choice != model_choice {
                return Ok(());
            }
            let levels = match levels {
                Ok(levels) => levels,
                Err(error) => {
                    restore_config_choice(&task, &target, &value, previous.as_deref(), model_choice, previous_levels);
                    task.persist();
                    task.emit_task();
                    return Err(IdeError::unavailable(error));
                }
            };
            let mut s = task.state.lock();
            if s.model_choice != model_choice {
                return Ok(());
            }
            s.task.config.retain(|o| !config::is_per_model_option(o));
            s.task.config.extend(levels);
            model_options = true;
        }
        let mut fresh_reported = false;
        if let Some(live) = live.filter(|_| !config::is_client_option(option)) {
            let (method, mut params) = config::set_request(&target, &value);
            params["sessionId"] = json!(live.session);
            let reply: Value = match live.peer.request(method, params, None).await {
                Ok(reply) => reply,
                Err(e) => {
                    restore_config_choice(&task, &target, &value, previous.as_deref(), model_choice, previous_levels);
                    task.persist();
                    task.emit_task();
                    return Err(IdeError::internal(task.describe(e)));
                }
            };
            if task.state.lock().task.provider != provider
                || (target.category.as_deref() == Some("model") && task.state.lock().model_choice != model_choice)
            {
                return Ok(());
            }
            if let Some(options) = reply.get("configOptions") {
                config::merge_update(&mut task.state.lock().task.config, options);
                model_options = true;
                fresh_reported = true;
            } else if target.category.as_deref() == Some("model") {
                // Old model controls were removed above, so these came from an update
                // that preceded the response.
                model_options = task.state.lock().task.config.iter().any(config::is_per_model_option);
            }
        }
        {
            let mut s = task.state.lock();
            if s.task.provider != provider
                || (target.category.as_deref() == Some("model") && s.model_choice != model_choice)
            {
                return Ok(());
            }
            if !model_options && target.category.as_deref() == Some("model") {
                s.task.config.retain(|o| !config::is_per_model_option(o));
            }
            if !fresh_reported && let Some(o) = s.task.config.iter_mut().find(|o| o.id == option) {
                o.current = Some(value);
            }
            s.task.model = model_of(&s.task.config).or(s.task.model.take());
            sync_usage_context_size(&mut s.task);
            let provider = s.task.provider.clone();
            let config = s.task.config.clone();
            let model = s.task.model.clone().filter(|_| model_options);
            drop(s);
            task.shared.remember(&provider, Some(&config), None, model.as_deref());
        }
        task.approve_pending();
        task.persist();
        task.emit_task();
        if let Some(repo) = task.shared.agent_context.read().clone() {
            let project_root = task.shared.paths.project_root.clone();
            let sessions_repo = task.shared.sessions.clone();
            let runtime = task.shared.runtime.clone();
            let task = task.clone();
            runtime.spawn_blocking(move || {
                let s = task.state.lock();
                let was_loaded = s.history.is_loaded();
                let ctx = crate::context_store::extract_session_context(&project_root, &s);
                let task_id = s.task.id.clone();
                drop(s);
                if !was_loaded {
                    task.state.lock().history.evict(sessions_repo, task_id);
                }
                if let Some(ctx) = ctx {
                    let _ = repo.upsert_session(&ctx);
                }
            });
        }
        Ok(())
    }

    /// Copies the task's conversation into a new task in the same directory, up to its
    /// first `turns` turns (all of them when `None`). The copy loads its own session on
    /// its first message.
    pub async fn fork(&self, id: &str, turns: Option<u32>) -> IdeResult<AgentTask> {
        let source = self.task(id)?;
        // While a turn runs, the copy stops before it.
        let running = {
            let s = source.state.lock();
            let turn_runs =
                matches!(s.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput)
                    && running_turn(&s.history.conversation.main.entries).is_some();
            if s.busy && !turn_runs {
                return Err(IdeError::invalid("wait until the agent is done"));
            }
            s.busy
        };
        let epoch = self.shared.shutdown_epoch();
        // A Codex fork must be opened by its own task: the creating app-server owns its writer.
        // It can also fork a recorded thread whose writer is held by another process.
        let (source_provider, source_session, portable) = {
            let s = source.state.lock();
            (s.task.provider.clone(), s.session_id.clone(), !s.task.previous_agents.is_empty())
        };
        let codex_source = source
            .shared
            .spec(&source_provider)
            .is_some_and(|spec| spec.driver == provider::Driver::Codex)
            .then_some(source_session)
            .flatten();
        let live = if !portable && codex_source.is_none() {
            Some(source.ensure_session(epoch).await.map_err(IdeError::internal)?)
        } else {
            None
        };
        let total = turn_starts(&source.state.lock().history.conversation.main.entries).len() as u32;
        let done = total - u32::from(running);
        let keep = turns.unwrap_or(done).min(done);
        let capabilities = live.as_ref().map(|l| l.capabilities).unwrap_or(source.state.lock().task.capabilities);
        if !portable && (!capabilities.fork || (keep < total && !capabilities.rollback)) {
            return Err(IdeError::invalid("this agent can't copy a conversation from there"));
        }
        if keep == 0 && running {
            return Err(IdeError::invalid("wait until the agent finishes its first turn"));
        }
        let session = if let Some(live) = &live {
            let (cwd, provider_id, mcp_overrides, project_root) = {
                let s = source.state.lock();
                let t = &s.task;
                (t.cwd.0.clone(), t.provider.clone(), t.mcp_overrides.clone(), t.project_root.clone().map(|p| p.0))
            };
            let base_id = source.shared.base_id(&provider_id);
            let mcp_servers = source.shared.mcp_servers_for_session(
                &provider_id,
                &live.init,
                &mcp_overrides,
                project_root.as_deref(),
                None,
            )?;
            let roots = source.shared.additional_directories(&live.init, &cwd, project_root.as_deref());
            let skills_delivery = source.stage_skills(stage_key(live.driver), &cwd).await;
            let memory_delivery = source.memory_delivery(live.driver, &base_id);
            let cwd_s = dunce::canonicalize(&cwd).unwrap_or(cwd).to_string_lossy().into_owned();
            let mut params =
                session_params(&cwd_s, &mcp_servers, skills_delivery.as_ref(), memory_delivery.as_ref(), &roots);
            params["sessionId"] = json!(live.session);
            set_openidea_meta(&mut params, "forkTurns", json!(keep));
            let reply: Value = live
                .peer
                .request("session/fork", params, None)
                .await
                .map_err(|e| IdeError::internal(source.describe(e)))?;
            let id = reply
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| IdeError::internal("the agent returned no session"))?
                .to_owned();
            Some((id, forked_turns(&reply) == Some(keep)))
        } else {
            None
        };
        let file = {
            let s = source.state.lock();
            let mut entries = s.history.conversation.main.entries.clone();
            if let Some(&cut) = turn_starts(&entries).get(keep as usize) {
                entries.truncate(cut);
            }
            let now = now_ms();
            let mut previous_agents = s.task.previous_agents.clone();
            if portable {
                handoff::retain_history(&mut previous_agents, &s.task.provider, entries.len());
            }
            let task = AgentTask {
                expired_checkpoints: s.task.expired_checkpoints.as_deref().cloned().map(|mut expired| {
                    expired.turns = expired.turns.min(keep);
                    Box::new(expired)
                }),
                previous_agents,
                id: uuid::Uuid::new_v4().simple().to_string(),
                status: AgentStatus::Ready,
                error: None,
                created_ms: now,
                updated_ms: now,
                usage: None,
                queue: Vec::new(),
                resets_ms: None,
                retry: None,
                background: Box::default(),
                stats: Box::default(),
                interrupted: None,
                unread: false,
                automation: None,
                batch: None,
                applied: false,
                prompt_suggestions: Box::default(),
                swarm: None,
                remote: None,
                ..s.task.clone()
            };
            let (session, cut) = match session {
                Some((id, cut)) => (Some(id), cut),
                None => (None, false),
            };
            TaskFile {
                task,
                session_id: session,
                entries,
                wanted: s.wanted.clone(),
                pending_model: None,
                pending_switch: None,
                before: (*s.before).clone(),
                saved: s.saved.clone(),
                touched: s.touched.as_deref().cloned(),
                // The copies are the source's: the fork's turns are recorded as it runs them.
                turn: None,
                turns: Vec::new(),
                subagents: s.history.conversation.saved_subagents(),
                pending_rollback: if cut || portable { 0 } else { total - keep },
                title_renamed: s.title_renamed,
                auto_title: s.auto_title.clone(),
                ephemeral: s.ephemeral,
                hidden: false,
                needs_handoff: portable,
                pending_native_fork: codex_source.filter(|_| !portable).map(|source| ForkStart {
                    source,
                    target: None,
                    turns: Some(keep),
                }),
                applied_files: BTreeMap::new(),
                pending_judge: None,
            }
        };
        // Copying may have started the source's agent: it stops again once idle.
        if live.is_some() {
            source.release_when_idle();
        }
        let task = Task::restore(file, self.shared.clone());
        if portable {
            task.state.lock().history.conversation.archive_session();
        } else if live.is_none() {
            // Establish the fork before returning so its snapshot cannot drift while the source continues.
            task.ensure_session(epoch).await.map_err(IdeError::internal)?;
            task.release_when_idle();
        }
        self.tasks.write().insert(task.id.clone(), task.clone());
        task.persist();
        task.emit_task();
        let copy = task.state.lock().task.clone();
        Ok(copy)
    }

    /// Drops the task's turns after its first `turns`, in the agent's session and in the
    /// conversation; returns the message that started the first dropped turn. With `files`,
    /// the files the dropped turns changed go back as they were when the first of them
    /// started; otherwise they stay as they are.
    pub async fn rollback(&self, id: &str, turns: u32, files: bool) -> IdeResult<Option<AgentPrompt>> {
        let task = self.task(id)?;
        let (starts, cut) = {
            let mut s = task.state.lock();
            if s.busy {
                return Err(IdeError::invalid("wait until the agent is done"));
            }
            let starts = turn_starts(&s.history.conversation.main.entries);
            let Some(&cut) = starts.get(turns as usize) else { return Ok(None) };
            s.busy = true;
            (starts, cut)
        };
        let guard = BusyGuard(task.clone());
        // Read and checked before anything changes: a file that can't go back stops it all.
        let planned = if files { self.plan_rewind(&task, turns as usize, starts.len()).await? } else { Vec::new() };
        // Dropping every turn starts the conversation over, which needs no agent-side
        // rewind — and some agents cannot rewind past their first turn (a resumed
        // Claude Code session). A fresh session avoids both.
        if turns == 0 || !task.state.lock().task.previous_agents.is_empty() {
            task.kill();
            let restamped = self.write_rewind(&task, planned).await?;
            let (first, dir, kept, dirty) = {
                let mut s = task.state.lock();
                let first = match s.history.conversation.main.entries.get(cut) {
                    Some(AgentEntry::User { text, .. }) => {
                        Some(AgentPrompt { text: text.clone(), ..Default::default() })
                    }
                    _ => None,
                };
                s.session_id = None;
                s.pending_model = None;
                s.model_choice += 1;
                s.discovering_model = None;
                let dirty = if turns == 0 {
                    s.history.conversation = Conversation::default();
                    s.task.previous_agents.clear();
                    Vec::new()
                } else {
                    s.history.conversation.truncate(cut);
                    let current = s.task.provider.clone();
                    handoff::retain_history(&mut s.task.previous_agents, &current, cut);
                    s.history.conversation.archive_session()
                };
                s.needs_handoff = turns != 0;
                // The fresh session reports its own usage; nothing carries over.
                s.task.usage = None;
                s.task.prompt_suggestions.clear();
                s.pending_rollback = 0;
                s.task.updated_ms = now_ms();
                Self::finish_rewind(&mut s, turns as usize, restamped);
                (first, task.turn_dir(), s.history.turns.clone(), dirty)
            };
            drop(guard);
            task.streamed.lock().clear();
            task.persist();
            self.shared
                .emit(AgentEvent::Truncated { task: id.to_owned(), length: if turns == 0 { 0 } else { cut as u32 } });
            task.mark_dirty(dirty);
            task.emit_task();
            self.prune_turn_copies(id, dir, kept).await;
            return Ok(first);
        }
        let epoch = self.shared.shutdown_epoch();
        let live = task.ensure_session(epoch).await.map_err(IdeError::internal)?;
        if !live.capabilities.rollback {
            return Err(IdeError::invalid("this agent can't undo turns"));
        }
        let drop_turns = (starts.len() - turns as usize) as u32;
        let _: Value = live
            .peer
            .request("_thoughtworks/rollback", json!({ "sessionId": live.session, "turns": drop_turns }), None)
            .await
            .map_err(|e| IdeError::internal(task.describe(e)))?;
        let restamped = self.write_rewind(&task, planned).await?;
        let (first, dir, kept) = {
            let mut s = task.state.lock();
            let first = match s.history.conversation.main.entries.get(cut) {
                Some(AgentEntry::User { text, .. }) => Some(AgentPrompt { text: text.clone(), ..Default::default() }),
                _ => None,
            };
            s.history.conversation.truncate(cut);
            s.task.prompt_suggestions.clear();
            s.task.updated_ms = now_ms();
            Self::finish_rewind(&mut s, turns as usize, restamped);
            (first, task.turn_dir(), s.history.turns.clone())
        };
        drop(guard);
        task.streamed.lock().clear();
        task.persist();
        self.shared.emit(AgentEvent::Truncated { task: id.to_owned(), length: cut as u32 });
        task.emit_task();
        self.prune_turn_copies(id, dir, kept).await;
        // Undoing may have started the agent: it stops again once idle.
        task.release_when_idle();
        Ok(first)
    }

    /// What `provider` reports about itself, from `initialize` alone: no session is opened,
    /// so no MCP server, hook or sign-in runs. A successful answer is remembered until
    /// `refresh`; a failed one is not, so a transient startup failure (a CLI updating itself,
    /// a busy machine) is retried on the next call instead of being shown for the rest of
    /// the session.
    pub async fn probe(&self, provider: &str, refresh: bool) -> IdeResult<AgentProbe> {
        let _connection = self.shared.gateway.lock().reserve(provider);
        if !refresh && let Some(p) = self.shared.probes.lock().get(provider) {
            return Ok(p.clone());
        }
        let raw_spec =
            self.shared.spec(provider).ok_or_else(|| IdeError::invalid(format!("unknown agent {provider}")))?;
        let raw_spec = if raw_spec.driver == provider::Driver::ThoughtAgent {
            self.shared.resolve_thought_agent_backend(None).unwrap_or(raw_spec)
        } else {
            raw_spec
        };
        let can_fallback =
            raw_spec.driver == provider::Driver::Copilot && !self.shared.uses_copilot_acp_fallback(&raw_spec);
        let mut active_spec = if raw_spec.driver == provider::Driver::Copilot && !can_fallback {
            native::copilot::acp_fallback_spec(&raw_spec)
        } else {
            raw_spec.clone()
        };
        let reply = match self.probe_once(&active_spec).await {
            Ok(reply) => Ok(reply),
            Err((err, fallback)) if can_fallback && fallback != native::copilot::AcpFallback::None => {
                tracing::warn!("Copilot headless probe failed ({err}); falling back to `copilot --acp`");
                active_spec = native::copilot::acp_fallback_spec(&raw_spec);
                let reply = self.probe_once(&active_spec).await.map_err(|(e, _)| e);
                if reply.is_ok() && fallback == native::copilot::AcpFallback::Sticky {
                    self.shared.mark_copilot_acp_fallback(&raw_spec);
                }
                reply
            }
            Err((err, _)) => Err(err),
        };
        let mut probe = AgentProbe {
            provider: active_spec.id.clone(),
            name: None,
            version: None,
            protocol: match active_spec.driver {
                provider::Driver::Acp => "ACP".into(),
                _ => "native".into(),
            },
            capabilities: AgentCapabilities::default(),
            auth_methods: Vec::new(),
            error: None,
        };
        match reply {
            Ok(reply) => {
                let init = acp::Negotiated::from_initialize(&reply);
                let info = init.agent_info.clone().unwrap_or_default();
                let text = |k: &str| info.get(k).and_then(Value::as_str).map(str::to_owned);
                probe.name = text("title").or_else(|| text("name"));
                probe.version = text("version");
                if active_spec.driver == provider::Driver::Acp {
                    probe.protocol = format!("ACP v{}", init.generation);
                }
                probe.capabilities = capabilities_of(&init).0;
                probe.auth_methods = init
                    .auth_methods
                    .iter()
                    .filter_map(|m| m.get("name").or_else(|| m.get("id")).and_then(Value::as_str).map(str::to_owned))
                    .collect();
            }
            Err(e) => probe.error = Some(e),
        }
        if probe.error.is_none() {
            self.shared.probes.lock().insert(active_spec.id, probe.clone());
        }
        Ok(probe)
    }

    /// Checks authentication, subscription tier, auth methods, and live quota for a native provider.
    pub async fn auth_status(&self, provider_id: &str) -> IdeResult<AgentAuthStatus> {
        *self.shared.providers.write() = self.shared.load_all_providers();
        let spec = self
            .shared
            .spec(provider_id)
            .ok_or_else(|| IdeError::not_found(format!("unknown agent provider: {provider_id}")))?;
        match spec.driver {
            provider::Driver::Antigravity => {
                let status = native::antigravity::auth_status(&spec, &self.shared.paths.project_root).await?;
                if !status.limits.is_empty() {
                    self.shared
                        .emit(AgentEvent::Limits { provider: status.provider.clone(), limits: status.limits.clone() });
                }
                if status.authenticated {
                    self.spawn_antigravity_quota_refresh(spec);
                }
                Ok(status)
            }
            provider::Driver::Cursor => native::cursor::auth_status(&spec, &self.shared.paths.project_root).await,
            _ => Err(IdeError::invalid(format!("{} does not support in-IDE authentication", spec.name))),
        }
    }

    /// Runs in-IDE authentication (e.g. Google OAuth or Cursor browser flow) for `provider_id`.
    pub async fn authenticate(&self, provider_id: &str, method_id: &str) -> IdeResult<AgentAuthStatus> {
        let spec = self
            .shared
            .spec(provider_id)
            .ok_or_else(|| IdeError::not_found(format!("unknown agent provider: {provider_id}")))?;
        match spec.driver {
            provider::Driver::Antigravity => {
                let status =
                    native::antigravity::authenticate(&spec, &self.shared.paths.project_root, method_id).await?;
                if !status.limits.is_empty() {
                    self.shared
                        .emit(AgentEvent::Limits { provider: status.provider.clone(), limits: status.limits.clone() });
                }
                if status.authenticated {
                    let _ = self.refresh_models(provider_id, true, None);
                    self.spawn_antigravity_quota_refresh(spec);
                }
                Ok(status)
            }
            provider::Driver::Cursor => {
                let status = native::cursor::authenticate(&spec, &self.shared.paths.project_root, method_id).await?;
                if status.authenticated {
                    let _ = self.refresh_models(provider_id, true, None);
                }
                Ok(status)
            }
            _ => Err(IdeError::invalid(format!("{} does not support in-IDE authentication", spec.name))),
        }
    }

    /// Refreshes Antigravity quota asynchronously in the background (respecting cache TTL and
    /// failure circuit-breaker cooldown) so `auth_status` / `authenticate` never block on `/usage`.
    pub(crate) fn spawn_antigravity_quota_refresh(&self, spec: provider::ProviderSpec) {
        let shared = self.shared.clone();
        let cwd = self.shared.paths.project_root.clone();
        self.shared.runtime.spawn(async move {
            let provider = spec.id.clone();
            if let Some(limits) = native::antigravity::refresh_quota_auto(&spec, &cwd).await
                && !limits.is_empty()
            {
                shared.emit(AgentEvent::Limits { provider, limits });
            }
        });
    }

    /// Signs out of `provider_id` from inside the IDE.
    pub async fn logout(&self, provider_id: &str) -> IdeResult<()> {
        let spec = self
            .shared
            .spec(provider_id)
            .ok_or_else(|| IdeError::not_found(format!("unknown agent provider: {provider_id}")))?;
        match spec.driver {
            provider::Driver::Antigravity => {
                native::antigravity::logout(&spec, &self.shared.paths.project_root).await?;
                self.shared.emit(AgentEvent::Limits { provider: provider_id.to_owned(), limits: Vec::new() });
                Ok(())
            }
            provider::Driver::Cursor => {
                native::cursor::logout(&spec, &self.shared.paths.project_root).await?;
                self.shared.emit(AgentEvent::Limits { provider: provider_id.to_owned(), limits: Vec::new() });
                Ok(())
            }
            _ => Err(IdeError::invalid(format!("{} does not support in-IDE sign out", spec.name))),
        }
    }

    /// Refreshes and broadcasts live usage limits / quota for `provider_id`.
    pub async fn refresh_limits(&self, provider_id: &str) -> IdeResult<Vec<AgentLimit>> {
        *self.shared.providers.write() = self.shared.load_all_providers();
        let spec = self
            .shared
            .spec(provider_id)
            .ok_or_else(|| IdeError::not_found(format!("unknown agent provider: {provider_id}")))?;
        match spec.driver {
            provider::Driver::Antigravity => {
                let limits = native::antigravity::refresh_quota(&spec, &self.shared.paths.project_root).await?;
                self.shared.emit(AgentEvent::Limits { provider: provider_id.to_owned(), limits: limits.clone() });
                Ok(limits)
            }
            _ => Ok(Vec::new()),
        }
    }

    pub(crate) async fn probe_once(
        &self,
        spec: &provider::ProviderSpec,
    ) -> Result<Value, (String, native::copilot::AcpFallback)> {
        let spec = {
            let spec = spec.clone();
            let cwd = self.shared.paths.project_root.clone();
            tokio::task::spawn_blocking(move || spec.resolve_for_launch(&cwd).prepare_node(&cwd))
                .await
                .map_err(|e| (e.to_string(), native::copilot::AcpFallback::None))?
                .map_err(|e| (e.message, native::copilot::AcpFallback::None))?
        };
        let stderr: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let lines = stderr.clone();
        let on_stderr: Box<dyn Fn(String) + Send + Sync> = Box::new(move |l| {
            let mut buf = lines.lock();
            if buf.len() == STDERR_LINES {
                buf.pop_front();
            }
            buf.push_back(l);
        });
        let started = (self.shared.connector)(
            &spec,
            &self.shared.paths.project_root,
            Arc::new(ide_jsonrpc::NoopHandler),
            on_stderr,
        );
        match started {
            Err(e) => Err((
                format!("Couldn't start {} (`{}`): {e}", spec.name, spec.command),
                if native::copilot::is_missing_binary_error(&e) {
                    native::copilot::AcpFallback::None
                } else {
                    native::copilot::AcpFallback::Sticky
                },
            )),
            Ok(peer) => {
                let params = acp::initialize_params(&client_info());
                let r = tokio::time::timeout(PROBE_TIMEOUT, peer.request::<_, Value>("initialize", params, None)).await;
                peer.kill();
                match r {
                    Ok(Ok(v)) => Ok(v),
                    Ok(Err(e)) => {
                        let fallback = native::copilot::fallback_for_rpc_error(&e, false);
                        Err((Self::probe_failure(&e, &spec, &stderr), fallback))
                    }
                    Err(_) => Err(("the agent did not answer".into(), native::copilot::AcpFallback::Once)),
                }
            }
        }
    }

    /// Why a probe failed, as the new-task page reads it: the error, the command that ran (a shim
    /// or a workspace-local toolchain shows up in that path), and every stderr line the process
    /// wrote. Its first line usually names the problem and the last only points at a site
    /// (`mise-shim: failed to execute mise …` / `See https://mise.jdx.dev …`), so a tail says more
    /// than its last line.
    fn probe_failure(e: &RpcError, spec: &provider::ProviderSpec, stderr: &Mutex<VecDeque<String>>) -> String {
        let mut text = format!("{e} (`{}`)", spec.command);
        let buf = stderr.lock();
        let tail: Vec<&str> = buf.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
        if !tail.is_empty() {
            text.push_str(":\n");
            text.push_str(&tail.join("\n"));
        }
        text
    }

    /// Stops the current turn (`session/cancel`); its pending requests are cancelled.
    /// Queued messages stay queued. With `subagent`, stops only that subagent's work.
    pub fn cancel(&self, id: &str, subagent: Option<String>) -> IdeResult<()> {
        let task = self.task(id)?;
        match subagent {
            None => task.cancel_explicit(),
            Some(sub) => {
                if let Some(live) = task.live.lock().clone() {
                    let _ = live.peer.notify("session/cancel", json!({ "sessionId": sub }));
                }
                task.cancel_requests_of(&Some(sub));
            }
        }
        Ok(())
    }

    /// Resumes an interrupted task with a continuation turn (or immediately wakes a task
    /// waiting in the transient network outage loop).
    pub fn resume(&self, id: &str) -> IdeResult<()> {
        let task = self.task(id)?;
        enum Action {
            WakeNetwork,
            Run { prompt: AgentPrompt, recovery: Option<InterruptionReason>, truncated: bool, epoch: u64 },
        }
        let action = {
            let mut s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            if s.discovering_model.is_some() {
                return Err(IdeError::unavailable("Model settings are still loading"));
            }
            if s.busy {
                if s.task.retry.as_ref().is_some_and(|r| r.deadline_ms.is_some()) {
                    Action::WakeNetwork
                } else {
                    return Err(IdeError::invalid("the agent is already running"));
                }
            } else {
                let Some(interrupted) = s.task.interrupted.take() else {
                    return Err(IdeError::invalid("the task is not interrupted"));
                };
                s.task.unread = false;
                let unsent_initial = s.session_id.is_none()
                    && s.history.conversation.main.entries.len() == 1
                    && matches!(&s.history.conversation.main.entries[0], AgentEntry::User { steered: false, .. });
                // A turn that failed (rather than one stopped by a window close or quit) before any
                // output may never have reached the agent's history.
                let failed = matches!(
                    interrupted.reason,
                    InterruptionReason::NetworkTimeout | InterruptionReason::CursorCapacity
                );
                let unanswered = unanswered_prompt(&s.history.conversation.main.entries).filter(|_| failed);
                let (prompt, recovery, truncated) = if unsent_initial {
                    let popped = s.history.conversation.main.entries.pop();
                    s.history.conversation.truncate(0);
                    Self::finish_rewind(&mut s, 0, Vec::new());
                    match popped {
                        Some(AgentEntry::User { text, images, .. }) => {
                            (AgentPrompt { text, images, ..Default::default() }, None, true)
                        }
                        _ => (continuation_prompt_for(interrupted.reason), Some(interrupted.reason), false),
                    }
                } else if let Some((text, images)) = unanswered {
                    // The agent may never have recorded that prompt: send it again.
                    (AgentPrompt { text, images, ..Default::default() }, Some(interrupted.reason), false)
                } else {
                    (continuation_prompt_for(interrupted.reason), Some(interrupted.reason), false)
                };
                let epoch = self.shared.shutdown_epoch();
                s.busy = true;
                Action::Run { prompt, recovery, truncated, epoch }
            }
        };
        match action {
            Action::WakeNetwork => {
                task.force_resume_now.store(true, Ordering::Release);
                task.network_poke.notify_waiters();
            }
            Action::Run { prompt, recovery, truncated, epoch } => {
                if truncated {
                    task.streamed.lock().clear();
                    self.shared.emit(AgentEvent::Truncated { task: id.to_owned(), length: 0 });
                }
                self.shared.runtime.spawn(async move { task.run_with_recovery(prompt, None, recovery, epoch).await });
            }
        }
        Ok(())
    }

    /// Resumes every currently interrupted task and returns their IDs.
    pub fn resume_all_interrupted(&self) -> IdeResult<Vec<String>> {
        let mut candidates: Vec<(String, f64)> = self
            .tasks
            .read()
            .values()
            .filter_map(|task| {
                let s = task.state.lock();
                if s.task.status == AgentStatus::Archived || s.busy || s.hidden {
                    return None;
                }
                Some((task.id.clone(), s.task.interrupted.as_ref()?.at_ms))
            })
            .collect();
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut resumed = Vec::new();
        for (id, _) in candidates {
            if self.resume(&id).is_ok() {
                resumed.push(id);
            }
        }
        Ok(resumed)
    }

    /// Clears a task's interrupted state without sending a continuation prompt.
    pub fn dismiss_interrupted(&self, id: &str) -> IdeResult<()> {
        let task = self.task(id)?;
        let changed = {
            let mut s = task.state.lock();
            let had_interrupted = s.task.interrupted.take().is_some();
            let had_unread = std::mem::replace(&mut s.task.unread, false);
            had_interrupted || had_unread
        };
        if changed {
            task.persist();
            task.emit_task();
        }
        Ok(())
    }

    /// Marks a task as read (`unread = false`) when the user opens or focuses it.
    pub fn mark_read(&self, id: &str) -> IdeResult<()> {
        let task = self.task(id)?;
        let changed = {
            let mut s = task.state.lock();
            std::mem::replace(&mut s.task.unread, false)
        };
        if changed {
            task.persist();
            task.emit_task();
        }
        Ok(())
    }

    /// Overrides the recovery / network auto-retry window (`None` = global default,
    /// `Some(0)` = Off / Ask, `Some(m)` = `m` minutes) for task `id`.
    pub fn set_recovery_window(&self, id: &str, minutes: Option<u32>) -> IdeResult<()> {
        if let Some(m) = minutes
            && m > 7 * 24 * 60
        {
            return Err(IdeError::invalid("recovery window exceeds maximum"));
        }
        let task = self.task(id)?;
        let changed = {
            let mut s = task.state.lock();
            if s.task.recovery_window_mins == minutes {
                false
            } else {
                s.task.recovery_window_mins = minutes;
                true
            }
        };
        if changed {
            task.persist();
            task.emit_task();
            task.network_poke.notify_waiters();
        }
        Ok(())
    }

    /// Arms or clears the one-shot auto-resume flag on active/interrupted tasks before
    /// closing the project window or quitting ThoughtWorks.
    pub fn set_auto_resume_once(&self, ids: &[String], enabled: bool) {
        for id in ids {
            let Ok(task) = self.task(id) else { continue };
            task.auto_resume_on_close.store(enabled, Ordering::Release);
            let changed = {
                let mut s = task.state.lock();
                if let Some(intr) = s.task.interrupted.as_deref_mut()
                    && intr.auto_resume_once != enabled
                {
                    intr.auto_resume_once = enabled && !intr.was_waiting_for_input;
                    true
                } else {
                    false
                }
            };
            if changed {
                task.persist();
                task.emit_task();
            }
        }
    }

    /// Wakes any task waiting in the transient network outage retry loop (e.g. when the
    /// frontend receives a browser `online` event) so reachability is probed immediately.
    pub fn poke_network(&self) {
        let tasks: Vec<Arc<Task>> = self.tasks.read().values().cloned().collect();
        for task in tasks {
            task.network_poke.notify_waiters();
        }
    }

    /// Reconciles interrupted tasks once per `AgentManager` incarnation according to the
    /// user's recovery policy and safety guardrails, returning what was auto-resumed vs left
    /// waiting for manual confirmation.
    pub fn reconcile_interrupted(&self) -> AgentRecoveryReport {
        let first_reconcile = !self.shared.reconciled.swap(true, Ordering::AcqRel);
        let (default_window, policy) = self.shared.recovery_settings();
        let now = now_ms();

        struct ReconcileCandidate {
            handle: Arc<Task>,
            intr: AgentInterrupted,
            isolation: Isolation,
            cwd: PathBuf,
            override_mins: Option<u32>,
            safe_session: bool,
            current_fp: Option<String>,
        }

        let handles: Vec<Arc<Task>> = self.tasks.read().values().cloned().collect();
        let mut active_local_cwds: HashSet<PathBuf> = HashSet::new();
        let mut interrupted_local_counts: HashMap<PathBuf, usize> = HashMap::new();
        let mut candidates: Vec<ReconcileCandidate> = Vec::new();

        let canon = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        for handle in &handles {
            let s = handle.state.lock();
            if s.task.status == AgentStatus::Archived || s.hidden {
                continue;
            }
            let cwd = canon(&s.task.cwd.0);
            if s.busy || matches!(s.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput)
            {
                if s.task.isolation == Isolation::Local {
                    active_local_cwds.insert(cwd);
                }
                continue;
            }
            if let Some(intr) = s.task.interrupted.as_deref() {
                if s.task.isolation == Isolation::Local {
                    *interrupted_local_counts.entry(cwd.clone()).or_insert(0) += 1;
                }
                let current_fp = config::approval_fingerprint(&s.task.config);
                let safe_session = !s.ephemeral;
                candidates.push(ReconcileCandidate {
                    handle: handle.clone(),
                    intr: intr.clone(),
                    isolation: s.task.isolation,
                    cwd,
                    override_mins: s.task.recovery_window_mins,
                    safe_session,
                    current_fp,
                });
            }
        }

        candidates.sort_by(|a, b| b.intr.at_ms.total_cmp(&a.intr.at_ms));

        let mut auto_resumed = Vec::new();
        let mut remaining = Vec::new();

        for ReconcileCandidate { handle, intr, isolation, cwd, override_mins, safe_session, current_fp } in candidates {
            let window_mins = override_mins.unwrap_or_else(|| default_window.minutes());
            let within_window = window_mins > 0 && (now - intr.at_ms) <= (window_mins as f64) * 60_000.0;
            let policy_allows = if intr.auto_resume_once {
                true
            } else {
                match policy {
                    ide_core::settings::ResumeInterruptedPolicy::Off
                    | ide_core::settings::ResumeInterruptedPolicy::Ask => false,
                    ide_core::settings::ResumeInterruptedPolicy::Restart => {
                        matches!(intr.reason, InterruptionReason::Restart | InterruptionReason::BackendUpgrade)
                    }
                    ide_core::settings::ResumeInterruptedPolicy::Window => within_window,
                }
            };
            let local_conflict = isolation == Isolation::Local
                && (active_local_cwds.contains(&cwd) || interrupted_local_counts.get(&cwd).copied().unwrap_or(0) > 1);
            let approval_drifted = intr.approval_mode != current_fp;
            let eligible = first_reconcile
                && policy_allows
                && intr.reason != InterruptionReason::CursorCapacity
                && safe_session
                && !intr.was_waiting_for_input
                && !approval_drifted
                && !local_conflict
                && auto_resumed.len() < MAX_CONCURRENT_AUTO_RESUMES
                && handle.record_auto_resume_attempt(now);

            if eligible && self.resume(&handle.id).is_ok() {
                if isolation == Isolation::Local {
                    active_local_cwds.insert(cwd);
                }
                auto_resumed.push(handle.id.clone());
            } else {
                if first_reconcile && intr.auto_resume_once {
                    let cleared = {
                        let mut s = handle.state.lock();
                        if let Some(cur) = s.task.interrupted.as_deref_mut()
                            && cur.auto_resume_once
                        {
                            cur.auto_resume_once = false;
                            true
                        } else {
                            false
                        }
                    };
                    if cleared {
                        handle.persist();
                        handle.emit_task();
                    }
                }
                remaining.push(handle.id.clone());
            }
        }

        AgentRecoveryReport {
            instance_id: self.shared.instance_id.clone(),
            first_reconcile,
            auto_resumed,
            interrupted: remaining,
        }
    }

    pub async fn context_usage(&self, id: &str) -> IdeResult<AgentContextUsage> {
        let task = self.task(id)?;
        let live = task.live.lock().clone().ok_or_else(|| IdeError::unavailable("the agent session is offline"))?;
        if !live.capabilities.context_usage {
            return Err(IdeError::unavailable("this agent does not report context details"));
        }
        live.peer
            .request("_thoughtworks/context_usage", json!({ "sessionId": live.session }), None)
            .await
            .map_err(|error| IdeError::internal(task.describe(error)))
    }

    /// Stops background task `background` of task `id`.
    pub async fn stop_background(&self, id: &str, background: &str) -> IdeResult<()> {
        let task = self.task(id)?;
        let live = task.live.lock().clone().ok_or_else(|| IdeError::invalid("the agent is not running"))?;
        if !live.capabilities.background_tasks {
            return Err(IdeError::invalid("this agent can't stop a background task"));
        }
        let _: Value = live
            .peer
            .request("_thoughtworks/stop_task", json!({ "sessionId": live.session, "taskId": background }), None)
            .await
            .map_err(|error| IdeError::internal(task.describe(error)))?;
        Ok(())
    }

    /// Answers permission request `permission` with option `option` (`None` cancels it).
    pub fn respond(&self, id: &str, permission: u32, option: Option<String>) -> IdeResult<()> {
        let task = self.task(id)?;
        let pending = task.permissions.lock().remove(&permission);
        match pending {
            Some(request) => {
                let _ = request.reply.send(option);
                Ok(())
            }
            None => Err(IdeError::not_found("the request was already answered")),
        }
    }

    /// Replies to a non-blocking question without interrupting the agent's current turn.
    pub async fn answer_question(&self, id: &str, question: &str, answer: Option<String>) -> IdeResult<()> {
        let task = self.task(id)?;
        let _answering = task.answering_questions.lock().await;
        let questions = {
            let s = task.state.lock();
            s.history
                .conversation
                .main
                .entries
                .iter()
                .find_map(|entry| match entry {
                    AgentEntry::Question { id, questions, chosen: None, .. } if id == question => {
                        Some(questions.clone())
                    }
                    _ => None,
                })
                .ok_or_else(|| IdeError::not_found("the question was already answered"))?
        };
        let chosen = match answer {
            None => "Skipped".to_owned(),
            Some(answer) => {
                let (text, record) = async_questions::reply(&questions, &answer)?;
                let prompt = AgentPrompt { text, ..Default::default() };
                if let Err(prompt) = task.steer(prompt).await {
                    if task.state.lock().busy {
                        return Err(IdeError::unavailable("the reply could not join the running turn; try again"));
                    }
                    self.prompt(id, prompt, false).await?;
                }
                record
            }
        };
        let changed = {
            let mut s = task.state.lock();
            s.history.conversation.main.entries.iter_mut().enumerate().find_map(|(index, entry)| match entry {
                AgentEntry::Question { id, chosen: current, .. } if id == question => {
                    *current = Some(chosen.clone());
                    Some((None, index))
                }
                _ => None,
            })
        };
        task.mark_dirty(changed);
        task.persist();
        Ok(())
    }

    /// Stops the agent and moves the task to Archived; its worktree stays.
    /// Purges the task's vectorized context storage, drops its rollback snapshots on disk, and
    /// evicts its in-memory history immediately.
    pub fn archive(&self, id: &str) -> IdeResult<()> {
        let task = self.task(id)?;
        task.kill();
        let saved = {
            let mut s = task.state.lock();
            // Not kept while archived; see `AgentManager::new`.
            s.task.commands = Vec::new();
            let saved = s.saved.take();
            if s.history.is_loaded() {
                s.history.turns.clear();
            }
            saved
        };
        task.set_status(AgentStatus::Archived, None);
        self.shared.delete_task_context(id);
        let _ = self.shared.sessions.clear_task_snapshots(id);
        task.state.lock().history.evict(self.shared.sessions.clone(), id.to_owned());
        self.remove_task_snapshots(id, saved.as_deref());
        let store_dir = self.shared.paths.store_dir.clone();
        let sessions = self.shared.sessions.clone();
        self.shared.runtime.spawn_blocking(move || {
            let db_refs = sessions.referenced_blob_hashes().ok();
            let _ = worktree::gc_unused_blobs(&store_dir, db_refs.as_ref());
        });
        Ok(())
    }

    /// Returns an archived task to the active list without starting the agent.
    pub fn unarchive(&self, id: &str) -> IdeResult<()> {
        let task = self.task(id)?;
        {
            let mut s = task.state.lock();
            if s.task.status != AgentStatus::Archived {
                return Ok(());
            }
            if s.busy {
                return Err(IdeError::invalid("the task is still stopping"));
            }
            s.task.status = AgentStatus::Ready;
            s.task.error = None;
            s.task.updated_ms = now_ms();
        }
        task.persist();
        task.emit_task();
        if let Some(repo) = self.shared.agent_context.read().clone() {
            let project_root = self.shared.paths.project_root.clone();
            let sessions_repo = self.shared.sessions.clone();
            let task = task.clone();
            self.shared.runtime.spawn_blocking(move || {
                let s = task.state.lock();
                let was_loaded = s.history.is_loaded();
                let ctx = crate::context_store::extract_session_context(&project_root, &s);
                let task_id = s.task.id.clone();
                drop(s);
                if !was_loaded {
                    task.state.lock().history.evict(sessions_repo, task_id);
                }
                if let Some(ctx) = ctx {
                    let _ = repo.upsert_session(&ctx);
                }
            });
        }
        Ok(())
    }

    /// Renames the task. A blank title clears the custom name: the title from before
    /// the user named it comes back, and the agent's own later titles apply again.
    pub fn rename(&self, id: &str, title: &str) -> IdeResult<()> {
        let title = title.trim();
        let task = self.task(id)?;
        if title.is_empty() {
            let changed = {
                let mut s = task.state.lock();
                if !s.title_renamed {
                    false
                } else if let Some(restored) = automatic_title(&s) {
                    let changed = s.task.title != restored || s.title_renamed;
                    s.task.title = restored;
                    s.title_renamed = false;
                    s.auto_title = None;
                    changed
                } else {
                    false
                }
            };
            if changed {
                task.persist();
                task.emit_task();
            }
            return Ok(());
        }
        let title: String = title.chars().take(200).collect();
        {
            let mut s = task.state.lock();
            if s.task.title == title && s.title_renamed {
                return Ok(());
            }
            // The title on screen is the automatic one until the user names the task.
            if !s.title_renamed {
                s.auto_title = Some(s.task.title.clone());
            }
            s.task.title = title;
            s.title_renamed = true;
            s.task.updated_ms = now_ms();
        }
        task.persist();
        task.emit_task();
        if let Some(repo) = self.shared.agent_context.read().clone() {
            let project_root = self.shared.paths.project_root.clone();
            let sessions_repo = self.shared.sessions.clone();
            let task = task.clone();
            self.shared.runtime.spawn_blocking(move || {
                let s = task.state.lock();
                let was_loaded = s.history.is_loaded();
                let ctx = crate::context_store::extract_session_context(&project_root, &s);
                let task_id = s.task.id.clone();
                drop(s);
                if !was_loaded {
                    task.state.lock().history.evict(sessions_repo, task_id);
                }
                if let Some(ctx) = ctx {
                    let _ = repo.upsert_session(&ctx);
                }
            });
        }
        Ok(())
    }

    /// Rebinds a local agent task to a different workspace directory.
    /// Disconnects any idle live process so the next prompt runs in the new workspace.
    pub fn set_workspace(&self, id: &str, workspace: PathBuf) -> IdeResult<()> {
        if !workspace.is_dir() {
            return Err(IdeError::invalid(format!("workspace directory does not exist: {}", workspace.display())));
        }
        let workspace = dunce::canonicalize(&workspace).unwrap_or(workspace);
        let task = self.task(id)?;
        let old_live = {
            let mut s = task.state.lock();
            if matches!(s.task.status, AgentStatus::Running | AgentStatus::Starting) {
                return Err(IdeError::unavailable("stop the agent before changing its workspace"));
            }
            if s.task.isolation == Isolation::Worktree {
                return Err(IdeError::invalid("cannot change workspace for an isolated worktree task"));
            }
            if s.task.cwd.0 == workspace && s.task.project_root.as_ref().is_some_and(|p| p.0 == workspace) {
                return Ok(());
            }
            s.task.cwd = IpcPath(workspace.clone());
            s.task.project_root = Some(IpcPath(workspace));
            s.session_id = None;
            s.task.updated_ms = now_ms();
            task.live.lock().take()
        };
        drop(old_live);
        task.persist();
        task.emit_task();
        if let Some(repo) = self.shared.agent_context.read().clone() {
            let project_root = self.shared.paths.project_root.clone();
            let sessions_repo = self.shared.sessions.clone();
            let task = task.clone();
            self.shared.runtime.spawn_blocking(move || {
                let s = task.state.lock();
                let was_loaded = s.history.is_loaded();
                let ctx = crate::context_store::extract_session_context(&project_root, &s);
                let task_id = s.task.id.clone();
                drop(s);
                if !was_loaded {
                    task.state.lock().history.evict(sessions_repo, task_id);
                }
                if let Some(ctx) = ctx {
                    let _ = repo.upsert_session(&ctx);
                }
            });
        }
        Ok(())
    }

    /// Renames every attempt and judge in comparison batch `batch_id`.
    ///
    /// A blank title restores the batch's original automatic title while keeping `title_renamed`
    /// set (matching [`Self::create_batch`], unlike single-task [`Self::rename`]) so individual
    /// providers' later `session_info_update` titles do not drift batch members apart.
    pub fn rename_batch(&self, batch_id: &str, title: &str) -> IdeResult<()> {
        let title = title.trim();
        let (attempts, judges) = {
            let map = self.tasks.read();
            let mut attempts = Vec::new();
            let mut judges = Vec::new();
            for task in map.values() {
                let role =
                    task.state.lock().task.batch.as_ref().filter(|b| b.id == batch_id).map(|b| (b.role, b.index));
                match role {
                    Some((AgentBatchRole::Attempt, idx)) => attempts.push((idx, task.clone())),
                    Some((AgentBatchRole::Judge, _)) => judges.push(task.clone()),
                    None => {}
                }
            }
            attempts.sort_by_key(|(idx, _)| *idx);
            (attempts, judges)
        };
        if attempts.is_empty() && judges.is_empty() {
            return Err(IdeError::not_found(format!("no comparison batch {batch_id}")));
        }

        if title.is_empty() {
            let restored = attempts.iter().find_map(|(_, task)| automatic_title(&task.state.lock())).or_else(|| {
                judges.iter().find_map(|task| {
                    let s = task.state.lock();
                    s.auto_title
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(|t| t.strip_prefix("Judge: ").unwrap_or(t).to_owned())
                })
            });
            let Some(restored) = restored else {
                return Ok(());
            };
            for (_, task) in attempts {
                let changed = {
                    let mut s = task.state.lock();
                    let changed = s.task.title != restored || s.auto_title.is_some() || !s.title_renamed;
                    if changed {
                        s.task.title = restored.clone();
                        s.title_renamed = true;
                        s.auto_title = None;
                    }
                    changed
                };
                if changed {
                    task.persist();
                    task.emit_task();
                }
            }
            let judge_title = format!("Judge: {restored}");
            for task in judges {
                let changed = {
                    let mut s = task.state.lock();
                    let changed = s.task.title != judge_title || s.auto_title.is_some() || !s.title_renamed;
                    if changed {
                        s.task.title = judge_title.clone();
                        s.title_renamed = true;
                        s.auto_title = None;
                    }
                    changed
                };
                if changed {
                    task.persist();
                    task.emit_task();
                }
            }
            return Ok(());
        }

        let title: String = title.chars().take(200).collect();
        for (_, task) in attempts {
            let changed = {
                let mut s = task.state.lock();
                if s.task.title == title && s.title_renamed {
                    false
                } else {
                    if s.auto_title.is_none() {
                        s.auto_title = Some(automatic_title(&s).unwrap_or_else(|| s.task.title.clone()));
                    }
                    s.task.title = title.clone();
                    s.title_renamed = true;
                    true
                }
            };
            if changed {
                task.persist();
                task.emit_task();
            }
        }
        let judge_title = format!("Judge: {title}");
        for task in judges {
            let changed = {
                let mut s = task.state.lock();
                if s.task.title == judge_title && s.title_renamed {
                    false
                } else {
                    if s.auto_title.is_none() {
                        let base = s.task.title.strip_prefix("Judge: ").unwrap_or(&s.task.title);
                        s.auto_title = Some(base.to_owned());
                    }
                    s.task.title = judge_title.clone();
                    s.title_renamed = true;
                    true
                }
            };
            if changed {
                task.persist();
                task.emit_task();
            }
        }
        Ok(())
    }

    /// Returns `true` if task `id` is tracked by this `AgentManager`.
    pub fn has_task(&self, id: &str) -> bool {
        self.tasks.read().contains_key(id)
    }

    /// Listed agent provider IDs configured on this host (no subprocess probing).
    pub fn known_provider_ids(&self) -> Vec<String> {
        self.shared.providers.read().iter().filter(|p| !provider::is_unlisted(p)).map(|p| p.id.clone()).collect()
    }

    /// Returns `true` if `id` matches a built-in or custom agent provider (reloading custom agent
    /// definitions on miss so newly added custom agents are recognized).
    pub fn has_provider(&self, id: &str) -> bool {
        if self.shared.providers.read().iter().any(|p| p.id == id) {
            return true;
        }
        self.reload_providers();
        self.shared.providers.read().iter().any(|p| p.id == id)
    }

    /// Resolves a live per-session MCP capability nonce in memory without touching disk.
    /// Returns `None` if the nonce is unknown, spoofed, or its owning [`Live`] session has closed.
    pub fn resolve_mcp_session_nonce(&self, nonce: &str) -> Option<McpCallerSession> {
        let task_id = {
            let nonces = self.shared.mcp_session_nonces.lock();
            let owner = nonces.get(nonce)?;
            if owner.peer.is_closed() {
                return None;
            }
            owner.task_id.clone()
        };
        let task = self.tasks.read().get(&task_id).cloned()?;
        let live = task.live.lock();
        let ready = live
            .as_ref()
            .is_some_and(|l| !l.peer.is_closed() && l.mcp_nonce.as_ref().is_some_and(|guard| guard.nonce == nonce));
        let s = task.state.lock();
        let is_automation_session = s.task.automation.is_some();
        let in_scheduled_turn = s.active_scheduled_turn.is_some();
        let active_automation_id =
            if ready { s.active_scheduled_turn.as_ref().and_then(|m| m.automation_id.clone()) } else { None };
        Some(McpCallerSession {
            task_id: Some(task_id),
            is_automation_session,
            in_scheduled_turn,
            active_automation_id,
        })
    }

    /// Returns `true` if task `id` has an active in-memory turn, live session peer, or pending
    /// permission channel in THIS `AgentManager` process (as opposed to a mirrored external task).
    pub fn has_live_session_or_permission(&self, id: &str) -> bool {
        let Some(task) = self.tasks.read().get(id).cloned() else {
            return false;
        };
        if !task.permissions.lock().is_empty() {
            return true;
        }
        if task.live.lock().as_ref().is_some_and(|l| !l.peer.is_closed()) {
            return true;
        }
        task.state.lock().busy
    }

    /// Mirrors a live task snapshot received from an external worker process into this manager
    /// without persisting over the worker's own task record.
    pub fn sync_external_task(&self, snap: AgentTask) {
        self.shared.externally_live_tasks.lock().insert(snap.id.clone());
        if let Some(existing) = self.tasks.read().get(&snap.id).cloned() {
            existing.state.lock().task = snap;
            existing.emit_task();
            return;
        }
        if let Ok(Some(row)) = self.shared.sessions.load_task(&snap.id)
            && let Ok(doc) = row.into_document()
            && let Ok(mut f) = serde_json::from_value::<TaskFile>(upgrade(doc))
        {
            f.task = snap;
            let has_entries = !f.entries.is_empty();
            let restored = Task::restore_lazy(f, has_entries, self.shared.clone());
            let emit = restored.clone();
            self.tasks.write().insert(restored.id.clone(), restored);
            emit.emit_task();
        }
    }

    /// Reloads task `id`'s persisted `TaskFile` from storage after an external worker run finishes
    /// so subsequent interactive turns in this process see the latest `session_id` and history.
    pub fn reload_task_from_disk(&self, id: &str) {
        self.shared.externally_live_tasks.lock().remove(id);
        if self.has_live_session_or_permission(id) {
            return;
        }
        let Ok(Some(row)) = self.shared.sessions.load_task(id) else { return };
        let Ok(doc) = row.into_document() else { return };
        let Ok(f) = serde_json::from_value::<TaskFile>(upgrade(doc)) else { return };
        let has_entries = !f.entries.is_empty();
        let restored = Task::restore_lazy(f, has_entries, self.shared.clone());
        let emit = restored.clone();
        self.tasks.write().insert(id.to_owned(), restored);
        emit.emit_task();
    }

    /// Re-applies the automation approval policy (`mode`, or interactive ceiling when `None` for
    /// `/loop` / `Send Later`) to an existing session before sending a scheduled turn, failing if
    /// a live session rejects or fails to confirm the required approval ceiling.
    pub async fn enforce_scheduled_turn_permissions(
        &self,
        id: &str,
        mode: Option<automation::AutomationPermissionMode>,
        extra_choices: &[AgentConfigChoice],
    ) -> IdeResult<()> {
        let task = self.task(id)?;
        task.enforce_scheduled_permissions_inner(mode, extra_choices).await
    }

    /// Updates the automation provenance recorded on task `id` (e.g. when `SameTask` starts a new scheduled run).
    pub fn set_task_automation(&self, id: &str, meta: Option<automation::AgentTaskAutomation>) -> IdeResult<()> {
        let task = self.task(id)?;
        {
            let mut s = task.state.lock();
            s.task.automation = meta.map(Box::new);
            s.task.updated_ms = now_ms();
        }
        task.persist();
        task.emit_task();
        Ok(())
    }

    /// Removes an idle automation worktree task's temporary Git worktree directory while
    /// preserving the task and its conversation history.
    pub async fn clean_task_worktree(&self, id: &str, require_clean: bool) -> IdeResult<bool> {
        let task = self.task(id)?;
        let (isolation, busy, cwd, root, base_commit) = {
            let s = task.state.lock();
            (
                s.task.isolation,
                s.busy
                    || matches!(s.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput),
                s.task.cwd.0.clone(),
                s.task.project_root.clone().map(|p| p.0).unwrap_or_else(|| self.shared.paths.project_root.clone()),
                s.task.base_commit.clone(),
            )
        };
        if isolation != Isolation::Worktree || busy || !cwd.exists() {
            return Ok(false);
        }
        let target_root = worktree::shared_worktree_root(&self.shared.paths.worktrees_dir, &cwd);
        let shared = self.tasks.read().values().any(|t| {
            t.id != id
                && worktree::shared_worktree_root(&self.shared.paths.worktrees_dir, &t.state.lock().task.cwd.0)
                    == target_root
        });
        if shared {
            return Ok(false);
        }
        let live = task.kill();
        if let Some(peer) = live {
            let _ = tokio::time::timeout(EXIT_WAIT, peer.exited()).await;
        }
        let worktrees = self.shared.paths.worktrees_dir.clone();
        let root_clone = root.clone();
        let cwd_clone = cwd.clone();
        let task_id = id.to_owned();
        let removed = vcs(&self.shared, move || {
            worktree::remove_owned_automation_worktree(
                &root_clone,
                &worktrees,
                &cwd_clone,
                &task_id,
                base_commit.as_deref(),
                require_clean,
            )
        })
        .await?;
        if !removed {
            return Ok(false);
        }
        {
            let mut s = task.state.lock();
            s.task.isolation = Isolation::Local;
            s.task.cwd = IpcPath(root);
        }
        task.persist();
        task.emit_task();
        Ok(true)
    }

    /// Checks out (or creates and checks out) a Git branch in an idle task's working directory.
    /// Rejects archived tasks, untrusted local repos, or checkouts where this task or any sibling
    /// sharing the same worktree/repo is busy. Holds `BusyGuard` across the checkout to prevent
    /// concurrent turns/checkouts, and updates `task.branch` (plus `base`/`base_commit` when
    /// switching to an existing branch) for all worktree tasks sharing the checkout.
    pub async fn checkout_branch(&self, id: &str, branch: &str, create: bool) -> IdeResult<ide_vcs::CheckoutOutcome> {
        if !git_enabled(&self.shared) {
            return Err(IdeError::invalid("Git is disabled for this project"));
        }
        let task = self.task(id)?;
        let (isolation, raw_cwd) = {
            let s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("cannot switch branches on an archived task"));
            }
            if s.busy || matches!(s.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput)
            {
                return Err(IdeError::invalid("stop the current turn before switching branches"));
            }
            (s.task.isolation, s.task.cwd.0.clone())
        };
        let cwd = if isolation == Isolation::Worktree {
            task.verify_worktree_cwd_confined()?
        } else {
            if let Some(repo) = Repo::discover(&raw_cwd)? {
                let canon_repo = dunce::canonicalize(repo.root())?;
                if let Some(check) = self.shared.repo_trust.read().clone()
                    && !check(&canon_repo)
                {
                    return Err(IdeError::invalid(format!(
                        "Git repository {} is not trusted: trust the repository root before switching branches",
                        canon_repo.display()
                    )));
                }
            }
            raw_cwd
        };
        let local_repo_key = if isolation == Isolation::Local {
            Repo::discover(&cwd)?.and_then(|r| dunce::canonicalize(r.root()).ok()).map(worktree::normalize_path_key)
        } else {
            None
        };
        let wt_root_key = if isolation == Isolation::Worktree {
            Some(worktree::shared_worktree_root(&self.shared.paths.worktrees_dir, &cwd))
        } else {
            None
        };
        // Collect all tasks sharing this checkout in deterministic ID order and acquire
        // BusyGuard on every one so concurrent turns, rollbacks, or checkouts cannot race.
        let (group, guards) = {
            let tasks = self.tasks.read();
            let mut ordered: Vec<&Arc<Task>> = tasks.values().collect();
            ordered.sort_by(|a, b| a.id.cmp(&b.id));
            let mut group = Vec::new();
            let mut guards = Vec::new();
            for other in ordered {
                let matches = if other.id == id {
                    true
                } else {
                    let (other_iso, other_cwd) = {
                        let s = other.state.lock();
                        (s.task.isolation, s.task.cwd.0.clone())
                    };
                    if let Some(ref target_wt) = wt_root_key {
                        worktree::shared_worktree_root(&self.shared.paths.worktrees_dir, &other_cwd) == *target_wt
                    } else if other_iso == Isolation::Local
                        && let Some(ref target_repo) = local_repo_key
                    {
                        Repo::discover(&other_cwd)
                            .ok()
                            .flatten()
                            .and_then(|r| dunce::canonicalize(r.root()).ok())
                            .map(worktree::normalize_path_key)
                            .as_ref()
                            == Some(target_repo)
                    } else {
                        false
                    }
                };
                if !matches {
                    continue;
                }
                let mut s = other.state.lock();
                if other.id == id && s.task.status == AgentStatus::Archived {
                    return Err(IdeError::invalid("cannot switch branches on an archived task"));
                }
                if s.busy
                    || matches!(s.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput)
                {
                    return Err(IdeError::invalid(if other.id == id {
                        "stop the current turn before switching branches"
                    } else {
                        "another task sharing this checkout is currently running"
                    }));
                }
                s.busy = true;
                guards.push(BusyGuard(other.clone()));
                group.push(other.clone());
            }
            (group, guards)
        };
        let branch = branch.to_owned();
        let (current, head_commit, outcome) =
            vcs(&self.shared, move || worktree::checkout_branch(&cwd, &branch, create)).await?;
        let switched = matches!(
            outcome,
            ide_vcs::CheckoutOutcome::Done
                | ide_vcs::CheckoutOutcome::Conflicts { .. }
                | ide_vcs::CheckoutOutcome::RestoreFailed { .. }
        );
        let mut updated = Vec::new();
        if switched && isolation == Isolation::Worktree {
            for member in &group {
                let mut s = member.state.lock();
                if s.task.isolation != Isolation::Worktree {
                    continue;
                }
                s.task.branch = Some(current.clone());
                if !create {
                    s.task.base = Some(current.clone());
                    if let Some(ref commit) = head_commit {
                        s.task.base_commit = Some(commit.clone());
                    }
                }
                updated.push(member.clone());
            }
        }
        drop(guards);
        for member in updated {
            member.persist();
            member.emit_task();
        }
        Ok(outcome)
    }

    /// Forgets the task; with `remove_worktree` also deletes its worktree (the branch stays).
    /// `delete_session`: also moves what the agent's own CLI keeps of the session (Claude Code,
    /// Codex and Copilot transcripts) to the trash, unless another task holds the same session.
    pub async fn delete(&self, id: &str, remove_worktree: bool, delete_session: bool) -> IdeResult<()> {
        if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return Err(IdeError::invalid("invalid agent task id"));
        }
        // A store file `restore` skipped (unreadable, or written by a newer build) leaves its id in
        // the views with no task behind it. Deleting it is the only way out, so it succeeds and drops
        // the record: nothing is left to kill or to unwatch, and there is no worktree to remove.
        let existing = self.tasks.read().get(id).cloned();
        let Some(task) = existing else {
            let _ = self.shared.sessions.delete(id);
            self.shared.delete_task_context(id);
            self.forget(id);
            return Ok(());
        };
        let live = task.kill();
        let (isolation, cwd, root, hidden, provider, session, deleted_batch_id) = {
            let s = task.state.lock();
            (
                s.task.isolation,
                s.task.cwd.0.clone(),
                s.task.project_root.clone().map(|p| p.0).unwrap_or_else(|| self.shared.paths.project_root.clone()),
                s.hidden,
                s.task.provider.clone(),
                s.session_id.clone(),
                s.task.batch.as_deref().filter(|b| b.role == AgentBatchRole::Attempt).map(|b| b.id.clone()),
            )
        };
        // A copy of the task (a fork) or a task reusing the worktree (even from a subdir) may
        // work in the same physical worktree checkout root.
        let target_root = worktree::shared_worktree_root(&self.shared.paths.worktrees_dir, &cwd);
        let shared = self.tasks.read().values().any(|t| {
            t.id != id
                && worktree::shared_worktree_root(&self.shared.paths.worktrees_dir, &t.state.lock().task.cwd.0)
                    == target_root
        });
        {
            let mut deleted = task.deleted.lock();
            if !hidden {
                self.shared.sessions.delete(id).map_err(|e| IdeError::internal(e.to_string()))?;
                self.shared.delete_task_context(id);
            }
            *deleted = true;
        }
        self.tasks.write().remove(id);
        let snapshot = task.state.lock().task.clone();
        self.forget_swarm_of(&snapshot);
        let remove_remote = snapshot.remote.as_deref().cloned().filter(|remote| {
            (remove_worktree || isolation == Isolation::Local)
                && !self.tasks.read().values().any(|t| {
                    t.state
                        .lock()
                        .task
                        .remote
                        .as_deref()
                        .is_some_and(|other| other.machine == remote.machine && other.cwd == remote.cwd)
                })
        });
        if let Some(ref bid) = deleted_batch_id {
            let epoch = self.shared.shutdown_epoch();
            let survivor = self
                .tasks
                .read()
                .values()
                .find(|t| {
                    t.state
                        .lock()
                        .task
                        .batch
                        .as_deref()
                        .is_some_and(|b| b.id == *bid && b.role == AgentBatchRole::Attempt)
                })
                .cloned();
            if let Some(survivor) = survivor {
                survivor.maybe_spawn_auto_judge(epoch);
            }
        }
        let saved = task.state.lock().saved.clone();
        self.remove_task_snapshots(id, saved.as_deref());
        self.forget_store_files(id);
        let store_dir = self.shared.paths.store_dir.clone();
        let sessions = self.shared.sessions.clone();
        self.shared.runtime.spawn_blocking(move || {
            let db_refs = sessions.referenced_blob_hashes().ok();
            let _ = worktree::gc_unused_blobs(&store_dir, db_refs.as_ref());
        });
        // The list drops the task now; removing a large worktree's folder can take a while.
        if !hidden {
            self.shared.emit(AgentEvent::Removed { id: id.to_owned() });
        }
        let session = session.filter(|s| delete_session && !self.imported_session_ids().contains(s));
        let remove_worktree = remove_worktree && !shared && isolation == Isolation::Worktree && cwd.exists();
        // On Windows the agent's processes lock the folder (their working directory,
        // open files) until they have exited, and a CLI still running would write its transcript again.
        if (remove_worktree || session.is_some())
            && let Some(peer) = live
        {
            let _ = tokio::time::timeout(EXIT_WAIT, peer.exited()).await;
        }
        if let Some(session) = session {
            let files = self.agent_session_files(&provider, &session, &cwd);
            let trashed = tokio::task::spawn_blocking(move || {
                // To the trash: the CLI's history can be brought back from there.
                let remove = if cfg!(test) { ide_vfs::delete_permanently } else { ide_vfs::delete };
                files.iter().try_for_each(|file| remove(file))
            })
            .await;
            match trashed {
                Ok(result) => result?,
                Err(e) => return Err(IdeError::internal(format!("deleting the agent's session: {e}"))),
            }
        }
        if remove_worktree {
            let worktrees = self.shared.paths.worktrees_dir.clone();
            vcs(&self.shared, move || worktree::remove(&root, &worktrees, &cwd)).await?;
        }
        if let Some(remote) = remove_remote
            && let Some(machines) = self.shared.machines.read().clone()
        {
            self.shared.runtime.spawn(async move {
                if let Err(e) = machines.remove_dir(&remote.machine, &remote.cwd).await {
                    tracing::debug!("removing remote swarm folder on {}: {e}", remote.label);
                }
            });
        }
        Ok(())
    }

    /// Drops what the store keeps for `id` and tells the views: the record, its turn directory and
    /// the skills farm it was given. Only the id is needed, so it also clears a task that
    /// [`Self::delete`] was handed without a task behind it.
    fn forget(&self, id: &str) {
        self.forget_store_files(id);
        // The list drops the task now; removing a large worktree's folder can take a while.
        self.shared.emit(AgentEvent::Removed { id: id.to_owned() });
    }

    fn remove_task_snapshots(&self, id: &str, saved: Option<&str>) {
        if let Ok(store) = dunce::canonicalize(&self.shared.paths.store_dir) {
            let turn = store.join(format!("{id}.turn"));
            if Self::store_contains(&store, &turn) {
                let _ = std::fs::remove_dir_all(turn);
            }
            let applied = store.join(format!("{id}.applied"));
            if Self::store_contains(&store, &applied) {
                let _ = std::fs::remove_dir_all(applied);
            }
            let before_name = saved.map(str::to_owned).unwrap_or_else(|| format!("{id}.before"));
            let shared_saved =
                self.tasks.read().values().any(|t| t.id != id && t.state.lock().saved.as_deref() == Some(&before_name));
            if !shared_saved {
                let before = store.join(&before_name);
                if Self::store_contains(&store, &before) {
                    let _ = std::fs::remove_dir_all(before);
                }
            }
        }
    }

    fn forget_store_files(&self, id: &str) {
        if let Ok(store) = dunce::canonicalize(&self.shared.paths.store_dir) {
            let record = store.join(format!("{id}.json"));
            if Self::store_contains(&store, &record) {
                let _ = std::fs::remove_file(record);
            }
            let before_name = format!("{id}.before");
            let shared_saved =
                self.tasks.read().values().any(|t| t.id != id && t.state.lock().saved.as_deref() == Some(&before_name));
            if !shared_saved {
                let before = store.join(&before_name);
                if Self::store_contains(&store, &before) {
                    let _ = std::fs::remove_dir_all(before);
                }
            }
            let turn = store.join(format!("{id}.turn"));
            if Self::store_contains(&store, &turn) {
                let _ = std::fs::remove_dir_all(turn);
            }
            let applied = store.join(format!("{id}.applied"));
            if Self::store_contains(&store, &applied) {
                let _ = std::fs::remove_dir_all(applied);
            }
            if Self::store_contains(&store, &skills::farm_dir(&store, id)) {
                skills::remove_farm(&store, id);
            }
        }
    }

    /// Reclaims orphaned `.before`, `.turn`, and `.applied` snapshot directories on startup
    /// (for deleted, crashed-ephemeral, or already-archived tasks) and compacts unused CAS blobs.
    /// Preserves directories paired with an unreadable legacy `<id>.json` file awaiting repair.
    fn sweep_orphan_store_dirs(&self) {
        let Ok(store) = dunce::canonicalize(&self.shared.paths.store_dir) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&store) else {
            return;
        };
        let mut active_ids = HashSet::new();
        let mut active_saved = HashSet::new();
        let mut archived_ids = Vec::new();
        for (id, task) in self.tasks.read().iter() {
            let s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                archived_ids.push(id.clone());
                continue;
            }
            active_ids.insert(id.clone());
            if let Some(saved) = &s.saved {
                active_saved.insert(saved.clone());
            }
        }
        for id in archived_ids {
            let _ = self.shared.sessions.clear_task_snapshots(&id);
        }
        let mut legacy_json_ids = HashSet::new();
        let mut dir_entries = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if let Some(id) = name.strip_suffix(".json")
                && is_task_id(id)
                && path.is_file()
            {
                legacy_json_ids.insert(id.to_owned());
            } else if path.is_dir() {
                dir_entries.push((name, path));
            }
        }
        let mut removed_dirs = 0usize;
        for (name, path) in dir_entries {
            if !Self::store_contains(&store, &path) {
                continue;
            }
            let remove = if let Some(id) = name.strip_suffix(".before")
                && is_task_id(id)
            {
                !active_saved.contains(&name) && !legacy_json_ids.contains(id)
            } else if let Some(id) = name.strip_suffix(".turn").or_else(|| name.strip_suffix(".applied"))
                && is_task_id(id)
            {
                !active_ids.contains(id) && !legacy_json_ids.contains(id)
            } else {
                false
            };
            if remove && std::fs::remove_dir_all(&path).is_ok() {
                removed_dirs += 1;
            }
        }
        let db_refs = self.shared.sessions.referenced_blob_hashes().ok();
        let removed_blobs = worktree::gc_unused_blobs(&store, db_refs.as_ref());
        if removed_dirs > 0 || removed_blobs > 0 {
            tracing::info!(
                removed_dirs,
                removed_blobs,
                store = %store.display(),
                "cleaned orphaned agent snapshot directories and blobs on startup"
            );
        }
    }

    fn store_contains(store: &Path, path: &Path) -> bool {
        dunce::canonicalize(path).is_ok_and(|resolved| resolved != store && resolved.starts_with(store))
    }

    /// Stops all live agent processes in this project without persisting them (used immediately
    /// before resetting `thoughtworks.duckdb` so in-flight turns cannot rewrite cleared rows).
    pub fn stop_all_live(&self) {
        let tasks: Vec<Arc<Task>> = self.tasks.read().values().cloned().collect();
        for task in tasks {
            *task.deleted.lock() = true;
            let _ = task.kill();
        }
        self.shared.context_sync_pending.lock().clear();
    }

    /// Clears every in-memory session and disk scratch folder for this project after
    /// `thoughtworks.duckdb` has been reset, emitting `AgentEvent::Removed` for each task.
    pub fn clear_all_in_memory(&self) -> usize {
        self.shared.context_sync_pending.lock().clear();
        let drained: Vec<(String, Arc<Task>)> = self.tasks.write().drain().collect();
        let count = drained.len();
        for (id, task) in drained {
            *task.deleted.lock() = true;
            let _ = task.kill();
            let _ = std::fs::remove_dir_all(task.turn_dir());
            let _ = std::fs::remove_dir_all(self.shared.paths.store_dir.join(format!("{id}.applied")));
            skills::remove_farm(&self.shared.paths.store_dir, &id);
            let saved = task.state.lock().saved.clone();
            if let Some(saved) = saved {
                let _ = std::fs::remove_dir_all(self.shared.paths.store_dir.join(saved));
            }
            self.shared.emit(AgentEvent::Removed { id });
        }
        let _ = worktree::gc_unused_blobs(&self.shared.paths.store_dir, None);
        count
    }

    /// Removes archived tasks from memory after their rows were purged directly from DuckDB
    /// (e.g. via Store Inspector's archived-session cleanup).
    pub fn drop_archived_in_memory(&self) -> usize {
        let archived: Vec<(String, Arc<Task>)> = {
            let mut map = self.tasks.write();
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, t)| t.state.lock().task.status == AgentStatus::Archived)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id).map(|t| (id, t))).collect()
        };
        let count = archived.len();
        for (id, task) in archived {
            *task.deleted.lock() = true;
            let _ = task.kill();
            let saved = task.state.lock().saved.clone();
            self.remove_task_snapshots(&id, saved.as_deref());
            skills::remove_farm(&self.shared.paths.store_dir, &id);
            self.shared.emit(AgentEvent::Removed { id });
        }
        if count > 0 {
            let _ = worktree::gc_unused_blobs(&self.shared.paths.store_dir, None);
        }
        count
    }

    /// Independently clears all sessions (active and archived) and vectorized context belonging
    /// to `provider` in this project, keeping git branches and workspace files intact.
    pub fn clear_provider(&self, provider: &str) -> IdeResult<usize> {
        let provider = provider.trim();
        if provider.is_empty() {
            return Err(IdeError::invalid("provider id must not be empty"));
        }
        let matching: Vec<Arc<Task>> = self
            .tasks
            .read()
            .values()
            .filter(|t| t.state.lock().task.provider.eq_ignore_ascii_case(provider))
            .cloned()
            .collect();
        let mut removed = 0usize;
        for task in matching {
            let id = task.id.clone();
            let _ = task.kill();
            {
                let mut deleted = task.deleted.lock();
                self.shared.sessions.delete(&id).map_err(|e| IdeError::internal(e.to_string()))?;
                *deleted = true;
                self.shared.delete_task_context(&id);
            }
            self.tasks.write().remove(&id);
            let saved = task.state.lock().saved.clone();
            self.remove_task_snapshots(&id, saved.as_deref());
            skills::remove_farm(&self.shared.paths.store_dir, &id);
            self.shared.emit(AgentEvent::Removed { id });
            removed += 1;
        }
        if removed > 0 {
            let _ = worktree::gc_unused_blobs(&self.shared.paths.store_dir, None);
        }
        Ok(removed)
    }

    /// Files the task changed since it started.
    pub async fn changes(&self, id: &str) -> IdeResult<Vec<AgentChange>> {
        self.shared
            .change_flights
            .read(id, async {
                let task = self.task(id)?;
                let at = task.base();
                let (before, saved, touched) = task.attribution();
                read_changes(&self.shared, move || {
                    let listed = at.changes(&before, touched.as_deref())?;
                    worktree::adjust_for_before(&at, listed, &before, saved.as_deref())
                })
                .await
            })
            .await
    }

    /// The task's uncommitted changes and, for a worktree task, the commits made since it
    /// started (newest first). Both are read against the same `HEAD`.
    pub async fn grouped_changes(&self, id: &str) -> IdeResult<AgentChanges> {
        self.shared
            .grouped_flights
            .read(id, async {
                let task = self.task(id)?;
                let at = task.base();
                let (before, saved, touched) = task.attribution();
                read_changes(&self.shared, move || {
                    let mut grouped = at.grouped_changes(&before)?;
                    grouped.uncommitted = worktree::made_by_task(grouped.uncommitted, touched.as_deref());
                    grouped.uncommitted =
                        worktree::adjust_for_before(&at, grouped.uncommitted, &before, saved.as_deref())?;
                    Ok(grouped)
                })
                .await
            })
            .await
    }

    /// The files the task's last turn changed, against the checkout as it started (while a
    /// turn runs: that turn's so far). None before the task's first turn.
    pub async fn turn_changes(&self, id: &str) -> IdeResult<Vec<AgentChange>> {
        self.shared
            .turn_flights
            .read(id, async {
                let task = self.task(id)?;
                let (cwd, turn, dir) = task.last_turn();
                let Some(turn) = turn else { return Ok(Vec::new()) };
                let changed = match &turn.changed {
                    Some(changed) => changed.clone(),
                    None => {
                        let (cwd_for_delta, start) = (cwd.clone(), turn.clone());
                        let delta = read_changes(&self.shared, move || {
                            worktree::changed_in_turn_detailed(&cwd_for_delta, &start)
                        })
                        .await?;
                        let turn_started_ms = turn.started_ms.unwrap_or_else(now_ms);
                        task.attribute_local_delta(delta, turn_started_ms).1
                    }
                };
                read_changes(&self.shared, move || worktree::turn_changes(&cwd, &turn, &dir, &changed)).await
            })
            .await
    }

    /// Content of `path` (in the task's directory) as `view` compares it: when the task
    /// started, in `HEAD`, or when the last turn started.
    pub async fn base_text(&self, id: &str, path: PathBuf, view: AgentChangesView) -> IdeResult<Option<String>> {
        let task = self.task(id)?;
        if view == AgentChangesView::LastTurn {
            let (cwd, turn, dir) = task.last_turn();
            let Some(turn) = turn else { return Ok(None) };
            return vcs(&self.shared, move || worktree::turn_text(&cwd, &path, &turn, &dir)).await;
        }
        let at = task.base();
        let (before, saved, _) = task.attribution();
        vcs(&self.shared, move || worktree::base_text_for(&at, &path, view, &before, saved.as_deref())).await
    }

    /// What rolling the task's files back to the start of its turn `turn` writes.
    pub(crate) async fn plan_rewind(
        &self,
        task: &Arc<Task>,
        turn: usize,
        total_turns: usize,
    ) -> IdeResult<Vec<worktree::PutBack>> {
        let (cwd, start, before, saved, touched, dropped_changed) = {
            let s = task.state.lock();
            let start = s.history.turns.get(turn).cloned().flatten();
            if s.task.turn_checkpoint_expired(turn)
                || (turn == 0 && start.is_none() && s.task.baseline_checkpoint_expired())
            {
                return Err(IdeError::unavailable(checkpoint_retention::EXPIRED));
            }
            let dropped = s.history.turns.get(turn..).unwrap_or(&[]);
            let dropped_changed = (dropped.len() == total_turns - turn
                && dropped.iter().all(|t| t.as_ref().is_some_and(|t| t.changed.is_some())))
            .then(|| {
                dropped
                    .iter()
                    .flatten()
                    .filter_map(|t| t.changed.as_ref())
                    .flatten()
                    .cloned()
                    .collect::<BTreeSet<String>>()
            });
            (
                s.task.cwd.0.clone(),
                start,
                s.before.clone(),
                s.saved.as_ref().map(|name| self.shared.paths.store_dir.join(name)),
                s.touched.clone(),
                dropped_changed,
            )
        };
        let Some(start) = start else {
            // The task's own start is the first turn's.
            if turn == 0 {
                let at = task.base();
                return vcs(&self.shared, move || {
                    worktree::plan_restore(&at, &before, saved.as_deref(), touched.as_deref())
                })
                .await;
            }
            return Err(IdeError::invalid(
                "the files weren't recorded as this message was sent: roll them back in the Changes view instead",
            ));
        };
        let dir = task.turn_dir();
        vcs(&self.shared, move || {
            let mut changed = worktree::changed_in_turn(&cwd, &start)?.1;
            // In the project's own checkout, only files the rolled-back turns changed are put back.
            if let Some(touched) = &touched {
                let scope = dropped_changed.as_ref().unwrap_or(touched);
                changed.retain(|rel| scope.contains(rel));
            }
            worktree::rewind(&cwd, &start, &dir, &changed)
        })
        .await
    }

    /// Writes what `plan_rewind` planned on the blocking VCS pool and computes any `before`
    /// restamps off-lock.
    pub(crate) async fn write_rewind(
        &self,
        task: &Arc<Task>,
        planned: Vec<worktree::PutBack>,
    ) -> IdeResult<Vec<(String, worktree::Stamp)>> {
        if planned.is_empty() {
            return Ok(Vec::new());
        }
        let (before, saved) = {
            let s = task.state.lock();
            (s.before.clone(), s.saved.as_ref().map(|name| self.shared.paths.store_dir.join(name)))
        };
        vcs(&self.shared, move || worktree::put_back(planned, &before, saved.as_deref())).await
    }

    /// Drops the records of the turns from `turn` on and applies any restamps to `before`.
    pub(crate) fn finish_rewind(s: &mut TaskState, turn: usize, restamped: Vec<(String, worktree::Stamp)>) {
        s.history.turns.truncate(turn);
        if let Some(expired) = &mut s.task.expired_checkpoints {
            expired.turns = expired.turns.min(turn as u32);
        }
        if !restamped.is_empty() {
            let mut before = (*s.before).clone();
            before.extend(restamped);
            s.before = Arc::new(before);
        }
    }

    pub(crate) async fn prune_turn_copies(&self, id: &str, dir: PathBuf, kept: Vec<Option<Arc<worktree::TurnStart>>>) {
        let sessions = self.shared.sessions.clone();
        let task_id = id.to_owned();
        let _ = vcs(&self.shared, move || {
            worktree::prune_turn_copies(&dir, kept.iter().flatten().map(|t| &**t));
            let refs = worktree::manifest_entries_with_sizes(&dir);
            let _ = sessions.replace_snapshot_refs(&task_id, "turn", &refs, now_ms());
            Ok(())
        })
        .await;
    }

    /// Rollback: puts the task's changed files among `rel_paths` (all with `None`) back as
    /// `view` compares them: as they were when it started, as they are in `HEAD`, or as they
    /// were when its last turn started.
    pub async fn rollback_changes(
        &self,
        id: &str,
        rel_paths: Option<Vec<String>>,
        view: AgentChangesView,
    ) -> IdeResult<()> {
        let task = self.task(id)?;
        if task.state.lock().busy {
            return Err(IdeError::invalid("the agent is working: stop it before rolling back its changes"));
        }
        if view == AgentChangesView::LastTurn {
            return self.rollback_turn(&task, rel_paths).await;
        }
        if task.state.lock().task.baseline_checkpoint_expired() {
            return Err(IdeError::unavailable(checkpoint_retention::EXPIRED));
        }
        let at = task.base();
        let (before, saved, touched) = {
            let s = task.state.lock();
            (s.before.clone(), s.saved.as_ref().map(|name| self.shared.paths.store_dir.join(name)), s.touched.clone())
        };
        let (restamped, restored) = vcs(&self.shared, move || {
            let (changes, rev) = match view {
                AgentChangesView::Group => (at.grouped_changes(&before)?.uncommitted, worktree::head_commit(at.cwd())?),
                AgentChangesView::SinceStart | AgentChangesView::LastTurn => (at.changes(&before, None)?, at.rev()?),
            };
            let changes = worktree::made_by_task(changes, touched.as_deref());
            let sources = match rev.as_deref() {
                Some(rev) => worktree::rename_sources(at.cwd(), rev)?,
                None => Default::default(),
            };
            let mut restamped = Vec::new();
            let mut restored = Vec::new();
            for change in changes.iter().filter(|c| rel_paths.as_ref().is_none_or(|p| p.contains(&c.rel_path))) {
                // A rename goes back to its old path too; the new one is taken away first, so a
                // case-only rename on a case-insensitive disk ends as the old file.
                for change in std::iter::once(change).chain(sources.get(&change.rel_path)) {
                    worktree::restore(at.cwd(), rev.as_deref(), change, &before, saved.as_deref())?;
                    // Back to the user's own edits: not a change of the task any more.
                    if before.contains_key(&change.rel_path) {
                        restamped.push((change.rel_path.clone(), worktree::stamp(&change.path.0)));
                    }
                    restored.push(change.rel_path.clone());
                }
            }
            Ok((restamped, restored))
        })
        .await?;
        {
            let mut s = task.state.lock();
            if !restamped.is_empty() {
                let mut before = (*s.before).clone();
                before.extend(restamped);
                s.before = Arc::new(before);
            }
            // Rolled back further than the last turn: what it changed there is gone, not the turn's to list.
            if let Some(Some(turn)) = s.history.turns.last_mut()
                && let Some(changed) = &turn.changed
                && restored.iter().any(|rel| changed.contains(rel))
            {
                let changed = changed.iter().filter(|rel| !restored.contains(rel)).cloned().collect();
                *turn = Arc::new(worktree::TurnStart { changed: Some(changed), ..(**turn).clone() });
            }
        }
        task.persist();
        Ok(())
    }

    /// Puts the last turn's changed files among `rel_paths` (all with `None`) back as they
    /// were when it started.
    pub(crate) async fn rollback_turn(&self, task: &Task, rel_paths: Option<Vec<String>>) -> IdeResult<()> {
        let (cwd, turn, before, saved) = {
            let s = task.state.lock();
            if s.task.expired_checkpoints.is_some()
                && turn_starts(&s.history.conversation.main.entries)
                    .len()
                    .checked_sub(1)
                    .is_some_and(|index| s.task.turn_checkpoint_expired(index))
            {
                return Err(IdeError::unavailable(checkpoint_retention::EXPIRED));
            }
            let Some(turn) = s.history.turns.last().cloned().flatten() else { return Ok(()) };
            (
                s.task.cwd.0.clone(),
                turn,
                s.before.clone(),
                s.saved.as_ref().map(|name| self.shared.paths.store_dir.join(name)),
            )
        };
        let dir = task.turn_dir();
        let restamped = vcs(&self.shared, move || {
            let mut changed = match &turn.changed {
                Some(changed) => changed.clone(),
                None => worktree::changed_in_turn(&cwd, &turn)?.1,
            };
            if let Some(rel_paths) = rel_paths {
                changed.retain(|rel| rel_paths.contains(rel));
            }
            let planned = worktree::rewind(&cwd, &turn, &dir, &changed)?;
            worktree::put_back(planned, &before, saved.as_deref())
        })
        .await?;
        if !restamped.is_empty() {
            let mut s = task.state.lock();
            let mut before = (*s.before).clone();
            before.extend(restamped);
            s.before = Arc::new(before);
        }
        task.persist();
        Ok(())
    }

    /// Accept: copies the task's changed files among `rel_paths` (all with `None`) from its
    /// worktree into the local checkout, uncommitted, for the user to review and commit.
    /// Files the checkout changed itself are left alone and reported. Only worktree tasks
    /// have anything to accept.
    pub async fn accept_changes(&self, id: &str, rel_paths: Option<Vec<String>>) -> IdeResult<AgentAcceptOutcome> {
        let task = self.task(id)?;
        if task.state.lock().busy {
            return Err(IdeError::invalid("the agent is working: stop it before accepting its changes"));
        }
        let (isolation, is_judge, cwd, base, root, before, prev_applied) = {
            let s = task.state.lock();
            (
                s.task.isolation,
                s.task.batch.as_deref().is_some_and(|b| b.role == AgentBatchRole::Judge),
                s.task.cwd.0.clone(),
                s.task.base_commit.clone(),
                s.task.project_root.clone().map(|p| p.0).unwrap_or_else(|| self.shared.paths.project_root.clone()),
                (*s.before).clone(),
                s.applied_files.clone(),
            )
        };
        if is_judge {
            return Err(IdeError::invalid("the judge session is read-only and has no changes to accept"));
        }
        if isolation != Isolation::Worktree {
            return Err(IdeError::invalid("the task works in the local checkout: there is nothing to accept"));
        }
        let Some(base) = base else {
            return Err(IdeError::invalid("the task has no base revision to accept from"));
        };
        let checkout_root = worktree::local_checkout_root(&root);
        let applied_dir = self.shared.paths.store_dir.join(format!("{id}.applied"));
        let (outcome, ledger) = vcs(&self.shared, move || {
            let wanted: Vec<AgentChange> = worktree::without_untouched(worktree::changes(&cwd, &base)?, &before)
                .into_iter()
                .filter(|c| rel_paths.as_ref().is_none_or(|p| p.contains(&c.rel_path)))
                .collect();
            worktree::accept_with_ledger(&root, &cwd, &base, &wanted, Some(&applied_dir), &prev_applied)
        })
        .await?;

        if !ledger.is_empty() {
            let overwritten: Vec<String> = ledger.keys().cloned().collect();
            {
                let mut s = task.state.lock();
                for (k, v) in ledger {
                    s.applied_files.insert(k, v);
                }
                s.task.applied = !s.applied_files.is_empty();
            }
            task.persist();
            task.emit_task();

            // Clear any overwritten paths from sibling tasks targeting the same local checkout.
            let siblings: Vec<Arc<Task>> = self.tasks.read().values().filter(|other| other.id != id).cloned().collect();
            for other in siblings {
                let other_root = {
                    let s = other.state.lock();
                    if s.applied_files.is_empty() {
                        continue;
                    }
                    s.task.project_root.clone().map(|p| p.0).unwrap_or_else(|| self.shared.paths.project_root.clone())
                };
                if worktree::local_checkout_root(&other_root) != checkout_root {
                    continue;
                }
                let changed = {
                    let mut s = other.state.lock();
                    let mut removed_any = false;
                    for k in &overwritten {
                        if s.applied_files.remove(k).is_some() {
                            removed_any = true;
                        }
                    }
                    if removed_any {
                        s.task.applied = !s.applied_files.is_empty();
                    }
                    removed_any
                };
                if changed {
                    other.persist();
                    other.emit_task();
                }
            }
        }
        Ok(outcome)
    }

    /// Undo Accept: reverts only the files previously written by [`accept_changes`] back to the
    /// exact bytes they replaced, leaving untouched any file edited afterwards or never written.
    pub async fn unaccept_changes(&self, id: &str) -> IdeResult<AgentAcceptOutcome> {
        let task = self.task(id)?;
        if task.state.lock().busy {
            return Err(IdeError::invalid("the agent is working: stop it before reverting accepted changes"));
        }
        let (isolation, root, applied) = {
            let s = task.state.lock();
            (
                s.task.isolation,
                s.task.project_root.clone().map(|p| p.0).unwrap_or_else(|| self.shared.paths.project_root.clone()),
                s.applied_files.clone(),
            )
        };
        if isolation != Isolation::Worktree {
            return Err(IdeError::invalid("the task works in the local checkout: there is nothing to unaccept"));
        }
        if applied.is_empty() {
            return Ok(AgentAcceptOutcome { accepted: Vec::new(), skipped: Vec::new() });
        };
        let applied_dir = self.shared.paths.store_dir.join(format!("{id}.applied"));
        let applied_dir_for_vcs = applied_dir.clone();
        let outcome = vcs(&self.shared, move || worktree::unaccept(&root, &applied_dir_for_vcs, &applied)).await?;
        {
            let mut s = task.state.lock();
            s.applied_files.clear();
            s.task.applied = false;
        }
        if let Ok(store) = dunce::canonicalize(&self.shared.paths.store_dir)
            && Self::store_contains(&store, &applied_dir)
        {
            let _ = std::fs::remove_dir_all(&applied_dir);
        }
        task.persist();
        task.emit_task();
        Ok(outcome)
    }

    /// Swaps accepted changes in the local checkout from `from_id` to `to_id`: reverts untouched
    /// files applied from `from_id`, then applies `to_id`'s changes.
    pub async fn swap_accepted_changes(
        &self,
        from_id: &str,
        to_id: &str,
        rel_paths: Option<Vec<String>>,
    ) -> IdeResult<AgentAcceptOutcome> {
        let from_task = self.task(from_id)?;
        let to_task = self.task(to_id)?;
        if from_task.state.lock().busy || to_task.state.lock().busy {
            return Err(IdeError::invalid("stop running tasks before swapping accepted changes"));
        }
        if to_task.state.lock().task.isolation != Isolation::Worktree {
            return Err(IdeError::invalid("the target task does not run in a worktree"));
        }
        let undo = if from_id != to_id && !from_task.state.lock().applied_files.is_empty() {
            Some(self.unaccept_changes(from_id).await?)
        } else {
            None
        };
        let mut out = self.accept_changes(to_id, rel_paths).await?;
        if let Some(undo) = undo {
            for s in undo.skipped {
                if !out.skipped.iter().any(|existing| existing.path == s.path) {
                    out.skipped.push(s);
                }
            }
        }
        Ok(out)
    }

    /// Evaluates finished parallel attempts in `batch_id` using `target` (or the batch's
    /// pre-configured judge), spawning a dedicated read-only Judge task in `batch_id`.
    pub async fn judge_batch(&self, batch_id: &str, target: Option<NewAgentBatchTarget>) -> IdeResult<AgentTask> {
        let fallback_target = {
            let _guard = self.shared.judge_claim_lock.lock();
            let members: Vec<Arc<Task>> = self
                .tasks
                .read()
                .values()
                .filter(|t| t.state.lock().task.batch.as_deref().is_some_and(|b| b.id == batch_id))
                .cloned()
                .collect();
            let mut found = None;
            for t in members {
                let taken = t.state.lock().pending_judge.take();
                if taken.is_some() {
                    t.persist();
                    found = found.or(taken);
                }
            }
            found
        };
        let chosen = target
            .or(fallback_target)
            .ok_or_else(|| IdeError::invalid("choose a judge model before running evaluation"))?;
        start_judge_task(&self.shared, &self.tasks, batch_id, chosen, self.shared.shutdown_epoch()).await
    }

    /// Updates per-session MCP server enable/disable overrides (`server_name` -> `enabled`).
    /// When the task is idle and holds a resumable live session without running background tasks,
    /// stops the idle process so the next turn reloads the session with the updated MCP servers;
    /// when busy, schedules the reload for as soon as the turn finishes.
    pub fn set_mcp_overrides(&self, id: &str, overrides: BTreeMap<String, bool>) -> IdeResult<AgentTask> {
        let task = self.task(id)?;
        let cleaned: BTreeMap<String, bool> = overrides
            .into_iter()
            .filter_map(|(k, v)| {
                let k = k.trim();
                (!k.is_empty()).then(|| (k.to_owned(), v))
            })
            .collect();
        let (changed, busy, has_bg, out) = {
            let mut s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            let changed = s.task.mcp_overrides != cleaned;
            if changed {
                s.task.mcp_overrides = cleaned;
            }
            (changed, s.busy, !s.background_tasks.is_empty(), s.snapshot())
        };
        if changed {
            task.persist();
            task.emit_task();
            if busy || has_bg || !task.permissions.lock().is_empty() {
                task.mcp_reload_pending.store(true, Ordering::Release);
            } else {
                task.recycle_resumable_session();
            }
        }
        Ok(out)
    }

    /// Sets the session's skill modes; like MCP overrides, a change reaches the agent when
    /// its idle session is recycled and the next turn starts fresh.
    pub fn set_skill_overrides(&self, id: &str, overrides: BTreeMap<String, AgentSkillMode>) -> IdeResult<AgentTask> {
        let task = self.task(id)?;
        let cleaned: BTreeMap<String, AgentSkillMode> = overrides
            .into_iter()
            .filter_map(|(k, v)| (!k.trim().is_empty()).then(|| (k.trim().to_owned(), v)))
            .collect();
        let (changed, busy, has_bg, out) = {
            let mut s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            let changed = s.task.skill_overrides != cleaned;
            if changed {
                s.task.skill_overrides = cleaned;
            }
            (changed, s.busy, !s.background_tasks.is_empty(), s.task.clone())
        };
        if changed {
            task.persist();
            task.emit_task();
            if busy || has_bg || !task.permissions.lock().is_empty() {
                task.skills_reload_pending.store(true, Ordering::Release);
            } else {
                task.recycle_resumable_session();
            }
        }
        Ok(out)
    }

    /// Sets the session's auto-memory override; like MCP and skill overrides, an idle resumable
    /// session recycles so the next turn starts with the updated delivery.
    pub fn set_memory_overrides(&self, id: &str, overrides: AgentMemoryOverrides) -> IdeResult<AgentTask> {
        let task = self.task(id)?;
        let cleaned = AgentMemoryOverrides { auto_memory: overrides.auto_memory };
        let next_boxed = (!cleaned.is_empty()).then(|| Box::new(cleaned));
        let (changed, busy, has_bg, out) = {
            let mut s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            let changed = s.task.memory_overrides != next_boxed;
            if changed {
                s.task.memory_overrides = next_boxed;
            }
            (changed, s.busy, !s.background_tasks.is_empty(), s.task.clone())
        };
        if changed {
            task.persist();
            task.emit_task();
            if busy || has_bg || !task.permissions.lock().is_empty() {
                task.memory_reload_pending.store(true, Ordering::Release);
            } else {
                task.recycle_resumable_session();
            }
        }
        Ok(out)
    }

    /// Updates a ThoughtWorker task's per-session dispatchable agents & return-contract policy.
    pub fn set_dispatch_policy(&self, id: &str, policy: ThoughtDispatchPolicy) -> IdeResult<AgentTask> {
        let task = self.task(id)?;
        let cleaned = policy.normalized();
        let next_boxed = (!cleaned.is_empty()).then(|| Box::new(cleaned));
        let (changed, out) = {
            let mut s = task.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            let changed = s.task.dispatch_policy != next_boxed;
            if changed {
                s.task.dispatch_policy = next_boxed;
            }
            (changed, s.task.clone())
        };
        if changed {
            task.persist();
            task.emit_task();
            if let Some(seat) = out.swarm.as_deref().filter(|s| s.is_coordinator()) {
                self.sync_swarm_policy(&seat.swarm_id, out.dispatch_policy.as_deref().cloned());
            }
        }
        Ok(out)
    }

    /// Returns a task's current [`ThoughtDispatchPolicy`], if configured.
    pub fn task_dispatch_policy(&self, id: &str) -> Option<ThoughtDispatchPolicy> {
        self.tasks.read().get(id).and_then(|t| t.state.lock().task.dispatch_policy.as_deref().cloned())
    }

    /// Emits an [`AgentEvent`] to every window subscribed to this [`AgentManager`].
    pub fn emit_event(&self, event: AgentEvent) {
        self.shared.emit(event);
    }

    /// Recycles idle resumable live sessions (or schedules reload after the running turn) when
    /// global, workspace, or built-in IDE MCP server settings change.
    pub fn notify_mcp_servers_changed(&self) {
        let tasks: Vec<Arc<Task>> = self.tasks.read().values().cloned().collect();
        let mut busy_providers: HashSet<String> = HashSet::new();
        for task in tasks {
            let (provider, archived, busy, has_bg) = {
                let s = task.state.lock();
                (
                    s.task.provider.clone(),
                    s.task.status == AgentStatus::Archived,
                    s.busy,
                    !s.background_tasks.is_empty(),
                )
            };
            if archived {
                continue;
            }
            if busy || has_bg || !task.permissions.lock().is_empty() {
                busy_providers.insert(provider);
                task.mcp_reload_pending.store(true, Ordering::Release);
            } else {
                task.recycle_resumable_session();
            }
        }
        let nova_specs: Vec<provider::ProviderSpec> = self
            .shared
            .providers
            .read()
            .iter()
            .filter(|p| p.driver == provider::Driver::Nova && !busy_providers.contains(&p.id))
            .cloned()
            .collect();
        for spec in nova_specs {
            let builtin_mcp = self.shared.builtin_mcp_http_for(&self.shared.paths.project_root, &spec.env);
            native::nova::refresh_shared_server_if_running(
                &spec.id,
                &spec.command,
                &spec.env,
                Some(&self.shared.paths.project_root),
                builtin_mcp,
            );
        }
    }

    /// Stops sending events to UI sinks (project closing).
    pub fn detach_sinks(&self) {
        self.shared.sinks.write().clear();
    }

    /// Stops sending events to UI sinks while keeping internal host subscribers (`__`-prefixed,
    /// such as automation run watchers and peer bridges) attached when retaining an `AgentManager`
    /// headlessly across window close.
    pub fn detach_ui_sinks(&self) {
        self.shared.sinks.write().retain(|key, _| key.starts_with("__"));
    }

    /// Stops every agent (project closed or trust revoked).
    pub fn shutdown(&self) {
        self.shutdown_with(AgentShutdownReason::default());
    }

    /// Stops every agent and records `reason` on any turn that was still in flight.
    pub fn shutdown_with(&self, reason: AgentShutdownReason) {
        let tasks: Vec<_> = {
            let tasks = self.tasks.read();
            self.shared.shutdown_epoch.fetch_add(1, Ordering::AcqRel);
            tasks.values().cloned().collect()
        };
        self.shared.mcp_session_nonces.lock().clear();
        self.shared.swarm_mcp.clear();
        self.detach_sinks();
        for task in tasks {
            task.network_poke.notify_waiters();
            let was_live = task.kill().is_some();
            task.finish_shutdown(was_live, reason);
        }
    }
}

/// Computes `(display_label, slug_suffix)` for each target in a parallel batch so identical
/// providers or models receive readable, collision-free labels and branch suffixes.
pub(crate) fn compute_batch_disambiguators(
    specs: &[provider::ProviderSpec],
    configs: &[Vec<AgentConfigOption>],
) -> Vec<(String, String)> {
    let mut provider_counts: HashMap<&str, usize> = HashMap::new();
    let mut provider_model_counts: HashMap<(&str, Option<&str>), usize> = HashMap::new();
    let mut raw_labels = Vec::with_capacity(specs.len());
    let mut model_ids = Vec::with_capacity(specs.len());

    for (spec, config) in specs.iter().zip(configs) {
        *provider_counts.entry(spec.id.as_str()).or_insert(0) += 1;
        let model_opt = config.iter().find(|o| o.category.as_deref() == Some("model"));
        let model_val = model_opt.and_then(|o| o.current.as_deref());
        *provider_model_counts.entry((spec.id.as_str(), model_val)).or_insert(0) += 1;
        model_ids.push(model_val);

        let model_label = model_opt.and_then(|o| {
            let cur = o.current.as_deref()?;
            let found = o.values.iter().find(|v| v.value == cur);
            Some(found.map_or(cur, |v| if v.name.is_empty() { cur } else { v.name.as_str() }))
        });
        let effort_label = config.iter().find(|o| o.category.as_deref() == Some("thought_level")).and_then(|o| {
            let cur = o.current.as_deref()?;
            let found = o.values.iter().find(|v| v.value == cur);
            Some(found.map_or(cur, |v| if v.name.is_empty() { cur } else { v.name.as_str() }))
        });

        let mut parts = vec![spec.name.clone()];
        if let Some(m) = model_label {
            parts.push(m.to_owned());
        }
        if let Some(e) = effort_label {
            parts.push(e.to_owned());
        }
        raw_labels.push(parts.join(" · "));
    }

    let mut label_totals: HashMap<&str, usize> = HashMap::new();
    for l in &raw_labels {
        *label_totals.entry(l.as_str()).or_insert(0) += 1;
    }
    let mut label_seen: HashMap<String, usize> = HashMap::new();
    let mut slug_seen: HashMap<String, usize> = HashMap::new();

    let mut out = Vec::with_capacity(specs.len());
    for i in 0..specs.len() {
        let spec = &specs[i];
        let base_label = &raw_labels[i];
        let label = if label_totals.get(base_label.as_str()).copied().unwrap_or(0) > 1 {
            let n = label_seen.entry(base_label.clone()).and_modify(|c| *c += 1).or_insert(1);
            format!("{base_label} #{n}")
        } else {
            base_label.clone()
        };

        let model_val = model_ids[i];
        let short_model = model_val.map(|m| m.rsplit('/').next().unwrap_or(m));
        let base_slug = if provider_counts.get(spec.id.as_str()).copied().unwrap_or(0) <= 1 {
            spec.id.clone()
        } else if let Some(sm) = short_model {
            let clean = sm.strip_prefix(&format!("{}-", spec.id)).unwrap_or(sm);
            format!("{}-{clean}", spec.id)
        } else {
            spec.id.clone()
        };

        let needs_index = provider_counts.get(spec.id.as_str()).copied().unwrap_or(0) > 1
            && provider_model_counts.get(&(spec.id.as_str(), model_val)).copied().unwrap_or(0) > 1;
        let slug_suffix = if needs_index {
            let n = slug_seen.entry(base_slug.clone()).and_modify(|c| *c += 1).or_insert(1);
            format!("{base_slug}-{n}")
        } else {
            base_slug
        };
        out.push((label, slug_suffix));
    }
    out
}

pub(crate) async fn start_judge_task(
    shared: &Arc<Shared>,
    tasks_map: &Arc<RwLock<HashMap<String, Arc<Task>>>>,
    batch_id: &str,
    target: NewAgentBatchTarget,
    epoch: u64,
) -> IdeResult<AgentTask> {
    if shared.shut_down_since(epoch) {
        return Err(IdeError::cancelled());
    }
    let spec =
        shared.spec(&target.provider).ok_or_else(|| IdeError::invalid(format!("unknown agent {}", target.provider)))?;

    let (mut attempts, old_judges) = {
        let map = tasks_map.read();
        let mut attempts = Vec::new();
        let mut judges = Vec::new();
        for t in map.values() {
            let role = t.state.lock().task.batch.as_ref().filter(|b| b.id == batch_id).map(|b| (b.role, b.index));
            match role {
                Some((AgentBatchRole::Attempt, idx)) => attempts.push((idx, t.clone())),
                Some((AgentBatchRole::Judge, _)) => judges.push(t.clone()),
                None => {}
            }
        }
        attempts.sort_by_key(|(idx, _)| *idx);
        (attempts, judges)
    };

    if attempts.is_empty() {
        return Err(IdeError::not_found(format!("no comparison batch {batch_id}")));
    }
    for j in &old_judges {
        if j.state.lock().busy {
            return Err(IdeError::invalid("a judge evaluation is already running for this comparison"));
        }
    }
    for (_, a) in &attempts {
        let s = a.state.lock();
        if s.busy || matches!(s.task.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput) {
            return Err(IdeError::invalid("wait for all attempts to finish before running the judge"));
        }
    }

    // Archive any previous completed Judge task in this batch so the active scorecard is unambiguous,
    // and clean up its isolated worktree if it had one.
    for j in old_judges {
        let (changed, old_wt) = {
            let mut s = j.state.lock();
            let wt = (s.task.isolation == Isolation::Worktree).then(|| {
                (
                    j.id.clone(),
                    s.task.project_root.clone().map(|p| p.0).unwrap_or_else(|| shared.paths.project_root.clone()),
                    s.task.cwd.0.clone(),
                    s.task.base_commit.clone(),
                )
            });
            let changed = if s.task.status != AgentStatus::Archived {
                s.change_status(AgentStatus::Archived, None);
                true
            } else {
                false
            };
            (changed, wt)
        };
        if changed {
            j.persist();
            j.emit_task();
        }
        if let Some((jid, jroot, jcwd, jbase)) = old_wt {
            let wdir = shared.paths.worktrees_dir.clone();
            let _ = vcs(shared, move || {
                worktree::remove_owned_automation_worktree(&jroot, &wdir, &jcwd, &jid, jbase.as_deref(), true)
            })
            .await;
        }
    }

    let first_task = attempts[0].1.state.lock().task.clone();
    let base_title = first_task.title.clone();
    let root = first_task.project_root.clone().map(|p| p.0).unwrap_or_else(|| shared.paths.project_root.clone());

    let mut original_prompt = String::new();
    let mut attempt_sections = Vec::with_capacity(attempts.len());

    for (pos, (_, handle)) in attempts.drain(..).enumerate() {
        let attempt_num = pos + 1;
        let (task_snap, user_text, assistant_text, tool_summary, duration_ms, before) = {
            let s = handle.state.lock();
            let entries = &s.history.conversation.main.entries;
            let first_user = entries
                .iter()
                .find_map(|e| match e {
                    AgentEntry::User { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let last_agent = entries
                .iter()
                .rev()
                .find_map(|e| match e {
                    AgentEntry::Agent { text } if !text.trim().is_empty() => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let mut dur = 0.0;
            let mut tools = Vec::new();
            for e in entries {
                match e {
                    AgentEntry::User { sent_ms: Some(a), done_ms: Some(b), .. } if b > a => dur += b - a,
                    AgentEntry::Tool { title, kind, status, output, command, .. } if kind == "execute" => {
                        let cmd_label = command.as_deref().filter(|c| !c.trim().is_empty()).unwrap_or(title.as_str());
                        let snippet: String = output.as_deref().unwrap_or_default().chars().take(400).collect();
                        tools.push(format!(
                            "  - [{status:?}] {cmd_label}{}",
                            if snippet.trim().is_empty() {
                                String::new()
                            } else {
                                format!(": {}", snippet.trim().replace('\n', " "))
                            }
                        ));
                    }
                    _ => {}
                }
            }
            (s.task.clone(), first_user, last_agent, tools.join("\n"), dur, (*s.before).clone())
        };
        if original_prompt.is_empty() && !user_text.is_empty() {
            original_prompt = user_text;
        }
        let diff_text = if task_snap.isolation == Isolation::Worktree
            && let Some(base) = task_snap.base_commit.clone()
            && git_enabled(shared)
        {
            let cwd = task_snap.cwd.0.clone();
            vcs(shared, move || worktree::diff_summary_for_judge(&cwd, &base, &before, 24_000))
                .await
                .unwrap_or_else(|e| format!("(could not read diff: {e})"))
        } else {
            "(local or non-git session — evaluate based on response and tool evidence)".to_owned()
        };

        let label =
            task_snap.batch.as_deref().and_then(|b| b.label.clone()).unwrap_or_else(|| task_snap.provider.clone());
        let total_tokens = task_snap.stats.tokens.as_ref().map_or(0, |t| t.input + t.output);
        let secs = (duration_ms / 1000.0).round() as u64;
        let mut reply_excerpt: String = assistant_text.chars().take(6_000).collect();
        if assistant_text.chars().count() > 6_000 {
            reply_excerpt.push_str("\n… [truncated]");
        }
        attempt_sections.push(format!(
            "## Attempt {attempt_num}: {label}\n- Task ID: `{}`\n- Status: `{:?}`{}\n- Worktree / CWD: `{}`{}\n- Active Time: {}s\n- Reported Tokens: {}\n\n### Tool / Validation Runs\n{}\n\n### Final Assistant Response\n{}\n\n### Code Changes (Diff against base)\n```diff\n{}\n```\n",
            task_snap.id,
            task_snap.status,
            task_snap.error.as_deref().map_or(String::new(), |e| format!(" (error: {e})")),
            task_snap.cwd.0.display(),
            task_snap.branch.as_deref().map_or(String::new(), |b| format!(" (branch `{b}`)")),
            secs,
            total_tokens,
            if tool_summary.is_empty() { "(none recorded)" } else { &tool_summary },
            if reply_excerpt.is_empty() { "(no response)" } else { &reply_excerpt },
            diff_text.trim(),
        ));
    }

    let attempt_count = attempt_sections.len() as u32;
    let eval_text = format!(
        "You are an impartial code-review Judge evaluating {attempt_count} independent agent attempts on the same task.\n\
         IMPORTANT: Do NOT edit, create, or delete any files, and do NOT run mutating git commands. Inspect read-only only if needed.\n\n\
         # Original User Prompt\n{}\n\n\
         # Candidate Attempts\n{}\n\
         # Required Output Format\n\
         First, output a single fenced JSON block with language tag `thoughtworks-judge-scorecard` matching this exact schema:\n\
         ```thoughtworks-judge-scorecard\n\
         {{\n  \
           \"recommendedAttempt\": 1,\n  \
           \"headline\": \"<Winning model/agent> won\",\n  \
           \"summary\": \"<1-2 sentence executive comparison explaining why the recommended attempt won or if none succeeded>\",\n  \
           \"attempts\": [\n    \
             {{\n      \
               \"attempt\": 1,\n      \
               \"solution\": \"<1-2 sentences on what Attempt 1 implemented/answered>\",\n      \
               \"comparison\": \"<1-2 sentences comparing its approach and completeness against the other attempts>\",\n      \
               \"validation\": \"<what tests, builds, or checks ran and passed/failed>\",\n      \
               \"codeQuality\": \"<assessment of conventions, edge cases, and maintainability>\",\n      \
               \"checks\": {{ \"tests\": \"passed|failed|notRun\", \"build\": \"passed|failed|notRun\", \"lint\": \"passed|failed|notRun\" }}\n    \
             }}\n  \
           ]\n\
         }}\n\
         ```\n\
         Set `\"recommendedAttempt\": null` only if every attempt failed to address the prompt.\n\
         After the JSON block, provide a brief markdown summary of key trade-offs.",
        if original_prompt.is_empty() { &base_title } else { &original_prompt },
        attempt_sections.join("\n---\n\n"),
    );

    let mut config = shared.session_config(&spec.id, &target.config);
    let mut wanted = target.config;
    config::apply_judge_read_only(spec.base_id(), &mut config, &mut wanted);
    let judge_disambig = compute_batch_disambiguators(std::slice::from_ref(&spec), std::slice::from_ref(&config));
    let judge_label = judge_disambig.into_iter().next().map(|(l, _)| l).unwrap_or_else(|| spec.name.clone());

    let id = uuid::Uuid::new_v4().simple().to_string();
    // The Judge only reads: with worktree attempts it gets its own worktree at the shared base; with
    // local attempts it reads the checkout they shared.
    let worktree_base =
        first_task.base_commit.clone().filter(|_| first_task.isolation == Isolation::Worktree && git_enabled(shared));
    let judge_isolation = if worktree_base.is_some() { Isolation::Worktree } else { Isolation::Local };
    let (judge_cwd, judge_branch, judge_base, judge_base_commit) = if let Some(base_sha) = worktree_base {
        let base_label = first_task.base.clone().unwrap_or_else(|| base_sha.clone());
        let dir = shared.paths.worktrees_dir.clone();
        let r = root.clone();
        let t = base_title.clone();
        let tid = id.clone();
        let created = vcs(shared, move || {
            worktree::create_for_task_with_options(
                &r,
                &dir,
                worktree::CreateWorktreeOptions {
                    task_id: &tid,
                    title: &t,
                    slug_suffix: Some("judge"),
                    base: None,
                    resolved_base: Some((&base_label, &base_sha)),
                },
            )
        })
        .await?;
        (created.cwd, Some(created.branch), Some(created.base), Some(created.base_commit))
    } else {
        (first_task.cwd.0.clone(), None, first_task.base.clone(), first_task.base_commit.clone())
    };

    let mut mcp_overrides = target.mcp_overrides;
    mcp_overrides.insert(mcp::BUILTIN_MCP_NAME.to_owned(), false);

    let now = now_ms();
    let task = AgentTask {
        expired_checkpoints: None,
        previous_agents: Box::default(),
        project_root: Some(IpcPath(root)),
        instructions: None,
        id,
        title: format!("Judge: {base_title}"),
        provider: spec.id.clone(),
        model: model_of(&config),
        status: AgentStatus::Starting,
        isolation: judge_isolation,
        cwd: IpcPath(judge_cwd),
        branch: judge_branch,
        base: judge_base,
        base_commit: judge_base_commit,
        error: None,
        created_ms: now,
        updated_ms: now,
        config,
        commands: shared.known_commands(&spec.id),
        usage: None,
        queue: Vec::new(),
        capabilities: shared.probes.lock().get(&spec.id).map(|p| p.capabilities).unwrap_or_default(),
        resets_ms: None,
        retry: None,
        background: Box::default(),
        mcp_overrides,
        skill_overrides: target.skill_overrides,
        memory_overrides: target.memory_overrides.filter(|m| !m.is_empty()).map(Box::new),
        dispatch_policy: None,
        stats: Box::default(),
        interrupted: None,
        unread: false,
        recovery_window_mins: None,
        automation: None,
        batch: Some(Box::new(AgentTaskBatch {
            id: batch_id.to_owned(),
            role: AgentBatchRole::Judge,
            index: 0,
            count: attempt_count,
            label: Some(judge_label),
        })),
        applied: false,
        prompt_suggestions: Box::default(),
        swarm: None,
        remote: None,
    };
    let judge_prompt = AgentPrompt {
        text: eval_text,
        files: Vec::new(),
        images: Vec::new(),
        target_provider: None,
        target_config: Vec::new(),
    };
    let file = TaskFile {
        task: task.clone(),
        session_id: None,
        entries: Vec::new(),
        wanted,
        pending_model: None,
        pending_switch: None,
        before: BTreeMap::new(),
        saved: None,
        touched: Some(BTreeSet::new()),
        turn: None,
        turns: Vec::new(),
        subagents: Vec::new(),
        pending_rollback: 0,
        title_renamed: true,
        auto_title: None,
        ephemeral: false,
        hidden: false,
        pending_native_fork: None,
        needs_handoff: false,
        applied_files: BTreeMap::new(),
        pending_judge: None,
    };
    let handle = Task::restore(file, shared.clone());
    {
        let mut s = handle.state.lock();
        s.busy = true;
        s.pending_prompt = Some(judge_prompt.clone());
    }
    tasks_map.write().insert(handle.id.clone(), handle.clone());
    handle.emit_task();
    handle.persist();
    shared.runtime.spawn(async move { handle.run_scheduled(judge_prompt, None, epoch).await });
    Ok(task)
}

/// The sessions `peer` lists for `root` (`session/list`, following its cursor), or `None` when
/// the agent can't list sessions or load one again.
async fn list_sessions(peer: &Peer, provider: &str, root: &Path) -> Result<Option<Vec<ExternalSession>>, RpcError> {
    let reply = peer.request::<_, Value>("initialize", acp::initialize_params(&client_info()), None).await?;
    let init = acp::Negotiated::from_initialize(&reply);
    if !init.session("list") || !init.load_session() {
        return Ok(None);
    }
    // Agents may match `cwd` as a string: pass the project root as it is spelled.
    let cwd = root.to_string_lossy().into_owned();
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..SESSION_LIST_PAGES {
        let mut params = json!({ "cwd": cwd });
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        }
        let page = peer.request::<_, Value>("session/list", params, None).await?;
        out.extend(
            page.get("sessions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|s| listed_session(provider, root, s)),
        );
        cursor = page.get("nextCursor").and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(Some(out))
}

/// One `session/list` entry as an importable session, when it ran in `root` or below.
fn listed_session(provider: &str, root: &Path, session: &Value) -> Option<ExternalSession> {
    let session_id = session.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty())?;
    let cwd = session.get("cwd").and_then(Value::as_str);
    if cwd.is_some_and(|cwd| !Path::new(cwd).starts_with(root)) {
        return None;
    }
    let title =
        session.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).unwrap_or(session_id);
    let updated_ms = session
        .get("updatedAt")
        .and_then(Value::as_str)
        .and_then(|t| automation::parse_iso_timestamp_ms(t).ok())
        .unwrap_or(0.0);
    Some(ExternalSession {
        provider: provider.to_owned(),
        session_id: session_id.to_owned(),
        title: title.to_owned(),
        cwd: cwd.map(str::to_owned),
        updated_ms,
        in_use: false,
        forkable: false,
    })
}
