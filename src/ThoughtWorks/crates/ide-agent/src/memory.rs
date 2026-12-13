//! Cross-window tiered shared memory store backed by dedicated embedded DuckDB (`memory.duckdb`),
//! plus unified Agent Memory file discovery & policy hub (`AGENTS.md`, `CLAUDE.md`, rules, and
//! per-provider auto-memory delivery).
//!
//! Accessible to **all** coding agents across **all open windows** via:
//! - ThoughtWorks' built-in MCP server (`memory_list`, `memory_search`, `memory_save`, `memory_delete`),
//! - built-in `ThoughtEngine` (ThoughtWorker),
//! - ThoughtReverie L1/L2/L3 dreaming & distillation pipelines, and
//! - the Shared Memory Explorer UI (tiered management + cross-tier lineage chaining).
//!
//! Every entry tracks:
//! - abstraction tier (`l1` episodic/factual, `l2` cross-verified patterns, `l3` durable principles),
//! - anti-overfitting quality metrics (`confidence`, `evidence_count`, `generalizability`),
//! - original literature provenance (`source_refs`: sessions, wiki pages, files, web URLs),
//! - cross-tier lineage links (`parent_refs`: L2 -> L1, L3 -> L2),
//! - project scope (`project_key`, `project_name`, `project_root`, or [`GLOBAL_PROJECT_KEY`]),
//! - `origin` (`manual` | `auto`) and `author`.
//!
//! All reads/writes live directly in DuckDB (`memory.duckdb`) for high-scale storage without
//! rewriting `.thoughtworks/memory.md` on disk. Legacy `<cwd>/.thoughtworks/memory.json` files
//! are still imported once on first access if present.

use ide_core::{IdeError, IdeResult};
pub use ide_store::memory::{
    GLOBAL_PROJECT_KEY, MemoryLineageRef, MemoryQueryIntent, MemorySourceRef, MemoryTierStats, classify_query_intent,
};
use ide_store::memory::{AgentMemoryRow, MemoryRepo, ScoredMemoryRow, TIER_L1, TIER_L2, TIER_L3, normalize_tier};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_RECALL_ITEMS: usize = 12;
const MAX_RECALL_CHARS: usize = 5_500;
const GLOBAL_PROJECT_NAME: &str = "Global";

/// Abstraction tier of a shared memory item.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash, Type)]
#[serde(rename_all = "camelCase")]
pub enum MemoryTier {
    /// Surface / episodic tier: distilled from raw chats, wiki pages, and direct observations with source links.
    #[default]
    L1,
    /// Middle / synthesis tier: cross-verified patterns & structures distilled from multiple L1 memories + source/web checks.
    L2,
    /// Deep / principle tier: durable mental models & anti-overfitting engineering principles distilled from L2 memories.
    L3,
}

impl MemoryTier {
    pub fn parse(raw: &str) -> IdeResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "l1" | "1" | "surface" | "episodic" => Ok(Self::L1),
            "l2" | "2" | "mid" | "middle" | "pattern" => Ok(Self::L2),
            "l3" | "3" | "deep" | "principle" => Ok(Self::L3),
            other => Err(IdeError::invalid(format!(
                "invalid memory tier `{other}`: expected `l1`, `l2`, or `l3`"
            ))),
        }
    }

    pub fn from_lossy(raw: &str) -> Self {
        match normalize_tier(raw) {
            TIER_L3 => Self::L3,
            TIER_L2 => Self::L2,
            _ => Self::L1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::L1 => TIER_L1,
            Self::L2 => TIER_L2,
            Self::L3 => TIER_L3,
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
        }
    }
}

/// How a memory entry was added or last updated.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Type)]
#[serde(rename_all = "camelCase")]
pub enum MemoryOrigin {
    /// Added or modified manually by a human (e.g. via Memory Explorer).
    Manual,
    /// Added or updated automatically by an agent (via MCP, ThoughtReverie, or built-in tools).
    #[default]
    Auto,
}

impl MemoryOrigin {
    pub fn parse(raw: &str) -> IdeResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" | "human" | "user" => Ok(Self::Manual),
            "auto" | "agent" | "automatic" => Ok(Self::Auto),
            other => Err(IdeError::invalid(format!(
                "invalid memory origin `{other}`: expected `manual` or `auto`"
            ))),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

fn default_legacy_author() -> String {
    "thought-agent".to_owned()
}

fn default_confidence() -> f64 {
    0.75
}

fn default_evidence_count() -> u32 {
    1
}

/// Optional hierarchical metadata supplied when saving or distilling a memory.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Type)]
#[serde(rename_all = "camelCase")]
pub struct MemorySaveMeta {
    #[serde(default)]
    pub tier: MemoryTier,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub evidence_count: Option<u32>,
    #[serde(default)]
    pub generalizability: Option<String>,
    #[serde(default)]
    pub source_refs: Vec<MemorySourceRef>,
    #[serde(default)]
    pub parent_refs: Vec<MemoryLineageRef>,
    #[serde(default)]
    pub distilled_ms: Option<f64>,
}

/// Public IPC & MCP DTO for a tiered shared ThoughtWorks memory item (cross-window, DuckDB-backed).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Type)]
#[serde(rename_all = "camelCase")]
pub struct ThoughtMemoryItem {
    pub key: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub updated_ms: f64,
    /// Whether this memory was added/edited manually by a human or automatically by an agent.
    #[serde(default)]
    pub origin: MemoryOrigin,
    /// Identifier/name of the agent (e.g. `"claude"`, `"codex"`, `"thought-reverie"`) or `"user"`.
    #[serde(default = "default_legacy_author")]
    pub author: String,
    /// Stable project identifier (`"__global__"` for global memories shared across all projects).
    #[serde(default)]
    pub project_key: String,
    /// Human-readable project name (e.g. `"frontend"`, `"backend"`, or `"Global"`).
    #[serde(default)]
    pub project_name: String,
    /// Canonical project root path (empty string for global memories).
    #[serde(default)]
    pub project_root: String,
    /// Memory abstraction tier (`l1`, `l2`, `l3`).
    #[serde(default)]
    pub tier: MemoryTier,
    /// Calibrated confidence score in `0.05..=1.0`.
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    /// Number of independent corroborating observations/sources/child memories.
    #[serde(default = "default_evidence_count")]
    pub evidence_count: u32,
    /// Applicability scope and anti-overfitting boundaries (when this memory holds vs. does not apply).
    #[serde(default)]
    pub generalizability: String,
    /// Linked original literature (chat sessions, wiki pages, workspace files, web sources).
    #[serde(default)]
    pub source_refs: Vec<MemorySourceRef>,
    /// Upstream lower-tier memories this entry was distilled from (L2 -> L1, L3 -> L2).
    #[serde(default)]
    pub parent_refs: Vec<MemoryLineageRef>,
    /// Timestamp of last ThoughtReverie distillation (`0` if never distilled).
    #[serde(default)]
    pub distilled_ms: f64,
    /// Adaptive relevance score populated during weighted search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relevance_score: Option<f64>,
    /// Adaptive tier weight applied during weighted search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_weight: Option<f64>,
}

impl From<AgentMemoryRow> for ThoughtMemoryItem {
    fn from(r: AgentMemoryRow) -> Self {
        let origin = MemoryOrigin::parse(&r.origin).unwrap_or(MemoryOrigin::Auto);
        let tier = MemoryTier::from_lossy(&r.tier);
        Self {
            key: r.key,
            content: r.content,
            tags: r.tags,
            updated_ms: r.updated_ms as f64,
            origin,
            author: r.author,
            project_key: r.project_key,
            project_name: r.project_name,
            project_root: r.project_root,
            tier,
            confidence: r.confidence,
            evidence_count: r.evidence_count.max(1) as u32,
            generalizability: r.generalizability,
            source_refs: r.source_refs,
            parent_refs: r.parent_refs,
            distilled_ms: r.distilled_ms as f64,
            relevance_score: None,
            tier_weight: None,
        }
    }
}

impl From<ScoredMemoryRow> for ThoughtMemoryItem {
    fn from(s: ScoredMemoryRow) -> Self {
        let mut item: ThoughtMemoryItem = s.row.into();
        item.relevance_score = Some((s.score * 1000.0).round() / 1000.0);
        item.tier_weight = Some((s.tier_weight * 100.0).round() / 100.0);
        item
    }
}

/// Adaptive search response including detected query intent and applied L1/L2/L3 weights.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Type)]
#[serde(rename_all = "camelCase")]
pub struct WeightedMemorySearchResult {
    pub intent: MemoryQueryIntent,
    pub weight_l1: f64,
    pub weight_l2: f64,
    pub weight_l3: f64,
    pub items: Vec<ThoughtMemoryItem>,
}

#[derive(Deserialize)]
struct LegacyFileItem {
    key: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    updated_ms: u64,
    #[serde(default)]
    origin: MemoryOrigin,
    #[serde(default = "default_legacy_author")]
    author: String,
}

#[derive(Clone, Debug)]
struct ProjectIdentity {
    key: String,
    name: String,
    root: String,
}

impl ProjectIdentity {
    fn global() -> Self {
        Self {
            key: GLOBAL_PROJECT_KEY.to_owned(),
            name: GLOBAL_PROJECT_NAME.to_owned(),
            root: String::new(),
        }
    }

    fn for_path(cwd: &Path) -> Self {
        let canonical = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| canonical.to_string_lossy().into_owned());
        Self {
            key: ide_store::project_key(&canonical),
            name,
            root: canonical.to_string_lossy().into_owned(),
        }
    }

    fn resolve_target(repo: &MemoryRepo, cwd: &Path, target: Option<&str>) -> Self {
        let Some(raw) = target.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::for_path(cwd);
        };
        if raw.eq_ignore_ascii_case(GLOBAL_PROJECT_KEY) || raw.eq_ignore_ascii_case("global") {
            return Self::global();
        }
        if raw.eq_ignore_ascii_case("current") || raw.eq_ignore_ascii_case("project") {
            return Self::for_path(cwd);
        }
        // When editing a memory whose `project_root` is empty (e.g. a Reverie-distilled memory
        // from a closed/non-local project), the UI passes its `project_key` directly. Preserve
        // that exact key and its stored project metadata instead of re-hashing it as a file path.
        if !raw.contains('/') && !raw.contains('\\') {
            if let Ok(existing) = repo.list(Some(raw), false)
                && let Some(first) = existing.first()
            {
                return Self {
                    key: first.project_key.clone(),
                    name: first.project_name.clone(),
                    root: first.project_root.clone(),
                };
            }
            return Self {
                key: raw.to_owned(),
                name: raw.to_owned(),
                root: String::new(),
            };
        }
        Self::for_path(Path::new(raw))
    }
}

/// Moves any un-retired legacy `.thoughtworks/memory.json` files aside into `.thoughtworks/legacy/`
/// so a fresh DuckDB reset does not immediately re-import old memories on the next read.
pub fn retire_legacy_files(cwd: &Path) {
    let tw_dir = cwd.join(".thoughtworks");
    for path in [tw_dir.join("memory.json"), tw_dir.join("thought-agent").join("memory.json")] {
        if path.is_file() {
            ide_store::legacy::retire(&path);
        }
    }
}

pub struct MemoryStore {
    repo: MemoryRepo,
    cwd: PathBuf,
    current_project: ProjectIdentity,
}

impl MemoryStore {
    /// Creates a cross-window DuckDB-backed tiered memory store bound to `store` (`memory.duckdb`)
    /// with `cwd` as the calling window's project context.
    pub fn with_store(store: ide_store::Store, cwd: &Path) -> Self {
        let current_project = ProjectIdentity::for_path(cwd);
        let me = Self { repo: MemoryRepo::new(store), cwd: cwd.to_path_buf(), current_project };
        me.import_legacy_if_needed();
        me
    }

    /// Fallback for isolated unit tests without an application memory store: uses `<cwd>/.thoughtworks/memory.duckdb`.
    pub fn for_workspace(cwd: &Path) -> Self {
        let dir = cwd.join(".thoughtworks");
        let store = ide_store::open_memory(&dir).unwrap_or_else(|_| ide_store::memory_shared());
        Self::with_store(store, cwd)
    }

