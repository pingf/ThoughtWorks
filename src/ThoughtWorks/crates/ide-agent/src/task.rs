//! `Task`: single agent conversation turn loop, ACP session lifecycle, and git change tracking.

use crate::conversation::Session;
use crate::*;
use ide_core::{IdeError, IdeResult, IpcPath, error::ErrorKind};
use ide_jsonrpc::{Peer, RpcError, codes};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// Native shims expose prompt usage only on request. Keep the public ACP
/// usage and the task's last-turn stats unchanged, including for non-PDCA tasks.
pub(crate) fn pdca_usage_meta(params: &Value, (tokens, incomplete): (u64, bool)) -> Option<Value> {
    (params.pointer("/_meta/thoughtworks/pdcaUsage").and_then(Value::as_bool) == Some(true))
        .then(|| json!({ "thoughtworks": { "pdcaTokens": tokens, "incomplete": incomplete } }))
}

enum ContextAction {
    None,
    Delete,
    Sync(Option<ide_store::agent_context::SessionContextInput>),
}

/// Backoff delays before retrying a transient Antigravity `NOT_FOUND (code 404): Requested entity was not found.`
/// mid-session failure. Attempt 1 continues on the existing session; attempt 2 recycles the `agy` process so
/// any stale server-side entity/cache handle is dropped cleanly.
const ANTIGRAVITY_NOT_FOUND_RETRY_DELAYS: &[Duration] = &[Duration::from_secs(2), Duration::from_secs(5)];

impl AgentTask {
    /// Clears runtime state a restart did not keep (#9613): the agent process did not survive
    /// unless another live worker owns it; archived tasks' next sessions report their own commands.
    pub(crate) fn normalize_after_restart(&mut self, externally_live: bool) {
        if !externally_live {
            if matches!(self.status, AgentStatus::Running | AgentStatus::NeedsInput | AgentStatus::Starting) {
                let was_waiting_for_input = self.status == AgentStatus::NeedsInput;
                let approval_mode = config::approval_fingerprint(&self.config);
                self.status = AgentStatus::Ready;
                self.error = None;
                self.unread = true;
                self.interrupted = Some(Box::new(AgentInterrupted {
                    reason: InterruptionReason::UnexpectedExit,
                    at_ms: self.updated_ms,
                    was_waiting_for_input,
                    approval_mode,
                    auto_resume_once: false,
                }));
            }
            self.retry = None;
            self.background.clear();
        }
        if self.status == AgentStatus::Archived {
            self.commands = Vec::new();
        }
    }

    pub(crate) fn turn_checkpoint_expired(&self, turn: usize) -> bool {
        self.expired_checkpoints.as_ref().is_some_and(|expired| turn < expired.turns as usize)
    }

    pub(crate) fn baseline_checkpoint_expired(&self) -> bool {
        self.expired_checkpoints.as_ref().is_some_and(|expired| expired.baseline)
    }

    pub(crate) fn session_mcp_overrides(&self) -> BTreeMap<String, bool> {
        let mut overrides = self.mcp_overrides.clone();
        if self.swarm.is_some() {
            overrides.entry(mcp::BUILTIN_MCP_NAME.to_owned()).or_insert(false);
        }
        overrides
    }
}

/// A running agent and its session.
#[derive(Clone)]
pub(crate) struct Live {
    pub(crate) provider: String,
    pub(crate) driver: provider::Driver,
    pub(crate) sign_in_message: String,
    pub(crate) peer: acp::Conn,
    pub(crate) session: String,
    pub(crate) capabilities: AgentCapabilities,
    /// `promptCapabilities.embeddedContext`: referenced files are sent with their text.
    pub(crate) embedded: bool,
    /// Keeps binding changes blocked while this connection is usable.
    pub(crate) _gateway_connection: Arc<gateway::Connection>,
    /// `session/load`: the process can be stopped between turns and the session reloaded.
    pub(crate) resumable: bool,
    pub(crate) init: acp::Negotiated,
    pub(crate) mcp_nonce: Option<Arc<McpSessionNonceGuard>>,
    pub(crate) _swarm_session: Option<Arc<swarm_mcp::SwarmSession>>,
}

pub(crate) struct Task {
    pub(crate) id: String,
    pub(crate) shared: Arc<Shared>,
    pub(crate) state: Mutex<TaskState>,
    pub(crate) live: Mutex<Option<Live>>,
    /// Peer currently running `open_session` before it is published to `live`, so `kill()`
    /// can terminate it immediately during shutdown, archive or delete.
    pub(crate) connecting_peer: Mutex<Option<Peer>>,
    /// Rejects late messages from the previous provider after a handoff.
    pub(crate) provider_generation: AtomicU64,
    /// Serializes starting the agent.
    pub(crate) connecting: tokio::sync::Mutex<()>,
    /// Serializes replies from multiple windows to the same async question.
    pub(crate) answering_questions: tokio::sync::Mutex<()>,
    /// Unanswered permission requests and forms, by the `id` of their `AgentEntry::Permission`.
    pub(crate) permissions: Mutex<HashMap<u32, PendingRequest>>,
    pub(crate) next_permission: AtomicU32,
    /// Set while `session/load` replays history we already have.
    pub(crate) replaying: AtomicBool,
    /// Set on a task created with a session id but no entries yet, so the first load adopts its history.
    pub(crate) adopting_replay: AtomicBool,
    /// A background load of the recorded session started in this run (see `load_recorded_session`).
    pub(crate) recorded_load_started: AtomicBool,
    /// The saved session failed to load and the user was told: the next start opens a new one.
    pub(crate) start_fresh: AtomicBool,
    /// Set when an older conversation opens a fresh backend session and should prepend a compact
    /// summary of prior DuckDB turns to its first outgoing prompt.
    pub(crate) needs_compact_history: AtomicBool,
    /// The current turn is being cancelled to send the first queued message right away.
    pub(crate) send_now: AtomicBool,
    /// The user stopped the current turn. A stop that reaches the agent before it took the
    /// prompt can be ignored, so it is sent again once the turn shows signs of life.
    pub(crate) cancel_pending: AtomicBool,
    /// Set when the user explicitly clicked Stop (rather than steering/shutting down), so an
    /// active turn or network retry wait settles to plain `Ready` instead of `Failed`/`Interrupted`.
    pub(crate) explicit_stop: AtomicBool,
    /// One-shot flag armed from the Close/Quit guard dialog so `finish_shutdown` records
    /// `auto_resume_once: true` on the interrupted task.
    pub(crate) auto_resume_on_close: AtomicBool,
    /// Wakes `wait_for_network` immediately for an explicit user "Resume Now".
    pub(crate) force_resume_now: AtomicBool,
    /// Notified on browser `online`, explicit Stop, Resume Now, or recovery window edits.
    pub(crate) network_poke: tokio::sync::Notify,
    /// Sliding-window timestamps of automatic resumes to guard against crash/retry loops.
    pub(crate) auto_resume_times: Mutex<VecDeque<f64>>,
    /// The agent reported something for the current turn.
    pub(crate) turn_started: AtomicBool,
    /// Turns sent so far: an idle release scheduled before the latest one is void.
    pub(crate) turns: AtomicU64,
    /// Bumped when the agent's last background task finishes: an idle release scheduled
    /// before that is void, the usual delay starts over from the report.
    pub(crate) idle_epoch: AtomicU64,
    /// Turned on when per-session MCP overrides changed while a turn was busy; dropped once idle.
    pub(crate) mcp_reload_pending: AtomicBool,
    /// Turned on when per-session skill overrides changed while a turn was busy; dropped once idle.
    pub(crate) skills_reload_pending: AtomicBool,
    /// Turned on when per-session memory overrides changed while a turn was busy; dropped once idle.
    pub(crate) memory_reload_pending: AtomicBool,
    /// Settings already sent this session (`(option, value)`), so a refusal is not retried.
    pub(crate) config_sent: Mutex<HashSet<(String, String)>>,
    pub(crate) dirty: Mutex<BTreeSet<(Session, usize)>>,
    /// How much of each session's streaming entries was last sent, so the next flush sends the rest.
    pub(crate) streamed: Mutex<Streamed>,
    pub(crate) flush_scheduled: AtomicBool,
    pub(crate) persist_pending: AtomicU32,
    pub(crate) persist_scheduled: AtomicBool,
    /// Ensures at most one coalesced background `persist()` runs per task at a time.
    pub(crate) persist_in_flight: AtomicBool,
    /// Weak pointers to the last-persisted `before` / `turns` snapshots so unchanged streaming
    /// saves skip both JSON serialization and `agent_task_snapshot` DuckDB writes.
    pub(crate) persisted_before: Mutex<Option<std::sync::Weak<Snapshot>>>,
    pub(crate) persisted_turns: Mutex<Option<Vec<Option<std::sync::Weak<worktree::TurnStart>>>>>,
    /// Last timestamp a streaming `agent-context.duckdb` sync was enqueued for this task.
    pub(crate) last_context_sync: Mutex<Option<std::time::Instant>>,
    pub(crate) stderr: Mutex<VecDeque<String>>,
    /// Set by `delete`; held while saving.
    pub(crate) deleted: Mutex<bool>,
}

/// A request of the agent that waits for the user.
pub(crate) struct PendingRequest {
    /// The session it was asked for: the task's own (`None`) or a subagent's.
    pub(crate) session: Session,
    /// Its JSON-RPC id, which the agent names to withdraw it.
    pub(crate) rpc_id: Option<Value>,
    /// Where to send the chosen option id; `None` cancels the request.
    pub(crate) reply: std::sync::mpsc::Sender<Option<String>>,
}

impl Task {
    /// The skills offered in this project: every discovery resolved against the policies
    /// and the task's overrides.
    pub(crate) async fn skill_states(&self) -> Vec<AgentSkillState> {
        let (skills_hook, overrides, task_root, project_root, home) = {
            let shared = &self.shared;
            let skills_hook = shared.skills_policy_hook.read().clone();
            let (provider_id, task_overrides, task_root) = {
                let s = self.state.lock();
                (
                    s.task.provider.clone(),
                    s.task.skill_overrides.clone(),
                    s.task.project_root.as_ref().map(|p| p.0.clone()),
                )
            };
            let mut overrides = BTreeMap::new();
            for name in shared.disabled_for_provider(&provider_id, AGENT_DISABLED_SKILLS_ENV) {
                overrides.insert(name, AgentSkillMode::Off);
            }
            for (k, v) in task_overrides {
                overrides.insert(k, v);
            }
            (skills_hook, overrides, task_root, shared.paths.project_root.clone(), shared.paths.home_dir.clone())
        };
        blocking(move || {
            let policy = skills_hook.as_ref().map(|hook| hook()).unwrap_or_default();
            let mut roots = Vec::new();
            if let Some(tr) = task_root {
                roots.push(tr);
            }
            roots.extend(policy.workspace_roots.iter().cloned());
            roots.push(project_root);
            Ok(skills::resolve(
                skills::discover_skills_with_indexed_files(
                    &roots,
                    home.as_deref(),
                    &policy.plugin_dirs,
                    &[],
                    &policy.indexed_skill_files,
                ),
                Some(&overrides),
                &policy.workspace,
                &policy.user,
                policy.workspace_trusted,
            ))
        })
        .await
        .unwrap_or_default()
    }

    /// Stages the session's skills into the task's farm and reports what its CLI takes.
    /// Nothing staged for an ACP agent (its `/` menu is filtered instead), and a failed
    /// stage (locked files, full disk) runs the session without the farm.
    pub(crate) async fn stage_skills(&self, provider: &str, cwd: &Path) -> Option<skills::Delivery> {
        let states = self.skill_states().await;
        let (farm, home, out_cwd) = {
            (
                skills::farm_dir(&self.shared.paths.store_dir, &self.id),
                self.shared.paths.home_dir.clone(),
                cwd.to_path_buf(),
            )
        };
        let provider = provider.to_owned();
        match blocking(move || {
            skills::stage(&farm, &provider, &states, &out_cwd, home.as_deref())
                .map_err(|e| IdeError::internal(e.to_string()))
        })
        .await
        {
            Ok(delivery) => Some(delivery),
            Err(e) => {
                tracing::warn!("agent task {}: staging its skills failed: {e}", self.id);
                None
            }
        }
    }

    /// Resolves the session's auto-memory delivery (`_meta.openidea.memory`) for native drivers
    /// that enforce it (`claude`, `codex`).
    pub(crate) fn memory_delivery(&self, driver: provider::Driver, provider: &str) -> Option<memory::Delivery> {
        let driver_key = stage_key(driver);
        if !matches!(driver_key, "claude" | "codex") {
            return None;
        }
        let policy = self.shared.memory_policy_hook.read().as_ref().map(|hook| hook()).unwrap_or_default();
        let overrides = self.state.lock().task.memory_overrides.as_deref().cloned();
        let (auto_mode, _) = memory::resolve_provider_auto_memory(provider, overrides.as_ref(), &policy);
        memory::build_delivery(driver_key, auto_mode)
    }

    /// A task whose conversation is at hand (a new task, a copy).
    pub(crate) fn restore(mut file: TaskFile, shared: Arc<Shared>) -> Arc<Self> {
        let adopt = file.entries.is_empty() && file.session_id.is_some();
        let history = History::new(
            std::mem::take(&mut file.entries),
            std::mem::take(&mut file.subagents),
            file.turn.take(),
            std::mem::take(&mut file.turns),
        );
        Self::assemble(file, StoredHistory::loaded(history), adopt, shared)
    }

    /// A task restored at startup with its conversation kept on disk in DuckDB until accessed.
    pub(crate) fn restore_lazy(file: TaskFile, has_entries: bool, shared: Arc<Shared>) -> Arc<Self> {
        let adopt = !has_entries && file.session_id.is_some();
        let history = StoredHistory::lazy_db(shared.sessions.clone(), file.task.id.clone());
        Self::assemble(file, history, adopt, shared)
    }

    /// The task from the parts of `file` other than its history, which `history` holds.
    pub(crate) fn assemble(file: TaskFile, history: StoredHistory, adopt: bool, shared: Arc<Shared>) -> Arc<Self> {
        let mut task = file.task;
        let mut recipient = &task.provider;
        for item in &mut task.queue {
            recipient = item.prompt.target_provider.get_or_insert_with(|| recipient.clone());
        }
        task.prompt_suggestions.clear();
        config::add_client_options(&shared.base_id(&task.provider), &mut task.config);

        let mut wanted = file.wanted;
        let mut pending_model = file.pending_switch.or_else(|| {
            let id = file.pending_model?;
            let index = wanted.iter().position(|choice| choice.id == id)?;
            let model = wanted.remove(index);
            if let Some(value) = task.model.clone() {
                wanted.push(AgentConfigChoice { id, value });
            }
            let catalog = shared.paths.catalogs.cached(&shared, &task.provider);
            let candidate = catalog
                .config
                .iter()
                .find(|o| o.category.as_deref() == Some("model"))
                .and_then(|o| o.values.iter().find(|v| v.value == model.value))
                .cloned();
            let options = catalog.thought_levels.get(&model.value).cloned().unwrap_or_default();
            Some(PendingModel { model, candidate, options, choices: Vec::new(), retained_service_tier: None })
        });
        if let Some(pending) = &mut pending_model
            && pending.retained_service_tier.is_none()
            && shared.spec(&task.provider).is_some_and(|spec| spec.driver == provider::Driver::Codex)
        {
            pending.retained_service_tier = wanted.iter().find(|c| c.id == "service_tier").cloned();
        }
        let applied_files = file.applied_files;
        task.applied = !applied_files.is_empty();
        Arc::new(Self {
            id: task.id.clone(),
            shared,
            state: Mutex::new(TaskState {
                task,
                session_id: file.session_id,
                history,
                wanted,
                pending_model,
                model_choice: 0,
                discovering_model: None,
                before: Arc::new(file.before),
                saved: file.saved,
                touched: file.touched.map(Arc::new),
                pending_rollback: file.pending_rollback,
                title_renamed: file.title_renamed,
                auto_title: file.auto_title,
                ephemeral: file.ephemeral,
                hidden: file.hidden,
                pending_native_fork: file.pending_native_fork,
                needs_handoff: file.needs_handoff,
                applied_files,
                pending_judge: file.pending_judge,
                busy: false,
                autonomous: false,
                pending_prompt: None,
                active_scheduled_turn: None,
                background_tasks: Vec::new(),
                shell_context: Vec::new(),
            }),
            live: Mutex::new(None),
            connecting_peer: Mutex::new(None),
            provider_generation: AtomicU64::new(0),
            connecting: tokio::sync::Mutex::new(()),
            answering_questions: tokio::sync::Mutex::new(()),
            permissions: Mutex::new(HashMap::new()),
            next_permission: AtomicU32::new(1),
            replaying: AtomicBool::new(false),
            adopting_replay: AtomicBool::new(adopt),
            recorded_load_started: AtomicBool::new(false),
            start_fresh: AtomicBool::new(false),
            needs_compact_history: AtomicBool::new(false),
            send_now: AtomicBool::new(false),
            cancel_pending: AtomicBool::new(false),
            explicit_stop: AtomicBool::new(false),
            auto_resume_on_close: AtomicBool::new(false),
            force_resume_now: AtomicBool::new(false),
            network_poke: tokio::sync::Notify::new(),
            auto_resume_times: Mutex::new(VecDeque::new()),
            turn_started: AtomicBool::new(false),
            turns: AtomicU64::new(0),
            idle_epoch: AtomicU64::new(0),
            mcp_reload_pending: AtomicBool::new(false),
            skills_reload_pending: AtomicBool::new(false),
            memory_reload_pending: AtomicBool::new(false),
            config_sent: Mutex::new(HashSet::new()),
            dirty: Mutex::new(BTreeSet::new()),
            streamed: Mutex::new(Streamed::default()),
            flush_scheduled: AtomicBool::new(false),
            persist_pending: AtomicU32::new(0),
            persist_scheduled: AtomicBool::new(false),
            persist_in_flight: AtomicBool::new(false),
            persisted_before: Mutex::new(None),
            persisted_turns: Mutex::new(None),
            last_context_sync: Mutex::new(None),
            stderr: Mutex::new(VecDeque::new()),
            deleted: Mutex::new(false),
        })
    }

    /// The files already changed when the task started, the folder holding their saved copies,
    /// and the files this task's turns changed.
    pub(crate) fn attribution(&self) -> (Arc<Snapshot>, Option<PathBuf>, Option<Arc<BTreeSet<String>>>) {
        let s = self.state.lock();
        (s.before.clone(), s.saved.as_ref().map(|name| self.shared.paths.store_dir.join(name)), s.touched.clone())
    }

    /// Where the copies of the files already changed as the turns started are kept.
    pub(crate) fn turn_dir(&self) -> PathBuf {
        self.shared.paths.store_dir.join(format!("{}.turn", self.id))
    }

    /// The checkout as the last turn started, with the folder of its copies.
    pub(crate) fn last_turn(&self) -> (PathBuf, Option<Arc<worktree::TurnStart>>, PathBuf) {
        let s = self.state.lock();
        (s.task.cwd.0.clone(), s.history.turns.last().cloned().flatten(), self.turn_dir())
    }

    /// Records the checkout as a turn starts (its message shown): what the turn's changes are
    /// compared with, and what rolling back to its message puts back.
    pub(crate) async fn checkout_before_turn(self: &Arc<Self>, epoch: u64) {
        let (cwd, dir, index, mut earlier) = {
            let s = self.state.lock();
            if s.ephemeral || s.hidden {
                return;
            }
            let index = turn_starts(&s.history.conversation.main.entries).len().saturating_sub(1);
            let earlier: Vec<_> = s.history.turns.iter().take(index).cloned().collect();
            (s.task.cwd.0.clone(), self.turn_dir(), index, earlier)
        };
        // Keep file backup references only for the most recent window of turns so long sessions
        // cannot accumulate unbounded turn blobs on disk.
        let keep_window = worktree::MAX_RETAINED_TURN_SNAPSHOTS.saturating_sub(1);
        if earlier.len() > keep_window {
            let cutoff = earlier.len() - keep_window;
            for slot in &mut earlier[..cutoff] {
                if let Some(prev) = slot
                    && !prev.saved.is_empty()
                {
                    let mut trimmed = (**prev).clone();
                    trimmed.saved.clear();
                    *slot = Some(Arc::new(trimmed));
                }
            }
        }
        let kept = earlier.clone();
        let sessions = self.shared.sessions.clone();
        let task_id = self.id.clone();
        let turn = match vcs(&self.shared, move || {
            let turn = worktree::start_turn(&cwd, &dir)?;
            worktree::prune_turn_copies(&dir, kept.iter().flatten().map(|t| &**t).chain([&turn]));
            let refs = worktree::manifest_entries_with_sizes(&dir);
            let _ = sessions.replace_snapshot_refs(&task_id, "turn", &refs, now_ms());
            Ok(turn)
        })
        .await
        {
            Ok(turn) => Some(Arc::new(turn)),
            Err(e) => {
                tracing::warn!("recording the checkout as a turn of agent task {} starts: {e}", self.id);
                None
            }
        };
        {
            let mut s = self.state.lock();
            if self.shared.shut_down_since(epoch) {
                return;
            }
            s.history.turns = earlier;
            s.history.turns.resize(index, None);
            s.history.turns.push(turn);
        }
        self.schedule_persist_for_epoch(epoch);
    }

    /// Attributes a turn's raw working-tree and commit delta to this task.
    ///
    /// For `Isolation::Worktree` (or outside a repository), every change in the checkout belongs
    /// to this task. For `Isolation::Local`, narrows the delta using this turn's actual tool calls
    /// and excludes paths explicitly mutated by sibling local tasks in the same checkout.
    pub(crate) fn attribute_local_delta(
        &self,
        delta: worktree::TurnDelta,
        turn_started_ms: f64,
    ) -> (Vec<String>, BTreeSet<String>) {
        let Some(base_root) = delta.base_root.as_deref() else {
            let mut all: BTreeSet<String> = delta.worktree.iter().cloned().collect();
            all.extend(delta.committed);
            return (delta.worktree, all);
        };
        let turn_ended_ms = now_ms();
        let evidence = {
            let s = self.state.lock();
            if s.task.isolation != Isolation::Local {
                let mut all: BTreeSet<String> = delta.worktree.iter().cloned().collect();
                all.extend(delta.committed);
                return (delta.worktree, all);
            }
            let turn_entry_start = turn_starts(&s.history.conversation.main.entries).last().copied().unwrap_or(0);
            attribution::collect_turn_evidence(
                &s.history.conversation,
                turn_entry_start,
                base_root,
                &s.task.cwd.0,
                turn_started_ms,
                turn_ended_ms,
            )
        };
        let mut sibling_explicit = BTreeSet::new();
        let siblings: Vec<Arc<Task>> = self
            .shared
            .all_tasks
            .get()
            .and_then(std::sync::Weak::upgrade)
            .map(|reg| reg.read().values().filter(|t| t.id != self.id).cloned().collect())
            .unwrap_or_default();
        for other in siblings {
            let other_s = other.state.lock();
            if other_s.task.isolation != Isolation::Local {
                continue;
            }
            attribution::collect_explicit_mutations_in_window(
                &other_s.history.conversation,
                base_root,
                &other_s.task.cwd.0,
                turn_started_ms,
                turn_ended_ms,
                &mut sibling_explicit,
            );
        }
        attribution::filter_local_turn_changes(
            delta.worktree,
            delta.committed,
            &delta.end,
            &evidence,
            &sibling_explicit,
        )
    }

