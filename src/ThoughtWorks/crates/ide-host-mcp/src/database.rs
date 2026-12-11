//! Database MCP tools: inspect configured data sources, schemas, tables, columns,
//! foreign keys, and execute SQL queries directly from an Agent without falling back
//! to file/text search.

use crate::tool::{Output, Param, ParamType, Tool};
use ide_core::{IdeError, IdeResult, error::ErrorKind};
use ide_db::{DataSource, DbManager};
use serde_json::{Value, json};

/// Default row cap for `db_query` when the caller omits `limit`.
const DEFAULT_LIMIT: usize = 50;
/// Maximum rows returned by `db_query` to keep Agent context bounded.
const MAX_LIMIT: usize = 200;
/// Maximum characters per cell value in `db_query` output.
const MAX_CELL_CHARS: usize = 500;

pub fn tools() -> Vec<Tool> {
    vec![db_list_sources(), db_list_tables(), db_describe_table(), db_query()]
}

/// Resolves `source` (optional data source id or display name) to a `(target_id, DataSource)`.
/// When omitted, prefers the first connected source, else the first configured source.
fn resolve_source(db: &DbManager, requested: Option<&str>) -> IdeResult<(String, DataSource)> {
    let sources = db.sources()?;
    if sources.is_empty() {
        return Err(IdeError::not_found(
            "No database data sources are configured in this project. Add one in the Database tool window first.",
        ));
    }
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        // Accept composite target ids (`<source_id>\0<database>`) directly when the base id exists.
        if let Some((base_id, _)) = raw.split_once('\0')
            && let Some(src) = sources.iter().find(|s| s.id == base_id)
        {
            return Ok((raw.to_owned(), src.clone()));
        }
        if let Some(src) = sources.iter().find(|s| s.id == raw) {
            return Ok((src.id.clone(), src.clone()));
        }
        if let Some(src) = sources.iter().find(|s| s.name.eq_ignore_ascii_case(raw)) {
            return Ok((src.id.clone(), src.clone()));
        }
        let available: Vec<&str> = sources.iter().map(|s| s.name.as_str()).collect();
        return Err(IdeError::not_found(format!(
            "Data source `{raw}` not found. Available sources: {}",
            available.join(", ")
        )));
    }
    let connected = db.connected();
    if let Some(conn_id) = connected.first() {
        let base_id = conn_id.split_once('\0').map_or(conn_id.as_str(), |(id, _)| id);
        if let Some(src) = sources.iter().find(|s| s.id == base_id) {
            return Ok((conn_id.clone(), src.clone()));
        }
    }
    let first = sources[0].clone();
    Ok((first.id.clone(), first))
}

async fn ensure_connected(db: &DbManager, target_id: &str) -> IdeResult<()> {
    if !db.connected().iter().any(|c| c == target_id) {
        db.pool(target_id).await.map(|_| ())?;
    }
    Ok(())
}

/// Resolves the schema to inspect: caller-provided `schema`, else the source's first/default schema.
async fn resolve_schema(db: &DbManager, target_id: &str, requested: Option<&str>) -> IdeResult<(String, Vec<String>)> {
    let schemas = db.schemas(target_id).await.unwrap_or_default();
    if let Some(s) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        // Allow `database.schema` (as shown in the console toolbar) by taking the matching suffix if needed.
        if schemas.iter().any(|cand| cand == s) {
            return Ok((s.to_owned(), schemas));
        }
        if let Some((_, short)) = s.rsplit_once('.')
            && schemas.iter().any(|cand| cand == short)
        {
            return Ok((short.to_owned(), schemas));
        }
        return Ok((s.to_owned(), schemas));
    }
    let picked = schemas
        .iter()
        .find(|s| s.eq_ignore_ascii_case("public") || s.eq_ignore_ascii_case("main"))
        .or_else(|| schemas.first())
        .cloned()
        .unwrap_or_default();
    Ok((picked, schemas))
}

/// Strips leading SQL comments (`-- ...` and `/* ... */`) and whitespace to inspect the leading keyword.
fn leading_sql_keyword(sql: &str) -> Option<String> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'-' && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        break;
    }
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
        i += 1;
    }
    if i > start {
        Some(sql[start..i].to_ascii_uppercase())
    } else {
        None
    }
}

