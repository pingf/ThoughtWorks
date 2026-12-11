//! IPC commands for inspecting, diagnosing, compacting, cleaning, and editing ThoughtWorks'
//! built-in embedded DuckDB databases (`thoughtworks.duckdb`, `memory.duckdb`, `agent-context.duckdb`,
//! `wiki.duckdb`, and optional `project.duckdb`).

use crate::Host;
use ide_command::command;
use ide_core::{IdeError, IdeResult};
use ide_store::Store;
use ide_store::inspector::{
    BuiltinCellInput, BuiltinCleanupResult, BuiltinCompactResult, BuiltinDbInfo, BuiltinDiagnosticReport,
    BuiltinQueryResult, BuiltinResetResult, BuiltinTableSchema, BuiltinTableSummary,
};
use std::path::PathBuf;

fn resolve_store(host: &Host, window: &str, db: &str, write: bool) -> IdeResult<(String, String, Store)> {
    match db {
        "app" => Ok((
            "app".to_owned(),
            format!("Thought App ({})", ide_store::APP_DB),
            ide_store::app_store(&host.data_dir),
        )),
        "memory" => Ok((
            "memory".to_owned(),
            format!("Shared Memory ({})", ide_store::MEMORY_DB),
            ide_store::memory_store(&host.data_dir),
        )),
        "agent-context" => Ok((
            "agent-context".to_owned(),
            format!("Agent Context ({})", ide_store::AGENT_CONTEXT_DB),
            host.agent_context().store().clone(),
        )),
        "wiki" => Ok((
            "wiki".to_owned(),
            format!("Knowledge Wiki ({})", ide_store::WIKI_DB),
            host.wiki().store().clone(),
        )),
        "project" => {
            let owner = host.owner_window(window);
            let project = host
                .project(owner)
                .ok()
                .filter(|p| !p.light)
                .ok_or_else(|| IdeError::not_found("No local project is open in this window"))?;
            if write {
                project.require_trust()?;
            }
            let db_path = ide_core::project_dir::path(&project.root, ide_store::PROJECT_DB);
            if !db_path.is_file() {
                return Err(IdeError::not_found(format!(
                    "Project database does not exist yet ({})",
                    db_path.display()
                )));
            }
            let project_name = project
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| project.root.display().to_string());
            Ok((
                "project".to_owned(),
                format!("Project: {project_name} ({})", ide_store::PROJECT_DB),
                ide_store::project_store(&project.root),
            ))
        }
        other => Err(IdeError::invalid(format!("Unknown built-in DuckDB database `{other}`"))),
    }
}

fn collect_stores(host: &Host, window: &str) -> Vec<(String, String, Store)> {
    let mut stores = Vec::with_capacity(5);
    for id in ["app", "memory", "agent-context", "wiki", "project"] {
        if let Ok(entry) = resolve_store(host, window, id, false) {
            stores.push(entry);
        }
    }
    stores
}

fn collect_scan_dirs(host: &Host, window: &str) -> Vec<(String, PathBuf)> {
    let mut dirs = vec![("data".to_owned(), host.data_dir.clone())];
    let owner = host.owner_window(window);
    if let Ok(project) = host.project(owner)
        && !project.light
    {
        let project_dir = project.root.join(ide_core::project_dir::DIR);
        if project_dir.is_dir() {
            dirs.push(("project".to_owned(), project_dir));
        }
    }
    dirs
}

fn maybe_notify_side_effects(host: &Host, db: &str, table_or_sql: &str) {
    let lower = table_or_sql.to_ascii_lowercase();
    if db == "memory"
        && (lower.contains("agent_memory") || lower.contains("memory_lineage") || lower.contains("memory_state"))
    {
        host.notify_memory_changed();
    }
}

/// Lists all available built-in embedded DuckDB databases with live file size, block usage, and row totals.
#[command(trust = always)]
pub async fn store_inspector_databases(host: &Host, window: &str) -> IdeResult<Vec<BuiltinDbInfo>> {
    let stores = collect_stores(host, window);
    host.blocking(move || {
        let mut out = Vec::with_capacity(stores.len());
        for (id, name, store) in stores {
            out.push(ide_store::inspector::db_info(&store, &id, &name)?);
        }
        Ok(out)
    })
    .await
}

