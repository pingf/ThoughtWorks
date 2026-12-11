//! `Host` state, window/project lookup, trust checks, and cancellable request tracking.

use crate::*;
use ide_core::{CancellationToken, IdeError, IdeResult, RequestId, SharedSink};
use ide_language::{LanguageRegistry, Syntax};
use ide_run::ProcessManager;
use ide_terminal::TerminalManager;
use ide_workspace::SettingsStore;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Event sink for one window (by label).
pub type SinkFactory = Box<dyn Fn(&str) -> SharedSink + Send + Sync>;

pub struct HostConfig {
    pub config_dir: PathBuf,
    /// Persistent user state, including credentials and recovery history.
    pub data_dir: PathBuf,
    /// Machine-local tools and rebuildable caches.
    pub local_data_dir: PathBuf,
    pub languages: Arc<LanguageRegistry>,
    /// Grammars, possibly still being built on another thread.
    pub syntax: Arc<OnceLock<Arc<Syntax>>>,
    pub sink_for: SinkFactory,
    /// The window that owns what `window` starts (e.g. a settings window's parent).
    pub owner: fn(&str) -> &str,
    pub runtime: tokio::runtime::Handle,
    /// Apply the open project's `devcontainer.json` (`remoteEnv`, `postStartCommand`) to
    /// this process's children: the remote server, which has one project.
    pub project_environment: bool,
}

#[cfg(test)]
impl HostConfig {
    pub(crate) fn for_test(base: &Path) -> Self {
        Self {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
            local_data_dir: base.join("data"),
            languages: Arc::new(LanguageRegistry::load(None).unwrap()),
            syntax: Arc::default(),
            sink_for: Box::new(|_| Arc::new(ide_core::NullSink)),
            owner: |w| w,
            runtime: tokio::runtime::Handle::current(),
            project_environment: false,
        }
    }
}

/// Live local Streamable HTTP endpoint details of ThoughtWorks's built-in IDE MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpHttpEndpointInfo {
    pub address: std::net::IpAddr,
    pub port: u16,
    pub token: String,
}

