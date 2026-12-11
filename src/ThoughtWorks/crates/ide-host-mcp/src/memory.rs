//! ThoughtWorks Cross-Window Tiered Shared Memory MCP tools (dedicated `memory.duckdb`).
//!
//! Exposed on the built-in IDE MCP server so **all** coding agents across **all open
//! windows** (Claude Code, Codex, Antigravity, Cursor, Kiro, ThoughtWorker, etc.) share
//! tiered L1/L2/L3 memories stored in ThoughtWorks' dedicated DuckDB (`memory.duckdb`) with:
//! - adaptive query-intent tier weighting (`Strategic` / `Diagnostic` / `Balanced`),
//! - anti-overfitting confidence & evidence calibration,
//! - source literature provenance (`sourceRefs`) and cross-tier lineage (`parentRefs`),
//! - project scope (`projectKey`, `projectName`, `projectRoot`, or `"__global__"`),
//! - `author` and `origin` (`manual` | `auto`).

use crate::tool::{Output, Param, ParamType, Tool};
use ide_agent::{MemoryLineageRef, MemoryOrigin, MemorySaveMeta, MemorySourceRef, MemoryTier};
use ide_core::IdeError;
use serde_json::json;

pub fn tools() -> Vec<Tool> {
    vec![memory_list(), memory_search(), memory_save(), memory_delete()]
}

fn memory_list() -> Tool {
    Tool::new(
        "memory_list",
        "List tiered (L1/L2/L3) shared memories stored in ThoughtWorks' dedicated cross-window DuckDB store, \
         including tier, confidence, evidence count, applicability boundary, source literature refs, cross-tier \
         parent lineage, project provenance, origin (`manual` or `auto`), author, and timestamp.",
        |call| async move {
            let tier = call.opt_str("tier")?.map(|raw| MemoryTier::parse(&raw)).transpose()?;
            let tag = call.opt_str("tag")?;
            let author = call.opt_str("author")?;
            let project = call.opt_str("project")?;
            let all_projects = call.flag("allProjects", true)?;
            let origin = call.opt_str("origin")?.map(|raw| MemoryOrigin::parse(&raw)).transpose()?;
            let limit = call.opt_i64("limit")?.unwrap_or(50).clamp(1, 100) as usize;
            let store = ide_store::memory_store(&call.host.data_dir);
            let res = ide_agent::memory::search_weighted_with_store(
                store.clone(),
                call.root(),
                "",
                tier,
                tag.as_deref(),
                author.as_deref(),
                origin,
                project.as_deref(),
                all_projects,
                limit,
            );
            let stats = ide_agent::memory::stats_with_store(store, call.root());
            Output::json(json!({ "memories": res.items, "stats": stats }))
        },
    )
    .param(Param::optional("allProjects", ParamType::Boolean, "Include memories from all open/saved projects (default true)."))
    .param(Param::optional("project", ParamType::String, "Optional project filter: project name, root path, `current`, or `global`."))
    .param(Param::optional("tier", ParamType::String, "Optional memory tier filter: `l1` (surface), `l2` (synthesized pattern), or `l3` (deep principle)."))
    .param(Param::optional("tag", ParamType::String, "Optional tag filter (case-insensitive)."))
    .param(Param::optional("author", ParamType::String, "Optional author/agent filter (e.g. `claude`, `codex`, `thought-reverie`, `user`)."))
    .param(Param::optional("origin", ParamType::String, "Optional origin filter: `manual` or `auto`."))
    .param(Param::optional("limit", ParamType::Integer, "Maximum memories to return (1..=100, default 50)."))
}

fn memory_search() -> Tool {
    Tool::new(
        "memory_search",
        "Search ThoughtWorks cross-window tiered shared memories in DuckDB with adaptive query-intent tier weighting \
         (automatically boosts L3/L2 for architecture & principle queries and L1/L2 for concrete debugging queries), \
         hybrid vector + lexical matching, and anti-overfitting confidence/evidence scoring.",
        |call| async move {
            let query = call.str("query")?;
            let tier = call.opt_str("tier")?.map(|raw| MemoryTier::parse(&raw)).transpose()?;
            let tag = call.opt_str("tag")?;
            let author = call.opt_str("author")?;
            let project = call.opt_str("project")?;
            let all_projects = call.flag("allProjects", true)?;
            let origin = call.opt_str("origin")?.map(|raw| MemoryOrigin::parse(&raw)).transpose()?;
            let limit = call.opt_i64("limit")?.unwrap_or(15).clamp(1, 100) as usize;
            let store = ide_store::memory_store(&call.host.data_dir);
            let res = ide_agent::memory::search_weighted_with_store(
                store,
                call.root(),
                &query,
                tier,
                tag.as_deref(),
                author.as_deref(),
                origin,
                project.as_deref(),
                all_projects,
                limit,
            );
            Output::json(json!({
                "intent": res.intent,
                "tierWeights": { "l1": res.weight_l1, "l2": res.weight_l2, "l3": res.weight_l3 },
                "memories": res.items
            }))
        },
    )
    .param(Param::required("query", ParamType::String, "Search keywords or natural-language question."))
    .param(Param::optional("tier", ParamType::String, "Optional tier filter: `l1`, `l2`, or `l3`."))
    .param(Param::optional("allProjects", ParamType::Boolean, "Search across all projects (default true)."))
    .param(Param::optional("project", ParamType::String, "Optional project filter: project name, root path, `current`, or `global`."))
    .param(Param::optional("tag", ParamType::String, "Optional tag filter."))
    .param(Param::optional("author", ParamType::String, "Optional author/agent filter."))
    .param(Param::optional("origin", ParamType::String, "Optional origin filter: `manual` or `auto`."))
    .param(Param::optional("limit", ParamType::Integer, "Maximum results to return (1..=100, default 15)."))
}

