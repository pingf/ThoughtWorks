//! Unified cross-window vectorized agent context store backed by DuckDB (`agent-context.duckdb`).
//!
//! Stores multi-agent conversation context (user inputs, assistant outputs, thoughts, and compact
//! tool results) across all open and recently used projects with:
//! - Always-on local 256-dim feature-hashed embeddings stored in DuckDB `FLOAT[]` columns for
//!   instant offline CJK + English vector similarity search (`list_inner_product / norm` or `vss`
//!   HNSW when available),
//! - Optional neural embedding upgrade via Model Gateway (`agent_context_vec`),
//! - Hybrid Reciprocal Rank Fusion combining neural vector, local vector, lexical token match,
//!   and fuzzy session/agent/project matching,
//! - Automatic per-agent storage quota enforcement (bytes + chunks) with oldest-first eviction,
//! - Immediate purge on session archive or delete to reclaim storage.

use crate::{Store, StoreError, StoreResult};
use duckdb::{Connection, OptionalExt, params};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};

/// File name of the cross-window agent context vector database in the data directory.
pub const AGENT_CONTEXT_DB: &str = "agent-context.duckdb";

/// Built-in deterministic local embedding dimension (always available without external providers).
pub const LOCAL_VEC_DIM: usize = 256;
pub const LOCAL_MODEL_ID: &str = "local-hash-256";

/// Default per-agent storage quota across all projects (16 MiB text payload, 8,000 chunks).
pub const DEFAULT_MAX_BYTES_PER_AGENT: i64 = 16 * 1024 * 1024;
pub const DEFAULT_MAX_CHUNKS_PER_AGENT: i32 = 8_000;

pub const MIN_MAX_BYTES_PER_AGENT: i64 = 64 * 1024;
pub const MAX_MAX_BYTES_PER_AGENT: i64 = 256 * 1024 * 1024;
pub const MIN_MAX_CHUNKS_PER_AGENT: i32 = 20;
pub const MAX_MAX_CHUNKS_PER_AGENT: i32 = 50_000;

const MAX_CHUNK_CHARS: usize = 1_200;
const CHUNK_OVERLAP_CHARS: usize = 120;
const CANDIDATES: usize = 80;
const RRF_K: f64 = 60.0;

pub const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "
CREATE TABLE agent_context_session (
    project_key VARCHAR NOT NULL,
    project_name VARCHAR NOT NULL,
    project_root VARCHAR NOT NULL,
    task_id VARCHAR NOT NULL,
    provider VARCHAR NOT NULL,
    title VARCHAR NOT NULL,
    model VARCHAR,
    status VARCHAR NOT NULL,
    created_ms DOUBLE NOT NULL,
    updated_ms DOUBLE NOT NULL,
    total_bytes BIGINT NOT NULL DEFAULT 0,
    chunk_count INTEGER NOT NULL DEFAULT 0,
    content_hash VARCHAR NOT NULL DEFAULT '',
    PRIMARY KEY (project_key, task_id)
);
CREATE INDEX idx_acs_provider_updated ON agent_context_session (provider, updated_ms ASC);
CREATE INDEX idx_acs_updated ON agent_context_session (updated_ms DESC);

CREATE TABLE agent_context_chunk (
    id BIGINT PRIMARY KEY,
    project_key VARCHAR NOT NULL,
    task_id VARCHAR NOT NULL,
    provider VARCHAR NOT NULL,
    seq INTEGER NOT NULL,
    role VARCHAR NOT NULL,
    text VARCHAR NOT NULL,
    tokens VARCHAR NOT NULL,
    byte_len BIGINT NOT NULL,
    recorded_ms DOUBLE NOT NULL,
    local_vec FLOAT[] NOT NULL,
    local_norm FLOAT NOT NULL
);
CREATE SEQUENCE agent_context_chunk_id START 1;
CREATE INDEX idx_acc_session ON agent_context_chunk (project_key, task_id);
CREATE INDEX idx_acc_provider ON agent_context_chunk (provider);

CREATE TABLE agent_context_vec (
    chunk_id BIGINT PRIMARY KEY,
    model VARCHAR NOT NULL,
    dim INTEGER NOT NULL,
    vec FLOAT[] NOT NULL,
    norm FLOAT NOT NULL
);

CREATE TABLE agent_context_quota (
    provider VARCHAR PRIMARY KEY,
    max_bytes BIGINT NOT NULL,
    max_chunks INTEGER NOT NULL,
    updated_ms BIGINT NOT NULL
);

CREATE TABLE agent_context_state (
    key VARCHAR PRIMARY KEY,
    value VARCHAR NOT NULL
);
",
)];

/// One message or tool excerpt extracted from an agent session for indexing.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextEntryInput {
    /// `"user"` (input), `"assistant"` (output), `"thought"`, or `"tool"`.
    pub role: String,
    pub text: String,
    pub recorded_ms: f64,
}

/// Complete session snapshot submitted for vectorized indexing.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionContextInput {
    pub project_key: String,
    pub project_name: String,
    pub project_root: String,
    pub task_id: String,
    pub provider: String,
    pub title: String,
    pub model: Option<String>,
    pub status: String,
    pub created_ms: f64,
    pub updated_ms: f64,
    pub entries: Vec<ContextEntryInput>,
}

/// Filters for searching stored agent context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextSearchFilter {
    pub project_key: Option<String>,
    pub provider: Option<String>,
    /// `"user"` | `"assistant"` | `"tool"` | `"thought"`
    pub role: Option<String>,
}

/// Which retrieval signals contributed to a search hit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchMode {
    pub neural: bool,
    pub vector: bool,
    pub lexical: bool,
    pub fuzzy: bool,
}

/// Raw hit returned by [`AgentContextRepo::search`], one best-matching chunk per session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchHit {
    pub project_key: String,
    pub project_name: String,
    pub project_root: String,
    pub task_id: String,
    pub provider: String,
    pub title: String,
    pub model: Option<String>,
    pub status: String,
    pub created_ms: f64,
    pub updated_ms: f64,
    pub matched_ms: f64,
    pub matched_role: String,
    pub snippet: String,
    pub highlights: Vec<(u32, u32)>,
    pub score: f64,
    pub vector_score: f64,
    pub via: ContextSearchMode,
}

/// Per-agent storage usage and quota status.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuotaUsage {
    pub provider: String,
    pub session_count: u32,
    pub chunk_count: u32,
    pub used_bytes: f64,
    pub max_bytes: f64,
    pub max_chunks: u32,
    pub usage_ratio: f64,
    pub neural_embedded_chunks: u32,
}

/// Summary of the shared DuckDB agent context store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentContextStats {
    pub total_sessions: u32,
    pub total_chunks: u32,
    pub total_bytes: f64,
    pub default_max_bytes: f64,
    pub default_max_chunks: u32,
    pub neural_model: Option<String>,
    pub vss_enabled: bool,
    pub fts_enabled: bool,
    pub agents: Vec<AgentQuotaUsage>,
}

#[derive(Clone)]
pub struct AgentContextRepo {
    store: Store,
}

