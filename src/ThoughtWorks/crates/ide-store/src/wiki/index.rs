//! Rebuildable Wiki data lives in wiki-index.duckdb, never in the authoritative Wiki.
//! FTS is built on a separate in-memory connection, so rebuilding never holds the search
//! connection. Persisted vectors use core cosine; the optional HNSW table is TEMP only.
use super::search::{self, SearchHit};
use crate::{Store, StoreError, StoreResult};
use duckdb::{OptionalExt, params};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Weak, mpsc},
    time::Duration,
};

pub const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        "
CREATE TABLE wiki_chunk (id BIGINT PRIMARY KEY, page_id VARCHAR, space_id VARCHAR, ord INTEGER,
 heading VARCHAR, text VARCHAR, tokens VARCHAR, start_line INTEGER, end_line INTEGER, page_rev INTEGER);
CREATE SEQUENCE wiki_chunk_id START 1;
CREATE INDEX wiki_chunk_page ON wiki_chunk(page_id);
CREATE TABLE wiki_chunk_vec(chunk_id BIGINT PRIMARY KEY, model VARCHAR, dim INTEGER, vec FLOAT[]);
CREATE TABLE wiki_chunk_pending(chunk_id BIGINT PRIMARY KEY);
CREATE TABLE wiki_index_state(key VARCHAR PRIMARY KEY, value VARCHAR);
CREATE TABLE wiki_page(id VARCHAR PRIMARY KEY, space_id VARCHAR, title VARCHAR, kind VARCHAR,
 rev INTEGER, updated_at TIMESTAMPTZ, inbound BIGINT);
CREATE TABLE wiki_alias(space_id VARCHAR, alias VARCHAR, page_id VARCHAR);
",
    ),
    (
        2,
        "ALTER TABLE wiki_chunk_vec ADD COLUMN norm FLOAT;
     UPDATE wiki_chunk_vec SET norm = sqrt(list_inner_product(vec, vec));",
    ),
];

#[derive(Clone)]
pub struct WikiIndex {
    inner: Arc<Inner>,
}
struct Inner {
    store: Store,
    fts: Mutex<Option<Store>>,
    wake: mpsc::Sender<()>,
    sync: Mutex<()>,
}

impl WikiIndex {
    pub fn for_wiki(wiki: &Store) -> Self {
        Self::open(wiki, None, true)
    }

    pub fn in_directory(wiki: &Store, dir: &Path) -> Self {
        Self::open(wiki, Some(dir), true)
    }

    /// Explicit maintenance/benchmark mode: the caller schedules sync and refresh.
    pub fn without_background(wiki: &Store, dir: &Path) -> Self {
        Self::open(wiki, Some(dir), false)
    }

