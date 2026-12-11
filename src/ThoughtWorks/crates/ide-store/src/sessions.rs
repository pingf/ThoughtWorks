//! Agent conversations (plans/4.md §3.4). Metadata and ordered main/subagent entries
//! commit together; legacy source fingerprints commit in the same transaction.

use crate::{Store, StoreError, StoreResult};
use duckdb::{Connection, params};
use serde_json::Value;

pub const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        "
CREATE TABLE agent_task (
    project_key VARCHAR NOT NULL, id VARCHAR NOT NULL, updated_ms DOUBLE NOT NULL,
    metadata JSON NOT NULL, PRIMARY KEY(project_key, id)
);
CREATE TABLE agent_entry (
    project_key VARCHAR NOT NULL, task_id VARCHAR NOT NULL, session_ord UINTEGER NOT NULL,
    seq UBIGINT NOT NULL, kind VARCHAR NOT NULL, role VARCHAR, text VARCHAR,
    payload JSON NOT NULL, recorded_at DOUBLE,
    PRIMARY KEY(project_key, task_id, session_ord, seq)
);
CREATE TABLE agent_session_import (
    source VARCHAR NOT NULL, hash VARCHAR NOT NULL, PRIMARY KEY(source, hash)
);
",
    ),
    (
        2,
        "
CREATE TABLE agent_task_snapshot (
    project_key VARCHAR NOT NULL,
    task_id VARCHAR NOT NULL,
    before_hash VARCHAR NOT NULL DEFAULT '',
    before_json JSON,
    turns_hash VARCHAR NOT NULL DEFAULT '',
    turns_json JSON,
    PRIMARY KEY(project_key, task_id)
);
",
    ),
    (
        3,
        "
CREATE TABLE agent_snapshot_ref (
    project_key VARCHAR NOT NULL,
    task_id VARCHAR NOT NULL,
    kind VARCHAR NOT NULL,
    entry_key VARCHAR NOT NULL,
    blob_hash VARCHAR NOT NULL,
    size UBIGINT NOT NULL DEFAULT 0,
    updated_ms DOUBLE NOT NULL,
    PRIMARY KEY(project_key, task_id, kind, entry_key)
);
CREATE INDEX idx_agent_snapshot_ref_blob ON agent_snapshot_ref (project_key, blob_hash);
",
    ),
];

/// How a large static task snapshot (`before` file stamps or `turns` checkpoints) should be
/// updated when persisting an [`AgentTaskRow`].
#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotField {
    /// Leave the stored snapshot in `agent_task_snapshot` untouched (streaming save fast path).
    Unchanged,
    /// Replace the stored snapshot (`None` clears it).
    Set(Option<Value>),
}

/// `session_ord = 0` is the main conversation; other values index the metadata's
/// ordered subagent list, preserving empty sessions and their parent relationships.
#[derive(Debug, PartialEq)]
pub struct AgentEntryRow {
    pub session_ord: u32,
    pub seq: u64,
    pub kind: String,
    pub role: Option<String>,
    pub text: Option<String>,
    pub payload: Value,
    pub at: Option<f64>,
}

#[derive(Debug, PartialEq)]
pub struct AgentTaskRow {
    pub id: String,
    pub updated_ms: f64,
    pub metadata: Value,
    pub entries: Vec<AgentEntryRow>,
    pub before: SnapshotField,
    pub turns: SnapshotField,
}

/// Metadata-only snapshot of a task (no `agent_entry` rows loaded), used for lazy startup.
#[derive(Debug, PartialEq)]
pub struct AgentTaskMetaRow {
    pub id: String,
    pub updated_ms: f64,
    pub metadata: Value,
    pub has_entries: bool,
}

/// Cross-project snapshot of a recent unarchived task with its main-session entries,
/// used by background knowledge consolidation (`ThoughtReverie`).
#[derive(Debug, PartialEq)]
pub struct CrossProjectTaskRow {
    pub project_key: String,
    pub id: String,
    pub updated_ms: f64,
    pub metadata: Value,
    pub entries: Vec<AgentEntryRow>,
}

/// Safety ceiling on a single dialogue message transferred out of DuckDB during Reverie scanning
/// (256K chars). Normal messages—including long engineering analyses and pasted JSON—pass intact
/// to Reverie's structured summarization pipeline; only pathological multi-megabyte pastes hit
/// this OOM circuit breaker.
const REVERIE_ENTRY_TEXT_HARD_CAP_CHARS: usize = 256_000;

/// Lists recent non-archived agent tasks across all projects (or one `project_key`),
/// newest first, loading main-session dialogue entries (`session_ord = 0`, `kind IN ('user', 'agent')`)
/// for each matched task.
///
/// Extracts only `metadata.task` and entry `text` (falling back to a targeted `$.text` point lookup
/// only when `text IS NULL`) and sorts in Rust so DuckDB never scans or buffers massive `payload`
/// JSON blobs (tool outputs, diffs, base64 images) or legacy `before`/`turns` snapshots inside an
/// `ORDER BY` operator.
pub fn list_recent_unarchived_tasks(
    store: &Store,
    project_key: Option<&str>,
    since_ms: f64,
    max_tasks: usize,
) -> StoreResult<Vec<CrossProjectTaskRow>> {
    if max_tasks == 0 {
        return Ok(Vec::new());
    }
    store.read(|connection| {
        let mut raw_tasks: Vec<(String, String, f64, Option<String>)> = Vec::new();
        match project_key {
            Some(pk) => {
                let mut stmt = connection.prepare(
                    "SELECT project_key, id, updated_ms, CAST(json_extract(metadata, '$.task') AS VARCHAR) \
                     FROM agent_task WHERE project_key = ?1 AND updated_ms >= ?2",
                )?;
                let rows = stmt.query_map(params![pk, since_ms], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?;
                for row in rows {
                    raw_tasks.push(row?);
                }
            }
            None => {
                let mut stmt = connection.prepare(
                    "SELECT project_key, id, updated_ms, CAST(json_extract(metadata, '$.task') AS VARCHAR) \
                     FROM agent_task WHERE updated_ms >= ?1",
                )?;
                let rows = stmt.query_map(params![since_ms], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?;
                for row in rows {
                    raw_tasks.push(row?);
                }
            }
        }

        raw_tasks.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.1.cmp(&b.1)));

        let mut selected: Vec<(String, String, f64, Value)> = Vec::new();
        for (pk, id, updated_ms, task_raw) in raw_tasks {
            if selected.len() >= max_tasks {
                break;
            }
            let Some(task_json) = task_raw else {
                continue;
            };
            let Ok(task_val) = serde_json::from_str::<Value>(&task_json) else {
                continue;
            };
            let status = task_val.get("status").and_then(Value::as_str).unwrap_or("");
            if status.eq_ignore_ascii_case("archived") {
                continue;
            }
            let mut root = serde_json::Map::with_capacity(1);
            root.insert("task".to_owned(), task_val);
            selected.push((pk, id, updated_ms, Value::Object(root)));
        }

        if selected.is_empty() {
            return Ok(Vec::new());
        }

        let hard_cap = REVERIE_ENTRY_TEXT_HARD_CAP_CHARS;

        // Only read `user`/`agent` dialogue rows without touching the `payload` column or sorting
        // inside DuckDB. Keep normal messages intact for Reverie's summarization pipeline, guarding
        // only against pathological multi-megabyte single-cell blobs.
        let entry_sql = format!(
            "SELECT session_ord, seq, kind, role, \
             CASE WHEN text IS NOT NULL AND length(text) > {hard_cap} THEN left(text, {hard_cap}) ELSE text END, \
             recorded_at \
             FROM agent_entry \
             WHERE project_key = ?1 AND task_id = ?2 AND session_ord = 0 AND kind IN ('user', 'agent')"
        );
        let fallback_sql = format!(
            "WITH extracted AS ( \
               SELECT json_extract_string(payload, '$.text') AS t \
               FROM agent_entry \
               WHERE project_key = ?1 AND task_id = ?2 AND session_ord = 0 AND seq = ?3 \
             ) \
             SELECT CASE WHEN t IS NOT NULL AND length(t) > {hard_cap} THEN left(t, {hard_cap}) ELSE t END FROM extracted"
        );
        let mut entry_stmt = connection.prepare(&entry_sql)?;
        let mut fallback_text_stmt = connection.prepare(&fallback_sql)?;

        let mut out = Vec::with_capacity(selected.len());
        for (pk, id, updated_ms, metadata) in selected {
            let found = entry_stmt.query_map(params![&pk, &id], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    row.get::<_, u64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<f64>>(5)?,
                ))
            })?;
            let mut entries = Vec::new();
            for entry in found {
                let (session_ord, seq, kind, role, mut text, at) = entry?;
                if text.is_none() {
                    text = fallback_text_stmt
                        .query_row(params![&pk, &id, seq], |row| row.get::<_, Option<String>>(0))
                        .ok()
                        .flatten();
                }
                entries.push(AgentEntryRow { session_ord, seq, kind, role, text, payload: Value::Null, at });
            }
            entries.sort_by_key(|e| e.seq);
            out.push(CrossProjectTaskRow { project_key: pk, id, updated_ms, metadata, entries });
        }
        Ok(out)
    })
}