impl AgentContextRepo {
    pub fn new(store: Store) -> Self {
        let _ = store.with(|c| {
            c.execute("DELETE FROM agent_context_state WHERE key = 'hnsw_local'", [])?;
            Ok(())
        });
        Self { store }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Upserts a session's conversation inputs/outputs, vectorizes chunks into DuckDB, and
    /// automatically enforces the owning agent's storage quota.
    ///
    /// Returns `Ok(true)` if the session was updated, `Ok(false)` if unchanged.
    pub fn upsert_session(&self, input: &SessionContextInput) -> StoreResult<bool> {
        let chunks = build_chunks(input);
        let content_hash = hash_session(input, &chunks);

        let changed = self.store.transaction(|c| {
            let existing: Option<(String, String, String, Option<String>, f64)> = c
                .query_row(
                    "SELECT content_hash, title, status, model, updated_ms \
                     FROM agent_context_session WHERE project_key = ?1 AND task_id = ?2",
                    params![input.project_key, input.task_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;

            if let Some((prev_hash, prev_title, prev_status, prev_model, prev_updated)) = existing
                && prev_hash == content_hash
            {
                if prev_title != input.title
                    || prev_status != input.status
                    || prev_model != input.model
                    || (prev_updated - input.updated_ms).abs() > f64::EPSILON
                {
                    c.execute(
                        "UPDATE agent_context_session \
                         SET title = ?1, status = ?2, model = ?3, updated_ms = ?4, \
                             project_name = ?5, project_root = ?6 \
                         WHERE project_key = ?7 AND task_id = ?8",
                        params![
                            input.title,
                            input.status,
                            input.model,
                            input.updated_ms,
                            input.project_name,
                            input.project_root,
                            input.project_key,
                            input.task_id
                        ],
                    )?;
                    return Ok(true);
                }
                return Ok(false);
            }

            // Replace session chunks cleanly.
            delete_session_chunks_tx(c, &input.project_key, &input.task_id)?;

            let mut total_bytes: i64 = 0;
            let chunk_count = chunks.len() as i32;
            if !chunks.is_empty() {
                let mut id_stmt = c.prepare("SELECT nextval('agent_context_chunk_id') FROM range(?1)")?;
                let ids: Vec<i64> = id_stmt
                    .query_map([chunks.len() as i64], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;

                let mut insert_stmt = c.prepare(
                    "INSERT INTO agent_context_chunk \
                     (id, project_key, task_id, provider, seq, role, text, tokens, byte_len, recorded_ms, local_vec, local_norm) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11::FLOAT[], ?12)",
                )?;
                for ((seq, ch), id) in chunks.into_iter().enumerate().zip(ids) {
                    total_bytes += ch.byte_len;
                    insert_stmt.execute(params![
                        id,
                        input.project_key,
                        input.task_id,
                        input.provider,
                        seq as i32,
                        ch.role,
                        ch.text,
                        ch.tokens,
                        ch.byte_len,
                        ch.recorded_ms,
                        ch.vec_literal,
                        ch.norm
                    ])?;
                }
            }

            c.execute(
                "INSERT OR REPLACE INTO agent_context_session \
                 (project_key, project_name, project_root, task_id, provider, title, model, status, \
                  created_ms, updated_ms, total_bytes, chunk_count, content_hash) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    input.project_key,
                    input.project_name,
                    input.project_root,
                    input.task_id,
                    input.provider,
                    input.title,
                    input.model,
                    input.status,
                    input.created_ms,
                    input.updated_ms,
                    total_bytes,
                    chunk_count,
                    content_hash
                ],
            )?;

            enforce_provider_quota_tx(c, &input.provider)?;
            mark_index_stale_tx(c)?;
            Ok(true)
        })?;
        if changed {
            // Keep agent-context.duckdb.wal compact instead of letting it grow tens of MiB.
            self.store.checkpoint_if_wal_exceeds(2 * 1024 * 1024);
        }
        Ok(changed)
    }

    /// Deletes a session's stored context and vectors (called on archive, delete, or prune).
    pub fn delete_session(&self, project_key: &str, task_id: &str) -> StoreResult<bool> {
        let removed = self.store.transaction(|c| {
            delete_session_chunks_tx(c, project_key, task_id)?;
            let removed = c.execute(
                "DELETE FROM agent_context_session WHERE project_key = ?1 AND task_id = ?2",
                params![project_key, task_id],
            )?;
            if removed > 0 {
                mark_index_stale_tx(c)?;
            }
            Ok(removed > 0)
        })?;
        if removed && self.store.is_persistent() {
            let _ = self.store.with(|c| Ok(c.execute_batch("CHECKPOINT")?));
            crate::engine::reclaim_os_memory();
        }
        Ok(removed)
    }

    /// Deletes all stored context sessions, chunks, and neural vectors belonging to `provider`,
    /// scoped to `project_key` when provided or across all projects when `None`.
    pub fn delete_provider(&self, provider: &str, project_key: Option<&str>) -> StoreResult<usize> {
        let provider = provider.trim();
        if provider.is_empty() {
            return Ok(0);
        }
        let removed = self.store.transaction(|c| {
            let targets: Vec<(String, String)> = match project_key {
                Some(pk) => {
                    let mut stmt = c.prepare(
                        "SELECT project_key, task_id FROM agent_context_session \
                         WHERE project_key = ?1 AND lower(provider) = lower(?2)",
                    )?;
                    stmt.query_map(params![pk, provider], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                }
                None => {
                    let mut stmt = c.prepare(
                        "SELECT project_key, task_id FROM agent_context_session WHERE lower(provider) = lower(?1)",
                    )?;
                    stmt.query_map([provider], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                }
            };
            for (pk, tid) in &targets {
                delete_session_chunks_tx(c, pk, tid)?;
                c.execute(
                    "DELETE FROM agent_context_session WHERE project_key = ?1 AND task_id = ?2",
                    params![pk, tid],
                )?;
            }
            // Also sweep any orphan chunks for this provider (in case session row was already removed).
            let orphan_chunks: Vec<i64> = match project_key {
                Some(pk) => {
                    let mut stmt = c.prepare(
                        "SELECT id FROM agent_context_chunk WHERE project_key = ?1 AND lower(provider) = lower(?2)",
                    )?;
                    stmt.query_map(params![pk, provider], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?
                }
                None => {
                    let mut stmt =
                        c.prepare("SELECT id FROM agent_context_chunk WHERE lower(provider) = lower(?1)")?;
                    stmt.query_map([provider], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?
                }
            };
            for chunk_id in &orphan_chunks {
                c.execute("DELETE FROM agent_context_vec WHERE chunk_id = ?1", [chunk_id])?;
                c.execute("DELETE FROM agent_context_chunk WHERE id = ?1", [chunk_id])?;
            }
            if !targets.is_empty() || !orphan_chunks.is_empty() {
                mark_index_stale_tx(c)?;
            }
            Ok(targets.len())
        })?;
        if removed > 0 && self.store.is_persistent() {
            let _ = self.store.with(|c| Ok(c.execute_batch("CHECKPOINT")?));
            crate::engine::reclaim_os_memory();
        }
        Ok(removed)
    }

    /// Returns `(task_id -> updated_ms)` for sessions currently indexed under `project_key`.
    /// Lets startup reconciliation skip loading unchanged task histories into RAM.
    pub fn indexed_timestamps(&self, project_key: &str) -> StoreResult<HashMap<String, f64>> {
        self.store.read(|c| {
            let mut stmt = c.prepare(
                "SELECT task_id, updated_ms FROM agent_context_session WHERE project_key = ?1",
            )?;
            let rows = stmt.query_map([project_key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
            Ok(rows.collect::<Result<HashMap<_, _>, _>>()?)
        })
    }

    /// Removes stored sessions for `project_key` that are no longer in `active_task_ids`
    /// (e.g., archived or deleted while offline or before restart).
    pub fn reconcile_project_sessions(&self, project_key: &str, active_task_ids: &[String]) -> StoreResult<usize> {
        let active: HashSet<&str> = active_task_ids.iter().map(String::as_str).collect();
        self.store.transaction(|c| {
            let mut stmt = c.prepare("SELECT task_id FROM agent_context_session WHERE project_key = ?1")?;
            let existing: Vec<String> =
                stmt.query_map([project_key], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?;
            let mut removed = 0usize;
            for task_id in existing {
                if !active.contains(task_id.as_str()) {
                    delete_session_chunks_tx(c, project_key, &task_id)?;
                    c.execute(
                        "DELETE FROM agent_context_session WHERE project_key = ?1 AND task_id = ?2",
                        params![project_key, task_id],
                    )?;
                    removed += 1;
                }
            }
            if removed > 0 {
                mark_index_stale_tx(c)?;
            }
            Ok(removed)
        })
    }

    /// Configures a per-agent storage quota and immediately enforces eviction if usage exceeds it.
    pub fn set_provider_quota(&self, provider: &str, max_bytes: i64, max_chunks: i32) -> StoreResult<AgentQuotaUsage> {
        let provider = provider.trim();
        if provider.is_empty() {
            return Err(StoreError::Invalid("provider id must not be empty".into()));
        }
        let max_bytes = max_bytes.clamp(MIN_MAX_BYTES_PER_AGENT, MAX_MAX_BYTES_PER_AGENT);
        let max_chunks = max_chunks.clamp(MIN_MAX_CHUNKS_PER_AGENT, MAX_MAX_CHUNKS_PER_AGENT);
        let now = now_ms() as i64;
        self.store.transaction(|c| {
            c.execute(
                "INSERT OR REPLACE INTO agent_context_quota (provider, max_bytes, max_chunks, updated_ms) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![provider, max_bytes, max_chunks, now],
            )?;
            enforce_provider_quota_tx(c, provider)?;
            mark_index_stale_tx(c)?;
            provider_usage_tx(c, provider)
        })
    }

    /// Returns global and per-agent storage usage & quota breakdown.
    pub fn stats(&self) -> StoreResult<AgentContextStats> {
        let ext = self.store.extensions();
        self.store.with(|c| {
            let neural_model: Option<String> = c
                .query_row("SELECT value FROM agent_context_state WHERE key = 'neural_model'", [], |r| r.get(0))
                .optional()?
                .map(|raw: String| raw.split('|').next().unwrap_or(&raw).to_owned());

            let mut providers: Vec<String> = Vec::new();
            {
                let mut stmt = c.prepare(
                    "SELECT DISTINCT provider FROM ( \
                       SELECT provider FROM agent_context_session \
                       UNION \
                       SELECT provider FROM agent_context_quota \
                     ) ORDER BY provider ASC",
                )?;
                for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    providers.push(row?);
                }
            }

            let mut agents = Vec::with_capacity(providers.len());
            let mut total_sessions = 0u32;
            let mut total_chunks = 0u32;
            let mut total_bytes = 0.0f64;

            for p in providers {
                let usage = provider_usage_tx(c, &p)?;
                total_sessions += usage.session_count;
                total_chunks += usage.chunk_count;
                total_bytes += usage.used_bytes;
                agents.push(usage);
            }
            agents.sort_by(|a, b| b.used_bytes.total_cmp(&a.used_bytes).then_with(|| a.provider.cmp(&b.provider)));

            Ok(AgentContextStats {
                total_sessions,
                total_chunks,
                total_bytes,
                default_max_bytes: DEFAULT_MAX_BYTES_PER_AGENT as f64,
                default_max_chunks: DEFAULT_MAX_CHUNKS_PER_AGENT as u32,
                neural_model,
                vss_enabled: ext.vss,
                fts_enabled: ext.fts,
                agents,
            })
        })
    }

    /// Configures or clears the optional Gateway neural embedding model.
    pub fn configure_neural_model(&self, model: Option<(&str, usize)>) -> StoreResult<()> {
        self.store.transaction(|c| {
            let current: Option<String> = c
                .query_row("SELECT value FROM agent_context_state WHERE key = 'neural_model'", [], |r| r.get(0))
                .optional()?;
            let next = model.map(|(name, dim)| format!("{name}|{dim}"));
            if current == next {
                return Ok(());
            }
            c.execute_batch(
                "DELETE FROM agent_context_vec; \
                 DELETE FROM agent_context_state WHERE key = 'neural_model';",
            )?;
            if let Some((name, dim)) = model {
                if !(1..=8192).contains(&dim) {
                    return Err(StoreError::Invalid("invalid embedding dimensions".into()));
                }
                c.execute(
                    "INSERT INTO agent_context_state (key, value) VALUES ('neural_model', ?1)",
                    [format!("{name}|{dim}")],
                )?;
            }
            Ok(())
        })
    }

    /// Returns chunks missing neural vectors for `model`.
    pub fn chunks_without_neural_vectors(&self, model: &str, limit: usize) -> StoreResult<Vec<(i64, String)>> {
        let limit = limit.clamp(1, 64) as i64;
        self.store.with(|c| {
            let mut stmt = c.prepare(
                "SELECT ch.id, s.title || '\n' || ch.text \
                 FROM agent_context_chunk ch \
                 JOIN agent_context_session s ON s.project_key = ch.project_key AND s.task_id = ch.task_id \
                 LEFT JOIN agent_context_vec v ON v.chunk_id = ch.id AND v.model = ?1 \
                 WHERE v.chunk_id IS NULL \
                 ORDER BY ch.recorded_ms DESC, ch.id DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![model, limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
    }

    /// Persists neural embeddings computed by Model Gateway.
    pub fn put_neural_vectors(&self, model: &str, vectors: &[(i64, Vec<f32>)]) -> StoreResult<()> {
        if vectors.is_empty() {
            return Ok(());
        }
        let dim = vectors[0].1.len();
        if vectors
            .iter()
            .any(|(_, v)| v.len() != dim || v.iter().any(|n| !n.is_finite()) || !v.iter().any(|n| *n != 0.0))
        {
            return Err(StoreError::Invalid("invalid neural embedding vector".into()));
        }
        self.store.transaction(|c| {
            let configured: Option<String> = c
                .query_row("SELECT value FROM agent_context_state WHERE key = 'neural_model'", [], |r| r.get(0))
                .optional()?;
            if configured.as_deref() != Some(format!("{model}|{dim}").as_str()) {
                return Err(StoreError::Invalid("neural embedding model changed; discard stale batch".into()));
            }
            for (id, vec) in vectors {
                let literal = vec_to_sql_literal(vec);
                c.execute(
                    "INSERT OR REPLACE INTO agent_context_vec \
                     SELECT ?1, ?2, ?3, vec, sqrt(list_inner_product(vec, vec)) \
                     FROM (SELECT ?4::FLOAT[] AS vec) \
                     WHERE EXISTS (SELECT 1 FROM agent_context_chunk WHERE id = ?1)",
                    params![id, model, dim as i32, literal],
                )?;
            }
            Ok(())
        })
    }

    /// Hybrid vectorized search over all stored agent sessions across all projects.
    ///
    /// - When `query` is empty: returns the most recent sessions matching `filter`.
    /// - When `query` is non-empty: fuses DuckDB local vector cosine similarity (always active),
    ///   optional DuckDB neural vector cosine similarity, lexical token match, and fuzzy
    ///   title/agent/project similarity using Reciprocal Rank Fusion (RRF), deduplicating to the
    ///   best-matching chunk per `(project_key, task_id)`.
    pub fn search(
        &self,
        query: &str,
        neural_query_vec: Option<&[f32]>,
        filter: &ContextSearchFilter,
        limit: usize,
    ) -> StoreResult<Vec<ContextSearchHit>> {
        let limit = limit.clamp(1, 100);
        let trimmed = query.trim();
        let has_vss = self.store.extensions().vss;
        self.store.with(|c| {
            if trimmed.is_empty() {
                return recent_sessions(c, filter, limit);
            }
            hybrid_search(c, has_vss, trimmed, neural_query_vec, filter, limit)
        })
    }
}

struct PreparedChunk {
    role: String,
    text: String,
    tokens: String,
    byte_len: i64,
    recorded_ms: f64,
    vec_literal: String,
    norm: f32,
}

fn build_chunks(input: &SessionContextInput) -> Vec<PreparedChunk> {
    let mut out = Vec::new();
    let header_context = format!("{} {} {}", input.project_name, input.provider, input.title);

    for entry in &input.entries {
        let cleaned = entry.text.trim();
        if cleaned.is_empty() {
            continue;
        }
        for window in split_windows(cleaned, MAX_CHUNK_CHARS, CHUNK_OVERLAP_CHARS) {
            let role = entry.role.clone();
            let combined_for_vec = if out.is_empty() {
                format!("{header_context}\n{window}")
            } else {
                format!("{}\n{window}", input.title)
            };
            let tokens = cjk_tokens(&format!("{header_context}\n{window}"));
            let (vec, norm) = embed_local_text(&combined_for_vec);
            let byte_len = window.len() as i64;
            out.push(PreparedChunk {
                role,
                text: window,
                tokens,
                byte_len,
                recorded_ms: if entry.recorded_ms.is_finite() && entry.recorded_ms > 0.0 {
                    entry.recorded_ms
                } else {
                    input.updated_ms
                },
                vec_literal: vec_to_sql_literal(&vec),
                norm,
            });
        }
    }

    // Even if a session has no message entries yet, index its metadata so it is searchable and switchable.
    if out.is_empty() && !input.title.trim().is_empty() {
        let text = input.title.trim().to_owned();
        let tokens = cjk_tokens(&header_context);
        let (vec, norm) = embed_local_text(&header_context);
        out.push(PreparedChunk {
            role: "summary".to_owned(),
            byte_len: text.len() as i64,
            text,
            tokens,
            recorded_ms: input.updated_ms,
            vec_literal: vec_to_sql_literal(&vec),
            norm,
        });
    }

    out
}

fn split_windows(text: &str, max_chars: usize, overlap: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return vec![text.to_owned()];
    }
    let mut windows = Vec::new();
    let mut from = 0;
    while from < chars.len() {
        let to = (from + max_chars).min(chars.len());
        let slice: String = chars[from..to].iter().collect();
        if !slice.trim().is_empty() {
            windows.push(slice);
        }
        if to == chars.len() {
            break;
        }
        from = to.saturating_sub(overlap);
    }
    windows
}

fn hash_session(input: &SessionContextInput, chunks: &[PreparedChunk]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(input.provider.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.title.as_bytes());
    hasher.update(b"\0");
    hasher.update(input.project_name.as_bytes());
    hasher.update(b"\0");
    for ch in chunks {
        hasher.update(ch.role.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(ch.text.as_bytes());
        hasher.update(b"\x1e");
    }
    hasher.finalize().to_hex().to_string()
}

fn delete_session_chunks_tx(c: &Connection, project_key: &str, task_id: &str) -> StoreResult<()> {
    c.execute(
        "DELETE FROM agent_context_vec WHERE chunk_id IN \
         (SELECT id FROM agent_context_chunk WHERE project_key = ?1 AND task_id = ?2)",
        params![project_key, task_id],
    )?;
    c.execute(
        "DELETE FROM agent_context_chunk WHERE project_key = ?1 AND task_id = ?2",
        params![project_key, task_id],
    )?;
    Ok(())
}

fn mark_index_stale_tx(c: &Connection) -> StoreResult<()> {
    c.execute("DELETE FROM agent_context_state WHERE key = 'hnsw_local'", [])?;
    Ok(())
}

fn provider_quota_tx(c: &Connection, provider: &str) -> StoreResult<(i64, i32)> {
    Ok(c.query_row(
        "SELECT max_bytes, max_chunks FROM agent_context_quota WHERE provider = ?1",
        [provider],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i32>(1)?)),
    )
    .optional()?
    .unwrap_or((DEFAULT_MAX_BYTES_PER_AGENT, DEFAULT_MAX_CHUNKS_PER_AGENT)))
}

fn provider_usage_tx(c: &Connection, provider: &str) -> StoreResult<AgentQuotaUsage> {
    let (max_bytes, max_chunks) = provider_quota_tx(c, provider)?;
    let (session_count, chunk_count, used_bytes): (i64, i64, i64) = c.query_row(
        "SELECT count(*), coalesce(sum(chunk_count), 0), coalesce(sum(total_bytes), 0) \
         FROM agent_context_session WHERE provider = ?1",
        [provider],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let neural_embedded_chunks: i64 = c.query_row(
        "SELECT count(*) FROM agent_context_vec v \
         JOIN agent_context_chunk ch ON ch.id = v.chunk_id \
         WHERE ch.provider = ?1",
        [provider],
        |r| r.get(0),
    )?;
    let byte_ratio = if max_bytes > 0 { used_bytes as f64 / max_bytes as f64 } else { 0.0 };
    let chunk_ratio = if max_chunks > 0 { chunk_count as f64 / max_chunks as f64 } else { 0.0 };
    Ok(AgentQuotaUsage {
        provider: provider.to_owned(),
        session_count: session_count.max(0) as u32,
        chunk_count: chunk_count.max(0) as u32,
        used_bytes: used_bytes.max(0) as f64,
        max_bytes: max_bytes as f64,
        max_chunks: max_chunks.max(0) as u32,
        usage_ratio: byte_ratio.max(chunk_ratio).clamp(0.0, 1.0),
        neural_embedded_chunks: neural_embedded_chunks.max(0) as u32,
    })
}

fn reconcile_touched_sessions_tx(c: &Connection, touched: &HashSet<(String, String)>) -> StoreResult<()> {
    for (pk, tid) in touched {
        let (rem_bytes, rem_chunks): (i64, i64) = c.query_row(
            "SELECT coalesce(sum(byte_len), 0), count(*) \
             FROM agent_context_chunk WHERE project_key = ?1 AND task_id = ?2",
            params![pk, tid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if rem_chunks == 0 {
            c.execute(
                "DELETE FROM agent_context_session WHERE project_key = ?1 AND task_id = ?2",
                params![pk, tid],
            )?;
        } else {
            c.execute(
                "UPDATE agent_context_session SET total_bytes = ?1, chunk_count = ?2 \
                 WHERE project_key = ?3 AND task_id = ?4",
                params![rem_bytes, rem_chunks as i32, pk, tid],
            )?;
        }
    }
    Ok(())
}

/// Automatically trims oldest context for `provider` until both byte and chunk quotas hold:
/// 1. When multiple sessions exist, caps oversized single sessions so one huge session cannot
///    starve or wipe out other sessions across projects (dropping `tool`/`thought` first).
/// 2. Trims low-priority `tool`/`thought` chunks from oldest sessions before deleting whole sessions,
///    preserving `user`/`assistant` turns across all sessions.
/// 3. Evicts oldest whole sessions strictly by `updated_ms ASC` (never letting an older session
///    evict newer sessions), keeping at least the newest session.
/// 4. If the remaining session(s) still exceed quota, trims oldest non-initial chunks while
///    preserving `seq = 0`, `user`/`assistant` turns, and newest turns.
fn enforce_provider_quota_tx(c: &Connection, provider: &str) -> StoreResult<()> {
    let (max_bytes, max_chunks) = provider_quota_tx(c, provider)?;
    let max_chunks_i64 = max_chunks as i64;
    let (mut used_bytes, mut used_chunks): (i64, i64) = c.query_row(
        "SELECT coalesce(sum(byte_len), 0), count(*) FROM agent_context_chunk WHERE provider = ?1",
        [provider],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
        return Ok(());
    }

    let mut touched_sessions: HashSet<(String, String)> = HashSet::new();

    // 0) Prevent a single oversized session from monopolizing the provider quota when multiple
    //    sessions exist: trim any session exceeding 50% of quota (dropping tool/thought first).
    let session_count: i64 = c.query_row(
        "SELECT count(*) FROM agent_context_session WHERE provider = ?1",
        [provider],
        |r| r.get(0),
    )?;
    if session_count > 1 {
        let fair_chunks = (max_chunks_i64 / 2).max(1);
        let fair_bytes = (max_bytes / 2).max(1);
        let mut oversized: Vec<(String, String, i64, i64)> = Vec::new();
        {
            let mut stmt = c.prepare(
                "SELECT project_key, task_id, total_bytes, chunk_count::BIGINT \
                 FROM agent_context_session \
                 WHERE provider = ?1 AND (chunk_count > ?2 OR total_bytes > ?3) \
                 ORDER BY updated_ms ASC, created_ms ASC, task_id ASC",
            )?;
            for row in stmt.query_map(params![provider, fair_chunks, fair_bytes], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })? {
                oversized.push(row?);
            }
        }
        for (pk, tid, mut sess_bytes, mut sess_chunks) in oversized {
            if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
                break;
            }
            let mut victims: Vec<(i64, i64)> = Vec::new();
            {
                let mut stmt = c.prepare(
                    "SELECT id, byte_len FROM agent_context_chunk \
                     WHERE project_key = ?1 AND task_id = ?2 \
                     ORDER BY CASE WHEN seq = 0 THEN 2 WHEN role IN ('tool', 'thought') THEN 0 ELSE 1 END ASC, \
                              seq ASC, id ASC",
                )?;
                for row in stmt.query_map(params![pk, tid], |r| Ok((r.get(0)?, r.get(1)?)))? {
                    victims.push(row?);
                }
            }
            for (chunk_id, byte_len) in victims {
                if (used_bytes <= max_bytes && used_chunks <= max_chunks_i64)
                    || (sess_bytes <= fair_bytes && sess_chunks <= fair_chunks)
                    || sess_chunks <= 1
                {
                    break;
                }
                c.execute("DELETE FROM agent_context_vec WHERE chunk_id = ?1", [chunk_id])?;
                c.execute("DELETE FROM agent_context_chunk WHERE id = ?1", [chunk_id])?;
                used_bytes = (used_bytes - byte_len).max(0);
                used_chunks = (used_chunks - 1).max(0);
                sess_bytes = (sess_bytes - byte_len).max(0);
                sess_chunks = (sess_chunks - 1).max(0);
                touched_sessions.insert((pk.clone(), tid.clone()));
            }
        }
        reconcile_touched_sessions_tx(c, &touched_sessions)?;
        touched_sessions.clear();
    }

    if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
        return Ok(());
    }

    // 1) Trim low-priority tool/thought chunks from oldest sessions first so core user/assistant
    //    conversation turns across all sessions remain searchable under quota pressure.
    {
        let mut noisy_victims: Vec<(i64, String, String, i64)> = Vec::new();
        {
            let mut stmt = c.prepare(
                "SELECT ch.id, ch.project_key, ch.task_id, ch.byte_len \
                 FROM agent_context_chunk ch \
                 JOIN agent_context_session s ON s.project_key = ch.project_key AND s.task_id = ch.task_id \
                 WHERE ch.provider = ?1 AND ch.role IN ('tool', 'thought') AND ch.seq > 0 \
                 ORDER BY s.updated_ms ASC, s.created_ms ASC, ch.seq ASC, ch.id ASC",
            )?;
            for row in stmt.query_map([provider], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))? {
                noisy_victims.push(row?);
            }
        }
        for (chunk_id, pk, tid, byte_len) in noisy_victims {
            if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
                break;
            }
            c.execute("DELETE FROM agent_context_vec WHERE chunk_id = ?1", [chunk_id])?;
            c.execute("DELETE FROM agent_context_chunk WHERE id = ?1", [chunk_id])?;
            used_bytes = (used_bytes - byte_len).max(0);
            used_chunks = (used_chunks - 1).max(0);
            touched_sessions.insert((pk, tid));
        }
        reconcile_touched_sessions_tx(c, &touched_sessions)?;
        touched_sessions.clear();
    }

    if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
        return Ok(());
    }

    // 2) Evict oldest whole sessions strictly by updated_ms ASC, always preserving at least
    //    the newest session so an older backfill can never wipe out newer conversations.
    let mut sessions_oldest_first: Vec<(String, String, i64, i32)> = Vec::new();
    {
        let mut stmt = c.prepare(
            "SELECT project_key, task_id, total_bytes, chunk_count \
             FROM agent_context_session \
             WHERE provider = ?1 \
             ORDER BY updated_ms ASC, created_ms ASC, task_id ASC",
        )?;
        for row in stmt.query_map([provider], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))? {
            sessions_oldest_first.push(row?);
        }
    }

    let evictable = sessions_oldest_first.len().saturating_sub(1);
    for (pk, tid, sess_bytes, sess_chunks) in sessions_oldest_first.into_iter().take(evictable) {
        if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
            break;
        }
        delete_session_chunks_tx(c, &pk, &tid)?;
        c.execute(
            "DELETE FROM agent_context_session WHERE project_key = ?1 AND task_id = ?2",
            params![pk, tid],
        )?;
        used_bytes = (used_bytes - sess_bytes).max(0);
        used_chunks = (used_chunks - sess_chunks as i64).max(0);
    }

    if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
        return Ok(());
    }

    // 3) If still over quota (e.g., a single huge active session), drop oldest chunks first
    //    while prioritizing preservation of seq = 0 (initial goal), user/assistant turns, and newest turns.
    let mut victim_chunks: Vec<(i64, String, String, i64)> = Vec::new();
    {
        let mut stmt = c.prepare(
            "SELECT id, project_key, task_id, byte_len \
             FROM agent_context_chunk \
             WHERE provider = ?1 \
             ORDER BY CASE WHEN seq = 0 THEN 2 WHEN role IN ('tool', 'thought') THEN 0 ELSE 1 END ASC, \
                      seq ASC, id ASC",
        )?;
        for row in stmt.query_map([provider], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))? {
            victim_chunks.push(row?);
        }
    }

    for (chunk_id, pk, tid, byte_len) in victim_chunks {
        if used_bytes <= max_bytes && used_chunks <= max_chunks_i64 {
            break;
        }
        c.execute("DELETE FROM agent_context_vec WHERE chunk_id = ?1", [chunk_id])?;
        c.execute("DELETE FROM agent_context_chunk WHERE id = ?1", [chunk_id])?;
        used_bytes = (used_bytes - byte_len).max(0);
        used_chunks = (used_chunks - 1).max(0);
        touched_sessions.insert((pk, tid));
    }

    reconcile_touched_sessions_tx(c, &touched_sessions)?;
    Ok(())
}

fn ensure_local_hnsw(c: &Connection, has_vss: bool) -> bool {
    if !has_vss {
        return false;
    }
    let ready = c
        .query_row("SELECT value FROM agent_context_state WHERE key = 'hnsw_local'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .is_some();
    if ready {
        return true;
    }
    let count: i64 = c.query_row("SELECT count(*) FROM agent_context_chunk", [], |r| r.get(0)).unwrap_or(0);
    // HNSW overhead only pays off when there are enough rows; small corpora are sub-millisecond with exact cosine.
    if count < 500 {
        return false;
    }
    let build = (|| -> StoreResult<()> {
        c.execute_batch("DROP TABLE IF EXISTS agent_ctx_hnsw_local;")?;
        c.execute_batch(&format!(
            "CREATE TEMP TABLE agent_ctx_hnsw_local AS \
             SELECT id AS chunk_id, local_vec::FLOAT[{LOCAL_VEC_DIM}] AS vec \
             FROM agent_context_chunk WHERE local_norm > 0; \
             CREATE INDEX agent_ctx_hnsw_local_idx ON agent_ctx_hnsw_local USING HNSW(vec) WITH(metric='cosine');"
        ))?;
        c.execute("INSERT OR REPLACE INTO agent_context_state (key, value) VALUES ('hnsw_local', 'ready')", [])?;
        Ok(())
    })();
    build.is_ok()
}

fn recent_sessions(c: &Connection, filter: &ContextSearchFilter, limit: usize) -> StoreResult<Vec<ContextSearchHit>> {
    let mut conds: Vec<String> = Vec::new();
    let mut args: Vec<String> = Vec::new();
    if let Some(pk) = filter.project_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push(pk.to_owned());
        conds.push(format!("s.project_key = ?{}", args.len()));
    }
    if let Some(p) = filter.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push(p.to_owned());
        conds.push(format!("s.provider = ?{}", args.len()));
    }
    let role_join = if let Some(role) = filter.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push(role.to_owned());
        format!("AND ch.role = ?{}", args.len())
    } else {
        String::new()
    };
    let where_clause = if conds.is_empty() { String::new() } else { format!("WHERE {}", conds.join(" AND ")) };
    let sql = format!(
        "SELECT s.project_key, s.project_name, s.project_root, s.task_id, s.provider, \
                s.title, s.model, s.status, s.created_ms, s.updated_ms, \
                coalesce(latest.recorded_ms, s.updated_ms), \
                coalesce(latest.role, 'summary'), \
                coalesce(latest.text, s.title) \
         FROM agent_context_session s \
         LEFT JOIN ( \
             SELECT project_key, task_id, role, text, recorded_ms, \
                    row_number() OVER (PARTITION BY project_key, task_id ORDER BY recorded_ms DESC, seq DESC) AS rn \
             FROM agent_context_chunk ch \
             WHERE 1=1 {role_join} \
         ) latest ON latest.project_key = s.project_key AND latest.task_id = s.task_id AND latest.rn = 1 \
         {where_clause} \
         ORDER BY s.updated_ms DESC \
         LIMIT {limit}"
    );
    let mut stmt = c.prepare(&sql)?;
    let refs: Vec<&dyn duckdb::ToSql> = args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
    let rows = stmt.query_map(refs.as_slice(), |r| {
        let raw_text: String = r.get(12)?;
        let (snippet, highlights) = build_snippet(&raw_text, "");
        Ok(ContextSearchHit {
            project_key: r.get(0)?,
            project_name: r.get(1)?,
            project_root: r.get(2)?,
            task_id: r.get(3)?,
            provider: r.get(4)?,
            title: r.get(5)?,
            model: r.get(6)?,
            status: r.get(7)?,
            created_ms: r.get(8)?,
            updated_ms: r.get(9)?,
            matched_ms: r.get(10)?,
            matched_role: r.get(11)?,
            snippet,
            highlights,
            score: 1.0,
            vector_score: 0.0,
            via: ContextSearchMode::default(),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn hybrid_search(
    c: &Connection,
    has_vss: bool,
    query: &str,
    neural_query_vec: Option<&[f32]>,
    filter: &ContextSearchFilter,
    limit: usize,
) -> StoreResult<Vec<ContextSearchHit>> {
    let tokens = cjk_tokens(query);
    let (local_qvec, local_qnorm) = embed_local_text(query);

    let mut filter_conds: Vec<String> = Vec::new();
    let mut filter_vals: Vec<String> = Vec::new();
    if let Some(pk) = filter.project_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        filter_vals.push(pk.to_owned());
        filter_conds.push(format!("ch.project_key = ?{}", filter_vals.len()));
    }
    if let Some(p) = filter.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        filter_vals.push(p.to_owned());
        filter_conds.push(format!("ch.provider = ?{}", filter_vals.len()));
    }
    if let Some(r) = filter.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        filter_vals.push(r.to_owned());
        filter_conds.push(format!("ch.role = ?{}", filter_vals.len()));
    }

    // 1) Neural vector retrieval (when Gateway embeddings are populated and query_vec is provided).
    let mut neural_ranked: Vec<(i64, f64)> = Vec::new();
    if let Some(qvec) = neural_query_vec.filter(|v| !v.is_empty() && v.iter().all(|n| n.is_finite())) {
        let qnorm: f64 = qvec.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>().sqrt();
        if qnorm > 0.0 {
            let dim = qvec.len() as i32;
            let literal = vec_to_sql_literal(qvec);
            let mut sql_args: Vec<String> = filter_vals.clone();
            let vec_idx = sql_args.len() + 1;
            sql_args.push(literal);
            let mut conds = filter_conds.clone();
            conds.push(format!("v.dim = {dim}"));
            conds.push("v.norm > 0".to_owned());
            let where_sql = conds.join(" AND ");
            let sql = format!(
                "SELECT v.chunk_id, (list_inner_product(v.vec, ?{vec_idx}::FLOAT[]) / (v.norm * {qnorm}))::DOUBLE AS sim \
                 FROM agent_context_vec v \
                 JOIN agent_context_chunk ch ON ch.id = v.chunk_id \
                 WHERE {where_sql} \
                 ORDER BY sim DESC LIMIT {CANDIDATES}"
            );
            let mut stmt = c.prepare(&sql)?;
            let refs: Vec<&dyn duckdb::ToSql> = sql_args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
            for row in stmt.query_map(refs.as_slice(), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))? {
                let (id, sim) = row?;
                if sim.is_finite() && sim > 0.15 {
                    neural_ranked.push((id, sim));
                }
            }
        }
    }

    // 2) Built-in local DuckDB vector similarity (HNSW when vss active & large, else exact DuckDB cosine).
    let mut local_ranked: Vec<(i64, f64)> = Vec::new();
    if local_qnorm > 0.0 {
        let literal = vec_to_sql_literal(&local_qvec);
        let used_hnsw = filter_conds.is_empty() && ensure_local_hnsw(c, has_vss);
        let rows_res: StoreResult<Vec<(i64, f64)>> = if used_hnsw {
            let sql = format!(
                "SELECT chunk_id, (1.0 - array_cosine_distance(vec, ?1::FLOAT[{LOCAL_VEC_DIM}]))::DOUBLE AS sim \
                 FROM agent_ctx_hnsw_local \
                 ORDER BY array_cosine_distance(vec, ?1::FLOAT[{LOCAL_VEC_DIM}]) ASC LIMIT {CANDIDATES}"
            );
            let mut stmt = c.prepare(&sql)?;
            let mapped = stmt.query_map([&literal], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?;
            Ok(mapped.collect::<Result<Vec<_>, _>>()?)
        } else {
            let mut sql_args: Vec<String> = filter_vals.clone();
            let vec_idx = sql_args.len() + 1;
            sql_args.push(literal);
            let mut conds = filter_conds.clone();
            conds.push("ch.local_norm > 0".to_owned());
            let where_sql = conds.join(" AND ");
            let sql = format!(
                "SELECT ch.id, (list_inner_product(ch.local_vec, ?{vec_idx}::FLOAT[]) / (ch.local_norm * {local_qnorm}))::DOUBLE AS sim \
                 FROM agent_context_chunk ch \
                 WHERE {where_sql} \
                 ORDER BY sim DESC LIMIT {CANDIDATES}"
            );
            let mut stmt = c.prepare(&sql)?;
            let refs: Vec<&dyn duckdb::ToSql> = sql_args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
            let mapped = stmt.query_map(refs.as_slice(), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?;
            Ok(mapped.collect::<Result<Vec<_>, _>>()?)
        };
        if let Ok(rows) = rows_res {
            for (id, sim) in rows {
                if sim.is_finite() && sim >= 0.08 {
                    local_ranked.push((id, sim));
                }
            }
        }
    }

    // 3) Lexical match over raw text (exact phrase) & tokenized chunks (handles code identifiers & CJK terms).
    let mut exact_ranked: Vec<i64> = Vec::new();
    {
        let escaped_query = query.replace(['%', '_'], "");
        if !escaped_query.is_empty() {
            let mut sql_args: Vec<String> = filter_vals.clone();
            sql_args.push(format!("%{escaped_query}%"));
            let like_idx = sql_args.len();
            let mut conds = filter_conds.clone();
            conds.push(format!("ch.text ILIKE ?{like_idx}"));
            let sql = format!(
                "SELECT ch.id FROM agent_context_chunk ch WHERE {} ORDER BY ch.recorded_ms DESC LIMIT {CANDIDATES}",
                conds.join(" AND ")
            );
            let mut stmt = c.prepare(&sql)?;
            let refs: Vec<&dyn duckdb::ToSql> = sql_args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
            exact_ranked = stmt.query_map(refs.as_slice(), |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
        }
    }

    let mut lexical_ranked: Vec<i64> = Vec::new();
    let mut lexical_partial = false;
    let terms: Vec<String> = tokens
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .take(8)
        .map(|t| format!("%{}%", t.replace(['%', '_'], "")))
        .collect();
    if !terms.is_empty() {
        let mut sql_args: Vec<String> = filter_vals.clone();
        let mut conds = filter_conds.clone();
        let mut or_terms = Vec::new();
        for term in &terms {
            sql_args.push(term.clone());
            or_terms.push(format!("ch.tokens ILIKE ?{}", sql_args.len()));
        }
        // Prefer chunks matching all terms; fall back to ranked partial overlap with minimum coverage.
        let all_cond = or_terms.join(" AND ");
        conds.push(format!("({all_cond})"));
        let sql = format!(
            "SELECT ch.id FROM agent_context_chunk ch WHERE {} ORDER BY ch.recorded_ms DESC LIMIT {CANDIDATES}",
            conds.join(" AND ")
        );
        let mut stmt = c.prepare(&sql)?;
        let refs: Vec<&dyn duckdb::ToSql> = sql_args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
        lexical_ranked = stmt.query_map(refs.as_slice(), |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;

        if lexical_ranked.is_empty() && exact_ranked.is_empty() && terms.len() > 1 {
            // Avoid noisy 1-bigram coincidences on longer multi-term queries (e.g. 5 CJK bigrams).
            let min_required = if terms.len() >= 4 { 2 } else { 1 };
            let match_score = or_terms
                .iter()
                .map(|cond| format!("CASE WHEN {cond} THEN 1 ELSE 0 END"))
                .collect::<Vec<_>>()
                .join(" + ");
            let mut any_conds = filter_conds.clone();
            any_conds.push(format!("({match_score}) >= {min_required}"));
            let sql_any = format!(
                "SELECT ch.id FROM agent_context_chunk ch WHERE {} \
                 ORDER BY ({match_score}) DESC, ch.recorded_ms DESC LIMIT {CANDIDATES}",
                any_conds.join(" AND ")
            );
            let mut stmt_any = c.prepare(&sql_any)?;
            lexical_ranked =
                stmt_any.query_map(refs.as_slice(), |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
            lexical_partial = true;
        }
    }

    // 4) Fuzzy match on session title, agent provider, and project name.
    let fuzzy_ranked: Vec<i64> = {
        let mut sql_args: Vec<String> = filter_vals.clone();
        let q_idx = sql_args.len() + 1;
        sql_args.push(query.to_lowercase());
        let like_idx = sql_args.len() + 1;
        sql_args.push(format!("%{}%", query.to_lowercase().replace(['%', '_'], "")));
        let extra = if filter_conds.is_empty() {
            String::new()
        } else {
            format!("AND {}", filter_conds.join(" AND "))
        };
        let sql = format!(
            "SELECT ch.id FROM agent_context_chunk ch \
             JOIN agent_context_session s ON s.project_key = ch.project_key AND s.task_id = ch.task_id \
             WHERE ( \
                 lower(s.title) LIKE ?{like_idx} \
                 OR lower(s.project_name) LIKE ?{like_idx} \
                 OR lower(s.provider) LIKE ?{like_idx} \
                 OR jaro_winkler_similarity(lower(s.title), ?{q_idx}) >= 0.80 \
                 OR jaro_winkler_similarity(lower(s.project_name), ?{q_idx}) >= 0.82 \
                 OR jaro_winkler_similarity(lower(s.provider), ?{q_idx}) >= 0.82 \
             ) {extra} \
             ORDER BY greatest( \
                 jaro_winkler_similarity(lower(s.title), ?{q_idx}), \
                 jaro_winkler_similarity(lower(s.project_name), ?{q_idx}), \
                 jaro_winkler_similarity(lower(s.provider), ?{q_idx}) \
             ) DESC, ch.recorded_ms DESC \
             LIMIT 30"
        );
        let mut stmt = c.prepare(&sql)?;
        let refs: Vec<&dyn duckdb::ToSql> = sql_args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
        stmt.query_map(refs.as_slice(), |r| r.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?
    };

    // Fuse candidates via RRF while keeping highest cosine similarity score per chunk.
    let mut fused: HashMap<i64, (f64, f64, ContextSearchMode)> = HashMap::new();
    for (rank, (id, sim)) in neural_ranked.iter().enumerate() {
        let e = fused.entry(*id).or_default();
        e.0 += 1.4 / (RRF_K + rank as f64 + 1.0);
        e.1 = e.1.max(*sim);
        e.2.neural = true;
        e.2.vector = true;
    }
    for (rank, (id, sim)) in local_ranked.iter().enumerate() {
        let e = fused.entry(*id).or_default();
        e.0 += 1.0 / (RRF_K + rank as f64 + 1.0);
        e.1 = e.1.max(*sim);
        e.2.vector = true;
    }
    for (rank, id) in exact_ranked.iter().enumerate() {
        let e = fused.entry(*id).or_default();
        e.0 += 1.3 / (RRF_K + rank as f64 + 1.0);
        e.2.lexical = true;
    }
    let lexical_weight = if lexical_partial { 0.45 } else { 0.95 };
    for (rank, id) in lexical_ranked.iter().enumerate() {
        let e = fused.entry(*id).or_default();
        e.0 += lexical_weight / (RRF_K + rank as f64 + 1.0);
        e.2.lexical = true;
    }
    for (rank, id) in fuzzy_ranked.iter().enumerate() {
        let e = fused.entry(*id).or_default();
        e.0 += 0.7 / (RRF_K + rank as f64 + 1.0);
        e.2.fuzzy = true;
    }

    if fused.is_empty() {
        return Ok(Vec::new());
    }

    let mut ordered: Vec<(i64, f64, f64, ContextSearchMode)> =
        fused.into_iter().map(|(id, (score, vsim, via))| (id, score, vsim, via)).collect();
    ordered.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.2.total_cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));

    let ids_json = serde_json::to_string(&ordered.iter().map(|(id, ..)| *id).collect::<Vec<_>>())?;
    let mut stmt = c.prepare(
        "SELECT ch.id, s.project_key, s.project_name, s.project_root, s.task_id, s.provider, \
                s.title, s.model, s.status, s.created_ms, s.updated_ms, \
                ch.recorded_ms, ch.role, ch.text \
         FROM agent_context_chunk ch \
         JOIN agent_context_session s ON s.project_key = ch.project_key AND s.task_id = ch.task_id \
         WHERE ch.id IN (SELECT unnest(?1::BIGINT[]))",
    )?;

    type HydratedRow =
        (String, String, String, String, String, String, Option<String>, String, f64, f64, f64, String, String);
    let mut hydrated: HashMap<i64, HydratedRow> = stmt
        .query_map([ids_json], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                (
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                ),
            ))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;

    let now = now_ms();
    let mut seen_sessions: HashSet<(String, String)> = HashSet::new();
    let mut hits = Vec::new();

    for (chunk_id, rrf_score, vector_score, via) in ordered {
        let Some((
            project_key,
            project_name,
            project_root,
            task_id,
            provider,
            title,
            model,
            status,
            created_ms,
            updated_ms,
            matched_ms,
            matched_role,
            text,
        )) = hydrated.remove(&chunk_id)
        else {
            continue;
        };
        if !seen_sessions.insert((project_key.clone(), task_id.clone())) {
            continue;
        }
        // Subtle recency tie-breaker (recent active sessions rank gently higher on equal relevance).
        let age_days = ((now - updated_ms) / 86_400_000.0).max(0.0);
        let recency = 1.0 + 0.08 / (1.0 + age_days / 7.0);
        let final_score = rrf_score * recency;
        let (snippet, highlights) = build_snippet(&text, query);

        hits.push(ContextSearchHit {
            project_key,
            project_name,
            project_root,
            task_id,
            provider,
            title,
            model,
            status,
            created_ms,
            updated_ms,
            matched_ms,
            matched_role,
            snippet,
            highlights,
            score: final_score,
            vector_score: vector_score.clamp(0.0, 1.0),
            via,
        });
    }

    hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| b.updated_ms.total_cmp(&a.updated_ms)));
    hits.truncate(limit);
    Ok(hits)
}

/// Deterministic 256-dim signed feature-hashing embedding supporting CJK bigrams/unigrams,
/// identifier splitting (camelCase / snake_case), and character 3-grams.
pub fn embed_local_text(text: &str) -> (Vec<f32>, f32) {
    let mut vec = vec![0.0f32; LOCAL_VEC_DIM];
    let mut cjk_run: Vec<char> = Vec::new();
    let mut word_buf = String::new();

    let flush_cjk = |run: &mut Vec<char>, out: &mut [f32]| {
        if run.is_empty() {
            return;
        }
        for &c in run.iter() {
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            add_feature(out, b"cu:", s.as_bytes(), 1.0);
        }
        for pair in run.windows(2) {
            let mut s = String::with_capacity(8);
            s.push(pair[0]);
            s.push(pair[1]);
            add_feature(out, b"cb:", s.as_bytes(), 1.6);
        }
        if run.len() >= 3 {
            for tri in run.windows(3) {
                let mut s = String::with_capacity(12);
                s.push(tri[0]);
                s.push(tri[1]);
                s.push(tri[2]);
                add_feature(out, b"ct:", s.as_bytes(), 1.2);
            }
        }
        run.clear();
    };

    let flush_word = |buf: &mut String, out: &mut [f32]| {
        if buf.is_empty() {
            return;
        }
        for sub in split_identifier(buf) {
            if sub.len() < 2 {
                continue;
            }
            add_feature(out, b"w:", sub.as_bytes(), 1.8);
            let chars: Vec<char> = sub.chars().collect();
            if chars.len() >= 3 {
                for tri in chars.windows(3) {
                    let s: String = tri.iter().collect();
                    add_feature(out, b"g3:", s.as_bytes(), 0.65);
                }
            }
        }
        buf.clear();
    };

    for c in text.chars() {
        if is_cjk(c) {
            flush_word(&mut word_buf, &mut vec);
            cjk_run.push(c);
        } else if c.is_alphanumeric() || c == '_' {
            flush_cjk(&mut cjk_run, &mut vec);
            word_buf.push(c);
        } else {
            flush_cjk(&mut cjk_run, &mut vec);
            flush_word(&mut word_buf, &mut vec);
        }
    }
    flush_cjk(&mut cjk_run, &mut vec);
    flush_word(&mut word_buf, &mut vec);

    let norm_sq: f32 = vec.iter().map(|v| v * v).sum();
    if norm_sq <= f32::EPSILON {
        return (vec, 0.0);
    }
    let norm = norm_sq.sqrt();
    for v in &mut vec {
        *v /= norm;
    }
    (vec, 1.0)
}

fn add_feature(out: &mut [f32], prefix: &[u8], bytes: &[u8], weight: f32) {
    let mut hasher = blake3::Hasher::new();
    hasher.update(prefix);
    hasher.update(bytes);
    let hash = hasher.finalize();
    let b = hash.as_bytes();
    let idx = (u16::from_le_bytes([b[0], b[1]]) as usize) % out.len();
    let sign = if (b[2] & 1) == 0 { 1.0f32 } else { -1.0f32 };
    out[idx] += sign * weight;
}

fn split_identifier(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;
    for c in raw.chars() {
        if c == '_' {
            if !current.is_empty() {
                parts.push(std::mem::take(&mut current).to_ascii_lowercase());
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !current.is_empty() {
            parts.push(std::mem::take(&mut current).to_ascii_lowercase());
        }
        prev_lower = c.is_lowercase();
        current.push(c);
    }
    if !current.is_empty() {
        parts.push(current.to_ascii_lowercase());
    }
    parts
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}')
}

pub(crate) fn cjk_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = Vec::new();
    let flush = |run: &mut Vec<char>, out: &mut String| {
        if run.len() == 1 {
            out.push(' ');
            out.push(run[0]);
            out.push(' ');
        } else {
            for pair in run.windows(2) {
                out.push(' ');
                out.push(pair[0]);
                out.push(pair[1]);
            }
            out.push(' ');
        }
        run.clear();
    };
    for c in text.chars() {
        if is_cjk(c) {
            run.push(c);
        } else {
            if !run.is_empty() {
                flush(&mut run, &mut out);
            }
            out.push(c);
        }
    }
    if !run.is_empty() {
        flush(&mut run, &mut out);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn vec_to_sql_literal(vec: &[f32]) -> String {
    let mut s = String::with_capacity(vec.len() * 8 + 2);
    s.push('[');
    for (i, v) in vec.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        use std::fmt::Write;
        let _ = write!(s, "{v:.6}");
    }
    s.push(']');
    s
}

fn build_snippet(text: &str, query: &str) -> (String, Vec<(u32, u32)>) {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let max_len = 200usize;
    if chars.is_empty() {
        return (String::new(), Vec::new());
    }

    let raw_terms: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    // Find best window center around the first matched term; fall back to CJK bigrams when
    // an unspaced CJK query matched partially across the text.
    let lower_flat = flat.to_lowercase();
    let mut first_char_match: Option<usize> = None;
    let mut highlight_terms: Vec<String> = Vec::new();
    for term in &raw_terms {
        if let Some(byte_idx) = lower_flat.find(term.as_str()) {
            let char_idx = lower_flat[..byte_idx].chars().count();
            first_char_match = Some(first_char_match.map_or(char_idx, |prev| prev.min(char_idx)));
            highlight_terms.push(term.clone());
        } else if term.chars().any(is_cjk) {
            for tok in cjk_tokens(term).split_whitespace() {
                if tok.chars().count() < 2 {
                    continue;
                }
                let lower_tok = tok.to_lowercase();
                if let Some(byte_idx) = lower_flat.find(lower_tok.as_str()) {
                    let char_idx = lower_flat[..byte_idx].chars().count();
                    first_char_match = Some(first_char_match.map_or(char_idx, |prev| prev.min(char_idx)));
                    if !highlight_terms.contains(&lower_tok) {
                        highlight_terms.push(lower_tok);
                    }
                }
            }
        }
    }

    let start = if chars.len() <= max_len {
        0
    } else if let Some(hit) = first_char_match {
        hit.saturating_sub(60).min(chars.len().saturating_sub(max_len))
    } else {
        0
    };
    let end = (start + max_len).min(chars.len());
    let mut snippet = String::new();
    let prefix_offset = if start > 0 {
        snippet.push('…');
        1u32
    } else {
        0u32
    };
    snippet.extend(chars[start..end].iter());
    if end < chars.len() {
        snippet.push('…');
    }

    let mut highlights: Vec<(u32, u32)> = Vec::new();
    if !highlight_terms.is_empty() {
        let lower_snip = snippet.to_lowercase();
        let snip_chars: Vec<char> = lower_snip.chars().collect();
        for term in &highlight_terms {
            let tchars: Vec<char> = term.chars().collect();
            if tchars.is_empty() || tchars.len() > snip_chars.len() {
                continue;
            }
            let mut i = prefix_offset as usize;
            while i + tchars.len() <= snip_chars.len() {
                if snip_chars[i..i + tchars.len()] == tchars[..] {
                    highlights.push((i as u32, (i + tchars.len()) as u32));
                    i += tchars.len();
                } else {
                    i += 1;
                }
            }
        }
        highlights.sort_unstable();
        highlights.dedup();
    }

    (snippet, highlights)
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session(
        project_key: &str,
        project_name: &str,
        task_id: &str,
        provider: &str,
        title: &str,
        updated_ms: f64,
        entries: Vec<(&str, &str)>,
    ) -> SessionContextInput {
        SessionContextInput {
            project_key: project_key.to_owned(),
            project_name: project_name.to_owned(),
            project_root: format!("/ws/{project_name}"),
            task_id: task_id.to_owned(),
            provider: provider.to_owned(),
            title: title.to_owned(),
            model: Some("claude-sonnet".to_owned()),
            status: "ready".to_owned(),
            created_ms: updated_ms - 1000.0,
            updated_ms,
            entries: entries
                .into_iter()
                .enumerate()
                .map(|(i, (role, text))| ContextEntryInput {
                    role: role.to_owned(),
                    text: text.to_owned(),
                    recorded_ms: updated_ms - 500.0 + (i as f64 * 10.0),
                })
                .collect(),
        }
    }

    #[test]
    fn shares_context_across_projects_and_ranks_cjk_and_english_vectors() {
        let store = crate::memory_agent_context();
        let repo = AgentContextRepo::new(store);

        let proj_a = sample_session(
            "proj-a",
            "payments-api",
            "t-pay",
            "claude-acp",
            "Stripe webhook idempotency",
            10_000.0,
            vec![
                ("user", "Fix duplicate Stripe webhook retry handling in Salvo router"),
                ("assistant", "Added idempotency key lookup in DuckDB before applying charge mutations."),
            ],
        );
        let proj_b = sample_session(
            "proj-b",
            "thoughtworks-ui",
            "t-ui",
            "codex",
            "多智能体向量检索弹窗",
            20_000.0,
            vec![
                ("user", "实现跨项目窗口的智能体上下文向量搜索弹窗，支持快捷键快速切换"),
                ("assistant", "已经在 DuckDB 中存储对话向量，支持检索后自动聚焦目标项目窗口。"),
            ],
        );

        assert!(repo.upsert_session(&proj_a).unwrap());
        assert!(repo.upsert_session(&proj_b).unwrap());
        // Unchanged session skips rewrite.
        assert!(!repo.upsert_session(&proj_b).unwrap());

        // CJK vector search finds project B from anywhere.
        let hits = repo.search("向量搜索 跨项目窗口切换", None, &ContextSearchFilter::default(), 10).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].project_key, "proj-b");
        assert_eq!(hits[0].task_id, "t-ui");
        assert_eq!(hits[0].provider, "codex");
        assert!(hits[0].via.vector);

        // English vector search finds project A.
        let hits_en = repo.search("webhook idempotency salvo", None, &ContextSearchFilter::default(), 10).unwrap();
        assert!(!hits_en.is_empty());
        assert_eq!(hits_en[0].project_key, "proj-a");
        assert_eq!(hits_en[0].task_id, "t-pay");
        assert_eq!(hits_en[0].provider, "claude-acp");

        // Empty query returns recent sessions newest-first.
        let recent = repo.search("", None, &ContextSearchFilter::default(), 10).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].task_id, "t-ui");
        assert_eq!(recent[1].task_id, "t-pay");
    }

