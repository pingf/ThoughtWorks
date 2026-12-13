//! Where the databases live and the files they replaced (plans/4.md §2, §3.1, §7.2).
//!
//! A former TOML file is imported once into its database, then moved to `legacy/` next to
//! it; the project database and that folder are git-ignored.

use crate::{Store, StoreResult};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Clone)]
enum AppBinding {
    Data(PathBuf),
    Session { app: Store, memory: Store },
}
static APP_DIRS: LazyLock<RwLock<HashMap<PathBuf, AppBinding>>> = LazyLock::new(RwLock::default);

/// Registers the host's config/data aliases before opening any application repository.
/// Older development builds kept the application database under the config directory.
/// Move that database, after checkpointing its WAL, before publishing the aliases.
pub fn register_app_dirs(config_dir: &Path, data_dir: &Path) -> StoreResult<()> {
    let result = register_dirs(config_dir, data_dir);
    if result.is_err() {
        // An infallible Host constructor may continue after reporting the error.
        // All of its repositories must still share one store per DB kind, never divergent files.
        let session = AppBinding::Session {
            app: crate::memory_app(),
            memory: crate::memory_shared(),
        };
        let mut dirs = APP_DIRS.write();
        for dir in [config_dir, data_dir] {
            dirs.insert(dir.to_path_buf(), session.clone());
            if let Ok(canonical) = dir.canonicalize() {
                dirs.insert(canonical, session.clone());
            }
        }
    }
    result
}

fn register_dirs(config_dir: &Path, data_dir: &Path) -> StoreResult<()> {
    std::fs::create_dir_all(config_dir)?;
    std::fs::create_dir_all(data_dir)?;
    let config = config_dir.canonicalize()?;
    let data = data_dir.canonicalize()?;
    crate::engine::set_default_temp_dir_if_unset(data.join("duckdb-tmp"));
    let mut dirs = APP_DIRS.write();
    if matches!(dirs.get(&config), Some(AppBinding::Data(existing)) if existing == &data) {
        return Ok(());
    }
    let old = config.join(crate::APP_DB);
    let target = data.join(crate::APP_DB);
    if config != data && old.exists() {
        if target.exists() {
            return Err(crate::StoreError::Invalid(format!(
                "both {} and {} contain application databases; neither was overwritten",
                old.display(),
                target.display()
            )));
        }
        {
            let store = crate::open_app(&old)?;
            store.with(|conn| Ok(conn.execute_batch("CHECKPOINT")?))?;
        }
        std::fs::rename(&old, &target)?;
        for (_, backup) in super::engine::snapshots::backups(&old)? {
            let name = backup.file_name().expect("backup file name");
            std::fs::rename(&backup, data.join(name))?;
        }
    }
    dirs.insert(config_dir.to_path_buf(), AppBinding::Data(data.clone()));
    dirs.insert(data_dir.to_path_buf(), AppBinding::Data(data.clone()));
    dirs.insert(config, AppBinding::Data(data.clone()));
    dirs.insert(data.clone(), AppBinding::Data(data));
    Ok(())
}

/// The host's application database in its data directory. Direct repository users
/// without a registered host retain the directory they supplied (isolated tests).
pub fn app_store(dir: &Path) -> Store {
    match APP_DIRS.read().get(dir).cloned() {
        Some(AppBinding::Session { app, .. }) => app,
        Some(AppBinding::Data(data)) => open_or_memory(&data.join(crate::APP_DB)),
        None => open_or_memory(&dir.join(crate::APP_DB)),
    }
}

/// The dedicated tiered shared memory DuckDB (`<data>/memory.duckdb`), automatically migrating
/// any legacy `agent_memory` rows from `thoughtworks.duckdb` on first open.
pub fn memory_store(dir: &Path) -> Store {
    let data_dir = match APP_DIRS.read().get(dir).cloned() {
        Some(AppBinding::Session { memory, .. }) => return memory,
        Some(AppBinding::Data(data)) => data,
        None => dir.to_path_buf(),
    };
    let mem_path = data_dir.join(crate::MEMORY_DB);
    let store = match crate::open_memory(&data_dir) {
        Ok(store) => store,
        Err(e) => {
            tracing::warn!("cannot open {}: {e}; shared memory lasts for this session only", mem_path.display());
            Store::memory_for(&mem_path, crate::MEMORY_MIGRATIONS).expect("in-memory shared memory database")
        }
    };
    // One-time idempotent migration from legacy `thoughtworks.duckdb` when present.
    let app_path = data_dir.join(crate::APP_DB);
    let repo = crate::memory::MemoryRepo::new(store.clone());
    if app_path.exists() {
        let app = app_store(&data_dir);
        if let Err(e) = repo.migrate_from_app_store(&app) {
            tracing::warn!("migrating legacy shared memories into memory.duckdb: {e}");
        }
    }
    if let Err(e) = repo.migrate_strip_l1_qa_prefixes() {
        tracing::warn!("stripping redundant L1 qa_ key prefixes in memory.duckdb: {e}");
    }
    store
}

/// `<root>/.thoughtworks/project.duckdb` (git-ignored), or the in-memory fallback.
pub fn project_store(root: &Path) -> Store {
    if let Err(e) = ignore_private(root) {
        tracing::warn!("cannot git-ignore the project database in {}: {e}", root.display());
    }
    open_or_memory(&ide_core::project_dir::path(root, crate::PROJECT_DB))
}