pub struct Host {
    pub gateway: Arc<ide_gateway::GatewayService>,
    pub(crate) gateway_control: Arc<gateway::GatewayControl>,
    /// Shared cross-window dispatcher coordinating ThoughtWorker and agents across all open windows.
    pub agent_dispatcher: Arc<ide_agent::AgentDispatcher>,
    /// Dedicated background dreaming & meditation agent (`ThoughtReverie`).
    pub reverie: Arc<reverie::ReverieService>,
    pub local_desktop: bool,
    pub(crate) local_database_tunnels: bool,
    /// Finders of non-Git working copies ([`Host::with_vcs_provider`]); Git is built in.
    pub(crate) vcs_providers: Vec<Arc<dyn ide_vcs::BackendProvider>>,
    /// Subversion is on ([`Host::with_subversion`]); `Some(true)` shows svn's prompts in dialogs.
    pub(crate) subversion: Option<bool>,
    pub(crate) mcp_executable: Arc<RwLock<Option<PathBuf>>>,
    pub(crate) mcp_http_endpoint: Arc<RwLock<Option<McpHttpEndpointInfo>>>,
    pub mcp: mcp::McpService,
    pub(crate) plugin_host: RwLock<std::sync::Weak<plugins::PluginHost>>,
    /// Weak self-handle set once [`Host`] is placed in an [`Arc`], used by in-process bridges
    /// (such as ThoughtWorker's IDE MCP tool bridge) to construct a live [`ide_mcp::ToolRegistry`].
    pub(crate) self_weak: Arc<RwLock<std::sync::Weak<Host>>>,
    /// Every `Diagnostics` event the host ever emitted, per file and producer:
    /// the snapshot plugins read (`problems`), independent of windows and reports.
    pub diagnostics: Arc<diagnostics_store::DiagnosticsStore>,
    pub mcp_reports: mcp::Reports,
    pub mcp_requests: mcp::Requests,
    /// Commands agents run in the Run tool window (`run_command`).
    pub mcp_agent_runs: mcp::AgentRuns,
    /// Dev containers a window is attached to; the MCP tools leave them alone.
    pub dev_containers_attached: Arc<devcontainer::AttachedContainers>,
    /// Projects the MCP server serves without a window.
    pub mcp_background: mcp::BackgroundProjects,
    /// Host-owned scheduled agent automations and in-session follow-up timers.
    pub automations: Arc<automations::AutomationService>,
    pub(crate) agent_catalogs: Arc<ide_agent::AgentCatalogs>,
    pub trust: std::sync::Arc<trust::TrustStore>,
    pub(crate) mcp_approvals: Arc<trust::McpServerApprovals>,
    pub(crate) plugin_approvals: Arc<trust::PluginCapabilityApprovals>,
    pub config_dir: PathBuf,
    /// Persistent user state, including credentials and recovery history.
    pub data_dir: PathBuf,
    /// Machine-local tools and rebuildable caches.
    pub local_data_dir: PathBuf,
    pub(crate) home_dir: Option<PathBuf>,
    pub languages: Arc<LanguageRegistry>,
    pub(crate) syntax: Arc<OnceLock<Arc<Syntax>>>,
    pub global_settings: SettingsStore,
    pub dependency_versions: Arc<ide_workspace::dependencies::VersionCache>,
    pub pypi_names: Arc<ide_workspace::dependencies::pypi::NameCache>,
    pub terminals: TerminalManager,
    pub processes: ProcessManager,
    /// Debug sessions (adapters run on this machine, next to the project).
    pub debugger: Arc<ide_dap::DebugManager>,
    /// Heap snapshots open in any window, captured from a debug session or opened from a file.
    pub heap: Arc<ide_heap::HeapRegistry>,
    /// The window that owns each open heap snapshot; its project's close closes them.
    pub(crate) heap_windows: Mutex<HashMap<ide_heap::HeapSnapshotId, String>>,
    pub(crate) heap_requests: ops::heap::HeapRequests,
    pub(crate) rebase_editors: Arc<ops::vcs::RebaseEditors>,
    /// The IDE's Java build: resident javac processes shared by every window's launches.
    pub(crate) java_build: Arc<ide_build::jbuild::JavaBuildService>,
    pub(crate) java_build_coordinator: Arc<ide_lsp::JavaBuildCoordinator>,
    pub(crate) metrics_sampler: Mutex<ops::host_metrics::HostMetricsSampler>,
    /// SSH connections of Settings › SSH Configurations.
    pub ssh: Arc<ide_ssh::SshManager>,
    /// SFTP deployment, remote file editing and runs on run targets.
    pub remote: Arc<ide_remote::RemoteService>,
    /// Tunnels of Docker connections made through an SSH configuration.
    pub docker_tunnels: ops::docker::DockerTunnels,
    /// What child processes get beyond this process's environment (Reload Environment, `remoteEnv`).
    pub environment: environment::Environment,
    /// The built-in web server (Open In › Browser, the editor's browser bar). On a remote host the
    /// client forwards its ports.
    pub web: ide_web::WebServer,
    /// The HTTP proxy's saved password (see `proxy.rs`).
    pub(crate) proxy_password: ide_ssh::secrets::SecretFile,
    /// Settings Sync's WebDAV password (see `ops::settings_sync`).
    pub(crate) settings_sync_password: ide_ssh::secrets::SecretFile,
    /// The WebDAV password when it could not be saved (no credential store).
    pub(crate) settings_sync_session_password: Mutex<Option<String>>,
    /// Tokens of the Jupyter servers notebooks run on, by server base URL.
    pub(crate) jupyter_tokens: ide_ssh::secrets::SecretFile,
    /// The proxy password when it could not be saved (no credential store).
    pub(crate) proxy_session_password: Mutex<Option<String>>,
    /// Values of agents' and MCP servers' environment variables and headers (see `agent_secrets.rs`).
    pub agent_secrets: Arc<agent_secrets::AgentSecrets>,
    pub(crate) sink_for: SinkFactory,
    /// A window's own sink, without the diagnostics recording [`Self::sink_for`] adds: a project
    /// records once for all its windows ([`ProjectViews`]).
    pub(crate) window_sink_for: Arc<dyn Fn(&str) -> SharedSink + Send + Sync>,
    pub(crate) owner: fn(&str) -> &str,
    pub runtime: tokio::runtime::Handle,
    /// The project of each window, keyed by window label. Windows that opened the same folder
    /// share one project ([`Project::views`]).
    pub(crate) projects: RwLock<HashMap<String, Arc<Project>>>,
    pub(crate) external_logs: RwLock<HashMap<String, Vec<Arc<ide_vcs::Repo>>>>,
    pub(crate) requests: Arc<requests::Requests>,
    pub(crate) clone_tasks: Arc<clone::CloneTasks>,
    pub(crate) project_requests: RwLock<HashMap<String, Vec<RequestId>>>,
    /// Shutdowns of projects closed with [`Host::close_project_detached`].
    pub(crate) closing: parking_lot::Mutex<Vec<DetachedClose>>,
    /// Why this host's agents are shutting down when [`Host::shutdown`] runs.
    pub(crate) agent_shutdown_reason: parking_lot::Mutex<ide_agent::AgentShutdownReason>,
    /// One open at a time per window (see [`Host::opening`]).
    pub(crate) open_locks: parking_lot::Mutex<HashMap<String, Arc<parking_lot::Mutex<()>>>>,
    /// The LLM Wiki, opened on first use (see [`Host::wiki`]).
    pub(crate) wiki: OnceLock<ide_store::wiki::WikiRepo>,
    /// Unified cross-window DuckDB vectorized agent context store (see [`Host::agent_context`]).
    pub(crate) agent_context: OnceLock<ide_store::agent_context::AgentContextRepo>,
    /// Remote servers restrict UI-state access to the attached project's scopes.
    pub(crate) remote_ui_state: bool,
    /// Shared watcher for the global `data_dir/scratches` folder, reused across all open projects.
    pub(crate) scratch_watcher: Mutex<Option<Arc<ide_vfs::Watcher>>>,
    pub(crate) scratch_subscribers: Arc<Mutex<Vec<std::sync::Weak<ide_workspace::Documents>>>>,
}