    #[test]
    fn enforces_per_agent_storage_quota_automatically() {
        let store = crate::memory_agent_context();
        let repo = AgentContextRepo::new(store);

        // Set a small quota for claude-acp (64 KiB, 20 chunks).
        repo.set_provider_quota("claude-acp", MIN_MAX_BYTES_PER_AGENT, MIN_MAX_CHUNKS_PER_AGENT).unwrap();

        // Insert 30 sessions for claude-acp (each ~2.5 KiB, 3 chunks -> 90 chunks, ~75 KiB).
        let big_text = "alpha beta gamma delta epsilon zeta ".repeat(80); // ~2880 bytes -> 3 chunks
        for i in 0..30u32 {
            let s = sample_session(
                "proj-a",
                "app-a",
                &format!("t-{i:02}"),
                "claude-acp",
                &format!("Session {i}"),
                1_000.0 + i as f64 * 100.0,
                vec![("user", &big_text)],
            );
            repo.upsert_session(&s).unwrap();
        }
        // Also insert a session for a different provider (codex) to verify isolation.
        let codex_s = sample_session(
            "proj-b",
            "app-b",
            "codex-1",
            "codex",
            "Codex task",
            500.0,
            vec![("user", "independent quota for codex")],
        );
        repo.upsert_session(&codex_s).unwrap();

        let stats = repo.stats().unwrap();
        let claude = stats.agents.iter().find(|a| a.provider == "claude-acp").unwrap();
        assert!(claude.chunk_count <= MIN_MAX_CHUNKS_PER_AGENT as u32);
        assert!(claude.used_bytes <= MIN_MAX_BYTES_PER_AGENT as f64);

        // Newest claude session survived; oldest sessions were evicted; codex was untouched.
        let remaining = repo
            .search("", None, &ContextSearchFilter { provider: Some("claude-acp".into()), ..Default::default() }, 50)
            .unwrap();
        assert!(remaining.iter().any(|h| h.task_id == "t-29"));
        assert!(!remaining.iter().any(|h| h.task_id == "t-00"));

        let codex = stats.agents.iter().find(|a| a.provider == "codex").unwrap();
        assert_eq!(codex.session_count, 1);
    }