    pub fn repo(&self) -> &MemoryRepo {
        &self.repo
    }

    fn import_legacy_if_needed(&self) {
        let tw_dir = self.cwd.join(".thoughtworks");
        let candidates = [tw_dir.join("memory.json"), tw_dir.join("thought-agent").join("memory.json")];
        let Some((path, raw)) = candidates
            .into_iter()
            .find_map(|p| std::fs::read_to_string(&p).ok().map(|raw| (p, raw)))
        else {
            return;
        };
        let Ok(legacy) = serde_json::from_str::<Vec<LegacyFileItem>>(&raw) else {
            return;
        };
        if legacy.is_empty() {
            if self.repo.is_persistent() {
                ide_store::legacy::retire(&path);
            }
            return;
        }
        let rows: Vec<AgentMemoryRow> = legacy
            .into_iter()
            .filter(|i| !i.key.trim().is_empty() && !i.content.trim().is_empty())
            .map(|i| {
                AgentMemoryRow::with_defaults(
                    self.current_project.key.clone(),
                    self.current_project.name.clone(),
                    self.current_project.root.clone(),
                    i.key.trim().to_owned(),
                    i.content.trim().to_owned(),
                    clean_tags(i.tags),
                    i.origin.label().to_owned(),
                    normalize_author(&i.author, i.origin),
                    if i.updated_ms > 0 { i.updated_ms as i64 } else { now_ms() },
                )
            })
            .collect();
        if self.repo.import_if_empty(&self.current_project.key, &rows).is_ok() && self.repo.is_persistent() {
            ide_store::legacy::retire(&path);
        }
    }

    pub fn load(&self, all_projects: bool) -> Vec<ThoughtMemoryItem> {
        let rows = if all_projects {
            self.repo.list(None, true)
        } else {
            self.repo.list(Some(&self.current_project.key), true)
        }
        .unwrap_or_default();
        rows.into_iter().map(Into::into).collect()
    }

    pub fn stats(&self) -> MemoryTierStats {
        self.repo.stats().unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_with_rename(
        &self,
        target_project: Option<&str>,
        key: &str,
        content: &str,
        tags: Vec<String>,
        previous_key: Option<&str>,
        origin: MemoryOrigin,
        author: &str,
    ) -> IdeResult<ThoughtMemoryItem> {
        self.save_tiered(
            target_project,
            key,
            content,
            tags,
            previous_key,
            origin,
            author,
            MemorySaveMeta::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_tiered(
        &self,
        target_project: Option<&str>,
        key: &str,
        content: &str,
        tags: Vec<String>,
        previous_key: Option<&str>,
        origin: MemoryOrigin,
        author: &str,
        meta: MemorySaveMeta,
    ) -> IdeResult<ThoughtMemoryItem> {
        let raw_key = key.trim().to_owned();
        let content = content.trim().to_owned();
        if raw_key.is_empty() {
            return Err(IdeError::invalid("memory key must not be empty"));
        }
        if content.is_empty() {
            return Err(IdeError::invalid("memory content must not be empty"));
        }
        let key = if meta.tier == MemoryTier::L1 && origin == MemoryOrigin::Auto {
            ide_store::memory::strip_qa_prefix(&raw_key)
        } else {
            raw_key.clone()
        };
        let effective_previous_key = previous_key
            .or_else(|| (!raw_key.eq_ignore_ascii_case(&key)).then_some(raw_key.as_str()));
        let target = ProjectIdentity::resolve_target(&self.repo, &self.cwd, target_project);
        let default_conf = match meta.tier {
            MemoryTier::L3 => 0.85,
            MemoryTier::L2 => 0.80,
            MemoryTier::L1 => 0.75,
        };
        let confidence = meta
            .confidence
            .filter(|c| c.is_finite())
            .map(|c| c.clamp(0.05, 1.0))
            .unwrap_or(default_conf);
        let inferred_evidence = meta
            .parent_refs
            .len()
            .max(meta.source_refs.len())
            .max(1) as i32;
        let evidence_count = meta
            .evidence_count
            .map(|n| n.max(1) as i32)
            .unwrap_or(inferred_evidence);
        let now = now_ms();
        let row = AgentMemoryRow {
            project_key: target.key.clone(),
            project_name: target.name.clone(),
            project_root: target.root.clone(),
            key,
            content,
            tags: clean_tags(tags),
            origin: origin.label().to_owned(),
            author: normalize_author(author, origin),
            updated_ms: now,
            tier: meta.tier.label().to_owned(),
            confidence,
            evidence_count,
            generalizability: meta.generalizability.unwrap_or_default().trim().to_owned(),
            source_refs: meta.source_refs,
            parent_refs: meta.parent_refs,
            distilled_ms: meta.distilled_ms.map(|m| m as i64).unwrap_or(0),
        };
        self.repo
            .upsert(&row, effective_previous_key)
            .map_err(|e| IdeError::internal(format!("failed to save ThoughtWorks memory: {e}")))?;
        Ok(row.into())
    }

    pub fn delete(&self, target_project_key: Option<&str>, key: &str) -> IdeResult<bool> {
        let key = key.trim();
        if key.is_empty() {
            return Err(IdeError::invalid("memory key must not be empty"));
        }
        let pk = target_project_key
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                if raw.eq_ignore_ascii_case("global") || raw == GLOBAL_PROJECT_KEY {
                    GLOBAL_PROJECT_KEY.to_owned()
                } else if raw.contains('/') || raw.contains('\\') {
                    ProjectIdentity::for_path(Path::new(raw)).key
                } else {
                    raw.to_owned()
                }
            })
            .unwrap_or_else(|| self.current_project.key.clone());
        self.repo
            .delete(&pk, key)
            .map_err(|e| IdeError::internal(format!("failed to delete ThoughtWorks memory: {e}")))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search_weighted(
        &self,
        query: &str,
        tier_filter: Option<MemoryTier>,
        tag_filter: Option<&str>,
        author_filter: Option<&str>,
        origin_filter: Option<MemoryOrigin>,
        project_filter: Option<&str>,
        all_projects: bool,
        limit: usize,
    ) -> WeightedMemorySearchResult {
        let intent = classify_query_intent(query);
        let (w1, w2, w3) = intent.tier_weights();
        let scored = self
            .repo
            .search_weighted(
                query,
                &self.current_project.key,
                tier_filter.map(MemoryTier::label),
                tag_filter,
                author_filter,
                origin_filter.map(MemoryOrigin::label),
                project_filter,
                all_projects,
                limit,
            )
            .unwrap_or_default();
        WeightedMemorySearchResult {
            intent,
            weight_l1: w1,
            weight_l2: w2,
            weight_l3: w3,
            items: scored.into_iter().map(Into::into).collect(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search_filtered(
        &self,
        query: &str,
        tag_filter: Option<&str>,
        author_filter: Option<&str>,
        origin_filter: Option<MemoryOrigin>,
        project_filter: Option<&str>,
        all_projects: bool,
        limit: usize,
    ) -> Vec<ThoughtMemoryItem> {
        self.search_weighted(query, None, tag_filter, author_filter, origin_filter, project_filter, all_projects, limit)
            .items
    }

    /// Builds a bounded, adaptively tier-weighted `<memory>` context block relevant to `prompt`
    /// across L3 principles, L2 cross-verified patterns, and L1 episodic facts.
    pub(crate) fn recall_prompt_section(&self, prompt: &str) -> Option<String> {
        let weighted = self.search_weighted(prompt, None, None, None, None, None, true, MAX_RECALL_ITEMS);
        let mut chosen = weighted.items;

        // Ensure core high-tier L3/L2 principles & local memories are included when budget allows.
        if chosen.len() < MAX_RECALL_ITEMS {
            let fallback = self.load(true);
            for tier_pref in [MemoryTier::L3, MemoryTier::L2, MemoryTier::L1] {
                for item in &fallback {
                    if chosen.len() >= MAX_RECALL_ITEMS {
                        break;
                    }
                    if item.tier != tier_pref {
                        continue;
                    }
                    if (item.project_key == self.current_project.key || item.project_key == GLOBAL_PROJECT_KEY)
                        && !chosen.iter().any(|c| c.project_key == item.project_key && c.key == item.key)
                    {
                        chosen.push(item.clone());
                    }
                }
            }
        }
        if chosen.is_empty() {
            return None;
        }

        let mut out = format!(
            "\n\n<memory intent=\"{}\" weights=\"L1:{:.2},L2:{:.2},L3:{:.2}\">\n",
            weighted.intent.label(),
            weighted.weight_l1,
            weighted.weight_l2,
            weighted.weight_l3
        );
        let mut used = 0usize;
        for item in chosen {
            let mut meta_parts = vec![
                item.tier.display_label().to_owned(),
                item.project_name.clone(),
                format!("conf {:.0}%", item.confidence * 100.0),
            ];
            if item.evidence_count > 1 {
                meta_parts.push(format!("{} ev", item.evidence_count));
            }
            meta_parts.push(item.author.clone());
            let mut line = format!("- **{}** [{}]: {}", item.key, meta_parts.join(" · "), item.content.trim());
            if !item.generalizability.trim().is_empty() {
                line.push_str(&format!(" _(Boundary: {})_", item.generalizability.trim()));
            }
            if !item.source_refs.is_empty() {
                let titles: Vec<&str> = item
                    .source_refs
                    .iter()
                    .take(2)
                    .map(|s| s.title.as_str())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !titles.is_empty() {
                    line.push_str(&format!(" [Sources: {}]", titles.join("; ")));
                }
            }
            line.push('\n');
            if used + line.len() > MAX_RECALL_CHARS {
                break;
            }
            out.push_str(&line);
            used += line.len();
        }
        out.push_str("</memory>");
        (used > 0).then_some(out)
    }
}

fn clean_tags(tags: Vec<String>) -> Vec<String> {
    tags.into_iter().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).collect()
}

fn normalize_author(raw: &str, origin: MemoryOrigin) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    match origin {
        MemoryOrigin::Manual => "user".to_owned(),
        MemoryOrigin::Auto => "agent".to_owned(),
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Lists shared memories from the DuckDB store (across all windows/projects when `all_projects` is true).
pub fn list_with_store(store: ide_store::Store, cwd: &Path, all_projects: bool) -> Vec<ThoughtMemoryItem> {
    MemoryStore::with_store(store, cwd).load(all_projects)
}

/// Returns aggregate tier & lineage statistics from the DuckDB memory store.
pub fn stats_with_store(store: ide_store::Store, cwd: &Path) -> MemoryTierStats {
    MemoryStore::with_store(store, cwd).stats()
}

/// Searches shared memories using adaptive intent-aware tier weighting.
#[allow(clippy::too_many_arguments)]
pub fn search_weighted_with_store(
    store: ide_store::Store,
    cwd: &Path,
    query: &str,
    tier: Option<MemoryTier>,
    tag: Option<&str>,
    author: Option<&str>,
    origin: Option<MemoryOrigin>,
    project: Option<&str>,
    all_projects: bool,
    limit: usize,
) -> WeightedMemorySearchResult {
    MemoryStore::with_store(store, cwd).search_weighted(query, tier, tag, author, origin, project, all_projects, limit)
}

/// Searches shared memories from the DuckDB store with optional project/tag/author/origin filters.
#[allow(clippy::too_many_arguments)]
pub fn search_with_store(
    store: ide_store::Store,
    cwd: &Path,
    query: &str,
    tag: Option<&str>,
    author: Option<&str>,
    origin: Option<MemoryOrigin>,
    project: Option<&str>,
    all_projects: bool,
    limit: usize,
) -> Vec<ThoughtMemoryItem> {
    MemoryStore::with_store(store, cwd).search_filtered(query, tag, author, origin, project, all_projects, limit)
}

/// Creates or updates a shared memory in the DuckDB store (defaults to L1).
#[allow(clippy::too_many_arguments)]
pub fn save_with_store(
    store: ide_store::Store,
    cwd: &Path,
    target_project: Option<&str>,
    key: &str,
    content: &str,
    tags: Vec<String>,
    previous_key: Option<&str>,
    origin: MemoryOrigin,
    author: &str,
) -> IdeResult<ThoughtMemoryItem> {
    MemoryStore::with_store(store, cwd).save_with_rename(
        target_project,
        key,
        content,
        tags,
        previous_key,
        origin,
        author,
    )
}

/// Creates or updates a tiered shared memory with provenance, confidence, and lineage links.
#[allow(clippy::too_many_arguments)]
pub fn save_tiered_with_store(
    store: ide_store::Store,
    cwd: &Path,
    target_project: Option<&str>,
    key: &str,
    content: &str,
    tags: Vec<String>,
    previous_key: Option<&str>,
    origin: MemoryOrigin,
    author: &str,
    meta: MemorySaveMeta,
) -> IdeResult<ThoughtMemoryItem> {
    MemoryStore::with_store(store, cwd).save_tiered(
        target_project,
        key,
        content,
        tags,
        previous_key,
        origin,
        author,
        meta,
    )
}

/// Deletes a shared memory from the DuckDB store.
pub fn delete_with_store(
    store: ide_store::Store,
    cwd: &Path,
    target_project_key: Option<&str>,
    key: &str,
) -> IdeResult<bool> {
    MemoryStore::with_store(store, cwd).delete(target_project_key, key)
}

/// Lists all shared project memory items for `cwd` (workspace fallback).
pub fn list_for_workspace(cwd: &Path) -> Vec<ThoughtMemoryItem> {
    MemoryStore::for_workspace(cwd).load(true)
}

/// Searches shared project memory items for `cwd` (workspace fallback).
pub fn search_for_workspace(
    cwd: &Path,
    query: &str,
    tag: Option<&str>,
    author: Option<&str>,
    origin: Option<MemoryOrigin>,
    limit: usize,
) -> Vec<ThoughtMemoryItem> {
    MemoryStore::for_workspace(cwd).search_filtered(query, tag, author, origin, None, true, limit)
}

/// Saves a shared project memory item for `cwd` (workspace fallback).
pub fn save_for_workspace(
    cwd: &Path,
    key: &str,
    content: &str,
    tags: Vec<String>,
    previous_key: Option<&str>,
    origin: MemoryOrigin,
    author: &str,
) -> IdeResult<ThoughtMemoryItem> {
    MemoryStore::for_workspace(cwd).save_with_rename(None, key, content, tags, previous_key, origin, author)
}

/// Deletes a shared project memory item for `cwd` (workspace fallback).
pub fn delete_for_workspace(cwd: &Path, key: &str) -> IdeResult<bool> {
    MemoryStore::for_workspace(cwd).delete(None, key)
}

// Unified Agent Rules & Memory hub: discovers curated instruction files, path-scoped
// rules, and cross-session learned auto-memories across coding agents (`claude`, `codex`,
// `copilot`, `cursor`, `gemini`, `hermes`, and custom ACP agents), deduplicates symlinks
// and `@AGENTS.md` wrapper imports, resolves per-provider auto-memory policies under
// Workspace Trust, and builds native per-session `_meta.openidea.memory` payloads only
// for drivers that enforce them (`claude`, `codex`).

use crate::frontmatter::{Frontmatter, unquote};
use crate::{
    AgentAutoMemoryStatus, AgentMemoryCatalog, AgentMemoryCreateTarget, AgentMemoryEntry, AgentMemoryKind,
    AgentMemoryOrigin, AgentMemoryOverrides, AgentMemorySettings, AgentMemorySource, AutoMemoryMode,
    CreateAgentMemoryInput, McpScope, PromoteAgentMemoryInput, hermes,
};
use ide_core::output_encoding::strip_ansi;
use std::collections::{BTreeMap, HashSet};

const MAX_DESCRIPTION_CHARS: usize = 200;
const CLAUDE_MEMORY_INDEX_LINE_CAP: u32 = 200;
const CLAUDE_MEMORY_INDEX_WARN_LINES: u32 = 180;
const CLAUDE_MEMORY_INDEX_BYTE_CAP: u64 = 25 * 1024;
const CLAUDE_MEMORY_INDEX_WARN_BYTES: u64 = 22 * 1024;
const INSTRUCTION_WARN_LINES: u32 = 200;

const CLAUDE_AUTO_MODES: &[AutoMemoryMode] = &[AutoMemoryMode::Inherit, AutoMemoryMode::ReadWrite, AutoMemoryMode::Off];
const CODEX_AUTO_MODES: &[AutoMemoryMode] =
    &[AutoMemoryMode::Inherit, AutoMemoryMode::ReadWrite, AutoMemoryMode::ReadOnly, AutoMemoryMode::Off];
const HERMES_AUTO_MODES: &[AutoMemoryMode] = &[AutoMemoryMode::ReadWrite, AutoMemoryMode::Off];

const SKIP_MONOREPO_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "vendor",
    "coverage",
    ".git",
    ".thoughtworks",
    ".openidea",
    ".idea",
];

/// Both global and workspace `[agents.memory]` settings plus workspace roots and trust.
#[derive(Clone, Debug)]
pub struct MemoryPolicy {
    pub user: AgentMemorySettings,
    pub workspace: AgentMemorySettings,
    pub workspace_trusted: bool,
    pub workspace_roots: Vec<PathBuf>,
}

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            user: AgentMemorySettings::default(),
            workspace: AgentMemorySettings::default(),
            workspace_trusted: true,
            workspace_roots: Vec::new(),
        }
    }
}

/// Per-session auto-memory payload attached to `session/new`, `session/load`, and `session/fork`
/// at `_meta.openidea.memory` for native drivers that enforce it (`claude`, `codex`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Delivery {
    pub auto_memory: AutoMemoryMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_auto_memory: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_use_memories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_generate_memories: Option<bool>,
}