impl Host {
    /// Windows whose current project has this root. A project served without a window
    /// has none.
    pub(crate) fn windows_for_root(&self, root: &std::path::Path) -> Vec<String> {
        let mut windows: Vec<_> = self
            .projects
            .read()
            .iter()
            .filter(|(w, p)| p.root == root && !mcp::BackgroundProjects::is_key(w))
            .map(|(w, _)| w.clone())
            .collect();
        windows.sort();
        windows
    }

    /// Enables tools that control services on the local desktop.
    pub fn with_local_desktop(mut self) -> Self {
        self.local_desktop = true;
        self
    }

    /// Enables user-approved database helper processes on the local desktop.
    pub fn with_local_database_tunnels(mut self) -> Self {
        self.local_database_tunnels = true;
        self
    }

    /// Adds a version control system besides Git: projects opened afterwards look for its
    /// working copies (when trusted) and route the Changes view, status and log to them.
    pub fn with_vcs_provider(mut self, provider: Arc<dyn ide_vcs::BackendProvider>) -> Self {
        self.vcs_providers.push(provider);
        self
    }

    /// Adds Subversion: every project gets its own svn settings ([`svn`]) and finds its
    /// working copies. `prompts` routes svn's login and certificate prompts to the project's
    /// window (the desktop app, which answers them with `ssh_askpass_answer`).
    pub fn with_subversion(mut self, prompts: bool) -> Self {
        self.subversion = Some(prompts);
        self
    }