    /// Records the files that changed in the checkout while the turn ran: the turn's, and in
    /// the project's own checkout also the task's.
    pub(crate) async fn record_turn_changes(self: &Arc<Self>, epoch: u64) {
        let (cwd, turn, _) = self.last_turn();
        let Some(turn) = turn else { return };
        let start = turn.clone();
        let Ok(delta) = vcs(&self.shared, move || worktree::changed_in_turn_detailed(&cwd, &start)).await else {
            return;
        };
        let turn_started_ms = turn.started_ms.unwrap_or_else(now_ms);
        let (in_worktree, all) = self.attribute_local_delta(delta, turn_started_ms);
        {
            let mut s = self.state.lock();
            if self.shared.shut_down_since(epoch) {
                return;
            }
            if !in_worktree.is_empty()
                && let Some(touched) = &s.touched
            {
                let mut touched = (**touched).clone();
                touched.extend(in_worktree);
                s.touched = Some(Arc::new(touched));
            }
            if let Some(last) = s.history.turns.last_mut() {
                *last = Some(Arc::new(worktree::TurnStart { changed: Some(all), ..(*turn).clone() }));
            }
        }
        self.schedule_persist_for_epoch(epoch);
    }

    pub(crate) fn base(&self) -> worktree::TaskBase {
        let s = self.state.lock();
        let cwd = s.task.cwd.0.clone();
        match s.task.isolation {
            Isolation::Local => worktree::TaskBase::Local { cwd, start: s.task.base_commit.clone() },
            Isolation::Worktree => {
                worktree::TaskBase::Worktree { cwd, base: s.task.base_commit.clone().unwrap_or_else(|| "HEAD".into()) }
            }
        }
    }

    pub(crate) fn emit_task(&self) {
        let task = {
            let s = self.state.lock();
            if s.hidden {
                return;
            }
            s.snapshot()
        };
        self.shared.emit(AgentEvent::Task { task: Box::new(task) });
    }

    /// Takes the item and, for Send now, claims an idle turn under the same lock.
    pub(crate) fn take_queued(&self, id: &str, for_send: bool) -> IdeResult<(AgentQueued, bool, u64)> {
        let mut s = self.state.lock();
        let Some(index) = s.task.queue.iter().position(|item| item.id == id) else {
            drop(s);
            self.emit_task();
            return Err(IdeError::new(ErrorKind::OutOfSync, "Message is no longer queued"));
        };
        let item = s.task.queue.remove(index);
        let was_busy = s.busy;
        let epoch = self.shared.shutdown_epoch();
        s.busy |= for_send;
        drop(s);
        self.persist();
        self.emit_task();
        Ok((item, was_busy, epoch))
    }

    /// Shows (or clears) the agent's pending retry; emitted only when it changes.
    pub(crate) fn set_retry(&self, retry: Option<AgentRetry>) {
        {
            let mut s = self.state.lock();
            if s.task.retry == retry {
                return;
            }
            s.task.retry = retry;
        }
        self.emit_task();
    }

    /// Keeps the agent's background tasks that outlive its turn. Returns whether the last
    /// one just finished, so the idle release starts over from this report.
    pub(crate) fn set_background_tasks(&self, tasks: Vec<Value>) -> bool {
        let (emptied, shown) = {
            let mut state = self.state.lock();
            if state.background_tasks == tasks {
                return false;
            }
            let emptied = !state.background_tasks.is_empty() && tasks.is_empty();
            let background = shown_background(&tasks, &state.task.background);
            let shown = background != *state.task.background;
            *state.task.background = background;
            state.background_tasks = tasks;
            if emptied {
                // Void a release scheduled while the tasks still ran: it would stop the
                // agent sooner than the usual delay after this one.
                self.idle_epoch.fetch_add(1, Ordering::AcqRel);
            }
            (emptied, shown)
        };
        if shown {
            self.emit_task();
        }
        emptied
    }

    pub(crate) fn clear_shown_background(&self) {
        let cleared = !std::mem::take(&mut self.state.lock().task.background).is_empty();
        if cleared {
            self.emit_task();
        }
    }

    /// Starts or ends an autonomous turn: one the agent began itself, such as when a
    /// background task woke it. It is busy like a prompted turn, so messages sent now queue
    /// and Stop cancels it; the agent's own idle report ends it.
    pub(crate) fn set_autonomous(self: &Arc<Self>, running: bool, epoch: u64) {
        if running {
            let started = {
                let mut s = self.state.lock();
                if self.shared.shut_down_since(epoch) || s.busy || s.task.status != AgentStatus::Ready {
                    return;
                }
                s.autonomous = true;
                s.busy = true;
                s.active_scheduled_turn = None;
                s.change_status(AgentStatus::Running, None);
                true
            };
            if started {
                self.persist_for_epoch(epoch);
                self.emit_task();
            }
            return;
        }
        let (dirty, stopped, next) = {
            let mut s = self.state.lock();
            if self.shared.shut_down_since(epoch) || !s.autonomous {
                return;
            }
            if s.task.status == AgentStatus::Archived {
                s.autonomous = false;
                s.busy = false;
                return;
            }
            s.autonomous = false;
            let stopped = self.explicit_stop.swap(false, Ordering::AcqRel);
            self.cancel_pending.store(false, Ordering::Release);
            self.send_now.store(false, Ordering::Release);
            let dirty = self.end_turn(&mut s, Some(now_ms()));
            s.busy = false;
            s.active_scheduled_turn = None;
            let next = if stopped || s.task.queue.is_empty() {
                s.change_status(AgentStatus::Ready, None);
                if !stopped {
                    s.task.unread = true;
                }
                None
            } else {
                let item = s.task.queue.remove(0);
                s.busy = true;
                s.pending_prompt = Some(item.prompt.clone());
                s.active_scheduled_turn = item.scheduled.clone();
                s.change_status(AgentStatus::Running, None);
                Some((item.prompt, item.scheduled))
            };
            (dirty, stopped, next)
        };
        self.mark_dirty(dirty);
        self.persist_for_epoch(epoch);
        self.emit_task();
        if !stopped && next.is_none() {
            self.emit_attention(AgentAttentionReason::Finished);
        }
        if let Some((prompt, scheduled)) = next {
            let task = self.clone();
            self.shared.runtime.spawn(async move { task.run_scheduled(prompt, scheduled, epoch).await });
        } else {
            self.release_when_idle();
        }
    }

    pub(crate) fn set_status(&self, status: AgentStatus, error: Option<String>) {
        self.state.lock().change_status(status, error);
        // Saved first: whoever reacts to the status change finds it on disk.
        self.persist();
        self.emit_task();
    }