impl AgentTaskRow {
    /// Splits the existing TaskFile wire format without losing optional fields, moving large
    /// static snapshots (`before`, `turns`) into separate `SnapshotField`s so `agent_task.metadata`
    /// stays small on streaming writes.
    pub fn from_document(mut document: Value) -> StoreResult<Self> {
        let id = document["task"]["id"]
            .as_str()
            .ok_or_else(|| StoreError::Invalid("agent task has no id".into()))?
            .to_owned();
        let updated_ms = document["task"]["updatedMs"]
            .as_f64()
            .ok_or_else(|| StoreError::Invalid("agent task has no timestamp".into()))?;
        let mut entries = Vec::new();
        extract_entries(&mut document, 0, &mut entries)?;
        if let Some(subagents) = document.get_mut("subagents").and_then(Value::as_array_mut) {
            for (index, subagent) in subagents.iter_mut().enumerate() {
                let ordinal =
                    u32::try_from(index + 1).map_err(|_| StoreError::Invalid("too many subagent sessions".into()))?;
                extract_entries(subagent, ordinal, &mut entries)?;
            }
        }
        let before = SnapshotField::Set(take_non_empty_snapshot(&mut document, "before"));
        let turns = SnapshotField::Set(take_non_empty_snapshot(&mut document, "turns"));
        Ok(Self { id, updated_ms, metadata: document, entries, before, turns })
    }

    /// Marks the `before` snapshot as unchanged so `save()` skips touching `agent_task_snapshot`.
    pub fn with_unchanged_before(mut self) -> Self {
        self.before = SnapshotField::Unchanged;
        self
    }

    /// Marks the `turns` snapshot as unchanged so `save()` skips touching `agent_task_snapshot`.
    pub fn with_unchanged_turns(mut self) -> Self {
        self.turns = SnapshotField::Unchanged;
        self
    }

    pub fn into_document(mut self) -> StoreResult<Value> {
        if let Some(obj) = self.metadata.as_object_mut() {
            if let SnapshotField::Set(Some(before)) = self.before {
                obj.insert("before".to_owned(), before);
            }
            if let SnapshotField::Set(Some(turns)) = self.turns {
                obj.insert("turns".to_owned(), turns);
            }
        }
        for entry in self.entries {
            let session = if entry.session_ord == 0 {
                &mut self.metadata
            } else {
                self.metadata
                    .get_mut("subagents")
                    .and_then(Value::as_array_mut)
                    .and_then(|sessions| sessions.get_mut(entry.session_ord as usize - 1))
                    .ok_or_else(|| StoreError::Invalid("agent entry has no session".into()))?
            };
            let entries = session
                .get_mut("entries")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| StoreError::Invalid("agent session has no entries".into()))?;
            if entry.seq != entries.len() as u64 {
                return Err(StoreError::Invalid("agent entry sequence has a gap".into()));
            }
            entries.push(entry.payload);
        }
        Ok(self.metadata)
    }
}

fn take_non_empty_snapshot(document: &mut Value, key: &str) -> Option<Value> {
    let val = document.as_object_mut()?.remove(key)?;
    match &val {
        Value::Null => None,
        Value::Object(map) if map.is_empty() => None,
        Value::Array(arr) if arr.is_empty() => None,
        _ => Some(val),
    }
}

fn extract_entries(session: &mut Value, session_ord: u32, out: &mut Vec<AgentEntryRow>) -> StoreResult<()> {
    let entries = session
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| StoreError::Invalid("agent session has no entries".into()))?;
    for (seq, payload) in std::mem::take(entries).into_iter().enumerate() {
        let kind =
            payload["type"].as_str().ok_or_else(|| StoreError::Invalid("agent entry has no type".into()))?.to_owned();
        let role = match kind.as_str() {
            "user" => Some("user"),
            "agent" | "thought" => Some("assistant"),
            "tool" => Some("tool"),
            _ => None,
        }
        .map(str::to_owned);
        let text = payload.get("text").or_else(|| payload.get("output")).and_then(Value::as_str).map(str::to_owned);
        let at = payload.get("sentMs").or_else(|| payload.get("startedMs")).and_then(Value::as_f64);
        out.push(AgentEntryRow { session_ord, seq: seq as u64, kind, role, text, at, payload });
    }
    Ok(())
}

#[derive(Clone)]
pub struct SessionsRepo {
    store: Store,
    project_key: String,
}

impl SessionsRepo {
    pub fn new(store: Store, project_key: String) -> Self {
        Self { store, project_key }
    }