/// Normalizes a provider id to its auto-memory policy key.
/// Native `claude` and `codex` keep their exact ids (distinct from `claude-acp` / `codex-acp`,
/// whose external ACP adapters do not consume `_meta.openidea.memory`); Hermes profiles collapse
/// onto `"hermes"`.
pub fn provider_key(provider: &str) -> &str {
    let trimmed = provider.trim();
    if trimmed == "hermes" || trimmed.starts_with("hermes-") { "hermes" } else { trimmed }
}

/// Auto-memory modes enforced by `provider`. Empty means the agent manages auto-memory itself.
pub fn supported_auto_memory_modes(provider: &str) -> &'static [AutoMemoryMode] {
    match provider_key(provider) {
        "claude" => CLAUDE_AUTO_MODES,
        "codex" => CODEX_AUTO_MODES,
        "hermes" => HERMES_AUTO_MODES,
        _ => &[],
    }
}

/// True when `provider`'s auto-memory mode is persisted directly in its own native config file
/// (e.g. `~/.hermes/config.yaml`) rather than per-project settings or per-session overrides.
pub fn is_native_config_auto_memory(provider: &str) -> bool {
    provider_key(provider) == "hermes"
}

fn source_key(source: AgentMemorySource) -> &'static str {
    match source {
        AgentMemorySource::Workspace => "workspace",
        AgentMemorySource::ClaudeWorkspace => "claudeWorkspace",
        AgentMemorySource::ClaudeUser => "claudeUser",
        AgentMemorySource::ClaudeAuto => "claudeAuto",
        AgentMemorySource::GithubWorkspace => "githubWorkspace",
        AgentMemorySource::CopilotUser => "copilotUser",
        AgentMemorySource::CodexUser => "codexUser",
        AgentMemorySource::CodexAuto => "codexAuto",
        AgentMemorySource::CursorWorkspace => "cursorWorkspace",
        AgentMemorySource::GeminiWorkspace => "geminiWorkspace",
        AgentMemorySource::GeminiUser => "geminiUser",
        AgentMemorySource::HermesAuto => "hermesAuto",
    }
}

/// Builds a deterministic entry ID (`"<source>::<rel_key>"` with forward slashes).
pub fn entry_id(source: AgentMemorySource, rel: &str) -> String {
    let clean = rel.replace('\\', "/");
    let clean = clean.trim_start_matches('/');
    format!("{}::{clean}", source_key(source))
}

/// Resolves Hermes' root directory, honoring an isolated `home` override (such as tests or
/// custom sandboxes) before falling back to `%LOCALAPPDATA%\hermes` on Windows.
fn hermes_root(home: Option<&Path>) -> Option<PathBuf> {
    if let Some(h) = home {
        let dot_hermes = h.join(".hermes");
        if dot_hermes.exists() {
            return Some(dot_hermes);
        }
        #[cfg(windows)]
        if std::env::var_os("USERPROFILE").as_deref() != Some(h.as_os_str()) {
            return Some(dot_hermes);
        }
    }
    hermes::root(home)
}