fn open_or_memory(path: &Path) -> Store {
    match crate::open_app(path) {
        Ok(store) => store,
        Err(e) => {
            tracing::warn!("cannot open {}: {e}; changes last for this session only", path.display());
            Store::memory_for(path, crate::APP_MIGRATIONS).expect("in-memory application database")
        }
    }
}

/// The stable key of a project root (FNV-1a): its rows in the databases, its cache folder.
pub fn project_key(root: &Path) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in root.to_string_lossy().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Moves an imported config file to `legacy/` next to it (`.thoughtworks/legacy/run.toml`,
/// `<config>/legacy/settings.toml`), so it is kept but no longer read. A file of the same
/// name already there gets a numbered suffix.
pub fn retire(file: &Path) {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else { return };
    let legacy = dir.join("legacy");
    if let Err(e) = std::fs::create_dir_all(&legacy) {
        tracing::warn!("cannot create {}: {e}", legacy.display());
        return;
    }
    let mut target = legacy.join(name);
    for n in 2.. {
        if !target.exists() {
            break;
        }
        target = legacy.join(format!("{}.{n}", name.to_string_lossy()));
    }
    match std::fs::rename(file, &target) {
        Ok(()) => tracing::info!("imported {} into DuckDB; kept it as {}", file.display(), target.display()),
        Err(e) => tracing::warn!("imported {} but cannot move it aside: {e}", file.display()),
    }
}

/// Where [`retire`] first puts `file`.
pub fn retired_path(file: &Path) -> PathBuf {
    file.parent().map(|d| d.join("legacy")).unwrap_or_default().join(file.file_name().unwrap_or_default())
}

/// Lists the project database (and its WAL) and `legacy/` in `<root>/.thoughtworks/.gitignore`.
pub fn ignore_private(root: &Path) -> std::io::Result<()> {
    let file = ide_core::project_dir::path(root, ".gitignore");
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    let mut text = current.clone();
    let db = crate::PROJECT_DB;
    for line in [format!("/{db}"), format!("/{db}.wal"), "/legacy/".to_owned()] {
        if !current.lines().any(|l| l.trim() == line) {
            if text.is_empty() {
                text.push_str("# Per-user IDE state\n");
            } else if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&line);
            text.push('\n');
        }
    }
    if text != current {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relocates_existing_config_database_and_shares_both_directory_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        {
            let repo = crate::kv::KvRepo::new(app_store(&config));
            repo.put("test", "retained", Some(&serde_json::json!({"value": 42}))).unwrap();
        }
        register_app_dirs(&config, &data).unwrap();
        assert!(!config.join(crate::APP_DB).exists());
        let first = crate::kv::KvRepo::new(app_store(&config));
        let second = crate::kv::KvRepo::new(app_store(&data));
        assert_eq!(second.get("test", "retained").unwrap(), Some(serde_json::json!({"value": 42})));
        first.put("test", "next", Some(&serde_json::json!(7))).unwrap();
        assert_eq!(second.get("test", "next").unwrap(), Some(serde_json::json!(7)));
    }

    #[test]
    fn never_overwrites_two_existing_application_databases() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        for dir in [&config, &data] {
            let repo = crate::kv::KvRepo::new(app_store(dir));
            repo.put("test", "owner", Some(&serde_json::json!(dir.to_string_lossy()))).unwrap();
        }
        assert!(register_app_dirs(&config, &data).is_err());
        for dir in [&config, &data] {
            let repo = crate::kv::KvRepo::new(crate::open_app(&dir.join(crate::APP_DB)).unwrap());
            assert_eq!(repo.get("test", "owner").unwrap(), Some(serde_json::json!(dir.to_string_lossy())));
        }
        let first = crate::kv::KvRepo::new(app_store(&config));
        let second = crate::kv::KvRepo::new(app_store(&data));
        assert!(!first.is_persistent());
        first.put("session", "value", Some(&serde_json::json!(42))).unwrap();
        assert_eq!(second.get("session", "value").unwrap(), Some(serde_json::json!(42)));
    }

    #[test]
    fn memory_store_stays_independent_from_app_store() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();

        let app = app_store(data);
        let mem = memory_store(data);
        assert_ne!(mem.info().unwrap().path, app.info().unwrap().path);
        assert!(data.join(crate::APP_DB).is_file());
        assert!(data.join(crate::MEMORY_DB).is_file());

        crate::memory::MemoryRepo::new(mem.clone())
            .upsert(
                &crate::memory::AgentMemoryRow::with_defaults(
                    "proj1".into(),
                    "Demo".into(),
                    "/demo".into(),
                    "k1".into(),
                    "independent memory".into(),
                    vec![],
                    "manual".into(),
                    "user".into(),
                    1000,
                ),
                None,
            )
            .unwrap();

        // Resetting `memory.duckdb` clears shared memory independently of `thoughtworks.duckdb`.
        mem.reset_to_new().unwrap();
        assert!(crate::memory::MemoryRepo::new(memory_store(data)).list(None, true).unwrap().is_empty());
    }
}