/// Conservative check for whether a SQL statement is read-only (no data/schema mutation).
pub(crate) fn is_read_only_sql(sql: &str) -> bool {
    let Some(kw) = leading_sql_keyword(sql) else {
        return false;
    };
    match kw.as_str() {
        "SELECT" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" => true,
        "PRAGMA" => !sql.contains('='),
        "WITH" => {
            // CTEs can wrap INSERT/UPDATE/DELETE in PostgreSQL; require no DML keywords outside strings.
            let upper = sql.to_ascii_uppercase();
            !["INSERT ", "UPDATE ", "DELETE ", "MERGE ", "DROP ", "ALTER ", "CREATE ", "TRUNCATE "]
                .iter()
                .any(|m| upper.contains(m))
        }
        _ => false,
    }
}

fn truncate_cell(text: &str) -> String {
    if text.chars().count() <= MAX_CELL_CHARS {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(MAX_CELL_CHARS).collect();
    format!("{prefix}…")
}

fn db_list_sources() -> Tool {
    Tool::new(
        "db_list_sources",
        "Lists all configured database data sources in the IDE (PostgreSQL, MySQL, SQLite, DuckDB, etc.) \
with their `id`, `name`, `driver`, `database`, `host`, `port`, `readOnly`, and `connected` status. \
Use this tool (followed by `db_list_tables`, `db_describe_table`, `db_query`) whenever the user asks \
about a database, its purpose, tables, schema, or data — instead of searching project files.",
        |call| async move {
            let db = call.project().db.clone();
            let connected = db.connected();
            let sources: Vec<Value> = db
                .sources()?
                .into_iter()
                .map(|s| {
                    let is_connected = connected
                        .iter()
                        .any(|c| c == &s.id || c.starts_with(&format!("{}\0", s.id)));
                    json!({
                        "id": s.id,
                        "name": s.name,
                        "driver": s.driver,
                        "host": s.host,
                        "port": s.port,
                        "database": s.database,
                        "readOnly": s.read_only,
                        "connected": is_connected,
                    })
                })
                .collect();
            Output::json(json!({ "sources": sources }))
        },
    )
}

fn db_list_tables() -> Tool {
    Tool::new(
        "db_list_tables",
        "Lists schemas and tables/views in a configured database data source. \
Use this to understand what a database contains and find relevant tables before calling `db_describe_table` or `db_query`.",
        |call| async move {
            let db = call.project().db.clone();
            let requested_source = call.opt_str("source")?;
            let requested_schema = call.opt_str("schema")?;
            let (target_id, source) = resolve_source(&db, requested_source.as_deref())?;
            ensure_connected(&db, &target_id).await?;
            let (schema, schemas) = resolve_schema(&db, &target_id, requested_schema.as_deref()).await?;
            let tables = db.tables(&target_id, &schema).await?;
            let table_items: Vec<Value> = tables
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "kind": t.kind,
                    })
                })
                .collect();
            Output::json(json!({
                "sourceId": target_id,
                "sourceName": source.name,
                "driver": source.driver,
                "database": source.database,
                "schema": schema,
                "schemas": schemas,
                "tables": table_items,
            }))
        },
    )
    .param(Param::optional(
        "source",
        ParamType::String,
        "Data source `id` or `name` (from `db_list_sources`). Defaults to the active/first configured source.",
    ))
    .param(Param::optional(
        "schema",
        ParamType::String,
        "Schema name (e.g. `public`, `main`). Defaults to the source's default schema.",
    ))
}

fn db_describe_table() -> Tool {
    Tool::new(
        "db_describe_table",
        "Inspects a table's full structure: columns (name, dataType, nullable, default, primaryKey), \
indexes, foreign keys (related tables), and CREATE TABLE DDL when available.",
        |call| async move {
            let db = call.project().db.clone();
            let table = call.str("table")?;
            let requested_source = call.opt_str("source")?;
            let requested_schema = call.opt_str("schema")?;
            let (target_id, source) = resolve_source(&db, requested_source.as_deref())?;
            ensure_connected(&db, &target_id).await?;
            let (schema, _) = resolve_schema(&db, &target_id, requested_schema.as_deref()).await?;
            let details = db.table_details(&target_id, &schema, &table).await?;
            let ddl = db.ddl(&target_id, &schema, &table).await.ok();
            Output::json(json!({
                "sourceId": target_id,
                "sourceName": source.name,
                "driver": source.driver,
                "schema": schema,
                "table": table,
                "columns": details.columns,
                "indexes": details.indexes,
                "foreignKeys": details.foreign_keys,
                "ddl": ddl,
            }))
        },
    )
    .param(Param::required("table", ParamType::String, "Table or view name to inspect"))
    .param(Param::optional(
        "source",
        ParamType::String,
        "Data source `id` or `name` (from `db_list_sources`). Defaults to the active/first configured source.",
    ))
    .param(Param::optional(
        "schema",
        ParamType::String,
        "Schema name (e.g. `public`, `main`). Defaults to the source's default schema.",
    ))
}

