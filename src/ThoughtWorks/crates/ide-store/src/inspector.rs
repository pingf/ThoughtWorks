//! Built-in DuckDB inspector repository: schema introspection, module grouping,
//! paginated browse, parameterized CRUD (insert / update / delete), and custom SQL execution
//! for ThoughtWorks' embedded DuckDB databases (`thoughtworks.duckdb`, `agent-context.duckdb`,
//! `wiki.duckdb`, `project.duckdb`).

use crate::{Store, StoreError, StoreResult};
use duckdb::types::ValueRef;
use duckdb::{Connection, OptionalExt};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

const MAX_BROWSE_LIMIT: usize = 200;
const MAX_SQL_ROWS: usize = 1_000;
const MAX_CELL_PREVIEW_CHARS: usize = 16_000;

/// Metadata & health metrics for one built-in embedded DuckDB database.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinDbInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub file_size_bytes: f64,
    pub version: String,
    pub schema: i64,
    pub read_only: bool,
    pub fts: bool,
    pub vss: bool,
    pub table_count: u32,
    pub total_rows: f64,
    pub total_blocks: f64,
    pub used_blocks: f64,
    pub free_blocks: f64,
}

/// Summary of one table in a built-in DuckDB database, classified by functional module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinTableSummary {
    pub name: String,
    pub module: String,
    pub row_count: f64,
    pub column_count: u32,
    pub primary_keys: Vec<String>,
}

/// Column metadata returned by `describe_table`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinColumnSchema {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default_value: Option<String>,
    pub primary_key: bool,
}

/// Index metadata returned by `describe_table`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinIndexInfo {
    pub name: String,
    pub unique: bool,
    pub sql: String,
}

/// Full structural inspection of a table (columns, indexes, DDL, row count).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinTableSchema {
    pub table: String,
    pub module: String,
    pub row_count: f64,
    pub columns: Vec<BuiltinColumnSchema>,
    pub indexes: Vec<BuiltinIndexInfo>,
    pub ddl: Option<String>,
}

/// One column-name + optional stringified value pair for CRUD mutations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinCellInput {
    pub column: String,
    pub value: Option<String>,
}

/// Tabular result for both paginated table browsing and custom SQL execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinQueryResult {
    pub columns: Vec<String>,
    pub column_types: Vec<String>,
    /// Row values formatted as strings (`None` represents SQL `NULL`).
    pub rows: Vec<Vec<Option<String>>>,
    /// Present for table browse queries so the UI can mutate rows even without an explicit PK.
    pub row_ids: Vec<i64>,
    pub row_count: u32,
    pub total_rows: Option<f64>,
    pub affected_rows: Option<f64>,
    pub truncated: bool,
    pub elapsed_ms: f64,
    pub is_read_only_query: bool,
}

/// Result of compacting one built-in DuckDB database live.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinCompactResult {
    pub db_id: String,
    pub before_bytes: f64,
    pub after_bytes: f64,
    pub saved_bytes: f64,
    pub compacted: bool,
    pub info: BuiltinDbInfo,
}

/// Footprint of a single table for diagnostic ranking.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinTableFootprint {
    pub name: String,
    pub module: String,
    pub row_count: f64,
    pub estimated_bytes: f64,
    pub cleanable: bool,
}

/// Actionable health finding reported by one-click diagnostics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinDiagnosticIssue {
    pub id: String,
    /// `"critical"` | `"warning"` | `"info"`
    pub severity: String,
    pub title: String,
    pub detail: String,
    /// `"compact"` | `"checkpoint"` | `"clean_stale_migration"` | `"delete_artifacts"` | `"purge_table"`
    pub action_kind: String,
}

/// Diagnostic snapshot for one built-in DuckDB database.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinDbDiagnosis {
    pub info: BuiltinDbInfo,
    pub wal_size_bytes: f64,
    pub fragmentation_ratio: f64,
    pub estimated_dead_bytes: f64,
    /// `"healthy"` | `"warning"` | `"critical"`
    pub status: String,
    pub recommend_compact: bool,
    pub top_tables: Vec<BuiltinTableFootprint>,
    pub issues: Vec<BuiltinDiagnosticIssue>,
}

/// Selectable cleanup/delete item offered by one-click diagnostics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinCleanupTarget {
    pub id: String,
    /// `"artifact_file"` | `"stale_migration"` | `"archived_sessions"` | `"table_data"`
    pub kind: String,
    pub db_id: Option<String>,
    pub table: Option<String>,
    pub label: String,
    pub detail: String,
    pub estimated_bytes: f64,
    pub row_count: Option<f64>,
    pub safe_recommended: bool,
}

/// Complete one-click diagnostic report across all built-in DuckDB stores and sibling artifacts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinDiagnosticReport {
    pub checked_at_ms: f64,
    pub total_disk_bytes: f64,
    pub reclaimable_estimate_bytes: f64,
    pub databases: Vec<BuiltinDbDiagnosis>,
    pub cleanup_targets: Vec<BuiltinCleanupTarget>,
}

/// Outcome of executing user-selected cleanup targets (with optional post-delete compaction).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinCleanupResult {
    pub deleted_items: u32,
    pub deleted_rows: f64,
    pub freed_bytes: f64,
    pub compacted_dbs: Vec<String>,
    pub touched_memory: bool,
}

/// Outcome of resetting one or all built-in DuckDB stores to a fresh ThoughtWorks install state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinResetResult {
    pub reset_dbs: Vec<String>,
    pub before_bytes: f64,
    pub after_bytes: f64,
    pub freed_bytes: f64,
    pub databases: Vec<BuiltinDbInfo>,
}

