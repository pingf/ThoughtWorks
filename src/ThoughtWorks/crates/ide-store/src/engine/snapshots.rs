//! File snapshots made after CHECKPOINT and before changing a persisted schema.
//! A failed migration never replaces the snapshot of the last usable schema.

use crate::{StoreError, StoreResult};
use duckdb::Connection;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

pub(super) fn schema(conn: &Connection) -> StoreResult<i64> {
    let exists: bool = conn.query_row(
        "SELECT count(*) > 0 FROM information_schema.tables \
         WHERE table_catalog = current_database() AND table_schema = 'main' AND table_name = 'schema_migration'",
        [], |row| row.get(0),
    )?;
    if !exists {
        return Ok(0);
    }
    Ok(conn.query_row("SELECT coalesce(max(version), 0) FROM schema_migration", [], |row| row.get(0))?)
}

fn backup_path(path: &Path, version: i64) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".bak-{version}"));
    PathBuf::from(name)
}

pub(super) fn snapshot(conn: &Connection, path: &Path, version: i64) -> StoreResult<()> {
    conn.execute_batch("CHECKPOINT")?;
    let backup = backup_path(path, version);
    if backup.exists() {
        return Ok(());
    }
    let mut temp = backup.as_os_str().to_os_string();
    temp.push(format!(".{}-{}.tmp", std::process::id(), uuid::Uuid::new_v4()));
    let temp = PathBuf::from(temp);
    let copied = (|| -> StoreResult<()> {
        let mut source = File::open(path)?;
        let mut target = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        target.set_permissions(source.metadata()?.permissions())?;
        std::io::copy(&mut source, &mut target)?;
        target.sync_all()?;
        std::fs::rename(&temp, &backup)?;
        Ok(())
    })();
    if copied.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    copied?;
    for (_, old) in backups(path)?.into_iter().skip(3) {
        std::fs::remove_file(old)?;
    }
    Ok(())
}

pub(crate) fn backups(path: &Path) -> StoreResult<Vec<(i64, PathBuf)>> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().ok_or_else(|| StoreError::Invalid("database file has no name".into()))?;
    let prefix = format!("{}.bak-", name.to_string_lossy());
    let mut backups = Vec::new();
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        if let Some(version) = name.to_str().and_then(|n| n.strip_prefix(&prefix)).and_then(|n| n.parse::<i64>().ok()) {
            backups.push((version, entry.path()));
        }
    }
    backups.sort_unstable_by_key(|backup| std::cmp::Reverse(backup.0));
    Ok(backups)
}

/// Only corruption diagnostics qualify. Lock contention, permission errors and newer
/// storage formats must never trigger file replacement.
pub(super) fn is_corruption(error: &duckdb::Error) -> bool {
    let duckdb::Error::DuckDBFailure(_, Some(message)) = error else { return false };
    message.contains("not a valid DuckDB database file")
        || message.starts_with("Corruption Error:")
        || message.starts_with("IO Error: Corrupt database")
        || message.starts_with("IO Error: Checksum mismatch")
}

pub(super) fn recover(singleton: &super::SingletonEngine, path: &Path, newest: i64) -> StoreResult<Option<PathBuf>> {
    for (_, backup) in backups(path)? {
        let probe_catalog = singleton.next_catalog("tw_probe");
        if singleton.attach_file(&backup, &probe_catalog, true).is_err() {
            continue;
        }
        let version = singleton.connect_to(&probe_catalog).and_then(|candidate| schema(&candidate));
        singleton.detach(&probe_catalog, false);
        if !matches!(version, Ok(version) if version <= newest) {
            continue;
        }
        let suffix = format!(".corrupt-{}", uuid::Uuid::new_v4());
        let append = |suffix: &str| {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            PathBuf::from(name)
        };
        let corrupt = append(&suffix);
        let staging = append(&format!("{suffix}.restore"));
        let mut source = File::open(&backup)?;
        let mut target = OpenOptions::new().write(true).create_new(true).open(&staging)?;
        target.set_permissions(source.metadata()?.permissions())?;
        if let Err(error) = std::io::copy(&mut source, &mut target).and_then(|_| target.sync_all()) {
            drop(target);
            let _ = std::fs::remove_file(&staging);
            return Err(error.into());
        }
        drop(target);
        let wal = append(".wal");
        let corrupt_wal = append(&format!("{suffix}.wal"));
        let has_wal = wal.exists();
        if has_wal {
            std::fs::rename(&wal, &corrupt_wal)?;
        }
        if let Err(error) = std::fs::rename(path, &corrupt) {
            if has_wal {
                let _ = std::fs::rename(&corrupt_wal, &wal);
            }
            let _ = std::fs::remove_file(&staging);
            return Err(error.into());
        }
        if let Err(error) = std::fs::rename(&staging, path) {
            let _ = std::fs::rename(&corrupt, path);
            if has_wal {
                let _ = std::fs::rename(&corrupt_wal, &wal);
            }
            return Err(error.into());
        }
        tracing::warn!(database = %path.display(), preserved = %corrupt.display(), restored = %backup.display(),
            "restored corrupt database from its last compatible snapshot");
        return Ok(Some(backup));
    }
    Ok(None)
}
