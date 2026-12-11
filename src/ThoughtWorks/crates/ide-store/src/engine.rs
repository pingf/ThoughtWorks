//! Opening a DuckDB file safely on a single process-wide `DatabaseInstance`:
//! one handle per file per process, one shared thread pool (configurable `threads`, `async_threads=1`)
//! and one shared memory ceiling (default `1536MB` at concurrency 4, scaling with concurrency and
//! overridable via `THOUGHTWORKS_DUCKDB_MEMORY_LIMIT`), extensions loaded once from the app's own
//! files only, configuration locked, schema migrated forward, and every logical database isolated
//! in its own attached catalog (`ATTACH` / `DETACH` + per-connection `USE <catalog>`).

use crate::error::{StoreError, StoreResult};
use duckdb::{Config, Connection};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Weak};

mod execution;
pub(crate) mod snapshots;

/// The DuckDB release this build links (`SELECT version()` reports it).
pub const DUCKDB_VERSION: &str = "v2.0.1";

/// Extensions the store loads when present (plans/4.md §7.3). Missing ones degrade: no
/// `fts` means BM25 falls back to `ILIKE`, no `vss` means brute-force cosine distance.
const EXTENSIONS: [&str; 2] = ["fts", "vss"];

/// Default DuckDB concurrency level (query threads, shared writer pool, per-store reader pool).
pub const DEFAULT_CONCURRENCY: usize = 4;
/// Minimum supported DuckDB concurrency level.
pub const MIN_CONCURRENCY: usize = 2;
/// Maximum supported DuckDB concurrency level.
pub const MAX_CONCURRENCY: usize = 32;

static EXTENSION_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static TEMP_DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static CONCURRENCY: AtomicUsize = AtomicUsize::new(DEFAULT_CONCURRENCY);

/// Clamps a requested concurrency level into `[MIN_CONCURRENCY, MAX_CONCURRENCY]`.
pub fn clamp_concurrency(value: usize) -> usize {
    value.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY)
}

/// Configured DuckDB concurrency (`THOUGHTWORKS_DUCKDB_CONCURRENCY` env var overrides).
/// Controls DuckDB `threads`, the shared writer thread pool size, and each store's reader pool.
pub fn concurrency() -> usize {
    if let Some(raw) = std::env::var_os("THOUGHTWORKS_DUCKDB_CONCURRENCY")
        && let Ok(parsed) = raw.to_string_lossy().trim().parse::<usize>()
    {
        return clamp_concurrency(parsed);
    }
    clamp_concurrency(CONCURRENCY.load(Ordering::Acquire))
}

/// Sets the DuckDB concurrency level (clamped to `2..=32`, default `4`).
///
/// When called before the first [`Store::open`], applies to DuckDB `threads`, the shared writer
/// pool, and all reader pools. When called at runtime, immediately resizes every open store's
/// reader connection pool; DuckDB `threads` and the writer pool take full effect after restart.
pub fn set_concurrency(value: usize) -> usize {
    let clamped = clamp_concurrency(value);
    CONCURRENCY.store(clamped, Ordering::Release);
    // Snapshot live stores under `OPEN` first, then resize outside `OPEN` to preserve lock order.
    let active: Vec<Arc<Inner>> = {
        let open = OPEN.lock();
        open.values().filter_map(Weak::upgrade).collect()
    };
    for inner in active {
        if let Err(error) = inner.readers.resize(&inner.singleton, &inner.catalog, clamped) {
            tracing::warn!(%error, catalog = %inner.catalog, target = clamped, "failed to resize DuckDB reader pool");
        }
    }
    clamped
}

/// Where `<version>/<platform>/<name>.duckdb_extension` files live: the app's resource
/// folder (`duckdb/extensions`), or `THOUGHTWORKS_DUCKDB_EXT_DIR`. Set once at start-up,
/// before the first [`Store::open`].
pub fn set_extension_dir(dir: Option<PathBuf>) {
    *EXTENSION_DIR.write() = dir;
}

/// The configured extension folder, `THOUGHTWORKS_DUCKDB_EXT_DIR` taking precedence.
pub fn extension_dir() -> Option<PathBuf> {
    std::env::var_os("THOUGHTWORKS_DUCKDB_EXT_DIR").map(PathBuf::from).or_else(|| EXTENSION_DIR.read().clone())
}

/// Writable folder DuckDB uses when queries spill beyond `memory_limit` (`temp_directory`),
/// or `THOUGHTWORKS_DUCKDB_TEMP_DIR`. Must be set before the first [`Store::open`] or
/// [`Store::memory`]; falls back to a per-process folder under `std::env::temp_dir()`.
pub fn set_temp_dir(dir: Option<PathBuf>) {
    *TEMP_DIR.write() = dir;
}

/// Sets the default DuckDB spill folder only if the caller did not configure one explicitly.
pub(crate) fn set_default_temp_dir_if_unset(dir: PathBuf) {
    let mut slot = TEMP_DIR.write();
    if slot.is_none() {
        *slot = Some(dir);
    }
}

/// The configured spill folder, `THOUGHTWORKS_DUCKDB_TEMP_DIR` taking precedence.
pub fn temp_dir() -> Option<PathBuf> {
    std::env::var_os("THOUGHTWORKS_DUCKDB_TEMP_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| TEMP_DIR.read().clone())
}

/// DuckDB's name for this build's platform (`osx_arm64`, `linux_amd64_musl`, …).
pub fn extension_platform() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH, cfg!(target_env = "musl")) {
        ("macos", "aarch64", _) => "osx_arm64",
        ("macos", _, _) => "osx_amd64",
        ("linux", "aarch64", true) => "linux_arm64_musl",
        ("linux", "aarch64", false) => "linux_arm64",
        ("linux", _, true) => "linux_amd64_musl",
        ("linux", _, false) => "linux_amd64",
        ("windows", "aarch64", _) => "windows_arm64",
        ("windows", _, _) => "windows_amd64",
        _ => "unknown",
    }
}

/// Which optional extensions the open database loaded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Extensions {
    pub fts: bool,
    pub vss: bool,
}

/// What a store reports about itself (Settings › About, diagnostics).
#[derive(Clone, Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StoreInfo {
    pub version: String,
    pub path: String,
    pub extensions: Extensions,
    pub schema: i64,
    pub read_only: bool,
    pub recovered_from: Option<String>,
}