/// Maps built-in DuckDB table names to high-level ThoughtWorks functional modules.
pub fn classify_module(table: &str) -> &'static str {
    match table {
        "setting" | "setting_revision" | "config_doc" => "Settings & Config",
        "app_state" | "ui_state" => "App & UI State",
        "agent_task" | "agent_entry" | "agent_task_snapshot" | "agent_snapshot_ref" | "agent_session_import" => {
            "Agent Sessions"
        }
        "agent_memory" | "memory_lineage" | "memory_state" => "Shared Memory",
        "agent_context_session"
        | "agent_context_chunk"
        | "agent_context_vec"
        | "agent_context_quota"
        | "agent_context_state" => "Agent Context Vectors",
        "gateway_usage" | "gateway_usage_daily" => "Model Gateway",
        "search_history" | "db_query_history" | "http_history" | "history_import" => "Histories",
        "local_history_event" | "local_history_import" => "Local History",
        "plugin_kv" | "plugin_kv_import" => "Plugins",
        t if t.starts_with("wiki_") => "Knowledge Wiki",
        "schema_migration" => "System",
        _ => "Other",
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn database_file_size(path: &str) -> f64 {
    if path.is_empty() || path == ":memory:" {
        return 0.0;
    }
    let main_len = std::fs::metadata(Path::new(path)).map(|m| m.len()).unwrap_or(0);
    let wal_len = std::fs::metadata(Path::new(&format!("{path}.wal"))).map(|m| m.len()).unwrap_or(0);
    (main_len.saturating_add(wal_len)) as f64
}

fn list_main_table_names(c: &Connection) -> StoreResult<Vec<String>> {
    let mut stmt = c.prepare(
        "SELECT table_name FROM duckdb_tables() \
         WHERE database_name = current_database() AND schema_name = 'main' AND NOT internal AND NOT temporary \
         ORDER BY table_name ASC",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn validate_table(c: &Connection, table: &str) -> StoreResult<String> {
    let tables = list_main_table_names(c)?;
    tables
        .into_iter()
        .find(|t| t == table)
        .ok_or_else(|| StoreError::Invalid(format!("unknown table `{table}`")))
}

fn table_columns(c: &Connection, table: &str) -> StoreResult<Vec<BuiltinColumnSchema>> {
    let escaped = table.replace('\'', "''");
    let mut stmt = c.prepare(&format!("PRAGMA table_info('{escaped}')"))?;
    let rows = stmt.query_map([], |r| {
        let name: String = r.get(1)?;
        let data_type: String = r.get(2)?;
        let notnull: bool = r.get(3)?;
        let default_value: Option<String> = r.get(4)?;
        let pk: bool = r.get(5)?;
        Ok(BuiltinColumnSchema { name, data_type, nullable: !notnull, default_value, primary_key: pk })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn exact_row_count(c: &Connection, table: &str) -> StoreResult<i64> {
    let q = quote_ident(table);
    Ok(c.query_row(&format!("SELECT count(*) FROM {q}"), [], |r| r.get(0))?)
}

/// Inspects metadata, disk usage, block allocation, and row totals for one embedded database.
pub fn db_info(store: &Store, id: &str, name: &str) -> StoreResult<BuiltinDbInfo> {
    let info = store.info()?;
    let (table_count, total_rows, total_blocks, used_blocks, free_blocks) = store.read(|c| {
        let tables = list_main_table_names(c)?;
        let mut sum_rows = 0i64;
        for t in &tables {
            sum_rows += exact_row_count(c, t).unwrap_or(0);
        }
        let (tb, ub, fb): (i64, i64, i64) = c
            .query_row(
                "SELECT total_blocks, used_blocks, free_blocks FROM pragma_database_size() \
                 WHERE database_name = current_database() LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap_or((0, 0, 0));
        Ok((tables.len() as u32, sum_rows as f64, tb as f64, ub as f64, fb as f64))
    })?;

    Ok(BuiltinDbInfo {
        id: id.to_owned(),
        name: name.to_owned(),
        file_size_bytes: database_file_size(&info.path),
        path: info.path,
        version: info.version,
        schema: info.schema,
        read_only: info.read_only,
        fts: info.extensions.fts,
        vss: info.extensions.vss,
        table_count,
        total_rows,
        total_blocks,
        used_blocks,
        free_blocks,
    })
}

/// Lists every user table in `main` schema with its module group, exact row count, and primary keys.
pub fn list_tables(store: &Store) -> StoreResult<Vec<BuiltinTableSummary>> {
    store.read(|c| {
        let names = list_main_table_names(c)?;
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let cols = table_columns(c, &name)?;
            let primary_keys: Vec<String> = cols.iter().filter(|col| col.primary_key).map(|col| col.name.clone()).collect();
            let row_count = exact_row_count(c, &name).unwrap_or(0) as f64;
            out.push(BuiltinTableSummary {
                module: classify_module(&name).to_owned(),
                name,
                row_count,
                column_count: cols.len() as u32,
                primary_keys,
            });
        }
        Ok(out)
    })
}

/// Returns columns, indexes, CREATE TABLE DDL, and exact row count for `table`.
pub fn describe_table(store: &Store, table: &str) -> StoreResult<BuiltinTableSchema> {
    store.read(|c| {
        let table = validate_table(c, table)?;
        let columns = table_columns(c, &table)?;
        let row_count = exact_row_count(c, &table)? as f64;
        let ddl: Option<String> = c
            .query_row(
                "SELECT sql FROM duckdb_tables() \
                 WHERE database_name = current_database() AND schema_name = 'main' AND table_name = ?1 LIMIT 1",
                [&table],
                |r| r.get(0),
            )
            .optional()?;
        let mut idx_stmt = c.prepare(
            "SELECT index_name, is_unique, coalesce(sql, '') FROM duckdb_indexes() \
             WHERE database_name = current_database() AND schema_name = 'main' AND table_name = ?1 ORDER BY index_name ASC",
        )?;
        let indexes: Vec<BuiltinIndexInfo> = idx_stmt
            .query_map([&table], |r| Ok(BuiltinIndexInfo { name: r.get(0)?, unique: r.get(1)?, sql: r.get(2)? }))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(BuiltinTableSchema {
            module: classify_module(&table).to_owned(),
            table,
            row_count,
            columns,
            indexes,
            ddl,
        })
    })
}

/// Paginated browse of `table` with optional text filter across columns and column sorting.
pub fn browse_table(
    store: &Store,
    table: &str,
    search: Option<&str>,
    order_by: Option<&str>,
    desc: bool,
    limit: usize,
    offset: usize,
) -> StoreResult<BuiltinQueryResult> {
    let started = Instant::now();
    let limit = limit.clamp(1, MAX_BROWSE_LIMIT);
    let search = search.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);

    store.read(|c| {
        let table = validate_table(c, table)?;
        let cols = table_columns(c, &table)?;
        let q_table = quote_ident(&table);

        let col_names: Vec<String> = cols.iter().map(|col| col.name.clone()).collect();
        let col_types: Vec<String> = cols.iter().map(|col| col.data_type.clone()).collect();

        let (where_sql, like_param) = if let Some(term) = &search {
            let escaped = format!("%{}%", term.replace(['%', '_'], ""));
            let searchable: Vec<String> = cols
                .iter()
                .filter(|col| !col.data_type.eq_ignore_ascii_case("BLOB") && !col.data_type.contains("[]"))
                .map(|col| format!("CAST({} AS VARCHAR) ILIKE ?1", quote_ident(&col.name)))
                .collect();
            if searchable.is_empty() {
                (String::new(), None)
            } else {
                (format!("WHERE ({})", searchable.join(" OR ")), Some(escaped))
            }
        } else {
            (String::new(), None)
        };

        let total_rows: i64 = if let Some(ref p) = like_param {
            c.query_row(&format!("SELECT count(*) FROM {q_table} {where_sql}"), [p], |r| r.get(0))?
        } else {
            c.query_row(&format!("SELECT count(*) FROM {q_table}"), [], |r| r.get(0))?
        };

        let order_sql = match order_by.map(str::trim).filter(|s| !s.is_empty()) {
            Some(col) if col_names.iter().any(|c_name| c_name == col) => {
                let dir = if desc { "DESC NULLS LAST" } else { "ASC NULLS LAST" };
                format!("ORDER BY {} {dir}", quote_ident(col))
            }
            _ => "ORDER BY rowid DESC".to_owned(),
        };

        let select_cols: Vec<String> = cols
            .iter()
            .map(|col| {
                let q = quote_ident(&col.name);
                if col.data_type.eq_ignore_ascii_case("BLOB") {
                    format!("CASE WHEN {q} IS NULL THEN NULL ELSE '<BLOB ' || octet_length({q})::VARCHAR || ' B>' END")
                } else if col.data_type.contains("FLOAT[]") || col.data_type.contains("DOUBLE[]") {
                    format!("CASE WHEN {q} IS NULL THEN NULL ELSE '<VECTOR dim=' || len({q})::VARCHAR || '>' END")
                } else {
                    format!("CAST({q} AS VARCHAR)")
                }
            })
            .collect();

        let sql = format!(
            "SELECT rowid::BIGINT, {} FROM {q_table} {where_sql} {order_sql} LIMIT {limit} OFFSET {offset}",
            select_cols.join(", ")
        );
        let mut stmt = c.prepare(&sql)?;
        let mut rows_out = Vec::new();
        let mut row_ids = Vec::new();
        let mut query_rows = if let Some(ref p) = like_param {
            stmt.query([p])?
        } else {
            stmt.query([])?
        };
        while let Some(r) = query_rows.next()? {
            row_ids.push(r.get::<_, i64>(0)?);
            let mut vals = Vec::with_capacity(cols.len());
            for i in 0..cols.len() {
                let val: Option<String> = r.get(i + 1)?;
                vals.push(val.map(truncate_cell));
            }
            rows_out.push(vals);
        }

        let row_count = rows_out.len() as u32;
        Ok(BuiltinQueryResult {
            columns: col_names,
            column_types: col_types,
            rows: rows_out,
            row_ids,
            row_count,
            total_rows: Some(total_rows as f64),
            affected_rows: None,
            truncated: (offset + row_count as usize) < total_rows as usize,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            is_read_only_query: true,
        })
    })
}

fn check_writable(store: &Store) -> StoreResult<()> {
    if store.is_read_only() {
        return Err(StoreError::Invalid("database is opened read-only".into()));
    }
    Ok(())
}

/// Inserts a new row into `table`. Empty columns with defaults can be omitted by the caller.
pub fn insert_row(store: &Store, table: &str, values: &[BuiltinCellInput]) -> StoreResult<u32> {
    check_writable(store)?;
    if values.is_empty() {
        return Err(StoreError::Invalid("at least one column value is required".into()));
    }
    store.transaction(|c| {
        let table = validate_table(c, table)?;
        let schema_cols = table_columns(c, &table)?;
        let by_name: HashMap<&str, &BuiltinColumnSchema> =
            schema_cols.iter().map(|col| (col.name.as_str(), col)).collect();

        let mut col_sql = Vec::with_capacity(values.len());
        let mut val_sql = Vec::with_capacity(values.len());
        let mut params_vec: Vec<Option<String>> = Vec::new();
        let mut seen = HashSet::new();

        for item in values {
            let col = by_name
                .get(item.column.as_str())
                .ok_or_else(|| StoreError::Invalid(format!("unknown column `{}`", item.column)))?;
            if !seen.insert(col.name.as_str()) {
                return Err(StoreError::Invalid(format!("duplicate column `{}`", col.name)));
            }
            col_sql.push(quote_ident(&col.name));
            if let Some(v) = &item.value {
                params_vec.push(Some(v.clone()));
                val_sql.push(cast_placeholder(params_vec.len(), &col.data_type));
            } else {
                val_sql.push("NULL".to_owned());
            }
        }

        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({})",
            quote_ident(&table),
            col_sql.join(", "),
            val_sql.join(", ")
        );
        let refs: Vec<&dyn duckdb::ToSql> = params_vec.iter().map(|p| p as &dyn duckdb::ToSql).collect();
        let inserted = c.execute(&sql, refs.as_slice())?;
        Ok(inserted as u32)
    })
}

/// Updates one row in `table` identified by `keys` (primary keys or `__rowid__`).
pub fn update_row(
    store: &Store,
    table: &str,
    keys: &[BuiltinCellInput],
    updates: &[BuiltinCellInput],
) -> StoreResult<u32> {
    check_writable(store)?;
    if keys.is_empty() {
        return Err(StoreError::Invalid("row key is required to update a row".into()));
    }
    if updates.is_empty() {
        return Err(StoreError::Invalid("at least one column update is required".into()));
    }
    store.transaction(|c| {
        let table = validate_table(c, table)?;
        let schema_cols = table_columns(c, &table)?;
        let by_name: HashMap<&str, &BuiltinColumnSchema> =
            schema_cols.iter().map(|col| (col.name.as_str(), col)).collect();

        let mut set_clauses = Vec::with_capacity(updates.len());
        let mut params_vec: Vec<Option<String>> = Vec::new();
        for item in updates {
            let col = by_name
                .get(item.column.as_str())
                .ok_or_else(|| StoreError::Invalid(format!("unknown column `{}`", item.column)))?;
            if let Some(v) = &item.value {
                params_vec.push(Some(v.clone()));
                set_clauses.push(format!("{} = {}", quote_ident(&col.name), cast_placeholder(params_vec.len(), &col.data_type)));
            } else {
                set_clauses.push(format!("{} = NULL", quote_ident(&col.name)));
            }
        }

        let where_clause = build_where_clause(&by_name, keys, &mut params_vec)?;
        let sql = format!(
            "UPDATE {} SET {} WHERE {}",
            quote_ident(&table),
            set_clauses.join(", "),
            where_clause
        );
        let refs: Vec<&dyn duckdb::ToSql> = params_vec.iter().map(|p| p as &dyn duckdb::ToSql).collect();
        let updated = c.execute(&sql, refs.as_slice())?;
        Ok(updated as u32)
    })
}

/// Deletes one or more rows from `table`, each identified by its key set (PKs or `__rowid__`).
pub fn delete_rows(store: &Store, table: &str, key_sets: &[Vec<BuiltinCellInput>]) -> StoreResult<u32> {
    check_writable(store)?;
    if key_sets.is_empty() {
        return Ok(0);
    }
    let deleted = store.transaction(|c| {
        let table = validate_table(c, table)?;
        let schema_cols = table_columns(c, &table)?;
        let by_name: HashMap<&str, &BuiltinColumnSchema> =
            schema_cols.iter().map(|col| (col.name.as_str(), col)).collect();
        let q_table = quote_ident(&table);
        let mut total = 0u32;
        for keys in key_sets {
            if keys.is_empty() {
                return Err(StoreError::Invalid("row key is required to delete a row".into()));
            }
            let mut params_vec: Vec<Option<String>> = Vec::new();
            let where_clause = build_where_clause(&by_name, keys, &mut params_vec)?;
            let sql = format!("DELETE FROM {q_table} WHERE {where_clause}");
            let refs: Vec<&dyn duckdb::ToSql> = params_vec.iter().map(|p| p as &dyn duckdb::ToSql).collect();
            total += c.execute(&sql, refs.as_slice())? as u32;
        }
        Ok(total)
    })?;
    if deleted > 0 && store.is_persistent() {
        let _ = store.with(|c| Ok(c.execute_batch("CHECKPOINT")?));
    }
    Ok(deleted)
}

/// Executes a custom SQL statement against the built-in DuckDB store.
/// Read-only queries run on the reader pool and return up to `limit` rows; modifying statements
/// execute in a transaction on the writer connection.
pub fn execute_sql(store: &Store, sql: &str, limit: usize) -> StoreResult<BuiltinQueryResult> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err(StoreError::Invalid("SQL statement must not be empty".into()));
    }
    validate_inspector_sql(trimmed)?;
    let started = Instant::now();
    let max_rows = limit.clamp(1, MAX_SQL_ROWS);
    let read_only = is_read_only_sql(trimmed);

    if !read_only {
        check_writable(store)?;
    }

    if read_only {
        store.read(|c| run_query_returning_rows(c, trimmed, max_rows, started, true))
    } else {
        // Check if DML/DDL has a RETURNING clause or returns rows (e.g. CHECKPOINT / INSERT ... RETURNING).
        let upper = trimmed.to_ascii_uppercase();
        if upper.contains("RETURNING") {
            store.transaction(|c| run_query_returning_rows(c, trimmed, max_rows, started, false))
        } else {
            store.transaction(|c| {
                let affected = c.execute(trimmed, [])?;
                Ok(BuiltinQueryResult {
                    columns: Vec::new(),
                    column_types: Vec::new(),
                    rows: Vec::new(),
                    row_ids: Vec::new(),
                    row_count: 0,
                    total_rows: None,
                    affected_rows: Some(affected as f64),
                    truncated: false,
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                    is_read_only_query: false,
                })
            })
        }
    }
}

/// Runs `CHECKPOINT` on a writable persistent store to flush WAL and reclaim free blocks.
pub fn checkpoint_db(store: &Store, id: &str, name: &str) -> StoreResult<BuiltinDbInfo> {
    check_writable(store)?;
    if store.is_persistent() {
        store.with(|c| Ok(c.execute_batch("CHECKPOINT")?))?;
        crate::engine::reclaim_os_memory();
    }
    db_info(store, id, name)
}

/// Rebuilds and compacts an open built-in DuckDB database live via `COPY FROM DATABASE`.
pub fn compact_store(store: &Store, id: &str, name: &str, force: bool) -> StoreResult<BuiltinCompactResult> {
    check_writable(store)?;
    let outcome = store.compact(force)?;
    let saved_bytes = outcome.before_bytes.saturating_sub(outcome.after_bytes) as f64;
    let info = db_info(store, id, name)?;
    Ok(BuiltinCompactResult {
        db_id: id.to_owned(),
        before_bytes: outcome.before_bytes as f64,
        after_bytes: outcome.after_bytes as f64,
        saved_bytes,
        compacted: outcome.compacted,
        info,
    })
}

/// Returns lightweight schema metadata (table + columns) for every user table in `store`,
/// powering SQL console autocomplete in one round-trip.
pub fn schema_completion(store: &Store) -> StoreResult<Vec<BuiltinTableSchema>> {
    store.read(|c| {
        let names = list_main_table_names(c)?;
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let columns = table_columns(c, &name)?;
            out.push(BuiltinTableSchema {
                module: classify_module(&name).to_owned(),
                table: name,
                row_count: 0.0,
                columns,
                indexes: Vec::new(),
                ddl: None,
            });
        }
        Ok(out)
    })
}

fn is_cleanable_table(table: &str) -> bool {
    matches!(
        table,
        "local_history_event"
            | "search_history"
            | "db_query_history"
            | "http_history"
            | "setting_revision"
            | "gateway_usage"
            | "agent_task_snapshot"
            | "agent_snapshot_ref"
            | "agent_context_chunk"
            | "agent_context_session"
            | "agent_context_vec"
    )
}

fn is_stale_duckdb_artifact(name: &str) -> bool {
    name.contains(".duckdb.bak-")
        || name.contains(".duckdb.pre-compact-")
        || name.contains(".duckdb.compact-")
        || name.contains(".duckdb.corrupt-")
}

fn scan_artifact_files(scan_dirs: &[(&str, &Path)]) -> Vec<(String, std::path::PathBuf, u64)> {
    let mut artifacts = Vec::new();
    let mut seen = HashSet::new();
    for (dir_tag, dir) in scan_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if !path.is_file() || !is_stale_duckdb_artifact(name) {
                continue;
            }
            let id = format!("artifact:{dir_tag}:{name}");
            if !seen.insert(id.clone()) {
                continue;
            }
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            artifacts.push((id, path, len));
        }
    }
    artifacts.sort_by_key(|a| std::cmp::Reverse(a.2));
    artifacts
}