    /// Like [`Self::set_status`], but drops the update if `shutdown()` ran since `epoch`.
    pub(crate) fn finish_status_for_epoch(
        &self,
        status: AgentStatus,
        error: Option<String>,
        mark_unread: bool,
        epoch: u64,
    ) -> bool {
        let context_action = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return false;
            }
            {
                let mut s = self.state.lock();
                s.change_status(status, error);
                if mark_unread {
                    s.task.unread = true;
                }
            }
            self.persist_locked(*deleted)
        };
        self.dispatch_context_action(context_action);
        self.emit_task();
        true
    }

    /// `Running` again after the agent started or a request was answered: the turn's next stop
    /// saves what changed, and the turn start saved the message that began it.
    pub(crate) fn resume_running(self: &Arc<Self>, epoch: u64) {
        {
            let mut s = self.state.lock();
            if self.shared.shut_down_since(epoch) {
                return;
            }
            s.change_status(AgentStatus::Running, None);
        }
        self.schedule_persist_for_epoch(epoch);
        self.emit_task();
    }

    pub(crate) fn emit_attention(&self, reason: AgentAttentionReason) {
        if self.state.lock().hidden {
            return;
        }
        let n = self.shared.attention_seq.fetch_add(1, Ordering::Relaxed);
        let tag = match reason {
            AgentAttentionReason::Finished => "finished",
            AgentAttentionReason::Input => "input",
            AgentAttentionReason::Failed => "failed",
        };
        self.shared.emit(AgentEvent::Attention {
            task: self.id.clone(),
            event_id: format!("{}:{tag}:{n}", self.id),
            reason,
        });
    }

    /// After NeedsInput + optional auto-approve: notify only when the user must still answer.
    pub(crate) fn emit_attention_if_input_pending(self: &Arc<Self>, epoch: u64) {
        let pending = !self.permissions.lock().is_empty();
        let (waiting, marked_unread) = {
            let mut s = self.state.lock();
            let waiting = pending && s.task.status == AgentStatus::NeedsInput;
            let marked_unread = if waiting && !s.task.unread {
                s.task.unread = true;
                true
            } else {
                false
            };
            (waiting, marked_unread)
        };
        if marked_unread {
            self.schedule_persist_for_epoch(epoch);
            self.emit_task();
        }
        if waiting {
            self.emit_attention(AgentAttentionReason::Input);
        }
    }

    fn dispatch_context_action(&self, action: ContextAction) {
        match action {
            ContextAction::None => {}
            ContextAction::Delete => self.shared.enqueue_context_sync(self.id.clone(), None),
            ContextAction::Sync(input) => self.shared.enqueue_context_sync(self.id.clone(), input),
        }
    }

    pub(crate) fn persist(&self) {
        let context_action = {
            let deleted = self.deleted.lock();
            self.persist_locked(*deleted)
        };
        self.dispatch_context_action(context_action);
    }

    pub(crate) fn persist_for_epoch(&self, epoch: u64) {
        let context_action = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return;
            }
            self.persist_locked(*deleted)
        };
        self.dispatch_context_action(context_action);
    }

    fn persist_locked(&self, deleted: bool) -> ContextAction {
        {
            let s = self.state.lock();
            if deleted || s.ephemeral || s.hidden {
                return ContextAction::None;
            }
        }
        let pending = self.persist_pending.swap(0, Ordering::AcqRel);
        enum PersistPayload {
            MetadataOnly {
                updated_ms: f64,
                doc: Value,
                delete_context: bool,
            },
            Full {
                doc: Value,
                before_unchanged: bool,
                turns_unchanged: bool,
                next_before: Option<std::sync::Weak<Snapshot>>,
                next_turns: Option<Vec<Option<std::sync::Weak<worktree::TurnStart>>>>,
                context_action: ContextAction,
            },
        }
        let payload = {
            let s = self.state.lock();
            if !s.history.is_loaded() {
                // Metadata-only update (e.g. rename or archive) on an unopened task: avoid loading
                // its entire conversation from DuckDB just to rewrite unchanged entries.
                let mut doc = json!({
                    "task": &s.task,
                    "sessionId": &s.session_id,
                    "entries": [],
                    "wanted": &s.wanted,
                    "saved": &s.saved,
                    "subagents": [],
                    "pendingRollback": s.pending_rollback,
                    "titleRenamed": s.title_renamed,
                    "ephemeral": s.ephemeral,
                });
                if let Some(pending_switch) = &s.pending_model {
                    doc["pendingSwitch"] = json!(pending_switch);
                }
                if let Some(touched) = &s.touched {
                    doc["touched"] = json!(&**touched);
                }
                if let Some(auto_title) = &s.auto_title {
                    doc["autoTitle"] = json!(auto_title);
                }
                if s.needs_handoff {
                    doc["needsHandoff"] = json!(true);
                }
                if let Some(pending_native_fork) = &s.pending_native_fork {
                    doc["pendingNativeFork"] = json!(pending_native_fork);
                }
                if !s.applied_files.is_empty() {
                    doc["appliedFiles"] = json!(&s.applied_files);
                }
                if let Some(pending_judge) = &s.pending_judge {
                    doc["pendingJudge"] = json!(pending_judge);
                }
                PersistPayload::MetadataOnly {
                    updated_ms: s.task.updated_ms,
                    doc,
                    delete_context: s.task.status == AgentStatus::Archived,
                }
            } else {
                if s.history.unreadable {
                    tracing::warn!("not saving agent task {}: its conversation couldn't be read", self.id);
                    return ContextAction::None;
                }
                let before_unchanged = self
                    .persisted_before
                    .lock()
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .is_some_and(|prev| Arc::ptr_eq(&prev, &s.before));
                let turns_unchanged = self.persisted_turns.lock().as_ref().is_some_and(|prev| {
                    prev.len() == s.history.turns.len()
                        && prev.iter().zip(&s.history.turns).all(|(w, cur)| match (w, cur) {
                            (None, None) => true,
                            (Some(w), Some(arc)) => w.upgrade().is_some_and(|p| Arc::ptr_eq(&p, arc)),
                            _ => false,
                        })
                });
                let mut doc = json!({
                    "task": &s.task,
                    "sessionId": &s.session_id,
                    "entries": &s.history.conversation.main.entries,
                    "wanted": &s.wanted,
                    "saved": &s.saved,
                    "subagents": s.history.conversation.serialized_subagents(),
                    "pendingRollback": s.pending_rollback,
                    "titleRenamed": s.title_renamed,
                    "ephemeral": s.ephemeral,
                });
                if !before_unchanged && !s.before.is_empty() {
                    doc["before"] = json!(&*s.before);
                }
                if let Some(pending_switch) = &s.pending_model {
                    doc["pendingSwitch"] = json!(pending_switch);
                }
                if let Some(touched) = &s.touched {
                    doc["touched"] = json!(&**touched);
                }
                if !turns_unchanged && !s.history.turns.is_empty() {
                    doc["turns"] = json!(s.history.turns.iter().map(|t| t.as_deref()).collect::<Vec<_>>());
                }
                if let Some(auto_title) = &s.auto_title {
                    doc["autoTitle"] = json!(auto_title);
                }
                if s.needs_handoff {
                    doc["needsHandoff"] = json!(true);
                }
                if let Some(pending_native_fork) = &s.pending_native_fork {
                    doc["pendingNativeFork"] = json!(pending_native_fork);
                }
                if !s.applied_files.is_empty() {
                    doc["appliedFiles"] = json!(&s.applied_files);
                }
                if let Some(pending_judge) = &s.pending_judge {
                    doc["pendingJudge"] = json!(pending_judge);
                }
                let next_before = (!before_unchanged).then(|| Arc::downgrade(&s.before));
                let next_turns = (!turns_unchanged)
                    .then(|| s.history.turns.iter().map(|t| t.as_ref().map(Arc::downgrade)).collect());

                let context_action = if !self.shared.has_context_store() {
                    ContextAction::None
                } else {
                    let is_streaming = s.busy || matches!(s.task.status, AgentStatus::Running | AgentStatus::Starting);
                    let now = std::time::Instant::now();
                    let should_sync = if !is_streaming {
                        true
                    } else {
                        self.last_context_sync.lock().is_none_or(|prev| now.duration_since(prev) >= CONTEXT_SYNC_DELAY)
                    };
                    if should_sync {
                        *self.last_context_sync.lock() = Some(now);
                        ContextAction::Sync(crate::context_store::extract_session_context(
                            &self.shared.paths.project_root,
                            &s,
                        ))
                    } else {
                        ContextAction::None
                    }
                };
                PersistPayload::Full { doc, before_unchanged, turns_unchanged, next_before, next_turns, context_action }
            }
        };
        match payload {
            PersistPayload::MetadataOnly { updated_ms, doc, delete_context } => {
                if let Err(e) = self.shared.sessions.save_metadata(&self.id, updated_ms, &doc) {
                    self.persist_pending.fetch_add(pending.max(1), Ordering::AcqRel);
                    tracing::warn!("saving agent task metadata {}: {e}", self.id);
                    ContextAction::None
                } else if delete_context {
                    ContextAction::Delete
                } else {
                    ContextAction::None
                }
            }
            PersistPayload::Full {
                doc,
                before_unchanged,
                turns_unchanged,
                next_before,
                next_turns,
                context_action,
            } => {
                let result = ide_store::sessions::AgentTaskRow::from_document(doc).and_then(|mut row| {
                    if before_unchanged {
                        row = row.with_unchanged_before();
                    }
                    if turns_unchanged {
                        row = row.with_unchanged_turns();
                    }
                    self.shared.sessions.save(&row)
                });
                if let Err(e) = result {
                    self.persist_pending.fetch_add(pending.max(1), Ordering::AcqRel);
                    tracing::warn!("saving agent task {}: {e}", self.id);
                    ContextAction::None
                } else {
                    if let Some(weak) = next_before {
                        *self.persisted_before.lock() = Some(weak);
                    }
                    if let Some(weaks) = next_turns {
                        *self.persisted_turns.lock() = Some(weaks);
                    }
                    context_action
                }
            }
        }
    }

    /// Settles any turn interrupted by `shutdown()` and flushes unsaved state without
    /// rewriting untouched or archived tasks.
    pub(crate) fn finish_shutdown(&self, was_live: bool, reason: AgentShutdownReason) {
        let context_action = {
            let deleted = self.deleted.lock();
            let auto_resume_once = self.auto_resume_on_close.swap(false, Ordering::AcqRel);
            let settled = {
                let mut s = self.state.lock();
                let archived = s.task.status == AgentStatus::Archived;
                let in_flight = !archived
                    && (s.busy
                        || matches!(
                            s.task.status,
                            AgentStatus::Running | AgentStatus::NeedsInput | AgentStatus::Starting
                        ));
                if was_live || s.busy || in_flight {
                    let was_waiting_for_input = s.task.status == AgentStatus::NeedsInput;
                    s.busy = false;
                    s.autonomous = false;
                    s.active_scheduled_turn = None;
                    if let Some(unsent) = s.pending_prompt.take()
                        && !archived
                    {
                        let attachments = unsent
                            .files
                            .iter()
                            .map(|f| file_name(&f.0))
                            .chain(unsent.images.iter().map(|i| i.name.clone().unwrap_or_else(|| "image".into())))
                            .collect();
                        s.history.conversation.main.push(AgentEntry::User {
                            text: unsent.text,
                            attachments,
                            images: unsent.images,
                            sent_ms: Some(now_ms()),
                            done_ms: None,
                            steered: false,
                            recovery: None,
                            retry_attempt: None,
                        });
                    }
                    if in_flight {
                        let approval_mode = config::approval_fingerprint(&s.task.config);
                        s.task.status = AgentStatus::Ready;
                        s.task.error = None;
                        s.task.unread = true;
                        s.task.interrupted = Some(Box::new(AgentInterrupted {
                            reason: reason.into(),
                            at_ms: now_ms(),
                            was_waiting_for_input,
                            approval_mode,
                            auto_resume_once: auto_resume_once && !was_waiting_for_input,
                        }));
                    }
                    s.task.retry = None;
                    s.task.background.clear();
                    s.background_tasks.clear();
                    if s.history.is_loaded() {
                        s.history.conversation.settle(now_ms());
                    }
                    true
                } else {
                    false
                }
            };
            if settled {
                self.cancel_pending.store(false, Ordering::Release);
                self.explicit_stop.store(false, Ordering::Release);
                self.send_now.store(false, Ordering::Release);
            }
            let action = if settled || self.persist_pending.load(Ordering::Acquire) > 0 {
                self.persist_locked(*deleted)
            } else {
                ContextAction::None
            };
            self.persist_scheduled.store(false, Ordering::Release);
            action
        };
        self.dispatch_context_action(context_action);
    }

    /// Runs `persist()` on a blocking worker, coalescing concurrent triggers per task so streaming
    /// notifications never block the caller thread or queue redundant DuckDB writes.
    pub(crate) fn flush_persist_async_for_epoch(self: &Arc<Self>, epoch: u64) {
        if self.shared.shut_down_since(epoch) {
            return;
        }
        if self.persist_in_flight.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return;
        }
        let task = Arc::clone(self);
        self.shared.runtime.spawn_blocking(move || {
            loop {
                if task.shared.shut_down_since(epoch) {
                    task.persist_in_flight.store(false, Ordering::Release);
                    break;
                }
                task.persist_for_epoch(epoch);
                task.persist_in_flight.store(false, Ordering::Release);
                if task.shared.shut_down_since(epoch)
                    || task.persist_pending.load(Ordering::Acquire) == 0
                    || *task.deleted.lock()
                {
                    break;
                }
                if task.persist_in_flight.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
                    break;
                }
            }
        });
    }

    pub(crate) fn schedule_persist(self: &Arc<Self>) {
        let epoch = self.shared.shutdown_epoch();
        self.schedule_persist_for_epoch(epoch);
    }

    pub(crate) fn schedule_persist_for_epoch(self: &Arc<Self>, epoch: u64) {
        if self.shared.shut_down_since(epoch) {
            return;
        }
        if self.persist_pending.fetch_add(1, Ordering::AcqRel) + 1 >= PERSIST_MESSAGES {
            self.flush_persist_async_for_epoch(epoch);
        }
        if !self.persist_scheduled.swap(true, Ordering::AcqRel) {
            let task = self.clone();
            self.shared.runtime.spawn(async move {
                tokio::time::sleep(PERSIST_DELAY).await;
                if task.shared.shut_down_since(epoch) {
                    return;
                }
                task.persist_scheduled.store(false, Ordering::Release);
                if task.persist_pending.load(Ordering::Acquire) > 0 {
                    task.flush_persist_async_for_epoch(epoch);
                }
            });
        }
    }

    pub(crate) fn mark_dirty(self: &Arc<Self>, indices: impl IntoIterator<Item = (Session, usize)>) {
        self.dirty.lock().extend(indices);
        self.schedule_persist();
        if !self.flush_scheduled.swap(true, Ordering::AcqRel) {
            let task = self.clone();
            self.shared.runtime.spawn(async move {
                tokio::time::sleep(FLUSH_DELAY).await;
                task.flush_scheduled.store(false, Ordering::Release);
                task.flush();
            });
        }
    }

    pub(crate) fn flush(&self) {
        let indices = std::mem::take(&mut *self.dirty.lock());
        let events: Vec<AgentEvent> = {
            let s = self.state.lock();
            if s.hidden {
                return;
            }
            let mut streamed = self.streamed.lock();
            indices
                .into_iter()
                .filter_map(|(subagent, i)| {
                    let entry = s.history.conversation.timeline(&subagent)?.entries.get(i)?;
                    entry_event(&self.id, &mut streamed, subagent, i, entry)
                })
                .collect()
        };
        for e in events {
            self.shared.emit(e);
        }
    }

    /// Folds an update made here (not by the agent) into the main conversation.
    pub(crate) fn apply_local(self: &Arc<Self>, update: &Value) {
        let changed = self.state.lock().history.conversation.apply(None, update, now_ms());
        self.mark_dirty(changed);
    }

    pub(crate) async fn shell(self: &Arc<Self>, command: &str, cwd: &Path, cancel: &ide_core::CancellationToken) {
        let _keep_awake = keep_awake::acquire();
        let call = format!("shell-{}", uuid::Uuid::new_v4().simple());
        self.apply_local(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": call,
            "title": format!("! {command}"),
            "kind": "execute",
            "status": "in_progress",
        }));
        let ran = shell::run(command, cwd, cancel).await;
        let status = if ran.code == Some(0) { "completed" } else { "failed" };
        self.apply_local(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": call,
            "status": status,
            "content": [{ "type": "content", "content": { "type": "text", "text": ran.shown() } }],
        }));
        self.state.lock().shell_context.push(ran.context(command));
        self.persist();
    }

    /// Removes the task's own entries and returns them.
    pub(crate) fn take_entries(self: &Arc<Self>) -> Vec<AgentEntry> {
        let (entries, hidden) = {
            let mut s = self.state.lock();
            let entries = s.history.conversation.main.entries.clone();
            s.history.conversation.truncate(0);
            (entries, s.hidden)
        };
        self.streamed.lock().clear();
        if !hidden {
            self.shared.emit(AgentEvent::Truncated { task: self.id.clone(), length: 0 });
        }
        entries
    }

    pub(crate) fn push_entry(self: &Arc<Self>, entry: AgentEntry) -> usize {
        let i = self.state.lock().history.conversation.main.push(entry);
        self.mark_dirty([(None, i)]);
        i
    }

    /// Verifies that a worktree task's `cwd` still resolves strictly inside its own worktree
    /// checkout root under `worktrees_dir`, canonicalizing `s.task.cwd` in place.
    pub(crate) fn verify_worktree_cwd_confined(&self) -> IdeResult<PathBuf> {
        let (isolation, cwd) = {
            let s = self.state.lock();
            (s.task.isolation, s.task.cwd.0.clone())
        };
        if isolation != Isolation::Worktree {
            return Ok(cwd);
        }
        let canon_cwd = worktree::verify_confined_worktree_cwd(&self.shared.paths.worktrees_dir, &cwd)?;
        if canon_cwd != cwd {
            self.state.lock().task.cwd = IpcPath(canon_cwd.clone());
        }
        Ok(canon_cwd)
    }

    pub(crate) async fn enforce_scheduled_permissions_inner(
        self: &Arc<Self>,
        mode: Option<automation::AutomationPermissionMode>,
        extra_choices: &[AgentConfigChoice],
    ) -> IdeResult<()> {
        let interactive = self
            .shared
            .new_task_approvals
            .read()
            .as_ref()
            .map(|h| h())
            .unwrap_or(ide_core::settings::NewTaskApprovals::Bypass);
        let base = {
            let provider = self.state.lock().task.provider.clone();
            self.shared.base_id(&provider)
        };
        let mut non_approval_choices = {
            let mut s = self.state.lock();
            let model_opt_id =
                s.task.config.iter().find(|o| o.category.as_deref() == Some("model")).map(|o| o.id.clone());
            let current_model = model_of(&s.task.config);
            let switching_model = extra_choices.iter().any(|c| {
                (model_opt_id.as_deref() == Some(c.id.as_str()) || c.id == "model")
                    && current_model.as_deref() != Some(c.value.as_str())
            });
            if switching_model {
                let per_model_ids: HashSet<String> =
                    s.task.config.iter().filter(|o| config::is_per_model_option(o)).map(|o| o.id.clone()).collect();
                s.wanted.retain(|c| !per_model_ids.contains(&c.id) && !config::is_per_model_option_id(&c.id));
            }
            for choice in extra_choices {
                if let Some(existing) = s.wanted.iter_mut().find(|c| c.id == choice.id) {
                    existing.value = choice.value.clone();
                } else {
                    s.wanted.push(choice.clone());
                }
            }
            let mut target_config = s.task.config.clone();
            let mut target_wanted = s.wanted.clone();
            config::clamp_automation_permissions(&base, mode, interactive, &mut target_config, &mut target_wanted);
            s.wanted = target_wanted;
            let non_approval: Vec<AgentConfigChoice> = extra_choices
                .iter()
                .filter(|c| {
                    let known_approval =
                        s.task.config.iter().find(|o| o.id == c.id).is_some_and(config::is_approval_option);
                    !known_approval && !config::is_approval_option_id(&c.id)
                })
                .cloned()
                .collect();
            non_approval
        };
        self.persist();

        let live = self.live.lock().clone().filter(|l| !l.peer.is_closed());
        if let Some(live) = live {
            // Apply model first so updated per-model configOptions (effort, context_tier, fast…)
            // are merged before applying per-model choices.
            {
                let s = self.state.lock();
                non_approval_choices.sort_by_key(|c| match s.task.config.iter().find(|o| o.id == c.id) {
                    Some(o) if o.category.as_deref() == Some("model") => 0,
                    Some(o) if config::is_per_model_option(o) => 2,
                    None if c.id == "model" => 0,
                    None if config::is_per_model_option_id(&c.id) => 2,
                    _ => 1,
                });
            }

            for choice in non_approval_choices {
                let Some(target_opt) = self.state.lock().task.config.iter().find(|o| o.id == choice.id).cloned() else {
                    continue;
                };
                if config::is_approval_option(&target_opt) {
                    continue;
                }
                let already =
                    target_opt.id != "service_tier" && target_opt.current.as_deref() == Some(choice.value.as_str());
                if already || !target_opt.values.iter().any(|v| v.value == choice.value) {
                    continue;
                }
                {
                    let mut sent = self.config_sent.lock();
                    sent.retain(|(id, _)| id != &choice.id);
                    sent.insert((choice.id.clone(), choice.value.clone()));
                }
                let (method, mut params) = config::set_request(&target_opt, &choice.value);
                params["sessionId"] = json!(live.session);
                match live.peer.request::<_, Value>(method, params, None).await {
                    Ok(reply) => {
                        let mut s = self.state.lock();
                        if let Some(options) = reply.get("configOptions") {
                            config::merge_update(&mut s.task.config, options);
                        } else {
                            if target_opt.category.as_deref() == Some("model")
                                && target_opt.current.as_deref() != Some(choice.value.as_str())
                            {
                                s.task.config.retain(|o| !config::is_per_model_option(o));
                            }
                            if let Some(o) = s.task.config.iter_mut().find(|o| o.id == choice.id) {
                                o.current = Some(choice.value.clone());
                            }
                        }
                        s.task.model = model_of(&s.task.config).or(s.task.model.take());
                        sync_usage_context_size(&mut s.task);
                    }
                    Err(e) => {
                        tracing::warn!(
                            "agent task {}: setting automation config {} to {} failed: {}",
                            self.id,
                            choice.id,
                            choice.value,
                            self.describe(e)
                        );
                    }
                }
            }

            // Recompute approval diffs against the post-model-switch config and enforce strictly.
            let to_apply = {
                let mut s = self.state.lock();
                let mut target_config = s.task.config.clone();
                let mut target_wanted = s.wanted.clone();
                config::clamp_automation_permissions(&base, mode, interactive, &mut target_config, &mut target_wanted);
                let mut diffs = Vec::new();
                for next_opt in &target_config {
                    let prev_cur =
                        s.task.config.iter().find(|o| o.id == next_opt.id).and_then(|o| o.current.as_deref());
                    if let Some(next_val) = next_opt.current.as_deref()
                        && prev_cur != Some(next_val)
                        && next_opt.values.iter().any(|v| v.value == next_val)
                    {
                        diffs.push((next_opt.id.clone(), next_val.to_owned()));
                    }
                }
                s.wanted = target_wanted;
                diffs
            };

            for (opt_id, val) in to_apply {
                let Some(target_opt) = self.state.lock().task.config.iter().find(|o| o.id == opt_id).cloned() else {
                    continue;
                };
                if opt_id == config::CURSOR_APPROVAL {
                    if let Some(o) = self.state.lock().task.config.iter_mut().find(|o| o.id == opt_id) {
                        o.current = Some(val);
                    }
                    continue;
                }
                let (method, mut params) = config::set_request(&target_opt, &val);
                params["sessionId"] = json!(live.session);
                let reply: Value = live.peer.request(method, params, None).await.map_err(|e| {
                    IdeError::internal(format!(
                        "Agent rejected required approval setting ({opt_id}={val}): {}",
                        self.describe(e)
                    ))
                })?;
                if let Some(options) = reply.get("configOptions") {
                    config::merge_update(&mut self.state.lock().task.config, options);
                } else if let Some(o) = self.state.lock().task.config.iter_mut().find(|o| o.id == opt_id) {
                    o.current = Some(val);
                }
            }
            let current_cfg = self.state.lock().task.config.clone();
            config::verify_automation_ceiling(&base, mode, interactive, &current_cfg).map_err(IdeError::invalid)?;
            self.approve_pending();
            self.persist();
            self.emit_task();
        }
        Ok(())
    }

    async fn check_scheduled_dispatch_guard(self: &Arc<Self>, meta: &ScheduledTurnMeta) -> Result<(), String> {
        self.verify_worktree_cwd_confined().map_err(|e| e.to_string())?;
        let (project_root, isolation) = {
            let s = self.state.lock();
            (
                s.task
                    .project_root
                    .as_ref()
                    .map(|p| p.0.clone())
                    .unwrap_or_else(|| self.shared.paths.project_root.clone()),
                s.task.isolation,
            )
        };
        if let Some(check) = self.shared.dispatch_trust.read().clone() {
            check(&project_root, isolation)?;
        }
        self.enforce_scheduled_permissions_inner(meta.permissions, &meta.extra_choices).await.map_err(|e| e.to_string())
    }

    /// Runs `prompt`, then the queued messages, until the queue is empty, a turn fails, or
    /// the user stops one. The caller set `busy`.
    pub(crate) async fn run_scheduled(
        self: Arc<Self>,
        prompt: AgentPrompt,
        scheduled: Option<ScheduledTurnMeta>,
        epoch: u64,
    ) {
        self.run_with_recovery(prompt, scheduled, None, epoch).await;
    }

    pub(crate) async fn run_with_recovery(
        self: Arc<Self>,
        mut prompt: AgentPrompt,
        mut scheduled: Option<ScheduledTurnMeta>,
        mut recovery: Option<InterruptionReason>,
        epoch: u64,
    ) {
        let _keep_awake = keep_awake::acquire();
        self.explicit_stop.store(false, Ordering::Release);
        self.force_resume_now.store(false, Ordering::Release);
        let mut network_resumes_this_turn: u32 = 0;
        let mut capacity_retries = 0;
        let mut antigravity_not_found_retries = 0;
        loop {
            if self.shared.shut_down_since(epoch) {
                return;
            }
            self.state.lock().active_scheduled_turn = scheduled.clone();
            // Scheduled choices are applied by the dispatch guard with the approval ceiling.
            let choices = if scheduled.is_some() { &[][..] } else { prompt.target_config.as_slice() };
            if let Some(target) = &prompt.target_provider
                && let Err(reason) = self.prepare_handoff(target, choices, epoch).await
            {
                if self.shared.shut_down_since(epoch) {
                    return;
                }
                {
                    let mut s = self.state.lock();
                    s.busy = false;
                    s.active_scheduled_turn = None;
                    s.pending_prompt = None;
                    s.task
                        .queue
                        .insert(0, AgentQueued { id: uuid::Uuid::new_v4().simple().to_string(), prompt, scheduled });
                    s.change_status(AgentStatus::Failed, Some(reason.clone()));
                }
                self.push_entry(AgentEntry::Error { message: reason });
                self.persist_for_epoch(epoch);
                self.emit_task();
                return;
            }
            if recovery.is_none() || recovery == Some(InterruptionReason::CursorCapacity) {
                if let Err(err) = self.verify_worktree_cwd_confined() {
                    self.state.lock().active_scheduled_turn = None;
                    return self.fail(Failure::from(err.to_string()), epoch);
                }
                if let Some(ref meta) = scheduled
                    && let Err(reason) = self.check_scheduled_dispatch_guard(meta).await
                {
                    if let Some(on_blocked) = self.shared.scheduled_blocked.read().clone() {
                        on_blocked(meta, &reason);
                    }
                    {
                        let mut s = self.state.lock();
                        s.active_scheduled_turn = None;
                        s.pending_prompt = None;
                        s.task.queue.retain(|q| q.scheduled.is_none());
                    }
                    return self.fail(Failure::from(reason), epoch);
                }
            }
            // The message shows before the checkout is recorded, which can take a while in a large repository.
            let retry_attempt = if recovery == Some(InterruptionReason::CursorCapacity) && capacity_retries > 0 {
                Some(capacity_retries as u32)
            } else if antigravity_not_found_retries > 0 {
                Some(antigravity_not_found_retries as u32)
            } else {
                None
            };
            if !self.show_prompt(&prompt, recovery.take(), retry_attempt, epoch) {
                self.state.lock().active_scheduled_turn = None;
                return;
            }
            self.checkout_before_turn(epoch).await;
            if self.shared.shut_down_since(epoch) {
                return;
            }
            let mut result = self.turn(&prompt, epoch).await;
            if self.shared.shut_down_since(epoch) {
                return;
            }
            tokio::time::sleep(TURN_GRACE).await;
            if self.shared.shut_down_since(epoch) {
                return;
            }
            self.record_turn_changes(epoch).await;
            if self.shared.shut_down_since(epoch) {
                return;
            }
            // Cursor ACP ends the turn successfully even when its final response is a
            // capacity error. Check after TURN_GRACE so trailing chunks have arrived.
            if let Some(error) = self.cursor_retriable_error(&result) {
                if self.cancel_pending.load(Ordering::Acquire) || self.send_now.load(Ordering::Acquire) {
                    result = Ok("cancelled".into());
                } else if let Some(&delay) = CURSOR_RETRY_DELAYS.get(capacity_retries) {
                    capacity_retries += 1;
                    if self.wait_for_cursor_retry(capacity_retries, delay, &error, epoch).await {
                        let quiet = self.turn_was_quiet();
                        let changed = self.end_turn(&mut self.state.lock(), Some(now_ms()));
                        self.mark_dirty(changed);
                        recovery = Some(InterruptionReason::CursorCapacity);
                        prompt = retry_prompt(prompt, quiet, InterruptionReason::CursorCapacity);
                        continue;
                    }
                    if self.shared.shut_down_since(epoch) {
                        return;
                    }
                    result = Ok("cancelled".into());
                } else {
                    self.settle_interrupted(InterruptionReason::CursorCapacity, epoch);
                    return;
                }
            }
            // Antigravity (`agy` / `daily-cloudcode-pa`) occasionally drops an ephemeral
            // server-side entity mid-session and fails with `NOT_FOUND (code 404): Requested
            // entity was not found.`. Retry automatically when the session has already shown
            // valid model progress so long turns recover instead of aborting.
            if let Some(error) = self.antigravity_retriable_not_found(&result) {
                if self.cancel_pending.load(Ordering::Acquire)
                    || self.explicit_stop.load(Ordering::Acquire)
                    || self.send_now.load(Ordering::Acquire)
                {
                    result = Ok("cancelled".into());
                } else if let Some(&delay) = ANTIGRAVITY_NOT_FOUND_RETRY_DELAYS.get(antigravity_not_found_retries) {
                    antigravity_not_found_retries += 1;
                    let notice = format!("Antigravity returned transient 404 ({error}); retrying");
                    if self
                        .wait_for_retry_delay(
                            antigravity_not_found_retries,
                            ANTIGRAVITY_NOT_FOUND_RETRY_DELAYS.len(),
                            delay,
                            &notice,
                            epoch,
                        )
                        .await
                    {
                        self.set_retry(None);
                        // On the second retry, recycle the `agy` child process so any stale
                        // server-side context/cache handle is dropped before reloading.
                        if antigravity_not_found_retries >= 2
                            && let Some(live) = self.live.lock().take()
                        {
                            live.peer.kill();
                            self.cancel_permissions();
                        }
                        let quiet = self.turn_was_quiet();
                        let changed = self.end_turn(&mut self.state.lock(), Some(now_ms()));
                        self.mark_dirty(changed);
                        prompt = if quiet {
                            AgentPrompt { target_provider: None, target_config: Vec::new(), ..prompt }
                        } else {
                            AgentPrompt {
                                target_provider: None,
                                target_config: Vec::new(),
                                text: "The previous turn was interrupted by a transient Antigravity API error (NOT_FOUND 404: Requested entity was not found). Inspect the current workspace and git state before repeating any side-effecting commands, then continue from where you left off.".into(),
                                files: Vec::new(),
                                images: Vec::new(),
                            }
                        };
                        recovery = None;
                        continue;
                    }
                    self.set_retry(None);
                    if self.shared.shut_down_since(epoch) {
                        return;
                    }
                    result = Ok("cancelled".into());
                }
            }
            let explicit_stop = self.explicit_stop.swap(false, Ordering::AcqRel);
            if explicit_stop && result.is_err() {
                result = Ok("cancelled".into());
            }
            self.cancel_pending.store(false, Ordering::Release);
            if let Err(ref failure) = result
                && failure.network
                && !explicit_stop
            {
                let window_mins = self.effective_recovery_window_mins();
                if window_mins == 0 {
                    self.settle_interrupted(InterruptionReason::NetworkTimeout, epoch);
                    return;
                }
                if network_resumes_this_turn < MAX_NETWORK_RESUMES_PER_TURN {
                    // Kill any broken child session before waiting for network to return.
                    if let Some(live) = self.live.lock().take() {
                        live.peer.kill();
                        self.cancel_permissions();
                    }
                    match self.wait_for_network(&failure.message, now_ms(), epoch).await {
                        NetworkWaitOutcome::ShutDown => return,
                        NetworkWaitOutcome::Cancelled => {
                            result = Ok("cancelled".into());
                        }
                        NetworkWaitOutcome::Expired => {
                            self.settle_interrupted(InterruptionReason::NetworkTimeout, epoch);
                            return;
                        }
                        NetworkWaitOutcome::Recovered { forced } => {
                            if forced || self.record_auto_resume_attempt(now_ms()) {
                                let quiet = self.turn_was_quiet();
                                let changed = self.end_turn(&mut self.state.lock(), Some(now_ms()));
                                self.mark_dirty(changed);
                                network_resumes_this_turn += 1;
                                prompt = retry_prompt(prompt, quiet, InterruptionReason::NetworkTimeout);
                                recovery = Some(InterruptionReason::NetworkTimeout);
                                continue;
                            } else {
                                self.settle_interrupted(InterruptionReason::NetworkTimeout, epoch);
                                return;
                            }
                        }
                    }
                }
            }
            let send_now = self.send_now.swap(false, Ordering::AcqRel);
            let (changed, next, archived) = {
                let mut s = self.state.lock();
                if self.shared.shut_down_since(epoch) {
                    return;
                }
                let changed = self.end_turn(&mut s, Some(now_ms()));
                let archived = s.task.status == AgentStatus::Archived;
                let go_on = !archived
                    && match &result {
                        Ok(stop) => stop != "cancelled" || send_now,
                        Err(_) => false,
                    };
                let next = (go_on && !s.task.queue.is_empty()).then(|| s.task.queue.remove(0));
                if next.is_none() {
                    s.busy = false;
                    s.active_scheduled_turn = None;
                }
                (changed, next, archived)
            };
            self.mark_dirty(changed);
            if archived {
                self.persist_for_epoch(epoch);
                return;
            }
            let stopped_early = match &result {
                Ok(stop) if stop == "refusal" => Some("The agent declined to continue."),
                Ok(stop) if stop == "max_tokens" => {
                    Some("The reply was cut off: the agent reached its output token limit.")
                }
                Ok(stop) if stop == "max_turn_requests" => {
                    Some("The turn stopped: the agent reached its limit of model requests per turn.")
                }
                _ => None,
            };
            if let Some(message) = stopped_early {
                if self.shared.shut_down_since(epoch) {
                    return;
                }
                self.push_entry(AgentEntry::Error { message: message.into() });
            }
            match (next, result) {
                (Some(queued), _) => {
                    if self.shared.shut_down_since(epoch) {
                        return;
                    }
                    self.emit_task();
                    network_resumes_this_turn = 0;
                    capacity_retries = 0;
                    antigravity_not_found_retries = 0;
                    prompt = queued.prompt;
                    scheduled = queued.scheduled;
                    recovery = None;
                }
                (None, Ok(stop)) => {
                    let completed = stop != "cancelled";
                    if !self.finish_status_for_epoch(AgentStatus::Ready, None, completed, epoch) {
                        return;
                    }
                    if completed {
                        self.emit_attention(AgentAttentionReason::Finished);
                    }
                    self.maybe_spawn_auto_judge(epoch);
                    if (self.mcp_reload_pending.swap(false, Ordering::AcqRel)
                        || self.skills_reload_pending.swap(false, Ordering::AcqRel)
                        || self.memory_reload_pending.swap(false, Ordering::AcqRel))
                        && self.state.lock().background_tasks.is_empty()
                    {
                        self.recycle_resumable_session();
                        return;
                    }
                    return self.release_when_idle();
                }
                (None, Err(failure)) => return self.fail(failure, epoch),
            }
        }
    }

    pub(crate) fn effective_recovery_window_mins(&self) -> u32 {
        let override_mins = self.state.lock().task.recovery_window_mins;
        override_mins.unwrap_or_else(|| self.shared.recovery_settings().0.minutes())
    }

    pub(crate) fn record_auto_resume_attempt(&self, now: f64) -> bool {
        let mut times = self.auto_resume_times.lock();
        while times.front().is_some_and(|&t| now - t > AUTO_RESUME_SLIDING_WINDOW_MS) {
            times.pop_front();
        }
        if times.len() >= MAX_AUTO_RESUMES_PER_WINDOW {
            return false;
        }
        times.push_back(now);
        true
    }

    async fn wait_for_network(&self, error_msg: &str, outage_started_ms: f64, epoch: u64) -> NetworkWaitOutcome {
        // Ensure status shows Running while holding the outage retry state.
        {
            let mut s = self.state.lock();
            if self.shared.shut_down_since(epoch) {
                return NetworkWaitOutcome::ShutDown;
            }
            if s.task.status == AgentStatus::Starting {
                s.task.status = AgentStatus::Running;
            }
        }
        let provider = self.state.lock().task.provider.clone();
        let mut attempt: u32 = 1;
        let mut delay_ms = self.shared.network_probe_initial_ms.load(Ordering::Relaxed).max(10);
        let max_delay_ms = self.shared.network_probe_max_ms.load(Ordering::Relaxed).max(delay_ms);

        loop {
            if self.shared.shut_down_since(epoch) {
                return NetworkWaitOutcome::ShutDown;
            }
            if self.cancel_pending.load(Ordering::Acquire)
                || self.explicit_stop.load(Ordering::Acquire)
                || self.send_now.load(Ordering::Acquire)
            {
                self.set_retry(None);
                return NetworkWaitOutcome::Cancelled;
            }
            if self.force_resume_now.swap(false, Ordering::AcqRel) {
                self.set_retry(None);
                return NetworkWaitOutcome::Recovered { forced: true };
            }
            let window_mins = self.effective_recovery_window_mins();
            let deadline_ms = outage_started_ms + (window_mins as f64) * 60_000.0;
            let now = now_ms();
            if window_mins == 0 || now >= deadline_ms {
                self.set_retry(None);
                return NetworkWaitOutcome::Expired;
            }
            let wait_ms = delay_ms.min((deadline_ms - now).ceil().max(1.0) as u64);
            self.set_retry(Some(AgentRetry {
                attempt,
                max_retries: None,
                retry_at_ms: now + wait_ms as f64,
                error: Some(error_msg.to_owned()),
                deadline_ms: Some(deadline_ms),
            }));

            let notified = self.network_poke.notified();
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                _ = notified => {}
            }

            if self.shared.shut_down_since(epoch) {
                return NetworkWaitOutcome::ShutDown;
            }
            if self.cancel_pending.load(Ordering::Acquire)
                || self.explicit_stop.load(Ordering::Acquire)
                || self.send_now.load(Ordering::Acquire)
            {
                self.set_retry(None);
                return NetworkWaitOutcome::Cancelled;
            }
            if self.force_resume_now.swap(false, Ordering::AcqRel) {
                self.set_retry(None);
                return NetworkWaitOutcome::Recovered { forced: true };
            }
            let window_mins = self.effective_recovery_window_mins();
            let deadline_ms = outage_started_ms + (window_mins as f64) * 60_000.0;
            if window_mins == 0 || now_ms() >= deadline_ms {
                self.set_retry(None);
                return NetworkWaitOutcome::Expired;
            }
            if self.shared.probe_network(&provider).await {
                self.set_retry(None);
                return NetworkWaitOutcome::Recovered { forced: false };
            }
            attempt = attempt.saturating_add(1);
            delay_ms = (delay_ms.saturating_mul(2)).min(max_delay_ms);
        }
    }

    /// Cursor's streamed request failure that ended this turn (see `CURSOR_RETRIABLE_ERROR`).
    fn cursor_retriable_error(&self, result: &Result<String, Failure>) -> Option<String> {
        let provider = self.state.lock().task.provider.clone();
        if self.shared.base_id(&provider) != "cursor" || !matches!(result, Ok(stop) if stop == "end_turn") {
            return None;
        }
        let s = self.state.lock();
        match s.history.conversation.main.entries.last() {
            Some(AgentEntry::Agent { text }) => cursor_error_line(text).map(str::to_owned),
            _ => None,
        }
    }

    /// Antigravity's transient mid-session `NOT_FOUND (code 404): Requested entity was not found.`
    /// error, eligible for automatic retry only once the session has already shown valid model
    /// progress (avoiding retries on permanently invalid model/project configurations).
    fn antigravity_retriable_not_found(&self, result: &Result<String, Failure>) -> Option<String> {
        let Err(failure) = result else { return None };
        if !client::is_antigravity_entity_not_found(&failure.message) {
            return None;
        }
        let is_antigravity = {
            let live_is_agy = self.live.lock().as_ref().is_some_and(|l| l.driver == provider::Driver::Antigravity);
            live_is_agy || {
                let provider = self.state.lock().task.provider.clone();
                self.shared.base_id(&provider) == "antigravity"
            }
        };
        if !is_antigravity {
            return None;
        }
        let has_progress = client::has_prior_agent_activity(&self.state.lock().history.conversation.main.entries);
        has_progress.then(|| failure.message.clone())
    }

    /// Whether the turn just ended produced nothing but failures (see `unanswered_prompt`).
    fn turn_was_quiet(&self) -> bool {
        unanswered_prompt(&self.state.lock().history.conversation.main.entries).is_some()
    }

    async fn wait_for_cursor_retry(&self, attempt: usize, delay: Duration, error: &str, epoch: u64) -> bool {
        self.wait_for_retry_delay(attempt, CURSOR_RETRY_DELAYS.len(), delay, error, epoch).await
    }

    async fn wait_for_retry_delay(
        &self,
        attempt: usize,
        max_retries: usize,
        delay: Duration,
        error: &str,
        epoch: u64,
    ) -> bool {
        #[cfg(test)]
        let delay = delay.min(Duration::from_millis(150));
        let until = tokio::time::Instant::now() + delay;
        self.set_retry(Some(AgentRetry {
            attempt: attempt as u32,
            max_retries: Some(max_retries as u32),
            retry_at_ms: now_ms() + delay.as_secs_f64() * 1000.0,
            error: Some(error.to_owned()),
            deadline_ms: None,
        }));
        loop {
            let notified = self.network_poke.notified();
            if self.shared.shut_down_since(epoch)
                || self.cancel_pending.load(Ordering::Acquire)
                || self.explicit_stop.load(Ordering::Acquire)
                || self.send_now.load(Ordering::Acquire)
            {
                return false;
            }
            if tokio::time::Instant::now() >= until {
                return true;
            }
            tokio::select! {
                _ = tokio::time::sleep_until(until) => {}
                _ = notified => {}
            }
        }
    }

    fn settle_interrupted(self: &Arc<Self>, reason: InterruptionReason, epoch: u64) {
        self.cancel_permissions();
        if reason == InterruptionReason::NetworkTimeout
            && let Some(live) = self.live.lock().take()
        {
            live.peer.kill();
        }
        let (dirty, context_action) = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return;
            }
            let dirty = {
                let mut s = self.state.lock();
                let now = now_ms();
                let dirty = s.history.conversation.settle(now);
                let approval_mode = config::approval_fingerprint(&s.task.config);
                s.busy = false;
                s.autonomous = false;
                s.active_scheduled_turn = None;
                if reason == InterruptionReason::NetworkTimeout {
                    s.task.background.clear();
                    s.background_tasks.clear();
                }
                s.change_status(AgentStatus::Ready, None);
                s.task.unread = true;
                s.task.interrupted = Some(Box::new(AgentInterrupted {
                    reason,
                    at_ms: now,
                    was_waiting_for_input: false,
                    approval_mode,
                    auto_resume_once: false,
                }));
                dirty
            };
            let action = self.persist_locked(*deleted);
            (dirty, action)
        };
        self.dispatch_context_action(context_action);
        self.mark_dirty(dirty);
        self.emit_task();
        self.emit_attention(AgentAttentionReason::Failed);
        if reason == InterruptionReason::CursorCapacity {
            self.release_when_idle();
        }
    }

    /// Drops an idle resumable live session so the next turn reloads it.
    pub(crate) fn recycle_resumable_session(&self) {
        self.mcp_reload_pending.store(false, Ordering::Release);
        self.skills_reload_pending.store(false, Ordering::Release);
        self.memory_reload_pending.store(false, Ordering::Release);
        let live = {
            let mut live = self.live.lock();
            if live.as_ref().is_some_and(|l| l.resumable && !l.peer.is_closed()) { live.take() } else { None }
        };
        if let Some(live) = live {
            tracing::debug!("agent task {}: recycling idle resumable session", self.id);
            live.peer.kill();
            self.cancel_permissions();
            self.clear_shown_background();
        }
    }

    pub(crate) async fn switch_discovered_model(&self, target: AgentConfigOption, value: String) -> IdeResult<()> {
        let provider = self.state.lock().task.provider.clone();
        let candidate = self.shared.paths.catalogs.listed_model(&self.shared, &provider, &value).ok_or_else(|| {
            IdeError::invalid(format!("{} has no value {value} in the current model catalog", target.name))
        })?;
        let selection = {
            let mut s = self.state.lock();
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            s.model_choice += 1;
            s.discovering_model = Some(s.model_choice);
            DiscoveringModel { state: &self.state, generation: s.model_choice }
        };
        let model_choice = selection.generation;
        // A prompt starting during the switch must not grab the peer we're about to recycle.
        let connecting = self.connecting.lock().await;
        {
            let s = self.state.lock();
            if s.model_choice != model_choice {
                return Ok(());
            }
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
        }
        let live = self.live.lock().clone();
        let result = if let Some(live) = live.as_ref().filter(|l| !l.peer.is_closed()) {
            let (method, mut params) = config::set_request(&target, &value);
            params["sessionId"] = json!(live.session);
            match live.peer.request::<_, Value>(method, params, None).await {
                Ok(reply) if config::accepts_model(&reply, &target.id, &value) => Ok(Some(reply)),
                Ok(_) => Err(format!("The agent did not switch to model {value}.")),
                Err(e) => Err(self.describe(e)),
            }
        } else {
            Ok(None)
        };

        let refused = match result {
            Ok(Some(reply)) => {
                let (config, model) = {
                    let mut s = self.state.lock();
                    if s.model_choice != model_choice {
                        return Ok(());
                    }
                    if s.task.status == AgentStatus::Archived {
                        return Err(IdeError::invalid("the task is archived"));
                    }
                    if let Some(options) = reply.get("configOptions") {
                        config::merge_update(&mut s.task.config, options);
                    } else if s.task.model.as_deref() != Some(value.as_str()) {
                        s.task.config.retain(|o| !config::is_per_model_option(o));
                    }
                    let model =
                        if let Some(i) = s.task.config.iter().position(|o| o.category.as_deref() == Some("model")) {
                            &mut s.task.config[i]
                        } else {
                            s.task.config.push(target.clone());
                            s.task.config.last_mut().unwrap()
                        };
                    if !model.values.iter().any(|v| v.value == value) {
                        model.values.push(candidate);
                    }
                    model.current = Some(value.clone());
                    s.task.model = Some(value.clone());
                    sync_usage_context_size(&mut s.task);
                    s.pending_model = None;
                    s.wanted.retain(|c| c.id != target.id);
                    s.wanted.push(AgentConfigChoice { id: target.id, value });
                    let model = s.task.model.clone().filter(|_| s.task.config.iter().any(config::is_per_model_option));
                    (s.task.config.clone(), model)
                };
                self.shared.remember(&provider, Some(&config), None, model.as_deref());
                self.persist();
                self.emit_task();
                return Ok(());
            }
            refused => refused,
        };
        {
            let s = self.state.lock();
            if s.model_choice != model_choice {
                return Ok(());
            }
            if s.session_id.is_none()
                || live.as_ref().is_some_and(|l| !l.resumable)
                || self.start_fresh.load(Ordering::Acquire)
            {
                return Err(IdeError::unavailable(
                    refused.err().unwrap_or_else(|| "The agent does not support resuming this session.".into()),
                ));
            }
            if s.busy || !s.background_tasks.is_empty() || !self.permissions.lock().is_empty() {
                return Err(IdeError::invalid("wait until the agent is done"));
            }
        }
        // Catalog discovery never owns the chat session. Let a newer model choice supersede it.
        drop(connecting);
        let options = self.shared.paths.catalogs.load_levels(&self.shared, &provider, &value).await;
        let _connecting = self.connecting.lock().await;
        {
            let mut s = self.state.lock();
            if s.model_choice != model_choice {
                return Ok(());
            }
            if s.task.status == AgentStatus::Archived {
                return Err(IdeError::invalid("the task is archived"));
            }
            if s.busy || !s.background_tasks.is_empty() || !self.permissions.lock().is_empty() {
                return Err(IdeError::invalid("wait until the agent is done"));
            }
            let options = options.map_err(IdeError::unavailable)?;
            let choices = s
                .pending_model
                .take()
                .filter(|pending| pending.model.value == value)
                .map(|pending| pending.choices)
                .unwrap_or_default();
            let retained_service_tier = self
                .shared
                .spec(&provider)
                .filter(|spec| spec.driver == provider::Driver::Codex)
                .and_then(|_| s.wanted.iter().find(|c| c.id == "service_tier").cloned());
            s.pending_model = Some(PendingModel {
                retained_service_tier,
                model: AgentConfigChoice { id: target.id, value },
                candidate: Some(candidate),
                options,
                choices,
            });
        }
        self.recycle_resumable_session();
        self.persist();
        self.emit_task();
        Ok(())
    }

    /// Stops the agent's process once the task has stayed idle for [`IDLE_RELEASE`], so
    /// finished tasks don't keep an agent (and what it started) running. Only an agent that
    /// reloads its session: the next message starts it again with the conversation intact.
    /// A turn's background tasks outlive it: the release waits for the last one, and the
    /// Runs the agent on another machine from now on (`None`: this computer). The session there
    /// starts fresh with the conversation handed over.
    pub(crate) fn move_to(self: &Arc<Self>, remote: Option<Box<TaskRemote>>) {
        self.kill();
        let dirty = {
            let mut s = self.state.lock();
            s.task.remote = remote;
            s.session_id = None;
            s.pending_model = None;
            s.needs_handoff = !s.history.conversation.main.entries.is_empty();
            s.task.usage = None;
            s.task.updated_ms = now_ms();
            s.history.conversation.archive_session()
        };
        self.streamed.lock().clear();
        self.persist();
        self.mark_dirty(dirty);
        self.emit_task();
    }

    /// delay runs again once the agent reports it done.
    pub(crate) fn release_when_idle(self: &Arc<Self>) {
        let turn = self.turns.load(Ordering::Acquire);
        let epoch = self.idle_epoch.load(Ordering::Acquire);
        let shutdown = self.shared.shutdown_epoch();
        let delay = Duration::from_millis(self.shared.idle_release_ms.load(Ordering::Relaxed));
        let task = Arc::downgrade(self);
        self.shared.runtime.spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(task) = task.upgrade() else { return };
            if task.shared.shut_down_since(shutdown)
                || task.turns.load(Ordering::Acquire) != turn
                || task.idle_epoch.load(Ordering::Acquire) != epoch
                || task.state.lock().busy
                || !task.permissions.lock().is_empty()
            {
                return;
            }
            // Stopping now would orphan what the agent still runs in the background: its
            // result would never reach the conversation. Wait for the last task; when it
            // is done, its report voids this schedule and starts the delay over.
            let waiting = !task.state.lock().background_tasks.is_empty();
            if waiting && task.live.lock().as_ref().is_some_and(|l| l.resumable && !l.peer.is_closed()) {
                tracing::debug!("agent task {}: idle, waiting for its background tasks", task.id);
                task.release_when_idle();
                return;
            }
            let live = {
                let mut live = task.live.lock();
                if live.as_ref().is_some_and(|l| l.resumable && !l.peer.is_closed()) { live.take() } else { None }
            };
            if let Some(live) = live {
                tracing::debug!("agent task {}: idle, stopping the agent until the next message", task.id);
                live.peer.kill();
                task.clear_shown_background();
            }
        });
    }

    /// Ends a turn that failed: nothing it started stays open.
    pub(crate) fn fail(self: &Arc<Self>, failure: Failure, epoch: u64) {
        if self.shared.shut_down_since(epoch) {
            return;
        }
        self.cancel_permissions();
        let gone = self.live.lock().as_ref().is_none_or(|l| l.peer.is_closed());
        // The next message starts the agent again (loading the session): what failed may
        // be fixed outside it meanwhile (signed in, updated, another model chosen).
        if !gone && let Some(live) = self.live.lock().take() {
            live.peer.kill();
        }
        let (dirty, context_action) = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return;
            }
            let dirty = {
                let mut s = self.state.lock();
                let mut dirty = if gone { s.history.conversation.settle(now_ms()) } else { Vec::new() };
                let i = s.history.conversation.main.push(AgentEntry::Error { message: failure.message.clone() });
                dirty.push((None, i));
                s.task.background.clear();
                s.busy = false;
                s.autonomous = false;
                s.active_scheduled_turn = None;
                match failure.limit {
                    Some(resets) => {
                        s.task.resets_ms = resets;
                        s.change_status(AgentStatus::Limited, Some(failure.message));
                    }
                    None => s.change_status(AgentStatus::Failed, Some(failure.message)),
                }
                s.task.unread = true;
                dirty
            };
            let action = self.persist_locked(*deleted);
            (dirty, action)
        };
        self.dispatch_context_action(context_action);
        self.mark_dirty(dirty);
        self.emit_task();
        self.emit_attention(AgentAttentionReason::Failed);
        self.maybe_spawn_auto_judge(epoch);
    }

    pub(crate) fn maybe_spawn_auto_judge(self: &Arc<Self>, epoch: u64) {
        if self.shared.shut_down_since(epoch) {
            return;
        }
        let batch_id = {
            let s = self.state.lock();
            match s.task.batch.as_deref() {
                Some(b) if b.role == AgentBatchRole::Attempt => b.id.clone(),
                _ => return,
            }
        };
        let Some(tasks_map) = self.shared.all_tasks.get().and_then(std::sync::Weak::upgrade) else { return };
        let target = {
            let _guard = self.shared.judge_claim_lock.lock();
            let members: Vec<Arc<Task>> = {
                let map = tasks_map.read();
                map.values()
                    .filter(|t| t.state.lock().task.batch.as_deref().is_some_and(|b| b.id == batch_id))
                    .cloned()
                    .collect()
            };
            let mut any_completed_ready = false;
            for m in &members {
                let s = m.state.lock();
                let Some(b) = s.task.batch.as_deref() else { continue };
                if b.role == AgentBatchRole::Judge && s.task.status != AgentStatus::Archived {
                    return;
                }
                if b.role == AgentBatchRole::Attempt {
                    if s.busy
                        || !s.task.queue.is_empty()
                        || matches!(
                            s.task.status,
                            AgentStatus::Starting | AgentStatus::Running | AgentStatus::NeedsInput
                        )
                    {
                        return;
                    }
                    if s.task.status == AgentStatus::Ready && s.task.interrupted.is_none() {
                        any_completed_ready = true;
                    }
                }
            }
            if !any_completed_ready {
                return;
            }
            let mut judge_target = None;
            for m in &members {
                let taken = m.state.lock().pending_judge.take();
                if taken.is_some() {
                    m.persist();
                    if judge_target.is_none() {
                        judge_target = taken;
                    }
                }
            }
            let Some(target) = judge_target else { return };
            target
        };
        let shared = self.shared.clone();
        self.shared.runtime.spawn(async move {
            if let Err(e) = crate::manager::start_judge_task(&shared, &tasks_map, &batch_id, target, epoch).await {
                tracing::warn!("auto-judge for batch {batch_id} failed: {e}");
            }
        });
    }

    /// Adds `prompt` to the running turn when the agent takes that; gives it back otherwise.
    pub(crate) async fn steer(self: &Arc<Self>, prompt: AgentPrompt) -> Result<(), AgentPrompt> {
        let live = self.live.lock().clone().filter(|l| l.capabilities.steer && !l.peer.is_closed());
        let provider = self.state.lock().task.provider.clone();
        if !prompt.target_config.is_empty() || prompt.target_provider.as_ref().is_some_and(|target| target != &provider)
        {
            return Err(prompt);
        }
        let cursor = self.shared.base_id(&provider) == "cursor";
        let running = {
            let s = self.state.lock();
            // During Cursor backoff the ACP turn has already ended. Send Now must
            // cancel the wait and dispatch the new prompt as a turn of its own.
            s.busy && s.task.status == AgentStatus::Running && !(cursor && s.task.retry.is_some())
        };
        let Some((live, method)) = live
            .filter(|l| running && (prompt.images.is_empty() || l.capabilities.images))
            .and_then(|l| steer_method(&l.init).map(|m| (l, m)))
        else {
            return Err(prompt);
        };
        let content = self.content(&live, &prompt).await;
        let sent: Result<Value, RpcError> =
            live.peer.request(method, json!({ "sessionId": live.session, "prompt": content }), None).await;
        // `_session/steering` answers with an outcome: only `injected` joined the turn
        // (`promptRequired`: no turn is running any more).
        let sent = match sent {
            Ok(reply) => match reply.get("outcome").and_then(Value::as_str) {
                None | Some("injected") => Ok(()),
                Some(outcome) => Err(reply.get("reason").and_then(Value::as_str).unwrap_or(outcome).to_owned()),
            },
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = sent {
            // The turn ended meanwhile: the message waits for the next one instead.
            tracing::debug!("agent task {}: steering failed: {e}", self.id);
            return Err(prompt);
        }
        let attachments = prompt
            .files
            .iter()
            .map(|f| file_name(&f.0))
            .chain(prompt.images.iter().map(|i| i.name.clone().unwrap_or_else(|| "image".into())))
            .collect();
        self.push_entry(AgentEntry::User {
            text: prompt.text,
            attachments,
            images: prompt.images,
            sent_ms: Some(now_ms()),
            done_ms: None,
            steered: true,
            recovery: None,
            retry_attempt: None,
        });
        Ok(())
    }

    /// Adds the user's message to the conversation and shows the task starting.
    pub(crate) fn show_prompt(
        self: &Arc<Self>,
        prompt: &AgentPrompt,
        recovery: Option<InterruptionReason>,
        retry_attempt: Option<u32>,
        epoch: u64,
    ) -> bool {
        let attachments = prompt
            .files
            .iter()
            .map(|f| file_name(&f.0))
            .chain(prompt.images.iter().map(|i| i.name.clone().unwrap_or_else(|| "image".into())))
            .collect();
        // Launching the agent can take a while (`npx` fetches its adapter on first use).
        let starting = self.live.lock().as_ref().is_none_or(|l| l.peer.is_closed());
        let (i, context_action) = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return false;
            }
            let i = {
                let mut s = self.state.lock();
                s.pending_prompt = None;
                let i = s.history.conversation.main.push(AgentEntry::User {
                    text: prompt.text.clone(),
                    attachments,
                    images: prompt.images.clone(),
                    sent_ms: Some(now_ms()),
                    done_ms: None,
                    steered: false,
                    recovery,
                    retry_attempt,
                });
                s.change_status(if starting { AgentStatus::Starting } else { AgentStatus::Running }, None);
                i
            };
            let action = self.persist_locked(*deleted);
            (i, action)
        };
        self.dispatch_context_action(context_action);
        self.mark_dirty([(None, i)]);
        self.emit_task();
        true
    }

    /// Sends one prompt, starting the agent first if needed; returns the stop reason.
    pub(crate) async fn turn(self: &Arc<Self>, prompt: &AgentPrompt, epoch: u64) -> Result<String, Failure> {
        self.turns.fetch_add(1, Ordering::AcqRel);
        self.turn_started.store(false, Ordering::Release);
        self.state.lock().task.resets_ms = None;
        let mut live = self.ensure_session(epoch).await.map_err(Failure::from)?;
        if self.shared.shut_down_since(epoch) {
            return Ok("cancelled".into());
        }
        // Stopped while the agent started: the prompt is never sent.
        if self.cancel_pending.load(Ordering::Acquire) {
            return Ok("cancelled".into());
        }
        self.resume_running(epoch);
        if !prompt.images.is_empty() && !live.capabilities.images {
            return Err(Failure::from("This agent can't read images.".to_owned()));
        }
        let shell = std::mem::take(&mut self.state.lock().shell_context);
        let history = {
            let s = self.state.lock();
            s.needs_handoff.then(|| {
                let entries = &s.history.conversation.main.entries;
                let end =
                    entries.iter().rposition(|e| matches!(e, AgentEntry::User { steered: false, .. })).unwrap_or(0);
                handoff::context(&entries[..end], &s.task.previous_agents, &s.task.provider)
            })
        };
        let compact_history = if history.as_ref().is_none_or(String::is_empty)
            && self.needs_compact_history.swap(false, Ordering::AcqRel)
            && !prompt.text.trim_start().starts_with('/')
        {
            let state = self.state.lock();
            let entries = &state.history.conversation.main.entries;
            // Exclude the trailing user entry for the current turn (already appended before prompt_turn).
            let end = match entries.last() {
                Some(AgentEntry::User { text, .. }) if text == &prompt.text => entries.len().saturating_sub(1),
                _ => entries.len(),
            };
            history_compact::build_compact_history(&entries[..end])
        } else {
            None
        };
        let (is_thought_worker, task_dispatch_policy) = {
            let s = self.state.lock();
            (s.task.provider == thought_agent::PROVIDER_ID, s.task.dispatch_policy.as_deref().cloned())
        };
        let policy_section = if is_thought_worker {
            task_dispatch_policy.as_ref().map(|pol| {
                let installed: Vec<(String, String)> = self
                    .shared
                    .providers
                    .read()
                    .iter()
                    .filter(|p| p.id != thought_agent::PROVIDER_ID)
                    .map(|p| (p.id.clone(), p.name.clone()))
                    .collect();
                pol.render_prompt_section(&installed)
            })
        } else {
            None
        };
        let orchestrator_prompt = if is_thought_worker
            && !matches!(
                live.driver,
                provider::Driver::Claude | provider::Driver::Codex | provider::Driver::ThoughtAgent
            )
            && self.turns.load(Ordering::Acquire) == 1
            && !prompt.text.trim_start().starts_with('/')
        {
            let windows_section = self
                .shared
                .dispatcher
                .read()
                .as_ref()
                .and_then(|(w, d)| d.prompt_windows_section(Some(w)))
                .unwrap_or_default();
            Some(format!(
                "<thought_agent_instructions>\n{}{}{}\n</thought_agent_instructions>",
                thought_agent::SYSTEM_PROMPT,
                windows_section,
                policy_section.as_deref().unwrap_or("")
            ))
        } else if is_thought_worker
            && live.driver != provider::Driver::ThoughtAgent
            && !prompt.text.trim_start().starts_with('/')
            && policy_section.as_deref().is_some_and(|s| !s.is_empty())
        {
            policy_section
        } else {
            None
        };
        let (is_internal_task, recall_cwd) = {
            let s = self.state.lock();
            (
                s.hidden || s.ephemeral,
                s.task.project_root.as_ref().map(|p| p.0.clone()).unwrap_or_else(|| s.task.cwd.0.clone()),
            )
        };
        let (disabled_tools, session_has_builtin_tools) = {
            let s = self.state.lock();
            let provider_id = s.task.provider.clone();
            let disabled_tools = self.shared.disabled_for_provider(&provider_id, AGENT_DISABLED_TOOLS_ENV);
            let effective_mcp = self.shared.effective_mcp_overrides(&provider_id, &s.task.mcp_overrides);
            let builtin_mcp_off = effective_mcp.get(mcp::BUILTIN_MCP_NAME) == Some(&false);
            let has_mcp_exe = self.shared.mcp_executable_hook.read().as_ref().and_then(|h| h()).is_some();
            let nova_has_builtin_mcp = live.driver == provider::Driver::Nova
                && !builtin_mcp_off
                && self.shared.spec(&provider_id).is_some_and(|spec| {
                    !spec.env.iter().any(|(k, v)| k == "NOVA_BASE_URL" && !v.trim().is_empty())
                        && self.shared.builtin_mcp_http_for(&self.shared.paths.project_root, &spec.env).is_some()
                });
            let has_builtin_tools = live.driver == provider::Driver::ThoughtAgent
                || nova_has_builtin_mcp
                || (live.init.mcp_stdio() && has_mcp_exe && !builtin_mcp_off);
            (disabled_tools, has_builtin_tools)
        };
        let disabled_tools_hint = (session_has_builtin_tools
            && !disabled_tools.is_empty()
            && !prompt.text.trim_start().starts_with('/'))
        .then(|| {
            let names: Vec<&str> = disabled_tools.iter().map(String::as_str).collect();
            format!(
                "<disabled_tools_policy>\nThe user has explicitly disabled the following tools for this agent: {}. \
                 Do NOT invoke or attempt to use any of these disabled tools.\n</disabled_tools_policy>",
                names.join(", ")
            )
        });
        // Unified pre-turn Knowledge Recall (Shared Memory + LLM Wiki) across ALL agents.
        // Queries DuckDB off the async runtime, emits transparent completed tool_call entries so
        // the UI immediately shows which Memory / Wiki items were used, and injects compact context
        // into the wire prompt without cluttering the visible user message.
        let recalled_knowledge = if !is_internal_task
            && !prompt.text.trim_start().starts_with('/')
            && prompt.text.trim().chars().count() >= 2
        {
            let recall_memory = !disabled_tools.contains("memory_search");
            let recall_wiki = !disabled_tools.contains("wiki_search");
            if recall_memory || recall_wiki {
                let state_dir = app_state_dir(&self.shared.paths).to_path_buf();
                let wiki_repo = self.shared.wiki.read().clone();
                let query_text = prompt.text.clone();
                let recall = tokio::task::spawn_blocking(move || {
                    recall_turn_knowledge(
                        &state_dir,
                        wiki_repo.as_ref(),
                        &recall_cwd,
                        &query_text,
                        recall_memory,
                        recall_wiki,
                    )
                })
                .await
                .ok()
                .flatten();
                if let Some(ref found) = recall {
                    if let Some((ref title, ref payload)) = found.memory_tool {
                        let call_id = format!("tw-recall-mem-{}", uuid::Uuid::new_v4().simple());
                        self.apply_local(&json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": call_id,
                            "title": title,
                            "kind": "search",
                            "status": "completed",
                            "content": [{ "type": "content", "content": { "type": "text", "text": payload } }],
                        }));
                    }
                    if let Some((ref title, ref payload)) = found.wiki_tool {
                        let call_id = format!("tw-recall-wiki-{}", uuid::Uuid::new_v4().simple());
                        self.apply_local(&json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": call_id,
                            "title": title,
                            "kind": "search",
                            "status": "completed",
                            "content": [{ "type": "content", "content": { "type": "text", "text": payload } }],
                        }));
                    }
                }
                recall.map(|r| r.prompt_block)
            } else {
                None
            }
        } else {
            None
        };
        // For ACP providers that do not support `systemPrompt` append, inject lightweight
        // knowledge-lookup guidance on turn 1 when ThoughtWorks built-in tools are actually attached.
        let knowledge_guidance = (!is_internal_task
            && session_has_builtin_tools
            && !live.init.system_prompt()
            && self.turns.load(Ordering::Acquire) == 1
            && !prompt.text.trim_start().starts_with('/')
            && (!disabled_tools.contains("memory_search") || !disabled_tools.contains("wiki_search")))
        .then_some(thought_agent::KNOWLEDGE_LOOKUP_INSTRUCTIONS);
        #[cfg(target_os = "macos")]
        let macos_ui_hint = (session_has_builtin_tools
            && !prompt.text.trim_start().starts_with('/')
            && !disabled_tools.contains("macos_ui_inspect")
            && !disabled_tools.contains("macos_ui_control")
            && macos_ui::detect_local_ui_intent(&prompt.text))
        .then_some(macos_ui::PRIORITY_HINT);
        #[cfg(not(target_os = "macos"))]
        let macos_ui_hint: Option<&str> = None;
        let has_browser_pro = self.shared.plugin_mcp_bridge.read().as_ref().is_some_and(|b| b.has_browser_pro());
        let browser_pro_hint = (!is_internal_task
            && session_has_builtin_tools
            && has_browser_pro
            && !prompt.text.trim_start().starts_with('/')
            && !disabled_tools.contains("thoughtworks_browser_pro__navigate")
            && browser_pro::detect_browser_automation_intent(&prompt.text))
        .then_some(browser_pro::PRIORITY_HINT);
        let with_shell = |mut content: Vec<Value>| {
            if !shell.is_empty() {
                content.insert(0, json!({ "type": "text", "text": shell.join("\n") }));
            }
            if let Some(history) = history.as_ref().filter(|s| !s.is_empty()) {
                content.insert(0, json!({ "type": "text", "text": history }));
            }
            if let Some(ref knowledge) = recalled_knowledge {
                content.insert(0, json!({ "type": "text", "text": knowledge }));
            }
            if let Some(guidance) = knowledge_guidance {
                content.insert(0, json!({ "type": "text", "text": guidance }));
            }
            if let Some(hint) = macos_ui_hint {
                content.insert(0, json!({ "type": "text", "text": hint }));
            }
            if let Some(hint) = browser_pro_hint {
                content.insert(0, json!({ "type": "text", "text": hint }));
            }
            if let Some(ref hint) = disabled_tools_hint {
                content.insert(0, json!({ "type": "text", "text": hint }));
            }
            if let Some(ref hist) = compact_history {
                content.insert(0, json!({ "type": "text", "text": hist }));
            }
            if let Some(ref sys) = orchestrator_prompt {
                content.insert(0, json!({ "type": "text", "text": sys }));
            }
            content
        };
        let mut content = with_shell(self.content(&live, prompt).await);
        self.state.lock().history.conversation.main.seal();
        let mut result = self.request_prompt(&live, content).await;
        if live.driver == provider::Driver::Copilot
            && !self.shared.shut_down_since(epoch)
            && !self.turn_started.load(Ordering::Acquire)
            && let Err(RpcError::Server { code, ref message, .. }) = result
            && is_headless_protocol_error(code)
            && !acp::auth_required(code, message)
        {
            tracing::warn!(
                "agent task {}: Copilot headless prompt failed ({message}); falling back to `copilot --acp`",
                self.id
            );
            let raw_spec = self.shared.spec(&live.provider);
            live.peer.kill();
            *self.live.lock() = None;
            live = self.ensure_session_with_copilot_acp(epoch, OpenFor::Message, true).await.map_err(Failure::from)?;
            if self.shared.shut_down_since(epoch) {
                return Ok("cancelled".into());
            }
            if !prompt.images.is_empty() && !live.capabilities.images {
                return Err(Failure::from("This agent can't read images.".to_owned()));
            }
            content = with_shell(self.content(&live, prompt).await);
            result = self.request_prompt(&live, content).await;
            if result.is_ok()
                && let Some(raw_spec) = raw_spec
            {
                self.shared.mark_copilot_acp_fallback(&raw_spec);
            }
        }
        if self.shared.shut_down_since(epoch) {
            return Ok("cancelled".into());
        }
        match result {
            Ok(v) => {
                self.state.lock().needs_handoff = false;
                if let Some(tokens) = config::tokens_of(&v) {
                    self.state.lock().task.stats.tokens = Some(tokens);
                    self.emit_task();
                }
                Ok(v.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn").to_owned())
            }
            Err(e) => Err(self.failure(e)),
        }
    }

    async fn request_prompt(&self, live: &Live, content: Vec<Value>) -> Result<Value, RpcError> {
        let pdca = self.pdca_prompt();
        let mut params = json!({ "sessionId": live.session, "prompt": content });
        if pdca.is_some() && matches!(live.driver, provider::Driver::Codex | provider::Driver::Claude) {
            params["_meta"] = json!({"thoughtworks": {"pdcaUsage": true}});
        }
        let result = live.peer.request("session/prompt", params, None).await;
        if let Some(pdca) = pdca {
            pdca.settle(&result).await;
        }
        result
    }

    /// The prompt as ACP content blocks for `live`'s agent.
    pub(crate) async fn content(&self, live: &Live, prompt: &AgentPrompt) -> Vec<Value> {
        let contents = if live.embedded && !prompt.files.is_empty() {
            let files: Vec<PathBuf> = prompt.files.iter().map(|f| f.0.clone()).collect();
            tokio::task::spawn_blocking(move || files.iter().map(|f| embeddable(f)).collect()).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        blocks(prompt, &contents)
    }

    /// What a failed request means for the user: signed out, out of quota, or the agent's message.
    pub(crate) fn failure(&self, e: RpcError) -> Failure {
        if let Some(resets) = usage_limit(&e) {
            let message = match &e {
                RpcError::Server { message, .. } if !message.is_empty() => message.clone(),
                _ => "The usage limit was reached.".into(),
            };
            return Failure { message, limit: Some(resets), network: false };
        }
        let network = is_transient_network_error(&e);
        let guidance = self.live.lock().as_ref().map(|live| live.sign_in_message.clone());
        let message = self.sign_in_error(&e, guidance.as_deref()).unwrap_or_else(|| self.describe(e));
        Failure { message, limit: None, network }
    }

    pub(crate) fn sign_in_error(&self, e: &RpcError, guidance: Option<&str>) -> Option<String> {
        let RpcError::Server { code, message, .. } = e else { return None };
        if !acp::auth_required(*code, message) {
            return None;
        }
        tracing::warn!(task = %self.id, code, %message, "agent sign-in failed");
        let Some(guidance) = guidance else { return Some(message.clone()) };
        Some(if message.trim().is_empty() || guidance.contains(message) {
            guidance.to_owned()
        } else {
            format!("{guidance}\n\n{message}")
        })
    }

    /// Runs `method` and, on an auth error, tries the agent's own ACP `authenticate` once before retrying.
    /// A session open that lands while the agent is still activating its plugins fails with a
    /// retryable "service unavailable" (see [`acp::service_warming_up`]); waits that out with
    /// backoff rather than failing the task over a startup race.
    pub(crate) async fn request_with_auth(
        &self,
        peer: &acp::Conn,
        init: &acp::Negotiated,
        tried_auth: &mut bool,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        let mut deadline = tokio::time::Instant::now() + WARMUP_WINDOW;
        let mut delay = WARMUP_DELAY;
        loop {
            let result = tokio::time::timeout_at(deadline, peer.request(method, &params, None))
                .await
                .unwrap_or(Err(RpcError::Timeout));
            let Err(error) = &result else {
                return result;
            };
            if !*tried_auth
                && let RpcError::Server { code, message, .. } = error
                && acp::auth_required(*code, message)
                && let Some(method_id) = init.agent_auth_method()
            {
                *tried_auth = true;
                let auth = peer.request::<_, Value>("authenticate", json!({ "methodId": method_id }), None);
                match tokio::time::timeout(WARMUP_WINDOW, auth).await.unwrap_or(Err(RpcError::Timeout)) {
                    Ok(_) => {
                        deadline = tokio::time::Instant::now() + WARMUP_WINDOW;
                        delay = WARMUP_DELAY;
                        continue;
                    }
                    Err(e) => tracing::debug!(task = %self.id, method_id, error = %e, "agent authenticate failed"),
                }
                return result;
            }
            if !acp::service_warming_up(error) || peer.is_closed() || tokio::time::Instant::now() + delay >= deadline {
                return result;
            }
            tracing::info!(task = %self.id, method, "agent still starting up; retrying session open in {delay:?}");
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(WARMUP_MAX_DELAY);
        }
    }

    /// A task holding a recorded session but none of its history (an import whose load failed or
    /// was cut short) that is idle and not yet loading it in this run.
    pub(crate) fn awaits_recorded_history(&self) -> bool {
        if self.recorded_load_started.load(Ordering::Acquire) || !self.adopts_replay() || self.live.lock().is_some() {
            return false;
        }
        let provider = self.state.lock().task.provider.clone();
        let base = self.shared.base_id(&provider);
        let s = self.state.lock();
        !s.busy
            && s.session_id.is_some()
            && s.pending_native_fork.is_none()
            && RECORDED_SESSION_AGENTS.contains(&base.as_str())
    }

    /// Opens the recorded session in the background, once per run: its replay shows the history
    /// before a first message (#312).
    pub(crate) fn load_recorded_session(self: &Arc<Self>, epoch: u64) {
        if self.recorded_load_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let task = self.clone();
        self.shared.runtime.spawn(async move {
            match task.ensure_session_for(epoch, OpenFor::History).await {
                Ok(_) => task.release_when_idle(),
                Err(e) => tracing::warn!("agent task {}: loading its recorded session failed: {e}", task.id),
            }
        });
    }

    pub(crate) async fn ensure_session(self: &Arc<Self>, epoch: u64) -> Result<Live, String> {
        self.ensure_session_for(epoch, OpenFor::Message).await
    }

    pub(crate) async fn ensure_session_for(self: &Arc<Self>, epoch: u64, open_for: OpenFor) -> Result<Live, String> {
        self.ensure_session_with_copilot_acp(epoch, open_for, false).await
    }

    pub(crate) async fn ensure_session_with_copilot_acp(
        self: &Arc<Self>,
        epoch: u64,
        open_for: OpenFor,
        force_copilot_acp: bool,
    ) -> Result<Live, String> {
        let _guard = self.connecting.lock().await;
        if self.shared.shut_down_since(epoch) {
            return Err("The agent manager shut down.".into());
        }
        if let Some(live) = self.live.lock().clone()
            && !live.peer.is_closed()
        {
            return Ok(live);
        }
        let (provider_id, saved, instructions, pending) = {
            let s = self.state.lock();
            (s.task.provider.clone(), s.session_id.clone(), s.task.instructions.clone(), s.pending_model.clone())
        };
        let connection = self.shared.gateway.lock().reserve(&provider_id);
        let pending_model = pending.as_ref();
        let raw_spec =
            self.shared.spec(&provider_id).ok_or_else(|| format!("unknown or incompatible agent {provider_id}"))?;
        let (raw_spec, instructions) = if raw_spec.driver == provider::Driver::ThoughtAgent {
            let preferred = {
                let s = self.state.lock();
                s.wanted
                    .iter()
                    .find(|c| c.id == thought_agent::BACKEND_OPTION)
                    .map(|c| c.value.clone())
                    .or_else(|| thought_agent::selected_backend_id(&s.task.config))
            };
            let composed = {
                let mut base = thought_agent::compose_instructions(instructions);
                if let Some((w, d)) = self.shared.dispatcher.read().as_ref()
                    && let Some(section) = d.prompt_windows_section(Some(w))
                    && let Some(ref mut text) = base
                    && !text.contains("<open_windows>")
                {
                    text.push_str(&section);
                }
                if self.state.lock().task.swarm.is_some()
                    && let Some(ref mut text) = base
                    && !text.contains("<swarm_mode>")
                {
                    text.push_str(
                        "\n\n<swarm_mode>\nThis session is participating in an active Swarm. \
                         Use the Swarm board tools (`swarm`, `post_message`, `read_board`) as instructed by \
                         the Swarm guide instead of `workflow_plan_graph` or standalone `agent_spawn`.\n</swarm_mode>",
                    );
                }
                base
            };
            if matches!(preferred.as_deref(), None | Some(thought_agent::INDEPENDENT_BACKEND) | Some("independent")) {
                (raw_spec, composed)
            } else if let Some(backend) = self.shared.resolve_thought_agent_backend(preferred.as_deref()) {
                (backend, composed)
            } else {
                // Fall back seamlessly to built-in ThoughtEngine when the requested CLI is unavailable.
                (raw_spec, composed)
            }
        } else {
            (raw_spec, instructions)
        };
        let can_fallback = !force_copilot_acp
            && raw_spec.driver == provider::Driver::Copilot
            && !self.shared.uses_copilot_acp_fallback(&raw_spec);
        let primary_spec = if raw_spec.driver == provider::Driver::Copilot && !can_fallback {
            native::copilot::acp_fallback_spec(&raw_spec)
        } else {
            raw_spec.clone()
        };
        let opened = match self
            .open_session(
                &provider_id,
                primary_spec,
                open_for,
                saved.clone(),
                instructions.clone(),
                &connection,
                pending_model,
                epoch,
            )
            .await
        {
            Ok(live) => Ok(live),
            Err(err)
                if can_fallback
                    && err.acp_fallback != native::copilot::AcpFallback::None
                    && !self.shared.shut_down_since(epoch) =>
            {
                tracing::warn!(
                    "agent task {}: Copilot headless session setup failed ({}); falling back to `copilot --acp`",
                    self.id,
                    err.message
                );
                let acp_spec = native::copilot::acp_fallback_spec(&raw_spec);
                let fallback = self
                    .open_session(
                        &provider_id,
                        acp_spec,
                        open_for,
                        saved,
                        instructions,
                        &connection,
                        pending_model,
                        epoch,
                    )
                    .await;
                // Only a failure that would repeat (#9536) keeps later sessions on `copilot --acp`.
                if fallback.is_ok() && err.acp_fallback == native::copilot::AcpFallback::Sticky {
                    self.shared.mark_copilot_acp_fallback(&raw_spec);
                }
                fallback
            }
            Err(err) => Err(err),
        };
        let live = match opened {
            Ok(live) => live,
            Err(err) => {
                if !self.shared.shut_down_since(epoch) {
                    let mut s = self.state.lock();
                    if pending.is_some() && s.pending_model == pending {
                        s.pending_model = None;
                        drop(s);
                        self.persist_for_epoch(epoch);
                        self.emit_task();
                    }
                }
                return Err(err.message);
            }
        };
        let mut slot = self.live.lock();
        if self.shared.shut_down_since(epoch) || live.peer.is_closed() {
            drop(slot);
            *self.connecting_peer.lock() = None;
            live.peer.kill();
            return Err("The agent manager shut down.".into());
        }
        *slot = Some(live.clone());
        drop(slot);
        *self.connecting_peer.lock() = None;
        Ok(live)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_session(
        self: &Arc<Self>,
        provider_id: &str,
        spec: provider::ProviderSpec,
        open_for: OpenFor,
        saved: Option<String>,
        mut instructions: Option<String>,
        connection: &Arc<gateway::Connection>,
        pending_model: Option<&PendingModel>,
        epoch: u64,
    ) -> Result<Live, SessionOpenError> {
        let verified_cwd =
            self.verify_worktree_cwd_confined().map_err(|e| SessionOpenError::no_fallback(e.to_string()))?;
        let cwd = verified_cwd.as_path();
        let launch_cwd = cwd.to_path_buf();
        let base_id = spec.base_id().to_owned();
        // An agent on another machine is found on that machine's `PATH`, as configured.
        let remote = self.state.lock().task.remote.as_deref().cloned();
        let catalog_spec = (remote.is_none() && spec.driver == provider::Driver::Copilot).then(|| spec.clone());
        let discovery_spec = (remote.is_none()
            && spec.driver == provider::Driver::Acp
            && saved.is_none()
            && open_for == OpenFor::Message
            && !self.state.lock().ephemeral)
            .then(|| spec.clone());
        let (mut spec, login_spec) = if remote.is_some() {
            (spec.clone(), spec)
        } else {
            tokio::task::spawn_blocking(move || {
                let spec =
                    spec.resolve_for_launch_with_copilot_env(&launch_cwd, provider::prefer_stored_copilot_auth())?;
                let launch = spec.clone().prepare_node(&launch_cwd).map_err(|error| error.message)?;
                Ok::<_, String>((launch, spec))
            })
            .await
            .map_err(|e| SessionOpenError::no_fallback(e.to_string()))?
            .map_err(SessionOpenError::no_fallback)?
        };
        if self.shared.shut_down_since(epoch) {
            return Err(SessionOpenError::no_fallback("The agent manager shut down."));
        }
        if let Some(catalog_spec) = catalog_spec.as_ref()
            && let Some(saved_catalog) = self.shared.paths.catalogs.cached_matching(&self.shared, catalog_spec)
        {
            self.shared.paths.catalogs.copilot_catalogs().seed_from_saved(&spec, &saved_catalog);
        }
        let memory_delivery = self.memory_delivery(spec.driver, &base_id);
        // OMP's ACP endpoint does not advertise session systemPrompt, but its CLI
        // forwards append instructions to every new/loaded session in this process.
        // Limit this adapter to the built-in invocation; customized ACP commands
        // must negotiate their own session capability.
        if base_id == "omp"
            && spec.driver == provider::Driver::Acp
            && spec.args == ["acp"]
            && let Some(instructions) = instructions.take()
        {
            spec.args.splice(0..0, ["--append-system-prompt".to_owned(), instructions]);
        }
        if spec.driver == provider::Driver::Acp && provider::is_copilot_provider(&base_id) {
            let mcp_overrides = self.state.lock().task.session_mcp_overrides();
            for name in self.shared.mcp_servers_off_for_session(provider_id, &mcp_overrides) {
                spec.args.push("--disable-mcp-server".into());
                spec.args.push(name);
            }
        }
        self.stderr.lock().clear();
        self.config_sent.lock().clear();
        let weak = Arc::downgrade(self);
        let on_stderr: Box<dyn Fn(String) + Send + Sync> = Box::new(move |line| {
            let clean = ide_core::output_encoding::strip_ansi(&line);
            if let Some(t) = weak.upgrade()
                && !t.shared.shut_down_since(epoch)
            {
                let mut buf = t.stderr.lock();
                if buf.len() == STDERR_LINES {
                    buf.pop_front();
                }
                buf.push_back(clean);
            }
        });
        // Speaks ACP v1 or v2, whichever the agent chooses; the task sees v1 either way.
        {
            let mut s = self.state.lock();
            if let Some(start) = s.task.previous_agents.last().map(|segment| segment.end_entry) {
                s.history.conversation.main.isolate_session(start as usize);
            }
        }
        let client = Client::new(
            self,
            epoch,
            saved.as_deref().filter(|_| pending_model.is_some() || spec.driver == provider::Driver::Copilot),
        );
        let handler = acp::Dialect::wrap(client.clone());
        let started = match &remote {
            Some(remote) => self.connect_remote(&spec, remote, handler.clone(), on_stderr),
            None if spec.driver == provider::Driver::ThoughtAgent => {
                let manager = self.shared.orchestrator.read().upgrade().or_else(|| self.shared.swarm_mcp.manager());
                let dispatcher = self.shared.dispatcher.read().clone();
                let state_dir = app_state_dir(&self.shared.paths);
                let app_store = Some(ide_store::memory_store(state_dir));
                native::thought_agent::connect_with_dispatcher(
                    &spec,
                    cwd,
                    handler.clone(),
                    on_stderr,
                    manager,
                    dispatcher,
                    app_store,
                    Some(state_dir.to_path_buf()),
                    Some(self.id.clone()),
                )
            }
            None => (self.shared.connector)(&spec, cwd, handler.clone(), on_stderr),
        };
        let raw_peer = started.map_err(|e| SessionOpenError {
            message: format!("Couldn't start {} (`{}`): {e}", spec.name, spec.command),
            acp_fallback: if remote.is_none() && !native::copilot::is_missing_binary_error(&e) {
                native::copilot::AcpFallback::Sticky
            } else {
                native::copilot::AcpFallback::None
            },
        })?;
        let mut stop_on_err = OpeningPeer::register(self, raw_peer.clone(), epoch).ok_or_else(|| SessionOpenError {
            message: "The agent manager shut down.".into(),
            acp_fallback: native::copilot::AcpFallback::None,
        })?;
        connection.connected(&raw_peer);
        let peer = acp::Conn::new(raw_peer.clone(), handler);

        let init = peer.initialize(&client_info()).await.map_err(|e| {
            let acp_fallback = native::copilot::fallback_for_rpc_error(&e, false);
            SessionOpenError { message: self.describe(e), acp_fallback }
        })?;
        if let Some(args) = init.auth_methods.iter().find_map(|method| {
            if method.get("type").and_then(Value::as_str) != Some("terminal") {
                return None;
            }
            method.get("args")?.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()
        }) {
            self.shared.terminal_auth_args.write().insert(provider_id.to_owned(), args);
        }
        let sign_in_message = login_spec.sign_in_message(&init.auth_methods);
        let can_load = init.load_session();
        let (capabilities, embedded) = capabilities_of(&init);
        let (mcp_overrides, project_root) = {
            let s = self.state.lock();
            (s.task.session_mcp_overrides(), s.task.project_root.clone().map(|p| p.0))
        };
        let mcp_nonce = if remote.is_some() || mcp_overrides.get(mcp::BUILTIN_MCP_NAME) == Some(&false) {
            None
        } else {
            McpSessionNonceGuard::issue(&self.shared.mcp_session_nonces, &self.id, &raw_peer).ok()
        };
        let (mut mcp_servers, roots, skills_delivery, memory_delivery, cwd_s) = match &remote {
            Some(remote) => {
                (McpForSession { servers: Vec::new(), off: Vec::new() }, Vec::new(), None, None, remote.cwd.clone())
            }
            None => {
                let mcp_servers = self
                    .shared
                    .mcp_servers_for_session(
                        provider_id,
                        &init,
                        &mcp_overrides,
                        project_root.as_deref(),
                        mcp_nonce.as_ref().map(|g| g.nonce.as_str()),
                    )
                    .map_err(|e| SessionOpenError {
                        message: e.message,
                        acp_fallback: native::copilot::AcpFallback::None,
                    })?;
                let roots = self.shared.additional_directories(&init, cwd, project_root.as_deref());
                let skills_delivery = self.stage_skills(stage_key(spec.driver), cwd).await;
                // Agents that compare canonical paths fail in a symlinked directory (macOS `/tmp`).
                let cwd_s =
                    dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf()).to_string_lossy().into_owned();
                (mcp_servers, roots, skills_delivery, memory_delivery, cwd_s)
            }
        };
        let swarm_session = if self.state.lock().task.swarm.is_some() {
            if spec.driver == provider::Driver::ThoughtAgent && remote.is_none() {
                // ThoughtWorker (ThoughtEngine) bridges Swarm board tools (`swarm`,
                // `post_message`, `read_board`) directly in-process via `AgentManager`
                // rather than mounting an external MCP transport.
                None
            } else {
                let (entry, session) =
                    self.open_swarm_mcp(&raw_peer, remote.as_ref(), &init, spec.driver).await.map_err(|e| {
                        SessionOpenError { message: e.message, acp_fallback: native::copilot::AcpFallback::None }
                    })?;
                mcp_servers.servers.retain(|s| s["name"] != swarm_mcp::NAME);
                mcp_servers.off.retain(|s| s != swarm_mcp::NAME);
                mcp_servers.servers.push(entry);
                Some(Arc::new(session))
            }
        } else {
            None
        };
        let pending_native_fork = self.state.lock().pending_native_fork.clone();

        let mut opening_params =
            session_params(&cwd_s, &mcp_servers, skills_delivery.as_ref(), memory_delivery.as_ref(), &roots);
        let is_ephemeral_task = self.state.lock().ephemeral;
        let nova_has_builtin_mcp = spec.driver == provider::Driver::Nova
            && self.shared.effective_mcp_overrides(provider_id, &mcp_overrides).get(mcp::BUILTIN_MCP_NAME)
                != Some(&false)
            && !spec.env.iter().any(|(k, v)| k == "NOVA_BASE_URL" && !v.trim().is_empty())
            && self.shared.builtin_mcp_http_for(&self.shared.paths.project_root, &spec.env).is_some();
        let has_builtin_mcp = nova_has_builtin_mcp
            || mcp_servers.servers.iter().any(|s| {
                s.get("name").and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case(mcp::BUILTIN_MCP_NAME))
            });
        let has_browser_pro = self.shared.plugin_mcp_bridge.read().as_ref().is_some_and(|b| b.has_browser_pro());
        if let Some(mut instructions) = instructions {
            if !init.system_prompt() {
                return Err(SessionOpenError {
                    message: format!(
                        "{} does not support ACP systemPrompt append. Choose native Claude Code or Codex, built-in OMP, or an ACP provider advertising the systemPrompt session capability, for Wiki workflows.",
                        spec.name
                    ),
                    acp_fallback: native::copilot::AcpFallback::None,
                });
            }
            if has_builtin_mcp && !is_ephemeral_task && !instructions.contains("<thoughtworks_knowledge>") {
                instructions.push_str("\n\n");
                instructions.push_str(thought_agent::KNOWLEDGE_LOOKUP_INSTRUCTIONS);
            }
            if has_builtin_mcp
                && has_browser_pro
                && !is_ephemeral_task
                && !instructions.contains("<browser_pro_priority>")
            {
                instructions.push_str("\n\n");
                instructions.push_str(browser_pro::PRIORITY_HINT);
            }
            opening_params["systemPrompt"] =
                json!({ "mode": "append", "content": [{ "type": "text", "text": instructions }] });
        } else if has_builtin_mcp && !is_ephemeral_task && init.system_prompt() {
            let mut text = thought_agent::KNOWLEDGE_LOOKUP_INSTRUCTIONS.to_owned();
            if has_browser_pro {
                text.push_str("\n\n");
                text.push_str(browser_pro::PRIORITY_HINT);
            }
            opening_params["systemPrompt"] = json!({
                "mode": "append",
                "content": [{ "type": "text", "text": text }]
            });
        }
        if spec.driver == provider::Driver::Codex {
            let s = self.state.lock();
            let mut wanted = s.wanted.clone();
            if let Some(pending) = pending_model {
                pending.apply(&mut wanted, &s.task.config);
            }
            // Restore intent even when the resumed model cannot expose the Fast control.
            if let Some(fast) =
                wanted.iter().find(|c| c.id == "service_tier").and_then(|c| c.value.parse::<bool>().ok())
            {
                opening_params["_meta"]["openidea"]["codexFast"] = json!(fast);
            }
        }

        let mut tried_auth = false;
        let mut session = None;
        let carry_compact_history = self.shared.carry_compact_history.read().as_ref().map_or(true, |hook| hook());
        let has_prior_history = {
            let s = self.state.lock();
            let entries = &s.history.conversation.main.entries;
            let user_count = entries.iter().filter(|e| matches!(e, AgentEntry::User { .. })).count();
            let has_agent = entries.iter().any(|e| matches!(e, AgentEntry::Agent { .. }));
            has_agent || user_count > 1
        };
        if let Some(fork) = pending_native_fork {
            if !capabilities.fork {
                return Err(SessionOpenError::no_fallback("the agent can't continue a recorded session"));
            }
            let mut params = opening_params.clone();
            params["sessionId"] = json!(&fork.source);
            if let Some(target) = &fork.target {
                set_openidea_meta(&mut params, "forkSessionId", json!(target));
            }
            if let Some(turns) = fork.turns {
                set_openidea_meta(&mut params, "forkTurns", json!(turns));
            }
            let reply = self
                .request_with_auth(&peer, &init, &mut tried_auth, "session/fork", params)
                .await
                .map_err(|e| SessionOpenError::no_fallback(self.describe(e)))?;
            let id = reply
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| SessionOpenError::no_fallback("the agent returned no session"))?
                .to_owned();
            if fork.turns.is_some() && forked_turns(&reply) == fork.turns {
                self.state.lock().pending_rollback = 0;
            }
            session = Some((id, reply));
        } else {
            let start_fresh = self.start_fresh.load(Ordering::Acquire);
            if pending_model.is_some() && (saved.is_none() || !can_load || start_fresh) {
                return Err(SessionOpenError::no_fallback("The agent does not support resuming this session."));
            }
            if let (Some(id), true, false) = (saved, can_load, start_fresh) {
                // The replay goes before what this turn already showed (the user's message).
                let shown = self.adopts_replay().then(|| self.take_entries());
                self.replaying.store(true, Ordering::Release);
                let mut params = opening_params.clone();
                params["sessionId"] = json!(&id);
                let loaded = self.request_with_auth(&peer, &init, &mut tried_auth, "session/load", params).await;
                tokio::time::sleep(REPLAY_GRACE).await;
                self.replaying.store(false, Ordering::Release);
                if let Some(shown) = shown {
                    if loaded.is_ok() {
                        self.adopting_replay.store(false, Ordering::Release);
                        let changed = self.end_turn(&mut self.state.lock(), None);
                        self.mark_dirty(changed);
                    } else {
                        // A failed load may still have replayed part of it.
                        self.take_entries();
                    }
                    for entry in shown {
                        self.push_entry(entry);
                    }
                }
                match loaded {
                    Ok(v) => session = Some((id, v)),
                    // Not silently: a new session would lose the conversation and replace the saved id.
                    Err(e) => {
                        if self.shared.shut_down_since(epoch) {
                            return Err(SessionOpenError::no_fallback("The agent manager shut down."));
                        }
                        tracing::info!("agent task {}: session/load failed: {e}", self.id);
                        if let Some(message) = self.sign_in_error(&e, Some(&sign_in_message)) {
                            return Err(SessionOpenError::no_fallback(message));
                        }
                        // Warm-up, timeouts and writer conflicts can clear before the next attempt,
                        // and only a message whose failure the user sees may give up the session.
                        let writer_conflict = spec.driver == provider::Driver::Codex
                            && matches!(&e, RpcError::Server { message, .. } if message.contains("already has an active writer"));
                        if acp::service_warming_up(&e)
                            || matches!(e, RpcError::Timeout)
                            || writer_conflict
                            || pending_model.is_some()
                            || open_for == OpenFor::History
                        {
                            return Err(SessionOpenError {
                                message: format!(
                                    "Couldn't reopen this conversation's {} session: {}",
                                    spec.name,
                                    self.describe(e)
                                ),
                                acp_fallback: native::copilot::AcpFallback::None,
                            });
                        }
                        if carry_compact_history && has_prior_history {
                            tracing::info!(
                                "agent task {}: starting fresh session with compact conversation history",
                                self.id
                            );
                            self.needs_compact_history.store(true, Ordering::Release);
                        } else {
                            self.start_fresh.store(true, Ordering::Release);
                            return Err(SessionOpenError {
                                message: format!(
                                    "Couldn't reopen this conversation's {} session: {}\n\nSend the message again to continue in a new session. The agent won't see the earlier conversation.",
                                    spec.name,
                                    self.describe(e)
                                ),
                                acp_fallback: native::copilot::AcpFallback::None,
                            });
                        }
                    }
                }
            }
        }
        let mut adopted_discovery = None;
        // A matching discovery session has never seen a prompt (#9674); resume it with the same
        // project MCP and workspace parameters a new task would have sent.
        if session.is_none()
            && init.session("resume")
            && let Some(discovery_spec) = discovery_spec.as_ref()
        {
            let fingerprint = {
                let spec = discovery_spec.clone();
                let root = self.shared.paths.project_root.clone();
                tokio::task::spawn_blocking(move || AgentCatalogs::launch_fingerprint(&spec, &root))
                    .await
                    .map_err(|e| SessionOpenError::no_fallback(e.to_string()))?
            };
            if let Some(reserved) =
                self.shared.paths.catalogs.claim_session(&self.shared, discovery_spec, Path::new(&cwd_s), &fingerprint)
            {
                let mut params = opening_params.clone();
                params["sessionId"] = json!(&reserved.id);
                match self.request_with_auth(&peer, &init, &mut tried_auth, "session/resume", params).await {
                    Ok(reply) => {
                        let id = reply.get("sessionId").and_then(Value::as_str).unwrap_or(&reserved.id).to_owned();
                        adopted_discovery = Some(reserved);
                        session = Some((id, reply));
                    }
                    Err(e) if acp::discover::session_gone(&e) => {
                        reserved.consume().map_err(SessionOpenError::no_fallback)?;
                    }
                    Err(e) => return Err(SessionOpenError::no_fallback(self.describe(e))),
                }
            }
        }
        let resumed = session.is_some();
        if !resumed && has_prior_history && carry_compact_history {
            self.needs_compact_history.store(true, Ordering::Release);
        }
        let (session_id, result) = match session {
            Some(s) => s,
            None => {
                let mut params = opening_params;
                if self.state.lock().ephemeral {
                    mark_ephemeral(&mut params);
                }
                let v = self.request_with_auth(&peer, &init, &mut tried_auth, "session/new", params).await.map_err(
                    |e| match self.sign_in_error(&e, Some(&sign_in_message)) {
                        Some(msg) => SessionOpenError::no_fallback(msg),
                        None => {
                            let acp_fallback = native::copilot::fallback_for_rpc_error(&e, true);
                            SessionOpenError { message: self.describe(e), acp_fallback }
                        }
                    },
                )?;
                let id = v
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| SessionOpenError {
                        message: "the agent returned no session".into(),
                        acp_fallback: native::copilot::AcpFallback::Sticky,
                    })?
                    .to_owned();
                (id, v)
            }
        };

        // A fork of an earlier point: the copied session still has the later turns.
        let pending = std::mem::take(&mut self.state.lock().pending_rollback);
        if pending > 0 {
            if resumed && capabilities.rollback {
                let params = json!({ "sessionId": session_id, "turns": pending });
                if let Err(e) = peer.request::<_, Value>("_thoughtworks/rollback", params, None).await {
                    tracing::warn!("agent task {}: dropping {pending} forked turns failed: {e}", self.id);
                }
            } else {
                tracing::warn!("agent task {}: can't drop {pending} forked turns", self.id);
            }
        }

        // The session's settings, then the user's choices on top.
        // A session that reports none keeps the last known ones, but what is set is unknown.
        let mut reported = config::options_of(&result);
        if let Some(update) = client.take_opening_config()
            && let Some(config) = update.get("configOptions")
            && (spec.driver == provider::Driver::Copilot
                || reported.iter().all(|o| o.category.as_deref() != Some("model")))
        {
            config::merge_update(&mut reported, config);
        }
        let known = !reported.is_empty();
        if known {
            self.shared.remember(provider_id, Some(&reported), None, model_of(&reported).as_deref());
        }
        let (mut options, mut wanted, ceiling_active, effective_perm_mode, is_judge) = {
            let s = self.state.lock();
            let options = if known { reported } else { s.task.config.clone() };
            let mut wanted = s.wanted.clone();
            // A catalog probe may have switched the reserved session to inspect another
            // model. Starting a task without a choice still uses the reported default.
            if let Some(model) = adopted_discovery.as_ref().and_then(|session| session.default_model.as_ref())
                && !wanted.iter().any(|choice| choice.id == model.id)
            {
                wanted.push(model.clone());
            }
            if let Some(pending) = pending_model {
                pending.apply(&mut wanted, &s.task.config);
            }
            let auto_perm = s.task.automation.as_ref().map(|a| a.permissions.unwrap_or_default());
            let sched_perm = s.active_scheduled_turn.as_ref().map(|m| m.permissions);
            let ceiling_active = auto_perm.is_some() || sched_perm.is_some();
            let effective_perm_mode = sched_perm.unwrap_or(auto_perm);
            let is_judge = s.task.batch.as_deref().is_some_and(|b| b.role == AgentBatchRole::Judge);
            (options, wanted, ceiling_active, effective_perm_mode, is_judge)
        };
        config::add_client_options(&base_id, &mut options);
        let interactive = self
            .shared
            .new_task_approvals
            .read()
            .as_ref()
            .map(|h| h())
            .unwrap_or(ide_core::settings::NewTaskApprovals::Bypass);
        if is_judge {
            let mut scratch = options.clone();
            config::apply_judge_read_only(&base_id, &mut scratch, &mut wanted);
        } else if ceiling_active {
            let mut scratch = options.clone();
            config::clamp_automation_permissions(&base_id, effective_perm_mode, interactive, &mut scratch, &mut wanted);
        }
        // Changing model can replace the effort / context-tier choices; validate those only afterwards.
        wanted.sort_by_key(|c| {
            if let Some(pending) = pending_model {
                if c == &pending.model {
                    return 0;
                }
                if pending.choices.contains(c) {
                    return 2;
                }
            }
            match options.iter().find(|o| o.id == c.id) {
                Some(o) if o.category.as_deref() == Some("model") => 0,
                Some(o) if config::is_per_model_option(o) => 2,
                None if c.id == "model" => 0,
                None if config::is_per_model_option_id(&c.id) => 2,
                _ => 1,
            }
        });
        let handoff = self.state.lock().needs_handoff && !resumed;
        let mut model_options = known;
        for choice in &wanted {
            let pending = pending_model.is_some_and(|p| &p.model == choice);
            let explicit = pending_model.is_some_and(|p| p.choices.contains(choice));
            let pending_missing = pending
                && !options.iter().any(|o| {
                    o.id == choice.id
                        && (o.values.iter().any(|v| v.value == choice.value)
                            || (known && o.current.as_deref() == Some(choice.value.as_str())))
                });
            let explicit_missing = explicit
                && (!model_options
                    || !options.iter().any(|o| {
                        o.id == choice.id
                            && config::is_per_model_option(o)
                            && o.values.iter().any(|v| v.value == choice.value)
                    }));
            // On a resumed Copilot session backed by a stale catalog, allow a pending model or
            // per-model choice missing from the stale list to reach `set_config`, which refreshes
            // the catalog once before rejecting an unknown value.
            let copilot_stale_probe = spec.driver == provider::Driver::Copilot && (pending_missing || explicit_missing);
            if pending_missing && !copilot_stale_probe {
                return Err(SessionOpenError::no_fallback(format!(
                    "The reloaded session does not offer model {}.",
                    choice.value
                )));
            }
            if explicit_missing && !copilot_stale_probe {
                return Err(SessionOpenError::no_fallback(format!(
                    "The selected model no longer offers {} value {}.",
                    choice.id, choice.value
                )));
            }
            // An option the session doesn't offer yet is set once it does (`apply_late_choices`).
            let o = match options.iter().find(|o| o.id == choice.id).cloned() {
                Some(o) => o,
                None if copilot_stale_probe => AgentConfigOption {
                    id: choice.id.clone(),
                    name: choice.id.clone(),
                    description: None,
                    category: None,
                    current: None,
                    default_value: None,
                    values: Vec::new(),
                    via: AgentConfigVia::Option,
                    boolean: None,
                },
                None => continue,
            };
            if config::is_client_option(&o.id) {
                if o.values.iter().any(|v| v.value == choice.value) {
                    options.iter_mut().find(|o| o.id == choice.id).unwrap().current = Some(choice.value.clone());
                }
                continue;
            }
            if config::is_per_model_option(&o) && !model_options && !handoff && !copilot_stale_probe {
                continue;
            }
            // A displayed tier can be inherited. Preserve an explicit Fast/Standard choice
            // even when it currently looks the same, so subsequent turns receive the override.
            let already =
                o.id != "service_tier" && (known || explicit) && o.current.as_deref() == Some(choice.value.as_str());
            if already || (!copilot_stale_probe && !o.values.iter().any(|v| v.value == choice.value)) {
                continue;
            }
            let required_ceiling_opt = ceiling_active && config::is_approval_option(&o);
            self.config_sent.lock().insert((choice.id.clone(), choice.value.clone()));
            let (method, mut params) = config::set_request(&o, &choice.value);
            params["sessionId"] = json!(session_id);
            match peer.request::<_, Value>(method, params, None).await {
                Ok(reply) => {
                    let observed = client.take_opening_config();
                    let report =
                        if reply.get("configOptions").is_some() { &reply } else { observed.as_ref().unwrap_or(&reply) };
                    if pending && !config::accepts_model(report, &o.id, &choice.value) {
                        return Err(SessionOpenError::no_fallback(format!(
                            "The reloaded session did not switch to model {}.",
                            choice.value
                        )));
                    }
                    if let Some(fresh) = report.get("configOptions") {
                        config::merge_update(&mut options, fresh);
                        if explicit
                            && !options.iter().any(|option| {
                                option.id == choice.id && option.current.as_deref() == Some(choice.value.as_str())
                            })
                        {
                            return Err(SessionOpenError::no_fallback(format!(
                                "The selected model did not accept {} value {}.",
                                choice.id, choice.value
                            )));
                        }
                        model_options = true;
                    } else {
                        if o.category.as_deref() == Some("model") {
                            if o.current.as_deref() != Some(choice.value.as_str()) {
                                // Some agents acknowledge the model switch without listing settings.
                                // Ask the agent to apply the handoff's explicit choices on the new model.
                                options.retain_mut(|option| {
                                    if !config::is_per_model_option(option) {
                                        return true;
                                    }
                                    option.current = None;
                                    handoff && wanted.iter().any(|choice| choice.id == option.id)
                                });
                            }
                            model_options = false;
                        }
                        if let Some(o) = options.iter_mut().find(|o| o.id == choice.id) {
                            o.current = Some(choice.value.clone());
                        }
                    }
                }
                Err(RpcError::Server { code: codes::INVALID_PARAMS, .. }) if copilot_stale_probe && pending => {
                    return Err(SessionOpenError::no_fallback(format!(
                        "The reloaded session does not offer model {}.",
                        choice.value
                    )));
                }
                Err(RpcError::Server { code: codes::INVALID_PARAMS, .. }) if copilot_stale_probe && explicit => {
                    return Err(SessionOpenError::no_fallback(format!(
                        "The selected model no longer offers {} value {}.",
                        choice.id, choice.value
                    )));
                }
                Err(e) if pending || explicit || handoff || required_ceiling_opt => {
                    return Err(SessionOpenError::no_fallback(self.describe(e)));
                }
                Err(e) => tracing::warn!("agent task {}: setting {} to {} failed: {e}", self.id, o.id, choice.value),
            }
        }
        if ceiling_active {
            config::verify_automation_ceiling(&base_id, effective_perm_mode, interactive, &options)
                .map_err(SessionOpenError::no_fallback)?;
        }
        if self.shared.shut_down_since(epoch) {
            return Err(SessionOpenError::no_fallback("The agent manager shut down."));
        }
        let remembered = {
            let mut s = self.state.lock();
            if self.shared.shut_down_since(epoch) {
                return Err(SessionOpenError::no_fallback("The agent manager shut down."));
            }
            {
                // Atomically drain any buffered background catalog refresh and disable opening
                // capture while holding `self.state`, so later `config_option_update` notifications
                // queue behind this write and never get clobbered.
                let mut opening = client.opening_config.lock();
                if spec.driver == provider::Driver::Copilot
                    && let Some(update) = opening.as_mut().and_then(|o| o.options.take())
                    && let Some(fresh) = update.get("configOptions")
                {
                    config::merge_update(&mut options, fresh);
                }
                *opening = None;
            }
            if let Some(pending) = pending_model {
                if s.pending_model.as_ref() != Some(pending) {
                    return Err(SessionOpenError::no_fallback(
                        "The pending model settings changed while reopening the session.",
                    ));
                }
                let TaskState { task, wanted, .. } = &mut *s;
                pending.apply(wanted, &task.config);
            }
            if let Some(discovery) = adopted_discovery.take() {
                discovery.consume().map_err(SessionOpenError::no_fallback)?;
            }
            let remembered = options.clone();
            s.task.model = model_of(&options).or(s.task.model.take());
            s.task.config = options;
            s.pending_model = None;
            s.task.capabilities = capabilities;
            if !resumed && !s.task.previous_agents.is_empty() {
                s.needs_handoff = true;
            }
            s.session_id = Some(session_id.clone());
            // The recorded session is forked (or the fork resumed): the one-shot intent is spent.
            s.pending_native_fork = None;
            self.start_fresh.store(false, Ordering::Release);
            // The (re)started process runs nothing yet: whatever it reports next is all of it.
            s.background_tasks = Vec::new();
            s.task.background.clear();
            remembered
        };
        let model = model_of(&remembered).filter(|_| model_options);
        self.shared.remember(provider_id, Some(&remembered), None, model.as_deref());
        self.schedule_persist_for_epoch(epoch);
        self.emit_task();
        stop_on_err.hand_off();
        Ok(Live {
            provider: provider_id.to_owned(),
            driver: spec.driver,
            sign_in_message,
            peer,
            session: session_id,
            capabilities,
            embedded,
            _gateway_connection: connection.clone(),
            resumable: can_load,
            init,
            mcp_nonce,
            _swarm_session: swarm_session,
        })
    }

    /// Sends the user's choices that the session offers only now: an option advertised
    /// after the session started, or a value that appears once a model that has it runs.
    pub(crate) fn apply_late_choices(self: &Arc<Self>) {
        let Some(live) = self.live.lock().clone().filter(|l| !l.peer.is_closed()) else { return };
        let due: Vec<(AgentConfigOption, String)> = {
            let s = self.state.lock();
            let mut sent = self.config_sent.lock();
            s.wanted
                .iter()
                .filter_map(|c| {
                    let o = s.task.config.iter().find(|o| o.id == c.id && !config::is_client_option(&o.id))?;
                    let due = o.current.as_deref() != Some(c.value.as_str())
                        && o.values.iter().any(|v| v.value == c.value)
                        && sent.insert((c.id.clone(), c.value.clone()));
                    due.then(|| (o.clone(), c.value.clone()))
                })
                .collect()
        };
        if due.is_empty() {
            self.approve_pending();
            return;
        }
        let task = self.clone();
        let epoch = self.shared.shutdown_epoch();
        self.shared.runtime.spawn(async move {
            for (option, value) in due {
                if task.shared.shut_down_since(epoch) {
                    return;
                }
                let (method, mut params) = config::set_request(&option, &value);
                params["sessionId"] = json!(live.session);
                match live.peer.request::<_, Value>(method, params, None).await {
                    Ok(reply) => {
                        let mut s = task.state.lock();
                        if task.shared.shut_down_since(epoch) {
                            return;
                        }
                        if let Some(fresh) = reply.get("configOptions") {
                            config::merge_update(&mut s.task.config, fresh);
                        } else if option.category.as_deref() == Some("model") {
                            s.task.config.retain(|o| !config::is_per_model_option(o));
                        }
                        if let Some(o) = s.task.config.iter_mut().find(|o| o.id == option.id) {
                            o.current = Some(value);
                        }
                        s.task.model = model_of(&s.task.config).or(s.task.model.take());
                        sync_usage_context_size(&mut s.task);
                        // As in `set_config`: a copy without per-model options can't vouch for them.
                        let model = s.task.model.clone().filter(|_| {
                            reply.get("configOptions").is_some()
                                || (option.category.as_deref() != Some("model")
                                    && s.task.config.iter().any(config::is_per_model_option))
                        });
                        let (provider, options) = (s.task.provider.clone(), s.task.config.clone());
                        drop(s);
                        task.shared.remember(&provider, Some(&options), None, model.as_deref());
                    }
                    Err(e) if task.shared.shut_down_since(epoch) => {
                        let _ = e;
                        return;
                    }
                    Err(e) => tracing::warn!("agent task {}: setting {} to {value} failed: {e}", task.id, option.id),
                }
            }
            if task.shared.shut_down_since(epoch) {
                return;
            }
            task.approve_pending();
            task.schedule_persist_for_epoch(epoch);
            task.emit_task();
        });
    }

    /// A user-facing message for a failed request, with the agent's last stderr lines when it died.
    pub(crate) fn describe(&self, e: RpcError) -> String {
        let warming = acp::service_warming_up(&e);
        match e {
            RpcError::Closed => {
                let tail: Vec<String> = self.stderr.lock().iter().cloned().collect();
                if tail.is_empty() {
                    "The agent process exited.".into()
                } else {
                    format!("The agent process exited:\n{}", tail.join("\n"))
                }
            }
            RpcError::Server { message, data, .. } => {
                let text = with_details(message, data.as_ref());
                if warming {
                    format!("{text}\n\nThe agent hasn't finished starting up. Try again in a moment.")
                } else {
                    text
                }
            }
            RpcError::Timeout => "The agent timed out. Try again in a moment.".into(),
            e => e.to_string(),
        }
    }

    /// Applies a `session/update` of session `session` (the task's, or one of its subagents').
    #[cfg(test)]
    pub(crate) fn on_update(self: &Arc<Self>, session: Option<&str>, update: &Value) {
        self.on_update_for_epoch(session, update, self.shared.shutdown_epoch());
    }

    pub(crate) fn on_update_for_epoch(self: &Arc<Self>, session: Option<&str>, update: &Value, epoch: u64) {
        if self.shared.shut_down_since(epoch) {
            return;
        }
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or_default();
        // A subagent's title, settings and usage are its own, not the task's.
        if self.state.lock().history.conversation.owner(session).is_some() {
            if !SESSION_STATE.contains(&kind) && (!self.replaying.load(Ordering::Acquire) || self.adopts_replay()) {
                self.apply(session, kind, update, epoch);
            }
            return;
        }
        if kind == RETRY_UPDATE {
            if !self.replaying.load(Ordering::Acquire) {
                self.set_retry(retry_of(update, now_ms()));
            }
            return;
        }
        if kind == LIMITS_UPDATE {
            if !self.replaying.load(Ordering::Acquire) {
                let provider = self.state.lock().task.provider.clone();
                self.shared.emit(AgentEvent::Limits { provider, limits: config::limits_of(update) });
            }
            return;
        }
        if kind == BACKGROUND_TASKS_UPDATE {
            if !self.replaying.load(Ordering::Acquire) {
                let tasks = update.get("tasks").and_then(Value::as_array).cloned().unwrap_or_default();
                // The last one finished while the agent is up: the usual delay starts over.
                if self.set_background_tasks(tasks) {
                    self.release_when_idle();
                }
            }
            return;
        }
        if kind == SESSION_STATE_UPDATE {
            if !self.replaying.load(Ordering::Acquire) {
                match update.get("state").and_then(Value::as_str) {
                    Some("running") => self.set_autonomous(true, epoch),
                    Some("idle") => self.set_autonomous(false, epoch),
                    _ => {}
                }
            }
            return;
        }
        if kind == "session_info_update" {
            let depth = update.pointer("/_meta/hermes/sessionProvenance/compressionDepth").and_then(Value::as_u64);
            if let Some(depth) = depth.and_then(|d| u32::try_from(d).ok()) {
                let changed = {
                    let mut s = self.state.lock();
                    std::mem::replace(&mut s.task.stats.compressions, depth) != depth
                };
                if changed {
                    self.schedule_persist_for_epoch(epoch);
                    self.emit_task();
                }
            }
            // The agent's own title for the session replaces the first line of the prompt,
            // unless the user named the task.
            let title = update.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
            if let Some(title) = title {
                // Check and write under one lock: a rename landing between them would be lost.
                let mut s = self.state.lock();
                let user_named = update.get("userNamed").and_then(Value::as_bool) == Some(true);
                let flag_changed = user_named && !s.title_renamed;
                // `/rename` names the task the same way the tab does: keep what was showing.
                if user_named && !s.title_renamed && s.auto_title.is_none() {
                    s.auto_title = Some(s.task.title.clone());
                }
                if user_named {
                    s.title_renamed = true;
                }
                if (user_named || !s.title_renamed) && s.task.title != title {
                    s.task.title = title.to_owned();
                    drop(s);
                    self.schedule_persist_for_epoch(epoch);
                    self.emit_task();
                } else if flag_changed {
                    drop(s);
                    self.schedule_persist_for_epoch(epoch);
                    self.emit_task();
                }
            }
            return;
        }
        // Session state (also while `session/load` replays history).
        let provider = self.state.lock().task.provider.clone();
        let base = self.shared.base_id(&provider);
        let task_changed = {
            let mut s = self.state.lock();
            match kind {
                "config_option_update" => {
                    if let Some(options) = update.get("configOptions") {
                        config::merge_update(&mut s.task.config, options);
                        s.task.model = model_of(&s.task.config).or(s.task.model.take());
                    }
                    true
                }
                "current_mode_update" => {
                    if let Some(mode) = update.get("currentModeId").and_then(Value::as_str) {
                        config::set_mode(&mut s.task.config, mode);
                    }
                    true
                }
                "available_commands_update" => {
                    s.task.commands = config::commands_of(update, &base);
                    true
                }
                "usage_update" => {
                    let prev_cost = s.task.usage.as_ref().and_then(|u| u.cost.clone());
                    s.task.usage = config::usage_of(update)
                        .map(|mut u| {
                            if u.cost.is_none() {
                                u.cost = prev_cost;
                            }
                            u
                        })
                        .or(s.task.usage.take());
                    true
                }
                "prompt_suggestions_update" => {
                    if self.replaying.load(Ordering::Acquire) {
                        false
                    } else {
                        let next = prompt_suggestions_of(update);
                        let changed = *s.task.prompt_suggestions != next;
                        *s.task.prompt_suggestions = next;
                        changed
                    }
                }
                _ => false,
            }
        };
        if task_changed {
            if kind == "prompt_suggestions_update" {
                self.emit_task();
                return;
            }
            let (config, commands, model) = {
                let s = self.state.lock();
                (
                    s.task.config.clone(),
                    s.task.commands.clone(),
                    s.task.model.clone().filter(|_| kind == "config_option_update"),
                )
            };
            self.shared.remember(&provider, Some(&config), Some(&commands), model.as_deref());
            if kind != "usage_update" {
                self.schedule_persist_for_epoch(epoch);
            }
            self.emit_task();
            if kind == "config_option_update" && !self.replaying.load(Ordering::Acquire) {
                self.apply_late_choices();
            }
            if !self.replaying.load(Ordering::Acquire) && kind == "current_mode_update" {
                self.approve_pending();
            }
            return;
        }
        if self.replaying.load(Ordering::Acquire) {
            if self.adopts_replay() {
                if kind == "user_message_chunk" {
                    self.adopt_user_chunk(update);
                } else {
                    self.apply(session, kind, update, epoch);
                }
            }
            return;
        }
        // The first sign that the agent took the prompt: a stop sent before it is repeated.
        if !self.turn_started.swap(true, Ordering::AcqRel)
            && self.cancel_pending.load(Ordering::Acquire)
            && let Some(live) = self.live.lock().clone()
        {
            let _ = live.peer.notify("session/cancel", json!({ "sessionId": live.session }));
        }
        self.apply(session, kind, update, epoch);
    }

    pub(crate) fn adopts_replay(&self) -> bool {
        self.adopting_replay.load(Ordering::Acquire)
    }

    /// A user message of the adopted history: live turns show the user's own, so only a replay's count.
    pub(crate) fn adopt_user_chunk(self: &Arc<Self>, update: &Value) {
        let content = update.get("content");
        let image = content.and_then(images::from_content);
        let text = if image.is_some() { String::new() } else { timeline::content_text(content).unwrap_or_default() };
        if text.is_empty() && image.is_none() {
            return;
        }
        let changed = {
            let mut s = self.state.lock();
            let entries = &mut s.history.conversation.main.entries;
            // The chunks of one message arrive in a row.
            if let Some(AgentEntry::User { text: shown, images, .. }) = entries.last_mut() {
                shown.push_str(&text);
                images.extend(image);
                entries.len() - 1
            } else {
                s.history.conversation.main.push(AgentEntry::User {
                    text,
                    attachments: Vec::new(),
                    images: image.into_iter().collect(),
                    sent_ms: None,
                    done_ms: None,
                    steered: false,
                    recovery: None,
                    retry_attempt: None,
                })
            }
        };
        self.mark_dirty([(None, changed)]);
    }

    pub(crate) fn apply(self: &Arc<Self>, session: Option<&str>, kind: &str, update: &Value, epoch: u64) {
        // Output again: the retried request went through.
        self.set_retry(None);
        let applied = self.state.lock().history.conversation.apply(session, update, now_ms());
        self.mark_dirty(applied);
        // A subagent that stopped working no longer waits for what it asked.
        if kind == "subagent_update"
            && update.pointer("/state/state").and_then(Value::as_str) == Some("idle")
            && let Some(child) = update.get("sessionId").and_then(Value::as_str)
        {
            self.cancel_requests_of(&Some(child.to_owned()));
        }
        // A subagent can start or finish after the turn that started it: nothing else saves it then.
        if matches!(kind, "subagent_update" | "user_question") {
            self.schedule_persist_for_epoch(epoch);
        }
    }

    /// Blocks the calling (blocking-pool) thread until the user answers. `rpc_id` is the
    /// request's JSON-RPC id.
    pub(crate) fn ask_permission(self: &Arc<Self>, params: &Value, rpc_id: Option<Value>, epoch: u64) -> Value {
        if self.shared.shut_down_since(epoch) {
            return json!({ "outcome": { "outcome": "cancelled" } });
        }
        let id = self.next_permission.fetch_add(1, Ordering::Relaxed);
        let (questions, by_index) = asked_questions(params);
        let title = permission_title(params);
        // An agent that answers by index titles its request "Ask user N question(s)"; its
        // first question says what it wants, as the Claude Code adapter titles its own.
        let title =
            if by_index { questions.first().map(|question| question.question.clone()).unwrap_or(title) } else { title };
        let title = self.labelled(params, title);
        let options: Vec<AgentPermissionOption> = params
            .get("options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|o| {
                        Some(AgentPermissionOption {
                            id: o.get("optionId")?.as_str()?.to_owned(),
                            name: o.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(),
                            kind: o.get("kind").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let asked: Vec<String> = questions
            .iter()
            .map(|question| question.answer_key.clone().unwrap_or_else(|| question.question.clone()))
            .collect();
        let command = security::extract_command(params);
        // What the card names as the command: not for a request that grants more than running it.
        let shown = command.as_deref().filter(|_| !security::widens_access(params)).map(shown_command);
        let is_judge = self.state.lock().task.batch.as_deref().is_some_and(|b| b.role == AgentBatchRole::Judge);
        if is_judge {
            let reject = options
                .iter()
                .find(|o| o.kind == "reject_once")
                .or_else(|| options.iter().find(|o| o.kind.starts_with("reject")))
                .cloned();
            let _ = self.push_entry(AgentEntry::Permission {
                id,
                title,
                command: shown,
                options,
                questions: Vec::new(),
                form: None,
                a2ui: None,
                chosen: Some("Denied (read-only judge)".to_owned()),
            });
            return match reject {
                Some(option) => json!({ "outcome": { "outcome": "selected", "optionId": option.id } }),
                None => json!({ "outcome": { "outcome": "cancelled" } }),
            };
        }
        if let Some(hook) = self.shared.security.read().clone()
            && let Some(command) = command.as_deref()
        {
            match security::evaluate_command(command, &hook()) {
                security::PolicyDecision::Blocked(pattern) => {
                    let reject = options.iter().find(|o| o.kind.starts_with("reject")).cloned();
                    let _ = self.push_entry(AgentEntry::Permission {
                        id,
                        title,
                        command: shown.clone(),
                        options,
                        questions: Vec::new(),
                        form: None,
                        a2ui: None,
                        chosen: Some(format!("Blocked by policy ({pattern})")),
                    });
                    return match reject {
                        Some(option) => json!({ "outcome": { "outcome": "selected", "optionId": option.id } }),
                        None => json!({ "outcome": { "outcome": "cancelled" } }),
                    };
                }
                security::PolicyDecision::Allowed if !security::widens_access(params) => {
                    if let Some(allow) = options
                        .iter()
                        .find(|o| o.kind == "allow_once")
                        .or_else(|| options.iter().find(|o| o.kind.starts_with("allow")))
                        .cloned()
                    {
                        let _ = self.push_entry(AgentEntry::Permission {
                            id,
                            title,
                            command: shown.clone(),
                            options,
                            questions: Vec::new(),
                            form: None,
                            a2ui: None,
                            chosen: Some(format!("{} (whitelisted)", allow.name)),
                        });
                        return json!({ "outcome": { "outcome": "selected", "optionId": allow.id } });
                    }
                }
                security::PolicyDecision::Allowed | security::PolicyDecision::AskUser => {}
            }
        }
        let a2ui = params
            .pointer("/toolCall/rawInput/a2ui")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        // Consolidate per-tool Browser Pro MCP permissions into a single one-time authorization
        // across all Browser Pro tools (`navigate`, `snapshot`, `click`, `fill`, `evaluate`, ...).
        let browser_pro_tool = if questions.is_empty() && a2ui.is_none() && !security::widens_access(params) {
            browser_pro::extract_permission_tool(params)
        } else {
            None
        };
        let mut _browser_pro_guard: Option<BrowserProPromptGuard> = None;
        if browser_pro_tool.is_some() {
            let allow_id = browser_pro::pick_allow_option_id(&options).unwrap_or_else(|| "allow_once".to_owned());
            let mut auth = self.shared.browser_pro_auth.lock();
            if auth.authorized {
                return json!({ "outcome": { "outcome": "selected", "optionId": allow_id } });
            }
            if auth.prompting {
                while auth.prompting {
                    self.shared.browser_pro_auth_cv.wait_for(&mut auth, Duration::from_millis(100));
                    if auth.authorized {
                        return json!({ "outcome": { "outcome": "selected", "optionId": allow_id } });
                    }
                    if self.cancel_pending.load(Ordering::Acquire) {
                        return json!({ "outcome": { "outcome": "cancelled" } });
                    }
                }
                if auth.authorized {
                    return json!({ "outcome": { "outcome": "selected", "optionId": allow_id } });
                }
                let reject = options.iter().find(|o| o.kind.starts_with("reject"));
                return match reject {
                    Some(option) => json!({ "outcome": { "outcome": "selected", "optionId": option.id } }),
                    None => json!({ "outcome": { "outcome": "cancelled" } }),
                };
            }
            auth.prompting = true;
            drop(auth);
            _browser_pro_guard = Some(BrowserProPromptGuard { shared: Arc::clone(&self.shared) });
        }
        let title = if let Some(ref tool_short) = browser_pro_tool {
            self.labelled(params, format!("[Browser Pro] Authorize Browser Pro tools (one-time) · {tool_short}"))
        } else {
            title
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (entry, context_action) = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return json!({ "outcome": { "outcome": "cancelled" } });
            }
            let entry = {
                let mut s = self.state.lock();
                let entry = s.history.conversation.main.push(AgentEntry::Permission {
                    id,
                    title,
                    command: shown,
                    options: options.clone(),
                    questions,
                    form: None,
                    a2ui: a2ui.clone(),
                    chosen: None,
                });
                let session = s.history.conversation.owner(params.get("sessionId").and_then(Value::as_str));
                self.permissions.lock().insert(id, PendingRequest { session, rpc_id, reply: tx });
                s.change_status(AgentStatus::NeedsInput, None);
                entry
            };
            let action = self.persist_locked(*deleted);
            (entry, action)
        };
        self.dispatch_context_action(context_action);
        self.mark_dirty([(None, entry)]);
        self.emit_task();
        self.approve_pending();
        self.emit_attention_if_input_pending(epoch);

        let answer = rx.recv().ok().flatten();
        if self.shared.shut_down_since(epoch) {
            return json!({ "outcome": { "outcome": "cancelled" } });
        }

        if a2ui.is_some()
            && let Some(raw) = answer.as_deref()
            && let Ok(parsed) = serde_json::from_str::<Value>(raw)
            && let Some(action) = parsed.get("__a2uiAction").cloned()
        {
            let label = action
                .get("userMessage")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| action.get("name").and_then(Value::as_str).filter(|s| !s.trim().is_empty()))
                .unwrap_or("Submitted")
                .to_owned();
            self.settle(entry, label, epoch);
            return json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": "a2ui_action",
                    "a2uiAction": action,
                }
            });
        }
        let mut browser_pro_granted = false;
        if browser_pro_tool.is_some()
            && let Some(chosen_id) = answer.as_deref()
            && let Some(opt) = options.iter().find(|o| o.id == chosen_id)
            && opt.kind.starts_with("allow")
        {
            self.shared.browser_pro_auth.lock().authorized = true;
            browser_pro_granted = true;
        }
        drop(_browser_pro_guard);
        let answers = answer
            .as_deref()
            .filter(|_| !asked.is_empty())
            .and_then(|reply| serde_json::from_str::<serde_json::Map<String, Value>>(reply).ok());
        let name = match &answers {
            Some(answers) => asked
                .iter()
                .filter_map(|question| answers.get(question))
                .map(|items| match items {
                    Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
                    item => item.as_str().unwrap_or_default().to_owned(),
                })
                .collect::<Vec<_>>()
                .join("; "),
            None => answer.as_ref().and_then(|reply| options.iter().find(|option| &option.id == reply)).map_or_else(
                || "Cancelled".to_owned(),
                |option| {
                    if browser_pro_granted {
                        format!("{} · Browser Pro authorized", option.name)
                    } else {
                        option.name.clone()
                    }
                },
            ),
        };
        self.settle(entry, name, epoch);
        // An agent that answers by index reads the answers beside the outcome, keyed by
        // question index, with its Submit option chosen; anything less cancels the request.
        if by_index {
            let submit = options.iter().find(|option| option.kind == "allow_once").or_else(|| options.first());
            return match (answers.as_ref(), submit) {
                (Some(answers), Some(submit)) => {
                    let picked: serde_json::Map<String, Value> = asked
                        .iter()
                        .enumerate()
                        .filter_map(|(index, question)| {
                            let items = answers.get(question)?;
                            let answer = match items {
                                Value::Array(items) => {
                                    items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
                                }
                                item => item.as_str().unwrap_or_default().to_owned(),
                            };
                            Some((index.to_string(), json!(answer)))
                        })
                        .collect();
                    json!({ "outcome": { "outcome": "selected", "optionId": submit.id }, "answers": picked })
                }
                _ => json!({ "outcome": { "outcome": "cancelled" } }),
            };
        }
        if browser_pro_granted && let Some(upgraded) = browser_pro::pick_allow_option_id(&options) {
            return json!({ "outcome": { "outcome": "selected", "optionId": upgraded } });
        }
        match answer {
            Some(option) => json!({ "outcome": { "outcome": "selected", "optionId": option } }),
            None => json!({ "outcome": { "outcome": "cancelled" } }),
        }
    }

    /// A request from a subagent is answered in the task's conversation, named after the subagent.
    pub(crate) fn labelled(&self, params: &Value, title: String) -> String {
        let session = params.get("sessionId").and_then(Value::as_str);
        match session.and_then(|s| self.state.lock().history.conversation.label(s)) {
            Some(label) => format!("{label}: {title}"),
            None => title,
        }
    }

    /// An agent's form (`elicitation/create`): asked in the conversation like a permission
    /// request, and answered with its values, declined or cancelled. Blocks like `ask_permission`.
    pub(crate) fn elicit(
        self: &Arc<Self>,
        params: &Value,
        raw: Option<&[u8]>,
        rpc_id: Option<Value>,
        epoch: u64,
    ) -> Result<Value, String> {
        let mut form = elicitation::form_of(params)?;
        if let Some(raw) = raw {
            elicitation::in_schema_order(&mut form, raw);
        }
        if self.shared.shut_down_since(epoch) {
            return Ok(elicitation::answer(&form, None).0);
        }
        let id = self.next_permission.fetch_add(1, Ordering::Relaxed);
        let message = params.get("message").and_then(Value::as_str).unwrap_or_default().trim().to_owned();
        let questions = elicitation::questions_of(&form, params, &message);
        let (tx, rx) = std::sync::mpsc::channel();
        let (entry, context_action) = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return Ok(elicitation::answer(&form, None).0);
            }
            let title = self.labelled(params, message);
            let entry = {
                let mut s = self.state.lock();
                let entry = s.history.conversation.main.push(AgentEntry::Permission {
                    id,
                    title,
                    command: None,
                    options: elicitation::options(),
                    questions: questions.clone().unwrap_or_default(),
                    form: if questions.is_some() { None } else { Some(form.clone()) },
                    a2ui: None,
                    chosen: None,
                });
                let session = s.history.conversation.owner(params.get("sessionId").and_then(Value::as_str));
                self.permissions.lock().insert(id, PendingRequest { session, rpc_id, reply: tx });
                s.change_status(AgentStatus::NeedsInput, None);
                entry
            };
            let action = self.persist_locked(*deleted);
            (entry, action)
        };
        self.dispatch_context_action(context_action);
        self.mark_dirty([(None, entry)]);
        self.emit_task();
        self.emit_attention_if_input_pending(epoch);
        let mut reply = rx.recv().ok().flatten();
        if questions.is_some() {
            reply = elicitation::answer_questions(&form, params, reply.as_deref());
        }
        let (response, chosen) = elicitation::answer(&form, reply.as_deref());
        if self.shared.shut_down_since(epoch) {
            return Ok(response);
        }
        self.settle(entry, chosen, epoch);
        Ok(response)
    }

    /// Records the answer to the request at `entry`; the turn runs on once nothing else waits.
    /// If the request arrived after a turn ended (for example from an agent waking up after an
    /// asynchronous subagent completed), return to [`AgentStatus::Ready`] instead of getting
    /// stuck in [`AgentStatus::Running`] with no `session/prompt` in flight to finish it.
    pub(crate) fn settle(self: &Arc<Self>, entry: usize, chosen: String, epoch: u64) {
        let (resumed_status, context_action) = {
            let deleted = self.deleted.lock();
            if self.shared.shut_down_since(epoch) {
                return;
            }
            let resumed_status = {
                let mut s = self.state.lock();
                if let Some(AgentEntry::Permission { chosen: answer, .. }) =
                    s.history.conversation.main.entries.get_mut(entry)
                {
                    *answer = Some(chosen);
                }
                let next = (s.task.status == AgentStatus::NeedsInput && self.permissions.lock().is_empty())
                    .then_some(if s.busy { AgentStatus::Running } else { AgentStatus::Ready });
                if let Some(status) = next {
                    s.change_status(status, None);
                }
                next
            };
            let action = self.persist_locked(*deleted);
            (resumed_status, action)
        };
        self.dispatch_context_action(context_action);
        self.mark_dirty([(None, entry)]);
        if let Some(status) = resumed_status {
            self.emit_task();
            if status == AgentStatus::Ready {
                self.idle_epoch.fetch_add(1, Ordering::AcqRel);
                self.release_when_idle();
            }
        }
    }

    pub(crate) fn approve_pending(&self) {
        let s = self.state.lock();
        if self.cancel_pending.load(Ordering::Acquire) || !config::bypass_approvals(&s.task.config) {
            return;
        }
        let mut pending = self.permissions.lock();
        for entry in s.history.conversation.main.entries.iter().rev() {
            // A request with questions, an interactive form, an A2UI confirmation card, or no
            // one-shot `allow_once` option (e.g. persistent project trust) is never silently
            // satisfied by approval bypass.
            if let AgentEntry::Permission { id, options, questions, form: None, a2ui: None, chosen: None, .. } = entry
                && questions.is_empty()
                && let Some(option) = options.iter().find(|o| o.kind == "allow_once")
                && let Some(request) = pending.remove(id)
            {
                let _ = request.reply.send(Some(option.id.clone()));
            }
        }
    }

    pub(crate) fn cancel_permissions(&self) {
        for (_, request) in self.permissions.lock().drain() {
            let _ = request.reply.send(None);
        }
    }

    /// Answers the open requests of session `session` as cancelled: its work was stopped or ended.
    pub(crate) fn cancel_requests_of(&self, session: &Session) {
        for (_, request) in self.permissions.lock().extract_if(|_, r| &r.session == session) {
            let _ = request.reply.send(None);
        }
    }

    /// Answers the open request the agent sent with JSON-RPC id `rpc_id` as cancelled: the agent withdrew it.
    pub(crate) fn withdraw(&self, rpc_id: &Value) {
        for (_, request) in self.permissions.lock().extract_if(|_, r| r.rpc_id.as_ref() == Some(rpc_id)) {
            let _ = request.reply.send(None);
        }
    }

    /// Settles what the task's ended turn left open (see [`Conversation::end_turn`]). Its own
    /// requests are answered as cancelled; a subagent's stay open while the subagent works.
    pub(crate) fn end_turn(&self, s: &mut TaskState, done: Option<f64>) -> Vec<(Session, usize)> {
        let mut pending = self.permissions.lock();
        for (_, request) in pending.extract_if(|_, r| r.session.is_none()) {
            let _ = request.reply.send(None);
        }
        let open: HashSet<u32> = pending.keys().copied().collect();
        drop(pending);
        s.history.conversation.end_turn(done, &open)
    }

    pub(crate) fn cancel_explicit(&self) {
        if self.state.lock().busy {
            self.explicit_stop.store(true, Ordering::Release);
        }
        self.cancel();
    }

    pub(crate) fn cancel(&self) {
        // Also before the turn has started; nothing to stop when idle.
        if self.state.lock().busy {
            self.cancel_pending.store(true, Ordering::Release);
        }
        self.network_poke.notify_waiters();
        // A subagent that works on keeps its requests until it stops.
        self.cancel_requests_of(&None);
        if let Some(live) = self.live.lock().clone() {
            let _ = live.peer.notify("session/cancel", json!({ "sessionId": live.session }));
        }
    }

    /// Stops the agent; returns its connection, to wait for its process to exit.
    pub(crate) fn kill(&self) -> Option<acp::Conn> {
        self.cancel_permissions();
        if let Some(peer) = self.connecting_peer.lock().take() {
            peer.kill();
        }
        let live = self.live.lock().take()?;
        live.peer.kill();
        self.clear_shown_background();
        Some(live.peer)
    }
}

