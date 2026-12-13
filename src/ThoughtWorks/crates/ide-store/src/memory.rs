//! Tiered cross-window shared agent memory repository backed by dedicated DuckDB (`memory.duckdb`).
//!
//! Designed for large-scale, long-horizon multi-agent memory with:
//! - Three explicit abstraction tiers (`l1` episodic/factual, `l2` cross-verified patterns,
//!   `l3` durable anti-overfitting principles & mental models),
//! - Full source literature provenance (`source_refs`: chat sessions, LLM Wiki pages, files, web),
//! - Bidirectional cross-tier lineage edges (`memory_lineage`: L1 -> L2 -> L3),
//! - Built-in 256-dim CJK + English local vector embeddings + tokenized lexical index in DuckDB,
//! - Adaptive intent-aware tier weighting (`Strategic` / `Diagnostic` / `Balanced`) with
//!   anti-overfitting confidence and evidence calibration for general agents.

use crate::agent_context::{cjk_tokens, embed_local_text, vec_to_sql_literal};
use crate::{Store, StoreResult};
use duckdb::{Connection, OptionalExt, params};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};

/// Dedicated cross-window tiered shared memory DuckDB file in the data directory.
pub const MEMORY_DB: &str = "memory.duckdb";

/// Sentinel `project_key` for memories shared globally across all projects.
pub const GLOBAL_PROJECT_KEY: &str = "__global__";

pub const TIER_L1: &str = "l1";
pub const TIER_L2: &str = "l2";
pub const TIER_L3: &str = "l3";

pub fn normalize_tier(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "l3" | "3" | "deep" | "principle" | "principles" => TIER_L3,
        "l2" | "2" | "mid" | "middle" | "pattern" | "patterns" => TIER_L2,
        _ => TIER_L1,
    }
}

pub fn tier_rank(raw: &str) -> u8 {
    match normalize_tier(raw) {
        TIER_L3 => 3,
        TIER_L2 => 2,
        _ => 1,
    }
}

/// Strips any redundant leading `qa_` prefix(es) (case-insensitive) from a memory key,
/// returning the original trimmed key if stripping would leave it empty.
pub fn strip_qa_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut cur = trimmed;
    loop {
        let mut chars = cur.chars();
        let Some(c1) = chars.next() else { break };
        let Some(c2) = chars.next() else { break };
        let Some(c3) = chars.next() else { break };
        if c1.eq_ignore_ascii_case(&'q') && c2.eq_ignore_ascii_case(&'a') && c3 == '_' {
            let rest = chars.as_str().trim_start_matches('_');
            if rest.is_empty() {
                break;
            }
            cur = rest;
        } else {
            break;
        }
    }
    cur.to_owned()
}

/// A reference to an original source document (chat session, wiki page, workspace file, web URL, or memory).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MemorySourceRef {
    /// `"session"` | `"wiki"` | `"file"` | `"web"` | `"memory"`
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub project_key: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub recorded_ms: Option<f64>,
}

fn default_relation() -> String {
    "distilled_from".to_owned()
}

fn default_weight() -> f64 {
    1.0
}

/// A directed lineage reference connecting a higher-tier memory to an upstream lower-tier memory.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MemoryLineageRef {
    #[serde(default)]
    pub project_key: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default = "default_relation")]
    pub relation: String,
    #[serde(default = "default_weight")]
    pub weight: f64,
}

/// Summary statistics of the tiered DuckDB memory store.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct MemoryTierStats {
    pub total: u32,
    pub l1_count: u32,
    pub l2_count: u32,
    pub l3_count: u32,
    pub lineage_edges: u32,
    pub source_refs_total: u32,
    pub avg_confidence_l1: f64,
    pub avg_confidence_l2: f64,
    pub avg_confidence_l3: f64,
}

/// Query intent detected for adaptive tier-weighted agent retrieval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MemoryQueryIntent {
    /// Architecture, design, principles, conventions, strategy -> boosts L3 & L2.
    Strategic,
    /// Concrete bugs, errors, stack traces, file paths, specific commands -> boosts L1 & linked L2.
    Diagnostic,
    /// General mixed coding queries -> balanced L3/L2/L1 weighting.
    Balanced,
}

impl MemoryQueryIntent {
    pub fn tier_weights(self) -> (f64, f64, f64) {
        match self {
            Self::Strategic => (0.85, 1.25, 1.55),
            Self::Diagnostic => (1.40, 1.18, 0.90),
            Self::Balanced => (1.00, 1.20, 1.32),
        }
    }

    pub fn weight_for(self, tier: &str) -> f64 {
        let (w1, w2, w3) = self.tier_weights();
        match normalize_tier(tier) {
            TIER_L3 => w3,
            TIER_L2 => w2,
            _ => w1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Strategic => "strategic",
            Self::Diagnostic => "diagnostic",
            Self::Balanced => "balanced",
        }
    }
}

pub fn classify_query_intent(query: &str) -> MemoryQueryIntent {
    let lower = query.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return MemoryQueryIntent::Balanced;
    }

    const STRATEGIC_MARKERS: &[&str] = &[
        "architecture",
        "design",
        "principle",
        "convention",
        "guideline",
        "pattern",
        "strategy",
        "best practice",
        "tradeoff",
        "philosophy",
        "rule",
        "standard",
        "policy",
        "workflow",
        "架构",
        "原则",
        "设计",
        "规范",
        "策略",
        "模式",
        "范式",
        "最佳实践",
        "方案",
        "权衡",
        "准则",
        "方法论",
        "抽象",
        "总结",
    ];
    const DIAGNOSTIC_MARKERS: &[&str] = &[
        "error",
        "bug",
        "crash",
        "panic",
        "exception",
        "stack",
        "trace",
        "fix",
        "failed",
        "failure",
        "timeout",
        "oom",
        "port",
        "command",
        "line",
        ".rs",
        ".ts",
        ".tsx",
        ".js",
        ".py",
        ".sql",
        "报错",
        "崩溃",
        "排查",
        "修复",
        "异常",
        "日志",
        "定位",
        "失败",
        "超时",
        "内存",
        "闪退",
        "卡顿",
        "为什么",
    ];

    let strategic_hits = STRATEGIC_MARKERS.iter().filter(|m| lower.contains(**m)).count();
    let diagnostic_hits = DIAGNOSTIC_MARKERS.iter().filter(|m| lower.contains(**m)).count();

    if strategic_hits > diagnostic_hits {
        MemoryQueryIntent::Strategic
    } else if diagnostic_hits > strategic_hits {
        MemoryQueryIntent::Diagnostic
    } else {
        MemoryQueryIntent::Balanced
    }
}

