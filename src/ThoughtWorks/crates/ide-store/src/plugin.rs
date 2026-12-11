//! Plugin values share the app writer. Quota checks and replacements are one
//! transaction, including imports of the former per-key files.
use crate::{Store, StoreError, StoreResult};
use duckdb::{Connection, OptionalExt, params};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const MAX_STORAGE: usize = 64 << 20;
pub const MAX_KEY: usize = 256;
static IMPORT_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
pub const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    r#"
CREATE TABLE plugin_kv(plugin_id VARCHAR NOT NULL,key VARCHAR NOT NULL,value BLOB NOT NULL,size UBIGINT NOT NULL,PRIMARY KEY(plugin_id,key));
CREATE TABLE plugin_import(source VARCHAR PRIMARY KEY,hash VARCHAR NOT NULL);
"#,
)];

#[derive(Clone)]
pub struct PluginRepo {
    store: Store,
}
impl PluginRepo {
    pub fn new(store: Store) -> Self {
        Self { store }
    }
    pub fn get(&self, plugin: &str, key: &str) -> StoreResult<Option<Vec<u8>>> {
        self.store.read(|c| {
            Ok(c.query_row("SELECT value FROM plugin_kv WHERE plugin_id=? AND key=?", params![plugin, key], |r| {
                r.get(0)
            })
            .optional()?)
        })
    }
    pub fn keys(&self, plugin: &str, prefix: &str) -> StoreResult<Vec<String>> {
        self.store.read(|c| {
            let mut s = c.prepare("SELECT key FROM plugin_kv WHERE plugin_id=? AND starts_with(key,?) ORDER BY key")?;
            Ok(s.query_map(params![plugin, prefix], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
    }
    pub fn set(&self, plugin: &str, key: &str, value: Option<&[u8]>) -> StoreResult<()> {
        validate_key(key)?;
        self.store.transaction(move |c| match value {
            Some(value) => put(c, plugin, key, value),
            None => {
                c.execute("DELETE FROM plugin_kv WHERE plugin_id=? AND key=?", params![plugin, key])?;
                Ok(())
            }
        })
    }
    /// Removes all stored key-value entries belonging to `plugin` (on uninstall).
    pub fn clear(&self, plugin: &str) -> StoreResult<()> {
        self.store.transaction(move |c| {
            c.execute("DELETE FROM plugin_kv WHERE plugin_id=?", params![plugin])?;
            Ok(())
        })
    }
    /// Import every source as a unit. Existing database values win; source receipts
    /// prevent a leftover legacy file resurrecting keys deleted after a crash.
    pub fn import(&self, plugin: &str, dir: &Path) -> StoreResult<()> {
        let _guard = IMPORT_LOCK.lock();
        type LegacySource = (PathBuf, Vec<u8>, Vec<(String, Vec<u8>)>);
        let mut sources: Vec<LegacySource> = Vec::new();
        let old = dir.parent().unwrap_or(dir).join("storage.json");
        let metadata = match std::fs::symlink_metadata(dir) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(meta) = metadata {
            if meta.file_type().is_symlink() {
                return Err(StoreError::Invalid("plugin storage directory is a symlink".into()));
            }
            for file in std::fs::read_dir(dir)? {
                let file = file?;
                let path = file.path();
                if file.file_type()?.is_dir() || path.extension().is_some() {
                    continue;
                }
                if let Some(bytes) = read_source(&path)? {
                    let (key, value) = decode(&bytes)?;
                    let expected = blake3::hash(key.as_bytes()).to_hex().to_string();
                    if file.file_name().to_string_lossy() != expected {
                        return Err(StoreError::Invalid("plugin storage key hash mismatch".into()));
                    }
                    let entry = (key.to_owned(), value.to_vec());
                    sources.push((path, bytes, vec![entry]));
                }
            }
        }
        if let Some(bytes) = read_source(&old)? {
            let map: BTreeMap<String, String> = serde_json::from_slice(&bytes)?;
            sources.push((old, bytes, map.into_iter().map(|(k, v)| (k, v.into_bytes())).collect()));
        }
        if sources.is_empty() {
            return Ok(());
        }
        let paths: Vec<_> = sources.iter().map(|(p, _, _)| p.clone()).collect();
        self.store.transaction(move |c| {
            for (path, bytes, entries) in sources {
                let source = path.to_string_lossy();
                let hash = blake3::hash(&bytes).to_hex().to_string();
                let previous = c
                    .query_row("SELECT hash FROM plugin_import WHERE source=?", [source.as_ref()], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?;
                if previous.as_deref() == Some(hash.as_str()) {
                    continue;
                }
                for (key, value) in entries {
                    validate_key(&key)?;
                    let exists: i64 = c.query_row(
                        "SELECT count(*) FROM plugin_kv WHERE plugin_id=? AND key=?",
                        params![plugin, key],
                        |r| r.get(0),
                    )?;
                    if exists == 0 {
                        put(c, plugin, &key, &value)?;
                    }
                }
                c.execute(
                    "INSERT INTO plugin_import VALUES (?,?) ON CONFLICT(source) DO UPDATE SET hash=excluded.hash",
                    params![source.as_ref(), hash],
                )?;
            }
            Ok(())
        })?;
        if self.store.is_persistent() {
            for path in paths {
                crate::legacy::retire(&path);
            }
        }
        Ok(())
    }
}
fn validate_key(key: &str) -> StoreResult<()> {
    if key.is_empty() || key.len() > MAX_KEY {
        Err(StoreError::Invalid(format!("keys are 1–{MAX_KEY} bytes")))
    } else {
        Ok(())
    }
}
fn put(c: &Connection, plugin: &str, key: &str, value: &[u8]) -> StoreResult<()> {
    let others: u64 = c.query_row(
        "SELECT coalesce(sum(size),0)::UBIGINT FROM plugin_kv WHERE plugin_id=? AND key<>?",
        params![plugin, key],
        |r| r.get(0),
    )?;
    let size = (key.len() as u64)
        .checked_add(value.len() as u64)
        .ok_or_else(|| StoreError::Invalid("storage size overflow".into()))?;
    if others.saturating_add(size) > MAX_STORAGE as u64 {
        return Err(StoreError::Invalid("storage is limited to 64 MiB (UTF-8 keys and values)".into()));
    }
    c.execute("INSERT INTO plugin_kv VALUES (?,?,?,?) ON CONFLICT(plugin_id,key) DO UPDATE SET value=excluded.value,size=excluded.size",params![plugin,key,value,size])?;
    Ok(())
}
fn read_source(path: &Path) -> StoreResult<Option<Vec<u8>>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(Some(std::fs::read(path)?)),
        Ok(_) => Err(StoreError::Invalid(format!("invalid plugin storage source {}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn decode(bytes: &[u8]) -> StoreResult<(&str, &[u8])> {
    let invalid = || StoreError::Invalid("corrupt plugin storage entry".into());
    let length = u16::from_le_bytes(bytes.get(..2).ok_or_else(invalid)?.try_into().map_err(|_| invalid())?) as usize;
    let key = std::str::from_utf8(bytes.get(2..2 + length).ok_or_else(invalid)?).map_err(|_| invalid())?;
    let value = bytes.get(2 + length..).ok_or_else(invalid)?;
    std::str::from_utf8(value).map_err(|_| invalid())?;
    Ok((key, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_receipt_survives_interruption_before_retirement() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("storage");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join(blake3::hash(b"key").to_hex().to_string());
        std::fs::write(&file, b"\x03\x00keyvalue").unwrap();
        let repo = PluginRepo::new(Store::memory(MIGRATIONS, false).unwrap());
        repo.import("p", &dir).unwrap();
        assert_eq!(repo.get("p", "key").unwrap(), Some(b"value".to_vec()));
        assert!(file.exists());
        repo.set("p", "key", None).unwrap();
        repo.import("p", &dir).unwrap();
        assert_eq!(repo.get("p", "key").unwrap(), None);
    }
    #[test]
    fn quota_failure_rolls_back_import_and_receipts() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("storage");
        std::fs::create_dir(&dir).unwrap();
        let source = tmp.path().join("storage.json");
        std::fs::write(&source, br#"{"a":"1","b":"2"}"#).unwrap();
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let repo = PluginRepo::new(store.clone());
        repo.set("p", "full", Some(&vec![0; MAX_STORAGE - 4])).unwrap();
        assert!(repo.import("p", &dir).is_err());
        assert!(source.exists());
        assert_eq!(repo.keys("p", "").unwrap(), ["full"]);
        repo.set("p", "full", None).unwrap();
        repo.import("p", &dir).unwrap();
        assert_eq!(repo.keys("p", "").unwrap(), ["a", "b"]);
    }
    #[test]
    fn concurrent_writers_share_quota_transaction() {
        let repo = PluginRepo::new(Store::memory(MIGRATIONS, false).unwrap());
        let a = repo.clone();
        let b = repo.clone();
        let a = std::thread::spawn(move || a.set("p", "a", Some(&vec![1; MAX_STORAGE / 2])));
        let b = std::thread::spawn(move || b.set("p", "b", Some(&vec![2; MAX_STORAGE / 2])));
        let results = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(repo.keys("p", "").unwrap().len(), 1);
    }
}
