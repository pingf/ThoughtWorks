//! Cross-window multi-agent dispatcher for ThoughtWorker orchestration.
//!
//! Each open IDE window owns its own [`AgentManager`] bound to its project root.
//! `Host` creates a single shared [`AgentDispatcher`] and registers every open
//! window's manager into it (via [`Weak<AgentManager>`], so closed windows are
//! never kept alive). ThoughtWorker — whether powered by built-in `ThoughtEngine`
//! or an external CLI engine via the IDE MCP server — as well as the Multi-Agent
//! panel can use this dispatcher to discover open windows, spawn workers in
//! specific windows, dispatch prompts, wait concurrently across windows, stop
//! tasks, read outputs, and relay messages between agents in different windows.

use crate::AgentManager;
use crate::model::{AgentEntry, AgentEvent, AgentPrompt, AgentProvider, AgentStatus, AgentTask, NewAgentTask};
use crate::workflow::{ThoughtDispatchPolicy, WorkflowManager};
use ide_core::{CancellationToken, IdeError, IdeResult, IpcPath};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_DISPATCH_LOG: usize = 100;

/// Optional host-supplied check run before spawning or prompting a provider in a target manager
/// (e.g. verifying that a bound Model Gateway is running).
pub type GatewayCheckHook = Arc<dyn Fn(&AgentManager, &str) -> IdeResult<()> + Send + Sync>;

/// Snapshot of one open IDE window known to the [`AgentDispatcher`].
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DispatchedWindow {
    /// Window label (e.g. `"main"`, `"project-2"`).
    pub window: String,
    /// Display name of the open project folder.
    pub project_name: String,
    /// Canonical project root path.
    pub project_root: IpcPath,
    /// Whether this entry is the caller's own window.
    pub current: bool,
    /// Whether the project in this window is trusted for execution.
    pub trusted: bool,
    /// Whether this window is a LightEdit window without a full project.
    pub light: bool,
    /// Non-archived agent tasks currently in this window.
    pub active_tasks: u32,
    /// Tasks currently starting, running, or waiting for input in this window.
    pub busy_tasks: u32,
    /// Installed agent providers available in this window.
    pub installed_providers: u32,
}

/// An agent task paired with the open window that owns it.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DispatchedTask {
    pub window: String,
    pub project_name: String,
    pub project_root: IpcPath,
    pub current: bool,
    pub task: AgentTask,
}

/// Kind of cross-window (or orchestrated) dispatcher event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DispatchAction {
    Spawn,
    Dispatch,
    Relay,
    Stop,
}

/// Recorded coordination event for observability in ThoughtWorker and the Multi-Agent UI.
#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DispatchLogEntry {
    pub id: String,
    pub kind: DispatchAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_task_id: Option<String>,
    pub from_label: String,
    pub to_window: String,
    pub to_project: String,
    pub to_task_id: String,
    pub to_label: String,
    pub preview: String,
    pub at_ms: f64,
}

/// Result of waiting for a single task (possibly owned by another window) to finish its turn.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitTaskResult {
    pub window: String,
    pub project_name: String,
    pub project_root: String,
    pub task_id: String,
    pub provider: Option<String>,
    pub title: Option<String>,
    pub status: Option<AgentStatus>,
    pub error: Option<String>,
    pub completed: bool,
    pub reply: Option<String>,
    pub entries: Vec<AgentEntry>,
}

struct WindowEntry {
    window: String,
    project_name: String,
    project_root: PathBuf,
    light: bool,
    trusted: Arc<AtomicBool>,
    manager: Weak<AgentManager>,
}

/// Live resolved window handle returned internally by [`AgentDispatcher`].
pub struct ResolvedWindow {
    pub window: String,
    pub project_name: String,
    pub project_root: PathBuf,
    pub light: bool,
    pub trusted: Arc<AtomicBool>,
    pub manager: Arc<AgentManager>,
}

impl ResolvedWindow {
    pub fn is_trusted(&self) -> bool {
        self.trusted.load(Ordering::Acquire)
    }

    pub fn require_trust(&self) -> IdeResult<()> {
        if self.is_trusted() {
            Ok(())
        } else {
            Err(IdeError::unavailable(format!(
                "Window `{}` ({}) is in Restricted Mode. Trust the project in that window before dispatching agents.",
                self.window, self.project_name
            )))
        }
    }

    pub fn snapshot(&self, current_window: Option<&str>) -> DispatchedWindow {
        let tasks = self.manager.list_tasks();
        let mut active_tasks = 0u32;
        let mut busy_tasks = 0u32;
        for t in &tasks {
            if t.status != AgentStatus::Archived {
                active_tasks += 1;
            }
            if matches!(t.status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput) {
                busy_tasks += 1;
            }
        }
        let installed_providers = self.manager.providers().into_iter().filter(|p| p.installed).count() as u32;
        DispatchedWindow {
            window: self.window.clone(),
            project_name: self.project_name.clone(),
            project_root: self.project_root.clone().into(),
            current: current_window == Some(self.window.as_str()),
            trusted: self.is_trusted(),
            light: self.light,
            active_tasks,
            busy_tasks,
            installed_providers,
        }
    }
}

/// Shared host-level dispatcher coordinating agents across all open IDE windows.
#[derive(Default)]
pub struct AgentDispatcher {
    windows: RwLock<HashMap<String, WindowEntry>>,
    gateway_check: RwLock<Option<GatewayCheckHook>>,
    log: Mutex<VecDeque<DispatchLogEntry>>,
    workflows: Arc<WorkflowManager>,
}