/// Lists all user tables in the selected built-in database grouped by functional module.
#[command(trust = always)]
pub async fn store_inspector_tables(host: &Host, window: &str, db: String) -> IdeResult<Vec<BuiltinTableSummary>> {
    let (_, _, store) = resolve_store(host, window, &db, false)?;
    host.blocking(move || Ok(ide_store::inspector::list_tables(&store)?)).await
}

/// Returns lightweight table+column schema for every table in `db` to power SQL autocomplete.
#[command(trust = always)]
pub async fn store_inspector_schema_all(host: &Host, window: &str, db: String) -> IdeResult<Vec<BuiltinTableSchema>> {
    let (_, _, store) = resolve_store(host, window, &db, false)?;
    host.blocking(move || Ok(ide_store::inspector::schema_completion(&store)?)).await
}

/// Inspects a table's columns, indexes, exact row count, and raw CREATE TABLE DDL.
#[command(trust = always)]
pub async fn store_inspector_describe(
    host: &Host,
    window: &str,
    db: String,
    table: String,
) -> IdeResult<BuiltinTableSchema> {
    let (_, _, store) = resolve_store(host, window, &db, false)?;
    host.blocking(move || Ok(ide_store::inspector::describe_table(&store, &table)?)).await
}

/// Paginated table browse with optional full-row text search and column sorting.
#[command(trust = always)]
#[allow(clippy::too_many_arguments)]
pub async fn store_inspector_browse(
    host: &Host,
    window: &str,
    db: String,
    table: String,
    search: Option<String>,
    order_by: Option<String>,
    desc: bool,
    limit: Option<u32>,
    offset: Option<u32>,
) -> IdeResult<BuiltinQueryResult> {
    let (_, _, store) = resolve_store(host, window, &db, false)?;
    let limit = limit.unwrap_or(50) as usize;
    let offset = offset.unwrap_or(0) as usize;
    host.blocking(move || {
        Ok(ide_store::inspector::browse_table(
            &store,
            &table,
            search.as_deref(),
            order_by.as_deref(),
            desc,
            limit,
            offset,
        )?)
    })
    .await
}

/// Inserts a new row into a built-in DuckDB table.
#[command(trust = always)]
pub async fn store_inspector_insert_row(
    host: &Host,
    window: &str,
    db: String,
    table: String,
    values: Vec<BuiltinCellInput>,
) -> IdeResult<u32> {
    let (_, _, store) = resolve_store(host, window, &db, true)?;
    let table_for_notify = table.clone();
    let inserted = host
        .blocking(move || Ok(ide_store::inspector::insert_row(&store, &table, &values)?))
        .await?;
    maybe_notify_side_effects(host, &db, &table_for_notify);
    Ok(inserted)
}

/// Updates an existing row identified by primary keys or `__rowid__`.
#[command(trust = always)]
pub async fn store_inspector_update_row(
    host: &Host,
    window: &str,
    db: String,
    table: String,
    keys: Vec<BuiltinCellInput>,
    updates: Vec<BuiltinCellInput>,
) -> IdeResult<u32> {
    let (_, _, store) = resolve_store(host, window, &db, true)?;
    let table_for_notify = table.clone();
    let updated = host
        .blocking(move || Ok(ide_store::inspector::update_row(&store, &table, &keys, &updates)?))
        .await?;
    maybe_notify_side_effects(host, &db, &table_for_notify);
    Ok(updated)
}

/// Deletes one or more rows identified by their key sets (primary keys or `__rowid__`).
#[command(trust = always)]
pub async fn store_inspector_delete_rows(
    host: &Host,
    window: &str,
    db: String,
    table: String,
    key_sets: Vec<Vec<BuiltinCellInput>>,
) -> IdeResult<u32> {
    let (_, _, store) = resolve_store(host, window, &db, true)?;
    let table_for_notify = table.clone();
    let deleted = host
        .blocking(move || Ok(ide_store::inspector::delete_rows(&store, &table, &key_sets)?))
        .await?;
    maybe_notify_side_effects(host, &db, &table_for_notify);
    Ok(deleted)
}

