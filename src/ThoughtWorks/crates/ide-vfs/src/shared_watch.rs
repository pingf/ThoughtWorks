//! Process-wide shared OS file watcher and shared debounce/dispatch thread.
//!
//! Instead of spawning one `notify::RecommendedWatcher` (`notify-rs fsevents loop` on macOS) and
//! one dedicated debounce OS thread for every open project, content root, LSP watched folder,
//! Git metadata watch, DB sources watch, and plots folder, every native watcher shares:
//! - **One** OS `RecommendedWatcher` with reference-counted path registrations.
//! - **One** `thoughtworks-fs-watch` timer/dispatch thread that runs debounced flush callbacks.

use notify::{Event, EventHandler, RecommendedWatcher, RecursiveMode, Watcher as NotifyWatcher, WatcherKind};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

// ============================================================================
// 1. Shared OS Native Watcher (1 FSEvents / inotify / ReadDirectoryChanges loop)
// ============================================================================

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
struct PathRef {
    recursive: usize,
    non_recursive: usize,
}

#[cfg(not(target_os = "macos"))]
impl PathRef {
    fn effective_mode(&self) -> Option<RecursiveMode> {
        if self.recursive > 0 {
            Some(RecursiveMode::Recursive)
        } else if self.non_recursive > 0 {
            Some(RecursiveMode::NonRecursive)
        } else {
            None
        }
    }

    fn inc(&mut self, mode: RecursiveMode) {
        match mode {
            RecursiveMode::Recursive => self.recursive += 1,
            RecursiveMode::NonRecursive => self.non_recursive += 1,
        }
    }

    fn dec(&mut self, mode: RecursiveMode) {
        match mode {
            RecursiveMode::Recursive => self.recursive = self.recursive.saturating_sub(1),
            RecursiveMode::NonRecursive => self.non_recursive = self.non_recursive.saturating_sub(1),
        }
    }
}

#[derive(Clone)]
struct WatchedEntry {
    raw: PathBuf,
    canonical: PathBuf,
    mode: RecursiveMode,
    #[cfg(target_os = "macos")]
    stream_root: PathBuf,
}

impl WatchedEntry {
    fn matches(&self, path: &Path) -> bool {
        match self.mode {
            RecursiveMode::Recursive => {
                path.starts_with(&self.canonical)
                    || path.starts_with(&self.raw)
                    || self.canonical.starts_with(path)
                    || self.raw.starts_with(path)
            }
            RecursiveMode::NonRecursive => {
                path == self.canonical
                    || path == self.raw
                    || path.parent() == Some(self.canonical.as_path())
                    || path.parent() == Some(self.raw.as_path())
            }
        }
    }
}

struct Subscriber {
    paths: RwLock<HashMap<PathBuf, WatchedEntry>>,
    handler: Mutex<Box<dyn EventHandler>>,
}

#[cfg(target_os = "macos")]
struct OsStream {
    _raw: RecommendedWatcher,
    /// Number of subscriber path registrations currently routed through this stream.
    ref_count: usize,
}

struct SharedHubInner {
    /// On macOS, `notify::FsEventWatcher::watch`/`unwatch` tears down and restarts its entire
    /// `FSEventStream` from `kFSEventStreamEventIdSinceNow`, dropping in-flight events for any
    /// unrelated root sharing that stream. Keeping one stream per disjoint top-level watched root
    /// shares a single `FSEventStream` across every watcher inside a project/workspace (main tree,
    /// `.git` metadata, commit messages, DB sources, subdirs) with zero cross-root restarts.
    #[cfg(target_os = "macos")]
    streams: Mutex<HashMap<PathBuf, Arc<OsStream>>>,

    #[cfg(not(target_os = "macos"))]
    raw: Mutex<RecommendedWatcher>,
    #[cfg(not(target_os = "macos"))]
    refs: Mutex<HashMap<PathBuf, PathRef>>,
    #[cfg(not(target_os = "macos"))]
    raw_watched: Mutex<HashMap<PathBuf, RecursiveMode>>,

