//! Project and application shutdown: detached window closes, kernel/agent cleanup, and exit hooks.

use crate::*;
use std::sync::Arc;

pub(crate) struct DetachedClose {
    pub(crate) root: Option<std::path::PathBuf>,
    pub(crate) handle: std::thread::JoinHandle<()>,
}

pub(crate) struct ShutdownWork {
    pub(crate) notebooks: Vec<Arc<notebook::NotebookService>>,
    pub(crate) bridges: Vec<Arc<kotlin_bridge::KotlinBridge>>,
    pub(crate) lsp: Option<Arc<ide_lsp::LspManager>>,
    pub(crate) debug: Option<(Arc<ide_dap::DebugManager>, String, Option<std::path::PathBuf>)>,
    pub(crate) agents: Vec<Arc<ide_agent::AgentManager>>,
    pub(crate) agent_reason: ide_agent::AgentShutdownReason,
    pub(crate) terminals: Option<ide_terminal::DetachedTerminals>,
    pub(crate) processes: Option<ide_run::DetachedProcessKills>,
    pub(crate) retired: Option<Arc<Project>>,
}

pub(crate) fn roots_overlap(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// How long exit waits for project shutdown before giving up.
pub(crate) const EXIT_SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);


impl Host {
    /// Closes `window`'s project and waits until its language servers, kernels and
    /// debug sessions have shut down. Never call this on the UI event-loop thread:
    /// the shutdown runs on the async runtime, whose workers may themselves be
    /// waiting for the event loop (IPC responses, window queries). Use
    /// [`Self::close_project_detached`] there.
    pub fn close_project(&self, window: &str) {
        if let Some(shutdown) = self.begin_close(window, ide_agent::AgentShutdownReason::WindowClose) {
            self.wait_blocking(shutdown.handle);
        }
    }

    /// Like [`Self::close_project`], but returns once the project is detached from
    /// the window; its workers finish shutting down in the background, and
    /// [`Self::shutdown_notebooks_on_exit`] waits for them before the process exits.
    pub fn close_project_detached(&self, window: &str) {
        self.close_project_detached_with(window, ide_agent::AgentShutdownReason::WindowClose);
    }

    /// Like [`Self::close_project_detached`], recording `reason` on any interrupted agent turn.
    pub fn close_project_detached_with(&self, window: &str, reason: ide_agent::AgentShutdownReason) {
        if let Some(shutdown) = self.begin_close(window, reason) {
            let mut closing = self.closing.lock();
            closing.retain(|entry| !entry.handle.is_finished());
            closing.push(shutdown);
        }
    }