    pub fn is_persistent(&self) -> bool {
        self.store.is_persistent()
    }

    pub fn save(&self, task: &AgentTaskRow) -> StoreResult<()> {
        self.store.transaction(|connection| save(connection, &self.project_key, task))?;
        self.store.checkpoint_if_wal_exceeds(4 * 1024 * 1024);
        Ok(())
    }

    /// Replaces the CAS blob reference rows for `(task_id, kind)` (`"before"` or `"turn"`).
    /// Each tuple in `refs` is `(entry_key, blob_hash, blob_size_bytes)`.
    pub fn replace_snapshot_refs(
        &self,
        task_id: &str,
        kind: &str,
        refs: &[(String, String, u64)],
        updated_ms: f64,
    ) -> StoreResult<()> {
        self.store.transaction(|connection| {
            connection.execute(
                "DELETE FROM agent_snapshot_ref WHERE project_key = ? AND task_id = ? AND kind = ?",
                params![self.project_key, task_id, kind],
            )?;
            if !refs.is_empty() {
                let mut stmt = connection.prepare(
                    "INSERT INTO agent_snapshot_ref \
                     (project_key, task_id, kind, entry_key, blob_hash, size, updated_ms) \
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                )?;
                for (entry_key, blob_hash, size) in refs {
                    stmt.execute(params![self.project_key, task_id, kind, entry_key, blob_hash, *size, updated_ms])?;
                }
            }
            Ok(())
        })
    }

    /// Clears all persisted snapshot metadata (`agent_task_snapshot` and `agent_snapshot_ref`)
    /// for `task_id` (e.g. when archiving a task so large JSON blobs and CAS refs are reclaimed).
    pub fn clear_task_snapshots(&self, task_id: &str) -> StoreResult<usize> {
        self.store.transaction(|connection| {
            let s = connection.execute(
                "DELETE FROM agent_task_snapshot WHERE project_key = ? AND task_id = ?",
                params![self.project_key, task_id],
            )?;
            let r = connection.execute(
                "DELETE FROM agent_snapshot_ref WHERE project_key = ? AND task_id = ?",
                params![self.project_key, task_id],
            )?;
            Ok(s + r)
        })
    }

    /// Returns all distinct CAS `blob_hash` values currently referenced by this project in DuckDB.
    pub fn referenced_blob_hashes(&self) -> StoreResult<std::collections::HashSet<String>> {
        self.store.read(|connection| {
            let mut stmt = connection.prepare(
                "SELECT DISTINCT blob_hash FROM agent_snapshot_ref WHERE project_key = ?",
            )?;
            let rows = stmt.query_map([&self.project_key], |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Deletes stale `agent_task_snapshot` and `agent_snapshot_ref` rows across all projects whose
    /// owning task was archived or no longer exists in `agent_task`.
    pub fn prune_stale_snapshots(store: &Store) -> StoreResult<usize> {
        store.transaction(|connection| {
            let s = connection.execute(
                "DELETE FROM agent_task_snapshot \
                 WHERE NOT EXISTS ( \
                     SELECT 1 FROM agent_task t \
                     WHERE t.project_key = agent_task_snapshot.project_key \
                       AND t.id = agent_task_snapshot.task_id \
                       AND lower(coalesce(json_extract_string(t.metadata, '$.task.status'), '')) != 'archived' \
                 )",
                [],
            )?;
            let r = connection.execute(
                "DELETE FROM agent_snapshot_ref \
                 WHERE NOT EXISTS ( \
                     SELECT 1 FROM agent_task t \
                     WHERE t.project_key = agent_snapshot_ref.project_key \
                       AND t.id = agent_snapshot_ref.task_id \
                       AND lower(coalesce(json_extract_string(t.metadata, '$.task.status'), '')) != 'archived' \
                 )",
                [],
            )?;
            Ok(s + r)
        })
    }

    /// Updates only the task's metadata row in `agent_task`, leaving `agent_entry` and
    /// `agent_task_snapshot` (plus existing `subagents`/`turns` structural metadata) untouched.
    /// Used when persisting metadata edits (rename, archive, unarchive) on a lazily unloaded task
    /// without reading entries or snapshots into RAM.
    pub fn save_metadata(&self, id: &str, updated_ms: f64, metadata: &Value) -> StoreResult<()> {
        self.store.transaction(|connection| {
            let mut merged = metadata.clone();
            let has_snapshot_row: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_task_snapshot WHERE project_key = ? AND task_id = ?)",
                params![self.project_key, id],
                |row| row.get(0),
            )?;
            let existing: Option<String> = {
                let mut stmt = connection.prepare(
                    "SELECT CAST(metadata AS VARCHAR) FROM agent_task WHERE project_key = ? AND id = ?",
                )?;
                let mut rows = stmt.query(params![self.project_key, id])?;
                match rows.next()? {
                    Some(row) => Some(row.get(0)?),
                    None => None,
                }
            };
            if let Some(prev_str) = existing
                && let Ok(prev_val) = serde_json::from_str::<Value>(&prev_str)
                && let (Some(dst), Some(src)) = (merged.as_object_mut(), prev_val.as_object())
            {
                for preserve_key in ["subagents", "turns", "turn"] {
                    if let Some(v) = src.get(preserve_key) {
                        dst.insert(preserve_key.to_owned(), v.clone());
                    }
                }
                if !has_snapshot_row
                    && !dst.contains_key("before")
                    && let Some(v) = src.get("before")
                {
                    dst.insert("before".to_owned(), v.clone());
                }
            }
            if let Some(dst) = merged.as_object_mut() {
                // Entries live in `agent_entry`; keeping `metadata.entries` empty prevents duplicates on load.
                if dst.contains_key("entries") {
                    dst.insert("entries".to_owned(), Value::Array(Vec::new()));
                }
                if has_snapshot_row {
                    dst.remove("before");
                    dst.remove("turns");
                }
            }
            let json = serde_json::to_string(&merged)?;
            connection.execute(
                "INSERT OR REPLACE INTO agent_task VALUES (?, ?, ?, ?::JSON)",
                params![self.project_key, id, updated_ms, json],
            )?;
            Ok(())
        })
    }

    /// Lists task metadata rows without reading any `agent_entry` rows into memory.
    ///
    /// Runs the `agent_entry` existence projection and `agent_task_snapshot` `before` lookup
    /// separately from `agent_task` and sorts in Rust so DuckDB never buffers large JSON payloads
    /// inside an `ORDER BY` or correlated semi-join operator.
    pub fn list_metadata(&self) -> StoreResult<Vec<AgentTaskMetaRow>> {
        self.store.read(|connection| {
            let tx = connection.unchecked_transaction()?;
            let has_main_entries: std::collections::HashSet<String> = {
                let mut stmt = tx.prepare(
                    "SELECT DISTINCT task_id FROM agent_entry WHERE project_key = ? AND session_ord = 0",
                )?;
                let rows = stmt.query_map([&self.project_key], |row| row.get::<_, String>(0))?;
                rows.collect::<Result<_, _>>()?
            };
            let mut before_snapshots: std::collections::HashMap<String, String> = {
                let mut stmt = tx.prepare(
                    "SELECT task_id, CAST(before_json AS VARCHAR) FROM agent_task_snapshot \
                     WHERE project_key = ? AND before_json IS NOT NULL",
                )?;
                let rows = stmt.query_map([&self.project_key], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                rows.collect::<Result<_, _>>()?
            };
            let mut tasks = {
                let mut statement = tx.prepare(
                    "SELECT id, updated_ms, CAST(metadata AS VARCHAR) FROM agent_task WHERE project_key = ?",
                )?;
                let rows = statement.query_map([&self.project_key], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?, row.get::<_, String>(2)?))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    let (id, updated_ms, metadata_raw) = row?;
                    let has_entries = has_main_entries.contains(&id);
                    let mut metadata: Value = serde_json::from_str(&metadata_raw)?;
                    if let Some(before_raw) = before_snapshots.remove(&id)
                        && let Some(obj) = metadata.as_object_mut()
                        && !obj.contains_key("before")
                    {
                        obj.insert("before".to_owned(), serde_json::from_str(&before_raw)?);
                    }
                    out.push(AgentTaskMetaRow { id, updated_ms, metadata, has_entries });
                }
                out
            };
            tx.commit()?;
            tasks.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
            Ok(tasks)
        })
    }

    /// Loads one task's metadata, split snapshots, and ordered conversation entries on demand.
    pub fn load_task(&self, id: &str) -> StoreResult<Option<AgentTaskRow>> {
        self.store.read(|connection| {
            let tx = connection.unchecked_transaction()?;
            let mut meta_stmt = tx.prepare(
                "SELECT updated_ms, CAST(metadata AS VARCHAR) FROM agent_task WHERE project_key = ? AND id = ?",
            )?;
            let mut meta_rows = meta_stmt.query(params![self.project_key, id])?;
            let Some(meta_row) = meta_rows.next()? else {
                drop(meta_rows);
                drop(meta_stmt);
                tx.commit()?;
                return Ok(None);
            };
            let updated_ms: f64 = meta_row.get(0)?;
            let metadata_str: String = meta_row.get(1)?;
            drop(meta_rows);
            drop(meta_stmt);

            let (snap_before, snap_turns) = load_snapshot_for(&tx, &self.project_key, id)?;

            // Omit SQL `ORDER BY` so DuckDB streams `payload` JSON chunks without buffering the
            // entire conversation inside a sort operator; sort the collected timeline in Rust.
            let mut entry_stmt = tx.prepare(
                "SELECT session_ord, seq, kind, role, text, CAST(payload AS VARCHAR), recorded_at \
                 FROM agent_entry WHERE project_key = ? AND task_id = ?",
            )?;
            let found = entry_stmt.query_map(params![self.project_key, id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, String>(5)?,
                    row.get(6)?,
                ))
            })?;
            let mut timeline = Vec::new();
            for entry in found {
                let (session_ord, seq, kind, role, text, payload, at) = entry?;
                timeline.push(AgentEntryRow {
                    session_ord,
                    seq,
                    kind,
                    role,
                    text,
                    payload: serde_json::from_str(&payload)?,
                    at,
                });
            }
            timeline.sort_by_key(|e| (e.session_ord, e.seq));
            drop(entry_stmt);
            tx.commit()?;

            let mut metadata: Value = serde_json::from_str(&metadata_str)?;
            let legacy_before = take_non_empty_snapshot(&mut metadata, "before");
            let legacy_turns = take_non_empty_snapshot(&mut metadata, "turns");
            Ok(Some(AgentTaskRow {
                id: id.to_owned(),
                updated_ms,
                metadata,
                entries: timeline,
                before: SnapshotField::Set(snap_before.or(legacy_before)),
                turns: SnapshotField::Set(snap_turns.or(legacy_turns)),
            }))
        })
    }