/// Executes a custom SQL statement (SELECT / PRAGMA / DESCRIBE / SUMMARIZE / EXPLAIN or DML) on a built-in database.
#[command(trust = always)]
pub async fn store_inspector_query(
    host: &Host,
    window: &str,
    db: String,
    sql: String,
    limit: Option<u32>,
) -> IdeResult<BuiltinQueryResult> {
    let trimmed = sql.trim();
    let upper = trimmed.to_ascii_uppercase();
    let looks_read_only = upper.starts_with("SELECT")
        || upper.starts_with("WITH")
        || upper.starts_with("SHOW")
        || upper.starts_with("DESCRIBE")
        || upper.starts_with("DESC ")
        || upper.starts_with("SUMMARIZE")
        || upper.starts_with("EXPLAIN")
        || upper.starts_with("PRAGMA")
        || upper.starts_with("VALUES");
    let (_, _, store) = resolve_store(host, window, &db, !looks_read_only)?;
    let sql_for_notify = sql.clone();
    let limit = limit.unwrap_or(500) as usize;
    let result = host
        .blocking(move || Ok(ide_store::inspector::execute_sql(&store, &sql, limit)?))
        .await?;
    if !result.is_read_only_query {
        maybe_notify_side_effects(host, &db, &sql_for_notify);
    }
    Ok(result)
}

/// Runs `CHECKPOINT` on a built-in DuckDB database to flush WAL and reclaim unused storage blocks.
#[command(trust = always)]
pub async fn store_inspector_checkpoint(host: &Host, window: &str, db: String) -> IdeResult<BuiltinDbInfo> {
    let (id, name, store) = resolve_store(host, window, &db, true)?;
    host.blocking(move || Ok(ide_store::inspector::checkpoint_db(&store, &id, &name)?))
        .await
}

/// Runs live in-process DuckDB compaction (`COPY FROM DATABASE` + atomic swap) on one built-in store.
#[command(trust = always)]
pub async fn store_inspector_compact(
    host: &Host,
    window: &str,
    db: String,
    force: bool,
) -> IdeResult<BuiltinCompactResult> {
    let (id, name, store) = resolve_store(host, window, &db, true)?;
    host.blocking(move || Ok(ide_store::inspector::compact_store(&store, &id, &name, force)?))
        .await
}

/// Runs one-click health, fragmentation, and storage diagnosis across all built-in DuckDB stores.
#[command(trust = always)]
pub async fn store_inspector_diagnose(host: &Host, window: &str) -> IdeResult<BuiltinDiagnosticReport> {
    let stores = collect_stores(host, window);
    let scan_dirs = collect_scan_dirs(host, window);
    host.blocking(move || {
        let store_refs: Vec<(&str, &str, &Store)> =
            stores.iter().map(|(id, name, store)| (id.as_str(), name.as_str(), store)).collect();
        let dir_refs: Vec<(&str, &std::path::Path)> =
            scan_dirs.iter().map(|(tag, p)| (tag.as_str(), p.as_path())).collect();
        Ok(ide_store::inspector::diagnose_stores(&store_refs, &dir_refs)?)
    })
    .await
}

/// Executes user-selected cleanup targets (stale backup files, stale migration errors, archived
/// sessions, or cleanable history/cache tables) and optionally compacts affected databases.
#[command(trust = always)]
pub async fn store_inspector_cleanup(
    host: &Host,
    window: &str,
    target_ids: Vec<String>,
    compact_after: bool,
) -> IdeResult<BuiltinCleanupResult> {
    let touches_project = target_ids.iter().any(|id| {
        id.starts_with("artifact:project:")
            || id == "stale_migration:project"
            || id == "archived_sessions:project"
            || id.starts_with("table:project:")
    });
    if touches_project {
        let owner = host.owner_window(window);
        if let Ok(project) = host.project(owner) {
            project.require_trust()?;
        }
    }
    let cleaned_archived_sessions = target_ids.iter().any(|id| id == "archived_sessions:app");
    let stores = collect_stores(host, window);
    let scan_dirs = collect_scan_dirs(host, window);
    let result = host
        .blocking(move || {
            let store_refs: Vec<(&str, &str, &Store)> =
                stores.iter().map(|(id, name, store)| (id.as_str(), name.as_str(), store)).collect();
            let dir_refs: Vec<(&str, &std::path::Path)> =
                scan_dirs.iter().map(|(tag, p)| (tag.as_str(), p.as_path())).collect();
            Ok(ide_store::inspector::cleanup_targets(&store_refs, &dir_refs, &target_ids, compact_after)?)
        })
        .await?;
    if cleaned_archived_sessions && result.deleted_rows > 0.0 {
        for project in host.projects() {
            project.agents.drop_archived_in_memory();
        }
    }
    if result.touched_memory {
        host.notify_memory_changed();
    }
    Ok(result)
}

