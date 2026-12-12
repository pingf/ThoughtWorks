//! Persistent task files, lazy conversation history, and legacy session migration.

use crate::conversation::{Conversation, SavedSubagent};
use crate::*;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskFile {
    pub(crate) task: AgentTask,
    pub(crate) session_id: Option<String>,
    pub(crate) entries: Vec<AgentEntry>,
    /// Settings the user chose, re-applied to every new or reloaded session.
    #[serde(default)]
    pub(crate) wanted: Vec<AgentConfigChoice>,
    /// Pending model option id in task files saved before pending settings were stored separately.
    #[serde(default, skip_serializing)]
    pub(crate) pending_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_switch: Option<PendingModel>,
    /// In the project's own checkout: files already changed when the task started.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) before: BTreeMap<String, worktree::Stamp>,
    /// The folder (in the task store) with copies of the `before` files, for rolling back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) saved: Option<String>,
    /// In the project's own checkout, where the user and other tasks change files too: the
    /// files that changed while one of this task's turns ran, the only ones its changes list.
    /// `None` for a worktree task, and a task saved before these were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) touched: Option<BTreeSet<String>>,
    /// The checkout as the last turn started, in task files saved before every turn's was kept.
    #[serde(default, skip_serializing)]
    pub(crate) turn: Option<worktree::TurnStart>,
    /// The checkout as each turn of the conversation started (by turn, `None` where it wasn't
    /// recorded), the copies in the store's `<id>.turn` folder.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) turns: Vec<Option<worktree::TurnStart>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) subagents: Vec<SavedSubagent>,
    /// Turns to drop from the session once it is loaded (a fork of an earlier point).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) pending_rollback: u32,
    /// The user named the task: its agent's own title updates no longer replace it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) title_renamed: bool,
    /// Title showing before the user named the task, so a blank rename can restore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) auto_title: Option<String>,
    /// [`NewAgentTask::ephemeral`]: the task file is never written, and new sessions ask the
    /// agent not to save their history.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) ephemeral: bool,
    /// Background/internal task (e.g. ThoughtReverie AgentProxy): hidden from task lists,
    /// frontend event streams, Multi-Agent views, and attention notifications.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) hidden: bool,
    /// Start the first session as a fork of a recorded native one (once).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_native_fork: Option<ForkStart>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) needs_handoff: bool,
    /// Repo-relative paths actually written/deleted on disk by `accept_changes`, mapped to their
    /// written digest and pre-accept backup blob under `{id}.applied/`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) applied_files: BTreeMap<String, worktree::AppliedFileRecord>,
    /// Pre-configured Judge target waiting for all parallel attempts in this batch to finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending_judge: Option<NewAgentBatchTarget>,
}

/// The history in a task file, the rest left unread.
#[derive(Deserialize)]
pub(crate) struct SavedBody {
    pub(crate) entries: Vec<Value>,
    #[serde(default)]
    pub(crate) subagents: Vec<SavedSubagent>,
    #[serde(default)]
    pub(crate) turn: Option<worktree::TurnStart>,
    #[serde(default)]
    pub(crate) turns: Vec<Option<worktree::TurnStart>>,
}

/// The history saved in the task file at `path`.
pub(crate) fn read_body(path: &Path) -> Result<History, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let body: SavedBody = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    drop(bytes);
    let entries = body
        .entries
        .into_iter()
        .map(|mut entry| {
            upgrade_entry(&mut entry);
            serde_json::from_value::<AgentEntry>(entry)
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(History::new(entries, body.subagents, body.turn, body.turns))
}

/// A session to start as a fork of the recorded one: its source, and the id the host
/// chooses for the fork (claude); codex assigns its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ForkStart {
    pub(crate) source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
    /// The source's turns the fork keeps; the agent drops the rest as it forks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) turns: Option<u32>,
}

/// A canonical lowercase UUID, the only session id shape either native agent writes.
pub(crate) fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingModel {
    /// Native Codex intent, including when this model cannot expose a Fast control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retained_service_tier: Option<AgentConfigChoice>,
    pub(crate) model: AgentConfigChoice,
    pub(crate) candidate: Option<AgentConfigValue>,
    pub(crate) options: Vec<AgentConfigOption>,
    pub(crate) choices: Vec<AgentConfigChoice>,
}