fn memory_save() -> Tool {
    Tool::new(
        "memory_save",
        "Create or update a tiered (L1/L2/L3) shared memory entry in ThoughtWorks' dedicated cross-window DuckDB \
         store (`memory.duckdb`). Store **reusable, transferable technical knowledge** (framework/library integration \
         patterns, lifecycle/concurrency recipes, durable repo conventions, or generalizable pitfalls—e.g. \"How to \
         manage SQLAlchemy sessions in FastAPI?\"). Prefer `scope: \"global\"` for cross-project stack knowledge; \
         avoid saving ephemeral one-off bug-fix changelogs or transient current-state snapshots (put project-specific \
         architecture snapshots in LLM Wiki instead).",
        |call| async move {
            let key = call.str("key")?;
            let content = call.str("content")?;
            if key.trim().is_empty() || content.trim().is_empty() {
                return Err(IdeError::invalid("key and content are required"));
            }
            let tags = call.str_list("tags")?;
            let previous_key = call.opt_str("previousKey")?;
            let target_project = call.opt_str("scope")?.or(call.opt_str("project")?);
            let tier = match call.opt_str("tier")? {
                Some(raw) => MemoryTier::parse(&raw)?,
                None => MemoryTier::L1,
            };
            let confidence = call.opt_str("confidence")?.and_then(|s| s.parse::<f64>().ok());
            let evidence_count = call.opt_i64("evidenceCount")?.map(|n| n.max(1) as u32);
            let generalizability = call.opt_str("generalizability")?;
            let parent_keys = call.str_list("parentKeys")?;
            let parent_tier = match tier {
                MemoryTier::L3 => "l2",
                MemoryTier::L2 => "l1",
                MemoryTier::L1 => "l1",
            };
            let parent_refs: Vec<MemoryLineageRef> = parent_keys
                .into_iter()
                .filter(|k| !k.trim().is_empty())
                .map(|k| MemoryLineageRef {
                    project_key: String::new(),
                    key: k.trim().to_owned(),
                    tier: parent_tier.to_owned(),
                    relation: "distilled_from".to_owned(),
                    weight: 1.0,
                })
                .collect();
            let mut source_refs = Vec::new();
            if let Some(uri) = call.opt_str("sourceUri")? {
                let title = call.opt_str("sourceTitle")?.unwrap_or_else(|| uri.clone());
                let kind = call.opt_str("sourceKind")?.unwrap_or_else(|| {
                    if uri.starts_with("http://") || uri.starts_with("https://") {
                        "web".to_owned()
                    } else {
                        "file".to_owned()
                    }
                });
                source_refs.push(MemorySourceRef {
                    kind,
                    id: uri.clone(),
                    title,
                    uri: Some(uri),
                    ..Default::default()
                });
            }

            let origin = match call.opt_str("origin")? {
                Some(raw) => MemoryOrigin::parse(&raw)?,
                None => MemoryOrigin::Auto,
            };
            let author = call
                .opt_str("author")?
                .or(call.opt_str("agent")?)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if origin == MemoryOrigin::Manual {
                        "user".to_owned()
                    } else if !call.client.trim().is_empty() && call.client != "MCP client" {
                        call.client.clone()
                    } else {
                        "agent".to_owned()
                    }
                });
            let store = ide_store::memory_store(&call.host.data_dir);
            let saved = ide_agent::memory::save_tiered_with_store(
                store,
                call.root(),
                target_project.as_deref(),
                &key,
                &content,
                tags,
                previous_key.as_deref(),
                origin,
                &author,
                MemorySaveMeta {
                    tier,
                    confidence,
                    evidence_count,
                    generalizability,
                    source_refs,
                    parent_refs,
                    distilled_ms: None,
                },
            )?;
            call.host.notify_memory_changed();
            Output::json(saved)
        },
    )
    .write()
    .param(Param::required("key", ParamType::String, "Short unique memory key (e.g. `ui_framework`)."))
    .param(Param::required("content", ParamType::String, "Memory content to persist."))
    .param(Param::optional("tier", ParamType::String, "Memory abstraction tier: `l1` (default), `l2`, or `l3`."))
    .param(Param::optional("confidence", ParamType::String, "Optional calibrated confidence score `0.05..=1.0`."))
    .param(Param::optional("evidenceCount", ParamType::Integer, "Optional number of independent corroborating sources."))
    .param(Param::optional("generalizability", ParamType::String, "Optional applicability scope / anti-overfitting boundary notes."))
    .param(Param::optional("parentKeys", ParamType::StringList, "Optional upstream memory keys (e.g. L1 keys for L2, L2 keys for L3)."))
    .param(Param::optional("sourceUri", ParamType::String, "Optional linked source document URI (session/wiki/file/web URL)."))
    .param(Param::optional("sourceTitle", ParamType::String, "Optional human-readable title of the linked source document."))
    .param(Param::optional("sourceKind", ParamType::String, "Optional source kind: `session`, `wiki`, `file`, or `web`."))
    .param(Param::optional("tags", ParamType::StringList, "Optional list of tags."))
    .param(Param::optional("previousKey", ParamType::String, "When renaming an existing key, pass the previous key."))
    .param(Param::optional("scope", ParamType::String, "Storage scope: `project` (default, current project) or `global` (shared across all projects)."))
    .param(Param::optional("project", ParamType::String, "Optional target project root path or `global`."))
    .param(Param::optional(
        "author",
        ParamType::String,
        "Agent identifier or author name recording this memory (e.g. `claude`, `codex`, `antigravity`, `thought-agent`, `user`). Defaults to the connected MCP client name.",
    ))
    .param(Param::optional("agent", ParamType::String, "Alias of `author` for identifying the writing agent."))
    .param(Param::optional("origin", ParamType::String, "Origin marker: `auto` (default for agents) or `manual` (human-authored)."))
}