pub const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        "
CREATE TABLE agent_memory (
    project_key VARCHAR NOT NULL,
    project_name VARCHAR NOT NULL,
    project_root VARCHAR NOT NULL,
    mem_key VARCHAR NOT NULL,
    content VARCHAR NOT NULL,
    tags JSON NOT NULL,
    origin VARCHAR NOT NULL DEFAULT 'auto',
    author VARCHAR NOT NULL DEFAULT 'agent',
    updated_ms BIGINT NOT NULL,
    PRIMARY KEY (project_key, mem_key)
);
CREATE INDEX idx_agent_memory_updated ON agent_memory (updated_ms DESC);
CREATE INDEX idx_agent_memory_author ON agent_memory (author);
",
    ),
    (
        2,
        "
ALTER TABLE agent_memory ADD COLUMN tier VARCHAR DEFAULT 'l1';
ALTER TABLE agent_memory ADD COLUMN confidence DOUBLE DEFAULT 0.75;
ALTER TABLE agent_memory ADD COLUMN evidence_count INTEGER DEFAULT 1;
ALTER TABLE agent_memory ADD COLUMN generalizability VARCHAR DEFAULT '';
ALTER TABLE agent_memory ADD COLUMN source_refs JSON DEFAULT '[]';
ALTER TABLE agent_memory ADD COLUMN parent_refs JSON DEFAULT '[]';
ALTER TABLE agent_memory ADD COLUMN tokens VARCHAR DEFAULT '';
ALTER TABLE agent_memory ADD COLUMN local_vec FLOAT[];
ALTER TABLE agent_memory ADD COLUMN local_norm FLOAT DEFAULT 0.0;
ALTER TABLE agent_memory ADD COLUMN distilled_ms BIGINT DEFAULT 0;
CREATE INDEX idx_agent_memory_tier ON agent_memory (tier, updated_ms DESC);

CREATE TABLE memory_lineage (
    child_project_key VARCHAR NOT NULL,
    child_key VARCHAR NOT NULL,
    child_tier VARCHAR NOT NULL,
    parent_project_key VARCHAR NOT NULL,
    parent_key VARCHAR NOT NULL,
    parent_tier VARCHAR NOT NULL,
    relation VARCHAR NOT NULL DEFAULT 'distilled_from',
    weight DOUBLE NOT NULL DEFAULT 1.0,
    created_ms BIGINT NOT NULL,
    PRIMARY KEY (child_project_key, child_key, parent_project_key, parent_key)
);
CREATE INDEX idx_memory_lineage_parent ON memory_lineage (parent_project_key, parent_key);
CREATE INDEX idx_memory_lineage_child ON memory_lineage (child_project_key, child_key);

CREATE TABLE memory_state (
    key VARCHAR PRIMARY KEY,
    value VARCHAR NOT NULL
);
",
    ),
];

#[derive(Clone, Debug, PartialEq)]
pub struct AgentMemoryRow {
    pub project_key: String,
    pub project_name: String,
    pub project_root: String,
    pub key: String,
    pub content: String,
    pub tags: Vec<String>,
    pub origin: String,
    pub author: String,
    pub updated_ms: i64,
    pub tier: String,
    pub confidence: f64,
    pub evidence_count: i32,
    pub generalizability: String,
    pub source_refs: Vec<MemorySourceRef>,
    pub parent_refs: Vec<MemoryLineageRef>,
    pub distilled_ms: i64,
}

