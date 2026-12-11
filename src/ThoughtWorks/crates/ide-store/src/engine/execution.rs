//! Bounded synchronous admission to one shared writer thread pool and a small pool of
//! catalog-scoped reader connections on the process-wide singleton DuckDB instance.
use super::{Connection, SingletonEngine, StoreError, StoreResult};
use parking_lot::{Condvar, Mutex};
use std::cell::RefCell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One shared process-wide writer thread pool across every logical DuckDB store.
/// Individual stores serialize their own writes via `Writer::serial` BEFORE entering the pool,
/// so waiting writes on store A never occupy a pool thread needed by store B.
///
/// Sized from [`super::concurrency`] when the first write runs (default 4, minimum 2).
static SHARED_STORE_POOL: LazyLock<rayon::ThreadPool> = LazyLock::new(|| {
    let threads = super::concurrency();
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("thoughtworks-store-{i}"))
        .build()
        .expect("cannot start shared database writer thread pool")
});

static NEXT_WRITER_ID: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static ACTIVE_WRITERS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

struct ActiveWriterGuard(usize);

impl Drop for ActiveWriterGuard {
    fn drop(&mut self) {
        ACTIVE_WRITERS.with(|active| {
            let mut active = active.borrow_mut();
            if let Some(pos) = active.iter().rposition(|id| *id == self.0) {
                active.remove(pos);
            }
        });
    }
}

pub(super) struct Writer {
    id: usize,
    serial: Mutex<()>,
    pending: Mutex<usize>,
    available: Condvar,
}

impl Writer {
    pub(super) fn new() -> Self {
        Self {
            id: NEXT_WRITER_ID.fetch_add(1, Ordering::Relaxed),
            serial: Mutex::new(()),
            pending: Mutex::new(0),
            available: Condvar::new(),
        }
    }

    pub(super) fn run<T: Send>(&self, f: impl FnOnce() -> StoreResult<T> + Send) -> StoreResult<T> {
        let reentrant = ACTIVE_WRITERS.with(|active| active.borrow().contains(&self.id));
        if reentrant {
            return Err(StoreError::Invalid("nested access to the same database writer".into()));
        }
        let mut pending = self.pending.lock();
        while *pending >= 64 {
            self.available.wait(&mut pending);
        }
        *pending += 1;
        drop(pending);
        let _admission = Admission(self);
        let _serial = self.serial.lock();
        let writer_id = self.id;
        // install accepts borrowed captures and blocks until completion, avoiding
        // owned copies of every repository argument solely for the worker lifetime.
        SHARED_STORE_POOL.install(|| {
            ACTIVE_WRITERS.with(|active| active.borrow_mut().push(writer_id));
            let _active = ActiveWriterGuard(writer_id);
            f()
        })
    }
}

struct Admission<'a>(&'a Writer);
impl Drop for Admission<'_> {
    fn drop(&mut self) {
        *self.0.pending.lock() -= 1;
        self.0.available.notify_one();
    }
}

pub(super) struct ReaderPoolState {
    idle: Vec<Connection>,
    /// Total reader connections currently alive for this store (`idle.len() + leased`).
    live: usize,
    /// Desired reader pool capacity (resized dynamically when `set_concurrency` changes).
    target_capacity: usize,
}

pub(super) struct Readers {
    state: Mutex<ReaderPoolState>,
    available: Condvar,
}

impl Readers {
    pub(super) fn new(singleton: &SingletonEngine, catalog: &str) -> StoreResult<Self> {
        let capacity = super::concurrency();
        let mut idle = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            idle.push(singleton.connect_to(catalog)?);
        }
        Ok(Self {
            state: Mutex::new(ReaderPoolState { idle, live: capacity, target_capacity: capacity }),
            available: Condvar::new(),
        })
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.state.lock().target_capacity
    }

    /// Dynamically adjusts this store's reader pool capacity. Growing opens the additional
    /// connections right away; shrinking drops surplus idle connections immediately and retires
    /// excess leased connections as they return.
    pub(super) fn resize(&self, singleton: &SingletonEngine, catalog: &str, target: usize) -> StoreResult<()> {
        let to_add = {
            let mut state = self.state.lock();
            state.target_capacity = target;
            while state.live > state.target_capacity && !state.idle.is_empty() {
                state.idle.pop();
                state.live -= 1;
            }
            state.target_capacity.saturating_sub(state.live)
        };
        if to_add == 0 {
            return Ok(());
        }
        let mut fresh = Vec::with_capacity(to_add);
        for _ in 0..to_add {
            fresh.push(singleton.connect_to(catalog)?);
        }
        let mut state = self.state.lock();
        // Re-check target in case another resize raced while connecting.
        for conn in fresh {
            if state.live < state.target_capacity {
                state.idle.push(conn);
                state.live += 1;
            }
        }
        drop(state);
        self.available.notify_all();
        Ok(())
    }

    pub(super) fn read<T>(&self, f: impl FnOnce(&Connection) -> StoreResult<T>) -> StoreResult<T> {
        let mut state = self.state.lock();
        while state.idle.is_empty() {
            self.available.wait(&mut state);
        }
        let lease = ReadLease { pool: self, connection: state.idle.pop() };
        drop(state);
        f(lease.connection.as_ref().expect("reader lease"))
    }

    /// Waits for every leased reader connection to return and drops them while holding the pool
    /// mutex, returning the lock guard so no reader can run until [`Self::refill`] completes.
    pub(super) fn drain_all(&self) -> parking_lot::MutexGuard<'_, ReaderPoolState> {
        let mut state = self.state.lock();
        while state.idle.len() < state.live {
            self.available.wait(&mut state);
        }
        state.idle.clear();
        state.live = 0;
        state
    }

    /// Repopulates the reader pool with connections pinned to `catalog` and wakes waiters.
    pub(super) fn refill(
        &self,
        mut guard: parking_lot::MutexGuard<'_, ReaderPoolState>,
        singleton: &SingletonEngine,
        catalog: &str,
    ) -> StoreResult<()> {
        guard.idle.clear();
        guard.live = 0;
        let capacity = super::concurrency();
        guard.target_capacity = capacity;
        for _ in 0..capacity {
            guard.idle.push(singleton.connect_to(catalog)?);
            guard.live += 1;
        }
        drop(guard);
        self.available.notify_all();
        Ok(())
    }

    /// Drops all pooled reader connections during store teardown (called only from `Inner::drop`
    /// when no external handle or reader lease can exist anymore).
    pub(super) fn clear_on_drop(&self) {
        let mut state = self.state.lock();
        state.idle.clear();
        state.live = 0;
    }
}

struct ReadLease<'a> {
    pool: &'a Readers,
    connection: Option<Connection>,
}
impl Drop for ReadLease<'_> {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            let mut state = self.pool.state.lock();
            if state.live > state.target_capacity {
                drop(connection);
                state.live -= 1;
            } else {
                state.idle.push(connection);
                drop(state);
                self.pool.available.notify_one();
            }
        }
    }
}