    subscribers: Arc<RwLock<HashMap<u64, Arc<Subscriber>>>>,
    next_id: AtomicU64,
}

#[cfg(not(target_os = "macos"))]
fn desired_os_watches(refs: &HashMap<PathBuf, PathRef>) -> HashMap<PathBuf, RecursiveMode> {
    let mut active: Vec<(PathBuf, RecursiveMode)> = refs
        .iter()
        .filter_map(|(path, r)| Some((path.clone(), r.effective_mode()?)))
        .collect();
    active.sort_by_key(|(p, _)| p.components().count());

    let mut desired: HashMap<PathBuf, RecursiveMode> = HashMap::new();
    for (path, mode) in active {
        let covered_by_ancestor = path
            .ancestors()
            .skip(1)
            .any(|anc| desired.get(anc) == Some(&RecursiveMode::Recursive));
        if !covered_by_ancestor {
            desired.insert(path, mode);
        }
    }
    desired
}

impl SharedHubInner {
    fn dispatch(subscribers: &RwLock<HashMap<u64, Arc<Subscriber>>>, res: notify::Result<Event>) {
        match res {
            Err(err) => {
                let targets: Vec<Arc<Subscriber>> = subscribers.read().values().cloned().collect();
                for sub in targets {
                    sub.handler.lock().handle_event(Err(notify::Error::generic(&err.to_string())));
                }
            }
            Ok(event) => {
                let broadcast = event.need_rescan() || event.paths.is_empty();
                let targets: Vec<(Arc<Subscriber>, Option<Event>)> = {
                    let subs = subscribers.read();
                    subs.values()
                        .filter_map(|sub| {
                            let paths = sub.paths.read();
                            if paths.is_empty() {
                                return None;
                            }
                            if broadcast {
                                return Some((Arc::clone(sub), None));
                            }
                            let mut matched_paths = Vec::new();
                            for p in &event.paths {
                                if paths.values().any(|entry| entry.matches(p)) {
                                    matched_paths.push(p.clone());
                                }
                            }
                            if matched_paths.is_empty() {
                                return None;
                            }
                            if matched_paths.len() == event.paths.len() {
                                Some((Arc::clone(sub), None))
                            } else {
                                let mut filtered = event.clone();
                                filtered.paths = matched_paths;
                                Some((Arc::clone(sub), Some(filtered)))
                            }
                        })
                        .collect()
                };
                if targets.len() == 1 {
                    let (sub, filtered) = targets.into_iter().next().unwrap();
                    sub.handler.lock().handle_event(Ok(filtered.unwrap_or(event)));
                } else {
                    for (sub, filtered) in targets {
                        sub.handler.lock().handle_event(Ok(filtered.unwrap_or_else(|| event.clone())));
                    }
                }
            }
        }
    }