impl AgentMemoryRow {
    pub fn with_defaults(
        project_key: String,
        project_name: String,
        project_root: String,
        key: String,
        content: String,
        tags: Vec<String>,
        origin: String,
        author: String,
        updated_ms: i64,
    ) -> Self {
        Self {
            project_key,
            project_name,
            project_root,
            key,
            content,
            tags,
            origin,
            author,
            updated_ms,
            tier: TIER_L1.to_owned(),
            confidence: 0.75,
            evidence_count: 1,
            generalizability: String::new(),
            source_refs: Vec::new(),
            parent_refs: Vec::new(),
            distilled_ms: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ScoredMemoryRow {
    pub row: AgentMemoryRow,
    pub score: f64,
    pub tier_weight: f64,
    pub intent: MemoryQueryIntent,
}

const SELECT_COLUMNS: &str = "\
    project_key, project_name, project_root, mem_key, content, CAST(tags AS VARCHAR), \
    origin, author, updated_ms, \
    coalesce(tier, 'l1'), \
    coalesce(confidence, 0.75), \
    coalesce(evidence_count, 1), \
    coalesce(generalizability, ''), \
    coalesce(CAST(source_refs AS VARCHAR), '[]'), \
    coalesce(CAST(parent_refs AS VARCHAR), '[]'), \
    coalesce(distilled_ms, 0)";

#[derive(Clone)]
pub struct MemoryRepo {
    store: Store,
}

impl MemoryRepo {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn is_persistent(&self) -> bool {
        self.store.is_persistent()
    }

    /// One-time idempotent migration of legacy rows from `thoughtworks.duckdb` (`agent_memory`)
    /// into another store, computing vectors & CJK tokens along the way.
    pub fn migrate_from_app_store(&self, app_store: &Store) -> StoreResult<usize> {
        self.migrate_from_legacy_store(app_store, "migrated_from_app_v1")
    }

    /// One-time idempotent migration of `agent_memory` rows from a legacy store (`source_store`)
    /// into `self`, guarded by `marker_key` in `memory_state`.
    pub fn migrate_from_legacy_store(&self, source_store: &Store, marker_key: &str) -> StoreResult<usize> {
        let already = self.store.with(|conn| {
            let marker: Option<String> = conn
                .query_row("SELECT value FROM memory_state WHERE key = ?1", [marker_key], |r| r.get(0))
                .optional()?;
            Ok(marker.is_some())
        })?;
        if already {
            return Ok(0);
        }

        let legacy_rows: Vec<AgentMemoryRow> = source_store
            .with(|conn| {
                let exists: i64 = conn.query_row(
                    "SELECT count(*) FROM duckdb_tables() WHERE table_name = 'agent_memory'",
                    [],
                    |r| r.get(0),
                )?;
                if exists == 0 {
                    return Ok(Vec::new());
                }
                let has_tier: i64 = conn.query_row(
                    "SELECT count(*) FROM duckdb_columns() WHERE table_name = 'agent_memory' AND column_name = 'tier'",
                    [],
                    |r| r.get(0),
                )?;
                if has_tier > 0 {
                    let mut stmt = conn.prepare(&format!(
                        "SELECT {SELECT_COLUMNS} FROM agent_memory ORDER BY updated_ms ASC"
                    ))?;
                    collect_rows(stmt.query([])?)
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT project_key, project_name, project_root, mem_key, content, CAST(tags AS VARCHAR), \
                                origin, author, updated_ms \
                         FROM agent_memory ORDER BY updated_ms ASC",
                    )?;
                    let mut rows = stmt.query([])?;
                    let mut out = Vec::new();
                    while let Some(r) = rows.next()? {
                        let tags_raw: String = r.get(5)?;
                        let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
                        out.push(AgentMemoryRow::with_defaults(
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            tags,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ));
                    }
                    Ok(out)
                }
            })
            .unwrap_or_default();

        self.store.transaction(|conn| {
            let mut imported = 0usize;
            for row in &legacy_rows {
                let exists: i64 = conn.query_row(
                    "SELECT count(*) FROM agent_memory WHERE project_key = ?1 AND lower(mem_key) = lower(?2)",
                    params![row.project_key, row.key],
                    |r| r.get(0),
                )?;
                if exists == 0 {
                    upsert_tx(conn, row, None)?;
                    imported += 1;
                }
            }
            conn.execute(
                "INSERT OR REPLACE INTO memory_state (key, value) VALUES (?1, ?2)",
                params![marker_key, imported.to_string()],
            )?;
            Ok(imported)
        })
    }

    /// One-time idempotent migration that strips redundant leading `qa_` prefixes from existing L1
    /// memory keys while atomically updating downstream `parent_refs` and `memory_lineage` edges.
    pub fn migrate_strip_l1_qa_prefixes(&self) -> StoreResult<usize> {
        const MARKER_KEY: &str = "strip_l1_qa_prefix_v1";
        let already = self.store.with(|conn| {
            let marker: Option<String> = conn
                .query_row("SELECT value FROM memory_state WHERE key = ?1", [MARKER_KEY], |r| r.get(0))
                .optional()?;
            Ok(marker.is_some())
        })?;
        if already {
            return Ok(0);
        }

        self.store.transaction(|conn| {
            let marker: Option<String> = conn
                .query_row("SELECT value FROM memory_state WHERE key = ?1", [MARKER_KEY], |r| r.get(0))
                .optional()?;
            if marker.is_some() {
                return Ok(0);
            }

            let all_rows = {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SELECT_COLUMNS} FROM agent_memory ORDER BY updated_ms DESC, mem_key ASC"
                ))?;
                collect_rows(stmt.query([])?)?
            };

            let mut existing_keys: HashSet<(String, String)> = all_rows
                .iter()
                .map(|r| (r.project_key.clone(), r.key.to_ascii_lowercase()))
                .collect();
            let mut renamed_map: HashMap<(String, String), String> = HashMap::new();
            let mut renamed_count = 0usize;

            for row in &all_rows {
                if normalize_tier(&row.tier) != TIER_L1 {
                    continue;
                }
                let stripped = strip_qa_prefix(&row.key);
                if stripped.is_empty() || stripped.eq_ignore_ascii_case(&row.key) {
                    continue;
                }
                let new_lookup = (row.project_key.clone(), stripped.to_ascii_lowercase());
                if existing_keys.contains(&new_lookup) {
                    continue;
                }
                let old_key = row.key.clone();
                let mut updated = row.clone();
                updated.key = stripped.clone();

                // Drop any pre-existing duplicate lineage edge pointing to `stripped` for the same child
                // so `upsert_tx`'s `UPDATE memory_lineage SET parent_key = ?3` never hits a PK collision.
                let colliding_children: Vec<(String, String)> = {
                    let mut stmt = conn.prepare(
                        "SELECT child_project_key, child_key FROM memory_lineage \
                         WHERE parent_project_key = ?1 AND lower(parent_key) = lower(?2)",
                    )?;
                    stmt.query_map(params![row.project_key, stripped], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                };
                for (cpk, ckey) in colliding_children {
                    conn.execute(
                        "DELETE FROM memory_lineage \
                         WHERE child_project_key = ?1 AND lower(child_key) = lower(?2) \
                           AND parent_project_key = ?3 AND lower(parent_key) = lower(?4)",
                        params![cpk, ckey, row.project_key, old_key],
                    )?;
                }

                upsert_tx(conn, &updated, Some(&old_key))?;
                existing_keys.remove(&(row.project_key.clone(), old_key.to_ascii_lowercase()));
                existing_keys.insert(new_lookup);
                renamed_map.insert((row.project_key.clone(), old_key.to_ascii_lowercase()), stripped);
                renamed_count += 1;
            }

            if !renamed_map.is_empty() {
                for row in &all_rows {
                    if row.parent_refs.is_empty() {
                        continue;
                    }
                    let mut changed = false;
                    let mut updated_parents = Vec::with_capacity(row.parent_refs.len());
                    for p in &row.parent_refs {
                        let ref_pk = if p.project_key.trim().is_empty() {
                            row.project_key.clone()
                        } else {
                            p.project_key.trim().to_owned()
                        };
                        let lookup = (ref_pk, p.key.trim().to_ascii_lowercase());
                        if let Some(new_parent_key) = renamed_map.get(&lookup) {
                            let mut np = p.clone();
                            np.key = new_parent_key.clone();
                            updated_parents.push(np);
                            changed = true;
                        } else {
                            updated_parents.push(p.clone());
                        }
                    }
                    if changed {
                        let mut updated_child = row.clone();
                        if let Some(new_self_key) =
                            renamed_map.get(&(row.project_key.clone(), row.key.to_ascii_lowercase()))
                        {
                            updated_child.key = new_self_key.clone();
                        }
                        updated_child.parent_refs = updated_parents;
                        upsert_tx(conn, &updated_child, None)?;
                    }
                }
            }

            conn.execute(
                "INSERT OR REPLACE INTO memory_state (key, value) VALUES (?1, ?2)",
                params![MARKER_KEY, renamed_count.to_string()],
            )?;
            Ok(renamed_count)
        })
    }