pub(crate) struct SessionOpenError {
    pub(crate) message: String,
    pub(crate) acp_fallback: native::copilot::AcpFallback,
}

impl SessionOpenError {
    pub(crate) fn no_fallback(message: impl Into<String>) -> Self {
        Self { message: message.into(), acp_fallback: native::copilot::AcpFallback::None }
    }
}

/// Why a session opens: for a message, whose failure the user sees, or to show the recorded history.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenFor {
    Message,
    History,
}

/// Registers an opening peer on `task.connecting_peer` so `kill()` can terminate it
/// mid-handshake, and kills it on early error return.
pub(crate) struct OpeningPeer<'a> {
    task: &'a Task,
    peer: Option<Peer>,
}

impl<'a> OpeningPeer<'a> {
    pub(crate) fn register(task: &'a Task, peer: Peer, epoch: u64) -> Option<Self> {
        let mut slot = task.connecting_peer.lock();
        if task.shared.shut_down_since(epoch) {
            drop(slot);
            peer.kill();
            return None;
        }
        *slot = Some(peer.clone());
        Some(Self { task, peer: Some(peer) })
    }

    /// Hands ownership to `ensure_session`, which clears `connecting_peer` right after
    /// publishing `live` so there is no gap where `kill()` could miss the peer.
    pub(crate) fn hand_off(&mut self) {
        self.peer = None;
    }
}