impl AgentDispatcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the host-level graph state machine manager for ThoughtWorker workflows.
    pub fn workflows(&self) -> &Arc<WorkflowManager> {
        &self.workflows
    }

    /// Configures persistence directory for planned/executed workflow graphs.
    pub fn set_workflow_persist_dir(&self, dir: PathBuf) {
        self.workflows.set_persist_dir(dir);
    }

    /// Emits an [`AgentEvent`] to the window owning `task_id` (used by workflow graph updates).
    pub fn emit_to_task_owner(&self, task_id: &str, preferred_window: Option<&str>, event: AgentEvent) {
        if let Ok((win, _)) = self.resolve_task(task_id, preferred_window, preferred_window) {
            win.manager.emit_event(event);
            return;
        }
        if let Some(w) = preferred_window
            && let Ok(win) = self.resolve_window(Some(w), None)
        {
            win.manager.emit_event(event);
        }
    }

    /// Resolves the [`ThoughtDispatchPolicy`] configured on an orchestrator task (if any).
    pub fn task_dispatch_policy(&self, task_id: &str, preferred_window: Option<&str>) -> Option<ThoughtDispatchPolicy> {
        let (win, _) = self.resolve_task(task_id, preferred_window, preferred_window).ok()?;
        win.manager.task_dispatch_policy(task_id)
    }

    /// Lists `(id, name)` of installed providers in the resolved window.
    pub fn installed_provider_pairs(&self, window: Option<&str>) -> Vec<(String, String)> {
        self.list_providers(window, window)
            .map(|(_, ps)| {
                ps.into_iter()
                    .filter(|p| p.installed && p.id != crate::thought_agent::PROVIDER_ID)
                    .map(|p| (p.id, p.name))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Configures a host-level check run before spawning or prompting an agent provider.
    pub fn set_gateway_check(&self, hook: GatewayCheckHook) {
        *self.gateway_check.write() = Some(hook);
    }

    /// Registers (or replaces) an open window's [`AgentManager`].
    pub fn register(
        &self,
        window: impl Into<String>,
        project_root: PathBuf,
        light: bool,
        trusted: Arc<AtomicBool>,
        manager: &Arc<AgentManager>,
    ) {
        let window = window.into();
        let canonical = dunce::canonicalize(&project_root).unwrap_or(project_root);
        let project_name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| canonical.to_string_lossy().into_owned());
        let mut map = self.windows.write();
        map.retain(|_, entry| entry.manager.strong_count() > 0);
        map.insert(
            window.clone(),
            WindowEntry {
                window,
                project_name,
                project_root: canonical,
                light,
                trusted,
                manager: Arc::downgrade(manager),
            },
        );
    }

    /// Removes a closing window from the dispatcher.
    pub fn unregister(&self, window: &str) {
        self.windows.write().remove(window);
    }

    fn live_windows(&self) -> Vec<ResolvedWindow> {
        let mut live = Vec::new();
        let mut dead = Vec::new();
        {
            let map = self.windows.read();
            for (key, entry) in map.iter() {
                if let Some(manager) = entry.manager.upgrade() {
                    live.push(ResolvedWindow {
                        window: entry.window.clone(),
                        project_name: entry.project_name.clone(),
                        project_root: entry.project_root.clone(),
                        light: entry.light,
                        trusted: entry.trusted.clone(),
                        manager,
                    });
                } else {
                    dead.push(key.clone());
                }
            }
        }
        if !dead.is_empty() {
            let mut map = self.windows.write();
            for key in dead {
                if map.get(&key).is_some_and(|e| e.manager.strong_count() == 0) {
                    map.remove(&key);
                }
            }
        }
        live.sort_by(|a, b| a.window.cmp(&b.window));
        live
    }

    fn check_gateway(&self, manager: &AgentManager, provider: &str) -> IdeResult<()> {
        if let Some(hook) = self.gateway_check.read().clone() {
            hook(manager, provider)?;
        }
        Ok(())
    }

    fn record_log(&self, entry: DispatchLogEntry) {
        let mut log = self.log.lock();
        log.push_front(entry);
        while log.len() > MAX_DISPATCH_LOG {
            log.pop_back();
        }
    }

    /// Returns recent dispatcher coordination entries, newest first.
    pub fn recent_log(&self, limit: usize) -> Vec<DispatchLogEntry> {
        let cap = limit.clamp(1, MAX_DISPATCH_LOG);
        self.log.lock().iter().take(cap).cloned().collect()
    }

    /// Lists all live windows registered in the dispatcher, current window first.
    pub fn list_windows(&self, current_window: Option<&str>) -> Vec<DispatchedWindow> {
        let mut out: Vec<DispatchedWindow> = self
            .live_windows()
            .into_iter()
            .map(|w| w.snapshot(current_window))
            .filter(|w| !w.light || w.current || w.active_tasks > 0)
            .collect();
        out.sort_by(|a, b| b.current.cmp(&a.current).then_with(|| a.window.cmp(&b.window)));
        out
    }

    /// Finds the live [`ResolvedWindow`] whose [`AgentManager`] owns swarm `swarm_id`.
    pub fn swarm_home_window(&self, swarm_id: &str) -> Option<ResolvedWindow> {
        self.live_windows().into_iter().find(|w| w.manager.has_swarm(swarm_id))
    }

    /// Finds the live [`AgentManager`] that owns swarm `swarm_id` (used for cross-window MCP routing).
    pub fn swarm_home(&self, swarm_id: &str) -> Option<Arc<AgentManager>> {
        self.swarm_home_window(swarm_id).map(|w| w.manager)
    }

    /// Resolves a window selector (label, canonical project root, or unique project name).
    /// When `selector` is `None` or empty, selects `default_window` (or the sole open window).
    pub fn resolve_window(&self, selector: Option<&str>, default_window: Option<&str>) -> IdeResult<ResolvedWindow> {
        let live = self.live_windows();
        if live.is_empty() {
            return Err(IdeError::not_found("no open IDE windows are registered in the agent dispatcher"));
        }
        let raw = selector.map(str::trim).filter(|s| !s.is_empty());
        let Some(sel) = raw else {
            if let Some(def) = default_window
                && let Some(found) = live.into_iter().find(|w| w.window == def)
            {
                return Ok(found);
            }
            let live = self.live_windows();
            if live.len() == 1 {
                return Ok(live.into_iter().next().unwrap());
            }
            return Err(IdeError::invalid(
                "multiple windows are open; specify `window` (label, project name, or project path)",
            ));
        };

        // 1. Exact window label match.
        if let Some(found) = live.iter().position(|w| w.window == sel) {
            return Ok(live.into_iter().nth(found).unwrap());
        }

        // 2. Exact canonical project root match.
        let sel_path = dunce::canonicalize(Path::new(sel)).unwrap_or_else(|_| PathBuf::from(sel));
        let root_matches: Vec<usize> = live
            .iter()
            .enumerate()
            .filter(|(_, w)| w.project_root == sel_path || w.project_root.to_string_lossy() == sel)
            .map(|(i, _)| i)
            .collect();
        if root_matches.len() == 1 {
            return Ok(live.into_iter().nth(root_matches[0]).unwrap());
        }
        if root_matches.len() > 1 {
            let labels: Vec<String> = root_matches.iter().map(|&i| live[i].window.clone()).collect();
            return Err(IdeError::invalid(format!(
                "project root `{sel}` is open in multiple windows ({}); specify the exact window label",
                labels.join(", ")
            )));
        }

        // 3. Unique case-insensitive project name match.
        let name_matches: Vec<usize> = live
            .iter()
            .enumerate()
            .filter(|(_, w)| w.project_name.eq_ignore_ascii_case(sel))
            .map(|(i, _)| i)
            .collect();
        if name_matches.len() == 1 {
            return Ok(live.into_iter().nth(name_matches[0]).unwrap());
        }
        if name_matches.len() > 1 {
            let choices: Vec<String> = name_matches
                .iter()
                .map(|&i| format!("`{}` ({})", live[i].window, live[i].project_root.display()))
                .collect();
            return Err(IdeError::invalid(format!(
                "project name `{sel}` matches multiple open windows: {}; specify the window label",
                choices.join(", ")
            )));
        }

        let available: Vec<String> =
            live.iter().map(|w| format!("`{}` ({})", w.window, w.project_name)).collect();
        Err(IdeError::not_found(format!(
            "window `{sel}` not found; open windows: {}",
            available.join(", ")
        )))
    }

    /// Resolves `task_id`, checking `window_hint` if given, otherwise checking `default_window`
    /// first and falling back across all open windows.
    pub fn resolve_task(
        &self,
        task_id: &str,
        window_hint: Option<&str>,
        default_window: Option<&str>,
    ) -> IdeResult<(ResolvedWindow, AgentTask)> {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return Err(IdeError::invalid("taskId is required"));
        }
        if let Some(hint) = window_hint.map(str::trim).filter(|s| !s.is_empty()) {
            let win = self.resolve_window(Some(hint), default_window)?;
            let task = win
                .manager
                .list_tasks()
                .into_iter()
                .find(|t| t.id == task_id)
                .ok_or_else(|| {
                    IdeError::not_found(format!(
                        "agent task `{task_id}` not found in window `{}` ({})",
                        win.window, win.project_name
                    ))
                })?;
            return Ok((win, task));
        }

        let mut live = self.live_windows();
        // Prioritize default_window first so local tasks resolve immediately.
        if let Some(def) = default_window
            && let Some(pos) = live.iter().position(|w| w.window == def)
        {
            let first = live.remove(pos);
            if let Some(task) = first.manager.list_tasks().into_iter().find(|t| t.id == task_id) {
                return Ok((first, task));
            }
        }

        let mut matches: Vec<(ResolvedWindow, AgentTask)> = Vec::new();
        for win in live {
            if let Some(task) = win.manager.list_tasks().into_iter().find(|t| t.id == task_id) {
                matches.push((win, task));
            }
        }
        match matches.len() {
            0 => Err(IdeError::not_found(format!("agent task `{task_id}` not found in any open window"))),
            1 => Ok(matches.into_iter().next().unwrap()),
            _ => {
                let labels: Vec<String> =
                    matches.iter().map(|(w, _)| format!("`{}` ({})", w.window, w.project_name)).collect();
                Err(IdeError::invalid(format!(
                    "agent task `{task_id}` exists in multiple windows ({}); specify `window`",
                    labels.join(", ")
                )))
            }
        }
    }

    /// Lists providers configured in `window` (defaults to `default_window`).
    pub fn list_providers(
        &self,
        window: Option<&str>,
        default_window: Option<&str>,
    ) -> IdeResult<(DispatchedWindow, Vec<AgentProvider>)> {
        let win = self.resolve_window(window, default_window)?;
        let snapshot = win.snapshot(default_window);
        let providers = win.manager.providers();
        Ok((snapshot, providers))
    }

    /// Lists tasks in one window or across all open windows.
    ///
    /// When `window` is `"all"` or `"*"` (or `None` with `all_windows == true`), tasks from every
    /// registered window are returned, ordered with the caller's window first and then by recency.
    pub fn list_tasks(
        &self,
        window: Option<&str>,
        default_window: Option<&str>,
        all_windows: bool,
        provider_filter: Option<&str>,
        status_filter: Option<&str>,
        include_archived: bool,
    ) -> IdeResult<Vec<DispatchedTask>> {
        let raw_window = window.map(str::trim).filter(|s| !s.is_empty());
        let query_all = matches!(raw_window, Some("all" | "*")) || (raw_window.is_none() && all_windows);
        let targets = if query_all {
            self.live_windows()
        } else {
            vec![self.resolve_window(raw_window, default_window)?]
        };

        let mut out = Vec::new();
        for win in targets {
            let current = default_window == Some(win.window.as_str());
            for task in win.manager.list_tasks() {
                if !include_archived && task.status == AgentStatus::Archived {
                    continue;
                }
                if let Some(pf) = provider_filter.filter(|s| !s.trim().is_empty())
                    && !task.provider.eq_ignore_ascii_case(pf)
                {
                    continue;
                }
                if let Some(sf) = status_filter.filter(|s| !s.trim().is_empty()) {
                    let s = serde_json::to_value(task.status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default();
                    if !s.eq_ignore_ascii_case(sf) {
                        continue;
                    }
                }
                out.push(DispatchedTask {
                    window: win.window.clone(),
                    project_name: win.project_name.clone(),
                    project_root: win.project_root.clone().into(),
                    current,
                    task,
                });
            }
        }
        out.sort_by(|a, b| {
            b.current
                .cmp(&a.current)
                .then_with(|| b.task.updated_ms.total_cmp(&a.task.updated_ms))
                .then_with(|| a.window.cmp(&b.window))
        });
        Ok(out)
    }

    /// Spawns a hidden background task (e.g. ThoughtReverie AgentProxy) in `target_window`
    /// without emitting UI task/entry events or writing to the public dispatcher log.
    pub async fn spawn_hidden(
        &self,
        target_window: Option<&str>,
        default_window: Option<&str>,
        req: NewAgentTask,
    ) -> IdeResult<(ResolvedWindow, AgentTask)> {
        let win = self.resolve_window(target_window, default_window)?;
        win.require_trust()?;
        self.check_gateway(&win.manager, &req.provider)?;
        let task = win.manager.create_hidden(req).await?;
        Ok((win, task))
    }

    /// Collects live in-memory unarchived sessions across every open trusted window.
    pub fn live_unarchived_sessions(&self, since_ms: f64) -> Vec<ide_store::sessions::CrossProjectTaskRow> {
        let mut out = Vec::new();
        for win in self.live_windows() {
            if win.light || !win.is_trusted() {
                continue;
            }
            out.extend(win.manager.live_unarchived_sessions(since_ms));
        }
        out
    }

    /// Spawns a new agent task in `target_window` (defaults to `default_window`).
    pub async fn spawn(
        &self,
        target_window: Option<&str>,
        default_window: Option<&str>,
        from_window: Option<&str>,
        from_label: Option<&str>,
        req: NewAgentTask,
    ) -> IdeResult<(DispatchedWindow, AgentTask)> {
        let win = self.resolve_window(target_window, default_window)?;
        win.require_trust()?;
        self.check_gateway(&win.manager, &req.provider)?;
        let preview = truncate_chars(req.prompt.text.trim(), 160);
        let task = win.manager.create(req).await?;
        let snapshot = win.snapshot(default_window);
        let source_project = from_window.and_then(|w| self.resolve_window(Some(w), None).ok().map(|rw| rw.project_name));
        self.record_log(DispatchLogEntry {
            id: uuid::Uuid::new_v4().to_string(),
            kind: DispatchAction::Spawn,
            from_window: from_window.map(str::to_owned),
            from_project: source_project,
            from_task_id: None,
            from_label: from_label.filter(|s| !s.trim().is_empty()).unwrap_or("ThoughtWorker").to_owned(),
            to_window: win.window.clone(),
            to_project: win.project_name.clone(),
            to_task_id: task.id.clone(),
            to_label: format!("{} ({})", task.title, task.provider),
            preview,
            at_ms: now_ms(),
        });
        Ok((snapshot, task))
    }

    /// Dispatches a follow-up prompt to an existing agent task (auto-routing across open windows).
    pub async fn dispatch(
        &self,
        task_id: &str,
        target_window: Option<&str>,
        default_window: Option<&str>,
        from_window: Option<&str>,
        from_label: Option<&str>,
        prompt: AgentPrompt,
        now: bool,
    ) -> IdeResult<(DispatchedWindow, AgentTask)> {
        let (win, task) = self.resolve_task(task_id, target_window, default_window)?;
        win.require_trust()?;
        self.check_gateway(&win.manager, &task.provider)?;
        let preview = truncate_chars(prompt.text.trim(), 160);
        win.manager.prompt(&task.id, prompt, now).await?;
        let updated = win.manager.list_tasks().into_iter().find(|t| t.id == task.id).unwrap_or(task);
        let snapshot = win.snapshot(default_window);
        let source_project = from_window.and_then(|w| self.resolve_window(Some(w), None).ok().map(|rw| rw.project_name));
        self.record_log(DispatchLogEntry {
            id: uuid::Uuid::new_v4().to_string(),
            kind: DispatchAction::Dispatch,
            from_window: from_window.map(str::to_owned),
            from_project: source_project,
            from_task_id: None,
            from_label: from_label.filter(|s| !s.trim().is_empty()).unwrap_or("ThoughtWorker").to_owned(),
            to_window: win.window.clone(),
            to_project: win.project_name.clone(),
            to_task_id: updated.id.clone(),
            to_label: format!("{} ({})", updated.title, updated.provider),
            preview,
            at_ms: now_ms(),
        });
        Ok((snapshot, updated))
    }

    /// Relays a message from a source agent/window to a target agent task (potentially in another window).
    #[allow(clippy::too_many_arguments)]
    pub async fn relay(
        &self,
        to_task_id: &str,
        to_window: Option<&str>,
        from_task_id: Option<&str>,
        from_window: Option<&str>,
        from_name: Option<&str>,
        default_window: Option<&str>,
        message: &str,
        now: bool,
    ) -> IdeResult<(DispatchedWindow, AgentTask, DispatchLogEntry)> {
        if message.trim().is_empty() {
            return Err(IdeError::invalid("message must not be empty"));
        }
        let (target_win, target_task) = self.resolve_task(to_task_id, to_window, default_window)?;
        target_win.require_trust()?;
        self.check_gateway(&target_win.manager, &target_task.provider)?;

        let resolved_source = from_task_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|id| self.resolve_task(id, from_window, default_window).ok());

        let (src_win_label, src_project, src_task_id, sender_label) = if let Some((sw, st)) = resolved_source {
            let base = from_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{} ({})", st.title, st.provider));
            let qualified = if sw.window != target_win.window {
                format!("[{}] {base}", sw.project_name)
            } else {
                base
            };
            (Some(sw.window), Some(sw.project_name), Some(st.id), qualified)
        } else {
            let sw = from_window
                .or(default_window)
                .and_then(|w| self.resolve_window(Some(w), None).ok());
            let base = from_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("ThoughtWorker")
                .to_owned();
            let qualified = match &sw {
                Some(w) if w.window != target_win.window => format!("[{}] {base}", w.project_name),
                _ => base,
            };
            (sw.as_ref().map(|w| w.window.clone()), sw.map(|w| w.project_name), None, qualified)
        };

        let text = format!("[Message from {sender_label}]\n{message}");
        let prompt = AgentPrompt { text, ..Default::default() };
        target_win.manager.prompt(&target_task.id, prompt, now).await?;
        let updated = target_win
            .manager
            .list_tasks()
            .into_iter()
            .find(|t| t.id == target_task.id)
            .unwrap_or(target_task);

        let entry = DispatchLogEntry {
            id: uuid::Uuid::new_v4().to_string(),
            kind: DispatchAction::Relay,
            from_window: src_win_label,
            from_project: src_project,
            from_task_id: src_task_id,
            from_label: sender_label,
            to_window: target_win.window.clone(),
            to_project: target_win.project_name.clone(),
            to_task_id: updated.id.clone(),
            to_label: format!("{} ({})", updated.title, updated.provider),
            preview: truncate_chars(message.trim(), 160),
            at_ms: now_ms(),
        };
        self.record_log(entry.clone());
        Ok((target_win.snapshot(default_window), updated, entry))
    }

    /// Cancels (and optionally archives) a task in its owning window.
    pub fn stop(
        &self,
        task_id: &str,
        target_window: Option<&str>,
        default_window: Option<&str>,
        from_window: Option<&str>,
        archive: bool,
    ) -> IdeResult<(DispatchedWindow, AgentTask)> {
        let (win, task) = self.resolve_task(task_id, target_window, default_window)?;
        win.manager.cancel(&task.id, None)?;
        if archive {
            win.manager.archive(&task.id)?;
        }
        let updated = win.manager.list_tasks().into_iter().find(|t| t.id == task.id).unwrap_or(task);
        let source_project = from_window.and_then(|w| self.resolve_window(Some(w), None).ok().map(|rw| rw.project_name));
        self.record_log(DispatchLogEntry {
            id: uuid::Uuid::new_v4().to_string(),
            kind: DispatchAction::Stop,
            from_window: from_window.map(str::to_owned),
            from_project: source_project,
            from_task_id: None,
            from_label: "ThoughtWorker".into(),
            to_window: win.window.clone(),
            to_project: win.project_name.clone(),
            to_task_id: updated.id.clone(),
            to_label: format!("{} ({})", updated.title, updated.provider),
            preview: if archive { "Stopped and archived".into() } else { "Stopped".into() },
            at_ms: now_ms(),
        });
        Ok((win.snapshot(default_window), updated))
    }

    /// Reads recent conversation entries of a task across any open window.
    pub fn read_output(
        &self,
        task_id: &str,
        target_window: Option<&str>,
        default_window: Option<&str>,
        limit: usize,
    ) -> IdeResult<(DispatchedWindow, AgentTask, usize, Vec<AgentEntry>)> {
        let (win, task) = self.resolve_task(task_id, target_window, default_window)?;
        let entries = win.manager.entries(&task.id, None)?;
        let total = entries.len();
        let start = total.saturating_sub(limit.clamp(1, 40));
        let recent = entries[start..].to_vec();
        Ok((win.snapshot(default_window), task, total, recent))
    }

    /// Non-blocking snapshot of a task's current status, latest reply, and recent entries.
    pub fn task_snapshot(
        &self,
        task_id: &str,
        target_window: Option<&str>,
        default_window: Option<&str>,
    ) -> IdeResult<WaitTaskResult> {
        let (win, _) = self.resolve_task(task_id, target_window, default_window)?;
        Ok(snapshot_of(win, task_id))
    }

    /// Waits for a single task (in any open window) to finish its active turn.
    ///
    /// `timeout_secs = None` waits without a time limit; only `cancel` interrupts it.
    pub async fn wait_for_task(
        &self,
        task_id: &str,
        target_window: Option<&str>,
        default_window: Option<&str>,
        timeout_secs: Option<u64>,
        cancel: Option<&CancellationToken>,
    ) -> IdeResult<WaitTaskResult> {
        let targets = [(task_id.to_owned(), target_window.map(str::to_owned))];
        match self.wait_for_tasks(&targets, default_window, timeout_secs, cancel).await.pop() {
            Some(Ok(res)) => Ok(res),
            Some(Err((_, message))) => Err(IdeError::not_found(message)),
            None => Err(IdeError::not_found(format!("agent task `{task_id}` not found"))),
        }
    }

    /// Waits concurrently for multiple tasks across any open windows until all finish, the optional
    /// `timeout_secs` elapses, or `cancel` fires. Polling backs off as the wait grows
    /// (see [`wait_poll_interval`]).
    pub async fn wait_for_tasks(
        &self,
        targets: &[(String, Option<String>)],
        default_window: Option<&str>,
        timeout_secs: Option<u64>,
        cancel: Option<&CancellationToken>,
    ) -> Vec<Result<WaitTaskResult, (String, String)>> {
        let started = Instant::now();
        let deadline = timeout_secs.map(|s| started + Duration::from_secs(s.max(1)));
        let never = CancellationToken::new();
        let cancel = cancel.unwrap_or(&never);
        let resolved: Vec<Result<(String, ResolvedWindow), (String, String)>> = targets
            .iter()
            .map(|(task_id, window_hint)| {
                self.resolve_task(task_id, window_hint.as_deref(), default_window)
                    .map(|(w, _)| (task_id.clone(), w))
                    .map_err(|e| (task_id.clone(), e.message))
            })
            .collect();

        if resolved.iter().any(Result::is_ok) {
            // Give freshly prompted turns a moment to enter Running before polling for completion.
            sleep_or_cancel(Duration::from_millis(250), cancel).await;
            loop {
                let all_done = resolved.iter().all(|item| match item {
                    Err(_) => true,
                    Ok((task_id, win)) => !task_busy(&win.manager, task_id),
                });
                if all_done || cancel.is_cancelled() || deadline.is_some_and(|d| Instant::now() >= d) {
                    break;
                }
                sleep_or_cancel(wait_poll_interval(started.elapsed()), cancel).await;
            }
        }

        resolved
            .into_iter()
            .map(|item| item.map(|(task_id, win)| snapshot_of(win, &task_id)))
            .collect()
    }

    /// Formats an `<open_windows>` topology section for ThoughtWorker's system prompt when
    /// multiple IDE windows are open. Returns `None` when only 0 or 1 window is open.
    pub fn prompt_windows_section(&self, current_window: Option<&str>) -> Option<String> {
        let windows = self.list_windows(current_window);
        if windows.len() <= 1 {
            return None;
        }
        let mut out = String::from(
            "\n\n<open_windows>\nMultiple IDE windows are open and connected via the AgentDispatcher. \
             You can coordinate agents across any trusted window using `agent_list_windows`, `agent_list_tasks`, \
             `agent_spawn(window=...)`, `agent_dispatch`, `agent_relay_message`, `agent_read_output`, `agent_wait`, and `agent_stop`:\n",
        );
        for w in &windows {
            let role = if w.current { "current" } else { "other" };
            let trust = if w.trusted { "trusted" } else { "restricted" };
            out.push_str(&format!(
                "- window=`{}` ({role}, {trust}) project=`{}` root=`{}` activeTasks={} busyTasks={}\n",
                w.window,
                w.project_name,
                w.project_root.0.display(),
                w.active_tasks,
                w.busy_tasks
            ));
        }
        out.push_str("</open_windows>");
        Some(out)
    }
}