    /// Lists memory rows sorted newest first. When `project_key` is `Some`, returns rows
    /// for that project (and optionally global rows when `include_global` is true).
    pub fn list(&self, project_key: Option<&str>, include_global: bool) -> StoreResult<Vec<AgentMemoryRow>> {
        self.store.with(|conn| match project_key {
            Some(pk) if include_global && pk != GLOBAL_PROJECT_KEY => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SELECT_COLUMNS} FROM agent_memory \
                     WHERE project_key = ?1 OR project_key = ?2 \
                     ORDER BY updated_ms DESC, mem_key ASC"
                ))?;
                collect_rows(stmt.query(params![pk, GLOBAL_PROJECT_KEY])?)
            }
            Some(pk) => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SELECT_COLUMNS} FROM agent_memory \
                     WHERE project_key = ?1 \
                     ORDER BY updated_ms DESC, mem_key ASC"
                ))?;
                collect_rows(stmt.query(params![pk])?)
            }
            None => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SELECT_COLUMNS} FROM agent_memory \
                     ORDER BY updated_ms DESC, mem_key ASC"
                ))?;
                collect_rows(stmt.query([])?)
            }
        })
    }

    /// Lists memories of a specific tier (`l1`, `l2`, or `l3`), newest first.
    pub fn list_by_tier(
        &self,
        tier: &str,
        project_key: Option<&str>,
        include_global: bool,
        limit: usize,
    ) -> StoreResult<Vec<AgentMemoryRow>> {
        let tier = normalize_tier(tier);
        let lim = limit.clamp(1, 500) as i64;
        self.store.with(|conn| match project_key {
            Some(pk) if include_global && pk != GLOBAL_PROJECT_KEY => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SELECT_COLUMNS} FROM agent_memory \
                     WHERE coalesce(tier, 'l1') = ?1 AND (project_key = ?2 OR project_key = ?3) \
                     ORDER BY updated_ms DESC, mem_key ASC LIMIT ?4"
                ))?;
                collect_rows(stmt.query(params![tier, pk, GLOBAL_PROJECT_KEY, lim])?)
            }
            Some(pk) => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SELECT_COLUMNS} FROM agent_memory \
                     WHERE coalesce(tier, 'l1') = ?1 AND project_key = ?2 \
                     ORDER BY updated_ms DESC, mem_key ASC LIMIT ?3"
                ))?;
                collect_rows(stmt.query(params![tier, pk, lim])?)
            }
            None => {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {SELECT_COLUMNS} FROM agent_memory \
                     WHERE coalesce(tier, 'l1') = ?1 \
                     ORDER BY updated_ms DESC, mem_key ASC LIMIT ?2"
                ))?;
                collect_rows(stmt.query(params![tier, lim])?)
            }
        })
    }

    /// Returns `source_tier` memories that have not yet been distilled into `target_tier`
    /// (or have been updated since the latest distillation into `target_tier`).
    pub fn list_promotion_candidates(
        &self,
        source_tier: &str,
        target_tier: &str,
        project_key: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<AgentMemoryRow>> {
        let src = normalize_tier(source_tier);
        let dst = normalize_tier(target_tier);
        let lim = limit.clamp(1, 200) as i64;
        self.store.with(|conn| {
            let (where_proj, has_proj) = match project_key.filter(|s| !s.trim().is_empty()) {
                Some(_) => (" AND (m.project_key = ?3 OR m.project_key = '__global__')", true),
                None => ("", false),
            };
            let sql = format!(
                "SELECT m.project_key, m.project_name, m.project_root, m.mem_key, m.content, \
                        CAST(m.tags AS VARCHAR), m.origin, m.author, m.updated_ms, \
                        coalesce(m.tier, 'l1'), coalesce(m.confidence, 0.75), \
                        coalesce(m.evidence_count, 1), coalesce(m.generalizability, ''), \
                        coalesce(CAST(m.source_refs AS VARCHAR), '[]'), \
                        coalesce(CAST(m.parent_refs AS VARCHAR), '[]'), \
                        coalesce(m.distilled_ms, 0) \
                 FROM agent_memory m \
                 WHERE coalesce(m.tier, 'l1') = ?1 {where_proj} \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM memory_lineage l \
                       JOIN agent_memory c \
                         ON c.project_key = l.child_project_key AND lower(c.mem_key) = lower(l.child_key) \
                       WHERE l.parent_project_key = m.project_key \
                         AND lower(l.parent_key) = lower(m.mem_key) \
                         AND l.child_tier = ?2 \
                         AND c.updated_ms >= m.updated_ms \
                   ) \
                 ORDER BY m.updated_ms DESC, m.mem_key ASC LIMIT {lim}"
            );
            let mut stmt = conn.prepare(&sql)?;
            if has_proj {
                collect_rows(stmt.query(params![src, dst, project_key.unwrap()])?)
            } else {
                collect_rows(stmt.query(params![src, dst])?)
            }
        })
    }

    /// Returns a map of `(parent_project_key, parent_key_lower) -> Vec<MemoryLineageRef>` for downstream children.
    pub fn list_all_lineage(&self) -> StoreResult<Vec<(String, String, String, MemoryLineageRef)>> {
        self.store.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT child_project_key, child_key, child_tier, \
                        parent_project_key, parent_key, parent_tier, relation, weight \
                 FROM memory_lineage ORDER BY created_ms DESC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                out.push((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    MemoryLineageRef {
                        project_key: r.get(3)?,
                        key: r.get(4)?,
                        tier: r.get(5)?,
                        relation: r.get(6)?,
                        weight: r.get(7)?,
                    },
                ));
            }
            Ok(out)
        })
    }

    /// Returns aggregate counts and confidence averages across L1/L2/L3 tiers.
    pub fn stats(&self) -> StoreResult<MemoryTierStats> {
        self.store.with(|conn| {
            let mut stats = MemoryTierStats::default();
            let mut stmt = conn.prepare(
                "SELECT coalesce(tier, 'l1') AS t, count(*), coalesce(avg(coalesce(confidence, 0.75)), 0.0), \
                        coalesce(sum(json_array_length(coalesce(source_refs, '[]'))), 0) \
                 FROM agent_memory GROUP BY t",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let tier: String = r.get(0)?;
                let count: i64 = r.get(1)?;
                let avg_conf: f64 = r.get(2)?;
                let refs_cnt: i64 = r.get(3)?;
                stats.total += count.max(0) as u32;
                stats.source_refs_total += refs_cnt.max(0) as u32;
                match normalize_tier(&tier) {
                    TIER_L1 => {
                        stats.l1_count = count.max(0) as u32;
                        stats.avg_confidence_l1 = avg_conf;
                    }
                    TIER_L2 => {
                        stats.l2_count = count.max(0) as u32;
                        stats.avg_confidence_l2 = avg_conf;
                    }
                    TIER_L3 => {
                        stats.l3_count = count.max(0) as u32;
                        stats.avg_confidence_l3 = avg_conf;
                    }
                    _ => {}
                }
            }
            let edges: i64 = conn.query_row("SELECT count(*) FROM memory_lineage", [], |r| r.get(0))?;
            stats.lineage_edges = edges.max(0) as u32;
            Ok(stats)
        })
    }

    /// Upserts a memory row (case-insensitive key replacement within the same `project_key`,
    /// optionally removing `previous_key` on rename), computes local vectors & CJK tokens,
    /// and synchronizes its `memory_lineage` edges in one transaction.
    pub fn upsert(&self, row: &AgentMemoryRow, previous_key: Option<&str>) -> StoreResult<()> {
        self.store.transaction(|conn| upsert_tx(conn, row, previous_key))
    }

    /// Deletes a memory by `project_key` and case-insensitive `mem_key` along with its lineage edges.
    pub fn delete(&self, project_key: &str, key: &str) -> StoreResult<bool> {
        self.store.transaction(|conn| {
            conn.execute(
                "DELETE FROM memory_lineage \
                 WHERE (child_project_key = ?1 AND lower(child_key) = lower(?2)) \
                    OR (parent_project_key = ?1 AND lower(parent_key) = lower(?2))",
                params![project_key, key],
            )?;
            let removed = conn.execute(
                "DELETE FROM agent_memory WHERE project_key = ?1 AND lower(mem_key) = lower(?2)",
                params![project_key, key],
            )?;
            Ok(removed > 0)
        })
    }

    /// Deletes all memories authored by `author` (case-insensitive) along with their lineage edges,
    /// optionally scoped to one `project_key`.
    pub fn delete_by_author(&self, author: &str, project_key: Option<&str>) -> StoreResult<usize> {
        let author = author.trim();
        if author.is_empty() {
            return Ok(0);
        }
        self.store.transaction(|conn| {
            let targets: Vec<(String, String)> = match project_key {
                Some(pk) => {
                    let mut stmt = conn.prepare(
                        "SELECT project_key, mem_key FROM agent_memory \
                         WHERE project_key = ?1 AND lower(author) = lower(?2)",
                    )?;
                    stmt.query_map(params![pk, author], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                }
                None => {
                    let mut stmt = conn.prepare(
                        "SELECT project_key, mem_key FROM agent_memory WHERE lower(author) = lower(?1)",
                    )?;
                    stmt.query_map([author], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?
                }
            };
            if targets.is_empty() {
                return Ok(0);
            }
            for (pk, key) in &targets {
                conn.execute(
                    "DELETE FROM memory_lineage \
                     WHERE (child_project_key = ?1 AND lower(child_key) = lower(?2)) \
                        OR (parent_project_key = ?1 AND lower(parent_key) = lower(?2))",
                    params![pk, key],
                )?;
                conn.execute(
                    "DELETE FROM agent_memory WHERE project_key = ?1 AND lower(mem_key) = lower(?2)",
                    params![pk, key],
                )?;
            }
            Ok(targets.len())
        })
    }

    /// Imports rows for `project_key` only if no rows exist yet for that project.
    pub fn import_if_empty(&self, project_key: &str, rows: &[AgentMemoryRow]) -> StoreResult<usize> {
        if rows.is_empty() {
            return Ok(0);
        }
        self.store.transaction(|conn| {
            let existing: i64 = conn.query_row(
                "SELECT count(*) FROM agent_memory WHERE project_key = ?1",
                [project_key],
                |r| r.get(0),
            )?;
            if existing > 0 {
                return Ok(0);
            }
            for row in rows {
                upsert_tx(conn, row, None)?;
            }
            Ok(rows.len())
        })
    }

    /// Adaptive tier-weighted hybrid search across DuckDB shared memories.
    ///
    /// Automatically classifies query intent (`Strategic`, `Diagnostic`, or `Balanced`),
    /// fuses DuckDB 256-dim local vector similarity + lexical/CJK bigram overlap + adaptive
    /// L1/L2/L3 tier weights + anti-overfitting confidence/evidence calibration + project locality.
    #[allow(clippy::too_many_arguments)]
    pub fn search_weighted(
        &self,
        query: &str,
        current_project_key: &str,
        tier_filter: Option<&str>,
        tag_filter: Option<&str>,
        author_filter: Option<&str>,
        origin_filter: Option<&str>,
        project_filter: Option<&str>,
        all_projects: bool,
        limit: usize,
    ) -> StoreResult<Vec<ScoredMemoryRow>> {
        let trimmed = query.trim();
        let intent = classify_query_intent(trimmed);
        let limit = limit.clamp(1, 200);
        let norm_tier_filter = tier_filter.map(str::trim).filter(|s| !s.is_empty()).map(normalize_tier);
        let proj_filter = project_filter.map(str::trim).filter(|s| !s.is_empty());

        let (q_vec, q_norm) = if trimmed.is_empty() {
            (Vec::new(), 0.0f32)
        } else {
            embed_local_text(trimmed)
        };
        let q_lower = trimmed.to_ascii_lowercase();
        let q_tokens: Vec<String> = cjk_tokens(trimmed)
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        // Fetch candidate set from DuckDB (fast vector + lexical pre-filter when DB is large,
        // or full filtered list when query is empty).
        let rows_with_sim: Vec<(AgentMemoryRow, f64)> = self.store.with(|conn| {
            let mut conds: Vec<String> = Vec::new();
            let mut args: Vec<String> = Vec::new();

            if !all_projects && proj_filter.is_none() {
                args.push(current_project_key.to_owned());
                let idx1 = args.len();
                args.push(GLOBAL_PROJECT_KEY.to_owned());
                let idx2 = args.len();
                conds.push(format!("(project_key = ?{idx1} OR project_key = ?{idx2})"));
            }
            if let Some(t) = norm_tier_filter {
                args.push(t.to_owned());
                conds.push(format!("coalesce(tier, 'l1') = ?{}", args.len()));
            }
            if let Some(a) = author_filter.map(str::trim).filter(|s| !s.is_empty()) {
                args.push(a.to_owned());
                conds.push(format!("lower(author) = lower(?{})", args.len()));
            }
            if let Some(o) = origin_filter.map(str::trim).filter(|s| !s.is_empty()) {
                args.push(o.to_owned());
                conds.push(format!("lower(origin) = lower(?{})", args.len()));
            }

            let where_sql = if conds.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", conds.join(" AND "))
            };

            if q_norm > 0.0 {
                let literal = vec_to_sql_literal(&q_vec);
                let vec_idx = args.len() + 1;
                args.push(literal);
                let sql = format!(
                    "SELECT {SELECT_COLUMNS}, \
                            CASE WHEN local_norm > 0 AND local_vec IS NOT NULL \
                                 THEN (list_inner_product(local_vec, ?{vec_idx}::FLOAT[]) / (local_norm * {q_norm}))::DOUBLE \
                                 ELSE 0.0 END AS vec_sim \
                     FROM agent_memory {where_sql} \
                     ORDER BY vec_sim DESC, updated_ms DESC LIMIT 400"
                );
                let mut stmt = conn.prepare(&sql)?;
                let refs: Vec<&dyn duckdb::ToSql> = args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
                let mut rows = stmt.query(refs.as_slice())?;
                collect_rows_with_sim(&mut rows)
            } else {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS}, 0.0::DOUBLE AS vec_sim \
                     FROM agent_memory {where_sql} \
                     ORDER BY updated_ms DESC, mem_key ASC LIMIT 400"
                );
                let mut stmt = conn.prepare(&sql)?;
                let refs: Vec<&dyn duckdb::ToSql> = args.iter().map(|s| s as &dyn duckdb::ToSql).collect();
                let mut rows = stmt.query(refs.as_slice())?;
                collect_rows_with_sim(&mut rows)
            }
        })?;

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);

        let mut scored: Vec<ScoredMemoryRow> = Vec::new();
        for (row, db_sim) in rows_with_sim {
            // Apply project & tag filters (case-insensitive, supports project name/root/current/global).
            if let Some(pf) = proj_filter {
                let matches_project = if pf.eq_ignore_ascii_case("current") {
                    row.project_key == current_project_key
                } else if pf.eq_ignore_ascii_case("global") || pf == GLOBAL_PROJECT_KEY {
                    row.project_key == GLOBAL_PROJECT_KEY
                } else {
                    row.project_key.eq_ignore_ascii_case(pf)
                        || row.project_name.eq_ignore_ascii_case(pf)
                        || row.project_root == pf
                };
                if !matches_project {
                    continue;
                }
            }
            if let Some(tag) = tag_filter.map(str::trim).filter(|s| !s.is_empty())
                && !row.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
            {
                continue;
            }

            let tier_weight = intent.weight_for(&row.tier);
            let locality = if row.project_key == current_project_key {
                1.18
            } else if row.project_key == GLOBAL_PROJECT_KEY {
                1.08
            } else {
                0.94
            };
            // Anti-overfitting quality calibration: balances confidence and multi-source evidence.
            let conf = row.confidence.clamp(0.1, 1.0);
            let ev = row.evidence_count.max(1) as f64;
            let quality = (0.55 + 0.45 * conf) * (1.0 + 0.14 * (1.0 + ev).ln().min(2.5));
            let age_days = ((now_ms - row.updated_ms).max(0) as f64) / 86_400_000.0;
            // Higher tiers decay more slowly (L3 principles remain durable over time).
            let half_life_days = match normalize_tier(&row.tier) {
                TIER_L3 => 180.0,
                TIER_L2 => 60.0,
                _ => 21.0,
            };
            let recency = 1.0 + 0.12 / (1.0 + age_days / half_life_days);

            if trimmed.is_empty() {
                let base = tier_weight * quality * locality * recency;
                scored.push(ScoredMemoryRow { row, score: base, tier_weight, intent });
                continue;
            }

            let source_titles = row
                .source_refs
                .iter()
                .map(|s| s.title.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let hay = format!(
                "{} {} {} {} {} {} {} {}",
                row.key.to_ascii_lowercase(),
                row.tags.join(" ").to_ascii_lowercase(),
                row.author.to_ascii_lowercase(),
                row.origin.to_ascii_lowercase(),
                row.project_name.to_ascii_lowercase(),
                row.generalizability.to_ascii_lowercase(),
                source_titles.to_ascii_lowercase(),
                row.content.to_ascii_lowercase()
            );

            let exact_sub = hay.contains(&q_lower);
            let token_hits = q_tokens.iter().filter(|t| hay.contains(t.as_str())).count();
            let token_ratio = if q_tokens.is_empty() {
                0.0
            } else {
                (token_hits as f64) / (q_tokens.len() as f64)
            };
            let vec_sim = if db_sim.is_finite() { db_sim.max(0.0) } else { 0.0 };

            // Require meaningful lexical or semantic match.
            if !exact_sub && token_hits == 0 && vec_sim < 0.14 {
                continue;
            }

            let mut relevance = vec_sim * 0.55 + token_ratio * 0.65;
            if exact_sub {
                relevance += 0.55;
            }
            if row.key.to_ascii_lowercase().contains(&q_lower) {
                relevance += 0.25;
            }

            let final_score = relevance * tier_weight * quality * locality * recency;
            scored.push(ScoredMemoryRow { row, score: final_score, tier_weight, intent });
        }

        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.row.updated_ms.cmp(&a.row.updated_ms))
                .then_with(|| a.row.key.cmp(&b.row.key))
        });
        scored.truncate(limit);
        Ok(scored)
    }
}