type Migration = (i64, &'static str);

/// The single process-wide DuckDB `DatabaseInstance` shared by every `Store` (app DB,
/// agent-context DB, wiki DB, wiki-index DB, per-project DBs, and in-memory snapshots).
///
/// Lock ordering invariant: whenever both `OPEN` and `SingletonEngine::admin` are needed,
/// ALWAYS acquire `OPEN` first and `admin` second. Never drop a `Store` while holding `OPEN`.
pub(super) struct SingletonEngine {
    /// Root connection pinned permanently to the built-in `memory` catalog.
    /// Used exclusively for `ATTACH`, `DETACH`, `COPY FROM DATABASE`, and cloning connections.
    admin: Mutex<Connection>,
    /// Shipped signed extensions loaded once onto the singleton instance.
    extensions: Extensions,
    next_catalog_id: AtomicU64,
}

static SINGLETON: Mutex<Option<Arc<SingletonEngine>>> = Mutex::new(None);

impl SingletonEngine {
    pub(super) fn get() -> StoreResult<Arc<Self>> {
        let mut slot = SINGLETON.lock();
        if let Some(engine) = slot.as_ref() {
            return Ok(Arc::clone(engine));
        }
        let (config, temp_dir, threads, memory_limit) = singleton_config()?;
        let admin = Connection::open_in_memory_with_flags(config)?;
        let extensions = load_extensions(&admin);
        if extensions.vss {
            admin.execute_batch("SET hnsw_enable_experimental_persistence = false")?;
        }
        configure_allowed_directories(&admin)?;
        // Permanently block `INSTALL` (both local cache writes and official-repo downloads)
        // before locking configuration: all shipped extensions were already loaded above.
        configure_offline_extension_lock(&admin)?;
        // After LOAD and allowed_directories: disable external/network access and lock settings.
        admin.execute_batch("SET enable_external_access = false; SET lock_configuration = true;")?;
        let engine = Arc::new(Self {
            admin: Mutex::new(admin),
            extensions,
            next_catalog_id: AtomicU64::new(1),
        });
        *slot = Some(Arc::clone(&engine));
        tracing::info!(
            version = DUCKDB_VERSION,
            fts = extensions.fts,
            vss = extensions.vss,
            threads,
            memory_limit = %memory_limit,
            temp_directory = %temp_dir.display(),
            "initialized process-wide singleton DuckDB engine (threads={threads}, async_threads=1, memory_limit={memory_limit})"
        );
        Ok(engine)
    }

    pub(super) fn next_catalog(&self, prefix: &str) -> String {
        let id = self.next_catalog_id.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}_{id}")
    }

    pub(super) fn attach_file(&self, path: &Path, catalog: &str, read_only: bool) -> Result<(), duckdb::Error> {
        let escaped = escape_sql_path(path);
        let quoted = quote_ident(catalog);
        let sql = if read_only {
            format!("ATTACH '{escaped}' AS {quoted} (READ_ONLY)")
        } else {
            format!("ATTACH '{escaped}' AS {quoted}")
        };
        // DuckDB defers erasing a detached path from `DatabaseFilePathManager` until concurrent
        // transactions referencing the `system` catalog finish and `CleanupTransactions()` runs.
        // Retry briefly while releasing `admin` so in-flight queries on other catalogs complete.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut backoff_ms = 2u64;
        loop {
            let res = self.admin.lock().execute_batch(&sql);
            match res {
                Ok(()) => return Ok(()),
                Err(error)
                    if is_unique_file_handle_conflict(&error)
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                    backoff_ms = (backoff_ms * 2).min(25);
                    // Touching `system` catalog sweeps recently committed DETACH transactions.
                    let _ = self.admin.lock().execute_batch("SELECT 1 FROM duckdb_databases() LIMIT 1");
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn attach_memory(&self, catalog: &str) -> StoreResult<()> {
        let quoted = quote_ident(catalog);
        self.admin.lock().execute_batch(&format!("ATTACH ':memory:' AS {quoted}"))?;
        Ok(())
    }

    pub(super) fn detach(&self, catalog: &str, checkpoint: bool) {
        let admin = self.admin.lock();
        let quoted = quote_ident(catalog);
        if checkpoint
            && let Err(error) = admin.execute_batch(&format!("CHECKPOINT {quoted}"))
        {
            tracing::debug!(%error, catalog, "DuckDB checkpoint before detach skipped");
        }
        if let Err(error) = admin.execute_batch(&format!("DETACH IF EXISTS {quoted}")) {
            tracing::warn!(%error, catalog, "failed to detach DuckDB catalog");
        } else {
            // Trigger immediate `system` transaction cleanup when no concurrent catalog readers are active.
            let _ = admin.execute_batch("SELECT 1 FROM duckdb_databases() LIMIT 1");
        }
    }

    pub(super) fn connect_to(&self, catalog: &str) -> StoreResult<Connection> {
        let conn = self.admin.lock().try_clone()?;
        let quoted = quote_ident(catalog);
        conn.execute_batch(&format!("USE {quoted}"))?;
        Ok(conn)
    }

    fn copy_catalog_to_file(&self, src_catalog: &str, staging: &Path) -> StoreResult<()> {
        let tmp_cat = self.next_catalog("tw_compact");
        let quoted_src = quote_ident(src_catalog);
        let quoted_tmp = quote_ident(&tmp_cat);
        let escaped = escape_sql_path(staging);
        let admin = self.admin.lock();
        let res = admin.execute_batch(&format!(
            "ATTACH '{escaped}' AS {quoted_tmp}; \
             COPY FROM DATABASE {quoted_src} TO {quoted_tmp}; \
             CHECKPOINT {quoted_tmp}; \
             DETACH {quoted_tmp};"
        ));
        if let Err(error) = res {
            let _ = admin.execute_batch(&format!("DETACH IF EXISTS {quoted_tmp}"));
            return Err(error.into());
        }
        Ok(())
    }
}

/// Ensures an attached catalog is detached if initialization fails before `Inner` takes ownership.
struct CatalogGuard<'a> {
    singleton: &'a SingletonEngine,
    catalog: String,
    active: bool,
}

impl<'a> CatalogGuard<'a> {
    fn new(singleton: &'a SingletonEngine, catalog: String) -> Self {
        Self { singleton, catalog, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CatalogGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            self.singleton.detach(&self.catalog, false);
        }
    }
}

/// A logical DuckDB database hosted as an attached catalog on the process-wide singleton engine,
/// shared by every window, with one serialized writer and cloned catalog-pinned readers.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    singleton: Arc<SingletonEngine>,
    catalog: String,
    open_key: Option<PathBuf>,
    conn: Mutex<Option<Connection>>,
    path: Option<PathBuf>,
    migrations: Vec<(i64, String)>,
    extensions: Extensions,
    read_only: bool,
    recovered_from: Option<PathBuf>,
    writer: execution::Writer,
    readers: execution::Readers,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // 1. Release all connections referencing this catalog before detaching.
        self.readers.clear_on_drop();
        let _ = self.conn.lock().take();

        // 2. Detach the catalog (strict lock order: OPEN -> singleton.admin).
        let should_checkpoint = self.path.is_some() && !self.read_only;
        if let Some(key) = &self.open_key {
            let mut open = OPEN.lock();
            self.singleton.detach(&self.catalog, should_checkpoint);
            if open.get(key).is_some_and(|weak| weak.strong_count() == 0) {
                open.remove(key);
            }
            OPEN_CHANGED.notify_all();
        } else {
            self.singleton.detach(&self.catalog, false);
        }

        if self.path.is_some() {
            reclaim_os_memory();
        }
    }
}

/// Open databases by path: a second `open` of the same file shares the first handle.
static OPEN: LazyLock<Mutex<HashMap<PathBuf, Weak<Inner>>>> = LazyLock::new(Mutex::default);
static OPEN_CHANGED: Condvar = Condvar::new();

/// Outcome of a live or startup DuckDB database compaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactOutcome {
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub compacted: bool,
}