fn wal_file_size(path: &str) -> u64 {
    if path.is_empty() || path == ":memory:" {
        return 0;
    }
    std::fs::metadata(format!("{path}.wal")).map(|m| m.len()).unwrap_or(0)
}

/// Runs a full health, fragmentation, and storage diagnosis across all built-in DuckDB stores
/// and discovers selectable cleanup/delete targets.
pub fn diagnose_stores(
    entries: &[(&str, &str, &Store)],
    scan_dirs: &[(&str, &Path)],
) -> StoreResult<BuiltinDiagnosticReport> {
    let checked_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);

    let mut databases = Vec::with_capacity(entries.len());
    let mut cleanup_targets = Vec::new();
    let mut total_disk_bytes = 0.0f64;
    let mut reclaimable_estimate_bytes = 0.0f64;

    // 1. Scan stale sibling artifact files on disk (e.g. `thoughtworks.duckdb.bak-*`).
    let artifacts = scan_artifact_files(scan_dirs);
    for (id, path, len) in &artifacts {
        total_disk_bytes += *len as f64;
        reclaimable_estimate_bytes += *len as f64;
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("artifact").to_owned();
        cleanup_targets.push(BuiltinCleanupTarget {
            id: id.clone(),
            kind: "artifact_file".into(),
            db_id: None,
            table: None,
            label: name,
            detail: path.display().to_string(),
            estimated_bytes: *len as f64,
            row_count: None,
            safe_recommended: true,
        });
    }

    // 2. Inspect each built-in DuckDB database.
    for (id, name, store) in entries {
        let info = db_info(store, id, name)?;
        let wal_bytes = wal_file_size(&info.path) as f64;
        total_disk_bytes += info.file_size_bytes;

        let frag = if info.total_blocks > 0.0 {
            (info.free_blocks / info.total_blocks).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let main_bytes = (info.file_size_bytes - wal_bytes).max(0.0);
        let dead_bytes = (main_bytes * frag).round();
        let recommend_compact = (info.free_blocks >= 4.0 && frag >= 0.25)
            || (main_bytes >= 32.0 * 1024.0 * 1024.0 && frag >= 0.15)
            || wal_bytes >= 8.0 * 1024.0 * 1024.0;
        if recommend_compact {
            reclaimable_estimate_bytes += dead_bytes;
        }

        let mut issues = Vec::new();
        if frag >= 0.5 && main_bytes >= 16.0 * 1024.0 * 1024.0 {
            issues.push(BuiltinDiagnosticIssue {
                id: format!("frag:{id}"),
                severity: "critical".into(),
                title: format!("High block fragmentation ({:.0}%)", frag * 100.0),
                detail: format!(
                    "{} of {} blocks are free; compacting will rebuild the file and reclaim space.",
                    info.free_blocks as u64, info.total_blocks as u64
                ),
                action_kind: "compact".into(),
            });
        } else if recommend_compact && frag >= 0.15 {
            issues.push(BuiltinDiagnosticIssue {
                id: format!("frag:{id}"),
                severity: "warning".into(),
                title: format!("Fragmented storage ({:.0}% free blocks)", frag * 100.0),
                detail: format!(
                    "{} of {} blocks are unused; compacting can shrink disk and RAM footprint.",
                    info.free_blocks as u64, info.total_blocks as u64
                ),
                action_kind: "compact".into(),
            });
        }
        if wal_bytes >= 8.0 * 1024.0 * 1024.0 {
            issues.push(BuiltinDiagnosticIssue {
                id: format!("wal:{id}"),
                severity: "warning".into(),
                title: "Large write-ahead log (WAL)".into(),
                detail: format!(
                    "WAL is {:.1} MB; run Checkpoint or Compact to flush pending pages.",
                    wal_bytes / (1024.0 * 1024.0)
                ),
                action_kind: "checkpoint".into(),
            });
        }

        // Collect table footprints & selectable database cleanup targets.
        let (top_tables, db_targets, extra_issues) = store.read(|c| {
            let names = list_main_table_names(c)?;
            let mut footprints = Vec::with_capacity(names.len());
            let mut targets = Vec::new();
            let mut extra = Vec::new();

            let mut total_weight = 0.0f64;
            let mut raw_weights: Vec<(String, i64, f64)> = Vec::with_capacity(names.len());
            for t in &names {
                let rows = exact_row_count(c, t).unwrap_or(0);
                // Estimate relative footprint from average row width on text/json columns (cheap bounded sample).
                let sample_bytes: f64 = if rows == 0 {
                    0.0
                } else {
                    let q = quote_ident(t);
                    let avg_len: f64 = c
                        .query_row(
                            &format!("SELECT coalesce(avg(length(CAST(t AS VARCHAR))), 64.0) FROM (SELECT * FROM {q} LIMIT 200) t"),
                            [],
                            |r| r.get(0),
                        )
                        .unwrap_or(64.0);
                    (rows as f64) * avg_len
                };
                total_weight += sample_bytes;
                raw_weights.push((t.clone(), rows, sample_bytes));
            }

            let live_bytes = (main_bytes * (1.0 - frag)).max(0.0);
            for (t, rows, weight) in raw_weights {
                let est = if total_weight > 0.0 && live_bytes > 0.0 {
                    (live_bytes * (weight / total_weight)).round()
                } else {
                    weight.round()
                };
                let cleanable = is_cleanable_table(&t) && rows > 0;
                if cleanable {
                    targets.push(BuiltinCleanupTarget {
                        id: format!("table:{id}:{t}"),
                        kind: "table_data".into(),
                        db_id: Some((*id).to_owned()),
                        table: Some(t.clone()),
                        label: format!("{id} · {t}"),
                        detail: format!("{} ({} rows)", classify_module(&t), rows),
                        estimated_bytes: est,
                        row_count: Some(rows as f64),
                        safe_recommended: false,
                    });
                }
                footprints.push(BuiltinTableFootprint {
                    module: classify_module(&t).to_owned(),
                    name: t,
                    row_count: rows as f64,
                    estimated_bytes: est,
                    cleanable,
                });
            }
            footprints.sort_by(|a, b| {
                b.estimated_bytes
                    .partial_cmp(&a.estimated_bytes)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            footprints.truncate(8);

            // Detect stale migration failure records in `app_state`.
            if names.iter().any(|t| t == "app_state") {
                let stale_failed: i64 = c
                    .query_row(
                        "SELECT count(*) FROM app_state \
                         WHERE namespace = 'migration' AND json_extract_string(value, '$.status') = 'failed'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if stale_failed > 0 {
                    extra.push(BuiltinDiagnosticIssue {
                        id: format!("stale-migration:{id}"),
                        severity: "warning".into(),
                        title: format!("{stale_failed} stale migration failure record(s)"),
                        detail: "Old failed migration entries in app_state can cause repeated startup alerts."
                            .into(),
                        action_kind: "clean_stale_migration".into(),
                    });
                    targets.push(BuiltinCleanupTarget {
                        id: format!("stale_migration:{id}"),
                        kind: "stale_migration".into(),
                        db_id: Some((*id).to_owned()),
                        table: Some("app_state".into()),
                        label: format!("{id} · stale migration errors"),
                        detail: format!("{stale_failed} failed entry(s) in app_state"),
                        estimated_bytes: 4096.0 * stale_failed as f64,
                        row_count: Some(stale_failed as f64),
                        safe_recommended: true,
                    });
                }
            }

            // Detect archived agent sessions still occupying `agent_task` / `agent_entry`.
            if names.iter().any(|t| t == "agent_task") && names.iter().any(|t| t == "agent_entry") {
                let archived_tasks: i64 = c
                    .query_row(
                        "SELECT count(*) FROM agent_task \
                         WHERE json_extract_string(metadata, '$.task.status') = 'archived'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if archived_tasks > 0 {
                    let archived_entries: i64 = c
                        .query_row(
                            "SELECT count(*) FROM agent_entry e \
                             INNER JOIN agent_task t ON e.project_key = t.project_key AND e.task_id = t.id \
                             WHERE json_extract_string(t.metadata, '$.task.status') = 'archived'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap_or(0);
                    let est_bytes: f64 = c
                        .query_row(
                            "SELECT coalesce(sum(length(CAST(e.payload AS VARCHAR))), 0) FROM agent_entry e \
                             INNER JOIN agent_task t ON e.project_key = t.project_key AND e.task_id = t.id \
                             WHERE json_extract_string(t.metadata, '$.task.status') = 'archived'",
                            [],
                            |r| r.get::<_, f64>(0),
                        )
                        .unwrap_or(0.0);
                    targets.push(BuiltinCleanupTarget {
                        id: format!("archived_sessions:{id}"),
                        kind: "archived_sessions".into(),
                        db_id: Some((*id).to_owned()),
                        table: Some("agent_entry".into()),
                        label: format!("{id} · archived agent sessions"),
                        detail: format!("{archived_tasks} archived session(s), {archived_entries} entry row(s)"),
                        estimated_bytes: est_bytes,
                        row_count: Some(archived_entries as f64),
                        safe_recommended: false,
                    });
                }
            }

            Ok((footprints, targets, extra))
        })?;

        issues.extend(extra_issues);
        cleanup_targets.extend(db_targets);

        let status = if issues.iter().any(|i| i.severity == "critical") {
            "critical"
        } else if !issues.is_empty() {
            "warning"
        } else {
            "healthy"
        };

        databases.push(BuiltinDbDiagnosis {
            info,
            wal_size_bytes: wal_bytes,
            fragmentation_ratio: frag,
            estimated_dead_bytes: dead_bytes,
            status: status.into(),
            recommend_compact,
            top_tables,
            issues,
        });
    }

    Ok(BuiltinDiagnosticReport {
        checked_at_ms,
        total_disk_bytes,
        reclaimable_estimate_bytes,
        databases,
        cleanup_targets,
    })
}

/// Executes user-selected cleanup targets (`artifact:*`, `stale_migration:*`, `archived_sessions:*`,
/// `table:<db>:<table>`) and optionally compacts affected databases immediately afterward.
pub fn cleanup_targets(
    entries: &[(&str, &str, &Store)],
    scan_dirs: &[(&str, &Path)],
    target_ids: &[String],
    compact_after: bool,
) -> StoreResult<BuiltinCleanupResult> {
    let by_db: HashMap<&str, (&str, &Store)> = entries.iter().map(|(id, name, store)| (*id, (*name, *store))).collect();
    let artifacts: HashMap<String, (std::path::PathBuf, u64)> = scan_artifact_files(scan_dirs)
        .into_iter()
        .map(|(id, path, len)| (id, (path, len)))
        .collect();

    let mut deleted_items = 0u32;
    let mut deleted_rows = 0u64;
    let mut freed_bytes = 0u64;
    let mut touched_dbs: HashSet<String> = HashSet::new();
    let mut touched_memory = false;

    for raw_id in target_ids {
        if let Some((path, len)) = artifacts.get(raw_id) {
            if std::fs::remove_file(path).is_ok() {
                deleted_items += 1;
                freed_bytes = freed_bytes.saturating_add(*len);
            }
            continue;
        }

        if let Some(db_id) = raw_id.strip_prefix("stale_migration:") {
            if let Some((_, store)) = by_db.get(db_id) {
                check_writable(store)?;
                let removed = store.transaction(|c| {
                    let n = c.execute(
                        "DELETE FROM app_state \
                         WHERE namespace = 'migration' AND json_extract_string(value, '$.status') = 'failed'",
                        [],
                    )?;
                    Ok(n as u64)
                })?;
                if removed > 0 {
                    deleted_items += 1;
                    deleted_rows = deleted_rows.saturating_add(removed);
                    touched_dbs.insert(db_id.to_owned());
                }
            }
            continue;
        }

        if let Some(db_id) = raw_id.strip_prefix("archived_sessions:") {
            if let Some((_, store)) = by_db.get(db_id) {
                check_writable(store)?;
                let removed = store.transaction(|c| {
                    let e = c.execute(
                        "DELETE FROM agent_entry \
                         WHERE (project_key, task_id) IN ( \
                             SELECT project_key, id FROM agent_task \
                             WHERE json_extract_string(metadata, '$.task.status') = 'archived' \
                         )",
                        [],
                    )?;
                    let s = c
                        .execute(
                            "DELETE FROM agent_task_snapshot \
                             WHERE (project_key, task_id) IN ( \
                                 SELECT project_key, id FROM agent_task \
                                 WHERE json_extract_string(metadata, '$.task.status') = 'archived' \
                             )",
                            [],
                        )
                        .unwrap_or(0);
                    let r = c
                        .execute(
                            "DELETE FROM agent_snapshot_ref \
                             WHERE (project_key, task_id) IN ( \
                                 SELECT project_key, id FROM agent_task \
                                 WHERE json_extract_string(metadata, '$.task.status') = 'archived' \
                             )",
                            [],
                        )
                        .unwrap_or(0);
                    let t = c.execute(
                        "DELETE FROM agent_task \
                         WHERE json_extract_string(metadata, '$.task.status') = 'archived'",
                        [],
                    )?;
                    Ok((e + s + r + t) as u64)
                })?;
                if removed > 0 {
                    deleted_items += 1;
                    deleted_rows = deleted_rows.saturating_add(removed);
                    touched_dbs.insert(db_id.to_owned());
                }
            }
            continue;
        }

        if let Some(rest) = raw_id.strip_prefix("table:")
            && let Some((db_id, table_name)) = rest.split_once(':')
            && let Some((_, store)) = by_db.get(db_id)
        {
            if !is_cleanable_table(table_name) {
                return Err(StoreError::Invalid(format!("table `{table_name}` is not a cleanable diagnostic target")));
            }
            check_writable(store)?;
            let removed = store.transaction(|c| {
                let table = validate_table(c, table_name)?;
                let n = c.execute(&format!("DELETE FROM {}", quote_ident(&table)), [])?;
                Ok(n as u64)
            })?;
            if removed > 0 {
                deleted_items += 1;
                deleted_rows = deleted_rows.saturating_add(removed);
                touched_dbs.insert(db_id.to_owned());
                if db_id == "memory"
                    && matches!(table_name, "agent_memory" | "memory_lineage" | "memory_state")
                {
                    touched_memory = true;
                }
            }
        }
    }

    let had_touched = !touched_dbs.is_empty();
    let mut compacted_dbs = Vec::new();
    for db_id in touched_dbs {
        if let Some((_, store)) = by_db.get(db_id.as_str())
            && store.is_persistent()
        {
            let _ = store.with(|c| Ok(c.execute_batch("FORCE CHECKPOINT; CHECKPOINT;")?));
            if compact_after
                && let Ok(outcome) = store.compact(true)
            {
                freed_bytes = freed_bytes.saturating_add(outcome.before_bytes.saturating_sub(outcome.after_bytes));
                if outcome.compacted {
                    compacted_dbs.push(db_id);
                }
            }
        }
    }
    if had_touched {
        crate::engine::reclaim_os_memory();
    }
    compacted_dbs.sort();

    Ok(BuiltinCleanupResult {
        deleted_items,
        deleted_rows: deleted_rows as f64,
        freed_bytes: freed_bytes as f64,
        compacted_dbs,
        touched_memory,
    })
}

/// Resets either one built-in database (`target_db` = `"app"` | `"agent-context"` | `"wiki"` | `"project"`)
/// or every available built-in database (`target_db` = `"all"`) back to a fresh ThoughtWorks install state.
pub fn reset_stores(entries: &[(&str, &str, &Store)], target_db: &str) -> StoreResult<BuiltinResetResult> {
    let mut selected: Vec<(&str, &str, &Store)> = if target_db == "all" {
        entries.to_vec()
    } else {
        entries.iter().copied().filter(|(id, _, _)| *id == target_db).collect()
    };
    if selected.is_empty() {
        return Err(StoreError::Invalid(format!("unknown built-in database `{target_db}`")));
    }

    let mut reset_dbs = Vec::with_capacity(selected.len());
    let mut before_total = 0u64;
    let mut after_total = 0u64;
    let mut databases = Vec::with_capacity(selected.len());

    for (id, name, store) in selected.drain(..) {
        check_writable(store)?;
        let outcome = store.reset_to_new()?;
        before_total = before_total.saturating_add(outcome.before_bytes);
        after_total = after_total.saturating_add(outcome.after_bytes);
        reset_dbs.push(id.to_owned());
        databases.push(db_info(store, id, name)?);
    }

    Ok(BuiltinResetResult {
        reset_dbs,
        before_bytes: before_total as f64,
        after_bytes: after_total as f64,
        freed_bytes: before_total.saturating_sub(after_total) as f64,
        databases,
    })
}

fn run_query_returning_rows(
    c: &Connection,
    sql: &str,
    max_rows: usize,
    started: Instant,
    is_read_only_query: bool,
) -> StoreResult<BuiltinQueryResult> {
    let mut stmt = c.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let col_count = rows.as_ref().map(|s| s.column_count()).unwrap_or(0);
    let mut columns = Vec::with_capacity(col_count);
    let mut column_types = Vec::with_capacity(col_count);
    if let Some(s) = rows.as_ref() {
        for i in 0..col_count {
            columns.push(s.column_name(i).cloned().unwrap_or_else(|_| format!("col_{i}")));
            column_types.push(s.column_type(i).to_string());
        }
    }
    let mut out_rows = Vec::new();
    let mut truncated = false;
    while let Some(row) = rows.next()? {
        if out_rows.len() >= max_rows {
            truncated = true;
            break;
        }
        let mut vals = Vec::with_capacity(col_count);
        for i in 0..col_count {
            let cell = row.get_ref(i).map(format_value_ref).unwrap_or(None);
            vals.push(cell.map(truncate_cell));
        }
        out_rows.push(vals);
    }
    let row_count = out_rows.len() as u32;
    Ok(BuiltinQueryResult {
        columns,
        column_types,
        rows: out_rows,
        row_ids: Vec::new(),
        row_count,
        total_rows: None,
        affected_rows: None,
        truncated,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        is_read_only_query,
    })
}

fn is_read_only_sql(sql: &str) -> bool {
    // Strip leading line/block comments before inspecting the first keyword.
    let mut s = sql.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.split_once('\n').map(|(_, after)| after).unwrap_or("").trim_start();
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map(|(_, after)| after).unwrap_or("").trim_start();
        } else {
            break;
        }
    }
    let first = s
        .split(|c: char| !c.is_ascii_alphabetic() && c != '_')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(first.as_str(), "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "PRAGMA" | "SUMMARIZE" | "VALUES" | "TABLE" | "FROM")
        || (first == "WITH" && !contains_write_keyword(s))
        || (first == "CALL" && s.to_ascii_lowercase().contains("pragma_"))
}

fn contains_write_keyword(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    ["INSERT ", "UPDATE ", "DELETE ", "MERGE ", "DROP ", "ALTER ", "CREATE ", "TRUNCATE "]
        .iter()
        .any(|kw| upper.contains(kw))
}

#[derive(Debug, PartialEq, Eq)]
enum SqlToken {
    Word(String),
    StringLit,
    Semicolon,
    Other,
}

fn tokenize_sql_for_guard(sql: &str) -> Vec<SqlToken> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut out = Vec::new();
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment: -- ... \n
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Single-quoted string literal (handles '' escapes)
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(SqlToken::StringLit);
            continue;
        }
        // Double-quoted identifier (handles "" escapes)
        if b == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(SqlToken::Other);
            continue;
        }
        if b == b';' {
            out.push(SqlToken::Semicolon);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(SqlToken::Word(sql[start..i].to_ascii_lowercase()));
            continue;
        }
        out.push(SqlToken::Other);
        i += 1;
    }
    out
}