    fn global() -> notify::Result<&'static Arc<Self>> {
        static INIT_LOCK: Mutex<()> = Mutex::new(());
        static HUB: OnceLock<Arc<SharedHubInner>> = OnceLock::new();
        if let Some(hub) = HUB.get() {
            return Ok(hub);
        }
        let _guard = INIT_LOCK.lock();
        if let Some(hub) = HUB.get() {
            return Ok(hub);
        }
        let subscribers: Arc<RwLock<HashMap<u64, Arc<Subscriber>>>> = Arc::default();
        #[cfg(target_os = "macos")]
        let hub = Arc::new(Self {
            streams: Mutex::default(),
            subscribers,
            next_id: AtomicU64::new(1),
        });
        #[cfg(not(target_os = "macos"))]
        let hub = {
            let dispatch_subs = Arc::clone(&subscribers);
            let raw = notify::recommended_watcher(move |res: notify::Result<Event>| {
                Self::dispatch(&dispatch_subs, res);
            })?;
            Arc::new(Self {
                raw: Mutex::new(raw),
                refs: Mutex::default(),
                raw_watched: Mutex::default(),
                subscribers,
                next_id: AtomicU64::new(1),
            })
        };
        let _ = HUB.set(hub);
        Ok(HUB.get().expect("just initialized"))
    }

    fn subscribe<F: EventHandler>(&self, handler: F) -> (u64, Arc<Subscriber>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let sub = Arc::new(Subscriber {
            paths: RwLock::default(),
            handler: Mutex::new(Box::new(handler)),
        });
        self.subscribers.write().insert(id, Arc::clone(&sub));
        (id, sub)
    }

    #[cfg(target_os = "macos")]
    fn watch_path(&self, sub: &Subscriber, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        let canonical = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        {
            let mut paths = sub.paths.write();
            if let Some(existing) = paths.get_mut(&canonical) {
                existing.mode = mode;
                return Ok(());
            }
        }

        // Attach to an existing covering ancestor stream (zero FSEventStream restart!), or
        // open one dedicated stream for this new disjoint root.
        let stream_root = {
            let mut streams = self.streams.lock();
            let covering = canonical
                .ancestors()
                .find(|anc| streams.contains_key(*anc))
                .map(Path::to_path_buf);

            if let Some(root) = covering {
                if let Some(stream) = streams.get_mut(&root) {
                    Arc::get_mut(stream).expect("streams mutex exclusively owns OsStream").ref_count += 1;
                }
                root
            } else {
                let dispatch_subs = Arc::clone(&self.subscribers);
                let mut raw = notify::recommended_watcher(move |res: notify::Result<Event>| {
                    Self::dispatch(&dispatch_subs, res);
                })?;
                raw.watch(&canonical, RecursiveMode::Recursive)?;
                streams.insert(
                    canonical.clone(),
                    Arc::new(OsStream { _raw: raw, ref_count: 1 }),
                );
                canonical.clone()
            }
        };

        sub.paths.write().insert(
            canonical.clone(),
            WatchedEntry { raw: path.to_path_buf(), canonical, mode, stream_root },
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn release_streams(&self, roots: &[PathBuf]) {
        let mut dropped = Vec::new();
        {
            let mut streams = self.streams.lock();
            for root in roots {
                let should_remove = match streams.get_mut(root) {
                    Some(stream) => {
                        let s = Arc::get_mut(stream).expect("streams mutex exclusively owns OsStream");
                        s.ref_count = s.ref_count.saturating_sub(1);
                        s.ref_count == 0
                    }
                    None => false,
                };
                if should_remove && let Some(stream) = streams.remove(root) {
                    dropped.push(stream);
                }
            }
        }
        // Drop `RecommendedWatcher` outside the `streams` lock so FSEventStream teardown never blocks other roots.
        drop(dropped);
    }

    #[cfg(not(target_os = "macos"))]
    fn reconcile_raw(&self, refs: &HashMap<PathBuf, PathRef>) -> notify::Result<()> {
        let desired = desired_os_watches(refs);
        let mut current = self.raw_watched.lock();
        if *current == desired {
            return Ok(());
        }
        let mut raw = self.raw.lock();

        let mut added: Vec<PathBuf> = Vec::new();
        for (path, &mode) in &desired {
            match current.get(path).copied() {
                Some(old) if old == mode => {}
                Some(_) => {
                    let _ = raw.unwatch(path);
                    if let Err(err) = raw.watch(path, mode) {
                        for p in added {
                            let _ = raw.unwatch(&p);
                        }
                        return Err(err);
                    }
                }
                None => {
                    if let Err(err) = raw.watch(path, mode) {
                        for p in added {
                            let _ = raw.unwatch(&p);
                        }
                        return Err(err);
                    }
                    added.push(path.clone());
                }
            }
        }

        for path in current.keys() {
            if !desired.contains_key(path) {
                let _ = raw.unwatch(path);
            }
        }

        *current = desired;
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    fn watch_path(&self, sub: &Subscriber, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        let canonical = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let prev_mode = sub.paths.read().get(&canonical).map(|e| e.mode);
        if prev_mode == Some(mode) {
            return Ok(());
        }

        {
            let mut refs = self.refs.lock();
            {
                let entry = refs.entry(canonical.clone()).or_default();
                if let Some(prev) = prev_mode {
                    entry.dec(prev);
                }
                entry.inc(mode);
            }
            if let Err(err) = self.reconcile_raw(&refs) {
                if let Some(entry) = refs.get_mut(&canonical) {
                    entry.dec(mode);
                    if let Some(prev) = prev_mode {
                        entry.inc(prev);
                    }
                    if entry.effective_mode().is_none() {
                        refs.remove(&canonical);
                    }
                }
                return Err(err);
            }
        }

        sub.paths.write().insert(
            canonical.clone(),
            WatchedEntry { raw: path.to_path_buf(), canonical, mode },
        );
        Ok(())
    }

    fn unwatch_path(&self, sub: &Subscriber, path: &Path) -> notify::Result<()> {
        let canonical = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let removed = {
            let mut paths = sub.paths.write();
            paths.remove(&canonical).or_else(|| {
                let key = paths.iter().find(|(_, e)| e.raw == path).map(|(k, _)| k.clone())?;
                paths.remove(&key)
            })
        };
        let Some(entry) = removed else {
            return Ok(());
        };
        #[cfg(target_os = "macos")]
        self.release_streams(&[entry.stream_root]);
        #[cfg(not(target_os = "macos"))]
        self.decrement_refs(&[(entry.canonical, entry.mode)]);
        Ok(())
    }

    fn unsubscribe(&self, id: u64, sub: &Subscriber) {
        self.subscribers.write().remove(&id);
        let entries: Vec<WatchedEntry> = sub.paths.write().drain().map(|(_, v)| v).collect();
        if entries.is_empty() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let roots: Vec<PathBuf> = entries.into_iter().map(|e| e.stream_root).collect();
            self.release_streams(&roots);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let pairs: Vec<(PathBuf, RecursiveMode)> =
                entries.into_iter().map(|e| (e.canonical, e.mode)).collect();
            self.decrement_refs(&pairs);
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn decrement_refs(&self, removed: &[(PathBuf, RecursiveMode)]) {
        let mut refs = self.refs.lock();
        for (canonical, mode) in removed {
            if let Some(entry) = refs.get_mut(canonical) {
                entry.dec(*mode);
                if entry.effective_mode().is_none() {
                    refs.remove(canonical);
                }
            }
        }
        let _ = self.reconcile_raw(&refs);
    }
}

/// Drop-in `notify::Watcher` backed by a single process-wide `RecommendedWatcher`.
pub struct SharedNativeWatcher {
    hub: &'static Arc<SharedHubInner>,
    id: u64,
    sub: Arc<Subscriber>,
}

impl NotifyWatcher for SharedNativeWatcher {
    fn new<F: EventHandler>(event_handler: F, _config: notify::Config) -> notify::Result<Self> {
        let hub = SharedHubInner::global()?;
        let (id, sub) = hub.subscribe(event_handler);
        Ok(Self { hub, id, sub })
    }

    fn watch(&mut self, path: &Path, recursive_mode: RecursiveMode) -> notify::Result<()> {
        self.hub.watch_path(&self.sub, path, recursive_mode)
    }

    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        self.hub.unwatch_path(&self.sub, path)
    }

    fn kind() -> WatcherKind {
        RecommendedWatcher::kind()
    }
}

impl Drop for SharedNativeWatcher {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id, &self.sub);
    }
}