impl PendingModel {
    pub(crate) fn apply(&self, wanted: &mut Vec<AgentConfigChoice>, confirmed: &[AgentConfigOption]) {
        wanted.retain(|choice| {
            choice.id != self.model.id
                && !self.options.iter().any(|o| o.id == choice.id)
                && !confirmed.iter().any(|o| o.id == choice.id && config::is_per_model_option(o))
        });
        wanted.push(self.model.clone());
        wanted.extend(self.choices.iter().cloned());
        if let Some(choice) = &self.retained_service_tier
            && !wanted.iter().any(|c| c.id == choice.id)
        {
            wanted.push(choice.clone());
        }
    }
}

/// The changed files of a checkout, stamped.
pub(crate) type Snapshot = BTreeMap<String, worktree::Stamp>;

/// Holds `TaskState::busy` for the duration of an operation so concurrent prompts or rollbacks
/// wait until it finishes.
pub(crate) struct BusyGuard(pub(crate) Arc<Task>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.state.lock().busy = false;
    }
}

/// A task's conversation and the checkout as each of its turns started.
#[derive(Default)]
pub(crate) struct History {
    pub(crate) conversation: Conversation,
    /// See `TaskFile::turns`.
    pub(crate) turns: Vec<Option<Arc<worktree::TurnStart>>>,
    /// The task file's conversation couldn't be read: the task shows an empty one, and saving
    /// it is refused so the file keeps what it has.
    pub(crate) unreadable: bool,
}

impl History {
    pub(crate) fn new(
        entries: Vec<AgentEntry>,
        subagents: Vec<SavedSubagent>,
        turn: Option<worktree::TurnStart>,
        turns: Vec<Option<worktree::TurnStart>>,
    ) -> Self {
        let conversation = Conversation::restore(entries, subagents);
        let mut turns: Vec<_> = turns.into_iter().map(|t| t.map(Arc::new)).collect();
        // Saved with the last turn's only: the turns before it have none.
        if turns.is_empty()
            && let Some(last) = turn
        {
            turns.resize(turn_starts(&conversation.main.entries).len().saturating_sub(1), None);
            turns.push(Some(Arc::new(last)));
        }
        Self { conversation, turns, unreadable: false }
    }

    /// The history saved in the task file at `path`, settled: the agent that was running
    /// when it was saved did not survive the restart.
    pub(crate) fn read(path: &Path) -> Self {
        match read_body(path) {
            Ok(mut history) => {
                history.conversation.settle(now_ms());
                history
            }
            Err(e) => {
                tracing::warn!("reading the conversation of agent task {}: {e}", path.display());
                Self { unreadable: true, ..Self::default() }
            }
        }
    }

    /// Loads one task's conversation history lazily from DuckDB (`SessionsRepo`) on first use.
    pub(crate) fn read_from_db(sessions: &ide_store::sessions::SessionsRepo, task_id: &str) -> Self {
        let loaded = sessions.load_task(task_id).and_then(|row| match row {
            Some(row) => {
                let doc = upgrade(row.into_document()?);
                let body: SavedBody = serde_json::from_value(doc)?;
                let entries = body
                    .entries
                    .into_iter()
                    .map(|mut entry| {
                        upgrade_entry(&mut entry);
                        serde_json::from_value::<AgentEntry>(entry)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Some(History::new(entries, body.subagents, body.turn, body.turns)))
            }
            None => Ok(None),
        });
        match loaded {
            Ok(Some(mut history)) => {
                history.conversation.settle(now_ms());
                history
            }
            Ok(None) => Self::default(),
            Err(e) => {
                tracing::warn!("reading the conversation of agent task {task_id} from DuckDB: {e}");
                Self { unreadable: true, ..Self::default() }
            }
        }
    }
}

pub(crate) enum HistorySource {
    None,
    #[allow(dead_code)]
    File(PathBuf),
    Db {
        sessions: ide_store::sessions::SessionsRepo,
        task_id: String,
    },
}

/// A task's [`History`], read from DuckDB (or legacy file) the first time anything needs it:
/// most tasks of a project aren't opened between two starts, and their conversations are most
/// of what the task store holds.
pub(crate) struct StoredHistory {
    source: HistorySource,
    pub(crate) history: std::cell::OnceCell<History>,
}

impl StoredHistory {
    pub(crate) fn loaded(history: History) -> Self {
        Self { source: HistorySource::None, history: std::cell::OnceCell::from(history) }
    }