/// Blocks catalog-switching, extension-loading, and filesystem-access SQL statements/functions
/// in the built-in SQL console so queries stay strictly sandboxed to the selected store's catalog.
fn validate_inspector_sql(sql: &str) -> StoreResult<()> {
    let tokens = tokenize_sql_for_guard(sql);
    let mut at_stmt_start = true;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            SqlToken::Semicolon => {
                at_stmt_start = true;
            }
            SqlToken::Word(w) => {
                if at_stmt_start
                    && matches!(
                        w.as_str(),
                        "attach" | "detach" | "use" | "copy" | "export" | "import" | "load" | "install"
                    )
                {
                    return Err(StoreError::Invalid(format!(
                        "`{}` is disabled in the built-in SQL console",
                        w.to_ascii_uppercase()
                    )));
                }
                if matches!(
                    w.as_str(),
                    "attach"
                        | "detach"
                        | "read_csv"
                        | "read_csv_auto"
                        | "read_parquet"
                        | "read_json"
                        | "read_json_auto"
                        | "read_ndjson"
                        | "read_ndjson_auto"
                        | "read_json_objects"
                        | "read_ndjson_objects"
                        | "read_text"
                        | "read_blob"
                        | "glob"
                        | "sniff_csv"
                        | "parquet_scan"
                        | "parquet_metadata"
                        | "parquet_schema"
                        | "parquet_file_metadata"
                        | "parquet_kv_metadata"
                        | "csv_scan"
                        | "json_scan"
                        | "sqlite_scan"
                        | "sqlite_attach"
                        | "postgres_attach"
                        | "mysql_attach"
                ) {
                    return Err(StoreError::Invalid(format!(
                        "`{w}` is disabled in the built-in SQL console"
                    )));
                }
                if matches!(w.as_str(), "from" | "join")
                    && matches!(tokens.get(idx + 1), Some(SqlToken::StringLit))
                {
                    return Err(StoreError::Invalid(
                        "direct file scans are disabled in the built-in SQL console".into(),
                    ));
                }
                at_stmt_start = false;
            }
            SqlToken::StringLit | SqlToken::Other => {
                at_stmt_start = false;
            }
        }
    }
    Ok(())
}