    /// Sets the global event sink used for app-wide background task updates.
    pub fn with_global_sink(self, sink: SharedSink) -> Self {
        self.clone_tasks.set_sink(sink);
        self
    }

    /// Snapshot of currently running host-level background tasks (clone / checkout).
    pub fn active_tasks(&self) -> Vec<clone::ActiveTask> {
        self.clone_tasks.active_tasks()
    }

    /// User home directory used by agent memory discovery.
    pub fn home_dir(&self) -> Option<PathBuf> {
        self.home_dir.clone()
    }

    /// Records the shutdown reason reported on interrupted agent turns when [`Self::shutdown`] runs.
    pub fn set_agent_shutdown_reason(&self, reason: ide_agent::AgentShutdownReason) {
        *self.agent_shutdown_reason.lock() = reason;
    }

    pub fn new(config: HostConfig) -> Self {
        let HostConfig {
            config_dir,
            data_dir,
            local_data_dir,
            languages,
            syntax,
            sink_for,
            owner,
            runtime,
            project_environment,
        } = config;
        // Reuse the host Tokio runtime for plugin HTTP/sidecar calls and Unix terminal PTYs
        // instead of spawning separate runtimes / per-terminal OS threads.
        plugins::install_net_runtime(runtime.clone());
        ide_terminal::install_runtime(runtime.clone());
        // Every sink the host hands out records diagnostics into the shared store first.
        let diagnostics: Arc<diagnostics_store::DiagnosticsStore> = Arc::default();
        let window_sink_for: Arc<dyn Fn(&str) -> SharedSink + Send + Sync> = Arc::from(sink_for);
        let sink_for: SinkFactory = diagnostics_store::recording_sink_factory(diagnostics.clone(), {
            let window_sink_for = window_sink_for.clone();
            Box::new(move |window| window_sink_for(window))
        });
        #[cfg(test)]
        ide_ssh::secrets::set_vault_dir(data_dir.join(".thoughtworks").join("secrets"));
        #[cfg(not(test))]
        ide_ssh::secrets::set_vault_dir(ide_ssh::secrets::default_user_vault_dir());
        if let Err(error) = ide_store::register_app_dirs(&config_dir, &data_dir) {
            (sink_for)("").emit(ide_core::IdeEvent::Notify {
                level: ide_core::event::NotifyLevel::Error,
                title: "Application database migration failed".into(),
                body: Some(error.to_string()),
            });
            tracing::error!(%error, "application database migration failed; existing files were retained");
        }
        let global_settings = SettingsStore::load(&config_dir, None);
        let ssh = Arc::new(ide_ssh::SshManager::new(data_dir.join("ssh-passwords.json")));
        let migration = ssh.clone();
        runtime.spawn_blocking(move || migration.start_password_migration());
        ssh.set_configs(global_settings.effective().ssh.configs);
        let gateway = Arc::new(ide_gateway::GatewayService::new(config_dir.clone(), data_dir.clone()));
        let gateway_control = Arc::new(gateway::GatewayControl::new());
        let agent_dispatcher = Arc::new(ide_agent::AgentDispatcher::new());
        agent_dispatcher.set_workflow_persist_dir(data_dir.join("workflows"));
        agent_dispatcher.workflows().set_runtime(runtime.clone());
        {
            let gw = gateway.clone();
            let control = gateway_control.clone();
            agent_dispatcher.set_gateway_check(Arc::new(move |manager, provider| {
                control.check_launch(&gw, manager, provider)
            }));
        }
        let agent_secrets = Arc::new(agent_secrets::AgentSecrets::new(&data_dir));
        let reverie = Arc::new(reverie::ReverieService::new(
            data_dir.clone(),
            agent_secrets.get(reverie::SECRET_API_KEY).is_some_and(|k| !k.trim().is_empty()),
        ));
        let boot_override = if cfg!(test) { Some(data_dir.join("boot-services-test")) } else { None };
        let automations = automations::AutomationService::new(&data_dir, boot_override);
        let global_sink = (sink_for)("main");
        let host = Self {
            gateway,
            gateway_control,
            agent_dispatcher,
            reverie,
            plugin_host: RwLock::default(),
            self_weak: Arc::default(),
            local_desktop: false,
            local_database_tunnels: false,
            vcs_providers: Vec::new(),
            subversion: None,
            mcp_executable: Arc::default(),
            mcp_http_endpoint: Arc::default(),
            mcp: Default::default(),
            diagnostics,
            mcp_reports: Default::default(),
            mcp_requests: Default::default(),
            mcp_agent_runs: Default::default(),
            dev_containers_attached: Default::default(),
            mcp_background: Default::default(),
            automations,
            agent_catalogs: Arc::default(),
            trust: std::sync::Arc::new(trust::TrustStore::load(&config_dir, &data_dir)),
            mcp_approvals: Arc::new(trust::McpServerApprovals::load(&data_dir)),
            plugin_approvals: Arc::new(trust::PluginCapabilityApprovals::load(&data_dir)),
            proxy_password: ide_ssh::secrets::SecretFile::new(data_dir.join("proxy-password.json")),
            settings_sync_password: ide_ssh::secrets::SecretFile::new(data_dir.join("settings-sync-password.json")),
            settings_sync_session_password: Mutex::default(),
            jupyter_tokens: ide_ssh::secrets::SecretFile::new(data_dir.join("jupyter-tokens.json")),
            proxy_session_password: Mutex::default(),
            agent_secrets,
            remote: Arc::new(ide_remote::RemoteService::new(ssh.clone(), data_dir.join("remote"))),
            ssh,
            docker_tunnels: Default::default(),
            environment: environment::Environment::new(project_environment, local_data_dir.clone()),
            web: ide_web::WebServer::new(),
            global_settings,
            dependency_versions: Arc::new(ide_workspace::dependencies::VersionCache::new(
                data_dir.join("cache/dependency-versions"),
            )),
            pypi_names: Arc::new(ide_workspace::dependencies::pypi::NameCache::new(data_dir.join("cache"))),
            // Sessions, runs and terminals report to the window that started them (`window_sink`).
            terminals: TerminalManager::new(),
            processes: ProcessManager::new(),
            debugger: {
                // Downloaded .NET symbols and Source Link files; ILSpy for assemblies without.
                ide_dap::set_cache_root(local_data_dir.join("cache"));
                let data = local_data_dir.clone();
                ide_dap::set_decompiler(Box::new(move || ops::assembly::find_ilspycmd(&data)));
                ide_dap::DebugManager::new(languages.clone())
            },
            heap: Arc::new(ide_heap::HeapRegistry::new(ide_heap::snapshots_root(&local_data_dir))),
            heap_windows: Mutex::default(),
            heap_requests: Default::default(),
            rebase_editors: Default::default(),
            java_build: Default::default(),
            java_build_coordinator: Arc::default(),
            metrics_sampler: Default::default(),
            languages,
            syntax,
            config_dir,
            data_dir,
            local_data_dir,
            home_dir: dirs::home_dir(),
            sink_for,
            window_sink_for,
            owner,
            runtime,
            projects: RwLock::default(),
            external_logs: RwLock::default(),
            requests: Arc::default(),
            clone_tasks: Arc::new(clone::CloneTasks::new(global_sink)),
            project_requests: RwLock::default(),
            closing: Default::default(),
            agent_shutdown_reason: parking_lot::Mutex::new(ide_agent::AgentShutdownReason::Quit),
            open_locks: Default::default(),
            wiki: OnceLock::new(),
            agent_context: OnceLock::new(),
            remote_ui_state: project_environment,
            scratch_watcher: Mutex::default(),
            scratch_subscribers: Arc::default(),
        };
        host.apply_proxy();
        host.apply_added_jdks();
        host.apply_git_executable();
        // Before any project starts jdtls; the deleting itself can take a while.
        let unused = ide_sdk::jdtls_workspaces::take_unused(
            &host.local_data_dir,
            ide_sdk::jdtls_workspaces::UNUSED_FOR,
            ide_sdk::jdtls_workspaces::MAX_KEPT,
        );
        if !unused.is_empty() {
            std::thread::spawn(move || ide_sdk::jdtls_workspaces::remove(unused));
        }
        if !cfg!(test) {
            let config_dir = host.config_dir.clone();
            let data_dir = host.data_dir.clone();
            let local_data_dir = host.local_data_dir.clone();
            std::thread::spawn(move || {
                storage_gc::run_startup_maintenance(&config_dir, &data_dir, &local_data_dir);
            });
        }
        ops::agent::move_user_mcp_values(&host);
        host
    }