    pub(crate) fn lazy_db(sessions: ide_store::sessions::SessionsRepo, task_id: String) -> Self {
        Self { source: HistorySource::Db { sessions, task_id }, history: std::cell::OnceCell::new() }
    }

    /// Whether the history is currently materialized in memory.
    pub(crate) fn is_loaded(&self) -> bool {
        self.history.get().is_some()
    }

    /// Drops the in-memory conversation after persistence so archived/idle tasks keep 0 bytes
    /// of entries in RAM; the next read reloads transparently from DuckDB.
    pub(crate) fn evict(&mut self, sessions: ide_store::sessions::SessionsRepo, task_id: String) {
        self.source = HistorySource::Db { sessions, task_id };
        self.history = std::cell::OnceCell::new();
    }
}

impl std::ops::Deref for StoredHistory {
    type Target = History;

    fn deref(&self) -> &History {
        self.history.get_or_init(|| match &self.source {
            HistorySource::None => History::default(),
            HistorySource::File(path) => History::read(path),
            HistorySource::Db { sessions, task_id } => History::read_from_db(sessions, task_id),
        })
    }
}

impl std::ops::DerefMut for StoredHistory {
    fn deref_mut(&mut self) -> &mut History {
        let _ = &**self;
        self.history.get_mut().expect("the history was just read")
    }
}

pub(crate) struct TaskState {
    pub(crate) task: AgentTask,
    pub(crate) session_id: Option<String>,
    /// The conversation and its turns' checkouts, read from the task file on first use.
    pub(crate) history: StoredHistory,
    pub(crate) wanted: Vec<AgentConfigChoice>,
    pub(crate) pending_model: Option<PendingModel>,
    pub(crate) model_choice: u64,
    pub(crate) discovering_model: Option<u64>,
    pub(crate) before: Arc<BTreeMap<String, worktree::Stamp>>,
    pub(crate) saved: Option<String>,
    /// See `TaskFile::touched`.
    pub(crate) touched: Option<Arc<BTreeSet<String>>>,
    pub(crate) pending_rollback: u32,
    /// The user named the task; see `TaskFile::title_renamed`.
    pub(crate) title_renamed: bool,
    /// See `TaskFile::auto_title`.
    pub(crate) auto_title: Option<String>,
    /// [`NewAgentTask::ephemeral`].
    pub(crate) ephemeral: bool,
    /// Background/internal task hidden from user-facing task lists and events.
    pub(crate) hidden: bool,
    /// See `TaskFile::pending_native_fork`: cleared once a session is established.
    pub(crate) pending_native_fork: Option<ForkStart>,
    pub(crate) needs_handoff: bool,
    /// See `TaskFile::applied_files`.
    pub(crate) applied_files: BTreeMap<String, worktree::AppliedFileRecord>,
    /// See `TaskFile::pending_judge`.
    pub(crate) pending_judge: Option<NewAgentBatchTarget>,
    /// A turn is running or about to (prompts arriving now are queued).
    pub(crate) busy: bool,
    /// `busy` is an autonomous turn the agent started itself (a background task woke it),
    /// not one of our prompts: its own idle report ends it.
    pub(crate) autonomous: bool,
    /// Prompt handed to a spawned `run()` before `show_prompt` has appended it to `entries`,
    /// so a shutdown landing in between still preserves it.
    pub(crate) pending_prompt: Option<AgentPrompt>,
    /// Scheduled-turn provenance active during the current turn (checked on `open_session` too).
    pub(crate) active_scheduled_turn: Option<ScheduledTurnMeta>,
    /// Background tasks the agent reported as running (`run_in_background` commands and
    /// the like), as it sent them: unlike a turn they outlive it, so an idle release
    /// waits for the last one. A (re)started process runs nothing yet.
    pub(crate) background_tasks: Vec<Value>,
    /// Shell commands the user ran with `!` since the last prompt, as the text block that
    /// goes ahead of the next one.
    pub(crate) shell_context: Vec<String>,
}

impl TaskState {
    pub(crate) fn change_status(&mut self, status: AgentStatus, error: Option<String>) {
        self.task.retry = None;
        if matches!(status, AgentStatus::Starting | AgentStatus::Running | AgentStatus::Archived) {
            self.task.interrupted = None;
            self.task.unread = false;
        } else if matches!(status, AgentStatus::Failed | AgentStatus::Limited | AgentStatus::NeedsInput) {
            self.task.interrupted = None;
        }
        self.task.status = status;
        self.task.error = error;
        self.task.updated_ms = now_ms();
    }

