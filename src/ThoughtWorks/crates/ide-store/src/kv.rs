//! Small keyed state (plans/4.md §3.3): `app_state` for the backend's former JSON files
//! and `ui_state` for what the frontend kept in localStorage.

use crate::engine::Store;
use crate::error::StoreResult;
use duckdb::{OptionalExt, params};
use ide_core::event::{UiStateEntry, UiStateSnapshot};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value as Json;
use std::path::Path;

const UI_META: &str = "ui_state";

pub const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "
    CREATE TABLE app_state (
      namespace VARCHAR NOT NULL, key VARCHAR NOT NULL, value JSON NOT NULL,
      updated_at TIMESTAMPTZ NOT NULL DEFAULT now(), PRIMARY KEY (namespace, key)
    );
    CREATE TABLE ui_state (
      scope VARCHAR NOT NULL, key VARCHAR NOT NULL, value JSON NOT NULL,
      updated_at TIMESTAMPTZ NOT NULL DEFAULT now(), PRIMARY KEY (scope, key)
    );
    ",
)];

/// `app_state` / `ui_state` access.
#[derive(Clone)]
pub struct KvRepo {
    store: Store,
}

impl KvRepo {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn is_persistent(&self) -> bool {
        self.store.is_persistent()
    }

    /// Imports a former JSON document once. The row and its source hash commit together;
    /// the original remains recoverable until that durable commit has succeeded.
    pub fn import_json<T: DeserializeOwned + Serialize + Send>(
        &self,
        namespace: &str,
        key: &str,
        file: &Path,
    ) -> StoreResult<Option<T>> {
        let source = file.to_string_lossy().into_owned();
        let loaded = self.store.transaction(|c| {
            let current = read_value(c, "app_state", "namespace", namespace, key)?;
            if let Some(value) = current {
                return Ok(Some(serde_json::from_value(value)?));
            }
            let bytes = match std::fs::read(file) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let value: T = serde_json::from_slice(&bytes)?;
            let json = serde_json::to_value(&value)?;
            write_value(c, "app_state", "namespace", namespace, key, Some(&json))?;
            let hash = bytes
                .iter()
                .fold(0xcbf29ce484222325u64, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3));
            write_value(
                c,
                "app_state",
                "namespace",
                "migration",
                &source,
                Some(&serde_json::json!({"hash": format!("{hash:016x}"), "status": "imported"})),
            )?;
            Ok(Some(value))
        })?;
        if loaded.is_some() && self.is_persistent() && self.get("migration", &source)?.is_some() && file.exists() {
            let database = self.store.info()?.path;
            retire_json(file, Path::new(&database))?;
        }
        Ok(loaded)
    }

    /// A consistent snapshot and revision, read under the same connection lock.
    pub fn ui_snapshot(&self) -> StoreResult<UiStateSnapshot> {
        self.store.transaction(|c| snapshot(c, self.is_persistent()))
    }

    /// Applies a batch atomically and returns exactly the committed changes. Import
    /// never overwrites a newer database value and acknowledges only durable storage.
    pub fn ui_commit(&self, entries: &[UiStateEntry], import: bool) -> StoreResult<UiStateSnapshot> {
        self.store.transaction(|c| {
            if import && read_value(c, "app_state", "namespace", "migration", "ui_state:__imported__")?.is_some() {
                return snapshot(c, self.is_persistent());
            }
            let mut changed = Vec::with_capacity(entries.len());
            for entry in entries {
                if import && read_value(c, "ui_state", "scope", &entry.scope, &entry.key)?.is_some() {
                    continue;
                }
                let value = entry.value.as_ref().map(|value| Json::String(value.clone()));
                write_value(c, "ui_state", "scope", &entry.scope, &entry.key, value.as_ref())?;
                project_search_history(c, entry)?;
                changed.push(entry.clone());
            }
            let revision = ui_revision(c)? + 1;
            write_value(c, "app_state", "namespace", UI_META, "revision", Some(&Json::from(revision)))?;
            if import {
                let source = serde_json::to_vec(entries)?;
                let hash = source.iter().fold(0xcbf29ce484222325u64, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3));
                write_value(c, "app_state", "namespace", "migration", "ui_state:__imported__",
                    Some(&serde_json::json!({"count": entries.len(), "hash": format!("{hash:016x}"), "status": "imported"})))?;
                return snapshot(c, self.is_persistent());
            }
            Ok(UiStateSnapshot { store_id: ui_store_id(c)?, revision, entries: changed, persistent: self.is_persistent(), imported: false })
        })
    }

    pub fn get(&self, namespace: &str, key: &str) -> StoreResult<Option<Json>> {
        get(&self.store, "app_state", "namespace", namespace, key)
    }

    pub fn put(&self, namespace: &str, key: &str, value: Option<&Json>) -> StoreResult<()> {
        put(&self.store, "app_state", "namespace", namespace, &[(key, value)])
    }

    /// The frontend's keys of `scope` (`global`, `project:<key>`, …).
    pub fn ui_entries(&self, scope: &str) -> StoreResult<Vec<(String, Json)>> {
        self.store.read(|c| {
            let mut stmt = c.prepare("SELECT key, value::VARCHAR FROM ui_state WHERE scope = ? ORDER BY key")?;
            let rows = stmt.query_map([scope], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                let (k, v) = row?;
                out.push((k, serde_json::from_str(&v)?));
            }
            Ok(out)
        })
    }

    /// Writes (or with `None` removes) several frontend keys in one transaction.
    pub fn ui_put(&self, scope: &str, entries: &[(&str, Option<&Json>)]) -> StoreResult<()> {
        put(&self.store, "ui_state", "scope", scope, entries)
    }
}