fn build_where_clause(
    by_name: &HashMap<&str, &BuiltinColumnSchema>,
    keys: &[BuiltinCellInput],
    params_vec: &mut Vec<Option<String>>,
) -> StoreResult<String> {
    let mut conds = Vec::with_capacity(keys.len());
    for key in keys {
        if key.column == "__rowid__" {
            let v = key
                .value
                .as_ref()
                .ok_or_else(|| StoreError::Invalid("__rowid__ cannot be NULL".into()))?;
            params_vec.push(Some(v.clone()));
            conds.push(format!("rowid = CAST(?{} AS BIGINT)", params_vec.len()));
            continue;
        }
        let col = by_name
            .get(key.column.as_str())
            .ok_or_else(|| StoreError::Invalid(format!("unknown key column `{}`", key.column)))?;
        if let Some(v) = &key.value {
            params_vec.push(Some(v.clone()));
            conds.push(format!("{} = {}", quote_ident(&col.name), cast_placeholder(params_vec.len(), &col.data_type)));
        } else {
            conds.push(format!("{} IS NULL", quote_ident(&col.name)));
        }
    }
    Ok(conds.join(" AND "))
}

fn cast_placeholder(idx: usize, data_type: &str) -> String {
    let upper = data_type.trim().to_ascii_uppercase();
    if upper == "VARCHAR" || upper == "TEXT" || upper == "STRING" {
        format!("?{idx}")
    } else {
        format!("CAST(?{idx} AS {data_type})")
    }
}

