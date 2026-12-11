//! Query history stored transactionally in the app database, newest first per
//! project and data source. The former JSON file is imported once.

use ide_core::IdeResult;
use ide_store::histories::QueryHistory;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};

/// Statements kept per data source.
pub const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
#[serde(rename = "DbHistoryEntry")]
pub struct HistoryEntry {
    pub text: String,
    /// Milliseconds since the Unix epoch.
    pub time: f64,
}

pub struct HistoryStore {
    repo: QueryHistory,
    project: String,
}

impl HistoryStore {
    pub fn new(path: PathBuf, root: &Path) -> Self {
        let repo = QueryHistory::new(ide_store::app_store(path.parent().unwrap_or(Path::new("."))));
        if let Err(e) = repo.import(&path) {
            tracing::warn!("query history migration: {e}");
        }
        Self { repo, project: ide_store::project_key(root) }
    }

    pub fn list(&self, source: &str) -> Vec<HistoryEntry> {
        match self.repo.list(&self.project, source) {
            Ok(rows) => rows.into_iter().map(|e| HistoryEntry { text: e.text, time: e.time }).collect(),
            Err(e) => {
                tracing::warn!("query history: {e}");
                Vec::new()
            }
        }
    }

    /// Records `text`; running a statement again moves it to the top.
    pub fn add(&self, source: &str, text: &str, time: f64) -> IdeResult<()> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        self.repo.add(&self.project, source, text, time, MAX_ENTRIES).map_err(Into::into)
    }

    /// Removes the entries with these texts (all of them for `None`).
    pub fn remove(&self, source: &str, texts: Option<&[String]>) -> IdeResult<()> {
        self.repo.remove(&self.project, source, texts).map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_newest_first_without_duplicates_per_project_and_source() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("h.json");
        let a = HistoryStore::new(file.clone(), Path::new("/p/a"));
        let b = HistoryStore::new(file, Path::new("/p/b"));
        a.add("s1", "select 1", 1.0).unwrap();
        a.add("s1", " select 2 ", 2.0).unwrap();
        a.add("s1", "select 1", 3.0).unwrap();
        a.add("s2", "select 3", 4.0).unwrap();
        b.add("s1", "select 4", 5.0).unwrap();
        let texts = |v: Vec<HistoryEntry>| v.into_iter().map(|e| e.text).collect::<Vec<_>>();
        assert_eq!(texts(a.list("s1")), ["select 1", "select 2"]);
        assert_eq!(texts(a.list("s2")), ["select 3"]);
        assert_eq!(texts(b.list("s1")), ["select 4"]);
        a.remove("s1", Some(&["select 2".to_owned()])).unwrap();
        assert_eq!(texts(a.list("s1")), ["select 1"]);
        a.remove("s1", None).unwrap();
        assert!(a.list("s1").is_empty());
        assert_eq!(texts(b.list("s1")), ["select 4"]);
    }

    #[test]
    fn caps_entries() {
        let dir = tempfile::tempdir().unwrap();
        let h = HistoryStore::new(dir.path().join("h.json"), Path::new("/p"));
        for i in 0..MAX_ENTRIES + 5 {
            h.add("s", &format!("select {i}"), i as f64).unwrap();
        }
        let list = h.list("s");
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list[0].text, format!("select {}", MAX_ENTRIES + 4));
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    #[test]
    fn legacy_projects_keep_source_order_and_timestamps_after_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("db-history.json");
        let bytes = br#"{"/a":{"s":[{"text":"new","time":8.5},{"text":"old","time":3.0}]},"/b":{"s":[{"text":"other","time":2.0}]}}"#;
        std::fs::write(&path, bytes).unwrap();
        {
            let a = HistoryStore::new(path.clone(), Path::new("/a"));
            assert_eq!(
                a.list("s"),
                vec![HistoryEntry { text: "new".into(), time: 8.5 }, HistoryEntry { text: "old".into(), time: 3.0 }]
            );
            assert!(!path.exists());
            a.remove("s", Some(&["new".into()])).unwrap();
        }
        // COMMIT completed but the original filename survived an interruption.
        std::fs::write(&path, bytes).unwrap();
        let a = HistoryStore::new(path.clone(), Path::new("/a"));
        assert_eq!(a.list("s")[0].text, "old");
        let b = HistoryStore::new(path, Path::new("/b"));
        assert_eq!(b.list("s")[0].text, "other");
    }
}