impl Store {
    /// Opens (or creates) the database at `path` with `migrations` applied, sharing the
    /// handle another caller in this process already has open. `extensions`: expose the
    /// shipped `fts` / `vss` capabilities (loaded once on the singleton engine).
    pub fn open(path: &Path, migrations: &[Migration], extensions: bool) -> StoreResult<Self> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let key = if path.exists() {
            std::fs::canonicalize(path)?
        } else {
            parent
                .canonicalize()?
                .join(path.file_name().ok_or_else(|| StoreError::Invalid("database file has no name".into()))?)
        };
        let singleton = SingletonEngine::get()?;
        let mut open = OPEN.lock();
        loop {
            match open.get(&key) {
                Some(weak) => {
                    if let Some(inner) = weak.upgrade() {
                        return Ok(Self { inner });
                    }
                    // Previous handle's strong count hit 0 and its Drop is finishing DETACH now.
                    OPEN_CHANGED.wait(&mut open);
                }
                None => break,
            }
        }
        let newest = migrations.iter().map(|m| m.0).max().unwrap_or(0);
        let mut recovered_from = None;
        let catalog = singleton.next_catalog("tw_db");
        match singleton.attach_file(&key, &catalog, false) {
            Ok(()) => {}
            Err(error) if snapshots::is_corruption(&error) => {
                recovered_from = snapshots::recover(&singleton, &key, newest)?;
                if recovered_from.is_none() {
                    return Err(error.into());
                }
                singleton.attach_file(&key, &catalog, false)?;
            }
            Err(error) => return Err(error.into()),
        }
        let mut catalog_guard = CatalogGuard::new(&singleton, catalog.clone());
        let mut conn = singleton.connect_to(&catalog)?;
        let current = snapshots::schema(&conn)?;
        let read_only = current > newest;
        if read_only {
            drop(conn);
            singleton.detach(&catalog, false);
            singleton.attach_file(&key, &catalog, true)?;
            conn = singleton.connect_to(&catalog)?;
            tracing::warn!(path = %key.display(), current, newest, "database schema is newer than this application; opened read-only");
        } else if current > 0 && current < newest {
            snapshots::snapshot(&conn, &key, current)?;
        }
        if !read_only && current > 0 {
            conn = compact_if_bloated(&singleton, conn, &catalog, &key, current)?;
        }
        let store = Self::configure(
            Arc::clone(&singleton),
            catalog,
            conn,
            Some(key.clone()),
            Some(key.clone()),
            migrations,
            extensions,
            read_only,
            recovered_from,
        )?;
        catalog_guard.disarm();
        open.insert(key, Arc::downgrade(&store.inner));
        Ok(store)
    }

    /// A private in-memory database (tests, Wiki FTS snapshots, or fallback when a file cannot open).
    /// Attached as its own isolated `:memory:` catalog on the singleton engine and detached on drop.
    pub fn memory(migrations: &[Migration], extensions: bool) -> StoreResult<Self> {
        let singleton = SingletonEngine::get()?;
        let catalog = singleton.next_catalog("tw_mem");
        singleton.attach_memory(&catalog)?;
        let mut catalog_guard = CatalogGuard::new(&singleton, catalog.clone());
        let conn = singleton.connect_to(&catalog)?;
        let store = Self::configure(
            Arc::clone(&singleton),
            catalog,
            conn,
            None,
            None,
            migrations,
            extensions,
            false,
            None,
        )?;
        catalog_guard.disarm();
        Ok(store)
    }

    /// Every repository falling back from the same path shares one session database.
    pub(crate) fn memory_for(path: &Path, migrations: &[Migration]) -> StoreResult<Self> {
        let key = path.canonicalize().unwrap_or_else(|_| {
            let parent = path.parent().unwrap_or_else(|| Path::new("."));
            parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf()).join(path.file_name().unwrap_or_default())
        });
        let singleton = SingletonEngine::get()?;
        let mut open = OPEN.lock();
        loop {
            match open.get(&key) {
                Some(weak) => {
                    if let Some(inner) = weak.upgrade() {
                        return Ok(Self { inner });
                    }
                    OPEN_CHANGED.wait(&mut open);
                }
                None => break,
            }
        }
        let catalog = singleton.next_catalog("tw_mem");
        singleton.attach_memory(&catalog)?;
        let mut catalog_guard = CatalogGuard::new(&singleton, catalog.clone());
        let conn = singleton.connect_to(&catalog)?;
        let store = Self::configure(
            Arc::clone(&singleton),
            catalog,
            conn,
            Some(key.clone()),
            None,
            migrations,
            false,
            false,
            None,
        )?;
        catalog_guard.disarm();
        open.insert(key, Arc::downgrade(&store.inner));
        Ok(store)
    }

    /// Whether this database is a file (not the in-memory fallback).
    pub fn is_persistent(&self) -> bool {
        self.inner.path.is_some()
    }

    pub fn is_read_only(&self) -> bool {
        self.inner.read_only
    }

    /// Runs `CHECKPOINT` when a writable persistent store's WAL exceeds `threshold_bytes`,
    /// preventing unbounded WAL growth and releasing reclaimed allocator pages to the OS.
    pub fn checkpoint_if_wal_exceeds(&self, threshold_bytes: u64) {
        if self.inner.read_only {
            return;
        }
        let Some(path) = self.inner.path.as_deref() else {
            return;
        };
        let wal_bytes = std::fs::metadata(format!("{}.wal", path.display())).map(|m| m.len()).unwrap_or(0);
        if wal_bytes < threshold_bytes {
            return;
        }
        if let Err(error) = self.with(|c| Ok(c.execute_batch("CHECKPOINT")?)) {
            tracing::debug!(%error, path = %path.display(), wal_bytes, "periodic WAL checkpoint skipped");
        } else {
            reclaim_os_memory();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn configure(
        singleton: Arc<SingletonEngine>,
        catalog: String,
        conn: Connection,
        open_key: Option<PathBuf>,
        path: Option<PathBuf>,
        migrations: &[Migration],
        extensions: bool,
        read_only: bool,
        recovered_from: Option<PathBuf>,
    ) -> StoreResult<Self> {
        let active_extensions = if extensions { singleton.extensions } else { Extensions::default() };
        if !read_only {
            migrate(&conn, migrations)?;
            if path.is_some()
                && let Err(error) = conn.execute_batch("CHECKPOINT")
            {
                tracing::warn!(%error, "initial DuckDB checkpoint skipped");
            }
        }
        let writer = execution::Writer::new();
        let readers = execution::Readers::new(&singleton, &catalog)?;
        let saved_migrations = migrations.iter().map(|(v, sql)| (*v, (*sql).to_owned())).collect();
        Ok(Self {
            inner: Arc::new(Inner {
                singleton,
                catalog,
                open_key,
                conn: Mutex::new(Some(conn)),
                path,
                migrations: saved_migrations,
                extensions: active_extensions,
                read_only,
                recovered_from,
                writer,
                readers,
            }),
        })
    }

    /// Runs on the single writer connection; also used for connection-local TEMP state.
    pub fn with<T: Send>(&self, f: impl FnOnce(&Connection) -> StoreResult<T> + Send) -> StoreResult<T> {
        self.inner.writer.run(|| {
            let guard = self.inner.conn.lock();
            let conn = guard.as_ref().ok_or_else(|| StoreError::Invalid("database connection is closed".into()))?;
            f(conn)
        })
    }

    /// Pure queries on a cloned connection; never use this for writer-local TEMP tables.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> StoreResult<T>) -> StoreResult<T> {
        self.inner.readers.read(f)
    }

    /// Runs `f` on the writer in a transaction, committed when it returns `Ok`.
    pub fn transaction<T: Send>(&self, f: impl FnOnce(&Connection) -> StoreResult<T> + Send) -> StoreResult<T> {
        self.with(|conn| {
            let transaction = conn.unchecked_transaction()?;
            let value = f(&transaction)?;
            transaction.commit()?;
            Ok(value)
        })
    }

    pub fn extensions(&self) -> Extensions {
        self.inner.extensions
    }

    pub fn info(&self) -> StoreResult<StoreInfo> {
        self.with(|c| {
            Ok(StoreInfo {
                version: c.query_row("SELECT version()", [], |r| r.get(0))?,
                path: self.inner.path.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| ":memory:".into()),
                extensions: self.inner.extensions,
                schema: c.query_row("SELECT coalesce(max(version), 0) FROM schema_migration", [], |r| r.get(0))?,
                read_only: self.inner.read_only,
                recovered_from: self.inner.recovered_from.as_ref().map(|path| path.display().to_string()),
            })
        })
    }

    /// Rebuilds this open persistent database into a fresh compact file using
    /// `COPY FROM DATABASE` on the singleton engine, atomically swapping it on disk and
    /// transparently reconnecting the writer and reader pool.
    ///
    /// When `force` is `false`, compaction is skipped if fewer than half the blocks are free or
    /// the compacted file does not shrink by at least 15%. When `force` is `true`, compaction
    /// always rebuilds and swaps whenever the rebuilt file is smaller than the original (including WAL).
    pub fn compact(&self, force: bool) -> StoreResult<CompactOutcome> {
        let Some(path) = self.inner.path.clone() else {
            return Err(StoreError::Invalid("in-memory database cannot be compacted".into()));
        };
        if self.inner.read_only {
            return Err(StoreError::Invalid("database is opened read-only".into()));
        }

        self.inner.writer.run(|| {
            let mut writer_guard = self.inner.conn.lock();
            let conn = writer_guard
                .take()
                .ok_or_else(|| StoreError::Invalid("database connection is closed".into()))?;
            let before_bytes = db_and_wal_size(&path);
            let expected_schema = match snapshots::schema(&conn) {
                Ok(v) => v,
                Err(error) => {
                    *writer_guard = Some(conn);
                    return Err(error);
                }
            };
            let _ = conn.execute_batch("CHECKPOINT");

            // Drain all reader leases so DuckDB holds zero references to `catalog` before
            // detaching and swapping `path` on disk.
            let readers_guard = self.inner.readers.drain_all();

            let compact_res = compact_file_inner(
                &self.inner.singleton,
                conn,
                &self.inner.catalog,
                &path,
                expected_schema,
                0,
                force,
            );

            let (reopened_conn, compacted) = match compact_res {
                Ok((c, swapped)) => (Ok(c), Ok(swapped)),
                Err(error) => {
                    // Best-effort recovery of live connection if compaction aborted mid-swap.
                    let _ = self.inner.singleton.attach_file(&path, &self.inner.catalog, false);
                    let recovered = self.inner.singleton.connect_to(&self.inner.catalog);
                    (recovered, Err(error))
                }
            };

            let refill_res = match reopened_conn {
                Ok(c) => {
                    *writer_guard = Some(c);
                    self.inner.readers.refill(readers_guard, &self.inner.singleton, &self.inner.catalog)
                }
                Err(reopen_err) => {
                    drop(readers_guard);
                    return Err(reopen_err);
                }
            };
            refill_res?;
            reclaim_os_memory();

            let compacted = compacted?;
            let after_bytes = db_and_wal_size(&path);
            Ok(CompactOutcome { before_bytes, after_bytes, compacted })
        })
    }

    /// Resets this database to a brand-new fresh-install state by replacing the catalog/file with a
    /// newly created DuckDB database initialized with the store's schema migrations (and removing
    /// stale WAL/backup/temp sibling files). Transparently reconnects writer & readers on the
    /// singleton engine.
    pub fn reset_to_new(&self) -> StoreResult<CompactOutcome> {
        if self.inner.read_only {
            return Err(StoreError::Invalid("database is opened read-only".into()));
        }
        let path = self.inner.path.clone();
        let migrations = self.inner.migrations.clone();
        let singleton = &self.inner.singleton;
        let catalog = &self.inner.catalog;

        self.inner.writer.run(|| {
            let mut writer_guard = self.inner.conn.lock();
            let before_bytes = path.as_deref().map(db_and_wal_size).unwrap_or(0);
            let readers_guard = self.inner.readers.drain_all();

            let Some(path) = path else {
                // In-memory store reset: detach old `:memory:` catalog and re-attach a fresh one.
                let _ = writer_guard.take();
                singleton.detach(catalog, false);
                singleton.attach_memory(catalog)?;
                let fresh = singleton.connect_to(catalog)?;
                migrate(&fresh, &migrations)?;
                *writer_guard = Some(fresh);
                self.inner.readers.refill(readers_guard, singleton, catalog)?;
                return Ok(CompactOutcome { before_bytes: 0, after_bytes: 0, compacted: true });
            };

            // 1. Build a verified, freshly migrated empty DuckDB file in a staging path first.
            let mut staging_os = path.as_os_str().to_os_string();
            staging_os.push(format!(".reset-{}-{}.tmp", std::process::id(), uuid::Uuid::new_v4()));
            let staging = PathBuf::from(staging_os);
            let tmp_cat = singleton.next_catalog("tw_reset");
            let staging_res = (|| -> StoreResult<()> {
                singleton.attach_file(&staging, &tmp_cat, false)?;
                let mut guard = CatalogGuard::new(singleton, tmp_cat.clone());
                {
                    let fresh = singleton.connect_to(&tmp_cat)?;
                    migrate(&fresh, &migrations)?;
                    let _ = fresh.execute_batch("CHECKPOINT");
                }
                guard.disarm();
                singleton.detach(&tmp_cat, false);
                Ok(())
            })();
            if let Err(error) = staging_res {
                let _ = std::fs::remove_file(&staging);
                let _ = std::fs::remove_file(format!("{}.wal", staging.display()));
                self.inner.readers.refill(readers_guard, singleton, catalog)?;
                return Err(error);
            }

            // 2. Drop writer connection & detach live catalog so DuckDB releases OS locks before swap.
            let _ = writer_guard.take();
            singleton.detach(catalog, false);

            let mut backup_os = path.as_os_str().to_os_string();
            backup_os.push(format!(".pre-reset-{}", std::process::id()));
            let backup = PathBuf::from(backup_os);
            let wal = PathBuf::from(format!("{}.wal", path.display()));
            let _ = std::fs::remove_file(&wal);
            let _ = std::fs::remove_file(format!("{}.wal", staging.display()));

            let swap_res: StoreResult<()> = if path.exists() {
                if let Err(e) = std::fs::rename(&path, &backup) {
                    let _ = std::fs::remove_file(&staging);
                    Err(e.into())
                } else if let Err(e) = std::fs::rename(&staging, &path) {
                    let _ = std::fs::rename(&backup, &path);
                    let _ = std::fs::remove_file(&staging);
                    Err(e.into())
                } else {
                    let _ = std::fs::remove_file(&backup);
                    Ok(())
                }
            } else {
                std::fs::rename(&staging, &path).map_err(StoreError::from)
            };

            if swap_res.is_ok() {
                remove_sibling_artifacts(&path);
                tracing::warn!(path = %path.display(), before_bytes, "reset DuckDB database to fresh-install state");
            }

            // 3. Re-attach the live catalog & refill readers (even if swap failed, restore original).
            let reopen_res = (|| -> StoreResult<()> {
                singleton.attach_file(&path, catalog, false)?;
                let conn = singleton.connect_to(catalog)?;
                *writer_guard = Some(conn);
                Ok(())
            })();
            let refill_res = if reopen_res.is_ok() {
                self.inner.readers.refill(readers_guard, singleton, catalog)
            } else {
                drop(readers_guard);
                Ok(())
            };
            reopen_res?;
            refill_res?;
            reclaim_os_memory();
            swap_res?;

            let after_bytes = db_and_wal_size(&path);
            Ok(CompactOutcome { before_bytes, after_bytes, compacted: true })
        })
    }
}