/// Discovers all instruction files, path-scoped rules, and local auto-memory notes across
/// `workspaces` (including 2-level nested monorepo packages) and `home`.
/// Symlinked copies and thin `@AGENTS.md` wrapper files collapse onto the canonical entry,
/// recording secondary locations in [`AgentMemoryEntry::also_in`].
pub fn discover_memories(workspaces: &[PathBuf], home: Option<&Path>) -> Vec<AgentMemoryEntry> {
    let mut out: Vec<AgentMemoryEntry> = Vec::new();
    let mut path_index: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut seen_workspaces: HashSet<PathBuf> = HashSet::new();
    let mut all_workspaces: Vec<(PathBuf, Option<String>)> = Vec::new();

    for ws in workspaces {
        let canon = dunce::canonicalize(ws).unwrap_or_else(|_| ws.clone());
        if seen_workspaces.insert(canon) {
            all_workspaces.push((ws.clone(), None));
        }
    }
    let multi_ws = all_workspaces.len() > 1;
    let base_workspaces: Vec<PathBuf> = all_workspaces.iter().map(|(w, _)| w.clone()).collect();
    for ws in &base_workspaces {
        for sub in monorepo_subdirs(ws, 2) {
            let sub_canon = dunce::canonicalize(&sub).unwrap_or_else(|_| sub.clone());
            if seen_workspaces.insert(sub_canon) {
                let prefix =
                    sub.strip_prefix(ws).ok().map(|p| p.to_string_lossy().replace('\\', "/")).filter(|s| !s.is_empty());
                all_workspaces.push((sub, prefix));
            }
        }
    }

    let mut push = |mut entry: AgentMemoryEntry| {
        let canon = dunce::canonicalize(&entry.path.0).unwrap_or_else(|_| entry.path.0.clone());
        entry.path = canon.clone().into();
        if let Some(&idx) = path_index.get(&canon) {
            let existing = &mut out[idx];
            if existing.source != entry.source && !existing.also_in.contains(&entry.source) {
                existing.also_in.push(entry.source);
            }
            return;
        }
        // Collapse a thin `CLAUDE.md` wrapper whose sole body is `@AGENTS.md` onto the sibling `AGENTS.md`.
        if matches!(entry.source, AgentMemorySource::ClaudeWorkspace)
            && let Some(imported) = sole_import_target(&canon)
            && let Some(&idx) = path_index.get(&imported)
        {
            let existing = &mut out[idx];
            if !existing.also_in.contains(&entry.source) {
                existing.also_in.push(entry.source);
            }
            return;
        }
        let idx = out.len();
        path_index.insert(canon, idx);
        out.push(entry);
    };

    for (ws, sub_prefix) in &all_workspaces {
        let ws_prefix = if multi_ws && sub_prefix.is_none() { file_name(ws) } else { sub_prefix.clone() };
        let qualify = |rel: &str| match &ws_prefix {
            Some(p) => format!("{p}/{rel}"),
            None => rel.to_owned(),
        };

        // 1. Portable Workspace instructions
        for file in ["AGENTS.md", "AGENTS.override.md"] {
            let p = ws.join(file);
            if p.is_file()
                && let Some(e) = parse_entry(
                    &p,
                    &qualify(file),
                    AgentMemorySource::Workspace,
                    Some(AgentMemoryKind::Instruction),
                    false,
                    Some(ws),
                )
            {
                push(e);
            }
        }

        // 2. Claude Code workspace instructions & rules
        for rel in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
            let p = ws.join(rel);
            if p.is_file()
                && let Some(e) = parse_entry(
                    &p,
                    &qualify(rel),
                    AgentMemorySource::ClaudeWorkspace,
                    Some(AgentMemoryKind::Instruction),
                    false,
                    Some(ws),
                )
            {
                push(e);
            }
        }
        for p in markdown_files(&ws.join(".claude/rules"), 4) {
            let rel = rel_from(ws, &p);
            if let Some(e) = parse_entry(&p, &qualify(&rel), AgentMemorySource::ClaudeWorkspace, None, false, Some(ws))
            {
                push(e);
            }
        }

        // 3. GitHub Copilot repository instructions
        let copilot_main = ws.join(".github/copilot-instructions.md");
        if copilot_main.is_file()
            && let Some(e) = parse_entry(
                &copilot_main,
                &qualify(".github/copilot-instructions.md"),
                AgentMemorySource::GithubWorkspace,
                Some(AgentMemoryKind::Instruction),
                false,
                Some(ws),
            )
        {
            push(e);
        }
        for p in files_matching_suffix(&ws.join(".github/instructions"), ".instructions.md", 4) {
            let rel = rel_from(ws, &p);
            if let Some(e) = parse_entry(
                &p,
                &qualify(&rel),
                AgentMemorySource::GithubWorkspace,
                Some(AgentMemoryKind::Rule),
                false,
                Some(ws),
            ) {
                push(e);
            }
        }

        // 4. Cursor rules
        for p in files_matching_suffix(&ws.join(".cursor/rules"), ".mdc", 4) {
            let rel = rel_from(ws, &p);
            if let Some(e) = parse_cursor_mdc(&p, &qualify(&rel)) {
                push(e);
            }
        }
        let cursorrules = ws.join(".cursorrules");
        if cursorrules.is_file()
            && let Some(e) = parse_entry(
                &cursorrules,
                &qualify(".cursorrules"),
                AgentMemorySource::CursorWorkspace,
                Some(AgentMemoryKind::Instruction),
                false,
                Some(ws),
            )
        {
            push(e);
        }

        // 5. Gemini CLI workspace instruction
        let gemini_md = ws.join("GEMINI.md");
        if gemini_md.is_file()
            && let Some(e) = parse_entry(
                &gemini_md,
                &qualify("GEMINI.md"),
                AgentMemorySource::GeminiWorkspace,
                Some(AgentMemoryKind::Instruction),
                false,
                Some(ws),
            )
        {
            push(e);
        }
    }

    if let Some(home) = home {
        // Claude User (`~/.claude/CLAUDE.md`, `~/.claude/rules/**`)
        let claude_home = home.join(".claude");
        let claude_user_md = claude_home.join("CLAUDE.md");
        if claude_user_md.is_file()
            && let Some(e) = parse_entry(
                &claude_user_md,
                "CLAUDE.md",
                AgentMemorySource::ClaudeUser,
                Some(AgentMemoryKind::Instruction),
                false,
                Some(&claude_home),
            )
        {
            push(e);
        }
        for p in markdown_files(&claude_home.join("rules"), 4) {
            let rel = rel_from(&claude_home, &p);
            if let Some(e) = parse_entry(&p, &rel, AgentMemorySource::ClaudeUser, None, false, Some(&claude_home)) {
                push(e);
            }
        }

        // Claude Auto Memory (`~/.claude/projects/<escaped>/memory/**` or user `autoMemoryDirectory`)
        for mem_dir in claude_auto_memory_dirs(&claude_home, home, &base_workspaces) {
            for p in markdown_files(&mem_dir, 2) {
                let rel = rel_from(&mem_dir, &p);
                if let Some(e) = parse_claude_auto_note(&p, &rel) {
                    push(e);
                }
            }
        }

        // Copilot User (`~/.copilot/copilot-instructions.md`, `~/.copilot/instructions/**/*.instructions.md`)
        let copilot_home = home.join(".copilot");
        let copilot_user_md = copilot_home.join("copilot-instructions.md");
        if copilot_user_md.is_file()
            && let Some(e) = parse_entry(
                &copilot_user_md,
                "copilot-instructions.md",
                AgentMemorySource::CopilotUser,
                Some(AgentMemoryKind::Instruction),
                false,
                Some(&copilot_home),
            )
        {
            push(e);
        }
        for p in files_matching_suffix(&copilot_home.join("instructions"), ".instructions.md", 4) {
            let rel = rel_from(&copilot_home, &p);
            if let Some(e) = parse_entry(
                &p,
                &rel,
                AgentMemorySource::CopilotUser,
                Some(AgentMemoryKind::Rule),
                false,
                Some(&copilot_home),
            ) {
                push(e);
            }
        }

        // Codex User (`~/.codex/AGENTS.md`, `AGENTS.override.md`) & Auto (`~/.codex/memories*`)
        let codex_home = home.join(".codex");
        for file in ["AGENTS.md", "AGENTS.override.md"] {
            let p = codex_home.join(file);
            if p.is_file()
                && let Some(e) = parse_entry(
                    &p,
                    file,
                    AgentMemorySource::CodexUser,
                    Some(AgentMemoryKind::Instruction),
                    false,
                    Some(&codex_home),
                )
            {
                push(e);
            }
        }
        if let Some(codex_mem_root) = active_codex_memory_dir(&codex_home) {
            for file in ["MEMORY.md", "memory_summary.md"] {
                let p = codex_mem_root.join(file);
                if p.is_file()
                    && let Some(e) =
                        parse_entry(&p, file, AgentMemorySource::CodexAuto, Some(AgentMemoryKind::AutoNote), true, None)
                {
                    push(e);
                }
            }
            for p in markdown_files(&codex_mem_root.join("rollout_summaries"), 1) {
                let rel = rel_from(&codex_mem_root, &p);
                if let Some(e) =
                    parse_entry(&p, &rel, AgentMemorySource::CodexAuto, Some(AgentMemoryKind::AutoNote), true, None)
                {
                    push(e);
                }
            }
        }

        // Gemini User (`~/.gemini/GEMINI.md`)
        let gemini_user_md = home.join(".gemini/GEMINI.md");
        if gemini_user_md.is_file()
            && let Some(e) = parse_entry(
                &gemini_user_md,
                "GEMINI.md",
                AgentMemorySource::GeminiUser,
                Some(AgentMemoryKind::Instruction),
                false,
                None,
            )
        {
            push(e);
        }

        // Hermes profiles (`<hermes_root>/memories/{MEMORY.md,USER.md}` and `<hermes_root>/profiles/*/memories/*`)
        if let Some(hermes_root) = hermes_root(Some(home)) {
            for profile in hermes::profiles(&hermes_root) {
                let prof_home = if profile == "default" {
                    hermes_root.clone()
                } else {
                    hermes_root.join("profiles").join(&profile)
                };
                for (fname, cat) in [("MEMORY.md", "memory"), ("USER.md", "profile")] {
                    let p = prof_home.join("memories").join(fname);
                    if !p.is_file() {
                        continue;
                    }
                    let rel = if profile == "default" { fname.to_owned() } else { format!("{profile}/{fname}") };
                    if let Some(mut e) = parse_entry(
                        &p,
                        &rel,
                        AgentMemorySource::HermesAuto,
                        Some(AgentMemoryKind::AutoNote),
                        true,
                        None,
                    ) {
                        e.category = Some(cat.to_owned());
                        push(e);
                    }
                }
            }
        }
    }

    out
}

/// Discovers all standalone memory entries across `workspaces` and `home`, then appends
/// projected rule/context entries from enabled agent plugins (deduplicated by canonical path).
pub fn discover_memories_with_plugins(
    workspaces: &[PathBuf],
    home: Option<&Path>,
    projected: Vec<AgentMemoryEntry>,
) -> Vec<AgentMemoryEntry> {
    let mut out = discover_memories(workspaces, home);
    let mut seen: HashSet<PathBuf> =
        out.iter().map(|e| dunce::canonicalize(&e.path.0).unwrap_or_else(|_| e.path.0.clone())).collect();
    for mut entry in projected {
        let canon = dunce::canonicalize(&entry.path.0).unwrap_or_else(|_| entry.path.0.clone());
        entry.path = canon.clone().into();
        if seen.insert(canon) {
            out.push(entry);
        }
    }
    out
}

/// Resolves the full [`AgentMemoryCatalog`] (discovered entries + per-provider auto-memory statuses)
/// against `policy` and optional per-session `session_overrides`.
pub fn resolve_catalog(
    entries: Vec<AgentMemoryEntry>,
    session_overrides: Option<&AgentMemoryOverrides>,
    policy: &MemoryPolicy,
    home: Option<&Path>,
) -> AgentMemoryCatalog {
    let providers = build_provider_statuses(&entries, session_overrides, policy, home);
    AgentMemoryCatalog { entries, providers, workspace_trusted: policy.workspace_trusted }
}

/// Resolves the effective [`AutoMemoryMode`] for one `provider` that supports ThoughtWorks-managed
/// settings/session overrides (`claude`, `codex`).
/// Precedence: `Session Override > Workspace Settings (when trusted or Off) > User Settings > Inherit`.
pub fn resolve_provider_auto_memory(
    provider: &str,
    session_overrides: Option<&AgentMemoryOverrides>,
    policy: &MemoryPolicy,
) -> (AutoMemoryMode, AgentMemoryOrigin) {
    let supported = supported_auto_memory_modes(provider);
    if supported.is_empty() || is_native_config_auto_memory(provider) {
        return (AutoMemoryMode::Inherit, AgentMemoryOrigin::None);
    }
    let accepts = |mode: AutoMemoryMode| mode != AutoMemoryMode::Inherit && supported.contains(&mode);
    if let Some(mode) = session_overrides.and_then(|s| s.auto_memory)
        && accepts(mode)
    {
        return (mode, AgentMemoryOrigin::Session);
    }
    let key = provider_key(provider);
    if let Some(ws_prov) = policy.workspace.providers.get(key)
        && accepts(ws_prov.auto_memory)
        && (policy.workspace_trusted || ws_prov.auto_memory == AutoMemoryMode::Off)
    {
        return (ws_prov.auto_memory, AgentMemoryOrigin::Workspace);
    }
    if let Some(user_prov) = policy.user.providers.get(key)
        && accepts(user_prov.auto_memory)
    {
        return (user_prov.auto_memory, AgentMemoryOrigin::User);
    }
    (AutoMemoryMode::Inherit, AgentMemoryOrigin::None)
}