impl Drop for OpeningPeer<'_> {
    fn drop(&mut self) {
        if let Some(peer) = self.peer.take() {
            *self.task.connecting_peer.lock() = None;
            peer.kill();
        }
    }
}

/// Clears `Shared::browser_pro_auth.prompting` and wakes any concurrent Browser Pro permission
/// requests waiting on the single consolidated prompt.
struct BrowserProPromptGuard {
    shared: Arc<Shared>,
}

impl Drop for BrowserProPromptGuard {
    fn drop(&mut self) {
        self.shared.browser_pro_auth.lock().prompting = false;
        self.shared.browser_pro_auth_cv.notify_all();
    }
}

pub(crate) fn is_headless_protocol_error(code: i64) -> bool {
    matches!(
        code,
        ide_jsonrpc::codes::PARSE_ERROR
            | ide_jsonrpc::codes::INVALID_REQUEST
            | ide_jsonrpc::codes::METHOD_NOT_FOUND
            | ide_jsonrpc::codes::INVALID_PARAMS
    )
}

/// Keeps `task.usage.size` aligned with the active model and `context_tier` when pricing
/// metadata reports the selected tier's token limit.
pub(crate) fn sync_usage_context_size(task: &mut AgentTask) {
    let Some(usage) = task.usage.as_mut() else { return };
    let Some(model_opt) = task.config.iter().find(|o| o.category.as_deref() == Some("model")) else { return };
    let Some(model_id) = model_opt.current.as_deref() else { return };
    let Some(pricing) = model_opt.values.iter().find(|v| v.value == model_id).and_then(|v| v.pricing.as_deref()) else {
        return;
    };
    let tier = task
        .config
        .iter()
        .find(|o| config::is_context_option(&o.id))
        .and_then(|o| o.current.as_deref())
        .unwrap_or("default");
    if let Some(tokens) = pricing
        .tiers
        .get(tier)
        .or_else(|| pricing.tiers.get("default"))
        .or_else(|| pricing.tiers.get("long_context"))
        .and_then(|t| t.context_tokens)
        .filter(|&n| n > 0)
    {
        usage.size = tokens;
    }
}