fn memory_delete() -> Tool {
    Tool::new(
        "memory_delete",
        "Delete an outdated shared memory entry by key (and optional projectKey or `global`).",
        |call| async move {
            let key = call.str("key")?;
            let project_key = call.opt_str("projectKey")?.or(call.opt_str("project")?);
            let store = ide_store::memory_store(&call.host.data_dir);
            let deleted = ide_agent::memory::delete_with_store(store, call.root(), project_key.as_deref(), &key)?;
            if deleted {
                call.host.notify_memory_changed();
            }
            Output::json(json!({ "key": key, "deleted": deleted }))
        },
    )
    .write()
    .param(Param::required("key", ParamType::String, "Memory key to delete."))
    .param(Param::optional("projectKey", ParamType::String, "Optional projectKey or `global` (defaults to current project)."))
    .param(Param::optional("project", ParamType::String, "Optional project root path or `global`."))
}

#[cfg(test)]
mod tests {
    use ide_host::Host;
    use ide_core::CancellationToken;
    use ide_mcp::ToolRegistry;
    use serde_json::Value;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_shares_memory_across_two_windows_via_duckdb() {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        let proj_a = base.join("frontend-win");
        let proj_b = base.join("backend-win");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        let host = std::sync::Arc::new(Host::new(crate::test_host_config(&base)));
        host.trust.decide(&proj_a, true, false).unwrap();
        host.trust.decide(&proj_b, true, false).unwrap();
        host.open_project("win-a", &proj_a).unwrap();
        host.open_project("win-b", &proj_b).unwrap();

        // Agent `claude` in Window A saves an L2 memory for `frontend-win`.
        let reg_a = crate::Registry::new(host.clone());
        let p_a = proj_a.clone();
        let saved_raw = tokio::task::spawn_blocking(move || {
            reg_a.call_with_client(
                &p_a,
                "memory_save",
                r#"{"key":"api_style","content":"Use camelCase JSON across services","tags":["api"],"tier":"l2","evidenceCount":3}"#,
                CancellationToken::new(),
                "claude",
            )
        })
        .await
        .unwrap()
        .unwrap();
        let saved: Value = serde_json::from_str(&saved_raw).unwrap();
        assert_eq!(saved["key"], "api_style");
        assert_eq!(saved["origin"], "auto");
        assert_eq!(saved["author"], "claude");
        assert_eq!(saved["projectName"], "frontend-win");
        assert_eq!(saved["tier"], "l2");

        // Agent `codex` in Window B (`backend-win`) searches and IMMEDIATELY sees Window A's memory via DuckDB!
        let reg_b = crate::Registry::new(host.clone());
        let p_b = proj_b.clone();
        let search_raw = tokio::task::spawn_blocking(move || {
            reg_b.call_with_client(
                &p_b,
                "memory_search",
                r#"{"query":"camelCase","author":"claude","project":"frontend-win"}"#,
                CancellationToken::new(),
                "codex",
            )
        })
        .await
        .unwrap()
        .unwrap();
        let found: Value = serde_json::from_str(&search_raw).unwrap();
        let memories = found["memories"].as_array().unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0]["author"], "claude");
        assert_eq!(memories[0]["projectName"], "frontend-win");
        assert_eq!(memories[0]["tier"], "l2");
        assert!(found["tierWeights"]["l3"].as_f64().unwrap() > 0.0);

        host.close_project("win-a");
        host.close_project("win-b");
    }
}