fn build_provider_statuses(
    entries: &[AgentMemoryEntry],
    session_overrides: Option<&AgentMemoryOverrides>,
    policy: &MemoryPolicy,
    home: Option<&Path>,
) -> Vec<AgentAutoMemoryStatus> {
    let stats_for = |src: AgentMemorySource| -> (u32, u32) {
        let mut count = 0u32;
        let mut tokens = 0u32;
        for e in entries.iter().filter(|e| e.source == src) {
            count += 1;
            tokens = tokens.saturating_add(e.approx_tokens);
        }
        (count, tokens)
    };

    let (claude_notes, claude_tokens) = stats_for(AgentMemorySource::ClaudeAuto);
    let claude_dir = home.and_then(|h| {
        claude_auto_memory_dirs(&h.join(".claude"), h, &policy.workspace_roots).into_iter().next().or_else(|| {
            policy
                .workspace_roots
                .first()
                .map(|ws| h.join(".claude/projects").join(crate::native::claude::history::escape(ws)).join("memory"))
        })
    });
    let (claude_mode, claude_origin) = resolve_provider_auto_memory("claude", session_overrides, policy);

    let (codex_notes, codex_tokens) = stats_for(AgentMemorySource::CodexAuto);
    let codex_dir =
        home.and_then(|h| active_codex_memory_dir(&h.join(".codex")).or_else(|| Some(h.join(".codex/memories"))));
    let codex_rollouts =
        codex_dir.as_ref().map(|d| markdown_files(&d.join("rollout_summaries"), 1).len() as u32).unwrap_or(0);
    let (codex_mode, codex_origin) = resolve_provider_auto_memory("codex", session_overrides, policy);

    let (hermes_notes, hermes_tokens) = stats_for(AgentMemorySource::HermesAuto);
    let hermes_dir = hermes_root(home).map(|r| r.join("memories"));
    let (hermes_mode, hermes_origin) = match hermes_root(home).and_then(|root| read_hermes_config_memory_mode(&root)) {
        Some(cfg_mode) => (cfg_mode, AgentMemoryOrigin::Native),
        None => (AutoMemoryMode::ReadWrite, AgentMemoryOrigin::Native),
    };

    vec![
        AgentAutoMemoryStatus {
            provider: "claude".into(),
            label: "Claude Code".into(),
            mode: claude_mode,
            origin: claude_origin,
            supported_modes: CLAUDE_AUTO_MODES.to_vec(),
            native_config_only: false,
            note_count: claude_notes,
            rollout_count: 0,
            approx_tokens: claude_tokens,
            storage_path: claude_dir.map(Into::into),
            supports_reset: true,
        },
        AgentAutoMemoryStatus {
            provider: "codex".into(),
            label: "Codex".into(),
            mode: codex_mode,
            origin: codex_origin,
            supported_modes: CODEX_AUTO_MODES.to_vec(),
            native_config_only: false,
            note_count: codex_notes,
            rollout_count: codex_rollouts,
            approx_tokens: codex_tokens,
            storage_path: codex_dir.map(Into::into),
            supports_reset: true,
        },
        AgentAutoMemoryStatus {
            provider: "hermes".into(),
            label: "Hermes Agent".into(),
            mode: hermes_mode,
            origin: hermes_origin,
            supported_modes: HERMES_AUTO_MODES.to_vec(),
            native_config_only: true,
            note_count: hermes_notes,
            rollout_count: 0,
            approx_tokens: hermes_tokens,
            storage_path: hermes_dir.map(Into::into),
            supports_reset: true,
        },
    ]
}

/// Builds the per-session [`Delivery`] payload (`_meta.openidea.memory`) for a native driver
/// (`"claude"` or `"codex"`). Returns `None` when `auto_memory` is `Inherit` or the driver
/// does not consume `_meta.openidea.memory`.
pub fn build_delivery(driver_key: &str, auto_memory: AutoMemoryMode) -> Option<Delivery> {
    if auto_memory == AutoMemoryMode::Inherit {
        return None;
    }
    match driver_key {
        "claude" => match auto_memory {
            AutoMemoryMode::ReadWrite => {
                Some(Delivery { auto_memory, claude_auto_memory: Some(true), ..Delivery::default() })
            }
            AutoMemoryMode::Off => {
                Some(Delivery { auto_memory, claude_auto_memory: Some(false), ..Delivery::default() })
            }
            AutoMemoryMode::Inherit | AutoMemoryMode::ReadOnly => None,
        },
        "codex" => match auto_memory {
            AutoMemoryMode::ReadWrite => Some(Delivery {
                auto_memory,
                codex_use_memories: Some(true),
                codex_generate_memories: Some(true),
                ..Delivery::default()
            }),
            AutoMemoryMode::ReadOnly => Some(Delivery {
                auto_memory,
                codex_use_memories: Some(true),
                codex_generate_memories: Some(false),
                ..Delivery::default()
            }),
            AutoMemoryMode::Off => Some(Delivery {
                auto_memory,
                codex_use_memories: Some(false),
                codex_generate_memories: Some(false),
                ..Delivery::default()
            }),
            AutoMemoryMode::Inherit => None,
        },
        _ => None,
    }
}

/// Explicitly updates Hermes's native `config.yaml` (`memory_enabled` and `user_profile_enabled`).
/// Never called during session startup — only when the user changes Hermes's setting directly.
pub fn set_hermes_auto_memory(provider: &str, mode: AutoMemoryMode, home: Option<&Path>) -> Result<(), String> {
    if !matches!(mode, AutoMemoryMode::ReadWrite | AutoMemoryMode::Off) {
        return Err("Hermes auto-memory supports only On (readWrite) or Off".into());
    }
    let root = hermes_root(home).ok_or("Home directory is unavailable")?;
    let prof_home = hermes::profile_home(&root, provider).unwrap_or(root);
    write_hermes_config_memory_mode(&prof_home, mode).map_err(|e| e.to_string())
}

// ─── File Operations: Create, Promote, Delete & Reset ───────────────────────────────

/// Creates a new instruction or rule file on disk and returns its path.
pub fn create_memory(
    input: &CreateAgentMemoryInput,
    workspace_root: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    let body = input.content.trim();
    if body.is_empty() {
        return Err("Memory content cannot be empty".into());
    }
    let clean_paths: Vec<String> = input.paths.iter().map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).collect();
    let desc = input.description.as_deref().map(str::trim).filter(|d| !d.is_empty());

    let (dest, formatted) = match (input.scope, input.target) {
        (McpScope::Workspace, AgentMemoryCreateTarget::AgentsMd) => {
            let ws = workspace_root.ok_or("Open a project to create workspace instructions")?;
            let dest = ws.join("AGENTS.md");
            let next = if dest.is_file() {
                let existing = std::fs::read_to_string(&dest).map_err(|e| e.to_string())?;
                format!("{}\n\n{body}\n", existing.trim_end())
            } else {
                format!("{body}\n")
            };
            (dest, next)
        }
        (McpScope::User, AgentMemoryCreateTarget::AgentsMd) => {
            let h = home.ok_or("Home directory is unavailable")?;
            let dest = h.join(".codex/AGENTS.md");
            let next = if dest.is_file() {
                let existing = std::fs::read_to_string(&dest).map_err(|e| e.to_string())?;
                format!("{}\n\n{body}\n", existing.trim_end())
            } else {
                format!("{body}\n")
            };
            (dest, next)
        }
        (scope, target) => {
            let slug = validate_slug(&input.name)?;
            let base = match scope {
                McpScope::Workspace => workspace_root.ok_or("Open a project to create workspace memory")?,
                McpScope::User => home.ok_or("Home directory is unavailable")?,
            };
            match target {
                AgentMemoryCreateTarget::ClaudeRule => {
                    let dest = base.join(".claude/rules").join(format!("{slug}.md"));
                    (dest, format_markdown_with_frontmatter(desc, "paths", &clean_paths, None, body))
                }
                AgentMemoryCreateTarget::CopilotInstruction => {
                    let dir = if scope == McpScope::Workspace {
                        base.join(".github/instructions")
                    } else {
                        base.join(".copilot/instructions")
                    };
                    let dest = dir.join(format!("{slug}.instructions.md"));
                    let globs = if clean_paths.is_empty() { vec!["**".into()] } else { clean_paths };
                    (dest, format_copilot_instruction(desc, &globs, body))
                }
                AgentMemoryCreateTarget::CursorRule => {
                    if scope != McpScope::Workspace {
                        return Err("Cursor `.mdc` rules live in a workspace (`.cursor/rules`)".into());
                    }
                    let dest = base.join(".cursor/rules").join(format!("{slug}.mdc"));
                    let always_apply = clean_paths.is_empty() && desc.is_none();
                    (dest, format_cursor_mdc(desc, &clean_paths, always_apply, body))
                }
                AgentMemoryCreateTarget::AgentsMd => unreachable!(),
            }
        }
    };

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&dest, formatted).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Promotes a learned auto-memory note into `<workspace>/AGENTS.md`, optionally removing the
/// source note afterwards.
pub fn promote_memory(
    input: &PromoteAgentMemoryInput,
    entries: &[AgentMemoryEntry],
    workspace_root: &Path,
) -> Result<PathBuf, String> {
    let source = entries
        .iter()
        .find(|e| e.id == input.source_id)
        .ok_or_else(|| format!("Memory entry `{}` was not found", input.source_id))?;
    let raw = std::fs::read_to_string(&source.path.0).map_err(|e| e.to_string())?;
    let fm = Frontmatter::parse(&raw);
    let body = raw.get(fm.body..).unwrap_or(raw.as_str()).trim();
    if body.is_empty() {
        return Err("Source memory note is empty".into());
    }

    let dest = workspace_root.join("AGENTS.md");
    let heading = input
        .heading
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|h| if h.starts_with('#') { h.to_owned() } else { format!("## {h}") });
    let block = match heading {
        Some(h) => format!("{h}\n\n{body}\n"),
        None => format!("{body}\n"),
    };
    let next = if dest.is_file() {
        let existing = std::fs::read_to_string(&dest).map_err(|e| e.to_string())?;
        if existing.trim().is_empty() { block } else { format!("{}\n\n{block}", existing.trim_end()) }
    } else {
        block
    };
    std::fs::write(&dest, next).map_err(|e| e.to_string())?;

    if input.remove_source && source.writable {
        let _ = std::fs::remove_file(&source.path.0);
    }
    Ok(dest)
}