    /// The tree-sitter grammars (blocks only if start-up warm-up is still running).
    pub fn syntax(&self) -> Arc<Syntax> {
        self.syntax.get_or_init(|| Arc::new(Syntax::new())).clone()
    }

    /// Returns the process-wide watcher for `data_dir/scratches`, creating it lazily once and
    /// fanning disk updates out to every open project instead of spawning one watcher per project.
    pub(crate) fn shared_scratch_watcher(
        &self,
        sink: SharedSink,
        documents: &Arc<ide_workspace::Documents>,
    ) -> Option<Arc<ide_vfs::Watcher>> {
        {
            let mut subs = self.scratch_subscribers.lock();
            subs.retain(|w| w.strong_count() > 0);
            subs.push(Arc::downgrade(documents));
        }
        let mut slot = self.scratch_watcher.lock();
        if let Some(existing) = slot.as_ref() {
            return Some(Arc::clone(existing));
        }
        let dir = self.data_dir.join("scratches");
        std::fs::create_dir_all(&dir).ok()?;
        let subscribers = Arc::clone(&self.scratch_subscribers);
        let watcher = ide_vfs::Watcher::start(
            &dir,
            Vec::new(),
            sink,
            Box::new(move |batch| {
                let changed: Vec<PathBuf> = batch.created.iter().chain(&batch.modified).cloned().collect();
                if changed.is_empty() {
                    return;
                }
                let live: Vec<Arc<ide_workspace::Documents>> = {
                    let mut subs = subscribers.lock();
                    subs.retain(|w| w.strong_count() > 0);
                    subs.iter().filter_map(|w| w.upgrade()).collect()
                };
                for docs in live {
                    docs.on_disk_changed(&changed);
                }
            }),
        )
        .map_err(|e| tracing::warn!("scratches watcher: {e}"))
        .ok()?;
        let shared = Arc::new(watcher);
        *slot = Some(Arc::clone(&shared));
        Some(shared)
    }

