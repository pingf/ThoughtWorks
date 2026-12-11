//! Cross-project cache/history TTL cleanup and periodic DuckDB maintenance.
//!
//! Keeps `<data_dir>` and `<local_data_dir>` bounded without touching authoritative user data
//! (settings, active sessions, wiki, shared memory, secrets, or automations).

use std::path::Path;
use std::time::{Duration, SystemTime};

/// Rebuildable code index cache TTL for projects that have not been opened recently.
pub const INDEX_TTL: Duration = Duration::from_secs(30 * 86_400);
/// Rebuildable Git log `commits.redb` cache TTL.
pub const GIT_LOG_CACHE_TTL: Duration = Duration::from_secs(30 * 86_400);
/// Local History TTL when the project's `project-root` path no longer exists on disk.
pub const ORPHAN_HISTORY_TTL: Duration = Duration::from_secs(7 * 86_400);
/// Local History TTL for completely dormant projects (regardless of whether the folder still exists).
pub const STALE_HISTORY_TTL: Duration = Duration::from_secs(30 * 86_400);
/// Marketplace index cache TTL (refetched on demand).
pub const MARKET_INDEX_TTL: Duration = Duration::from_secs(14 * 86_400);
/// Retired `legacy/settings.toml` backup TTL once `thoughtworks.duckdb` is present.
pub const LEGACY_SETTINGS_TTL: Duration = Duration::from_secs(30 * 86_400);
/// Stale `.duckdb.bak-*` / `.duckdb.pre-compact-*` / `.duckdb.compact-*` artifact TTL.
pub const DUCKDB_ARTIFACT_TTL: Duration = Duration::from_secs(7 * 86_400);

/// WAL threshold for background startup checkpointing (2 MiB).
pub const STARTUP_WAL_CHECKPOINT_BYTES: u64 = 2 * 1024 * 1024;
/// WAL threshold for clean-exit checkpointing (1 MiB).
pub const EXIT_WAL_CHECKPOINT_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub removed_index_dirs: usize,
    pub removed_git_log_dirs: usize,
    pub removed_history_dirs: usize,
    pub removed_cache_files: usize,
    pub removed_duckdb_artifacts: usize,
}

impl SweepReport {
    pub fn total_removed(&self) -> usize {
        self.removed_index_dirs
            + self.removed_git_log_dirs
            + self.removed_history_dirs
            + self.removed_cache_files
            + self.removed_duckdb_artifacts
    }
}

/// Returns the newest modification timestamp of `dir` and its entries (up to `max_depth`).
fn newest_mtime(dir: &Path, max_depth: usize) -> Option<SystemTime> {
    let mut newest = std::fs::symlink_metadata(dir).ok()?.modified().ok()?;
    if max_depth == 0 {
        return Some(newest);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Some(newest);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if let Ok(modified) = meta.modified()
            && modified > newest
        {
            newest = modified;
        }
        if meta.is_dir()
            && max_depth > 1
            && let Some(sub) = newest_mtime(&path, max_depth - 1)
            && sub > newest
        {
            newest = sub;
        }
    }
    Some(newest)
}

fn is_older_than(modified: SystemTime, now: SystemTime, ttl: Duration) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > ttl)
}