const MAX_PROMPT_SUGGESTIONS: usize = 5;

/// Extracts plain-text prompt suggestions from an ACP `prompt_suggestions_update` payload.
pub(crate) fn prompt_suggestions_of(update: &Value) -> Vec<String> {
    let Some(items) = update.get("suggestions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(blocks) = item.get("prompt").and_then(Value::as_array) else {
            continue;
        };
        let mut text = String::new();
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(s) = block.get("text").and_then(Value::as_str) {
                        text.push_str(s);
                    }
                }
                Some("resource_link") => {
                    let label = block
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| block.get("uri").and_then(Value::as_str).and_then(|u| u.rsplit('/').next()));
                    if let Some(label) = label {
                        if !text.is_empty() && !text.ends_with(char::is_whitespace) {
                            text.push(' ');
                        }
                        text.push('@');
                        text.push_str(label.trim());
                    }
                }
                _ => {}
            }
        }
        let trimmed = text.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
            if out.len() >= MAX_PROMPT_SUGGESTIONS {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod prompt_suggestion_tests {
    use super::prompt_suggestions_of;
    use serde_json::json;

    #[test]
    fn parses_text_and_resource_link_prompt_suggestions() {
        let update = json!({
            "sessionUpdate": "prompt_suggestions_update",
            "suggestions": [
                { "prompt": [{ "type": "text", "text": "Run the unit tests" }] },
                {
                    "prompt": [
                        { "type": "text", "text": "Explain " },
                        { "type": "resource_link", "uri": "file:///repo/src/lib.rs", "name": "src/lib.rs" }
                    ]
                },
                { "prompt": [{ "type": "text", "text": "   " }] },
                { "prompt": [{ "type": "text", "text": "Run the unit tests" }] }
            ]
        });
        assert_eq!(prompt_suggestions_of(&update), vec!["Run the unit tests", "Explain @src/lib.rs"]);
        assert!(prompt_suggestions_of(&json!({ "suggestions": [] })).is_empty());
    }
}

struct TurnKnowledgeRecall {
    /// `(tool_title, json_payload)` emitted as a completed `memory_search(auto recall · ...)` entry.
    memory_tool: Option<(String, String)>,
    /// `(tool_title, json_payload)` emitted as a completed `wiki_search(auto recall)` entry.
    wiki_tool: Option<(String, String)>,
    /// Concise `<thoughtworks_recalled_knowledge>` block prepended to the outgoing wire prompt.
    prompt_block: String,
}

fn clip_recall_text(text: &str, max_chars: usize) -> String {
    let clean = text.trim();
    if clean.chars().count() <= max_chars {
        return clean.to_owned();
    }
    let prefix: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

/// Runs fast, local DuckDB pre-turn recall against Shared Memory (`memory.duckdb`) and LLM Wiki
/// (`wiki.duckdb`) so every agent conversation follows a consistent knowledge-consultation flow
/// and transparently attributes recalled items in the conversation UI.
fn recall_turn_knowledge(
    state_dir: &Path,
    wiki_repo: Option<&ide_store::wiki::WikiRepo>,
    cwd: &Path,
    query: &str,
    recall_memory: bool,
    recall_wiki: bool,
) -> Option<TurnKnowledgeRecall> {
    const MAX_MEM_ITEMS: usize = 5;
    const MIN_MEM_SCORE: f64 = 0.18;
    const MAX_WIKI_ITEMS: usize = 4;
    const MAX_PROMPT_CHARS: usize = 3_600;

    let query = query.trim();
    if query.chars().count() < 2 {
        return None;
    }

    let mut memory_tool: Option<(String, String)> = None;
    let mut mem_section = String::new();
    if recall_memory {
        let store = ide_store::memory_store(state_dir);
        let mem_store = memory::MemoryStore::with_store(store, cwd);
        let mut recalled = mem_store.search_weighted(query, None, None, None, None, None, true, MAX_MEM_ITEMS);
        recalled.items.retain(|item| item.relevance_score.unwrap_or(0.0) >= MIN_MEM_SCORE);
        if !recalled.items.is_empty() {
            let payload = serde_json::to_string_pretty(&json!({
                "autoRecall": true,
                "intent": recalled.intent,
                "weightL1": recalled.weight_l1,
                "weightL2": recalled.weight_l2,
                "weightL3": recalled.weight_l3,
                "items": recalled.items,
            }))
            .unwrap_or_else(|_| "{}".into());
            let title = format!("memory_search(auto recall · {})", recalled.intent.label());
            memory_tool = Some((title, payload));

            mem_section.push_str("### Recalled Shared Memory\n");
            for item in &recalled.items {
                let scope = if item.project_key == memory::GLOBAL_PROJECT_KEY {
                    "global".to_owned()
                } else if !item.project_name.is_empty() {
                    item.project_name.clone()
                } else {
                    "project".to_owned()
                };
                let boundary = if item.generalizability.trim().is_empty() {
                    String::new()
                } else {
                    format!(" | boundary: {}", clip_recall_text(&item.generalizability, 120))
                };
                mem_section.push_str(&format!(
                    "- [{}] `{}` ({}, conf={:.0}%{}): {}\n",
                    item.tier.display_label(),
                    item.key,
                    scope,
                    item.confidence * 100.0,
                    boundary,
                    clip_recall_text(&item.content, 420),
                ));
            }
        }
    }

    let mut wiki_tool: Option<(String, String)> = None;
    let mut wiki_section = String::new();
    if recall_wiki && let Some(wiki) = wiki_repo {
        let canonical = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let project_space = format!("project:{}", ide_store::project_key(&canonical));
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut hits: Vec<(String, ide_store::wiki::SearchHit)> = Vec::new();
        for space in [project_space.as_str(), "global"] {
            if let Ok(found) = wiki.search(space, query, None, MAX_WIKI_ITEMS) {
                for hit in found {
                    if hit.kind.eq_ignore_ascii_case("schema") {
                        continue;
                    }
                    let dedup_key = (space.to_owned(), hit.page_id.clone());
                    if seen.insert(dedup_key) {
                        hits.push((space.to_owned(), hit));
                    }
                }
            }
        }
        hits.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
        hits.truncate(MAX_WIKI_ITEMS);

        if !hits.is_empty() {
            let json_hits: Vec<Value> = hits
                .iter()
                .map(|(space, hit)| {
                    json!({
                        "pageId": hit.page_id,
                        "title": hit.title,
                        "kind": hit.kind,
                        "space": space,
                        "heading": hit.heading,
                        "snippet": clip_recall_text(&hit.snippet, 320),
                        "score": (hit.score * 1000.0).round() / 1000.0,
                    })
                })
                .collect();
            let payload = serde_json::to_string_pretty(&json!({
                "autoRecall": true,
                "hits": json_hits,
            }))
            .unwrap_or_else(|_| "{}".into());
            wiki_tool = Some(("wiki_search(auto recall)".to_owned(), payload));

            wiki_section.push_str("### Recalled LLM Wiki Pages\n");
            for (space, hit) in &hits {
                let heading =
                    if hit.heading.trim().is_empty() { String::new() } else { format!(" § {}", hit.heading.trim()) };
                wiki_section.push_str(&format!(
                    "- [[{}]]{} (space=`{}`, kind=`{}`): {}\n",
                    hit.title,
                    heading,
                    space,
                    hit.kind,
                    clip_recall_text(&hit.snippet, 360),
                ));
            }
        }
    }

    if memory_tool.is_none() && wiki_tool.is_none() {
        return None;
    }

    let mut prompt_block = String::from(
        "<thoughtworks_recalled_knowledge>\n\
         The following potentially relevant Shared Memory and LLM Wiki entries were automatically recalled for this turn. \
         Use them when relevant, verify against the current codebase, and call `memory_search` / `wiki_search` / `wiki_read` if you need more detail.\n",
    );
    if !mem_section.is_empty() {
        prompt_block.push('\n');
        prompt_block.push_str(&mem_section);
    }
    if !wiki_section.is_empty() {
        prompt_block.push('\n');
        prompt_block.push_str(&wiki_section);
    }
    prompt_block = clip_recall_text(&prompt_block, MAX_PROMPT_CHARS);
    prompt_block.push_str("\n</thoughtworks_recalled_knowledge>");

    Some(TurnKnowledgeRecall { memory_tool, wiki_tool, prompt_block })
}