    /// Plugin languages or the servers they may start changed (they are part
    /// of [`Self::languages`] and every project's fork): open documents are
    /// detected again and language servers follow their new configuration.
    pub fn plugin_languages_changed(&self) {
        for project in self.projects() {
            project.documents.redetect_languages();
            let lsp = project.lsp.clone();
            self.runtime.spawn(async move { lsp.reconfigure().await });
        }
    }

    /// Publishes the executable of the running built-in MCP service (`None` while it is off).
    pub fn set_mcp_executable(&self, executable: Option<PathBuf>) {
        *self.mcp_executable.write() = executable;
    }

    /// Publishes the live Streamable HTTP endpoint of the running built-in MCP service (`None` while it is off).
    pub fn set_mcp_http_endpoint(&self, endpoint: Option<McpHttpEndpointInfo>) {
        *self.mcp_http_endpoint.write() = endpoint;
    }

    /// Associates the plugin runtime that executes this host's project operations.
    pub fn set_plugin_host(&self, plugins: &Arc<plugins::PluginHost>) {
        *self.plugin_host.write() = Arc::downgrade(plugins);
    }
    pub fn plugin_host(&self) -> Option<Arc<plugins::PluginHost>> {
        self.plugin_host.read().upgrade()
    }

    /// Registers a weak handle to this [`Host`] so in-process bridges can obtain an `Arc<Host>`.
    pub fn register_self(self: &Arc<Self>) {
        *self.self_weak.write() = Arc::downgrade(self);
    }