fn memory_embedding_payload(row: &AgentMemoryRow) -> (String, String, f32) {
    let source_titles = row
        .source_refs
        .iter()
        .map(|s| s.title.as_str())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let combined = format!(
        "{} {} {} {} {} {}\n{}\n{}",
        row.tier,
        row.project_name,
        row.key,
        row.tags.join(" "),
        row.generalizability,
        source_titles,
        row.content,
        row.author
    );
    let tokens = cjk_tokens(&combined);
    let (vec, norm) = embed_local_text(&combined);
    (tokens, vec_to_sql_literal(&vec), norm)
}

fn upsert_tx(conn: &Connection, row: &AgentMemoryRow, previous_key: Option<&str>) -> StoreResult<()> {
    let tier = normalize_tier(&row.tier);
    let confidence = if row.confidence.is_finite() { row.confidence.clamp(0.05, 1.0) } else { 0.75 };
    let evidence_count = row.evidence_count.max(1);

    if let Some(prev) = previous_key.map(str::trim).filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(&row.key)) {
        conn.execute(
            "DELETE FROM memory_lineage WHERE child_project_key = ?1 AND lower(child_key) = lower(?2)",
            params![row.project_key, prev],
        )?;
        conn.execute(
            "UPDATE memory_lineage SET parent_key = ?3 \
             WHERE parent_project_key = ?1 AND lower(parent_key) = lower(?2)",
            params![row.project_key, prev, row.key],
        )?;
        conn.execute(
            "DELETE FROM agent_memory WHERE project_key = ?1 AND lower(mem_key) = lower(?2)",
            params![row.project_key, prev],
        )?;
    }

    // Enforce case-insensitive key uniqueness within a project.
    conn.execute(
        "DELETE FROM agent_memory WHERE project_key = ?1 AND lower(mem_key) = lower(?2)",
        params![row.project_key, row.key],
    )?;

    let tags_json = serde_json::to_string(&row.tags)?;
    let source_refs_json = serde_json::to_string(&row.source_refs)?;
    let normalized_parents: Vec<MemoryLineageRef> = row
        .parent_refs
        .iter()
        .filter(|p| !p.key.trim().is_empty())
        .map(|p| MemoryLineageRef {
            project_key: if p.project_key.trim().is_empty() {
                row.project_key.clone()
            } else {
                p.project_key.trim().to_owned()
            },
            key: p.key.trim().to_owned(),
            tier: normalize_tier(&p.tier).to_owned(),
            relation: if p.relation.trim().is_empty() {
                default_relation()
            } else {
                p.relation.trim().to_owned()
            },
            weight: if p.weight.is_finite() { p.weight.clamp(0.05, 1.0) } else { 1.0 },
        })
        .collect();
    let parent_refs_json = serde_json::to_string(&normalized_parents)?;
    let (tokens, vec_literal, norm) = memory_embedding_payload(row);

    conn.execute(
        "INSERT INTO agent_memory \
         (project_key, project_name, project_root, mem_key, content, tags, origin, author, updated_ms, \
          tier, confidence, evidence_count, generalizability, source_refs, parent_refs, \
          tokens, local_vec, local_norm, distilled_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17::FLOAT[], ?18, ?19)",
        params![
            row.project_key,
            row.project_name,
            row.project_root,
            row.key,
            row.content,
            tags_json,
            row.origin,
            row.author,
            row.updated_ms,
            tier,
            confidence,
            evidence_count,
            row.generalizability,
            source_refs_json,
            parent_refs_json,
            tokens,
            vec_literal,
            norm,
            row.distilled_ms,
        ],
    )?;

    // Synchronize normalized `memory_lineage` edges for bidirectional graph traversal.
    conn.execute(
        "DELETE FROM memory_lineage WHERE child_project_key = ?1 AND lower(child_key) = lower(?2)",
        params![row.project_key, row.key],
    )?;
    let mut seen_parents: HashSet<(String, String)> = HashSet::new();
    for parent in &normalized_parents {
        let dedup_key = (parent.project_key.clone(), parent.key.to_ascii_lowercase());
        if !seen_parents.insert(dedup_key) {
            continue;
        }
        conn.execute(
            "INSERT OR REPLACE INTO memory_lineage \
             (child_project_key, child_key, child_tier, parent_project_key, parent_key, parent_tier, \
              relation, weight, created_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.project_key,
                row.key,
                tier,
                parent.project_key,
                parent.key,
                parent.tier,
                parent.relation,
                parent.weight,
                row.updated_ms,
            ],
        )?;
    }
    Ok(())
}