/// Deletes a writable memory entry (learned auto-memory notes).
pub fn delete_memory(id: &str, entries: &[AgentMemoryEntry]) -> Result<(), String> {
    let entry = entries.iter().find(|e| e.id == id).ok_or_else(|| format!("Memory entry `{id}` was not found"))?;
    if !entry.writable {
        return Err("Curated instruction and rule files cannot be deleted here; open the file in the editor.".into());
    }
    match std::fs::remove_file(&entry.path.0) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Clears local auto-memory files for `provider` (`claude`, `codex`, or `hermes`).
pub fn reset_provider_memory(provider: &str, workspaces: &[PathBuf], home: Option<&Path>) -> Result<u32, String> {
    let home = home.ok_or("Home directory is unavailable")?;
    let mut removed = 0u32;
    match provider_key(provider) {
        "claude" => {
            for dir in claude_auto_memory_dirs(&home.join(".claude"), home, workspaces) {
                for f in markdown_files(&dir, 2) {
                    if std::fs::remove_file(f).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        "codex" => {
            for rel in [".codex/memories", ".codex/memories_v2"] {
                let root = home.join(rel);
                if !root.is_dir() {
                    continue;
                }
                for f in markdown_files(&root, 2) {
                    if std::fs::remove_file(f).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        "hermes" => {
            if let Some(root) = hermes_root(Some(home)) {
                let target_home = hermes::profile_home(&root, provider).unwrap_or(root);
                for fname in ["MEMORY.md", "USER.md"] {
                    let p = target_home.join("memories").join(fname);
                    if p.is_file() && std::fs::remove_file(p).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        other => return Err(format!("Local auto-memory reset is not supported for `{other}`")),
    }
    Ok(removed)
}

// ─── Internal Helpers: Parsing, Validation & Discovery ───────────────────────────────

fn validate_slug(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches(".instructions.md").trim_end_matches(".mdc").trim_end_matches(".md");
    if trimmed.is_empty() || trimmed.len() > 80 {
        return Err("Memory name must be 1–80 characters (letters, digits, hyphens, or underscores)".into());
    }
    if trimmed.contains("..") || trimmed.contains('/') || trimmed.contains('\\') {
        return Err("Memory name must not contain path separators or `..`".into());
    }
    if !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(format!("Memory name `{trimmed}` may only contain ASCII letters, digits, `-`, or `_`"));
    }
    Ok(trimmed.to_owned())
}

fn format_markdown_with_frontmatter(
    description: Option<&str>,
    paths_key: &str,
    paths: &[String],
    category: Option<&str>,
    body: &str,
) -> String {
    if description.is_none() && paths.is_empty() && category.is_none() {
        return format!("{body}\n");
    }
    let mut out = String::from("---\n");
    if let Some(cat) = category {
        out.push_str(&format!("type: \"{}\"\n", cat.replace('"', "\\\"")));
    }
    if let Some(desc) = description {
        out.push_str(&format!("description: \"{}\"\n", desc.replace('"', "\\\"")));
    }
    if !paths.is_empty() {
        out.push_str(&format!("{paths_key}:\n"));
        for p in paths {
            out.push_str(&format!("  - \"{}\"\n", p.replace('"', "\\\"")));
        }
    }
    out.push_str("---\n\n");
    out.push_str(body);
    out.push('\n');
    out
}

fn format_copilot_instruction(description: Option<&str>, globs: &[String], body: &str) -> String {
    let mut out = String::from("---\n");
    if let Some(desc) = description {
        out.push_str(&format!("description: \"{}\"\n", desc.replace('"', "\\\"")));
    }
    let joined = globs.join(", ");
    out.push_str(&format!("applyTo: \"{}\"\n", joined.replace('"', "\\\"")));
    out.push_str("---\n\n");
    out.push_str(body);
    out.push('\n');
    out
}

fn format_cursor_mdc(description: Option<&str>, globs: &[String], always_apply: bool, body: &str) -> String {
    let mut out = String::from("---\n");
    if let Some(desc) = description {
        out.push_str(&format!("description: \"{}\"\n", desc.replace('"', "\\\"")));
    }
    if !globs.is_empty() {
        out.push_str(&format!("globs: {}\n", globs.join(", ")));
    }
    out.push_str(&format!("alwaysApply: {always_apply}\n---\n\n{body}\n"));
    out
}

fn claude_auto_memory_dirs(claude_home: &Path, home: &Path, workspaces: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if p.is_dir() {
            let canon = dunce::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if seen.insert(canon) {
                dirs.push(p);
            }
        }
    };

    // Custom `autoMemoryDirectory` in `~/.claude/settings.json`
    if let Ok(text) = std::fs::read_to_string(claude_home.join("settings.json"))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&ide_core::jsonc::strip(&text))
        && let Some(raw_dir) = val.get("autoMemoryDirectory").and_then(serde_json::Value::as_str).map(str::trim)
        && !raw_dir.is_empty()
    {
        let resolved =
            if let Some(rest) = raw_dir.strip_prefix("~/") { home.join(rest) } else { PathBuf::from(raw_dir) };
        if resolved.is_absolute() {
            push(resolved);
        }
    }

    let projects_root = claude_home.join("projects");
    for ws in workspaces {
        let canon_ws = dunce::canonicalize(ws).unwrap_or_else(|_| ws.clone());
        for candidate_ws in [ws.as_path(), canon_ws.as_path()] {
            let key = crate::native::claude::history::escape(candidate_ws);
            push(projects_root.join(key).join("memory"));
        }
    }
    dirs
}

fn active_codex_memory_dir(codex_home: &Path) -> Option<PathBuf> {
    let v2 = codex_home.join("memories_v2");
    if v2.is_dir() {
        return Some(v2);
    }
    let v1 = codex_home.join("memories");
    v1.is_dir().then_some(v1)
}

fn read_hermes_config_memory_mode(profile_home: &Path) -> Option<AutoMemoryMode> {
    let text = std::fs::read_to_string(profile_home.join("config.yaml")).ok()?;
    let mut in_memory = false;
    let mut mem_enabled: Option<bool> = None;
    let mut prof_enabled: Option<bool> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with([' ', '\t']) {
            in_memory = trimmed == "memory:";
            continue;
        }
        if !in_memory {
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("memory_enabled:") {
            mem_enabled = parse_yaml_bool(v);
        } else if let Some(v) = trimmed.strip_prefix("user_profile_enabled:") {
            prof_enabled = parse_yaml_bool(v);
        }
    }
    match (mem_enabled, prof_enabled) {
        (Some(false), Some(false)) | (Some(false), None) => Some(AutoMemoryMode::Off),
        (Some(true), _) | (_, Some(true)) => Some(AutoMemoryMode::ReadWrite),
        _ => None,
    }
}

fn write_hermes_config_memory_mode(profile_home: &Path, mode: AutoMemoryMode) -> std::io::Result<()> {
    let enabled = match mode {
        AutoMemoryMode::Inherit => return Ok(()),
        AutoMemoryMode::ReadWrite | AutoMemoryMode::ReadOnly => true,
        AutoMemoryMode::Off => false,
    };
    std::fs::create_dir_all(profile_home)?;
    let cfg_path = profile_home.join("config.yaml");
    let existing = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    let updated = upsert_hermes_memory_block(&existing, enabled);
    std::fs::write(cfg_path, updated)
}

fn upsert_hermes_memory_block(existing: &str, enabled: bool) -> String {
    let mut out = Vec::new();
    let mut in_memory = false;
    let mut saw_memory_section = false;
    let mut wrote_mem = false;
    let mut wrote_prof = false;

    for line in existing.lines() {
        let trimmed = line.trim();
        if !line.starts_with([' ', '\t']) && !trimmed.is_empty() && !trimmed.starts_with('#') {
            if in_memory {
                if !wrote_mem {
                    out.push(format!("  memory_enabled: {enabled}"));
                }
                if !wrote_prof {
                    out.push(format!("  user_profile_enabled: {enabled}"));
                }
            }
            in_memory = trimmed == "memory:";
            if in_memory {
                saw_memory_section = true;
            }
            out.push(line.to_owned());
            continue;
        }
        if in_memory {
            if trimmed.starts_with("memory_enabled:") {
                out.push(format!("  memory_enabled: {enabled}"));
                wrote_mem = true;
                continue;
            }
            if trimmed.starts_with("user_profile_enabled:") {
                out.push(format!("  user_profile_enabled: {enabled}"));
                wrote_prof = true;
                continue;
            }
        }
        out.push(line.to_owned());
    }

    if in_memory {
        if !wrote_mem {
            out.push(format!("  memory_enabled: {enabled}"));
        }
        if !wrote_prof {
            out.push(format!("  user_profile_enabled: {enabled}"));
        }
    } else if !saw_memory_section {
        if !out.is_empty() && !out.last().is_some_and(|l| l.is_empty()) {
            out.push(String::new());
        }
        out.push("memory:".into());
        out.push(format!("  memory_enabled: {enabled}"));
        out.push(format!("  user_profile_enabled: {enabled}"));
    }

    let mut joined = out.join("\n");
    joined.push('\n');
    joined
}

fn parse_yaml_bool(raw: &str) -> Option<bool> {
    let v = raw.split('#').next()?.trim().trim_matches(['"', '\'']);
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

fn parse_claude_auto_note(path: &Path, rel: &str) -> Option<AgentMemoryEntry> {
    let mut entry = parse_entry(path, rel, AgentMemorySource::ClaudeAuto, Some(AgentMemoryKind::AutoNote), true, None)?;
    if file_name(path).as_deref() == Some("MEMORY.md") {
        if entry.line_count > CLAUDE_MEMORY_INDEX_LINE_CAP || entry.byte_len > CLAUDE_MEMORY_INDEX_BYTE_CAP {
            entry.valid = false;
            entry.warnings.push(format!(
                "`MEMORY.md` exceeds Claude Code's startup limit ({} lines / {} bytes; cap is {CLAUDE_MEMORY_INDEX_LINE_CAP} lines or 25 KB)",
                entry.line_count, entry.byte_len
            ));
        } else if entry.line_count >= CLAUDE_MEMORY_INDEX_WARN_LINES || entry.byte_len >= CLAUDE_MEMORY_INDEX_WARN_BYTES
        {
            entry.warnings.push(format!(
                "`MEMORY.md` is near Claude Code's 200-line / 25 KB startup truncation cap ({} lines)",
                entry.line_count
            ));
        }
    }
    Some(entry)
}

fn parse_cursor_mdc(path: &Path, rel: &str) -> Option<AgentMemoryEntry> {
    let text = std::fs::read_to_string(path).ok()?;
    let meta = std::fs::metadata(path).ok()?;
    let fm = Frontmatter::parse(&text);
    let always_apply = fm.get("alwaysApply").is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let paths = if always_apply { Vec::new() } else { parse_globs(&fm) };
    let kind = if always_apply { AgentMemoryKind::Instruction } else { AgentMemoryKind::Rule };
    let title = fm
        .get("name")
        .map(|n| strip_ansi(n).trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| rel.to_owned());
    let description = frontmatter_description(&fm, &text);
    let line_count = count_lines(&text);
    let byte_len = meta.len();
    let modified_ms = modified_millis(&meta);
    let mut warnings = Vec::new();
    if !always_apply && paths.is_empty() && fm.get("description").is_none_or(|d| d.trim().is_empty()) {
        warnings.push(
            "Manual Cursor rule (`alwaysApply: false` with no `globs` or `description`): only loads when `@`-mentioned"
                .into(),
        );
    }
    Some(AgentMemoryEntry {
        id: entry_id(AgentMemorySource::CursorWorkspace, rel),
        title,
        description,
        kind,
        source: AgentMemorySource::CursorWorkspace,
        also_in: Vec::new(),
        path: path.to_path_buf().into(),
        paths,
        category: None,
        approx_tokens: estimate_tokens(&text),
        line_count,
        byte_len,
        modified_ms,
        writable: false,
        valid: true,
        warnings,
        plugin_id: None,
        plugin_name: None,
    })
}

fn parse_entry(
    path: &Path,
    rel: &str,
    source: AgentMemorySource,
    forced_kind: Option<AgentMemoryKind>,
    writable: bool,
    import_boundary: Option<&Path>,
) -> Option<AgentMemoryEntry> {
    let text = std::fs::read_to_string(path).ok()?;
    let meta = std::fs::metadata(path).ok()?;
    let fm = Frontmatter::parse(&text);
    let paths = parse_globs(&fm);
    let kind =
        forced_kind.unwrap_or(if paths.is_empty() { AgentMemoryKind::Instruction } else { AgentMemoryKind::Rule });
    let title = fm
        .get("name")
        .map(|n| strip_ansi(n).trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| rel.to_owned());
    let description = frontmatter_description(&fm, &text);
    let category = fm
        .get("type")
        .or_else(|| fm.get("category"))
        .map(|c| strip_ansi(c).trim().to_owned())
        .filter(|c| !c.is_empty());
    let line_count = count_lines(&text);
    let byte_len = meta.len();
    let modified_ms = modified_millis(&meta);

    let mut warnings = Vec::new();
    if kind == AgentMemoryKind::Instruction && line_count > INSTRUCTION_WARN_LINES {
        warnings.push(format!(
            "{line_count} lines (over {INSTRUCTION_WARN_LINES}-line recommendation; consider moving procedures into path-scoped rules or skills)"
        ));
    }
    if let Some(boundary) = import_boundary
        && matches!(
            source,
            AgentMemorySource::Workspace
                | AgentMemorySource::ClaudeWorkspace
                | AgentMemorySource::ClaudeUser
                | AgentMemorySource::GithubWorkspace
                | AgentMemorySource::CopilotUser
        )
    {
        for broken in broken_imports(path, fm.body_text(&text), boundary) {
            warnings.push(format!("Unresolved `@{broken}` import"));
        }
    }

    Some(AgentMemoryEntry {
        id: entry_id(source, rel),
        title,
        description,
        kind,
        source,
        also_in: Vec::new(),
        path: path.to_path_buf().into(),
        paths,
        category,
        approx_tokens: estimate_tokens(&text),
        line_count,
        byte_len,
        modified_ms,
        writable,
        valid: true,
        warnings,
        plugin_id: None,
        plugin_name: None,
    })
}

/// Detects when a `CLAUDE.md` file contains only a single `@AGENTS.md` (or `@./AGENTS.md`)
/// import and no additional instructions, returning the canonical target path so the two
/// collapse into one unified row.
fn sole_import_target(path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.lines().count() != 1 {
        return None;
    }
    let rel = trimmed.strip_prefix('@')?.trim();
    if rel.is_empty() || rel.contains(char::is_whitespace) {
        return None;
    }
    let target = path.parent()?.join(rel);
    dunce::canonicalize(target).ok()
}

/// Checks `@path` imports outside Markdown fenced code blocks and inline code spans,
/// returning relative targets with a `.md` / `.mdc` / `.txt` / `.json` extension (or explicit `./` / `../`)
/// that do not exist on disk.
fn broken_imports(file_path: &Path, body: &str, _boundary: &Path) -> Vec<String> {
    let Some(base_dir) = file_path.parent() else { return Vec::new() };
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    let mut in_fence = false;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        for token in outside_inline_code_tokens(raw_line) {
            let Some(after_at) = token.strip_prefix('@') else { continue };
            let candidate = after_at.trim_end_matches([',', '.', ';', ')', ']']);
            if candidate.is_empty() || candidate.contains("://") || candidate.starts_with('~') {
                continue;
            }
            let looks_like_import = candidate.starts_with("./")
                || candidate.starts_with("../")
                || candidate.ends_with(".md")
                || candidate.ends_with(".mdc")
                || candidate.ends_with(".txt");
            if !looks_like_import {
                continue;
            }
            let resolved =
                if Path::new(candidate).is_absolute() { PathBuf::from(candidate) } else { base_dir.join(candidate) };
            if !resolved.exists() && seen.insert(candidate.to_owned()) {
                missing.push(candidate.to_owned());
            }
        }
    }
    missing
}

fn outside_inline_code_tokens(line: &str) -> Vec<&str> {
    let mut non_code = Vec::new();
    for (idx, part) in line.split('`').enumerate() {
        if idx % 2 == 0 {
            non_code.extend(part.split_whitespace());
        }
    }
    non_code
}

fn estimate_tokens(text: &str) -> u32 {
    let chars = text.chars().count();
    if chars == 0 { 0 } else { (chars.div_ceil(4)) as u32 }
}

fn count_lines(text: &str) -> u32 {
    if text.is_empty() { 0 } else { text.lines().count() as u32 }
}

fn modified_millis(meta: &std::fs::Metadata) -> Option<f64> {
    let mtime = meta.modified().ok()?;
    let dur = mtime.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_millis() as f64)
}

fn monorepo_subdirs(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    if max_depth == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for dir in sorted_entries(root) {
        let Some(name) = file_name(&dir) else { continue };
        if SKIP_MONOREPO_DIRS.contains(&name.as_str()) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&dir) else { continue };
        if !meta.file_type().is_dir() {
            continue;
        }
        let has_memory = dir.join("AGENTS.md").is_file()
            || dir.join("CLAUDE.md").is_file()
            || dir.join("GEMINI.md").is_file()
            || dir.join(".claude/rules").is_dir()
            || dir.join(".cursor/rules").is_dir();
        if has_memory {
            out.push(dir.clone());
        }
        if max_depth > 1 {
            out.extend(monorepo_subdirs(&dir, max_depth - 1));
        }
    }
    out
}

fn markdown_files(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    files_matching_suffix(root, ".md", max_depth)
}

fn files_matching_suffix(root: &Path, suffix: &str, max_depth: usize) -> Vec<PathBuf> {
    if max_depth == 0 || !root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for path in sorted_entries(root) {
        if path.is_dir() {
            if max_depth > 1 {
                out.extend(files_matching_suffix(&path, suffix, max_depth - 1));
            }
        } else if file_name(&path).is_some_and(|n| n.ends_with(suffix)) {
            out.push(path);
        }
    }
    out
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| file_name(p).is_some_and(|n| !n.starts_with('.')))
        .collect();
    paths.sort();
    paths
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_owned)
}

fn rel_from(base: &Path, path: &Path) -> String {
    path.strip_prefix(base).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

fn truncate(s: &str) -> String {
    match s.char_indices().nth(MAX_DESCRIPTION_CHARS) {
        Some((i, _)) => format!("{}…", s[..i].trim_end()),
        None => s.to_owned(),
    }
}

fn frontmatter_description(fm: &Frontmatter, text: &str) -> String {
    let raw =
        fm.get("description").map(|d| strip_ansi(d).trim().to_owned()).filter(|d| !d.is_empty()).unwrap_or_else(|| {
            fm.body_text(text)
                .lines()
                .map(strip_ansi)
                .map(|l| l.trim().trim_start_matches(['#', '-', '*']).trim().to_owned())
                .find(|l| !l.is_empty() && !l.starts_with("<!--"))
                .unwrap_or_default()
        });
    truncate(&raw)
}

fn parse_globs(meta: &Frontmatter) -> Vec<String> {
    for key in ["paths", "applyTo", "globs"] {
        if let Some(items) = meta.list(key) {
            let cleaned: Vec<String> =
                items.iter().map(|s| strip_ansi(s).trim().to_owned()).filter(|s| !s.is_empty()).collect();
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
        if let Some(raw) = meta.get(key) {
            let trimmed = strip_ansi(raw);
            let inner = trimmed.trim().strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(trimmed.trim());
            let cleaned: Vec<String> =
                inner.split(',').map(|p| unquote(p.trim()).trim().to_owned()).filter(|p| !p.is_empty()).collect();
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_duckdb_memory_across_two_windows_and_tracks_project_and_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let fe = tmp.path().join("frontend");
        let be = tmp.path().join("backend");
        std::fs::create_dir_all(&fe).unwrap();
        std::fs::create_dir_all(&be).unwrap();

        let shared_db = ide_store::memory_shared();

        let saved_fe = save_with_store(
            shared_db.clone(),
            &fe,
            None,
            "ui_framework",
            "Frontend uses React + DishUI components",
            vec!["frontend".into(), "ui".into()],
            None,
            MemoryOrigin::Manual,
            "user",
        )
        .unwrap();
        assert_eq!(saved_fe.origin, MemoryOrigin::Manual);
        assert_eq!(saved_fe.author, "user");
        assert_eq!(saved_fe.project_name, "frontend");
        assert_eq!(saved_fe.tier, MemoryTier::L1);
        // Pure DuckDB storage: should NOT create `.thoughtworks/memory.md` automatically.
        assert!(!fe.join(".thoughtworks").join("memory.md").exists());

        let saved_be = save_tiered_with_store(
            shared_db.clone(),
            &be,
            None,
            "api_design_principle",
            "Architecture principle: backend Salvo handlers enforce typed DTOs and idempotency.",
            vec!["architecture".into(), "backend".into()],
            None,
            MemoryOrigin::Auto,
            "thought-reverie",
            MemorySaveMeta {
                tier: MemoryTier::L3,
                confidence: Some(0.94),
                evidence_count: Some(5),
                generalizability: Some("Applies to all public HTTP/IPC mutation endpoints".into()),
                source_refs: vec![MemorySourceRef {
                    kind: "wiki".into(),
                    id: "api-guidelines".into(),
                    title: "API Guidelines".into(),
                    ..Default::default()
                }],
                parent_refs: vec![MemoryLineageRef {
                    project_key: saved_fe.project_key.clone(),
                    key: "ui_framework".into(),
                    tier: "l1".into(),
                    relation: "synthesized_from".into(),
                    weight: 0.9,
                }],
                distilled_ms: Some(1000.0),
            },
        )
        .unwrap();
        assert_eq!(saved_be.tier, MemoryTier::L3);
        assert_eq!(saved_be.evidence_count, 5);

        let all = list_with_store(shared_db.clone(), &fe, true);
        assert_eq!(all.len(), 2);

        let section = MemoryStore::with_store(shared_db.clone(), &fe)
            .recall_prompt_section("Architecture principle Salvo")
            .unwrap();
        assert!(section.contains("intent=\"strategic\""));
        assert!(section.contains("L3"));
        assert!(section.contains("Boundary:"));
    }

    #[test]
    fn legacy_memory_json_is_retired_once_so_reset_does_not_resurrect_it() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let project_dir = tmp.path().join("proj");
        std::fs::create_dir_all(project_dir.join(".thoughtworks")).unwrap();
        let legacy_file = project_dir.join(".thoughtworks").join("memory.json");
        std::fs::write(
            &legacy_file,
            r#"[{"key":"dishui","content":"paper theme","tags":["ui"],"updated_ms":1000,"origin":"manual","author":"user"}]"#,
        )
        .unwrap();

        let store = ide_store::memory_store(&data_dir);
        let items = list_with_store(store.clone(), &project_dir, true);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, "dishui");
        assert!(!legacy_file.exists(), "legacy memory.json should be retired after import");
        assert!(ide_store::legacy::retired_path(&legacy_file).is_file());

        // Resetting `thoughtworks.duckdb` must stay empty on subsequent reads.
        store.reset_to_new().unwrap();
        let after_reset = list_with_store(store, &project_dir, true);
        assert!(after_reset.is_empty(), "retired legacy memory.json must not resurrect after reset");
    }

    #[test]
    fn user_can_edit_and_delete_reverie_auto_memories_including_key_only_projects() {
        let tmp = tempfile::tempdir().unwrap();
        let current = tmp.path().join("current-project");
        std::fs::create_dir_all(&current).unwrap();
        let db = ide_store::memory_shared();

        // Simulate a ThoughtReverie-generated auto memory for another project without a local project_root.
        let repo = MemoryRepo::new(db.clone());
        let reverie_row = AgentMemoryRow::with_defaults(
            "closed-proj-key".into(),
            "ClosedRepo".into(),
            String::new(),
            "reverie_note".into(),
            "Q: Why?\nA: Original Reverie synthesis.".into(),
            vec!["reverie".into(), "qa".into()],
            "auto".into(),
            "thought-reverie".into(),
            1_700_000_000_000,
        );
        repo.upsert(&reverie_row, None).unwrap();

        // User edits it via target_project = "closed-proj-key": must update in place, not duplicate.
        let edited = save_tiered_with_store(
            db.clone(),
            &current,
            Some("closed-proj-key"),
            "reverie_note",
            "Q: Why?\nA: User-refined synthesis.",
            vec!["reverie".into(), "qa".into(), "edited".into()],
            Some("reverie_note"),
            MemoryOrigin::Auto,
            "thought-reverie",
            MemorySaveMeta::default(),
        )
        .unwrap();
        assert_eq!(edited.project_key, "closed-proj-key");
        assert_eq!(edited.project_name, "ClosedRepo");
        assert_eq!(edited.content, "Q: Why?\nA: User-refined synthesis.");

        let all = list_with_store(db.clone(), &current, true);
        assert_eq!(all.len(), 1);

        // User deletes the Reverie-generated memory cleanly.
        let deleted = delete_with_store(db.clone(), &current, Some("closed-proj-key"), "reverie_note").unwrap();
        assert!(deleted);
        assert!(list_with_store(db, &current, true).is_empty());
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn discovers_multi_agent_memories_normalizes_globs_and_deduplicates_imports_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let home = tmp.path().join("home");

        write(&ws.join("AGENTS.md"), "# Repo Rules\nAlways run targeted tests first.\n");
        // Thin `@AGENTS.md` wrapper in `CLAUDE.md` collapses onto `AGENTS.md`.
        write(&ws.join("CLAUDE.md"), "@AGENTS.md\n");
        write(
            &ws.join(".claude/rules/api.md"),
            "---\npaths:\n  - \"crates/**/*.rs\"\n---\nValidate all RPC arguments.\n",
        );
        write(
            &ws.join(".github/instructions/ts.instructions.md"),
            "---\ndescription: \"TypeScript UI standards\"\napplyTo: \"src/**/*.ts, src/**/*.tsx\"\n---\nUse CSS modules.\n",
        );
        write(
            &ws.join(".cursor/rules/react.mdc"),
            "---\ndescription: React conventions\nglobs: src/features/**/*.tsx\nalwaysApply: false\n---\nPrefer named exports.\n",
        );
        write(&ws.join("GEMINI.md"), "Use concise summaries.\n");
        write(&ws.join("packages/sub/AGENTS.md"), "Subpackage build note.\n");

        // Claude auto-memory + near-cap `MEMORY.md`
        let escaped = crate::native::claude::history::escape(&dunce::canonicalize(&ws).unwrap());
        let claude_mem = home.join(".claude/projects").join(escaped).join("memory");
        let long_index = (0..205).map(|i| format!("- item {i}")).collect::<Vec<_>>().join("\n");
        write(&claude_mem.join("MEMORY.md"), &long_index);
        write(
            &claude_mem.join("feedback_tests.md"),
            "---\ntype: feedback\ndescription: Run targeted vitest first\n---\nAvoid running full suite on single-file edits.\n",
        );

        // Codex auto-memory + Hermes profile memory + Gemini user instructions
        write(&home.join(".codex/memories/MEMORY.md"), "Codex consolidated index\n");
        write(&home.join(".codex/memories/rollout_summaries/r1.md"), "Rollout 1 summary\n");
        write(&home.join(".hermes/profile.yaml"), "display_name: default\n");
        write(&home.join(".hermes/memories/MEMORY.md"), "Hermes agent note\n");
        write(&home.join(".hermes/memories/USER.md"), "Hermes user profile\n");
        write(&home.join(".gemini/GEMINI.md"), "\x1b[31mPrefer dark mode mocks\x1b[0m\n");

        let found = discover_memories(std::slice::from_ref(&ws), Some(&home));

        // `CLAUDE.md` collapsed onto `AGENTS.md`
        let agents_md = found.iter().find(|e| e.id == "workspace::AGENTS.md").unwrap();
        assert!(agents_md.also_in.contains(&AgentMemorySource::ClaudeWorkspace));
        assert!(!found.iter().any(|e| e.id == "claudeWorkspace::CLAUDE.md"));

        // Glob normalization across Claude (`paths`), Copilot (`applyTo`), and Cursor (`globs`)
        let claude_rule = found.iter().find(|e| e.id == "claudeWorkspace::.claude/rules/api.md").unwrap();
        assert_eq!(claude_rule.kind, AgentMemoryKind::Rule);
        assert_eq!(claude_rule.paths, ["crates/**/*.rs"]);

        let copilot_rule =
            found.iter().find(|e| e.id == "githubWorkspace::.github/instructions/ts.instructions.md").unwrap();
        assert_eq!(copilot_rule.paths, ["src/**/*.ts", "src/**/*.tsx"]);
        assert_eq!(copilot_rule.description, "TypeScript UI standards");

        let cursor_rule = found.iter().find(|e| e.id == "cursorWorkspace::.cursor/rules/react.mdc").unwrap();
        assert_eq!(cursor_rule.kind, AgentMemoryKind::Rule);
        assert_eq!(cursor_rule.paths, ["src/features/**/*.tsx"]);

        // Monorepo subpackage discovered
        assert!(found.iter().any(|e| e.id == "workspace::packages/sub/AGENTS.md"));

        // Claude `MEMORY.md` cap warning & feedback category
        let claude_idx = found.iter().find(|e| e.id == "claudeAuto::MEMORY.md").unwrap();
        assert!(!claude_idx.valid);
        assert!(claude_idx.warnings.iter().any(|w| w.contains("exceeds Claude Code's startup limit")));
        let feedback = found.iter().find(|e| e.id == "claudeAuto::feedback_tests.md").unwrap();
        assert_eq!(feedback.category.as_deref(), Some("feedback"));
        assert!(feedback.writable);

        // ANSI stripped on the user's Gemini instructions
        let personal = found.iter().find(|e| e.id == "geminiUser::GEMINI.md").unwrap();
        assert_eq!(personal.description, "Prefer dark mode mocks");

        // Codex & Hermes discovered
        assert!(found.iter().any(|e| e.id == "codexAuto::MEMORY.md"));
        assert!(found.iter().any(|e| e.id == "hermesAuto::USER.md"));
    }

    #[test]
    fn broken_imports_ignore_markdown_code_fences_and_inline_spans() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        write(&ws.join("docs/real.md"), "Real doc\n");
        write(
            &ws.join("CLAUDE.md"),
            "See @docs/real.md and `@docs/inline-ignored.md`.\n```md\n@docs/fence-ignored.md\n```\nAlso @docs/missing.md\n",
        );
        let found = discover_memories(&[ws.to_path_buf()], None);
        let entry = found.iter().find(|e| e.id == "claudeWorkspace::CLAUDE.md").unwrap();
        assert_eq!(entry.warnings, ["Unresolved `@docs/missing.md` import"]);
    }

    #[test]
    fn policy_resolution_enforces_workspace_trust_and_provider_capabilities() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        let home = tmp.path().join("home");
        write(&ws.join("AGENTS.md"), "Workspace instructions\n");
        write(&home.join(".hermes/profile.yaml"), "display_name: default\n");

        let entries = discover_memories(std::slice::from_ref(&ws), Some(&home));

        let mut ws_settings = AgentMemorySettings::default();
        ws_settings
            .providers
            .insert("claude".into(), crate::AgentProviderMemoryPolicy { auto_memory: AutoMemoryMode::ReadWrite });
        ws_settings
            .providers
            .insert("codex".into(), crate::AgentProviderMemoryPolicy { auto_memory: AutoMemoryMode::Off });

        let untrusted = MemoryPolicy {
            user: AgentMemorySettings::default(),
            workspace: ws_settings,
            workspace_trusted: false,
            workspace_roots: vec![ws.clone()],
        };
        let cat = resolve_catalog(entries.clone(), None, &untrusted, Some(&home));
        assert!(!cat.workspace_trusted);
        // Untrusted workspace cannot enable Claude auto-memory, but can turn Codex auto-memory off.
        let claude = cat.providers.iter().find(|p| p.provider == "claude").unwrap();
        assert_eq!((claude.mode, claude.origin), (AutoMemoryMode::Inherit, AgentMemoryOrigin::None));
        assert_eq!(claude.supported_modes, [AutoMemoryMode::Inherit, AutoMemoryMode::ReadWrite, AutoMemoryMode::Off]);
        let codex = cat.providers.iter().find(|p| p.provider == "codex").unwrap();
        assert_eq!((codex.mode, codex.origin), (AutoMemoryMode::Off, AgentMemoryOrigin::Workspace));
        let hermes = cat.providers.iter().find(|p| p.provider == "hermes").unwrap();
        assert!(hermes.native_config_only);
        assert_eq!((hermes.mode, hermes.origin), (AutoMemoryMode::ReadWrite, AgentMemoryOrigin::Native));

        // Session override wins in a trusted workspace, and unsupported modes are ignored.
        let trusted = MemoryPolicy { workspace_trusted: true, ..untrusted };
        let session_ro = AgentMemoryOverrides { auto_memory: Some(AutoMemoryMode::ReadOnly) };
        assert_eq!(
            resolve_provider_auto_memory("claude", Some(&session_ro), &trusted),
            (AutoMemoryMode::ReadWrite, AgentMemoryOrigin::Workspace)
        );
        assert_eq!(
            resolve_provider_auto_memory("codex", Some(&session_ro), &trusted),
            (AutoMemoryMode::ReadOnly, AgentMemoryOrigin::Session)
        );
        // External ACP adapters and unsupported providers never report ThoughtWorks auto-memory control.
        assert!(supported_auto_memory_modes("claude-acp").is_empty());
        assert!(supported_auto_memory_modes("codex-acp").is_empty());
        assert!(supported_auto_memory_modes("copilot").is_empty());
        assert!(supported_auto_memory_modes("cursor").is_empty());
    }

    #[test]
    fn builds_delivery_only_for_native_claude_and_codex_and_keeps_hermes_explicit() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        write(&home.join(".hermes/profile.yaml"), "display_name: default\n");

        // Claude: Inherit -> None, ReadWrite -> true, Off -> false, ReadOnly -> None
        assert_eq!(build_delivery("claude", AutoMemoryMode::Inherit), None);
        assert_eq!(build_delivery("claude", AutoMemoryMode::ReadOnly), None);
        assert_eq!(build_delivery("claude", AutoMemoryMode::ReadWrite).unwrap().claude_auto_memory, Some(true));
        assert_eq!(build_delivery("claude", AutoMemoryMode::Off).unwrap().claude_auto_memory, Some(false));

        // Codex: ReadWrite / ReadOnly / Off
        assert_eq!(build_delivery("codex", AutoMemoryMode::Inherit), None);
        let codex_ro = build_delivery("codex", AutoMemoryMode::ReadOnly).unwrap();
        assert_eq!(codex_ro.codex_use_memories, Some(true));
        assert_eq!(codex_ro.codex_generate_memories, Some(false));
        let codex_off = build_delivery("codex", AutoMemoryMode::Off).unwrap();
        assert_eq!(codex_off.codex_use_memories, Some(false));
        assert_eq!(codex_off.codex_generate_memories, Some(false));

        // Copilot, ACP, Hermes produce no session delivery and never touch Hermes config.yaml
        assert_eq!(build_delivery("copilot", AutoMemoryMode::Off), None);
        assert_eq!(build_delivery("acp", AutoMemoryMode::Off), None);
        assert_eq!(build_delivery("hermes", AutoMemoryMode::Off), None);
        assert!(!home.join(".hermes/config.yaml").exists());

        // Explicit Hermes toggle updates config.yaml directly and rejects unsupported modes
        assert!(set_hermes_auto_memory("hermes", AutoMemoryMode::ReadOnly, Some(&home)).is_err());
        set_hermes_auto_memory("hermes", AutoMemoryMode::Off, Some(&home)).unwrap();
        assert_eq!(read_hermes_config_memory_mode(&home.join(".hermes")), Some(AutoMemoryMode::Off));
    }

    #[test]
    fn legacy_settings_and_overrides_deserialize_cleanly() {
        let legacy_settings: AgentMemorySettings = serde_json::from_str(
            r#"{
                "autoMemory": "readOnly",
                "providers": { "codex": { "autoMemory": "off" } },
                "entries": { "workspace::AGENTS.md": { "mode": "off" } }
            }"#,
        )
        .unwrap();
        assert_eq!(legacy_settings.providers["codex"].auto_memory, AutoMemoryMode::Off);

        let legacy_overrides: AgentMemoryOverrides = serde_json::from_str(
            r#"{
                "autoMemory": "off",
                "entries": { "workspace::AGENTS.md": "off" }
            }"#,
        )
        .unwrap();
        assert_eq!(legacy_overrides.auto_memory, Some(AutoMemoryMode::Off));
    }

    #[test]
    fn create_promote_delete_and_reset_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&ws).unwrap();

        // Reject path traversal in a new rule's name
        assert!(
            create_memory(
                &CreateAgentMemoryInput {
                    scope: McpScope::Workspace,
                    target: AgentMemoryCreateTarget::ClaudeRule,
                    name: "../evil".into(),
                    description: None,
                    paths: Vec::new(),
                    content: "bad".into(),
                },
                Some(&ws),
                Some(&home),
            )
            .is_err()
        );

        // Simulate Claude auto-memory note and promote it into `AGENTS.md` with source cleanup
        let escaped = crate::native::claude::history::escape(&dunce::canonicalize(&ws).unwrap());
        let note_path = home.join(".claude/projects").join(escaped).join("memory/feedback_lint.md");
        write(&note_path, "---\ntype: feedback\n---\nRun `pnpm lint` before pushing.\n");

        let found = discover_memories(std::slice::from_ref(&ws), Some(&home));
        let promoted = promote_memory(
            &PromoteAgentMemoryInput {
                source_id: "claudeAuto::feedback_lint.md".into(),
                heading: Some("Verification".into()),
                remove_source: true,
            },
            &found,
            &ws,
        )
        .unwrap();
        assert_eq!(promoted, ws.join("AGENTS.md"));
        assert!(!note_path.exists());
        let agents_text = std::fs::read_to_string(ws.join("AGENTS.md")).unwrap();
        assert!(agents_text.contains("## Verification\n\nRun `pnpm lint` before pushing."));

        // Curated `AGENTS.md` refuses `delete_memory`
        let found2 = discover_memories(std::slice::from_ref(&ws), Some(&home));
        assert!(delete_memory("workspace::AGENTS.md", &found2).is_err());

        // Provider reset clears Codex memories
        write(&home.join(".codex/memories/MEMORY.md"), "stale\n");
        assert_eq!(reset_provider_memory("codex", std::slice::from_ref(&ws), Some(&home)).unwrap(), 1);
        assert!(!home.join(".codex/memories/MEMORY.md").exists());
    }
}