fn db_query() -> Tool {
    Tool::new(
        "db_query",
        "Executes a SQL query against a configured database data source and returns columns, rows, rowCount, and elapsedMs. \
Read-only queries (`SELECT`, `SHOW`, `DESCRIBE`, `EXPLAIN`, `WITH ... SELECT`) run immediately; \
modifying statements require user confirmation and are refused on read-only data sources.",
        |call| async move {
            let db = call.project().db.clone();
            let sql = call.str("sql")?;
            if sql.trim().is_empty() {
                return Err(IdeError::invalid("sql must not be empty"));
            }
            let requested_source = call.opt_str("source")?;
            let requested_schema = call.opt_str("schema")?;
            let limit = call
                .opt_i64("limit")?
                .map(|n| n.clamp(1, MAX_LIMIT as i64) as usize)
                .unwrap_or(DEFAULT_LIMIT);

            let (target_id, source) = resolve_source(&db, requested_source.as_deref())?;
            let read_only = is_read_only_sql(&sql);
            if !read_only {
                if source.read_only {
                    return Err(IdeError::new(
                        ErrorKind::PermissionDenied,
                        format!("Data source `{}` is read-only; modifying SQL is not permitted.", source.name),
                    ));
                }
                call.confirm(
                    &format!("Execute SQL on `{}`", source.name),
                    Some(sql.clone()),
                )
                .await?;
            }

            ensure_connected(&db, &target_id).await?;
            let schema = if let Some(s) = requested_schema.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(s.to_owned())
            } else {
                None
            };

            let result = db
                .execute_from(&target_id, &sql, 0, limit, &call.cancel, schema.as_deref())
                .await?;

            let columns: Vec<Value> = result
                .columns
                .iter()
                .map(|c| json!({ "name": c.name, "typeName": c.type_name }))
                .collect();
            let rows: Vec<Vec<Value>> = result
                .rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|cell| match cell {
                            Some(v) => Value::String(truncate_cell(v)),
                            None => Value::Null,
                        })
                        .collect()
                })
                .collect();

            Output::json(json!({
                "sourceId": target_id,
                "sourceName": source.name,
                "driver": source.driver,
                "schema": schema,
                "columns": columns,
                "rows": rows,
                "rowCount": rows.len(),
                "hasMore": result.has_more,
                "affected": result.affected,
                "elapsedMs": result.elapsed_ms,
            }))
        },
    )
    .param(Param::required("sql", ParamType::String, "SQL statement to execute"))
    .param(Param::optional(
        "source",
        ParamType::String,
        "Data source `id` or `name` (from `db_list_sources`). Defaults to the active/first configured source.",
    ))
    .param(Param::optional(
        "schema",
        ParamType::String,
        "Optional schema context for unqualified table names",
    ))
    .param(Param::optional(
        "limit",
        ParamType::Integer,
        "Maximum rows to return (default 50, max 200)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_sql_classification() {
        assert!(is_read_only_sql("SELECT * FROM flowcharts LIMIT 10"));
        assert!(is_read_only_sql("  -- comment\n/* block */ select count(*) from users"));
        assert!(is_read_only_sql("WITH recent AS (SELECT id FROM logs) SELECT * FROM recent"));
        assert!(is_read_only_sql("EXPLAIN SELECT 1"));
        assert!(is_read_only_sql("SHOW TABLES"));
        assert!(is_read_only_sql("PRAGMA table_info(users)"));

        assert!(!is_read_only_sql("INSERT INTO users VALUES (1)"));
        assert!(!is_read_only_sql("UPDATE users SET name = 'a'"));
        assert!(!is_read_only_sql("DELETE FROM users"));
        assert!(!is_read_only_sql("DROP TABLE users"));
        assert!(!is_read_only_sql("PRAGMA foreign_keys = ON"));
        assert!(!is_read_only_sql("WITH d AS (DELETE FROM users RETURNING *) SELECT * FROM d"));
    }
}