fn row_from_duckdb(r: &duckdb::Row<'_>) -> duckdb::Result<AgentMemoryRow> {
    let tags_raw: String = r.get(5)?;
    let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
    let tier_raw: String = r.get(9)?;
    let source_raw: String = r.get(13)?;
    let parent_raw: String = r.get(14)?;
    let source_refs: Vec<MemorySourceRef> = serde_json::from_str(&source_raw).unwrap_or_default();
    let parent_refs: Vec<MemoryLineageRef> = serde_json::from_str(&parent_raw).unwrap_or_default();
    Ok(AgentMemoryRow {
        project_key: r.get(0)?,
        project_name: r.get(1)?,
        project_root: r.get(2)?,
        key: r.get(3)?,
        content: r.get(4)?,
        tags,
        origin: r.get(6)?,
        author: r.get(7)?,
        updated_ms: r.get(8)?,
        tier: normalize_tier(&tier_raw).to_owned(),
        confidence: r.get(10)?,
        evidence_count: r.get(11)?,
        generalizability: r.get(12)?,
        source_refs,
        parent_refs,
        distilled_ms: r.get(15)?,
    })
}

fn collect_rows(mut rows: duckdb::Rows<'_>) -> StoreResult<Vec<AgentMemoryRow>> {
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(row_from_duckdb(r)?);
    }
    Ok(out)
}