/// Convenience drop-in replacement for [`notify::recommended_watcher`] that shares the process-wide
/// native watcher stream instead of spawning a new OS file-watcher loop thread per caller.
pub fn shared_watcher<F: EventHandler>(event_handler: F) -> notify::Result<SharedNativeWatcher> {
    SharedNativeWatcher::new(event_handler, notify::Config::default())
}

// ============================================================================
// 2. Shared Debounce / Dispatch Thread (`thoughtworks-fs-watch`, 1 thread total)
// ============================================================================

/// Task scheduled on the process-wide `thoughtworks-fs-watch` thread.
pub(crate) trait WatchTask: Send + Sync {
    /// Returns the next instant this task wants `run_ready` invoked, or `None` if idle.
    fn next_deadline(&self) -> Option<Instant>;
    /// Runs any ready work (debounced batch flush or deferred startup watches).
    fn run_ready(&self, now: Instant);
}

struct RegisteredTask {
    task: Arc<dyn WatchTask>,
    stopped: Arc<AtomicBool>,
    in_flight: Arc<(Mutex<bool>, Condvar)>,
}

struct DispatcherState {
    tasks: HashMap<u64, RegisteredTask>,
    dirty: bool,
}

pub(crate) struct SharedWatchDispatcher {
    state: Mutex<DispatcherState>,
    wake: Condvar,
    next_id: AtomicU64,
}

