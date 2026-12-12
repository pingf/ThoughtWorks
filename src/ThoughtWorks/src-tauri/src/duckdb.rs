//! Where the shipped DuckDB extensions are (plans/4.md §7.3).

use std::path::PathBuf;
use tauri::{AppHandle, Manager};

/// `<resources>/duckdb/extensions` of the installed app. A debug build runs from the
/// checkout, where `scripts/duckdb/fetch-extensions.ts` put them under `src-tauri/resources`.
pub fn extension_dir(app: &AppHandle) -> Option<PathBuf> {
    let bundled = app.path().resource_dir().ok().map(|d| d.join("duckdb/extensions")).filter(|d| d.is_dir());
    #[cfg(debug_assertions)]
    let checkout =
        Some(PathBuf::from(env!("THOUGHTWORKS_WORKTREE_ROOT")).join("src-tauri/resources/duckdb/extensions"))
            .filter(|d| d.is_dir());
    #[cfg(not(debug_assertions))]
    let checkout: Option<PathBuf> = None;
    let dir = bundled.or(checkout);
    if dir.is_none() {
        tracing::warn!("DuckDB extensions not found: run scripts/duckdb/fetch-extensions.ts");
    }
    dir
}