/// Resets one (`"app"` | `"memory"` | `"agent-context"` | `"wiki"` | `"project"`) or `"all"`
/// built-in DuckDB databases back to a brand-new fresh ThoughtWorks installation state.
///
/// - Resetting `"app"` (or `"all"`) stops live agent tasks, clears in-memory sessions in every open
///   window, and reconciles cleared sessions out of `agent-context.duckdb`.
/// - Resetting `"memory"` (or `"all"`) retires any leftover legacy `.thoughtworks/memory.json` files
///   so reset does not re-import them, and broadcasts `MemoryChanged`.
#[command(trust = always)]
pub async fn store_inspector_reset_to_new(
    host: &Host,
    window: &str,
    db: String,
) -> IdeResult<BuiltinResetResult> {
    let target_db = db.trim().to_owned();
    let owner = host.owner_window(window).to_owned();

    // Enforce project trust when resetting a project database (directly or via "all").
    if target_db == "project" || target_db == "all" {
        if let Ok(project) = host.project(&owner)
            && !project.light
            && ide_core::project_dir::path(&project.root, ide_store::PROJECT_DB).is_file()
        {
            project.require_trust()?;
        }
    }

    let resets_app = target_db == "app" || target_db == "all";
    if resets_app {
        // Stop live agents before wiping `thoughtworks.duckdb` so in-flight turns cannot rewrite rows.
        for project in host.projects() {
            project.agents.stop_all_live();
        }
    }

    let stores = if target_db == "all" {
        collect_stores(host, window)
    } else {
        vec![resolve_store(host, window, &target_db, true)?]
    };

    let target_for_blocking = target_db.clone();
    let result = host
        .blocking(move || {
            let refs: Vec<(&str, &str, &Store)> =
                stores.iter().map(|(id, name, store)| (id.as_str(), name.as_str(), store)).collect();
            Ok(ide_store::inspector::reset_stores(&refs, &target_for_blocking)?)
        })
        .await?;

    // Synchronize in-memory caches, live agent sessions, and open windows with freshly reset databases.
    let did_reset_app = result.reset_dbs.iter().any(|id| id == "app");
    let did_reset_memory = result.reset_dbs.iter().any(|id| id == "memory");
    let did_reset_context = result.reset_dbs.iter().any(|id| id == "agent-context");

    if did_reset_app {
        host.global_settings.reload();
        let mut wiped_project_keys = Vec::new();
        for project in host.projects() {
            project.agents.clear_all_in_memory();
            if !project.light {
                let canonical = dunce::canonicalize(&project.root).unwrap_or_else(|_| project.root.clone());
                wiped_project_keys.push(ide_store::project_key(&canonical));
            }
            project.sink.emit(ide_core::IdeEvent::SettingsChanged { key: "*".into() });
        }
        // Keep `agent-context.duckdb` consistent when `thoughtworks.duckdb` sessions are wiped alone.
        if !did_reset_context && !wiped_project_keys.is_empty() {
            let ctx_repo = host.agent_context().clone();
            let _ = host
                .blocking(move || {
                    for pk in &wiped_project_keys {
                        let _ = ctx_repo.reconcile_project_sessions(pk, &[]);
                    }
                    Ok(())
                })
                .await;
        }
    }
    if did_reset_memory || did_reset_app {
        if did_reset_memory {
            // Retire any leftover legacy `.thoughtworks/memory.json` so reset stays clean.
            for project in host.projects() {
                ide_agent::memory::retire_legacy_files(&project.root);
            }
        }
        host.notify_memory_changed();
        host.notify_reverie_changed();
    }
    if result.reset_dbs.iter().any(|id| id == "project")
        && let Ok(project) = host.project(&owner)
    {
        project.settings.reload();
        project.sink.emit(ide_core::IdeEvent::SettingsChanged { key: "*".into() });
    }
    if result.reset_dbs.iter().any(|id| id == "wiki") {
        for project in host.projects() {
            project.sink.emit(ide_core::IdeEvent::WikiChanged { space: "global".into() });
        }
    }

    Ok(result)
}

ide_command::domain!(
    store_inspector:
    store_inspector_browse,
    store_inspector_checkpoint,
    store_inspector_cleanup,
    store_inspector_compact,
    store_inspector_databases,
    store_inspector_delete_rows,
    store_inspector_describe,
    store_inspector_diagnose,
    store_inspector_insert_row,
    store_inspector_query,
    store_inspector_reset_to_new,
    store_inspector_schema_all,
    store_inspector_tables,
    store_inspector_update_row,
);