fn sweep_ttl_subdirs(root: &Path, ttl: Duration, max_depth: usize, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        if let Some(mtime) = newest_mtime(&path, max_depth)
            && is_older_than(mtime, now, ttl)
            && std::fs::remove_dir_all(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

fn sweep_history_dirs(history_root: &Path, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(history_root) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        // `history/<project_key>/blobs/<2hex>/<hash>` has depth 3.
        let Some(mtime) = newest_mtime(&path, 3) else {
            continue;
        };
        let root_missing = std::fs::read_to_string(path.join("project-root"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .is_some_and(|project_path| !Path::new(&project_path).exists());
        let ttl = if root_missing { ORPHAN_HISTORY_TTL } else { STALE_HISTORY_TTL };
        if is_older_than(mtime, now, ttl) && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn is_stale_duckdb_artifact(name: &str) -> bool {
    name.contains(".duckdb.bak-") || name.contains(".duckdb.pre-compact-") || name.contains(".duckdb.compact-")
}

/// Sweeps expired rebuildable caches and orphaned per-project history directories.
pub fn sweep_stale_caches(data_dir: &Path, local_data_dir: &Path, now: SystemTime) -> SweepReport {
    let mut report = SweepReport {
        removed_index_dirs: sweep_ttl_subdirs(&local_data_dir.join("index"), INDEX_TTL, 1, now),
        removed_git_log_dirs: sweep_ttl_subdirs(&local_data_dir.join("cache/git-log"), GIT_LOG_CACHE_TTL, 1, now),
        removed_history_dirs: sweep_history_dirs(&data_dir.join("history"), now),
        removed_cache_files: 0,
        removed_duckdb_artifacts: 0,
    };

    // Expire cached plugin marketplace index (re-fetched on demand).
    let market_index = data_dir.join("plugins/market-index.json");
    if let Ok(meta) = std::fs::symlink_metadata(&market_index)
        && meta.is_file()
        && meta.modified().is_ok_and(|m| is_older_than(m, now, MARKET_INDEX_TTL))
        && std::fs::remove_file(&market_index).is_ok()
    {
        report.removed_cache_files += 1;
    }

    // Expire retired `legacy/settings.toml` once `thoughtworks.duckdb` is active.
    if data_dir.join(ide_store::APP_DB).is_file() {
        let legacy_dir = data_dir.join("legacy");
        let legacy_settings = legacy_dir.join("settings.toml");
        if let Ok(meta) = std::fs::symlink_metadata(&legacy_settings)
            && meta.is_file()
            && meta.modified().is_ok_and(|m| is_older_than(m, now, LEGACY_SETTINGS_TTL))
            && std::fs::remove_file(&legacy_settings).is_ok()
        {
            report.removed_cache_files += 1;
            let _ = std::fs::remove_dir(&legacy_dir);
        }
    }

    // Remove stale DuckDB backup/compaction leftovers older than 7 days.
    if let Ok(entries) = std::fs::read_dir(data_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_stale_duckdb_artifact(name) {
                continue;
            }
            if let Ok(meta) = std::fs::symlink_metadata(&path)
                && meta.is_file()
                && meta.modified().is_ok_and(|m| is_older_than(m, now, DUCKDB_ARTIFACT_TTL))
                && std::fs::remove_file(&path).is_ok()
            {
                report.removed_duckdb_artifacts += 1;
            }
        }
    }

    report
}

/// Runs startup cache GC + DuckDB snapshot pruning, WAL checkpointing, and opportunistic
/// non-forced compaction in a background thread.
pub fn run_startup_maintenance(config_dir: &Path, data_dir: &Path, local_data_dir: &Path) {
    let report = sweep_stale_caches(data_dir, local_data_dir, SystemTime::now());
    let app = ide_store::app_store(config_dir);
    let pruned_snapshots = ide_store::sessions::SessionsRepo::prune_stale_snapshots(&app).unwrap_or(0);
    app.checkpoint_if_wal_exceeds(STARTUP_WAL_CHECKPOINT_BYTES);
    let compacted = app.compact(false).ok().is_some_and(|o| o.compacted);
    if report.total_removed() > 0 || pruned_snapshots > 0 || compacted {
        tracing::info!(
            index_dirs = report.removed_index_dirs,
            git_log_dirs = report.removed_git_log_dirs,
            history_dirs = report.removed_history_dirs,
            cache_files = report.removed_cache_files,
            duckdb_artifacts = report.removed_duckdb_artifacts,
            pruned_snapshots,
            compacted,
            "completed startup storage maintenance"
        );
    }
}

/// Lightweight WAL checkpoint on clean application exit so `.wal` files are flushed promptly.
pub fn checkpoint_stores_on_exit(config_dir: &Path, agent_context: Option<&ide_store::Store>) {
    ide_store::app_store(config_dir).checkpoint_if_wal_exceeds(EXIT_WAL_CHECKPOINT_BYTES);
    if let Some(store) = agent_context {
        store.checkpoint_if_wal_exceeds(EXIT_WAL_CHECKPOINT_BYTES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweeps_expired_index_git_log_history_and_artifacts_while_preserving_fresh_data() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let local = tmp.path().join("local");

        // Fresh vs stale index dirs
        let stale_idx = local.join("index/old_proj");
        let fresh_idx = local.join("index/new_proj");
        std::fs::create_dir_all(&stale_idx).unwrap();
        std::fs::create_dir_all(&fresh_idx).unwrap();
        std::fs::write(stale_idx.join("index.redb"), b"old").unwrap();
        std::fs::write(fresh_idx.join("index.redb"), b"new").unwrap();

        // Stale git-log cache
        let stale_git = local.join("cache/git-log/repo1");
        std::fs::create_dir_all(&stale_git).unwrap();
        std::fs::write(stale_git.join("commits.redb"), b"old").unwrap();

        // Orphan history dir (project-root does not exist)
        let orphan_hist = data.join("history/dead_proj");
        std::fs::create_dir_all(orphan_hist.join("blobs/aa")).unwrap();
        std::fs::write(orphan_hist.join("project-root"), tmp.path().join("nonexistent-proj").to_string_lossy().as_bytes())
            .unwrap();
        std::fs::write(orphan_hist.join("blobs/aa/11"), b"blob").unwrap();

        // Live history dir (project-root exists, 10 days old -> must stay because < 30 days)
        let live_root = tmp.path().join("live-proj");
        std::fs::create_dir_all(&live_root).unwrap();
        let live_hist = data.join("history/live_proj");
        std::fs::create_dir_all(live_hist.join("blobs/bb")).unwrap();
        std::fs::write(live_hist.join("project-root"), live_root.to_string_lossy().as_bytes()).unwrap();
        std::fs::write(live_hist.join("blobs/bb/22"), b"blob").unwrap();

        // Market index, legacy settings + active duckdb, and stale duckdb backup artifact
        std::fs::create_dir_all(data.join("plugins")).unwrap();
        std::fs::create_dir_all(data.join("legacy")).unwrap();
        std::fs::write(data.join("thoughtworks.duckdb"), b"db").unwrap();
        std::fs::write(data.join("thoughtworks.duckdb.bak-12345"), b"bak").unwrap();
        std::fs::write(data.join("plugins/market-index.json"), b"{}").unwrap();
        std::fs::write(data.join("legacy/settings.toml"), b"k = 1").unwrap();

        // Simulate 10 days later first: orphan history (7d TTL) + duckdb artifact (7d TTL) should go,
        // while live history (30d TTL), index (30d TTL), git-log (30d TTL), market-index (14d), legacy (30d) stay.
        let plus_10d = SystemTime::now() + Duration::from_secs(10 * 86_400);
        let r1 = sweep_stale_caches(&data, &local, plus_10d);
        assert_eq!(r1.removed_history_dirs, 1);
        assert_eq!(r1.removed_duckdb_artifacts, 1);
        assert_eq!(r1.removed_index_dirs, 0);
        assert_eq!(r1.removed_git_log_dirs, 0);
        assert_eq!(r1.removed_cache_files, 0);
        assert!(!orphan_hist.exists());
        assert!(live_hist.exists());
        assert!(data.join("thoughtworks.duckdb").exists());
        assert!(!data.join("thoughtworks.duckdb.bak-12345").exists());

        // Simulate 35 days later: stale index, git-log, live dormant history, market-index, and legacy settings go.
        let plus_35d = SystemTime::now() + Duration::from_secs(35 * 86_400);
        let r2 = sweep_stale_caches(&data, &local, plus_35d);
        assert_eq!(r2.removed_index_dirs, 2);
        assert_eq!(r2.removed_git_log_dirs, 1);
        assert_eq!(r2.removed_history_dirs, 1);
        assert_eq!(r2.removed_cache_files, 2);
        assert!(data.join("thoughtworks.duckdb").exists(), "authoritative DB must never be removed");
    }
}