fn get(store: &Store, table: &str, group: &str, owner: &str, key: &str) -> StoreResult<Option<Json>> {
    store.read(|c| read_value(c, table, group, owner, key))
}

fn put(store: &Store, table: &str, group: &str, owner: &str, entries: &[(&str, Option<&Json>)]) -> StoreResult<()> {
    store.transaction(|c| {
        for (key, value) in entries {
            write_value(c, table, group, owner, key, *value)?;
        }
        Ok(())
    })
}

/// Keep typed history queries in step with the browser-compatible cache document.
fn project_search_history(c: &duckdb::Connection, entry: &UiStateEntry) -> StoreResult<()> {
    let key = entry.key.to_ascii_lowercase();
    if !key.contains("history")
        || !(key.contains("search") || key.contains("find") || key.contains("replace") || key.contains("runanything"))
    {
        return Ok(());
    }
    let prefix = format!("{}#", entry.key);
    c.execute(
        "DELETE FROM search_history WHERE scope = ? AND (tab = ? OR starts_with(tab, ?))",
        params![entry.scope, entry.key, prefix],
    )?;
    let Some(text) = entry.value.as_deref() else { return Ok(()) };
    let Ok(Json::Array(values)) = serde_json::from_str::<Json>(text) else { return Ok(()) };
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f64() * 1000.0;
    for (position, value) in values.iter().enumerate() {
        let query = value.as_str().or_else(|| value.get("query").and_then(Json::as_str));
        let Some(query) = query else { continue };
        let tab = value
            .get("tab")
            .and_then(Json::as_str)
            .map(|tab| format!("{prefix}{tab}"))
            .unwrap_or_else(|| entry.key.clone());
        c.execute("INSERT INTO search_history (tab, query, scope, recorded_at) VALUES (?, ?, ?, ?) ON CONFLICT (tab, scope, query) DO NOTHING",
            params![tab, query, entry.scope, now - position as f64])?;
    }
    Ok(())
}