    /// Detaches the project from `window` synchronously so the caller (including the UI
    /// event-loop thread) never blocks on disk I/O or process shutdown, and returns the
    /// background handle that stops its workers, agents, terminals and processes.
    fn begin_close(&self, window: &str, agent_reason: ide_agent::AgentShutdownReason) -> Option<DetachedClose> {
        self.mcp_reports.forget_window(window);
        self.mcp_requests.forget_window(window);
        self.mcp_agent_runs.forget_window(window);
        self.agent_dispatcher.unregister(window);
        self.debugger.forget_breakpoints(self.owner_window(window));
        self.external_logs.write().remove(self.owner_window(window));
        let owner = self.owner_window(window);
        let (project, requests) = {
            // A request registering after the drain must not resolve the old project.
            let mut project_requests = self.project_requests.write();
            let mut projects = self.projects.write();
            (projects.remove(window), project_requests.remove(owner).unwrap_or_default())
        };
        for request in requests {
            self.cancel_request(request);
        }
        // After the cancels: a capture or open still running then discards what it registers.
        ops::heap::close_window_snapshots(self, window);
        let project = project?;
        if project.views.detach(window) {
            self.leave_project(window, &project);
            return None;
        }
        project.closed.cancel();
        if let Some(plugins) = self.plugin_host() {
            if self.windows_for_root(&project.root).is_empty() {
                plugins.project_closed(&project.root, window);
            } else {
                plugins.forget_client(window);
            }
        }
        project.files_events_active.store(false, std::sync::atomic::Ordering::Release);
        project.plugin_diagnostics.close();
        // A project served without a window shares its files with a window whose root lies
        // around or below its own: their diagnostics stay.
        let background = mcp::BackgroundProjects::is_key(window);
        let shared = background
            && self.projects.read().values().any(|other| {
                !other.light && (other.root.starts_with(&project.root) || project.root.starts_with(&other.root))
            });
        // The producers will re-report when a project reopens; until then the snapshot
        // must not answer for files whose project is gone.
        if !shared {
            self.diagnostics.forget_root(&project.root);
        }
        if let Some(plugins) = plugins::editor_plugin_host() {
            plugins.invalidate_client_navigation(&project.root, Some(window), None);
            plugins.set_active_file(window, None, None);
        }
        if !project.light {
            self.environment.project_closed();
            if self.windows_for_root(&project.root).is_empty() {
                self.environment.direnv_closed(&project.root);
                crate::github_auth::clear_project_env(&project);
            }
        }
        if let Some(bridge) = &project.kotlin_bridge {
            bridge.stop();
        }
        if let Some(phpstan) = &project.phpstan {
            phpstan.stop();
        }
        if let Some(swiftlint) = &project.swiftlint {
            swiftlint.stop();
        }
        if let Some(watch) = &project.tsc_watch {
            watch.stop();
        }
        project.documents.clear_workspace_edit_history();
        project.flutter.stop();
        project.devtools.stop();
        project.widget_preview.stop();
        project.notebooks.stop_admission();
        // Detach runs and terminals synchronously so a new project opened in the same window
        // never collides with them, then terminate them and shut down agents on the background thread.
        let processes = self.processes.detach_project_kills(&project.root);
        let mut terminals = self.terminals.detach_key(project.views.key());
        terminals.extend(self.terminals.detach_key(self.owner_window(window)));
        let root = (!project.light).then(|| project.root.clone());
        let shutdown_agents = if !project.light
            && self.automations.retain_on_window_close(self, &project.root, &project.agents, agent_reason)
        {
            // Keep internal automation watchers/peer bridges subscribed while dropping UI sinks.
            project.agents.detach_ui_sinks();
            Vec::new()
        } else {
            project.agents.detach_sinks();
            vec![project.agents.clone()]
        };
        let handle = self.spawn_project_shutdown(ShutdownWork {
            notebooks: vec![project.notebooks.clone()],
            bridges: project.kotlin_bridge.iter().cloned().collect(),
            lsp: Some(project.lsp.clone()),
            // Debug sessions under the root belong to windows: a project served without one starts none.
            debug: Some((self.debugger.clone(), window.to_owned(), (!background).then(|| project.root.clone()))),
            agents: shutdown_agents,
            agent_reason,
            terminals: Some(terminals),
            processes: Some(processes),
            retired: Some(project),
        });
        Some(DetachedClose { root, handle })
    }

    /// `window` stops showing `project`, which stays open in its other windows: what the window
    /// watched stops reaching it, what it started keeps running.
    fn leave_project(&self, window: &str, project: &Project) {
        if let Some(plugins) = self.plugin_host() {
            plugins.forget_client(window);
        }
        if let Some(plugins) = plugins::editor_plugin_host() {
            plugins.invalidate_client_navigation(&project.root, Some(window), None);
            plugins.set_active_file(window, None, None);
        }
        self.terminals.drop_viewer(window);
        // What the window started for itself (a plugin's PTYs) ends with its view.
        let own = self.terminals.detach_key(window);
        if !own.is_empty() {
            std::thread::spawn(move || own.terminate());
        }
        // Its agent views (`ops::agent::subscriber_key`).
        for subscriber in project.agents.subscribers() {
            if subscriber == window || subscriber.strip_prefix(window).is_some_and(|rest| rest.starts_with('/')) {
                self.automations.unsubscribe_window_extras(&subscriber);
                project.agents.unsubscribe(&subscriber);
            }
        }
        tracing::info!(window, root = %project.root.display(), "window left a project open elsewhere");
    }

    /// Project/window destruction must finish owned kernel and agent cleanup, not enqueue
    /// work which can be lost as the desktop runtime exits: the returned thread is
    /// joined by the closer or, for a detached close, before exit.
    fn spawn_project_shutdown(&self, work: ShutdownWork) -> std::thread::JoinHandle<()> {
        for bridge in &work.bridges {
            bridge.stop();
        }
        for service in &work.notebooks {
            service.stop_admission();
        }
        let runtime = self.runtime.clone();
        std::thread::spawn(move || {
            if let Some(processes) = work.processes {
                processes.kill();
            }
            if let Some(terminals) = work.terminals {
                terminals.terminate();
            }
            let agents = (!work.agents.is_empty()).then(|| {
                let agents = work.agents;
                let reason = work.agent_reason;
                std::thread::spawn(move || {
                    for manager in agents {
                        manager.shutdown_with(reason);
                    }
                })
            });
            // Dropping the project stops its file watcher and index worker, which first finish the
            // batch they are applying (many file events while a build writes its output), so it
            // isn't done on the closing caller's thread (the UI thread for a window close).
            let retired = work.retired.map(|project| std::thread::spawn(move || drop(project)));
            runtime.block_on(async move {
                for bridge in work.bridges {
                    bridge.shutdown().await;
                }
                for service in work.notebooks {
                    service.shutdown().await;
                }
                if let Some(lsp) = work.lsp {
                    lsp.shutdown_all().await;
                }
                if let Some((debug, key, root)) = work.debug {
                    debug.stop_key(&key).await;
                    if let Some(root) = root {
                        debug.stop_under(&root).await;
                    }
                }
            });
            if let Some(agents) = agents {
                let _ = agents.join();
            }
            if let Some(retired) = retired {
                let _ = retired.join();
            }
            // The project's buffers, index and caches are dropped: hand their pages back.
            ide_core::memory::release_free_pages_soon();
        })
    }