/// Hints the platform allocator to return empty large-allocation dirty pages back to the OS.
/// Particularly effective on macOS after DuckDB checkpoints, compactions, and catalog detaches
/// where `MALLOC_LARGE (empty)` can otherwise keep hundreds of MiB resident in Activity Monitor.
pub(crate) fn reclaim_os_memory() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: Passing NULL reliefs all malloc zones; goal = 0 releases as much free memory as possible.
        unsafe {
            let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
}

fn is_unique_file_handle_conflict(error: &duckdb::Error) -> bool {
    matches!(
        error,
        duckdb::Error::DuckDBFailure(_, Some(message))
            if message.contains("Unique file handle conflict")
    )
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn format_duckdb_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        raw.into_owned()
    }
}

fn escape_sql_path(path: &Path) -> String {
    format_duckdb_path(path).replace('\'', "''")
}

fn configure_allowed_directories(conn: &Connection) -> StoreResult<()> {
    #[cfg(unix)]
    {
        conn.execute_batch("SET allowed_directories = ['/']")?;
    }
    #[cfg(windows)]
    {
        let mut roots: Vec<String> = Vec::new();
        for drive in b'A'..=b'Z' {
            let letter = drive as char;
            if Path::new(&format!("{letter}:\\")).exists() {
                roots.push(format!("'{letter}:/'"));
            }
        }
        if roots.is_empty() {
            roots.push("'C:/'".into());
        }
        conn.execute_batch(&format!("SET allowed_directories = [{}]", roots.join(", ")))?;
    }
    Ok(())
}

fn configure_offline_extension_lock(conn: &Connection) -> StoreResult<()> {
    #[cfg(unix)]
    let disabled_dir = "/dev/null/thoughtworks-extensions-disabled";
    #[cfg(windows)]
    let disabled_dir = "NUL/thoughtworks-extensions-disabled";
    conn.execute_batch(&format!(
        "SET custom_extension_repository = 'https://offline.thoughtworks.invalid'; \
         SET extension_directory = '{disabled_dir}';"
    ))?;
    Ok(())
}