/// Poll interval for task waits: fast at first, backing off as the wait grows (capped at 10s).
pub fn wait_poll_interval(elapsed: Duration) -> Duration {
    let millis = match elapsed.as_secs() {
        0..10 => 400,
        10..60 => 1_000,
        60..300 => 2_000,
        300..1_800 => 5_000,
        _ => 10_000,
    };
    Duration::from_millis(millis)
}

/// A task is busy while it is starting, running, or blocked on a permission answer.
pub fn status_is_busy(status: AgentStatus) -> bool {
    matches!(status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput)
}

fn task_busy(manager: &AgentManager, task_id: &str) -> bool {
    manager.list_tasks().into_iter().find(|t| t.id == task_id).is_some_and(|t| status_is_busy(t.status))
}

async fn sleep_or_cancel(duration: Duration, cancel: &CancellationToken) {
    tokio::select! {
        _ = cancel.cancelled() => {}
        _ = tokio::time::sleep(duration) => {}
    }
}

fn snapshot_of(win: ResolvedWindow, task_id: &str) -> WaitTaskResult {
    let task = win.manager.list_tasks().into_iter().find(|t| t.id == task_id);
    let entries = win.manager.entries(task_id, None).unwrap_or_default();
    let start = entries.len().saturating_sub(12);
    let recent = entries[start..].to_vec();
    let reply = entries.iter().rev().find_map(|e| match e {
        AgentEntry::Agent { text, .. } if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    });
    WaitTaskResult {
        window: win.window,
        project_name: win.project_name,
        project_root: win.project_root.to_string_lossy().into_owned(),
        task_id: task_id.to_owned(),
        provider: task.as_ref().map(|t| t.provider.clone()),
        title: task.as_ref().map(|t| t.title.clone()),
        status: task.as_ref().map(|t| t.status),
        error: task.as_ref().and_then(|t| t.error.clone()),
        completed: task.as_ref().is_none_or(|t| !status_is_busy(t.status)),
        reply,
        entries: recent,
    }
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentCatalogs, AgentPaths};
    use ide_jsonrpc::{Handler, Peer};
    use serde_json::{Value, json};
    use std::sync::Mutex as StdMutex;

    struct EchoAgent {
        prefix: String,
        peer: StdMutex<Option<Peer>>,
        prompts: Arc<StdMutex<Vec<String>>>,
    }

    impl crate::native::Shim for EchoAgent {
        fn attach(&self, client: Peer) {
            *self.peer.lock().unwrap() = Some(client);
        }
    }

    impl Handler for EchoAgent {
        fn on_request(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
            match method {
                "initialize" => Ok(json!({ "protocolVersion": 1 })),
                "session/new" => Ok(json!({ "sessionId": "s-1" })),
                "session/prompt" => {
                    let text = params
                        .pointer("/prompt/0/text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    self.prompts.lock().unwrap().push(text.clone());
                    if let Some(peer) = self.peer.lock().unwrap().clone() {
                        let reply = format!("[{}] echo: {text}", self.prefix);
                        let _ = peer.notify(
                            "session/update",
                            json!({
                                "sessionId": "s-1",
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": reply }
                                }
                            }),
                        );
                    }
                    Ok(json!({ "stopReason": "end_turn" }))
                }
                _ => Err((-32601, format!("unknown {method}"))),
            }
        }
        fn on_notification(&self, _method: &str, _params: Value) {}
    }

    fn make_manager(root: &Path, store: &Path, prefix: &str) -> (Arc<AgentManager>, Arc<StdMutex<Vec<String>>>) {
        let prompts = Arc::new(StdMutex::new(Vec::new()));
        let prompts_cb = prompts.clone();
        let prefix = prefix.to_owned();
        let connector: crate::Connector = Arc::new(move |_spec, _cwd, client, _stderr| {
            let agent = Arc::new(EchoAgent {
                prefix: prefix.clone(),
                peer: StdMutex::new(None),
                prompts: prompts_cb.clone(),
            });
            Ok(crate::native::serve(agent, client))
        });
        let paths = AgentPaths {
            project_root: root.to_path_buf(),
            store_dir: store.to_path_buf(),
            worktrees_dir: store.join("worktrees"),
            models_file: store.join("models.json"),
            cli_dir: store.join("agent-cli"),
            catalogs: Arc::new(AgentCatalogs::default()),
            custom_agents_dir: None,
            home_dir: None,
            env_secrets: None,
        };
        let mgr = Arc::new(AgentManager::with_connector(paths, tokio::runtime::Handle::current(), connector));
        (mgr, prompts)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coordinates_agents_across_multiple_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        let fe_root = base.join("frontend");
        let be_root = base.join("backend");
        std::fs::create_dir_all(&fe_root).unwrap();
        std::fs::create_dir_all(&be_root).unwrap();

        let (fe_mgr, fe_prompts) = make_manager(&fe_root, &base.join("store-fe"), "FE");
        let (be_mgr, be_prompts) = make_manager(&be_root, &base.join("store-be"), "BE");

        let dispatcher = Arc::new(AgentDispatcher::new());
        dispatcher.register("main", fe_root.clone(), false, Arc::new(AtomicBool::new(true)), &fe_mgr);
        dispatcher.register("project-2", be_root.clone(), false, Arc::new(AtomicBool::new(true)), &be_mgr);

        // 1. Discover open windows.
        let windows = dispatcher.list_windows(Some("main"));
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window, "main");
        assert!(windows[0].current);
        assert_eq!(windows[1].window, "project-2");
        assert_eq!(windows[1].project_name, "backend");

        // 2. Prompt topology includes both windows.
        let section = dispatcher.prompt_windows_section(Some("main")).expect("multi-window section");
        assert!(section.contains("window=`main`"));
        assert!(section.contains("window=`project-2`"));
        assert!(section.contains("project=`backend`"));

        // 3. Spawn a worker in the backend window (by project name selector!) from ThoughtWorker in `main`.
        let req = NewAgentTask {
            provider: "claude".into(),
            prompt: AgentPrompt { text: "Check /api/users schema".into(), ..Default::default() },
            ..Default::default()
        };
        let (target_win, be_task) = dispatcher
            .spawn(Some("backend"), Some("main"), Some("main"), Some("ThoughtWorker"), req)
            .await
            .unwrap();
        assert_eq!(target_win.window, "project-2");

        // 4. Wait for the cross-window task to finish (auto-resolved without specifying window).
        let waited = dispatcher.wait_for_task(&be_task.id, None, Some("main"), Some(10), None).await.unwrap();
        assert!(waited.completed);
        assert_eq!(waited.window, "project-2");
        assert!(waited.reply.as_deref().unwrap_or("").contains("[BE] echo: Check /api/users schema"));

        // 5. Spawn a frontend worker in `main` and list tasks across all windows.
        let fe_req = NewAgentTask {
            provider: "codex".into(),
            prompt: AgentPrompt { text: "Update UserCard props".into(), ..Default::default() },
            ..Default::default()
        };
        let (_, fe_task) =
            dispatcher.spawn(None, Some("main"), Some("main"), Some("ThoughtWorker"), fe_req).await.unwrap();
        let all_tasks = dispatcher.list_tasks(None, Some("main"), true, None, None, false).unwrap();
        assert_eq!(all_tasks.len(), 2);
        assert!(all_tasks.iter().any(|t| t.window == "main" && t.task.id == fe_task.id));
        assert!(all_tasks.iter().any(|t| t.window == "project-2" && t.task.id == be_task.id));

        // 6. Relay a message from backend task to frontend task across windows!
        let (relay_win, _, log_entry) = dispatcher
            .relay(
                &fe_task.id,
                None,
                Some(&be_task.id),
                None,
                None,
                Some("main"),
                "User schema now returns `displayName`",
                false,
            )
            .await
            .unwrap();
        assert_eq!(relay_win.window, "main");
        assert_eq!(log_entry.kind, DispatchAction::Relay);
        assert_eq!(log_entry.from_window.as_deref(), Some("project-2"));
        assert_eq!(log_entry.to_window, "main");
        assert!(log_entry.from_label.contains("[backend]"));

        // Wait concurrently for both tasks via `wait_for_tasks`.
        let batch = dispatcher
            .wait_for_tasks(&[(fe_task.id.clone(), None), (be_task.id.clone(), None)], Some("main"), Some(10), None)
            .await;
        assert_eq!(batch.len(), 2);
        assert!(batch.iter().all(|r| r.as_ref().is_ok_and(|w| w.completed)));
        assert!(fe_prompts.lock().unwrap().iter().any(|p| p.contains("displayName")));
        assert!(!be_prompts.lock().unwrap().is_empty());

        // 7. Read output & stop cross-window task.
        let (out_win, _, total, _) = dispatcher.read_output(&be_task.id, None, Some("main"), 10).unwrap();
        assert_eq!(out_win.window, "project-2");
        assert!(total > 0);
        let (stop_win, _) = dispatcher.stop(&be_task.id, None, Some("main"), Some("main"), true).unwrap();
        assert_eq!(stop_win.window, "project-2");
        assert!(dispatcher.recent_log(10).len() >= 4);

        // 8. Unregistering removes the window cleanly.
        dispatcher.unregister("project-2");
        assert_eq!(dispatcher.list_windows(Some("main")).len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocks_dispatch_into_untrusted_window() {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        let trusted_root = base.join("app-a");
        let untrusted_root = base.join("app-b");
        std::fs::create_dir_all(&trusted_root).unwrap();
        std::fs::create_dir_all(&untrusted_root).unwrap();

        let (mgr_a, _) = make_manager(&trusted_root, &base.join("store-a"), "A");
        let (mgr_b, _) = make_manager(&untrusted_root, &base.join("store-b"), "B");

        let dispatcher = Arc::new(AgentDispatcher::new());
        dispatcher.register("win-a", trusted_root, false, Arc::new(AtomicBool::new(true)), &mgr_a);
        dispatcher.register("win-b", untrusted_root, false, Arc::new(AtomicBool::new(false)), &mgr_b);

        let req = NewAgentTask {
            provider: "claude".into(),
            prompt: AgentPrompt { text: "Do work".into(), ..Default::default() },
            ..Default::default()
        };
        let err = dispatcher.spawn(Some("win-b"), Some("win-a"), Some("win-a"), None, req).await.unwrap_err();
        assert!(err.message.contains("Restricted Mode"), "unexpected error: {}", err.message);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn swarm_cross_window_add_resolve_and_route_to_home() {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        let fe_root = base.join("frontend");
        let be_root = base.join("backend");
        let light_root = base.join("notes");
        let untrusted_root = base.join("untrusted");
        for dir in [&fe_root, &be_root, &light_root, &untrusted_root] {
            std::fs::create_dir_all(dir).unwrap();
        }

        let (fe_mgr, _fe_prompts) = make_manager(&fe_root, &base.join("store-fe"), "FE");
        let (be_mgr, be_prompts) = make_manager(&be_root, &base.join("store-be"), "BE");
        let (light_mgr, _) = make_manager(&light_root, &base.join("store-light"), "LT");
        let (untrusted_mgr, _) = make_manager(&untrusted_root, &base.join("store-untrusted"), "UN");

        let dispatcher = Arc::new(AgentDispatcher::new());
        fe_mgr.attach_dispatcher("main", dispatcher.clone());
        be_mgr.attach_dispatcher("win-be", dispatcher.clone());
        light_mgr.attach_dispatcher("win-light", dispatcher.clone());
        untrusted_mgr.attach_dispatcher("win-untrusted", dispatcher.clone());

        dispatcher.register("main", fe_root.clone(), false, Arc::new(AtomicBool::new(true)), &fe_mgr);
        dispatcher.register("win-be", be_root.clone(), false, Arc::new(AtomicBool::new(true)), &be_mgr);
        dispatcher.register("win-light", light_root.clone(), true, Arc::new(AtomicBool::new(true)), &light_mgr);
        dispatcher.register(
            "win-untrusted",
            untrusted_root.clone(),
            false,
            Arc::new(AtomicBool::new(false)),
            &untrusted_mgr,
        );

        fe_mgr.start_swarms();
        be_mgr.start_swarms();

        // Create swarm coordinator in window `main` (`frontend`).
        let coord = fe_mgr
            .create(NewAgentTask {
                provider: "claude".into(),
                prompt: AgentPrompt { text: "Coordinate cross-repo change".into(), ..Default::default() },
                swarm: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let swarm_id = coord.swarm.clone().expect("coordinator swarm seat").swarm_id;

        // `swarm_home` resolves the manager owning `swarm_id`.
        let home = dispatcher.swarm_home(&swarm_id).expect("home manager");
        assert!(Arc::ptr_eq(&home, &fe_mgr));
        assert!(dispatcher.swarm_home("nonexistent-swarm").is_none());

        // `swarm{action:"agents"}` lists trusted, non-light open windows only.
        let agents_text =
            fe_mgr.swarm_tool(&coord.id, "swarm", json!({ "action": "agents" })).await.unwrap();
        assert!(agents_text.contains("main (frontend;"), "{agents_text}");
        assert!(agents_text.contains("win-be (backend;"), "{agents_text}");
        assert!(!agents_text.contains("win-light"), "light window must be hidden: {agents_text}");
        assert!(!agents_text.contains("win-untrusted"), "untrusted window must be hidden: {agents_text}");

        // Reject light window.
        let light_err = fe_mgr
            .swarm_tool(
                &coord.id,
                "swarm",
                json!({
                    "action": "add",
                    "members": [{ "name": "note", "brief": "read notes", "window": "win-light" }]
                }),
            )
            .await
            .unwrap_err();
        assert!(light_err.message.contains("LightEdit"), "unexpected error: {}", light_err.message);

        // Add cross-window members: one resolved by project name ("backend"), one by root path (Scratch).
        let add_reply = fe_mgr
            .swarm_tool(
                &coord.id,
                "swarm",
                json!({
                    "action": "add",
                    "title": "Cross-window feature",
                    "members": [
                        { "name": "api", "owns": "backend API", "brief": "Inspect users endpoint", "workspace": "own", "window": "backend" },
                        { "name": "notes", "owns": "research", "brief": "Summarize findings", "workspace": "scratch", "window": be_root.to_string_lossy() }
                    ]
                }),
            )
            .await
            .unwrap();
        assert!(add_reply.contains("api"), "{add_reply}");
        assert!(add_reply.contains("notes"), "{add_reply}");

        let board = fe_mgr.swarm(&swarm_id).unwrap();
        let api_member = board.swarm.members.iter().find(|m| m.name == "api").expect("api member");
        assert_eq!(api_member.window.as_deref(), Some("win-be"));
        assert_eq!(api_member.project_name.as_deref(), Some("backend"));
        assert_eq!(
            api_member.workspace,
            crate::swarm::SwarmWorkspace::Shared,
            "different repo must force non-Scratch member to Shared"
        );
        let api_task_id = api_member.task.clone().expect("api task id");

        let notes_member = board.swarm.members.iter().find(|m| m.name == "notes").expect("notes member");
        assert_eq!(notes_member.window.as_deref(), Some("win-be"));
        assert_eq!(notes_member.workspace, crate::swarm::SwarmWorkspace::Scratch);
        let notes_task_id = notes_member.task.clone().expect("notes task id");

        // Tasks live in `be_mgr` (NOT `fe_mgr`), with Seat pointing to `swarm_id`.
        assert!(fe_mgr.list_tasks().iter().all(|t| t.id != api_task_id && t.id != notes_task_id));
        let api_task = be_mgr.list_tasks().into_iter().find(|t| t.id == api_task_id).expect("task in be_mgr");
        assert_eq!(api_task.cwd.0, be_root);
        assert_eq!(api_task.swarm.as_deref().map(|s| s.swarm_id.as_str()), Some(swarm_id.as_str()));
        let notes_task = be_mgr.list_tasks().into_iter().find(|t| t.id == notes_task_id).expect("scratch task in be_mgr");
        assert!(notes_task.cwd.0.starts_with(base.join("store-be").join("scratch")));

        // Wait for initial turns to finish so we can test routing and waking.
        let waited = dispatcher.wait_for_task(&api_task_id, Some("win-be"), Some("main"), Some(10), None).await.unwrap();
        assert!(waited.completed);

        // `active_swarm_member` and `swarm_tool` called on window B route to home manager (`fe_mgr`).
        assert!(be_mgr.active_swarm_member(&api_task_id));
        let post_reply = be_mgr
            .swarm_tool(&api_task_id, "post_message", json!({ "text": "@coordinator [done] API schema checked" }))
            .await
            .unwrap();
        assert!(post_reply.contains("Posted #"), "{post_reply}");
        let read_reply = be_mgr.swarm_tool(&api_task_id, "read_board", json!({ "since": 0 })).await.unwrap();
        assert!(read_reply.contains("API schema checked"), "{read_reply}");
        let guide_reply = be_mgr.swarm_tool(&api_task_id, "swarm", json!({ "action": "guide" })).await.unwrap();
        assert!(guide_reply.contains("backend"), "{guide_reply}");
        assert!(guide_reply.contains("separate repository"), "{guide_reply}");
        let status_reply = be_mgr.swarm_tool(&api_task_id, "swarm", json!({ "action": "status" })).await.unwrap();
        assert!(status_reply.contains("in window win-be (backend)"), "{status_reply}");

        // Board on home manager (`fe_mgr`) received the post from window B.
        let updated_board = fe_mgr.swarm(&swarm_id).unwrap();
        assert!(updated_board.posts.iter().any(|p| p.author == "api" && p.text.contains("API schema checked")));

        // Coordinator mentions `@api` -> scheduler in `fe_mgr` wakes `api` in `be_mgr`!
        fe_mgr
            .swarm_tool(&coord.id, "post_message", json!({ "text": "@api please double-check auth headers" }))
            .await
            .unwrap();
        fe_mgr.swarm_tick().await;
        let waited2 =
            dispatcher.wait_for_task(&api_task_id, Some("win-be"), Some("main"), Some(10), None).await.unwrap();
        assert!(waited2.completed);
        assert!(
            be_prompts.lock().unwrap().iter().any(|p| p.contains("double-check auth headers")),
            "expected cross-window wake prompt in be_mgr: {:?}",
            *be_prompts.lock().unwrap()
        );

        // Removing cross-window member marks it inactive and cancels cleanly.
        fe_mgr.swarm_remove_member(&swarm_id, "api").unwrap();
        assert!(!be_mgr.active_swarm_member(&api_task_id));
        fe_mgr.swarm_stop(&swarm_id).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn swarm_cross_window_rejects_untrusted_window() {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        let a_root = base.join("app-a");
        let b_root = base.join("app-b");
        std::fs::create_dir_all(&a_root).unwrap();
        std::fs::create_dir_all(&b_root).unwrap();

        let (mgr_a, _) = make_manager(&a_root, &base.join("store-a"), "A");
        let (mgr_b, _) = make_manager(&b_root, &base.join("store-b"), "B");

        let dispatcher = Arc::new(AgentDispatcher::new());
        mgr_a.attach_dispatcher("win-a", dispatcher.clone());
        mgr_b.attach_dispatcher("win-b", dispatcher.clone());
        dispatcher.register("win-a", a_root, false, Arc::new(AtomicBool::new(true)), &mgr_a);
        dispatcher.register("win-b", b_root.clone(), false, Arc::new(AtomicBool::new(false)), &mgr_b);
        mgr_a.start_swarms();

        let coord = mgr_a
            .create(NewAgentTask {
                provider: "claude".into(),
                prompt: AgentPrompt { text: "Plan work".into(), ..Default::default() },
                swarm: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let swarm_id = coord.swarm.clone().unwrap().swarm_id;

        for selector in ["win-b", "app-b", b_root.to_string_lossy().as_ref()] {
            let err = mgr_a
                .swarm_tool(
                    &coord.id,
                    "swarm",
                    json!({
                        "action": "add",
                        "members": [{ "name": "worker", "brief": "do work", "window": selector }]
                    }),
                )
                .await
                .unwrap_err();
            assert!(
                err.message.contains("Restricted Mode"),
                "selector `{selector}` should be rejected as untrusted, got: {}",
                err.message
            );
        }
        assert_eq!(mgr_a.swarm(&swarm_id).unwrap().swarm.members.len(), 1, "no member should be added");
        assert!(mgr_b.list_tasks().is_empty(), "no task should be created in untrusted window");
    }
}