    fn open(wiki: &Store, dir: Option<&Path>, spawn_worker: bool) -> Self {
        let store = wiki.info().ok().filter(|i| i.path != ":memory:").and_then(|info| {
            let path = dir.unwrap_or(Path::new(&info.path).parent()?).join("wiki-index.duckdb");
            match Store::open(&path, MIGRATIONS, true) {
                Ok(store) => Some(store),
                Err(error) => {
                    tracing::warn!(%error, "Wiki index unavailable; preserving it for diagnosis and rebuilding in memory");
                    None
                }
            }
        }).unwrap_or_else(|| Store::memory(MIGRATIONS, true).expect("in-memory Wiki index"));
        if let Err(error) = store.with(|c| {
            c.execute("DELETE FROM wiki_index_state WHERE key='hnsw'", [])?;
            Ok(())
        }) {
            tracing::warn!(%error, "cannot reset transient Wiki HNSW state");
        }
        let (wake, rx) = mpsc::channel();
        let inner = Arc::new(Inner { store, fts: Mutex::new(None), wake, sync: Mutex::new(()) });
        if spawn_worker {
            let weak = Arc::downgrade(&inner);
            let authority = wiki.clone();
            std::thread::Builder::new()
                .name("wiki-index".into())
                .spawn(move || background(weak, authority, rx))
                .expect("Wiki index worker");
        }
        let index = Self { inner };
        index.sync_best_effort(wiki);
        index
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn sync_page_best_effort(&self, wiki: &Store, id: &str) {
        if let Err(error) = self.sync_page(wiki, id) {
            tracing::warn!(%error, "Wiki search index stale; retry queued");
        }
        let _ = self.inner.wake.send(());
    }

    fn sync_page(&self, wiki: &Store, id: &str) -> StoreResult<()> {
        let _guard = self.inner.sync.lock();
        // One authoritative snapshot supplies both metadata and content; aliases include
        // retained rename aliases, which are not necessarily in frontmatter.
        type Page = (String, String, String, i32, i64, i64, String, String, String);
        let page: Option<Page> = wiki.read(|c| {
            Ok(c.query_row(
                "SELECT p.space_id, p.title, p.kind, p.rev, epoch_ms(p.updated_at),
                        (SELECT count(*) FROM wiki_link WHERE dst=p.id AND src<>p.id),
                        p.body, p.frontmatter::VARCHAR,
                        coalesce((SELECT to_json(list(alias))::VARCHAR FROM wiki_alias WHERE page_id=p.id), '[]')
                 FROM wiki_page p WHERE p.id=?",
                [id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                },
            )
            .optional()?)
        })?;
        self.inner.store.transaction(|c| {
            c.execute("DELETE FROM wiki_alias WHERE page_id=?", [id])?;
            if let Some((space, title, kind, rev, updated, inbound, body, frontmatter, aliases)) = page {
                c.execute(
                    "INSERT OR REPLACE INTO wiki_page VALUES (?, ?, ?, ?, ?, make_timestamp_ms(?), ?)",
                    params![id, space, title, kind, rev, updated, inbound],
                )?;
                if aliases != "[]" {
                    c.execute("INSERT INTO wiki_alias SELECT ?, unnest(?::VARCHAR[]), ?", params![space, aliases, id])?;
                }
                let frontmatter: serde_json::Value = serde_json::from_str(&frontmatter)?;
                let tags = frontmatter
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect::<Vec<_>>();
                search::index_page(c, &space, id, rev, &title, &tags, &body)?;
            } else {
                search::unindex_page(c, id)?;
                c.execute("DELETE FROM wiki_page WHERE id=?", [id])?;
            }
            Ok(())
        })
    }

    /// Failures after authority commit must never turn a successful save into an error.
    pub fn sync_best_effort(&self, wiki: &Store) {
        if let Err(error) = self.sync(wiki) {
            tracing::warn!(%error, "Wiki search index is stale; background rebuild queued");
        }
        let _ = self.inner.wake.send(());
    }

    pub fn sync(&self, wiki: &Store) -> StoreResult<()> {
        let _guard = self.inner.sync.lock();
        let existing = self.inner.store.with(|c| {
            let mut stmt = c.prepare("SELECT id, rev, inbound FROM wiki_page")?;
            Ok(stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i32>(1)?, r.get::<_, i64>(2)?))))?
                .collect::<Result<HashMap<_, _>, _>>()?)
        })?;
        // Read metadata once; bodies are copied only for changed revisions.
        let (metadata, pages, aliases) = wiki.read(|c| {
            let mut stmt = c.prepare(
                "SELECT p.id, p.space_id, p.title, p.kind, p.rev, epoch_ms(p.updated_at),
              (SELECT count(*) FROM wiki_link l WHERE l.dst=p.id AND l.src<>p.id) FROM wiki_page p",
            )?;
            let metadata = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i32>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut pages = Vec::new();
            for (id, _, _, _, rev, _, _) in &metadata {
                if existing.get(id).map(|p| p.0) != Some(*rev) {
                    let (body, fm): (String, String) =
                        c.query_row("SELECT body, frontmatter::VARCHAR FROM wiki_page WHERE id=?", [id], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })?;
                    let tags = serde_json::from_str::<serde_json::Value>(&fm)?
                        .get("tags")
                        .and_then(|v| v.as_array())
                        .map(|tags| tags.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect::<Vec<_>>())
                        .unwrap_or_default();
                    pages.push((id.clone(), body, tags));
                }
            }
            let mut stmt = c.prepare("SELECT space_id, alias, page_id FROM wiki_alias")?;
            let aliases = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok((metadata, pages, aliases))
        })?;
        let by_id: HashMap<_, _> = metadata.iter().map(|p| (p.0.as_str(), p)).collect();
        let changed: std::collections::HashSet<_> = pages.iter().map(|p| p.0.as_str()).collect();
        self.inner.store.transaction(|c| {
            for id in existing.keys().filter(|id| !by_id.contains_key(id.as_str())) {
                search::unindex_page(c, id)?;
                c.execute("DELETE FROM wiki_page WHERE id=?", [id])?;
                c.execute("DELETE FROM wiki_alias WHERE page_id=?", [id])?;
            }
            for (id, space, title, kind, rev, updated, inbound) in &metadata {
                if existing.get(id) == Some(&(*rev, *inbound)) {
                    continue;
                }
                c.execute(
                    "INSERT OR REPLACE INTO wiki_page VALUES (?, ?, ?, ?, ?, make_timestamp_ms(?), ?)",
                    params![id, space, title, kind, rev, updated, inbound],
                )?;
            }
            for id in &changed {
                c.execute("DELETE FROM wiki_alias WHERE page_id=?", [*id])?;
            }
            for (space, alias, page) in aliases.iter().filter(|p| changed.contains(p.2.as_str())) {
                c.execute("INSERT INTO wiki_alias VALUES (?, ?, ?)", params![space, alias, page])?;
            }
            for (id, body, tags) in &pages {
                let (_, space, title, _, rev, _, _) = by_id[id.as_str()];
                search::index_page(c, space, id, *rev, title, tags, body)?;
            }
            Ok(())
        })
    }

    pub fn search(
        &self,
        space: &str,
        query: &str,
        vector: Option<&[f32]>,
        limit: usize,
    ) -> StoreResult<Vec<SearchHit>> {
        self.inner.store.with(|c| {
            // Refresh publishes its snapshot under this same writer lock. Select it
            // here so search cannot pair an older snapshot with newer fresh state.
            let fts = self.inner.fts.lock().clone();
            search::search(c, fts.as_ref(), space, query, vector, limit)
        })
    }

    pub fn refresh(&self) -> StoreResult<bool> {
        if !self.inner.store.extensions().fts {
            self.inner.store.with(|c| {
                c.execute("DELETE FROM wiki_chunk_pending", [])?;
                Ok(())
            })?;
            return Ok(false);
        }
        let has_snapshot = self.inner.fts.lock().is_some();
        if has_snapshot
            && self
                .inner
                .store
                .with(|c| {
                    Ok(c.query_row("SELECT value FROM wiki_index_state WHERE key='fts'", [], |r| r.get::<_, String>(0))
                        .optional()?)
                })?
                .as_deref()
                == Some("fresh")
        {
            return Ok(false);
        }
        let snapshot = Store::memory(MIGRATIONS, true)?;
        let (generation, chunks) = self.inner.store.with(|c| {
            let generation: Option<String> = c
                .query_row("SELECT value FROM wiki_index_state WHERE key='generation'", [], |r| r.get(0))
                .optional()?;
            let mut stmt = c.prepare("SELECT id, space_id, heading, tokens FROM wiki_chunk")?;
            let chunks = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok((generation, chunks))
        })?;
        snapshot.transaction(|c| {
            {
                let mut appender = c.appender("wiki_chunk")?;
                for (id, space, heading, tokens) in &chunks {
                    appender.append_row(params![id, "", space, 0i32, heading, "", tokens, 1i32, 1i32, 0i32])?;
                }
                appender.flush()?;
            }
            search::refresh_fts(c, snapshot.extensions())?;
            Ok(())
        })?;
        self.inner.store.with(|c| {
            let current: Option<String> = c
                .query_row("SELECT value FROM wiki_index_state WHERE key='generation'", [], |r| r.get(0))
                .optional()?;
            if current != generation {
                return Ok(());
            }
            // IDs are monotonic; later saves receive IDs above this snapshot's maximum.
            if let Some(maximum) = chunks.iter().map(|ch| ch.0).max() {
                c.execute("DELETE FROM wiki_chunk_pending WHERE chunk_id<=?", [maximum])?;
            }
            c.execute("INSERT OR REPLACE INTO wiki_index_state VALUES ('fts','fresh')", [])?;
            *self.inner.fts.lock() = Some(snapshot);
            Ok(())
        })?;
        Ok(true)
    }

    pub fn configure_model(&self, model: Option<(&str, usize)>) -> StoreResult<()> {
        self.inner.store.transaction(|c| {
            let current: Option<String> =
                c.query_row("SELECT value FROM wiki_index_state WHERE key='model'", [], |r| r.get(0)).optional()?;
            let next = model.map(|(name, dim)| format!("{name}|{dim}"));
            if current == next {
                return Ok(());
            }
            clear_hnsw(c)?;
            c.execute_batch("DELETE FROM wiki_chunk_vec; DELETE FROM wiki_index_state WHERE key IN ('model','hnsw');")?;
            if let Some((name, dim)) = model {
                if !(1..=8192).contains(&dim) {
                    return Err(StoreError::Invalid("invalid embedding dimensions".into()));
                }
                c.execute("INSERT INTO wiki_index_state VALUES ('model', ?)", [format!("{name}|{dim}")])?;
            }
            Ok(())
        })
    }

    pub fn chunks_without_vectors(&self, model: &str, limit: usize) -> StoreResult<Vec<(i64, String)>> {
        self.inner.store.with(|c| search::chunks_without_vectors(c, model, limit.min(64)))
    }

    pub fn put_vectors(&self, model: &str, vectors: &[(i64, Vec<f32>)]) -> StoreResult<()> {
        self.inner.store.transaction(|c| search::put_vectors(c, model, vectors))?;
        let _ = self.inner.wake.send(());
        Ok(())
    }

    /// Rebuilds the memory-only HNSW table when vectors are complete; failures keep core cosine available.
    pub fn rebuild_hnsw(&self) -> StoreResult<()> {
        if !self.inner.store.extensions().vss {
            return Ok(());
        }
        self.inner.store.with(|c| {
            let ready: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM wiki_index_state WHERE key='hnsw')", [], |r| r.get(0))?;
            let pending: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM wiki_chunk ch LEFT JOIN wiki_chunk_vec v ON v.chunk_id=ch.id WHERE v.chunk_id IS NULL)", [], |r| r.get(0))?;
            if ready || pending { return Ok(()); }
            let dim: Option<i32> = c.query_row("SELECT dim FROM wiki_chunk_vec LIMIT 1", [], |r| r.get(0)).optional()?;
            let Some(dim) = dim else { return Ok(()); };
            clear_hnsw(c)?;
            let mut stmt = c.prepare("SELECT DISTINCT space_id FROM wiki_chunk ORDER BY space_id")?;
            let spaces = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            for space in spaces {
                let table = hnsw_table(&space);
                c.execute(&format!("CREATE TEMP TABLE {table} AS SELECT v.chunk_id, v.vec::FLOAT[{dim}] AS vec
                    FROM wiki_chunk_vec v JOIN wiki_chunk ch ON ch.id=v.chunk_id WHERE ch.space_id=?"), [&space])?;
                c.execute_batch(&format!("CREATE INDEX {table}_idx ON {table} USING HNSW(vec) WITH(metric='cosine')"))?;
            }
            c.execute("INSERT OR REPLACE INTO wiki_index_state VALUES ('hnsw','ready')", [])?;
            Ok(())
        }).or_else(|error| {
            tracing::warn!(%error, "HNSW unavailable; using core cosine search");
            self.inner.store.with(|c| { c.execute("DELETE FROM wiki_index_state WHERE key='hnsw'", [])?; Ok(()) })
        })
    }
}