    /// Waits for every detached close to finish.
    #[cfg(test)]
    pub(crate) fn wait_detached_closes(&self) {
        let pending: Vec<_> = self.closing.lock().drain(..).collect();
        for shutdown in pending {
            self.wait_blocking(shutdown.handle);
        }
    }

    /// Waits only for detached closes whose root overlaps `root`, so opening an unrelated project
    /// never blocks on another project's background shutdown.
    pub(crate) fn wait_detached_closes_for(&self, root: &std::path::Path) {
        let matching = {
            let mut closing = self.closing.lock();
            closing.retain(|entry| !entry.handle.is_finished());
            let mut wait = Vec::new();
            let mut keep = Vec::new();
            for entry in closing.drain(..) {
                if entry.root.as_deref().is_some_and(|other| roots_overlap(other, root)) {
                    wait.push(entry.handle);
                } else {
                    keep.push(entry);
                }
            }
            *closing = keep;
            wait
        };
        for handle in matching {
            self.wait_blocking(handle);
        }
    }

    fn wait_blocking(&self, shutdown: std::thread::JoinHandle<()>) {
        Self::in_place(move || {
            if let Err(error) = shutdown.join() {
                tracing::error!("project shutdown thread failed: {error:?}");
            }
        });
    }

    /// Runs blocking work on this thread. On a worker of a multi-thread runtime the
    /// runtime is told first, so the worker's other tasks move to another thread.
    pub(crate) fn in_place<T>(work: impl FnOnce() -> T) -> T {
        if tokio::runtime::Handle::try_current()
            .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(work)
        } else {
            work()
        }
    }

    /// Called before the desktop runtime exits, including update/restart exits, on
    /// the event-loop thread: waits for detached closes and the open projects'
    /// kernels and agents, but no longer than [`EXIT_SHUTDOWN_WAIT`], so a runtime worker
    /// stuck on the event loop cannot keep the process from exiting.
    pub fn shutdown_notebooks_on_exit(&self) {
        self.shutdown_notebooks_on_exit_with(ide_agent::AgentShutdownReason::Quit);
    }

    pub fn shutdown_notebooks_on_exit_with(&self, agent_reason: ide_agent::AgentShutdownReason) {
        self.automations.stop();
        let projects = self.projects();
        let mut pending: Vec<_> = self.closing.lock().drain(..).map(|entry| entry.handle).collect();
        if !projects.is_empty() {
            pending.push(self.spawn_project_shutdown(ShutdownWork {
                notebooks: projects.iter().map(|project| project.notebooks.clone()).collect(),
                bridges: projects.iter().filter_map(|project| project.kotlin_bridge.clone()).collect(),
                lsp: None,
                debug: None,
                agents: projects.iter().map(|project| project.agents.clone()).collect(),
                agent_reason,
                terminals: None,
                processes: None,
                retired: None,
            }));
        }
        let deadline = std::time::Instant::now() + EXIT_SHUTDOWN_WAIT;
        while pending.iter().any(|handle| !handle.is_finished()) {
            if std::time::Instant::now() >= deadline {
                tracing::warn!("project shutdown did not finish within {EXIT_SHUTDOWN_WAIT:?}; exiting anyway");
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        for handle in pending {
            if let Err(error) = handle.join() {
                tracing::error!("project shutdown thread failed: {error:?}");
            }
        }
        storage_gc::checkpoint_stores_on_exit(
            &self.config_dir,
            self.agent_context.get().map(|repo| repo.store()),
        );
    }

    /// Called on desktop exit: kills the runs and terminal shells still alive. Closing a
    /// window stops what it started, but a quit from the Dock, the app menu or a logout
    /// exits without closing the windows, and the process trees would outlive the app.
    pub fn stop_processes_on_exit(&self) {
        self.processes.kill_all();
        self.terminals.kill_all();
        self.java_build.servers.shutdown();
        ide_agent::shutdown_shared_servers();
        for project in self.projects() {
            project.flutter.kill();
            project.devtools.kill();
            project.widget_preview.kill();
        }
    }

    /// Called before desktop exit, which may bypass document destructors.
    pub fn clear_workspace_edit_history_on_exit(&self) {
        for project in self.projects() {
            project.documents.clear_workspace_edit_history();
        }
    }

    /// Clients of a persistent server left: `gone` names their windows, `connected` the windows
    /// of clients still connected, and `last` says no client is left. Their windows stay open
    /// for them to come back to; what they were shown is dropped, and a project no connected
    /// client shows releases its clean documents (unsaved edits stay).
    pub fn clients_left(&self, gone: &dyn Fn(&str) -> bool, connected: &dyn Fn(&str) -> bool, last: bool) {
        let windows: Vec<String> = self.projects.read().keys().filter(|w| gone(w)).cloned().collect();
        for window in &windows {
            self.mcp_reports.forget_window(window);
            self.mcp_requests.forget_window(window);
            for request in self.project_requests.write().remove(self.owner_window(window)).unwrap_or_default() {
                self.cancel_request(request);
            }
            self.terminals.drop_viewer(window);
        }
        if last {
            self.terminals.detach_output();
            self.processes.detach_output();
        }
        for project in self.projects() {
            if !project.views.windows().iter().any(|w| connected(w)) {
                project.documents.release_client_refs();
            }
        }
    }

    /// Stops what this host started: heap snapshots, notebook kernels, language servers, agents,
    /// runs and terminals.
    /// For a process that exits without dropping the host (the remote server).
    pub async fn shutdown(&self) {
        ide_agent::shutdown_shared_servers();
        if let Err(error) = self.gateway.stop().await {
            tracing::warn!(%error, "gateway shutdown");
        }
        // A capture's dump may hold secrets from the debuggee's memory: delete it before exiting.
        ops::heap::shutdown(self).await;
        self.environment.shutdown();
        self.processes.kill_all();
        self.terminals.kill_all();
        self.java_build.servers.shutdown();
        let projects = crate::unique(self.projects.write().drain().map(|(_, p)| p));
        for project in &projects {
            project.closed.cancel();
            project.files_events_active.store(false, std::sync::atomic::Ordering::Release);
            project.flutter.kill();
            project.devtools.kill();
            project.widget_preview.kill();
        }
        for project in &projects {
            project.plugin_diagnostics.close();
            if let Some(bridge) = &project.kotlin_bridge {
                bridge.stop();
            }
            if let Some(phpstan) = &project.phpstan {
                phpstan.stop();
            }
            if let Some(swiftlint) = &project.swiftlint {
                swiftlint.stop();
            }
            if let Some(watch) = &project.tsc_watch {
                watch.stop();
            }
            project.documents.clear_workspace_edit_history();
            project.notebooks.stop_admission();
            let reason = *self.agent_shutdown_reason.lock();
            project.agents.shutdown_with(reason);
        }
        // Kernel cleanup owns its interrupt/termination/reaping deadlines. An
        // outer LSP timeout must never abort it before owned children are reaped.
        for project in &projects {
            if let Some(bridge) = &project.kotlin_bridge {
                bridge.shutdown().await;
            }
            project.notebooks.shutdown().await;
        }
        let stop_language_servers = async {
            for project in &projects {
                project.lsp.shutdown_all().await;
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(10), stop_language_servers).await.is_err() {
            tracing::warn!("language servers did not shut down in time");
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn detached_close_releases_the_project_before_a_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(temp.path()).unwrap();
        let root = base.join("project");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        let host = Host::new(HostConfig {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
            local_data_dir: base.join("local"),
            languages: Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
            syntax: Arc::default(),
            sink_for: Box::new(|_| Arc::new(|_| {})),
            owner: |w| w,
            runtime: tokio::runtime::Handle::current(),
            project_environment: false,
        });
        let project = Arc::downgrade(&host.open_project("main", &root).unwrap());
        host.close_project_detached("main");
        assert!(host.project("main").is_err());
        // The project (its file watcher and index database) is dropped off the closing thread, but
        // before opening a project waits out the close.
        host.wait_detached_closes();
        assert!(project.upgrade().is_none(), "the closed project is dropped");
        host.open_project("main", &root).unwrap();
        host.close_project("main");
    }
}