    pub(crate) fn snapshot(&self) -> AgentTask {
        let mut task = self.task.clone();
        if let Some(pending) = &self.pending_model
            && let Some(model) = task.config.iter_mut().find(|o| o.id == pending.model.id)
        {
            model.current = Some(pending.model.value.clone());
            if let Some(candidate) = &pending.candidate
                && !model.values.iter().any(|v| v.value == candidate.value)
            {
                model.values.push(candidate.clone());
            }
            task.config.retain(|o| !config::is_per_model_option(o));
            task.config.extend(pending.options.iter().cloned().map(|mut option| {
                if let Some(choice) = pending
                    .choices
                    .iter()
                    .chain(pending.retained_service_tier.iter())
                    .find(|choice| choice.id == option.id)
                {
                    option.current = Some(choice.value.clone());
                }
                option
            }));
        }
        task
    }
}

pub(crate) struct DiscoveringModel<'a> {
    pub(crate) state: &'a Mutex<TaskState>,
    pub(crate) generation: u64,
}

impl Drop for DiscoveringModel<'_> {
    fn drop(&mut self) {
        let mut s = self.state.lock();
        if s.discovering_model == Some(self.generation) {
            s.discovering_model = None;
        }
    }
}

/// Commit each legacy source independently; malformed tasks remain available for repair.
pub(crate) fn import_task_files(shared: &Shared) {
    for file in std::fs::read_dir(&shared.paths.store_dir).into_iter().flatten().flatten() {
        let path = file.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let imported = (|| -> ide_store::StoreResult<()> {
            let bytes = std::fs::read(&path)?;
            // Validate/upgrade using the same TaskFile contract as restoration before retiring anything.
            let file: TaskFile = serde_json::from_value(upgrade(serde_json::from_slice(&bytes)?))?;
            let row = ide_store::sessions::AgentTaskRow::from_document(serde_json::to_value(file)?)?;
            shared.sessions.import(&path.to_string_lossy(), &bytes, &row)?;
            Ok(())
        })();
        match imported {
            Ok(()) if shared.sessions.is_persistent() => ide_store::legacy::retire(&path),
            Ok(()) => {}
            Err(e) => tracing::warn!("importing agent task {}: {e}", path.display()),
        }
    }
}

/// A task file from before a field existed, with that field's empty value.
pub(crate) fn upgrade(mut file: Value) -> Value {
    if let Some(task) = file.get_mut("task").and_then(Value::as_object_mut) {
        for (key, empty) in [
            ("config", json!([])),
            ("commands", json!([])),
            ("usage", Value::Null),
            ("queue", json!([])),
            ("mcpOverrides", json!({})),
        ] {
            task.entry(key).or_insert(empty);
        }
    }
    for entry in file.get_mut("entries").and_then(Value::as_array_mut).into_iter().flatten() {
        upgrade_entry(entry);
    }
    file
}

/// Fills in what an entry saved by an earlier version leaves out.
pub(crate) fn upgrade_entry(entry: &mut Value) {
    if entry.get("type").and_then(Value::as_str) == Some("user")
        && let Some(e) = entry.as_object_mut()
    {
        e.entry("attachments").or_insert(json!([]));
    }
}
