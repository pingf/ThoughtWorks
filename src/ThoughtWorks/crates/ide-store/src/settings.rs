//! Configuration tables (plans/4.md §3.2): settings per layer, their revision log, and
//! the other files that used to be TOML (run configurations, data sources, custom agents,
//! language overrides) as JSON documents keyed by their owner.

use crate::engine::Store;
use crate::error::StoreResult;
use duckdb::{OptionalExt, params};
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

pub const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "
    CREATE TABLE setting (
      scope       VARCHAR NOT NULL CHECK (scope IN ('global', 'project')),
      project_key VARCHAR NOT NULL DEFAULT '',
      project_root VARCHAR,
      layer       JSON NOT NULL,
      updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
      updated_by  VARCHAR NOT NULL,
      PRIMARY KEY (scope, project_key)
    );
    CREATE SEQUENCE setting_rev START 1;
    CREATE TABLE setting_revision (
      rev BIGINT PRIMARY KEY DEFAULT nextval('setting_rev'),
      scope VARCHAR NOT NULL, project_key VARCHAR NOT NULL, key VARCHAR NOT NULL,
      old_value JSON, new_value JSON,
      changed_at TIMESTAMPTZ NOT NULL DEFAULT now(), changed_by VARCHAR NOT NULL
    );
    CREATE TABLE config_doc (
      kind  VARCHAR NOT NULL,          -- run | run.local | data-sources | agent | language
      owner VARCHAR NOT NULL,          -- project key, '' for global, the agent / language id
      owner_root VARCHAR,
      doc   JSON NOT NULL,
      updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
      PRIMARY KEY (kind, owner)
    );
    ",
)];

/// A settings layer: `global`, or one project's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer<'a> {
    Global,
    Project { key: &'a str, root: &'a str },
}

impl Layer<'_> {
    fn parts(&self) -> (&'static str, &str, Option<&str>) {
        match self {
            Layer::Global => ("global", "", None),
            Layer::Project { key, root } => ("project", key, Some(root)),
        }
    }
}

/// One stored change to a settings key.
#[derive(Clone, Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Revision {
    pub rev: i64,
    pub key: String,
    #[specta(type = Option<specta_json::Json>)]
    pub old_value: Option<Json>,
    #[specta(type = Option<specta_json::Json>)]
    pub new_value: Option<Json>,
    pub at: String,
    pub by: String,
}

mod specta_json {
    /// Any JSON value, as specta sees it.
    pub type Json = specta_typescript::Unknown;
}

/// Settings layers and configuration documents, in the app database or a project's.
#[derive(Clone)]
pub struct ConfigRepo {
    inner: Arc<Lazy>,
}

/// A project's database is created on its first write: opening a folder adds nothing to it.
struct Lazy {
    store: OnceLock<Store>,
    project: Option<PathBuf>,
}

impl ConfigRepo {
    pub fn new(store: Store) -> Self {
        Self { inner: Arc::new(Lazy { store: OnceLock::from(store), project: None }) }
    }

    /// `<root>/.thoughtworks/project.duckdb`. Until something is written (or the file exists)
    /// reads see an empty database and nothing is created.
    pub fn project(root: &Path) -> Self {
        Self { inner: Arc::new(Lazy { store: OnceLock::new(), project: Some(root.to_path_buf()) }) }
    }

    /// The database if it exists.
    fn existing(&self) -> Option<&Store> {
        if let Some(store) = self.inner.store.get() {
            return Some(store);
        }
        let root = self.inner.project.as_deref()?;
        ide_core::project_dir::path(root, crate::PROJECT_DB)
            .is_file()
            .then(|| self.inner.store.get_or_init(|| crate::project_store(root)))
    }

    /// The database, created now if needed.
    fn created(&self) -> &Store {
        self.inner
            .store
            .get_or_init(|| crate::project_store(self.inner.project.as_deref().expect("a project database")))
    }

