//! Local History metadata in the app database. Content-addressed blobs remain on disk.
//! Legacy JSONL rows and their source/content-hash marker commit together, so an
//! interrupted import can be retried without duplicating an already committed log.

use crate::{Store, StoreResult};
use duckdb::{Connection, params};

pub const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    "
    CREATE SEQUENCE local_history_seq START 1;
    CREATE TABLE local_history_event (
      seq BIGINT PRIMARY KEY DEFAULT nextval('local_history_seq'),
      project_key VARCHAR NOT NULL,
      path VARCHAR NOT NULL,
      kind VARCHAR NOT NULL CHECK (kind IN ('snapshot', 'label')),
      recorded_at DOUBLE NOT NULL CHECK (isfinite(recorded_at)),
      blob_hash VARCHAR NOT NULL,
      size UBIGINT NOT NULL,
      label VARCHAR NOT NULL
    );
    CREATE INDEX local_history_project ON local_history_event (project_key, seq);
    CREATE TABLE local_history_import (
      project_key VARCHAR NOT NULL,
      source VARCHAR NOT NULL,
      hash VARCHAR NOT NULL,
      PRIMARY KEY (project_key, source, hash)
    );
    ",
)];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Snapshot,
    Label,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub path: String,
    pub kind: EventKind,
    pub at: f64,
    pub blob_hash: String,
    pub size: u64,
    pub label: String,
}

#[derive(Clone)]
pub struct LocalHistoryRepo {
    store: Store,
    project_key: String,
}

impl LocalHistoryRepo {
    pub fn new(store: Store, project_key: String) -> Self {
        Self { store, project_key }
    }

    pub fn is_persistent(&self) -> bool {
        self.store.is_persistent()
    }

    /// Entries in original insertion order, including equal timestamps and repeated blobs.
    pub fn list(&self) -> StoreResult<Vec<Event>> {
        self.store.read(|c| read(c, &self.project_key))
    }

    pub fn append(&self, event: &Event) -> StoreResult<()> {
        self.store.with(|c| insert(c, &self.project_key, event))
    }

    /// Read and replace under one transaction so another instance's appends are retained.
    /// The caller may remove unreferenced blobs only after this returns successfully.
    pub fn rewrite(&self, keep: impl FnOnce(Vec<Event>) -> Vec<Event> + Send) -> StoreResult<Vec<Event>> {
        self.store.transaction(|c| {
            let kept = keep(read(c, &self.project_key)?);
            c.execute("DELETE FROM local_history_event WHERE project_key = ?", [&self.project_key])?;
            for event in &kept {
                insert(c, &self.project_key, event)?;
            }
            Ok(kept)
        })
    }

    /// Returns true when imported, false when this exact source/hash was committed before.
    /// Both outcomes permit retiring the source only when `is_persistent()` is true.
    pub fn import(&self, source: &str, hash: &str, events: &[Event]) -> StoreResult<bool> {
        self.store.transaction(|c| {
            let imported: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM local_history_import WHERE project_key = ? AND source = ? AND hash = ?)",
                params![self.project_key, source, hash],
                |r| r.get(0),
            )?;
            if imported {
                return Ok(false);
            }
            for event in events {
                insert(c, &self.project_key, event)?;
            }
            c.execute(
                "INSERT INTO local_history_import (project_key, source, hash) VALUES (?, ?, ?)",
                params![self.project_key, source, hash],
            )?;
            Ok(true)
        })
    }
}

fn insert(c: &Connection, project_key: &str, event: &Event) -> StoreResult<()> {
    let kind = match event.kind {
        EventKind::Snapshot => "snapshot",
        EventKind::Label => "label",
    };
    c.execute(
        "INSERT INTO local_history_event (project_key, path, kind, recorded_at, blob_hash, size, label) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![project_key, event.path, kind, event.at, event.blob_hash, event.size, event.label],
    )?;
    Ok(())
}

fn read(c: &Connection, project_key: &str) -> StoreResult<Vec<Event>> {
    let mut statement = c.prepare(
        "SELECT path, kind, recorded_at, blob_hash, size, label FROM local_history_event WHERE project_key = ? ORDER BY seq",
    )?;
    let rows = statement.query_map([project_key], |r| {
        let kind: String = r.get(1)?;
        Ok(Event {
            path: r.get(0)?,
            kind: if kind == "label" { EventKind::Label } else { EventKind::Snapshot },
            at: r.get(2)?,
            blob_hash: r.get(3)?,
            size: r.get(4)?,
            label: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(label: &str) -> Event {
        Event {
            path: "/project/a".into(),
            kind: EventKind::Snapshot,
            at: 1234.5,
            blob_hash: "a".repeat(64),
            size: 4,
            label: label.into(),
        }
    }

    #[test]
    fn interrupted_import_rolls_back_rows_and_marker() {
        let repo = LocalHistoryRepo::new(Store::memory(MIGRATIONS, false).unwrap(), "p".into());
        let first = event("Saved");
        let mut invalid = event("Deleted");
        invalid.at = f64::NAN;
        assert!(repo.import("history/key/index.jsonl", "hash", &[first.clone(), invalid]).is_err());
        assert!(repo.list().unwrap().is_empty());
        let second = event("Deleted");
        assert!(repo.import("history/key/index.jsonl", "hash", &[first.clone(), second.clone()]).unwrap());
        assert!(!repo.import("history/key/index.jsonl", "hash", &[first.clone(), second.clone()]).unwrap());
        assert_eq!(repo.list().unwrap(), vec![first, second]);
    }

    #[test]
    fn rewrite_sees_other_instances_and_preserves_order_and_projects() {
        let store = Store::memory(MIGRATIONS, false).unwrap();
        let repo = LocalHistoryRepo::new(store.clone(), "p".into());
        let other = LocalHistoryRepo::new(store.clone(), "p".into());
        let separate = LocalHistoryRepo::new(store, "other".into());
        repo.append(&event("first")).unwrap();
        other.append(&event("second")).unwrap();
        separate.append(&event("separate")).unwrap();
        repo.rewrite(|rows| rows.into_iter().filter(|r| r.label != "first").collect()).unwrap();
        assert_eq!(other.list().unwrap(), vec![event("second")]);
        assert_eq!(separate.list().unwrap(), vec![event("separate")]);
        let result = repo.rewrite(|mut rows| {
            rows[0].at = f64::NAN;
            rows
        });
        assert!(result.is_err());
        assert_eq!(repo.list().unwrap(), vec![event("second")]);
    }
}