impl SharedWatchDispatcher {
    pub(crate) fn global() -> &'static Arc<Self> {
        static DISPATCHER: OnceLock<Arc<SharedWatchDispatcher>> = OnceLock::new();
        DISPATCHER.get_or_init(|| {
            let dispatcher = Arc::new(Self {
                state: Mutex::new(DispatcherState { tasks: HashMap::new(), dirty: false }),
                wake: Condvar::new(),
                next_id: AtomicU64::new(1),
            });
            let bg = Arc::clone(&dispatcher);
            std::thread::Builder::new()
                .name("thoughtworks-fs-watch".into())
                .spawn(move || bg.run_loop())
                .expect("cannot start shared file watcher dispatcher thread");
            dispatcher
        })
    }

    pub(crate) fn register(&self, task: Arc<dyn WatchTask>) -> WatchTaskHandle {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let stopped = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new((Mutex::new(false), Condvar::new()));
        {
            let mut st = self.state.lock();
            st.tasks.insert(
                id,
                RegisteredTask {
                    task,
                    stopped: Arc::clone(&stopped),
                    in_flight: Arc::clone(&in_flight),
                },
            );
            st.dirty = true;
            self.wake.notify_one();
        }
        WatchTaskHandle { id, stopped, in_flight }
    }

    pub(crate) fn notify(&self) {
        let mut st = self.state.lock();
        st.dirty = true;
        self.wake.notify_one();
    }

    fn run_loop(&self) {
        loop {
            let due_tasks: Vec<(Arc<dyn WatchTask>, Arc<AtomicBool>, Arc<(Mutex<bool>, Condvar)>)> = {
                let mut st = self.state.lock();
                loop {
                    st.dirty = false;
                    let now = Instant::now();
                    let mut ready = Vec::new();
                    let mut earliest: Option<Instant> = None;

                    for entry in st.tasks.values() {
                        if entry.stopped.load(Ordering::SeqCst) {
                            continue;
                        }
                        if let Some(deadline) = entry.task.next_deadline() {
                            if deadline <= now {
                                ready.push((
                                    Arc::clone(&entry.task),
                                    Arc::clone(&entry.stopped),
                                    Arc::clone(&entry.in_flight),
                                ));
                            } else {
                                earliest = Some(match earliest {
                                    Some(prev) => prev.min(deadline),
                                    None => deadline,
                                });
                            }
                        }
                    }

                    if !ready.is_empty() {
                        // Mark all chosen tasks in-flight BEFORE releasing `state` lock so a
                        // concurrent `WatchTaskHandle::drop` always waits for completion.
                        for (_, _, inflight) in &ready {
                            *inflight.0.lock() = true;
                        }
                        break ready;
                    }

                    if st.dirty {
                        continue;
                    }
                    match earliest {
                        Some(deadline) => {
                            let wait = deadline.saturating_duration_since(Instant::now());
                            if !wait.is_zero() {
                                self.wake.wait_for(&mut st, wait);
                            }
                        }
                        None => {
                            self.wake.wait(&mut st);
                        }
                    }
                }
            };

            let now = Instant::now();
            for (task, stopped, inflight) in due_tasks {
                if !stopped.load(Ordering::SeqCst) {
                    task.run_ready(now);
                }
                let mut busy = inflight.0.lock();
                *busy = false;
                inflight.1.notify_all();
            }
        }
    }
}