fn read_value(c: &duckdb::Connection, table: &str, group: &str, owner: &str, key: &str) -> StoreResult<Option<Json>> {
    let text: Option<String> = c
        .query_row(
            &format!("SELECT value::VARCHAR FROM {table} WHERE {group} = ? AND key = ?"),
            params![owner, key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(text.map(|text| serde_json::from_str(&text)).transpose()?)
}

fn write_value(
    c: &duckdb::Connection,
    table: &str,
    group: &str,
    owner: &str,
    key: &str,
    value: Option<&Json>,
) -> StoreResult<()> {
    match value {
        Some(value) => c.execute(
            &format!(
                "INSERT INTO {table} ({group}, key, value) VALUES (?, ?, ?::JSON)
                ON CONFLICT ({group}, key) DO UPDATE SET value = excluded.value, updated_at = now()"
            ),
            params![owner, key, serde_json::to_string(value)?],
        )?,
        None => c.execute(&format!("DELETE FROM {table} WHERE {group} = ? AND key = ?"), params![owner, key])?,
    };
    Ok(())
}

fn ui_revision(c: &duckdb::Connection) -> StoreResult<u64> {
    Ok(read_value(c, "app_state", "namespace", UI_META, "revision")?.and_then(|value| value.as_u64()).unwrap_or(0))
}

fn ui_store_id(c: &duckdb::Connection) -> StoreResult<String> {
    if let Some(Json::String(id)) = read_value(c, "app_state", "namespace", UI_META, "store_id")? {
        return Ok(id);
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let id = format!("{nanos:x}-{:x}", std::process::id());
    write_value(c, "app_state", "namespace", UI_META, "store_id", Some(&Json::String(id.clone())))?;
    Ok(id)
}

fn snapshot(c: &duckdb::Connection, persistent: bool) -> StoreResult<UiStateSnapshot> {
    let mut statement = c.prepare("SELECT scope, key, value::VARCHAR FROM ui_state ORDER BY scope, key")?;
    let rows = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?;
    let mut entries = Vec::new();
    for row in rows {
        let (scope, key, value) = row?;
        let value: Json = serde_json::from_str(&value)?;
        entries.push(UiStateEntry {
            scope,
            key,
            value: Some(value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string())),
        });
    }
    Ok(UiStateSnapshot {
        store_id: ui_store_id(c)?,
        revision: ui_revision(c)?,
        entries,
        persistent,
        imported: read_value(c, "app_state", "namespace", "migration", "ui_state:__imported__")?.is_some(),
    })
}

fn retire_json(file: &Path, database: &Path) -> StoreResult<()> {
    let Some(parent) = database.parent() else { return Ok(()) };
    let Some(name) = file.file_name() else { return Ok(()) };
    let day = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() / 86400;
    let legacy = parent.join("legacy").join(day.to_string());
    std::fs::create_dir_all(&legacy)?;
    let mut target = legacy.join(name);
    for n in 2.. {
        if !target.exists() {
            break;
        }
        target = legacy.join(format!("{}.{n}", name.to_string_lossy()));
    }
    std::fs::rename(file, &target)?;
    tracing::info!(source = %file.display(), backup = %target.display(), "migrated JSON application state");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_and_ui_state_are_keyed_by_owner() {
        let r = KvRepo::new(crate::memory_app());
        r.put("recent", "list", Some(&json!(["/a"]))).unwrap();
        assert_eq!(r.get("recent", "list").unwrap(), Some(json!(["/a"])));
        r.put("recent", "list", None).unwrap();
        assert_eq!(r.get("recent", "list").unwrap(), None);
        r.ui_put("project:k", &[("bookmarks", Some(&json!([1]))), ("tree", Some(&json!({})))]).unwrap();
        r.ui_put("global", &[("theme", Some(&json!("dark")))]).unwrap();
        assert_eq!(r.ui_entries("project:k").unwrap().len(), 2);
        r.ui_put("project:k", &[("tree", None)]).unwrap();
        assert_eq!(r.ui_entries("project:k").unwrap(), vec![("bookmarks".to_owned(), json!([1]))]);
    }

    #[test]
    fn browser_import_is_idempotent_and_never_overwrites_database_values() {
        let repo = KvRepo::new(crate::memory_app());
        let entry = |value: &str| UiStateEntry {
            scope: "global".into(),
            key: "thoughtworks.theme".into(),
            value: Some(value.into()),
        };
        let first = repo.ui_commit(&[entry("new")], false).unwrap();
        let imported = repo.ui_commit(&[entry("old")], true).unwrap();
        assert_eq!(imported.entries, vec![entry("new")]);
        assert!(imported.imported);
        assert!(imported.revision > first.revision);
        let again = repo.ui_commit(&[entry("older")], true).unwrap();
        assert_eq!(again.revision, imported.revision);
        assert_eq!(again.store_id, first.store_id);
        assert!(repo.get("migration", "ui_state:__imported__").unwrap().unwrap()["hash"].is_string());
    }

    #[test]
    fn failed_batch_rolls_back_values_and_revision() {
        let store = crate::memory_app();
        store
            .transaction(|c| {
                c.execute_batch("DROP TABLE search_history")?;
                Ok(())
            })
            .unwrap();
        let repo = KvRepo::new(store);
        let entries = [
            UiStateEntry { scope: "global".into(), key: "thoughtworks.theme".into(), value: Some("dark".into()) },
            UiStateEntry {
                scope: "global".into(),
                key: "thoughtworks.search.findHistory.v1".into(),
                value: Some("[\"query\"]".into()),
            },
        ];
        assert!(repo.ui_commit(&entries, false).is_err());
        let result = repo.ui_snapshot().unwrap();
        assert_eq!(result.revision, 0);
        assert!(result.entries.is_empty());
    }

    #[test]
    fn json_migration_validates_and_archives_only_after_a_durable_commit() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("recent.json");
        std::fs::write(&source, "broken").unwrap();
        let repo = KvRepo::new(crate::open_app(&dir.path().join(crate::APP_DB)).unwrap());
        assert!(repo.import_json::<Vec<String>>("recent", "list", &source).is_err());
        assert!(source.exists());
        assert!(repo.get("recent", "list").unwrap().is_none());
        std::fs::write(&source, "[\"/project\"]").unwrap();
        assert_eq!(repo.import_json::<Vec<String>>("recent", "list", &source).unwrap(), Some(vec!["/project".into()]));
        assert!(!source.exists());
        assert!(dir.path().join("legacy").exists());
        assert!(repo.get("migration", &source.to_string_lossy()).unwrap().unwrap()["hash"].is_string());
        assert_eq!(repo.import_json::<Vec<String>>("recent", "list", &source).unwrap(), Some(vec!["/project".into()]));
    }

    #[test]
    fn memory_import_keeps_the_only_durable_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("docker.json");
        std::fs::write(&source, "{}").unwrap();
        let repo = KvRepo::new(crate::memory_app());
        assert_eq!(repo.import_json::<Json>("docker", "settings", &source).unwrap(), Some(json!({})));
        assert!(source.exists());
    }
}