    /// A fingerprint is per source, so one migrated task never hides another file.
    /// A replay after commit (before file retirement) does not overwrite newer edits.
    pub fn import(&self, source: &str, bytes: &[u8], task: &AgentTaskRow) -> StoreResult<bool> {
        let hash = blake3::hash(bytes).to_hex().to_string();
        self.store.transaction(|connection| {
            let seen: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_session_import WHERE source = ? AND hash = ?)",
                params![source, hash],
                |row| row.get(0),
            )?;
            if seen {
                return Ok(false);
            }
            save(connection, &self.project_key, task)?;
            connection.execute("INSERT INTO agent_session_import VALUES (?, ?)", params![source, hash])?;
            Ok(true)
        })
    }

    pub fn list(&self) -> StoreResult<Vec<AgentTaskRow>> {
        self.store.read(|connection| {
            let tx = connection.unchecked_transaction()?;
            let mut snapshots: std::collections::HashMap<String, (Option<Value>, Option<Value>)> = {
                let mut stmt = tx.prepare(
                    "SELECT task_id, CAST(before_json AS VARCHAR), CAST(turns_json AS VARCHAR) \
                     FROM agent_task_snapshot WHERE project_key = ?",
                )?;
                let rows = stmt.query_map([&self.project_key], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?;
                let mut map = std::collections::HashMap::new();
                for row in rows {
                    let (task_id, before_raw, turns_raw) = row?;
                    let before = before_raw.map(|s| serde_json::from_str(&s)).transpose()?;
                    let turns = turns_raw.map(|s| serde_json::from_str(&s)).transpose()?;
                    map.insert(task_id, (before, turns));
                }
                map
            };
            let mut statement = tx.prepare(
                "SELECT id, updated_ms, CAST(metadata AS VARCHAR) FROM agent_task WHERE project_key = ?",
            )?;
            let rows = statement.query_map([&self.project_key], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?, row.get::<_, String>(2)?))
            })?;
            let mut tasks = Vec::new();
            let mut entries = tx.prepare(
                "SELECT session_ord, seq, kind, role, text, CAST(payload AS VARCHAR), recorded_at FROM agent_entry \
                 WHERE project_key = ? AND task_id = ?",
            )?;
            for row in rows {
                let (id, updated_ms, metadata_raw) = row?;
                let found = entries.query_map(params![self.project_key, id], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get::<_, String>(5)?,
                        row.get(6)?,
                    ))
                })?;
                let mut timeline = Vec::new();
                for entry in found {
                    let (session_ord, seq, kind, role, text, payload, at) = entry?;
                    timeline.push(AgentEntryRow {
                        session_ord,
                        seq,
                        kind,
                        role,
                        text,
                        payload: serde_json::from_str(&payload)?,
                        at,
                    });
                }
                timeline.sort_by_key(|e| (e.session_ord, e.seq));
                let mut metadata: Value = serde_json::from_str(&metadata_raw)?;
                let legacy_before = take_non_empty_snapshot(&mut metadata, "before");
                let legacy_turns = take_non_empty_snapshot(&mut metadata, "turns");
                let (snap_before, snap_turns) = snapshots.remove(&id).unwrap_or((None, None));
                tasks.push(AgentTaskRow {
                    id,
                    updated_ms,
                    metadata,
                    entries: timeline,
                    before: SnapshotField::Set(snap_before.or(legacy_before)),
                    turns: SnapshotField::Set(snap_turns.or(legacy_turns)),
                });
            }
            drop(entries);
            drop(statement);
            tx.commit()?;
            tasks.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
            Ok(tasks)
        })
    }

    pub fn delete(&self, id: &str) -> StoreResult<()> {
        self.store.transaction(|connection| {
            connection.execute(
                "DELETE FROM agent_entry WHERE project_key = ? AND task_id = ?",
                params![self.project_key, id],
            )?;
            connection.execute(
                "DELETE FROM agent_task_snapshot WHERE project_key = ? AND task_id = ?",
                params![self.project_key, id],
            )?;
            connection.execute(
                "DELETE FROM agent_snapshot_ref WHERE project_key = ? AND task_id = ?",
                params![self.project_key, id],
            )?;
            connection
                .execute("DELETE FROM agent_task WHERE project_key = ? AND id = ?", params![self.project_key, id])?;
            Ok(())
        })
    }

    /// Deletes all persisted sessions (tasks, entries, and snapshots) belonging to `provider`,
    /// scoped to `project_key` when provided or across all projects when `None`.
    pub fn delete_by_provider(store: &Store, provider: &str, project_key: Option<&str>) -> StoreResult<usize> {
        let provider = provider.trim();
        if provider.is_empty() {
            return Ok(0);
        }
        let removed = store.transaction(|connection| {
            let targets: Vec<(String, String)> = match project_key {
                Some(pk) => {
                    let mut stmt = connection.prepare(
                        "SELECT project_key, id FROM agent_task \
                         WHERE project_key = ?1 AND lower(json_extract_string(metadata, '$.task.provider')) = lower(?2)",
                    )?;
                    stmt.query_map(params![pk, provider], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                }
                None => {
                    let mut stmt = connection.prepare(
                        "SELECT project_key, id FROM agent_task \
                         WHERE lower(json_extract_string(metadata, '$.task.provider')) = lower(?1)",
                    )?;
                    stmt.query_map([provider], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                }
            };
            if targets.is_empty() {
                return Ok(0);
            }
            for (pk, id) in &targets {
                connection.execute("DELETE FROM agent_entry WHERE project_key = ? AND task_id = ?", params![pk, id])?;
                connection
                    .execute("DELETE FROM agent_task_snapshot WHERE project_key = ? AND task_id = ?", params![pk, id])?;
                connection
                    .execute("DELETE FROM agent_snapshot_ref WHERE project_key = ? AND task_id = ?", params![pk, id])?;
                connection.execute("DELETE FROM agent_task WHERE project_key = ? AND id = ?", params![pk, id])?;
            }
            Ok(targets.len())
        })?;
        if removed > 0 && store.is_persistent() {
            let _ = store.with(|c| Ok(c.execute_batch("CHECKPOINT")?));
            crate::engine::reclaim_os_memory();
        }
        Ok(removed)
    }
}

fn load_snapshot_for(connection: &Connection, project: &str, id: &str) -> StoreResult<(Option<Value>, Option<Value>)> {
    let mut stmt = connection.prepare(
        "SELECT CAST(before_json AS VARCHAR), CAST(turns_json AS VARCHAR) \
         FROM agent_task_snapshot WHERE project_key = ? AND task_id = ?",
    )?;
    let mut rows = stmt.query(params![project, id])?;
    let Some(row) = rows.next()? else {
        return Ok((None, None));
    };
    let before_raw: Option<String> = row.get(0)?;
    let turns_raw: Option<String> = row.get(1)?;
    let before = before_raw.map(|s| serde_json::from_str(&s)).transpose()?;
    let turns = turns_raw.map(|s| serde_json::from_str(&s)).transpose()?;
    Ok((before, turns))
}

fn hash_snapshot(value: &Option<Value>) -> StoreResult<(Option<String>, String)> {
    match value {
        Some(v) => {
            let serialized = serde_json::to_string(v)?;
            let hash = blake3::hash(serialized.as_bytes()).to_hex().to_string();
            Ok((Some(serialized), hash))
        }
        None => Ok((None, String::new())),
    }
}

fn save_snapshots(connection: &Connection, project: &str, task: &AgentTaskRow) -> StoreResult<()> {
    if matches!(task.before, SnapshotField::Unchanged) && matches!(task.turns, SnapshotField::Unchanged) {
        return Ok(());
    }
    let existing: Option<(String, String)> = {
        let mut stmt = connection.prepare(
            "SELECT before_hash, turns_hash FROM agent_task_snapshot WHERE project_key = ? AND task_id = ?",
        )?;
        let mut rows = stmt.query(params![project, task.id])?;
        match rows.next()? {
            Some(row) => Some((row.get(0)?, row.get(1)?)),
            None => None,
        }
    };
    let before_update = match &task.before {
        SnapshotField::Unchanged => None,
        SnapshotField::Set(v) => Some(hash_snapshot(v)?),
    };
    let turns_update = match &task.turns {
        SnapshotField::Unchanged => None,
        SnapshotField::Set(v) => Some(hash_snapshot(v)?),
    };
    match existing {
        Some((prev_before_hash, prev_turns_hash)) => {
            let before_changed = before_update.as_ref().is_some_and(|(_, h)| h != &prev_before_hash);
            let turns_changed = turns_update.as_ref().is_some_and(|(_, h)| h != &prev_turns_hash);
            match (before_changed, turns_changed) {
                (false, false) => {}
                (true, true) => {
                    let (b_json, b_hash) = before_update.unwrap();
                    let (t_json, t_hash) = turns_update.unwrap();
                    connection.execute(
                        "UPDATE agent_task_snapshot SET before_hash = ?, before_json = ?::JSON, \
                         turns_hash = ?, turns_json = ?::JSON WHERE project_key = ? AND task_id = ?",
                        params![b_hash, b_json, t_hash, t_json, project, task.id],
                    )?;
                }
                (true, false) => {
                    let (b_json, b_hash) = before_update.unwrap();
                    connection.execute(
                        "UPDATE agent_task_snapshot SET before_hash = ?, before_json = ?::JSON \
                         WHERE project_key = ? AND task_id = ?",
                        params![b_hash, b_json, project, task.id],
                    )?;
                }
                (false, true) => {
                    let (t_json, t_hash) = turns_update.unwrap();
                    connection.execute(
                        "UPDATE agent_task_snapshot SET turns_hash = ?, turns_json = ?::JSON \
                         WHERE project_key = ? AND task_id = ?",
                        params![t_hash, t_json, project, task.id],
                    )?;
                }
            }
        }
        None => {
            let (b_json, b_hash) = before_update.unwrap_or((None, String::new()));
            let (t_json, t_hash) = turns_update.unwrap_or((None, String::new()));
            if b_json.is_some() || t_json.is_some() {
                connection.execute(
                    "INSERT INTO agent_task_snapshot \
                     (project_key, task_id, before_hash, before_json, turns_hash, turns_json) \
                     VALUES (?, ?, ?, ?::JSON, ?, ?::JSON)",
                    params![project, task.id, b_hash, b_json, t_hash, t_json],
                )?;
            }
        }
    }
    Ok(())
}

fn save(connection: &Connection, project: &str, task: &AgentTaskRow) -> StoreResult<()> {
    connection.execute(
        "INSERT OR REPLACE INTO agent_task VALUES (?, ?, ?, ?::JSON)",
        params![project, task.id, task.updated_ms, serde_json::to_string(&task.metadata)?],
    )?;
    save_snapshots(connection, project, task)?;

    // Diff against existing rows so streaming persistence only touches new or modified entries,
    // avoiding DuckDB row-group / ART-index bloat from rewriting full timelines every few seconds.
    let mut existing: std::collections::HashMap<(u32, u64), String> = {
        let mut stmt = connection.prepare(
            "SELECT session_ord, seq, CAST(payload AS VARCHAR) FROM agent_entry \
             WHERE project_key = ? AND task_id = ?",
        )?;
        let rows = stmt.query_map(params![project, task.id], |row| {
            Ok(((row.get::<_, u32>(0)?, row.get::<_, u64>(1)?), row.get::<_, String>(2)?))
        })?;
        rows.collect::<Result<_, _>>()?
    };

    let mut to_insert: Vec<(&AgentEntryRow, String)> = Vec::new();
    let mut to_delete: Vec<(u32, u64)> = Vec::new();
    let mut kept: std::collections::HashSet<(u32, u64)> = std::collections::HashSet::new();

    for entry in &task.entries {
        let key = (entry.session_ord, entry.seq);
        let payload_json = serde_json::to_string(&entry.payload)?;
        match existing.remove(&key) {
            Some(prev) if prev == payload_json && kept.insert(key) => {
                // Unchanged immutable entry: leave untouched in DuckDB.
            }
            Some(_) => {
                // Modified entry at this (session_ord, seq): replace in place.
                to_delete.push(key);
                to_insert.push((entry, payload_json));
            }
            None => {
                // New entry (or duplicate key in `task.entries`, which still triggers PK failure).
                to_insert.push((entry, payload_json));
            }
        }
    }
    // Any remaining keys in `existing` were removed (e.g. rollback).
    to_delete.extend(existing.into_keys());

    if !to_delete.is_empty() {
        let mut delete_stmt = connection.prepare(
            "DELETE FROM agent_entry WHERE project_key = ? AND task_id = ? AND session_ord = ? AND seq = ?",
        )?;
        for (session_ord, seq) in to_delete {
            delete_stmt.execute(params![project, task.id, session_ord, seq])?;
        }
    }

    if !to_insert.is_empty() {
        let mut insert_stmt =
            connection.prepare("INSERT INTO agent_entry VALUES (?, ?, ?, ?, ?, ?, ?, ?::JSON, ?)")?;
        for (entry, payload_json) in to_insert {
            insert_stmt.execute(params![
                project,
                task.id,
                entry.session_ord,
                entry.seq,
                entry.kind,
                entry.role,
                entry.text,
                payload_json,
                entry.at
            ])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(id: &str) -> Value {
        json!({"task": {"id": id, "updatedMs": 1234.5, "status": "running"}, "sessionId": "parent",
            "entries": [{"type": "user", "text": "question", "sentMs": 1200.25}, {"type": "agent", "text": "partial"}],
            "subagents": [{"id": "child", "parent": null, "entries": [{"type": "thought", "text": "thinking"}]},
                {"id": "grandchild", "parent": "child", "entries": []}], "pendingRollback": 2})
    }

    #[test]
    fn round_trip_preserves_subagents_order_and_timestamps() {
        let repo = SessionsRepo::new(Store::memory(MIGRATIONS, false).unwrap(), "project".into());
        let original = document("one");
        repo.save(&AgentTaskRow::from_document(original.clone()).unwrap()).unwrap();
        assert_eq!(repo.list().unwrap().pop().unwrap().into_document().unwrap(), original);
    }

    #[test]
    fn imports_are_per_source_and_hash_and_replay_preserves_edits() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let repo = SessionsRepo::new(store.clone(), "project".into());
        let mut first = AgentTaskRow::from_document(document("one")).unwrap();
        assert!(repo.import("agents/key/one.json", b"old", &first).unwrap());
        first.metadata["task"]["status"] = json!("archived");
        repo.save(&first).unwrap();
        assert!(
            !repo
                .import("agents/key/one.json", b"old", &AgentTaskRow::from_document(document("one")).unwrap())
                .unwrap()
        );
        assert_eq!(repo.list().unwrap()[0].metadata["task"]["status"], "archived");
        assert!(
            repo.import("agents/key/two.json", b"old", &AgentTaskRow::from_document(document("two")).unwrap()).unwrap()
        );
        assert!(repo.import("agents/key/one.json", b"changed", &first).unwrap());
        assert_eq!(repo.list().unwrap().len(), 2);
        assert!(SessionsRepo::new(store, "other".into()).list().unwrap().is_empty());
    }

    #[test]
    fn failed_import_rolls_back_rows_and_marker_then_can_retry() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let repo = SessionsRepo::new(store.clone(), "project".into());
        let original = AgentTaskRow::from_document(document("one")).unwrap();
        repo.save(&original).unwrap();
        let mut broken = AgentTaskRow::from_document(document("one")).unwrap();
        broken.entries[1].seq = 0; // Duplicate key fails after the metadata and first row were written.
        assert!(repo.import("one.json", b"snapshot", &broken).is_err());
        assert_eq!(repo.list().unwrap()[0], original);
        assert!(repo.import("one.json", b"snapshot", &original).unwrap());
        repo.delete("one").unwrap();
        assert!(!repo.import("one.json", b"snapshot", &original).unwrap());
        assert!(repo.list().unwrap().is_empty());
    }

    #[test]
    fn committed_batch_survives_reopen_without_retirement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.duckdb");
        let original = document("one");
        {
            let repo = SessionsRepo::new(Store::open(&path, MIGRATIONS, false).unwrap(), "project".into());
            repo.import("one.json", b"snapshot", &AgentTaskRow::from_document(original.clone()).unwrap()).unwrap();
        }
        let repo = SessionsRepo::new(Store::open(&path, MIGRATIONS, false).unwrap(), "project".into());
        assert!(
            !repo.import("one.json", b"snapshot", &AgentTaskRow::from_document(original.clone()).unwrap()).unwrap()
        );
        assert_eq!(repo.list().unwrap().pop().unwrap().into_document().unwrap(), original);
    }

    #[test]
    fn lists_recent_unarchived_tasks_across_projects() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let proj_a = SessionsRepo::new(store.clone(), "proj-a".into());
        let proj_b = SessionsRepo::new(store.clone(), "proj-b".into());

        let mut active_a = document("a-active");
        active_a["task"]["updatedMs"] = json!(5000.0);
        active_a["task"]["status"] = json!("ready");
        proj_a.save(&AgentTaskRow::from_document(active_a).unwrap()).unwrap();

        let mut archived_a = document("a-archived");
        archived_a["task"]["updatedMs"] = json!(6000.0);
        archived_a["task"]["status"] = json!("archived");
        proj_a.save(&AgentTaskRow::from_document(archived_a).unwrap()).unwrap();

        let mut old_b = document("b-old");
        old_b["task"]["updatedMs"] = json!(1000.0);
        old_b["task"]["status"] = json!("ready");
        proj_b.save(&AgentTaskRow::from_document(old_b).unwrap()).unwrap();

        let mut active_b = document("b-active");
        active_b["task"]["updatedMs"] = json!(7000.0);
        active_b["task"]["status"] = json!("ready");
        proj_b.save(&AgentTaskRow::from_document(active_b).unwrap()).unwrap();

        let all = list_recent_unarchived_tasks(&store, None, 2000.0, 10).unwrap();
        let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["b-active", "a-active"]);
        assert_eq!(all[0].project_key, "proj-b");
        assert_eq!(all[0].entries.len(), 2);

        let only_a = list_recent_unarchived_tasks(&store, Some("proj-a"), 2000.0, 10).unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].id, "a-active");
    }

    #[test]
    fn list_metadata_orders_newest_first_and_tracks_main_entries() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let repo = SessionsRepo::new(store.clone(), "proj-a".into());
        let other = SessionsRepo::new(store, "proj-b".into());

        let mut with_entries = document("t-b");
        with_entries["task"]["updatedMs"] = json!(2000.0);
        repo.save(&AgentTaskRow::from_document(with_entries).unwrap()).unwrap();

        let mut tie_older_id = document("t-a");
        tie_older_id["task"]["updatedMs"] = json!(2000.0);
        tie_older_id["entries"] = json!([]);
        repo.save(&AgentTaskRow::from_document(tie_older_id).unwrap()).unwrap();

        let mut newest = document("t-newest");
        newest["task"]["updatedMs"] = json!(3000.0);
        repo.save(&AgentTaskRow::from_document(newest).unwrap()).unwrap();

        let mut other_proj = document("t-other");
        other_proj["task"]["updatedMs"] = json!(9000.0);
        other.save(&AgentTaskRow::from_document(other_proj).unwrap()).unwrap();

        let rows = repo.list_metadata().unwrap();
        let summary: Vec<(&str, bool)> = rows.iter().map(|r| (r.id.as_str(), r.has_entries)).collect();
        assert_eq!(summary, vec![("t-newest", true), ("t-a", false), ("t-b", true)]);
    }

    #[test]
    fn split_snapshots_survive_streaming_saves_metadata_edits_and_delete() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let repo = SessionsRepo::new(store.clone(), "proj-snap".into());

        let mut initial = document("snap-1");
        initial["before"] = json!({"a.rs": {"size": 10}, "b.rs": {"size": 20}});
        initial["turns"] = json!([{"head": "abc123"}]);
        repo.save(&AgentTaskRow::from_document(initial.clone()).unwrap()).unwrap();

        // Raw `agent_task.metadata` no longer duplicates `before` or `turns`.
        let raw_meta: String = store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT CAST(metadata AS VARCHAR) FROM agent_task WHERE project_key = 'proj-snap' AND id = 'snap-1'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        let parsed_raw: Value = serde_json::from_str(&raw_meta).unwrap();
        assert!(parsed_raw.get("before").is_none());
        assert!(parsed_raw.get("turns").is_none());

        // Streaming save with unchanged snapshots preserves both `before` and `turns`.
        let mut streaming = document("snap-1");
        streaming["task"]["updatedMs"] = json!(5000.0);
        let streaming_row = AgentTaskRow::from_document(streaming)
            .unwrap()
            .with_unchanged_before()
            .with_unchanged_turns();
        repo.save(&streaming_row).unwrap();

        let loaded = repo.load_task("snap-1").unwrap().unwrap().into_document().unwrap();
        assert_eq!(loaded["before"], initial["before"]);
        assert_eq!(loaded["turns"], initial["turns"]);
        assert_eq!(loaded["task"]["updatedMs"], 5000.0);

        // `list_metadata` reattaches `before` without pulling `turns` into startup metadata.
        let meta_rows = repo.list_metadata().unwrap();
        assert_eq!(meta_rows[0].metadata["before"], initial["before"]);
        assert!(meta_rows[0].metadata.get("turns").is_none());

        // Metadata-only edit (e.g. archive) preserves snapshots intact.
        let mut archived = document("snap-1");
        archived["task"]["status"] = json!("archived");
        archived["entries"] = json!([]);
        archived["subagents"] = json!([]);
        repo.save_metadata("snap-1", 6000.0, &archived).unwrap();
        let after_archive = repo.load_task("snap-1").unwrap().unwrap().into_document().unwrap();
        assert_eq!(after_archive["before"], initial["before"]);
        assert_eq!(after_archive["turns"], initial["turns"]);
        assert_eq!(after_archive["task"]["status"], "archived");

        // Deleting removes snapshot row as well.
        repo.delete("snap-1").unwrap();
        let snap_count: i64 = store
            .read(|c| Ok(c.query_row("SELECT count(*) FROM agent_task_snapshot", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(snap_count, 0);
    }

    #[test]
    fn list_recent_unarchived_tasks_skips_tool_payloads_and_falls_back_on_null_text() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        store
            .transaction(|c| {
                // Legacy task metadata containing bloated `before`/`turns` alongside `task`.
                let bloated_meta = json!({
                    "task": {"id": "t-lean", "title": "Heavy session", "provider": "claude", "status": "ready", "updatedMs": 5000.0},
                    "before": {"big.bin": "x".repeat(4096)},
                    "turns": [{"head": "abc"}]
                });
                c.execute(
                    "INSERT INTO agent_task VALUES ('proj-a', 't-lean', 5000.0, ?::JSON)",
                    params![bloated_meta.to_string()],
                )?;
                // Insert entries out of seq order, including a huge tool entry and a legacy row with NULL `text`.
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-lean', 0, 2, 'agent', 'assistant', NULL, '{\"type\":\"agent\",\"text\":\"from payload fallback\"}'::JSON, 5020.0)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-lean', 0, 1, 'tool', 'tool', 'tool out', ?::JSON, 5010.0)",
                    params![json!({"type": "tool", "output": "z".repeat(8192)}).to_string()],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-lean', 0, 0, 'user', 'user', 'hello', ?::JSON, 5005.0)",
                    params![json!({"type": "user", "text": "hello", "images": [{"data": "b".repeat(8192)}]}).to_string()],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-lean', 0, 3, 'thought', 'assistant', 'secret thought', '{\"type\":\"thought\"}'::JSON, 5030.0)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let rows = list_recent_unarchived_tasks(&store, Some("proj-a"), 1000.0, 5).unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.metadata["task"]["title"], "Heavy session");
        assert!(row.metadata.get("before").is_none());
        assert!(row.metadata.get("turns").is_none());
        assert_eq!(row.entries.len(), 2);
        assert_eq!(row.entries[0].seq, 0);
        assert_eq!(row.entries[0].kind, "user");
        assert_eq!(row.entries[0].text.as_deref(), Some("hello"));
        assert_eq!(row.entries[0].payload, Value::Null);
        assert_eq!(row.entries[1].seq, 2);
        assert_eq!(row.entries[1].kind, "agent");
        assert_eq!(row.entries[1].text.as_deref(), Some("from payload fallback"));
        assert_eq!(row.entries[1].payload, Value::Null);
    }

    #[test]
    fn list_recent_unarchived_tasks_preserves_normal_long_text_and_caps_pathological_blobs() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let normal_long = format!("START_{}_END", "m".repeat(12_000));
        let pathological = "p".repeat(REVERIE_ENTRY_TEXT_HARD_CAP_CHARS + 4_096);
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO agent_task VALUES ('proj-a', 't-big', 5000.0, '{\"task\":{\"id\":\"t-big\",\"status\":\"ready\",\"updatedMs\":5000.0}}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-big', 0, 0, 'user', 'user', ?, '{\"type\":\"user\"}'::JSON, 5000.0)",
                    params![normal_long],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-big', 0, 1, 'agent', 'assistant', ?, '{\"type\":\"agent\"}'::JSON, 5010.0)",
                    params![pathological],
                )?;
                Ok(())
            })
            .unwrap();

        let rows = list_recent_unarchived_tasks(&store, Some("proj-a"), 1000.0, 5).unwrap();
        assert_eq!(rows[0].entries[0].text.as_deref(), Some(normal_long.as_str()));
        assert_eq!(
            rows[0].entries[1].text.as_deref().map(|s| s.chars().count()),
            Some(REVERIE_ENTRY_TEXT_HARD_CAP_CHARS)
        );
    }

    #[test]
    fn delete_by_provider_clears_only_target_agent_sessions_and_entries() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO agent_task VALUES ('proj-a', 't-claude-1', 100.0, '{\"task\":{\"id\":\"t-claude-1\",\"provider\":\"claude\",\"status\":\"ready\",\"updatedMs\":100.0}}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-claude-1', 0, 0, 'user', 'user', 'hi claude', '{\"type\":\"user\"}'::JSON, 100.0)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_task VALUES ('proj-a', 't-codex-1', 200.0, '{\"task\":{\"id\":\"t-codex-1\",\"provider\":\"codex\",\"status\":\"ready\",\"updatedMs\":200.0}}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('proj-a', 't-codex-1', 0, 0, 'user', 'user', 'hi codex', '{\"type\":\"user\"}'::JSON, 200.0)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_task VALUES ('proj-b', 't-claude-2', 300.0, '{\"task\":{\"id\":\"t-claude-2\",\"provider\":\"claude\",\"status\":\"ready\",\"updatedMs\":300.0}}'::JSON)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        // Scoped delete removes only `claude` in `proj-a`, preserving `codex` and `proj-b`.
        let removed_scoped = SessionsRepo::delete_by_provider(&store, "claude", Some("proj-a")).unwrap();
        assert_eq!(removed_scoped, 1);
        let remaining_a = SessionsRepo::new(store.clone(), "proj-a".into()).list_metadata().unwrap();
        assert_eq!(remaining_a.len(), 1);
        assert_eq!(remaining_a[0].id, "t-codex-1");
        let remaining_b = SessionsRepo::new(store.clone(), "proj-b".into()).list_metadata().unwrap();
        assert_eq!(remaining_b.len(), 1);

        // Global delete removes remaining `claude` sessions across all projects, preserving `codex`.
        let removed_all = SessionsRepo::delete_by_provider(&store, "claude", None).unwrap();
        assert_eq!(removed_all, 1);
        assert!(SessionsRepo::new(store.clone(), "proj-b".into()).list_metadata().unwrap().is_empty());
        assert_eq!(SessionsRepo::new(store, "proj-a".into()).list_metadata().unwrap().len(), 1);
    }

    #[test]
    fn snapshot_refs_track_blobs_and_prune_archived_or_orphaned_rows() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let repo = SessionsRepo::new(store.clone(), "proj-a".into());
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO agent_task VALUES ('proj-a', 'active-1', 100.0, '{\"task\":{\"id\":\"active-1\",\"provider\":\"claude\",\"status\":\"ready\",\"updatedMs\":100.0}}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_task VALUES ('proj-a', 'archived-1', 100.0, '{\"task\":{\"id\":\"archived-1\",\"provider\":\"claude\",\"status\":\"archived\",\"updatedMs\":100.0}}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_task_snapshot VALUES ('proj-a', 'active-1', 'h1', '{\"a.rs\":[1,1]}'::JSON, '', NULL)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_task_snapshot VALUES ('proj-a', 'archived-1', 'h2', '{\"b.rs\":[2,2]}'::JSON, '', NULL)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        repo.replace_snapshot_refs("active-1", "before", &[("a.rs".into(), "blob_aaa".into(), 120)], 100.0).unwrap();
        repo.replace_snapshot_refs("archived-1", "before", &[("b.rs".into(), "blob_bbb".into(), 240)], 100.0).unwrap();
        repo.replace_snapshot_refs("orphan-1", "turn", &[("c.rs".into(), "blob_ccc".into(), 360)], 100.0).unwrap();

        assert_eq!(repo.referenced_blob_hashes().unwrap().len(), 3);
        let pruned = SessionsRepo::prune_stale_snapshots(&store).unwrap();
        assert_eq!(pruned, 3, "archived snapshot + archived ref + orphan ref should all be pruned");

        let remaining = repo.referenced_blob_hashes().unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(remaining.contains("blob_aaa"));

        assert_eq!(repo.clear_task_snapshots("active-1").unwrap(), 2);
        assert!(repo.referenced_blob_hashes().unwrap().is_empty());
    }
}