fn remove_sibling_artifacts(path: &Path) {
    let (Some(parent), Some(base_name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
        if !p.is_file() || name == base_name {
            continue;
        }
        if let Some(suffix) = name.strip_prefix(base_name)
            && (suffix.starts_with(".bak-")
                || suffix.starts_with(".pre-compact-")
                || suffix.starts_with(".compact-")
                || suffix.starts_with(".corrupt-")
                || suffix.starts_with(".pre-reset-")
                || suffix.starts_with(".reset-"))
        {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn db_and_wal_size(path: &Path) -> u64 {
    let main = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let wal = std::fs::metadata(format!("{}.wal", path.display())).map(|m| m.len()).unwrap_or(0);
    main.saturating_add(wal)
}

/// Resolves an absolute, existing, writable directory for DuckDB's `temp_directory`.
///
/// The process-wide singleton engine opens an in-memory root database, whose DuckDB default
/// `temp_directory` is relative `.tmp`. GUI app bundles (e.g. macOS `.app`) launch with CWD `/`,
/// which is read-only, so any query spilling beyond `memory_limit` would otherwise fail with
/// `IO Error: Failed to create directory ".tmp": Read-only file system`.
fn resolve_temp_dir() -> StoreResult<PathBuf> {
    let fallback = std::env::temp_dir().join(format!("thoughtworks-duckdb-tmp-{}", std::process::id()));
    let candidates = temp_dir().into_iter().chain(std::iter::once(fallback));
    let mut last_err = None;
    for candidate in candidates {
        match prepare_writable_dir(&candidate) {
            Ok(dir) => return Ok(dir),
            Err(error) => {
                tracing::warn!(
                    path = %candidate.display(),
                    %error,
                    "cannot use DuckDB temp directory; falling back to system temp dir"
                );
                last_err = Some(error);
            }
        }
    }
    Err(StoreError::Io(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no writable DuckDB temp directory")
    })))
}

fn prepare_writable_dir(dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let canonical = std::fs::canonicalize(dir)?;
    // Verify write permission explicitly so existing read-only dirs (such as `/`) fall back cleanly.
    let probe = canonical.join(format!(".write-probe-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
    std::fs::OpenOptions::new().create_new(true).write(true).open(&probe)?;
    let _ = std::fs::remove_file(&probe);
    Ok(canonical)
}

/// Base DuckDB buffer-pool memory ceiling (MiB) shared across all attached catalogs in the
/// process-wide singleton engine (`thoughtworks.duckdb`, `agent-context.duckdb`, `wiki.duckdb`,
/// `wiki-index.duckdb`, per-project `project.duckdb`, and in-memory FTS snapshots).
/// `memory_limit` is an upper ceiling, not pre-allocated RAM.
const BASE_MEMORY_LIMIT_MB: usize = 1024;
/// Extra memory ceiling (MiB) per configured DuckDB worker thread so raising concurrency does not
/// starve parallel operators.
const MEMORY_LIMIT_PER_THREAD_MB: usize = 128;
/// Cap (MiB) on the auto-computed default memory ceiling.
const MAX_DEFAULT_MEMORY_LIMIT_MB: usize = 4096;

fn resolve_memory_limit(threads: usize) -> String {
    if let Some(raw) = std::env::var_os("THOUGHTWORKS_DUCKDB_MEMORY_LIMIT") {
        let trimmed = raw.to_string_lossy().trim().to_owned();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    default_memory_limit(threads)
}

fn default_memory_limit(threads: usize) -> String {
    let mb = BASE_MEMORY_LIMIT_MB
        .saturating_add(threads.saturating_mul(MEMORY_LIMIT_PER_THREAD_MB))
        .clamp(BASE_MEMORY_LIMIT_MB, MAX_DEFAULT_MEMORY_LIMIT_MB);
    format!("{mb}MB")
}

fn singleton_config() -> StoreResult<(Config, PathBuf, usize, String)> {
    let temp_dir = resolve_temp_dir()?;
    let temp_dir_value = format_duckdb_path(&temp_dir);
    let threads = concurrency();
    let memory_limit = resolve_memory_limit(threads);
    let config = Config::default()
        .enable_autoload_extension(false)?
        .with("allow_community_extensions", "false")?
        .with("storage_compatibility_version", "v2.0.0")?
        .with("threads", &threads.to_string())?
        .with("async_threads", "1")?
        .with("allocator_background_threads", "false")?
        .with("memory_limit", &memory_limit)?
        .with("temp_directory", &temp_dir_value)?
        .with("checkpoint_threshold", "16MB")?
        .with("preserve_insertion_order", "false")?;
    Ok((config, temp_dir, threads, memory_limit))
}

/// Minimum file size (64 MiB) before considering startup compaction.
const COMPACT_MIN_BYTES: u64 = 64 * 1024 * 1024;

/// Rebuilds a heavily fragmented DuckDB file into a fresh compact file when at least half of
/// its blocks are dead/free (e.g. after legacy full-table rewrites), shrinking disk usage and
/// DuckDB's in-memory block table. Runs inside the singleton engine via `ATTACH`/`DETACH`.
fn compact_if_bloated(
    singleton: &SingletonEngine,
    conn: Connection,
    catalog: &str,
    path: &Path,
    expected_schema: i64,
) -> StoreResult<Connection> {
    compact_if_bloated_with_min_bytes(singleton, conn, catalog, path, expected_schema, COMPACT_MIN_BYTES)
}

fn compact_if_bloated_with_min_bytes(
    singleton: &SingletonEngine,
    conn: Connection,
    catalog: &str,
    path: &Path,
    expected_schema: i64,
    min_bytes: u64,
) -> StoreResult<Connection> {
    let (conn, _) = compact_file_inner(singleton, conn, catalog, path, expected_schema, min_bytes, false)?;
    Ok(conn)
}

fn compact_file_inner(
    singleton: &SingletonEngine,
    conn: Connection,
    catalog: &str,
    path: &Path,
    expected_schema: i64,
    min_bytes: u64,
    force: bool,
) -> StoreResult<(Connection, bool)> {
    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if !force && file_size < min_bytes {
        return Ok((conn, false));
    }
    if let Err(error) = conn.execute_batch("CHECKPOINT") {
        tracing::warn!(%error, path = %path.display(), "pre-compaction checkpoint failed");
        return Ok((conn, false));
    }
    let blocks: Option<(i64, i64)> = conn
        .query_row(
            "SELECT total_blocks, free_blocks FROM pragma_database_size() \
             WHERE database_name = current_database() LIMIT 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .ok();
    let (total_blocks, free_blocks) = blocks.unwrap_or((0, 0));
    if !force && (total_blocks <= 0 || free_blocks * 2 < total_blocks) {
        return Ok((conn, false));
    }

    let mut staging_os = path.as_os_str().to_os_string();
    staging_os.push(format!(".compact-{}-{}.tmp", std::process::id(), uuid::Uuid::new_v4()));
    let staging = PathBuf::from(staging_os);

    if let Err(error) = singleton.copy_catalog_to_file(catalog, &staging) {
        let _ = std::fs::remove_file(&staging);
        let _ = std::fs::remove_file(format!("{}.wal", staging.display()));
        tracing::warn!(%error, path = %path.display(), "DuckDB compaction skipped");
        return Ok((conn, false));
    }

    // Verify the compacted copy opens cleanly inside the singleton with the same schema version.
    let verify_cat = singleton.next_catalog("tw_verify");
    let verified = if singleton.attach_file(&staging, &verify_cat, true).is_ok() {
        let ok = singleton
            .connect_to(&verify_cat)
            .ok()
            .and_then(|c| snapshots::schema(&c).ok())
            .is_some_and(|v| v == expected_schema);
        singleton.detach(&verify_cat, false);
        ok
    } else {
        false
    };
    if !verified {
        let _ = std::fs::remove_file(&staging);
        let _ = std::fs::remove_file(format!("{}.wal", staging.display()));
        tracing::warn!(path = %path.display(), "DuckDB compaction verification failed; keeping original");
        return Ok((conn, false));
    }

    let before_total = db_and_wal_size(path).max(file_size);
    let new_size = std::fs::metadata(&staging).map(|m| m.len()).unwrap_or(before_total);
    let worth_swapping = if force {
        new_size < before_total
    } else {
        new_size < file_size.saturating_mul(85) / 100
    };
    if !worth_swapping {
        let _ = std::fs::remove_file(&staging);
        let _ = std::fs::remove_file(format!("{}.wal", staging.display()));
        return Ok((conn, false));
    }

    drop(conn);
    singleton.detach(catalog, false);

    let mut backup_os = path.as_os_str().to_os_string();
    backup_os.push(format!(".pre-compact-{}", std::process::id()));
    let backup = PathBuf::from(backup_os);
    let wal = PathBuf::from(format!("{}.wal", path.display()));
    let _ = std::fs::remove_file(&wal);
    let _ = std::fs::remove_file(format!("{}.wal", staging.display()));

    let mut swapped = false;
    if std::fs::rename(path, &backup).is_ok() {
        if std::fs::rename(&staging, path).is_ok() {
            let _ = std::fs::remove_file(&backup);
            swapped = true;
            tracing::info!(
                path = %path.display(),
                before_mb = before_total / (1024 * 1024),
                after_mb = new_size / (1024 * 1024),
                total_blocks,
                free_blocks,
                "compacted fragmented DuckDB database"
            );
        } else {
            let _ = std::fs::rename(&backup, path);
            let _ = std::fs::remove_file(&staging);
        }
    } else {
        let _ = std::fs::remove_file(&staging);
    }
    singleton.attach_file(path, catalog, false)?;
    let reopened = singleton.connect_to(catalog)?;
    if swapped {
        reclaim_os_memory();
    }
    Ok((reopened, swapped))
}

/// Loads each shipped extension that exists; never downloads one.
fn load_extensions(conn: &Connection) -> Extensions {
    let mut loaded = Extensions::default();
    let Some(dir) = extension_dir() else {
        tracing::info!("no DuckDB extension folder: full-text and vector indexes are off");
        return loaded;
    };
    let folder = dir.join(DUCKDB_VERSION).join(extension_platform());
    for name in EXTENSIONS {
        let file = folder.join(format!("{name}.duckdb_extension"));
        if !file.is_file() {
            tracing::info!("DuckDB extension {name} not shipped at {}", file.display());
            continue;
        }
        let sql = format!("LOAD '{}'", file.display().to_string().replace('\'', "''"));
        match conn.execute_batch(&sql) {
            Ok(()) => match name {
                "fts" => loaded.fts = true,
                _ => loaded.vss = true,
            },
            Err(e) => tracing::warn!("cannot load DuckDB extension {}: {e}", file.display()),
        }
    }
    tracing::info!(
        fts = loaded.fts,
        vss = loaded.vss,
        "DuckDB {DUCKDB_VERSION} extensions loaded from {}",
        folder.display()
    );
    loaded
}

/// Applies the migrations newer than the recorded schema, each in its own transaction.
fn migrate<S: AsRef<str>>(conn: &Connection, migrations: &[(i64, S)]) -> StoreResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migration (version BIGINT PRIMARY KEY, applied_at TIMESTAMPTZ DEFAULT now())",
    )?;
    let current: i64 = conn.query_row("SELECT coalesce(max(version), 0) FROM schema_migration", [], |r| r.get(0))?;
    let newest = migrations.iter().map(|m| m.0).max().unwrap_or(0);
    if current > newest {
        return Err(StoreError::Invalid(format!(
            "this database was written by a newer ThoughtWorks (schema {current}, this build knows {newest})"
        )));
    }
    for (version, sql) in migrations.iter().filter(|m| m.0 > current) {
        conn.execute_batch("BEGIN TRANSACTION")?;
        let applied = conn
            .execute_batch(sql.as_ref())
            .and_then(|_| conn.execute("INSERT INTO schema_migration (version) VALUES (?)", [version]).map(|_| ()));
        match applied {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                conn.execute_batch("ROLLBACK").ok();
                return Err(StoreError::Invalid(format!("schema migration {version} failed: {e}")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &[Migration] = &[(1, "CREATE TABLE t (k VARCHAR PRIMARY KEY, v INTEGER)")];
    static CONCURRENCY_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn opens_duckdb_2_with_a_locked_offline_configuration() {
        let store = Store::memory(M, false).unwrap();
        let info = store.info().unwrap();
        assert_eq!(info.version, DUCKDB_VERSION);
        assert_eq!(info.schema, 1);
        let err = store.with(|c| Ok(c.execute_batch("SET autoinstall_known_extensions = true")?)).unwrap_err();
        assert!(err.to_string().contains("locked"), "{err}");
        let err = store.with(|c| Ok(c.execute_batch("INSTALL fts")?)).unwrap_err();
        assert!(!err.to_string().is_empty());
    }

    #[test]
    fn shares_one_handle_per_file_and_opens_a_newer_schema_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.duckdb");
        let a = Store::open(&path, M, false).unwrap();
        let b = Store::open(&path, M, false).unwrap();
        a.with(|c| Ok(c.execute("INSERT INTO t VALUES ('x', 1)", [])?)).unwrap();
        let v: i32 = b.with(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'x'", [], |r| r.get(0))?)).unwrap();
        assert_eq!(v, 1);
        drop((a, b));
        let newer: &[Migration] = &[(1, M[0].1), (2, "CREATE TABLE u (x INTEGER)")];
        Store::open(&path, newer, false).unwrap();
        assert!(Store::open(&dir.path().join("b.duckdb"), newer, false).is_ok());
        let older = Store::open(&path, M, false).unwrap();
        assert!(older.info().unwrap().read_only);
        assert_eq!(
            older.with(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'x'", [], |r| r.get::<_, i32>(0))?)).unwrap(),
            1
        );
        assert!(older.with(|c| Ok(c.execute("DELETE FROM t", [])?)).is_err());
    }

    #[test]
    fn failed_migration_preserves_the_original_and_a_readable_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("migrate.duckdb");
        {
            let store = Store::open(&path, M, false).unwrap();
            store.with(|c| Ok(c.execute("INSERT INTO t VALUES ('saved', 42)", [])?)).unwrap();
        }
        let broken = [(1, M[0].1), (2, "CREATE TABLE partial (v INTEGER); INSERT INTO absent VALUES (1)")];
        assert!(Store::open(&path, &broken, false).is_err());
        let original = Store::open(&path, M, false).unwrap();
        assert_eq!(original.info().unwrap().schema, 1);
        let backup = snapshots::backups(&path).unwrap().remove(0).1;
        let snapshot = Store::open(&backup, M, false).unwrap();
        let value = snapshot
            .with(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'saved'", [], |r| r.get::<_, i32>(0))?))
            .unwrap();
        assert_eq!(value, 42);
        let partial: i64 = original
            .with(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM information_schema.tables \
                     WHERE table_catalog = current_database() AND table_name = 'partial'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(partial, 0);
    }

    #[test]
    fn keeps_the_three_most_recent_schema_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retention.duckdb");
        let migrations = [
            (1, M[0].1),
            (2, "CREATE TABLE second (v INTEGER)"),
            (3, "CREATE TABLE third (v INTEGER)"),
            (4, "CREATE TABLE fourth (v INTEGER)"),
            (5, "CREATE TABLE fifth (v INTEGER)"),
        ];
        for end in 1..=migrations.len() {
            drop(Store::open(&path, &migrations[..end], false).unwrap());
        }
        let versions: Vec<_> = snapshots::backups(&path).unwrap().into_iter().map(|(version, _)| version).collect();
        assert_eq!(versions, vec![4, 3, 2]);
    }

    #[test]
    fn a_failed_transaction_leaves_no_trace() {
        let store = Store::memory(M, false).unwrap();
        let r: StoreResult<()> = store.transaction(|c| {
            c.execute("INSERT INTO t VALUES ('y', 2)", [])?;
            Err(StoreError::Invalid("stop".into()))
        });
        assert!(r.is_err());
        let n: i64 = store.with(|c| Ok(c.query_row("SELECT count(*) FROM t", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn restores_a_corrupt_file_without_losing_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recover.duckdb");
        {
            let store = Store::open(&path, M, false).unwrap();
            store.with(|c| Ok(c.execute("INSERT INTO t VALUES ('saved', 42)", [])?)).unwrap();
        }
        let newer = [(1, M[0].1), (2, "CREATE TABLE u (x INTEGER)")];
        drop(Store::open(&path, &newer, false).unwrap());
        let corrupt_bytes = b"this is not a DuckDB database";
        std::fs::write(&path, corrupt_bytes).unwrap();
        let restored = Store::open(&path, &newer, false).unwrap();
        assert!(restored.info().unwrap().recovered_from.is_some());
        assert_eq!(
            restored.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k='saved'", [], |r| r.get::<_, i32>(0))?)).unwrap(),
            42
        );
        let preserved = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().to_string_lossy().contains(".corrupt-"))
            .unwrap();
        assert_eq!(std::fs::read(preserved).unwrap(), corrupt_bytes);
    }

    #[test]
    fn readers_keep_a_snapshot_while_the_writer_commits() {
        let store = Store::memory(M, false).unwrap();
        store.with(|c| Ok(c.execute("INSERT INTO t VALUES ('value', 1)", [])?)).unwrap();
        store
            .read(|reader| {
                let snapshot = reader.unchecked_transaction()?;
                let value = || snapshot.query_row("SELECT v FROM t WHERE k='value'", [], |row| row.get::<_, i32>(0));
                assert_eq!(value()?, 1);
                store.transaction(|writer| Ok(writer.execute("UPDATE t SET v=2 WHERE k='value'", [])?))?;
                assert_eq!(value()?, 1);
                snapshot.commit()?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            store.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k='value'", [], |r| r.get::<_, i32>(0))?)).unwrap(),
            2
        );
    }

    #[test]
    fn compacts_bloated_app_database_preserving_schema_and_rows() {
        let dir = tempfile::tempdir().unwrap();
        // Use a hyphenated filename to exercise catalog quoting (`SELECT current_database()`).
        let path = dir.path().join("thought-works.duckdb");
        let expected_schema = crate::APP_MIGRATIONS.iter().map(|m| m.0).max().unwrap();
        {
            let store = Store::open(&path, crate::APP_MIGRATIONS, false).unwrap();
            store
                .transaction(|c| {
                    c.execute(
                        "INSERT INTO agent_task VALUES ('p1', 't1', 1.0, '{\"id\":\"t1\"}'::JSON)",
                        [],
                    )?;
                    let mut state = 0x1234_5678_9abc_def0u64;
                    for seq in 0..2500u64 {
                        // Incompressible pseudo-random hex string (~4 KiB per row) so DuckDB allocates real blocks.
                        let mut text = String::with_capacity(4096);
                        for _ in 0..256 {
                            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                            use std::fmt::Write;
                            let _ = write!(&mut text, "{state:016x}");
                        }
                        let payload = format!(r#"{{"type":"agent","text":"{text}"}}"#);
                        c.execute(
                            "INSERT INTO agent_entry VALUES ('p1', 't1', 0, ?, 'agent', 'assistant', ?, ?::JSON, 1.0)",
                            duckdb::params![seq, &text, payload],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.with(|c| Ok(c.execute_batch("CHECKPOINT")?)).unwrap();
            // Delete all rows so DuckDB frees the entire row-group's blocks on checkpoint,
            // then insert 5 rows so we also verify data survival across compaction.
            store
                .transaction(|c| {
                    c.execute("DELETE FROM agent_entry", [])?;
                    Ok(())
                })
                .unwrap();
            store.with(|c| Ok(c.execute_batch("FORCE CHECKPOINT; CHECKPOINT;")?)).unwrap();
            store
                .transaction(|c| {
                    for seq in 0..5u64 {
                        c.execute(
                            "INSERT INTO agent_entry VALUES ('p1', 't1', 0, ?, 'agent', 'assistant', 'kept', '{\"type\":\"agent\",\"text\":\"kept\"}'::JSON, 1.0)",
                            duckdb::params![seq],
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.with(|c| Ok(c.execute_batch("CHECKPOINT")?)).unwrap();
        }

        let before_size = std::fs::metadata(&path).unwrap().len();
        let singleton = SingletonEngine::get().unwrap();
        let catalog = singleton.next_catalog("tw_test_compact");
        singleton.attach_file(&path, &catalog, false).unwrap();
        let conn = singleton.connect_to(&catalog).unwrap();
        let (tb, fb): (i64, i64) = conn
            .query_row(
                "SELECT total_blocks, free_blocks FROM pragma_database_size() \
                 WHERE database_name = current_database() LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let conn = compact_if_bloated_with_min_bytes(&singleton, conn, &catalog, &path, expected_schema, 0).unwrap();
        let schema_after = snapshots::schema(&conn).unwrap();
        let remaining: i64 = conn.query_row("SELECT count(*) FROM agent_entry", [], |r| r.get(0)).unwrap();
        drop(conn);
        singleton.detach(&catalog, false);

        let after_size = std::fs::metadata(&path).unwrap().len();
        assert_eq!(schema_after, expected_schema);
        assert_eq!(remaining, 5);
        assert!(
            after_size < before_size,
            "expected compacted size ({after_size}) < before ({before_size}) [total_blocks={tb}, free_blocks={fb}]"
        );
    }

    #[test]
    fn live_store_compact_shrinks_and_keeps_readers_working() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live-compact.duckdb");
        let store = Store::open(&path, crate::APP_MIGRATIONS, false).unwrap();
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO agent_task VALUES ('p1', 't1', 1.0, '{\"id\":\"t1\"}'::JSON)",
                    [],
                )?;
                let mut state = 0x9e37_79b9_7f4a_7c15u64;
                for seq in 0..2000u64 {
                    let mut text = String::with_capacity(4096);
                    for _ in 0..256 {
                        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        use std::fmt::Write;
                        let _ = write!(&mut text, "{state:016x}");
                    }
                    let payload = format!(r#"{{"type":"agent","text":"{text}"}}"#);
                    c.execute(
                        "INSERT INTO agent_entry VALUES ('p1', 't1', 0, ?, 'agent', 'assistant', ?, ?::JSON, 1.0)",
                        duckdb::params![seq, &text, payload],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        store.with(|c| Ok(c.execute_batch("CHECKPOINT")?)).unwrap();
        store.transaction(|c| Ok(c.execute("DELETE FROM agent_entry", [])?)).unwrap();
        store.with(|c| Ok(c.execute_batch("FORCE CHECKPOINT; CHECKPOINT;")?)).unwrap();
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO agent_entry VALUES ('p1', 't1', 0, 0, 'agent', 'assistant', 'kept', '{\"type\":\"agent\"}'::JSON, 1.0)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let outcome = store.compact(true).unwrap();
        assert!(outcome.compacted);
        assert!(
            outcome.after_bytes < outcome.before_bytes,
            "expected live compact after ({}) < before ({})",
            outcome.after_bytes,
            outcome.before_bytes
        );

        // Verify readers and locked configuration still work after live swap.
        let count: i64 = store
            .read(|c| Ok(c.query_row("SELECT count(*) FROM agent_entry", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, 1);
        assert!(store.with(|c| Ok(c.execute_batch("SET enable_external_access = true")?)).is_err());
    }

    #[test]
    fn reset_to_new_recreates_fresh_schema_and_clears_all_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reset-test.duckdb");
        let stale_bak = dir.path().join("reset-test.duckdb.bak-9");
        std::fs::write(&stale_bak, vec![0u8; 4096]).unwrap();

        let store = Store::open(&path, crate::APP_MIGRATIONS, false).unwrap();
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO agent_task VALUES ('p1', 't1', 1.0, '{\"id\":\"t1\"}'::JSON)",
                    [],
                )?;
                c.execute(
                    "INSERT INTO app_state (namespace, key, value) VALUES ('ui', 'k', '{\"v\":1}'::JSON)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();

        let outcome = store.reset_to_new().unwrap();
        assert!(outcome.compacted);
        assert!(!stale_bak.exists());

        // All user rows are gone, while schema_migration and tables remain freshly initialized.
        let tasks: i64 = store
            .read(|c| Ok(c.query_row("SELECT count(*) FROM agent_task", [], |r| r.get(0))?))
            .unwrap();
        let state_rows: i64 = store
            .read(|c| Ok(c.query_row("SELECT count(*) FROM app_state", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(tasks, 0);
        assert_eq!(state_rows, 0);
        assert_eq!(
            store.info().unwrap().schema,
            crate::APP_MIGRATIONS.iter().map(|m| m.0).max().unwrap()
        );
        // Locked configuration and writer remain fully functional after reset.
        assert!(store.with(|c| Ok(c.execute_batch("SET enable_external_access = true")?)).is_err());
        store
            .transaction(|c| {
                c.execute(
                    "INSERT INTO app_state (namespace, key, value) VALUES ('ui', 'fresh', '{\"ok\":true}'::JSON)",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn singleton_engine_shares_one_instance_low_threads_and_isolates_catalogs() {
        let _guard = CONCURRENCY_TEST_LOCK.lock();
        let dir = tempfile::tempdir().unwrap();
        let file_a = Store::open(&dir.path().join("db-a.duckdb"), M, false).unwrap();
        let file_b = Store::open(&dir.path().join("db-b.duckdb"), M, false).unwrap();
        let mem_a = Store::memory(M, false).unwrap();
        let mem_b = Store::memory(M, false).unwrap();

        // Verify singleton runtime thread & security settings.
        file_a
            .with(|c| {
                let threads: i64 = c.query_row("SELECT current_setting('threads')::BIGINT", [], |r| r.get(0))?;
                let async_threads: i64 =
                    c.query_row("SELECT current_setting('async_threads')::BIGINT", [], |r| r.get(0))?;
                let external: bool =
                    c.query_row("SELECT current_setting('enable_external_access')::BOOLEAN", [], |r| r.get(0))?;
                let temp_directory: String =
                    c.query_row("SELECT current_setting('temp_directory')::VARCHAR", [], |r| r.get(0))?;
                assert_eq!(threads, concurrency() as i64);
                assert_eq!(async_threads, 1);
                assert!(!external);
                assert_ne!(temp_directory, ".tmp");
                let temp_path = Path::new(&temp_directory);
                assert!(temp_path.is_absolute(), "temp_directory must be absolute, got {temp_directory:?}");
                assert!(temp_path.is_dir(), "temp_directory must exist on disk, got {temp_directory:?}");
                Ok(())
            })
            .unwrap();
        assert_eq!(file_a.inner.readers.capacity(), concurrency());

        // All four logical stores live as attached catalogs in the SAME DuckDB instance.
        let cat_a = file_a.inner.catalog.clone();
        let cat_b = file_b.inner.catalog.clone();
        let cat_mem_a = mem_a.inner.catalog.clone();
        let cat_mem_b = mem_b.inner.catalog.clone();
        let attached: Vec<String> = file_a
            .read(|c| {
                let mut stmt = c.prepare("SELECT database_name FROM duckdb_databases()")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .unwrap();
        for expected in [&cat_a, &cat_b, &cat_mem_a, &cat_mem_b] {
            assert!(attached.contains(expected), "expected catalog {expected} in {attached:?}");
        }

        // Identical table names (`t`) stay 100% isolated across catalogs.
        file_a.with(|c| Ok(c.execute("INSERT INTO t VALUES ('k', 10)", [])?)).unwrap();
        file_b.with(|c| Ok(c.execute("INSERT INTO t VALUES ('k', 20)", [])?)).unwrap();
        mem_a.with(|c| Ok(c.execute("INSERT INTO t VALUES ('k', 30)", [])?)).unwrap();
        mem_b.with(|c| Ok(c.execute("INSERT INTO t VALUES ('k', 40)", [])?)).unwrap();

        assert_eq!(file_a.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'k'", [], |r| r.get::<_, i32>(0))?)).unwrap(), 10);
        assert_eq!(file_b.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'k'", [], |r| r.get::<_, i32>(0))?)).unwrap(), 20);
        assert_eq!(mem_a.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'k'", [], |r| r.get::<_, i32>(0))?)).unwrap(), 30);
        assert_eq!(mem_b.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'k'", [], |r| r.get::<_, i32>(0))?)).unwrap(), 40);

        // Nested access to the SAME store is rejected, while cross-store access works cleanly.
        let nested_err = file_a.with(|_| file_a.with(|_| Ok(()))).unwrap_err();
        assert!(nested_err.to_string().contains("nested access"), "{nested_err}");
        let cross: i32 = file_a
            .with(|_| file_b.with(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'k'", [], |r| r.get(0))?)))
            .unwrap();
        assert_eq!(cross, 20);

        // Dropping a store immediately detaches its catalog from the singleton.
        drop(file_b);
        drop(mem_b);
        let remaining: Vec<String> = file_a
            .read(|c| {
                let mut stmt = c.prepare("SELECT database_name FROM duckdb_databases()")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert!(remaining.contains(&cat_a));
        assert!(remaining.contains(&cat_mem_a));
        assert!(!remaining.contains(&cat_b), "{cat_b} should have been detached");
        assert!(!remaining.contains(&cat_mem_b), "{cat_mem_b} should have been detached");
    }

    #[test]
    fn reopening_file_concurrently_around_drop_detaches_without_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let path = Arc::new(dir.path().join("reopen-race.duckdb"));
        for i in 0..8 {
            let s = Store::open(&path, M, false).unwrap();
            s.with(|c| Ok(c.execute("INSERT OR REPLACE INTO t VALUES ('n', ?)", [i])?)).unwrap();
            drop(s);
        }
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let p = Arc::clone(&path);
                std::thread::spawn(move || {
                    for _ in 0..6 {
                        let s = Store::open(&p, M, false).unwrap();
                        let v: i32 =
                            s.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'n'", [], |r| r.get(0))?)).unwrap();
                        assert_eq!(v, 7);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn prepare_writable_dir_rejects_unwritable_file_path_and_accepts_fresh_dir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, b"blocker").unwrap();
        assert!(prepare_writable_dir(&file).is_err());

        let nested = dir.path().join("duckdb-tmp/nested");
        let resolved = prepare_writable_dir(&nested).unwrap();
        assert!(resolved.is_absolute());
        assert!(resolved.is_dir());
    }

    #[test]
    fn concurrency_clamps_to_bounds_and_resizes_open_reader_pools() {
        let _guard = CONCURRENCY_TEST_LOCK.lock();
        assert_eq!(clamp_concurrency(0), MIN_CONCURRENCY);
        assert_eq!(clamp_concurrency(1), MIN_CONCURRENCY);
        assert_eq!(clamp_concurrency(4), 4);
        assert_eq!(clamp_concurrency(99), MAX_CONCURRENCY);

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("resize.duckdb"), M, false).unwrap();
        let original = concurrency();
        assert_eq!(set_concurrency(6), 6);
        assert_eq!(store.inner.readers.capacity(), 6);
        // Verify reads work cleanly after growing and shrinking.
        store.with(|c| Ok(c.execute("INSERT INTO t VALUES ('k', 42)", [])?)).unwrap();
        assert_eq!(store.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'k'", [], |r| r.get::<_, i32>(0))?)).unwrap(), 42);
        assert_eq!(set_concurrency(original), original);
        assert_eq!(store.inner.readers.capacity(), original);
        assert_eq!(store.read(|c| Ok(c.query_row("SELECT v FROM t WHERE k = 'k'", [], |r| r.get::<_, i32>(0))?)).unwrap(), 42);
    }

    #[test]
    fn default_memory_limit_scales_with_concurrency_and_caps_cleanly() {
        assert_eq!(default_memory_limit(2), "1280MB");
        assert_eq!(default_memory_limit(4), "1536MB");
        assert_eq!(default_memory_limit(8), "2048MB");
        assert_eq!(default_memory_limit(32), "4096MB");
    }
}