pub(crate) struct WatchTaskHandle {
    id: u64,
    stopped: Arc<AtomicBool>,
    in_flight: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for WatchTaskHandle {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let dispatcher = SharedWatchDispatcher::global();
        {
            let mut st = dispatcher.state.lock();
            st.tasks.remove(&self.id);
            st.dirty = true;
            dispatcher.wake.notify_one();
        }
        // Wait for any already-running callback for this task to finish so drop guarantees no
        // further callbacks run after the handle is dropped.
        let mut busy = self.in_flight.0.lock();
        while *busy {
            self.in_flight.1.wait(&mut busy);
        }
    }
}

// ============================================================================
// 3. Public Reusable Shared Debouncer (for ide-vcs, ide-db, etc.)
// ============================================================================

struct DebouncerState<T> {
    items: Vec<T>,
    first: Option<Instant>,
    last: Option<Instant>,
}

struct DebouncerTask<T: Send + 'static> {
    quiet: Duration,
    max_wait: Option<Duration>,
    state: Mutex<DebouncerState<T>>,
    on_flush: Mutex<Box<dyn FnMut(Vec<T>) + Send>>,
}

impl<T: Send + 'static> WatchTask for DebouncerTask<T> {
    fn next_deadline(&self) -> Option<Instant> {
        let st = self.state.lock();
        let last = st.last?;
        let quiet_at = last + self.quiet;
        match (self.max_wait, st.first) {
            (Some(max), Some(first)) => Some(quiet_at.min(first + max)),
            _ => Some(quiet_at),
        }
    }

    fn run_ready(&self, now: Instant) {
        let batch = {
            let mut st = self.state.lock();
            let Some(last) = st.last else { return };
            let quiet_at = last + self.quiet;
            let deadline = match (self.max_wait, st.first) {
                (Some(max), Some(first)) => quiet_at.min(first + max),
                _ => quiet_at,
            };
            if now < deadline {
                return;
            }
            st.first = None;
            st.last = None;
            std::mem::take(&mut st.items)
        };
        if !batch.is_empty() {
            (self.on_flush.lock())(batch);
        }
    }
}

/// Coalesces pushed items over a quiet window (with optional max wait) and flushes them on the
/// shared `thoughtworks-fs-watch` thread instead of spawning a per-instance OS thread.
pub struct SharedDebouncer<T: Send + 'static> {
    task: Arc<DebouncerTask<T>>,
    _handle: WatchTaskHandle,
}

impl<T: Send + 'static> SharedDebouncer<T> {
    pub fn new(
        quiet: Duration,
        max_wait: Option<Duration>,
        on_flush: impl FnMut(Vec<T>) + Send + 'static,
    ) -> Self {
        let task = Arc::new(DebouncerTask {
            quiet,
            max_wait,
            state: Mutex::new(DebouncerState { items: Vec::new(), first: None, last: None }),
            on_flush: Mutex::new(Box::new(on_flush)),
        });
        let handle = SharedWatchDispatcher::global().register(Arc::clone(&task) as Arc<dyn WatchTask>);
        Self { task, _handle: handle }
    }

    /// Returns a cloneable sender handle that pushes items into this debouncer without keeping
    /// the debouncer alive past its drop.
    pub fn sender(&self) -> SharedDebouncerSender<T> {
        SharedDebouncerSender { task: Arc::downgrade(&self.task) }
    }
}

pub struct SharedDebouncerSender<T: Send + 'static> {
    task: std::sync::Weak<DebouncerTask<T>>,
}

impl<T: Send + 'static> Clone for SharedDebouncerSender<T> {
    fn clone(&self) -> Self {
        Self { task: self.task.clone() }
    }
}

impl<T: Send + 'static> SharedDebouncerSender<T> {
    pub fn push(&self, item: T) {
        let Some(task) = self.task.upgrade() else { return };
        let now = Instant::now();
        {
            let mut st = task.state.lock();
            st.first.get_or_insert(now);
            st.last = Some(now);
            st.items.push(item);
        }
        SharedWatchDispatcher::global().notify();
    }
}
