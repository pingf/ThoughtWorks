use crate::TaskFile;
use ide_store::sessions::SessionsRepo;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

const INACTIVE_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1_000.0;

pub(crate) const EXPIRED: &str = "File rollback is unavailable because this checkpoint expired.";

/// Every open manager holds a shared lease. Only the first opener can sweep, before
/// it publishes any tasks, and keeps an exclusive lease until the sweep has finished.
pub(super) struct StoreLease {
    lock: File,
    exclusive: bool,
}

impl StoreLease {
    pub(super) fn open(store: &Path) -> io::Result<Self> {
        let mut lock_name = store.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_os_string();
        lock_name.push(".checkpoint-retention.lock");
        let lock_path = store.with_file_name(lock_name);
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(lock_path)?;
        let exclusive = match lock.try_lock() {
            Ok(()) => true,
            Err(TryLockError::WouldBlock) => {
                lock.lock_shared()?;
                false
            }
            Err(TryLockError::Error(error)) => return Err(error),
        };
        Ok(Self { lock, exclusive })
    }

    pub(super) fn can_sweep(&self) -> bool {
        self.exclusive
    }

    pub(super) fn finish_sweep(&mut self) -> io::Result<()> {
        if self.exclusive {
            self.lock.unlock()?;
            self.lock.lock_shared()?;
            self.exclusive = false;
        }
        Ok(())
    }
}

/// A task header read from the sessions store (ThoughtWorks keeps tasks in DuckDB, not JSON files).
pub(super) struct SavedTask {
    pub file: TaskFile,
    pub has_entries: bool,
    /// The stored metadata document, rewritten when checkpoints expire.
    pub metadata: Value,
}

pub(super) fn sweep(
    store: &Path,
    sessions: &SessionsRepo,
    tasks: &mut [SavedTask],
    all_readable: bool,
    externally_live: &HashSet<String>,
    now: f64,
) {
    // A fork's saved baseline can belong to its source, even if both tasks are archived.
    let fork_baselines: HashSet<_> = tasks
        .iter()
        .filter_map(|task| {
            let saved = task.file.saved.as_ref()?;
            (saved != &format!("{}.before", task.file.task.id)).then(|| saved.clone())
        })
        .collect();

    for task in tasks {
        let id = &task.file.task.id;
        let snapshot = &task.file.task;
        // Restart has cleared the stale runtime state of tasks that have no live worker.
        if !valid_id(id)
            || externally_live.contains(id)
            || !snapshot.queue.is_empty()
            || now - snapshot.updated_ms <= INACTIVE_MS
        {
            continue;
        }

        let own_baseline = format!("{id}.before");
        let baseline = store.join(&own_baseline);
        let turns = store.join(format!("{id}.turn"));
        let prune_baseline = all_readable
            && task.file.saved.as_deref() == Some(&own_baseline)
            && !fork_baselines.contains(&own_baseline)
            && is_directory(&baseline);
        let prune_turns = is_directory(&turns);
        if !prune_baseline && !prune_turns {
            continue;
        }

        match mark_expired(sessions, task, prune_baseline, prune_turns) {
            Ok(()) => {
                if prune_baseline {
                    remove(&baseline);
                }
                if prune_turns {
                    remove(&turns);
                }
            }
            Err(error) => tracing::warn!("expiring agent checkpoints for {}: {error}", task.file.task.id),
        }
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|metadata| metadata.is_dir())
}

fn remove(path: &Path) {
    if let Err(error) = fs::remove_dir_all(path) {
        tracing::warn!("removing expired agent checkpoints {}: {error}", path.display());
    }
}

/// Commit the unavailable state first. A failed or interrupted deletion can then retry
/// next time without advertising a restore whose files might already be gone.
fn mark_expired(sessions: &SessionsRepo, task: &mut SavedTask, baseline: bool, turns: bool) -> Result<(), String> {
    let id = task.file.task.id.clone();
    let mut expired = task.file.task.expired_checkpoints.as_deref().cloned().unwrap_or_default();
    expired.baseline |= baseline;
    // Only tasks inactive for 30 days whose checkpoint folders are still there get here, once.
    let count = if task.has_entries {
        let row = sessions.load_task(&id).map_err(|error| error.to_string())?.ok_or("missing task")?;
        row.entries
            .iter()
            .filter(|entry| {
                entry.session_ord == 0
                    && entry.kind == "user"
                    && entry.payload.get("steered").and_then(Value::as_bool) != Some(true)
            })
            .count()
    } else {
        0
    };
    let count = u32::try_from(count).map_err(|error| error.to_string())?;
    // The task baseline is the first turn's fallback when it has no separate snapshot.
    expired.turns = expired.turns.max(if turns { count } else { count.min(1) });
    let header = task.metadata.get_mut("task").and_then(Value::as_object_mut).ok_or("missing task header")?;
    header.insert("expiredCheckpoints".into(), serde_json::to_value(&expired).map_err(|error| error.to_string())?);
    sessions.save_metadata(&id, task.file.task.updated_ms, &task.metadata).map_err(|error| error.to_string())?;
    task.file.task.expired_checkpoints = Some(Box::new(expired));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_manager_blocks_the_next_sweep_until_it_closes() {
        let store = tempfile::tempdir().unwrap();
        let path = store.path().join("store");
        let mut first = StoreLease::open(&path).unwrap();
        assert!(!path.exists());
        assert!(first.can_sweep());
        first.finish_sweep().unwrap();
        let second = StoreLease::open(&path).unwrap();
        assert!(!second.can_sweep());
        drop(first);
        drop(second);
        assert!(StoreLease::open(&path).unwrap().can_sweep());
    }
}