fn collect_rows_with_sim(rows: &mut duckdb::Rows<'_>) -> StoreResult<Vec<(AgentMemoryRow, f64)>> {
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let row = row_from_duckdb(r)?;
        let sim: f64 = r.get(16)?;
        out.push((row, sim));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_memories_across_projects_and_isolates_keys_by_project() {
        let store = crate::memory_shared();
        let repo = MemoryRepo::new(store);

        let fe = AgentMemoryRow::with_defaults(
            "proj-fe".into(),
            "frontend".into(),
            "/ws/frontend".into(),
            "style".into(),
            "Use DishUI components".into(),
            vec!["ui".into()],
            "manual".into(),
            "user".into(),
            1000,
        );
        let be = AgentMemoryRow::with_defaults(
            "proj-be".into(),
            "backend".into(),
            "/ws/backend".into(),
            "style".into(),
            "Use Salvo handlers".into(),
            vec!["rust".into()],
            "auto".into(),
            "claude".into(),
            2000,
        );
        repo.upsert(&fe, None).unwrap();
        repo.upsert(&be, None).unwrap();

        let all = repo.list(None, false).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].project_name, "backend");
        assert_eq!(all[0].author, "claude");
        assert_eq!(all[1].project_name, "frontend");
        assert_eq!(all[1].origin, "manual");

        let only_fe = repo.list(Some("proj-fe"), false).unwrap();
        assert_eq!(only_fe.len(), 1);
        assert_eq!(only_fe[0].content, "Use DishUI components");

        let mut renamed = fe.clone();
        renamed.key = "ui_style".into();
        renamed.updated_ms = 3000;
        repo.upsert(&renamed, Some("style")).unwrap();
        assert_eq!(repo.list(Some("proj-fe"), false).unwrap()[0].key, "ui_style");
        assert_eq!(repo.list(Some("proj-be"), false).unwrap()[0].key, "style");

        assert!(repo.delete("proj-be", "STYLE").unwrap());
        assert_eq!(repo.list(None, false).unwrap().len(), 1);
    }

    #[test]
    fn tracks_l1_l2_l3_lineage_and_adaptive_tier_weighted_search() {
        let store = crate::memory_shared();
        let repo = MemoryRepo::new(store);

        let mut l1 = AgentMemoryRow::with_defaults(
            "proj-a".into(),
            "ThoughtWorks".into(),
            "/ws/tw".into(),
            "duckdb_oom_fix".into(),
            "DuckDB OOM error crash when joining metadata in ThoughtReverie; fixed by streaming scan.".into(),
            vec!["duckdb".into(), "bug".into()],
            "auto".into(),
            "thought-reverie".into(),
            1_000,
        );
        l1.tier = TIER_L1.into();
        l1.confidence = 0.85;
        l1.source_refs = vec![MemorySourceRef {
            kind: "session".into(),
            id: "sess-1".into(),
            title: "ThoughtReverie DuckDB Out Of Memory".into(),
            ..Default::default()
        }];

        let mut l2 = AgentMemoryRow::with_defaults(
            "proj-a".into(),
            "ThoughtWorks".into(),
            "/ws/tw".into(),
            "duckdb_bounded_memory_pattern".into(),
            "Pattern: isolate large DuckDB workloads into bounded streaming scans and dedicated stores.".into(),
            vec!["duckdb".into(), "pattern".into()],
            "auto".into(),
            "thought-reverie".into(),
            2_000,
        );
        l2.tier = TIER_L2.into();
        l2.confidence = 0.90;
        l2.evidence_count = 3;
        l2.parent_refs = vec![MemoryLineageRef {
            project_key: "proj-a".into(),
            key: "duckdb_oom_fix".into(),
            tier: TIER_L1.into(),
            relation: "distilled_from".into(),
            weight: 0.92,
        }];

        let mut l3 = AgentMemoryRow::with_defaults(
            GLOBAL_PROJECT_KEY.into(),
            "Global".into(),
            String::new(),
            "storage_architecture_principle".into(),
            "Architecture principle: separate hot operational state from high-growth analytical DuckDB stores with explicit quotas.".into(),
            vec!["architecture".into(), "duckdb".into(), "principle".into()],
            "auto".into(),
            "thought-reverie".into(),
            3_000,
        );
        l3.tier = TIER_L3.into();
        l3.confidence = 0.95;
        l3.evidence_count = 6;
        l3.generalizability = "Applies whenever a subsystem accumulates unbounded logs/memories; not needed for tiny config tables.".into();
        l3.parent_refs = vec![MemoryLineageRef {
            project_key: "proj-a".into(),
            key: "duckdb_bounded_memory_pattern".into(),
            tier: TIER_L2.into(),
            relation: "abstracted_from".into(),
            weight: 0.95,
        }];

        repo.upsert(&l1, None).unwrap();
        repo.upsert(&l2, None).unwrap();
        repo.upsert(&l3, None).unwrap();

        let stats = repo.stats().unwrap();
        assert_eq!(stats.l1_count, 1);
        assert_eq!(stats.l2_count, 1);
        assert_eq!(stats.l3_count, 1);
        assert_eq!(stats.lineage_edges, 2);

        // L1 is already promoted to L2, so promotion candidates for L1->L2 is empty.
        assert!(repo.list_promotion_candidates(TIER_L1, TIER_L2, None, 20).unwrap().is_empty());

        // Strategic architecture query boosts L3 to rank #1.
        let strategic = repo
            .search_weighted("DuckDB architecture principle", "proj-a", None, None, None, None, None, true, 10)
            .unwrap();
        assert!(!strategic.is_empty());
        assert_eq!(strategic[0].intent, MemoryQueryIntent::Strategic);
        assert_eq!(strategic[0].row.key, "storage_architecture_principle");

        // Concrete bug/error diagnostic query boosts L1 to rank #1.
        let diag = repo
            .search_weighted("DuckDB OOM error crash fix", "proj-a", None, None, None, None, None, true, 10)
            .unwrap();
        assert!(!diag.is_empty());
        assert_eq!(diag[0].intent, MemoryQueryIntent::Diagnostic);
        assert_eq!(diag[0].row.key, "duckdb_oom_fix");
    }

    #[test]
    fn migrates_legacy_rows_from_app_store_once() {
        // Simulate a pre-v13 legacy thoughtworks.duckdb that still contained `agent_memory`.
        let legacy_migrations: Vec<_> = crate::APP_MIGRATIONS.iter().copied().filter(|(v, _)| *v < 13).collect();
        let app = Store::memory(&legacy_migrations, false).unwrap();
        let app_repo = MemoryRepo::new(app.clone());
        let old = AgentMemoryRow::with_defaults(
            "proj-x".into(),
            "legacy-app".into(),
            "/ws/legacy".into(),
            "legacy_rule".into(),
            "Always run pnpm typecheck".into(),
            vec!["build".into()],
            "manual".into(),
            "user".into(),
            1234,
        );
        app_repo.upsert(&old, None).unwrap();

        let dedicated = MemoryRepo::new(crate::memory_shared());
        assert_eq!(dedicated.migrate_from_app_store(&app).unwrap(), 1);
        assert_eq!(dedicated.migrate_from_app_store(&app).unwrap(), 0);
        let rows = dedicated.list(None, false).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "legacy_rule");
        assert_eq!(rows[0].tier, TIER_L1);
    }

    #[test]
    fn strip_qa_prefix_handles_edge_cases() {
        assert_eq!(strip_qa_prefix("qa_fastapi_sqlalchemy"), "fastapi_sqlalchemy");
        assert_eq!(strip_qa_prefix("QA_FastAPI_Session"), "FastAPI_Session");
        assert_eq!(strip_qa_prefix("qa_qa__nested_key"), "nested_key");
        assert_eq!(strip_qa_prefix("quality_assurance"), "quality_assurance");
        assert_eq!(strip_qa_prefix("qa_"), "qa_");
        assert_eq!(strip_qa_prefix("qa"), "qa");
        assert_eq!(strip_qa_prefix("中文记忆"), "中文记忆");
    }

    #[test]
    fn migrates_l1_qa_prefixes_and_updates_lineage_once() {
        let repo = MemoryRepo::new(crate::memory_shared());

        let l1 = AgentMemoryRow::with_defaults(
            GLOBAL_PROJECT_KEY.into(),
            "Global".into(),
            String::new(),
            "qa_rust_tokio_async_fs".into(),
            "Q: How to avoid blocking?\n\nA: Use tokio::fs.".into(),
            vec!["rust".into(), "qa".into(), "l1".into()],
            "auto".into(),
            "thought-reverie".into(),
            1000,
        );
        let existing = AgentMemoryRow::with_defaults(
            GLOBAL_PROJECT_KEY.into(),
            "Global".into(),
            String::new(),
            "existing_rule".into(),
            "Canonical rule".into(),
            vec!["l1".into()],
            "manual".into(),
            "user".into(),
            1001,
        );
        let colliding = AgentMemoryRow::with_defaults(
            GLOBAL_PROJECT_KEY.into(),
            "Global".into(),
            String::new(),
            "qa_existing_rule".into(),
            "Legacy duplicate".into(),
            vec!["l1".into()],
            "auto".into(),
            "thought-reverie".into(),
            999,
        );
        let mut l2 = AgentMemoryRow::with_defaults(
            GLOBAL_PROJECT_KEY.into(),
            "Global".into(),
            String::new(),
            "async_runtime_patterns".into(),
            "Cross-verified Tokio runtime patterns.".into(),
            vec!["rust".into(), "l2".into()],
            "auto".into(),
            "thought-reverie".into(),
            2000,
        );
        l2.tier = TIER_L2.into();
        l2.parent_refs = vec![MemoryLineageRef {
            project_key: GLOBAL_PROJECT_KEY.into(),
            key: "qa_rust_tokio_async_fs".into(),
            tier: TIER_L1.into(),
            relation: "distilled_from".into(),
            weight: 0.9,
        }];

        repo.upsert(&l1, None).unwrap();
        repo.upsert(&existing, None).unwrap();
        repo.upsert(&colliding, None).unwrap();
        repo.upsert(&l2, None).unwrap();

        assert_eq!(repo.migrate_strip_l1_qa_prefixes().unwrap(), 1);
        assert_eq!(repo.migrate_strip_l1_qa_prefixes().unwrap(), 0);

        let rows = repo.list(None, false).unwrap();
        assert!(rows.iter().any(|r| r.key == "rust_tokio_async_fs"));
        assert!(!rows.iter().any(|r| r.key == "qa_rust_tokio_async_fs"));
        assert!(rows.iter().any(|r| r.key == "existing_rule" && r.content == "Canonical rule"));
        assert!(rows.iter().any(|r| r.key == "qa_existing_rule"));

        let updated_l2 = rows.iter().find(|r| r.key == "async_runtime_patterns").unwrap();
        assert_eq!(updated_l2.parent_refs.len(), 1);
        assert_eq!(updated_l2.parent_refs[0].key, "rust_tokio_async_fs");

        let lineage = repo.list_all_lineage().unwrap();
        assert!(lineage.iter().any(|(_, child, _, pref)| {
            child == "async_runtime_patterns" && pref.key == "rust_tokio_async_fs"
        }));
        assert!(!lineage.iter().any(|(_, _, _, pref)| pref.key == "qa_rust_tokio_async_fs"));
    }
}