    /// Every open project (all windows), once each.
    pub fn projects(&self) -> Vec<Arc<Project>> {
        crate::unique(self.projects.read().values().cloned())
    }

    /// Snapshot of all `(window_key, project)` pairs currently open on this host.
    pub fn project_entries(&self) -> Vec<(String, Arc<Project>)> {
        self.projects.read().iter().map(|(w, p)| (w.clone(), p.clone())).collect()
    }

    /// Sorted window keys whose open project root equals `root`.
    pub fn mcp_windows(&self, root: &Path) -> Vec<String> {
        let mut windows: Vec<_> =
            self.projects.read().iter().filter(|(_, p)| p.root == root).map(|(w, _)| w.clone()).collect();
        windows.sort();
        windows
    }

    /// Broadcasts [`IdeEvent::MemoryChanged`] to every open window so Memory Explorer stays
    /// synchronized across all windows whenever any agent or user updates DuckDB shared memory.
    pub fn notify_memory_changed(&self) {
        for project in self.projects() {
            project.sink.emit(ide_core::IdeEvent::MemoryChanged);
        }
    }

    /// Broadcasts [`IdeEvent::ReverieChanged`] to every open window (and settings/welcome sinks)
    /// so ThoughtReverie monitors stay synchronized in real time.
    pub fn notify_reverie_changed(&self) {
        let projects = self.projects();
        if projects.is_empty() {
            (self.sink_for)("").emit(ide_core::IdeEvent::ReverieChanged);
            return;
        }
        for project in projects {
            project.sink.emit(ide_core::IdeEvent::ReverieChanged);
        }
    }

    /// The project of `window` (or of the window owning it).
    pub fn project(&self, window: &str) -> IdeResult<Arc<Project>> {
        self.projects
            .read()
            .get((self.owner)(window))
            .cloned()
            .ok_or_else(|| IdeError::not_found("no project is open in this window"))
    }

    pub fn require_trust(&self, window: &str) -> IdeResult<()> {
        self.project(window)?.require_trust()
    }

    /// [`Self::require_trust`] for IDE-wide toolchain work (SDK detection, tool installs) that
    /// also runs from a window without a project, such as Settings opened from the Welcome
    /// screen: there is no project there to trust.
    pub fn require_trust_if_project(&self, window: &str) -> IdeResult<()> {
        match self.project(window) {
            Ok(project) => project.require_trust(),
            Err(_) => Ok(()),
        }
    }