/// Per-space memory tables keep the nearest-neighbor query free of joins/filters,
/// allowing DuckDB's HNSW optimizer rule without leaking candidates across spaces.
pub(super) fn hnsw_table(space: &str) -> String {
    format!("wiki_hnsw_{}", blake3::hash(space.as_bytes()).to_hex())
}

fn clear_hnsw(c: &duckdb::Connection) -> StoreResult<()> {
    let mut stmt =
        c.prepare("SELECT table_name FROM duckdb_tables() WHERE temporary AND starts_with(table_name, 'wiki_hnsw')")?;
    let tables = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    for table in tables {
        c.execute_batch(&format!("DROP TABLE \"{}\"", table.replace('"', "\"\"")))?;
    }
    Ok(())
}

fn background(weak: Weak<Inner>, wiki: Store, rx: mpsc::Receiver<()>) {
    let mut dirty = true;
    loop {
        let event = rx.recv_timeout(Duration::from_secs(2));
        let Some(inner) = weak.upgrade() else {
            break;
        };
        let index = WikiIndex { inner };
        let pending = index
            .store()
            .with(|c| Ok(c.query_row("SELECT count(*) FROM wiki_chunk_pending", [], |r| r.get::<_, i64>(0))?))
            .unwrap_or(0);
        dirty |= event.is_ok();
        if dirty && (event.is_err() || pending >= 500) {
            if let Err(error) = index.sync(&wiki).and_then(|_| index.refresh()).and_then(|_| index.rebuild_hnsw()) {
                tracing::warn!(%error, "Wiki background index rebuild failed");
            } else {
                dirty = false;
            }
        }
        if matches!(event, Err(mpsc::RecvTimeoutError::Disconnected)) {
            break;
        }
    }
}