fn format_value_ref(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Null => None,
        ValueRef::Boolean(b) => Some(b.to_string()),
        ValueRef::TinyInt(n) => Some(n.to_string()),
        ValueRef::SmallInt(n) => Some(n.to_string()),
        ValueRef::Int(n) => Some(n.to_string()),
        ValueRef::BigInt(n) => Some(n.to_string()),
        ValueRef::HugeInt(n) => Some(n.to_string()),
        ValueRef::UTinyInt(n) => Some(n.to_string()),
        ValueRef::USmallInt(n) => Some(n.to_string()),
        ValueRef::UInt(n) => Some(n.to_string()),
        ValueRef::UBigInt(n) => Some(n.to_string()),
        ValueRef::Float(n) => Some(n.to_string()),
        ValueRef::Double(n) => Some(n.to_string()),
        ValueRef::Decimal(d) => Some(d.to_string()),
        ValueRef::Text(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Some(format!("<BLOB {} B>", bytes.len())),
        other => Some(format!("{other:?}")),
    }
}

fn truncate_cell(s: String) -> String {
    if s.chars().count() <= MAX_CELL_PREVIEW_CHARS {
        return s;
    }
    let mut out: String = s.chars().take(MAX_CELL_PREVIEW_CHARS).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_modules_schema_crud_and_custom_sql() {
        let app_store = crate::memory_app();
        let app_tables = list_tables(&app_store).unwrap();
        assert!(!app_tables.iter().any(|t| t.name == "agent_memory"));
        assert!(app_tables.iter().any(|t| t.name == "setting" && t.module == "Settings & Config"));

        let store = crate::memory_shared();

        // List tables & verify module grouping.
        let tables = list_tables(&store).unwrap();
        assert!(tables.iter().any(|t| t.name == "agent_memory" && t.module == "Shared Memory"));

        // Describe table schema & DDL.
        let schema = describe_table(&store, "agent_memory").unwrap();
        assert_eq!(schema.module, "Shared Memory");
        assert!(schema.columns.iter().any(|c| c.name == "mem_key" && c.primary_key));
        assert!(schema.ddl.as_deref().unwrap_or("").contains("agent_memory"));

        // Insert row via generic CRUD.
        let inserted = insert_row(
            &store,
            "agent_memory",
            &[
                BuiltinCellInput { column: "project_key".into(), value: Some("proj-1".into()) },
                BuiltinCellInput { column: "project_name".into(), value: Some("alpha".into()) },
                BuiltinCellInput { column: "project_root".into(), value: Some("/ws/alpha".into()) },
                BuiltinCellInput { column: "mem_key".into(), value: Some("style".into()) },
                BuiltinCellInput { column: "content".into(), value: Some("Use DishUI".into()) },
                BuiltinCellInput { column: "tags".into(), value: Some("[\"ui\"]".into()) },
                BuiltinCellInput { column: "origin".into(), value: Some("manual".into()) },
                BuiltinCellInput { column: "author".into(), value: Some("user".into()) },
                BuiltinCellInput { column: "updated_ms".into(), value: Some("1000".into()) },
            ],
        )
        .unwrap();
        assert_eq!(inserted, 1);

        // Browse with search filter.
        let page = browse_table(&store, "agent_memory", Some("DishUI"), Some("updated_ms"), true, 50, 0).unwrap();
        assert_eq!(page.row_count, 1);
        assert_eq!(page.total_rows, Some(1.0));

        // Update row by PK.
        let updated = update_row(
            &store,
            "agent_memory",
            &[
                BuiltinCellInput { column: "project_key".into(), value: Some("proj-1".into()) },
                BuiltinCellInput { column: "mem_key".into(), value: Some("style".into()) },
            ],
            &[BuiltinCellInput { column: "content".into(), value: Some("Use DishUI + Paper Scale".into()) }],
        )
        .unwrap();
        assert_eq!(updated, 1);

        // Custom SQL query.
        let custom = execute_sql(&store, "SELECT mem_key, content FROM agent_memory WHERE project_key = 'proj-1'", 50).unwrap();
        assert_eq!(custom.row_count, 1);
        assert_eq!(custom.rows[0][1].as_deref(), Some("Use DishUI + Paper Scale"));

        // Delete row by PK.
        let deleted = delete_rows(
            &store,
            "agent_memory",
            &[vec![
                BuiltinCellInput { column: "project_key".into(), value: Some("proj-1".into()) },
                BuiltinCellInput { column: "mem_key".into(), value: Some("style".into()) },
            ]],
        )
        .unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(browse_table(&store, "agent_memory", None, None, false, 50, 0).unwrap().row_count, 0);
    }

    #[test]
    fn rejects_unknown_tables_and_columns() {
        let store = crate::memory_shared();
        assert!(describe_table(&store, "nonexistent_table").is_err());
        assert!(
            insert_row(
                &store,
                "agent_memory",
                &[BuiltinCellInput { column: "bogus; DROP TABLE memory_state".into(), value: Some("x".into()) }]
            )
            .is_err()
        );
    }

    #[test]
    fn diagnoses_and_cleans_artifacts_stale_migrations_and_archived_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("thoughtworks.duckdb");
        let stale_bak = dir.path().join("thoughtworks.duckdb.bak-9");
        std::fs::write(&stale_bak, vec![0u8; 4096]).unwrap();

        let store = Store::open(&db_path, crate::APP_MIGRATIONS, false).unwrap();
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO app_state (namespace, key, value) VALUES ('migration', '/tmp/settings.toml', '{\"status\":\"failed\",\"reason\":\"OOM\"}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_task VALUES ('p1', 't-arch', 1.0, '{\"task\":{\"id\":\"t-arch\",\"status\":\"archived\"}}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO agent_entry VALUES ('p1', 't-arch', 0, 0, 'agent', 'assistant', 'old', '{\"type\":\"agent\"}'::JSON, 1.0)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO search_history (tab, query, scope, recorded_at) VALUES ('find', 'needle', 'p1', 1.0)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let entries = [("app", "Thought App", &store)];
        let scan_dirs = [("data", dir.path())];
        let report = diagnose_stores(&entries, &scan_dirs).unwrap();
        assert_eq!(report.databases.len(), 1);
        assert!(report.cleanup_targets.iter().any(|t| t.id == "artifact:data:thoughtworks.duckdb.bak-9" && t.safe_recommended));
        assert!(report.cleanup_targets.iter().any(|t| t.id == "stale_migration:app" && t.safe_recommended));
        assert!(report.cleanup_targets.iter().any(|t| t.id == "archived_sessions:app" && !t.safe_recommended));
        assert!(report.cleanup_targets.iter().any(|t| t.id == "table:app:search_history" && !t.safe_recommended));

        let cleaned = cleanup_targets(
            &entries,
            &scan_dirs,
            &[
                "artifact:data:thoughtworks.duckdb.bak-9".into(),
                "stale_migration:app".into(),
                "archived_sessions:app".into(),
                "table:app:search_history".into(),
            ],
            true,
        )
        .unwrap();
        assert_eq!(cleaned.deleted_items, 4);
        assert!(!stale_bak.exists());
        assert!(cleaned.freed_bytes >= 4096.0);

        let after = diagnose_stores(&entries, &scan_dirs).unwrap();
        assert!(after.cleanup_targets.is_empty());
    }

    #[test]
    fn resets_single_or_all_stores_to_fresh_state() {
        let dir = tempfile::tempdir().unwrap();
        let app_store = Store::open(&dir.path().join("thoughtworks.duckdb"), crate::APP_MIGRATIONS, false).unwrap();
        let wiki_store = Store::open(&dir.path().join("wiki.duckdb"), crate::WIKI_MIGRATIONS, false).unwrap();
        app_store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO app_state (namespace, key, value) VALUES ('ui', 'theme', '\"dark\"'::JSON)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        wiki_store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO wiki_space (id, scope, project_key, title) VALUES ('global', 'global', '', 'Global')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let entries = [("app", "Thought App", &app_store), ("wiki", "Knowledge Wiki", &wiki_store)];
        let res = reset_stores(&entries, "all").unwrap();
        assert_eq!(res.reset_dbs, vec!["app".to_owned(), "wiki".to_owned()]);
        assert_eq!(res.databases.len(), 2);
        assert_eq!(browse_table(&app_store, "app_state", None, None, false, 50, 0).unwrap().row_count, 0);
        assert_eq!(browse_table(&wiki_store, "wiki_space", None, None, false, 50, 0).unwrap().row_count, 0);
    }

    #[test]
    fn isolates_tables_across_singleton_catalogs_and_blocks_sandbox_escape_sql() {
        let app_store = crate::memory_app();
        let mem_store = crate::memory_shared();
        let wiki_store = Store::memory(crate::WIKI_MIGRATIONS, false).unwrap();

        let app_tables = list_tables(&app_store).unwrap();
        let mem_tables = list_tables(&mem_store).unwrap();
        let wiki_tables = list_tables(&wiki_store).unwrap();
        assert!(app_tables.iter().any(|t| t.name == "agent_task"));
        assert!(!app_tables.iter().any(|t| t.name == "agent_memory"));
        assert!(!app_tables.iter().any(|t| t.name == "wiki_page"));
        assert!(mem_tables.iter().any(|t| t.name == "agent_memory"));
        assert!(!mem_tables.iter().any(|t| t.name == "agent_task"));
        assert!(wiki_tables.iter().any(|t| t.name == "wiki_page"));
        assert!(!wiki_tables.iter().any(|t| t.name == "agent_memory"));

        for blocked in [
            "ATTACH '/tmp/evil.duckdb' AS evil",
            "DETACH memory",
            "USE memory",
            "COPY (SELECT 1) TO '/tmp/out.csv'",
            "EXPORT DATABASE '/tmp/dump'",
            "SELECT * FROM read_csv('/etc/hosts')",
            "SELECT * FROM read_text('/etc/hosts')",
            "SELECT * FROM '/etc/hosts'",
            "SELECT * FROM glob('/tmp/*')",
            "-- comment\nATTACH ':memory:' AS x",
        ] {
            let err = execute_sql(&app_store, blocked, 10).unwrap_err();
            assert!(
                err.to_string().contains("disabled in the built-in SQL console"),
                "expected sandbox rejection for `{blocked}`, got: {err}"
            );
        }

        // String literals mentioning blocked words in ordinary data queries must still work.
        let ok = execute_sql(&app_store, "SELECT 'attach read_csv from' AS msg", 10).unwrap();
        assert_eq!(ok.row_count, 1);
    }
}