    /// The window that owns what `window` starts.
    pub fn owner_window<'a>(&self, window: &'a str) -> &'a str {
        (self.owner)(window)
    }

    /// What `window`'s terminals are filed under: its project, which its other windows list
    /// too, or the window itself without one.
    pub fn terminal_key(&self, window: &str) -> String {
        match self.project(window) {
            Ok(p) => p.views.key().to_owned(),
            Err(_) => self.owner_window(window).to_owned(),
        }
    }

    /// Event sink for things `window` starts (debug sessions, runs, terminals): its
    /// project's window-scoped sink, or a sink for that window when no project is open.
    pub fn window_sink(&self, window: &str) -> SharedSink {
        match self.project(window) {
            Ok(p) => p.sink.clone(),
            Err(_) => (self.sink_for)((self.owner)(window)),
        }
    }


    // ---- cancellable requests: the UI allocates ids, `cancel_request` cancels ----

    pub fn begin_request(&self, id: RequestId) -> CancellationToken {
        self.requests.begin(id)
    }

    /// Settings › Tools › Download Mirrors › Use only the configured package registries: nothing
    /// is fetched from public package registries the user's tools weren't pointed at.
    pub fn configured_registries_only(&self) -> bool {
        self.global_settings.effective().tool_downloads.configured_registries_only
    }

    /// Tools › Download sources.
    pub fn tool_downloads(&self) -> ide_core::settings::ToolDownloadSettings {
        self.global_settings.effective().tool_downloads.clone()
    }

    pub fn begin_project_request(&self, window: &str, id: RequestId) -> CancellationToken {
        let token = self.begin_project_read_request(window, id);
        if self.project(window).is_ok_and(|p| !p.is_trusted()) {
            token.cancel();
        }
        token
    }

    /// Read-only work remains cancellable/disposed with its window in restricted projects.
    pub fn begin_project_read_request(&self, window: &str, id: RequestId) -> CancellationToken {
        let token = self.begin_request(id);
        self.project_requests.write().entry(self.owner_window(window).to_owned()).or_default().push(id);
        token
    }

    pub fn end_request(&self, id: RequestId) {
        for ids in self.project_requests.write().values_mut() {
            ids.retain(|entry| *entry != id);
        }
        self.requests.end(id);
    }

    /// Cancels request `id`, also when it has not begun yet (it then starts out cancelled).
    pub fn cancel_request(&self, id: RequestId) {
        self.requests.cancel(id);
    }

    /// The lock an open of `window` holds from its check for the current project to its
    /// insert: two opens racing (a double click, a launch path and a restore) would each start
    /// an index, language servers and watchers, and the second would replace the first unclosed.
    pub(crate) fn opening(&self, window: &str) -> Arc<parking_lot::Mutex<()>> {
        self.open_locks.lock().entry(window.to_owned()).or_default().clone()
    }

    pub(crate) fn insert_project(&self, window: &str, project: Arc<Project>) {
        if !mcp::BackgroundProjects::is_key(window) {
            project.agents.attach_dispatcher(window, self.agent_dispatcher.clone());
            project.agents.attach_context_store(self.agent_context().clone());
            project.agents.attach_wiki(self.wiki().clone());
            self.agent_dispatcher.register(
                window,
                project.root.clone(),
                project.light,
                project.trusted.clone(),
                &project.agents,
            );
        }
        self.projects.write().insert(window.to_owned(), project);
    }
}

impl Host {
    /// Lists the JDKs added by hand (global Settings › SDKs) with the detected ones.
    pub fn apply_added_jdks(&self) {
        let homes = self.global_settings.effective().languages.java.added_jdks;
        ide_sdk::java::set_added_jdks(homes.into_iter().map(PathBuf::from));
    }

    /// Global Settings › Version Control › Git › Path to Git executable, for git started outside
    /// a project's repositories (clone, init, agents, gh, plugins). A project's own value stays
    /// with its repositories ([`Project::repos`]).
    pub fn apply_git_executable(&self) {
        let exe = self.global_settings.read_effective(|s| s.vcs.git.executable.trim().to_owned());
        ide_vcs::set_default_git_executable((!exe.is_empty()).then(|| Path::new(&exe)));
    }

    /// Settings › Version Control › Git › Enable Git integration, as it applies to `window`
    /// (its project's effective value, the global one without a project).
    pub fn git_enabled(&self, window: &str) -> bool {
        match self.project(window) {
            Ok(project) => project.git_enabled(),
            Err(_) => self.global_settings.read_effective(|s| s.vcs.git.enabled),
        }
    }

    /// Fails while Git integration is switched off for `window`: commands that start git
    /// outside the project's repositories (clone, init, an external log) check it first.
    pub fn ensure_git_enabled(&self, window: &str) -> IdeResult<()> {
        if self.git_enabled(window) {
            Ok(())
        } else {
            Err(ide_core::IdeError::unavailable("Git integration is disabled in Settings › Version Control › Git"))
        }
    }
}