    #[test]
    fn archive_and_delete_purge_context_storage_and_reconcile_cleans_stale() {
        let store = crate::memory_agent_context();
        let repo = AgentContextRepo::new(store);

        repo.upsert_session(&sample_session(
            "proj-a",
            "alpha",
            "keep-1",
            "claude-acp",
            "Active task",
            1000.0,
            vec![("user", "keep me searchable")],
        ))
        .unwrap();
        repo.upsert_session(&sample_session(
            "proj-a",
            "alpha",
            "archive-1",
            "claude-acp",
            "Archived task",
            2000.0,
            vec![("user", "secret archived context should be purged")],
        ))
        .unwrap();

        // Simulate archiving `archive-1`.
        assert!(repo.delete_session("proj-a", "archive-1").unwrap());
        let hits = repo.search("secret archived context", None, &ContextSearchFilter::default(), 10).unwrap();
        assert!(hits.is_empty());

        // Reconcile removes sessions not in active list.
        let removed = repo.reconcile_project_sessions("proj-a", &[]).unwrap();
        assert_eq!(removed, 1);
        assert_eq!(repo.stats().unwrap().total_chunks, 0);
        assert_eq!(repo.stats().unwrap().total_sessions, 0);
    }

    #[test]
    fn supports_neural_embedding_vectors_when_configured() {
        let store = crate::memory_agent_context();
        let repo = AgentContextRepo::new(store);
        repo.upsert_session(&sample_session(
            "proj-a",
            "alpha",
            "t1",
            "claude-acp",
            "Auth refactor",
            1000.0,
            vec![("user", "oauth token rotation")],
        ))
        .unwrap();
        repo.upsert_session(&sample_session(
            "proj-b",
            "beta",
            "t2",
            "codex",
            "Shader pipeline",
            1100.0,
            vec![("user", "threejs shadow map")],
        ))
        .unwrap();

        repo.configure_neural_model(Some(("openai/text-embedding-3-small", 4))).unwrap();
        let pending = repo.chunks_without_neural_vectors("openai/text-embedding-3-small", 10).unwrap();
        assert_eq!(pending.len(), 2);

        let mut vecs = Vec::new();
        for (id, text) in pending {
            if text.contains("oauth") {
                vecs.push((id, vec![1.0, 0.0, 0.0, 0.0]));
            } else {
                vecs.push((id, vec![0.0, 1.0, 0.0, 0.0]));
            }
        }
        repo.put_neural_vectors("openai/text-embedding-3-small", &vecs).unwrap();

        // Query with neural vector aligned to t1 even with unrelated lexical query.
        let hits = repo
            .search("unrelated query", Some(&[0.99, 0.01, 0.0, 0.0]), &ContextSearchFilter::default(), 5)
            .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].task_id, "t1");
        assert!(hits[0].via.neural);
    }

    #[test]
    fn older_mega_session_never_evicts_newer_sessions_and_trims_tool_chunks_first() {
        let store = crate::memory_agent_context();
        let repo = AgentContextRepo::new(store);
        // Tight quota (20 chunks) to reproduce cross-project quota pressure.
        repo.set_provider_quota("antigravity", DEFAULT_MAX_BYTES_PER_AGENT, MIN_MAX_CHUNKS_PER_AGENT).unwrap();

        // Newer session in project `toytown` containing the target CJK phrase.
        let newer_toytown = sample_session(
            "proj-toytown",
            "toytown",
            "t-toytown-new",
            "antigravity",
            "Game Scene And Vehicle Fixes",
            20_000.0,
            vec![
                ("user", "修复角色进入建筑脚部下陷问题"),
                ("assistant", "3. 建筑一层地面物理支撑（解决进入建筑脚部下陷），顶面齐平 FLOOR_TOP_Y = 0.15m。"),
            ],
        );
        // Newer session in project `ThoughtWorks`.
        let newer_tw = sample_session(
            "proj-tw",
            "ThoughtWorks",
            "t-tw-new",
            "antigravity",
            "Multi-Agent Vectorized Context Management",
            25_000.0,
            vec![
                ("user", "分析内存占用"),
                ("assistant", "当时物理内存峰值 2.5 GB、常驻 1.6~1.7 GB，定位到 3 个核心占用源头。"),
            ],
        );
        repo.upsert_session(&newer_toytown).unwrap();
        repo.upsert_session(&newer_tw).unwrap();

        // Backfill an OLDER mega-session (> 20 chunks of noisy tool logs + core user/assistant turns).
        let mut mega_entries: Vec<(&str, &str)> = vec![("user", "Comic style shader upgrade")];
        for _ in 0..25 {
            mega_entries.push(("tool", "Read file and run verification test batch"));
        }
        mega_entries.push(("assistant", "Completed comic style shader upgrade."));
        let older_mega = sample_session(
            "proj-toytown",
            "toytown",
            "t-toytown-old-mega",
            "antigravity",
            "Comic Style Transfer Upgrade",
            5_000.0,
            mega_entries,
        );
        repo.upsert_session(&older_mega).unwrap();

        let stats = repo.stats().unwrap();
        let ag = stats.agents.iter().find(|a| a.provider == "antigravity").unwrap();
        assert!(ag.chunk_count <= MIN_MAX_CHUNKS_PER_AGENT as u32);

        // Newer sessions across both projects MUST survive, and exact CJK search finds `toytown` first.
        let hits = repo.search("地面物理支撑", None, &ContextSearchFilter::default(), 10).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].task_id, "t-toytown-new");
        assert_eq!(hits[0].project_name, "toytown");
        assert!(hits[0].via.lexical);
        assert!(!hits[0].highlights.is_empty());
        // The unrelated session with only "物理" must NOT be flagged as a lexical match.
        if let Some(tw_hit) = hits.iter().find(|h| h.task_id == "t-tw-new") {
            assert!(!tw_hit.via.lexical);
        }

        // Core assistant turn of the older mega-session was preserved while its tool chunks were trimmed.
        let mega_hits = repo.search("comic style shader upgrade", None, &ContextSearchFilter::default(), 10).unwrap();
        assert!(mega_hits.iter().any(|h| h.task_id == "t-toytown-old-mega"));
    }

    #[test]
    fn snippet_highlights_partial_cjk_bigrams_when_full_phrase_is_split() {
        let text = "这里是前置无关说明。".repeat(25) + "为可进入建筑添加地板与地面的物理碰撞支撑，防止脚部下陷。";
        let (snippet, highlights) = build_snippet(&text, "地面物理支撑");
        assert!(snippet.contains("地面"));
        assert!(snippet.contains("物理"));
        assert!(!highlights.is_empty());
    }
}