    fn writable(&self) -> StoreResult<&Store> {
        let store = self.created();
        if store.is_read_only() {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,
                "Settings database is read-only because its schema is newer. Upgrade ThoughtWorks before changing settings.").into());
        }
        Ok(store)
    }

    /// The layer's stored JSON tree (only the values that differ from the defaults).
    pub fn layer(&self, layer: Layer) -> StoreResult<Option<Json>> {
        let (scope, key, _) = layer.parts();
        let Some(store) = self.existing() else { return Ok(None) };
        store.read(|c| {
            let text: Option<String> = c
                .query_row(
                    "SELECT layer::VARCHAR FROM setting WHERE scope = ? AND project_key = ?",
                    params![scope, key],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
        })
    }

    /// Whether the layer has been stored (migrated) yet.
    pub fn has_layer(&self, layer: Layer) -> StoreResult<bool> {
        Ok(self.layer(layer)?.is_some())
    }

    /// Replaces the layer with `tree`, logging `key`'s old and new value.
    pub fn put_layer(
        &self,
        layer: Layer,
        tree: &Json,
        change: Option<(&str, Option<&Json>, Option<&Json>)>,
        by: &str,
    ) -> StoreResult<()> {
        self.put_layer_checked(layer, tree, change, by, None)
    }

    pub fn put_layer_checked(
        &self,
        layer: Layer,
        tree: &Json,
        change: Option<(&str, Option<&Json>, Option<&Json>)>,
        by: &str,
        expected: Option<&Json>,
    ) -> StoreResult<()> {
        let (scope, key, root) = layer.parts();
        let text = serde_json::to_string(tree)?;
        self.writable()?.transaction(|c| {
            if let Some(expected) = expected {
                let current: Option<String> = c
                    .query_row(
                        "SELECT layer::VARCHAR FROM setting WHERE scope = ? AND project_key = ?",
                        params![scope, key],
                        |r| r.get(0),
                    )
                    .optional()?;
                let current = current
                    .map(|s| serde_json::from_str::<Json>(&s))
                    .transpose()?
                    .unwrap_or_else(|| serde_json::json!({}));
                if &current != expected {
                    return Err(crate::StoreError::Invalid(
                        "Settings changed concurrently; refresh history and try again".into(),
                    ));
                }
            }
            c.execute(
                "INSERT INTO setting (scope, project_key, project_root, layer, updated_by) VALUES (?, ?, ?, ?::JSON, ?)
                 ON CONFLICT (scope, project_key) DO UPDATE SET
                   layer = excluded.layer, project_root = excluded.project_root,
                   updated_at = now(), updated_by = excluded.updated_by",
                params![scope, key, root, text, by],
            )?;
            if let Some((name, old, new)) = change {
                c.execute(
                    "INSERT INTO setting_revision (scope, project_key, key, old_value, new_value, changed_by)
                     VALUES (?, ?, ?, ?::JSON, ?::JSON, ?)",
                    params![
                        scope,
                        key,
                        name,
                        old.map(serde_json::to_string).transpose()?,
                        new.map(serde_json::to_string).transpose()?,
                        by
                    ],
                )?;
            }
            Ok(())
        })
    }

    /// The newest changes of a layer, newest first.
    pub fn revisions(&self, layer: Layer, limit: usize) -> StoreResult<Vec<Revision>> {
        let (scope, key, _) = layer.parts();
        let Some(store) = self.existing() else { return Ok(Vec::new()) };
        store.read(|c| {
            let mut stmt = c.prepare(
                "SELECT rev, key, old_value::VARCHAR, new_value::VARCHAR, strftime(changed_at, '%Y-%m-%dT%H:%M:%S%z'), changed_by
                 FROM setting_revision WHERE scope = ? AND project_key = ? ORDER BY rev DESC LIMIT ?",
            )?;
            let rows = stmt.query_map(params![scope, key, limit as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get(4)?, r.get(5)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (rev, key, old, new, at, by) = row?;
                out.push(Revision {
                    rev,
                    key,
                    old_value: old.map(|t| serde_json::from_str(&t)).transpose()?,
                    new_value: new.map(|t| serde_json::from_str(&t)).transpose()?,
                    at,
                    by,
                });
            }
            Ok(out)
        })
    }

    pub fn credentials_migrated(&self, layer: Layer) -> StoreResult<bool> {
        let Some(store) = self.existing() else { return Ok(false) };
        let (scope, key, _) = layer.parts();
        Ok(crate::kv::KvRepo::new(store.clone()).get("settings-secrets-v1", &format!("{scope}/{key}"))?
            == Some(Json::Bool(true)))
    }

    /// Replaces legacy plaintext in the layer and its history together, only if
    /// the values inspected by the caller are still current. The receipt avoids
    /// scanning historical revisions on subsequent settings reads.
    pub fn migrate_credentials(
        &self,
        layer: Layer,
        expected: &Json,
        protected: &Json,
        revisions: &[(Revision, Revision)],
    ) -> StoreResult<()> {
        let (scope, key, _) = layer.parts();
        let store = self.created();
        if (store.is_read_only() || !store.is_persistent()) && expected == protected && revisions.is_empty() {
            // No credentials need rewriting; preserve read-only and session-only
            // configuration access without trying to add a persistent receipt.
            return Ok(());
        }
        let store = self.writable()?;
        if !store.is_persistent() {
            return Err(crate::StoreError::Invalid(
                "Credential migration requires a persistent settings database; original values retained".into(),
            ));
        }
        store.transaction(|c| {
            let current: String = c.query_row("SELECT layer::VARCHAR FROM setting WHERE scope = ? AND project_key = ?", params![scope, key], |row| row.get(0))?;
            if serde_json::from_str::<Json>(&current)? != *expected {
                return Err(crate::StoreError::Invalid("Settings changed during credential migration; retry the operation".into()));
            }
            for (before, after) in revisions {
                let (old, new): (Option<String>, Option<String>) = c.query_row(
                    "SELECT old_value::VARCHAR, new_value::VARCHAR FROM setting_revision WHERE scope = ? AND project_key = ? AND rev = ?",
                    params![scope, key, before.rev], |row| Ok((row.get(0)?, row.get(1)?)))?;
                if old.map(|s| serde_json::from_str::<Json>(&s)).transpose()? != before.old_value
                    || new.map(|s| serde_json::from_str::<Json>(&s)).transpose()? != before.new_value {
                    return Err(crate::StoreError::Invalid("Settings history changed during credential migration; retry the operation".into()));
                }
                c.execute("UPDATE setting_revision SET old_value = ?::JSON, new_value = ?::JSON WHERE scope = ? AND project_key = ? AND rev = ?",
                    params![after.old_value.as_ref().map(serde_json::to_string).transpose()?, after.new_value.as_ref().map(serde_json::to_string).transpose()?, scope, key, before.rev])?;
            }
            c.execute("UPDATE setting SET layer = ?::JSON WHERE scope = ? AND project_key = ?", params![serde_json::to_string(protected)?, scope, key])?;
            c.execute("INSERT INTO app_state (namespace, key, value) VALUES ('settings-secrets-v1', ?, 'true'::JSON)
                ON CONFLICT (namespace, key) DO UPDATE SET value = excluded.value, updated_at = now()", [format!("{scope}/{key}")])?;
            Ok(())
        })
    }

    /// A configuration document (`run`, `data-sources`, an agent, a language override).
    pub fn doc(&self, kind: &str, owner: &str) -> StoreResult<Option<Json>> {
        let Some(store) = self.existing() else { return Ok(None) };
        store.read(|c| {
            let text: Option<String> = c
                .query_row(
                    "SELECT doc::VARCHAR FROM config_doc WHERE kind = ? AND owner = ?",
                    params![kind, owner],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
        })
    }

    /// Stores `doc`, or removes it with `None`.
    pub fn put_doc(&self, kind: &str, owner: &str, owner_root: Option<&str>, doc: Option<&Json>) -> StoreResult<()> {
        let store = match doc {
            Some(_) => self.created(),
            None => match self.existing() {
                Some(store) => store,
                None => return Ok(()),
            },
        };
        store.with(|c| {
            match doc {
                Some(doc) => c.execute(
                    "INSERT INTO config_doc (kind, owner, owner_root, doc) VALUES (?, ?, ?, ?::JSON)
                     ON CONFLICT (kind, owner) DO UPDATE SET doc = excluded.doc,
                       owner_root = coalesce(excluded.owner_root, config_doc.owner_root), updated_at = now()",
                    params![kind, owner, owner_root, serde_json::to_string(doc)?],
                )?,
                None => c.execute("DELETE FROM config_doc WHERE kind = ? AND owner = ?", params![kind, owner])?,
            };
            Ok(())
        })
    }

    /// The stored document, importing `legacy` (a TOML file) the first time and moving it to
    /// `legacy/` ([`crate::legacy::retire`]). `None` when neither exists; a file that does not
    /// parse is an error and stays in place.
    pub fn doc_or_import(
        &self,
        kind: &str,
        owner: &str,
        owner_root: Option<&str>,
        legacy: &Path,
    ) -> StoreResult<Option<Json>> {
        if let Some(doc) = self.doc(kind, owner)? {
            return Ok(Some(doc));
        }
        let text = match std::fs::read_to_string(legacy) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let table: toml::Table = toml::from_str(&text)
            .map_err(|e| crate::StoreError::Invalid(format!("{}: {}", legacy.display(), e.message())))?;
        let doc = serde_json::to_value(table)?;
        self.put_doc(kind, owner, owner_root, Some(&doc))?;
        crate::legacy::retire(legacy);
        Ok(Some(doc))
    }

    /// Every document of `kind`, by owner (custom agents, language overrides).
    pub fn docs(&self, kind: &str) -> StoreResult<Vec<(String, Json)>> {
        let Some(store) = self.existing() else { return Ok(Vec::new()) };
        store.read(|c| {
            let mut stmt = c.prepare("SELECT owner, doc::VARCHAR FROM config_doc WHERE kind = ? ORDER BY owner")?;
            let rows = stmt.query_map([kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                let (owner, text) = row?;
                out.push((owner, serde_json::from_str(&text)?));
            }
            Ok(out)
        })
    }

    pub fn import_layer(&self, layer: Layer, tree: &Json, source: &Path, hash: &str) -> StoreResult<()> {
        let (scope, key, root) = layer.parts();
        let store = self.writable()?;
        if !store.is_persistent() {
            return Err(crate::StoreError::Invalid("Settings migration requires a persistent database. Check the application log and database permissions; the original file was retained.".into()));
        }
        store.transaction(|c| {
            let inserted = c.execute("INSERT INTO setting (scope, project_key, project_root, layer, updated_by)
                VALUES (?, ?, ?, ?::JSON, 'migration') ON CONFLICT DO NOTHING",
                params![scope, key, root, serde_json::to_string(tree)?])?;
            if inserted == 0 {
                return Err(crate::StoreError::Invalid("Settings changed during migration. Reopen the project to read the committed settings; the original file was retained.".into()));
            }
            let outcome = serde_json::json!({"hash": hash, "status": "imported"});
            c.execute("INSERT INTO app_state (namespace, key, value) VALUES ('migration', ?, ?::JSON)
                ON CONFLICT (namespace, key) DO UPDATE SET value = excluded.value, updated_at = now()",
                params![source.to_string_lossy(), serde_json::to_string(&outcome)?])?;
            Ok(())
        })
    }

    pub fn revision(&self, layer: Layer, rev: i64) -> StoreResult<Option<Revision>> {
        let (scope, key, _) = layer.parts();
        let Some(store) = self.existing() else { return Ok(None) };
        store.read(|c| {
            let row = c.query_row(
                "SELECT key, old_value::VARCHAR, new_value::VARCHAR, strftime(changed_at, '%Y-%m-%dT%H:%M:%S%z'), changed_by
                 FROM setting_revision WHERE scope = ? AND project_key = ? AND rev = ?",
                params![scope, key, rev],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)),
            ).optional()?;
            row.map(|(key, old, new, at, by)| Ok(Revision {
                rev, key, old_value: old.map(|s| serde_json::from_str(&s)).transpose()?,
                new_value: new.map(|s| serde_json::from_str(&s)).transpose()?, at, by,
            })).transpose()
        })
    }

    pub fn compatibility_snapshots(&self) -> StoreResult<bool> {
        let Some(store) = self.existing() else { return Ok(false) };
        Ok(crate::kv::KvRepo::new(store.clone())
            .get("settings", "compatibilitySnapshots")?
            .and_then(|value| value.as_bool())
            .unwrap_or(false))
    }

    pub fn set_compatibility_snapshots(&self, enabled: bool) -> StoreResult<()> {
        crate::kv::KvRepo::new(self.writable()?.clone()).put(
            "settings",
            "compatibilitySnapshots",
            Some(&Json::Bool(enabled)),
        )
    }

    pub fn migration_record(&self, source: &Path) -> StoreResult<Option<Json>> {
        let Some(store) = self.existing() else { return Ok(None) };
        crate::kv::KvRepo::new(store.clone()).get("migration", &source.to_string_lossy())
    }

    pub fn record_migration(&self, source: &Path, outcome: &Json) -> StoreResult<()> {
        crate::kv::KvRepo::new(self.created().clone()).put("migration", &source.to_string_lossy(), Some(outcome))
    }

    /// Clears a stale failure record after a subsequent read succeeds (e.g. after recovering from
    /// a transient DuckDB error). Preserves active `"imported"` receipts; removes a stale error
    /// `reason` on `"imported"` only once the legacy source file has already been retired.
    pub fn clear_migration_failure(&self, source: &Path) -> StoreResult<()> {
        let Some(store) = self.existing() else { return Ok(()) };
        if store.is_read_only() {
            return Ok(());
        }
        let key = source.to_string_lossy();
        let kv = crate::kv::KvRepo::new(store.clone());
        let Some(mut record) = kv.get("migration", &key)? else { return Ok(()) };
        match record.get("status").and_then(Json::as_str) {
            Some("failed") => kv.put("migration", &key, None),
            Some("imported") if !source.exists() && record.get("reason").is_some() => {
                if let Some(obj) = record.as_object_mut() {
                    obj.remove("reason");
                }
                kv.put("migration", &key, Some(&record))
            }
            _ => Ok(()),
        }
    }

    pub fn migration_report(&self) -> StoreResult<Json> {
        let Some(store) = self.existing() else { return Ok(serde_json::json!({"entries": []})) };
        let entries = store.read(|c| {
            let mut stmt =
                c.prepare("SELECT key, value::VARCHAR FROM app_state WHERE namespace = 'migration' ORDER BY key")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut entries = Vec::new();
            for row in rows {
                let (source, text) = row?;
                entries.push(serde_json::json!({"source": source, "outcome": serde_json::from_str::<Json>(&text)?}));
            }
            Ok(entries)
        })?;
        Ok(serde_json::json!({"database": store.info()?, "entries": entries}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repo() -> ConfigRepo {
        ConfigRepo::new(crate::memory_app())
    }

    #[test]
    fn layers_are_separate_and_changes_are_logged() {
        let r = repo();
        let p = Layer::Project { key: "k1", root: "/p" };
        assert_eq!(r.layer(Layer::Global).unwrap(), None);
        r.put_layer(
            Layer::Global,
            &json!({"editor": {"fontSize": 15}}),
            Some(("editor.fontSize", None, Some(&json!(15)))),
            "ui",
        )
        .unwrap();
        r.put_layer(p, &json!({"editor": {"tabSize": 2}}), None, "migration").unwrap();
        assert_eq!(r.layer(Layer::Global).unwrap(), Some(json!({"editor": {"fontSize": 15}})));
        assert_eq!(r.layer(p).unwrap(), Some(json!({"editor": {"tabSize": 2}})));
        r.put_layer(Layer::Global, &json!({}), Some(("editor.fontSize", Some(&json!(15)), None)), "ui").unwrap();
        let revs = r.revisions(Layer::Global, 10).unwrap();
        assert_eq!(revs.len(), 2);
        assert_eq!((revs[0].old_value.clone(), revs[0].new_value.clone()), (Some(json!(15)), None));
        assert!(r.revisions(p, 10).unwrap().is_empty());
    }

    #[test]
    fn documents_round_trip_and_delete() {
        let r = repo();
        r.put_doc("agent", "mine", None, Some(&json!({"command": "mine"}))).unwrap();
        r.put_doc("agent", "gemini", None, Some(&json!({"command": "gemini"}))).unwrap();
        assert_eq!(r.docs("agent").unwrap().iter().map(|d| d.0.as_str()).collect::<Vec<_>>(), ["gemini", "mine"]);
        r.put_doc("agent", "mine", None, None).unwrap();
        assert_eq!(r.doc("agent", "mine").unwrap(), None);
        assert_eq!(r.doc("agent", "gemini").unwrap(), Some(json!({"command": "gemini"})));
    }

    #[test]
    fn clear_migration_failure_removes_stale_failed_entry_and_preserves_active_import() {
        let dir = tempfile::tempdir().unwrap();
        let retired = dir.path().join("settings.toml");
        let existing = dir.path().join("still-here.toml");
        std::fs::write(&existing, "theme = 'dark'\n").unwrap();

        let r = repo();
        // Stale transient failure record should be removed.
        r.record_migration(&retired, &json!({"status": "failed", "reason": "Out of Memory"})).unwrap();
        r.clear_migration_failure(&retired).unwrap();
        assert_eq!(r.migration_record(&retired).unwrap(), None);

        // Imported record whose legacy file is already retired should drop stale error reason but keep status.
        r.record_migration(&retired, &json!({"status": "imported", "hash": "abc", "reason": "Out of Memory"})).unwrap();
        r.clear_migration_failure(&retired).unwrap();
        assert_eq!(r.migration_record(&retired).unwrap(), Some(json!({"status": "imported", "hash": "abc"})));

        // Imported record whose legacy file still exists keeps its retirement warning reason intact.
        r.record_migration(&existing, &json!({"status": "imported", "hash": "def", "reason": "could not retire"})).unwrap();
        r.clear_migration_failure(&existing).unwrap();
        assert_eq!(
            r.migration_record(&existing).unwrap(),
            Some(json!({"status": "imported", "hash": "def", "reason": "could not retire"}))
        );
    }
}
