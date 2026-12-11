//! Embedded DuckDB 2.x store (plans/4.md §3, §7.1).
//!
//! One [`Store`] per database file per process, shared by every window (DuckDB allows
//! one read-write process per file). The connection is opened with extension
//! auto-install / auto-load off, loads the shipped `fts` / `vss` files from
//! [`set_extension_dir`], then turns external access off and locks the configuration, so
//! no SQL can download an extension or read files later.
//!
//! Files:
//! - `<data>/thoughtworks.duckdb`: global settings, configuration documents (custom
//!   agents, language overrides, global data sources), app / UI state, gateway usage;
//! - `<project>/.thoughtworks/project.duckdb`: the project's settings layer, run
//!   configurations and data sources (git-ignored; shared through `project.export.json`);
//! - `<data>/wiki.duckdb`: the LLM Wiki and its search index (loads `fts` / `vss`).
//!
//! The repositories are the only code that writes SQL; other crates use their typed methods.

mod engine;
mod error;
pub mod agent_context;
pub mod histories;
pub mod inspector;
pub mod kv;
pub mod legacy;
pub mod local_history;
pub mod memory;
pub mod plugin;
pub mod sessions;
pub mod settings;
pub mod usage;
pub mod wiki;

pub use engine::{
    DEFAULT_CONCURRENCY, DUCKDB_VERSION, Extensions, MAX_CONCURRENCY, MIN_CONCURRENCY, Store, StoreInfo,
    clamp_concurrency, concurrency, extension_dir, extension_platform, set_concurrency, set_extension_dir,
    set_temp_dir, temp_dir,
};
pub use error::{StoreError, StoreResult};
pub use legacy::{app_store, memory_store, project_key, project_store, register_app_dirs};

use std::path::Path;

/// File name of the app database in the data directory.
pub const APP_DB: &str = "thoughtworks.duckdb";
/// File name of a project's database in its `.thoughtworks` folder.
pub const PROJECT_DB: &str = "project.duckdb";
/// File name of the knowledge base database in the data directory.
pub const WIKI_DB: &str = "wiki.duckdb";
/// File name of the unified cross-window agent context vector database in the data directory.
pub const AGENT_CONTEXT_DB: &str = agent_context::AGENT_CONTEXT_DB;
/// File name of the dedicated tiered shared memory database in the data directory.
pub const MEMORY_DB: &str = memory::MEMORY_DB;

/// The app database's schema, oldest first. Append only; never edit a released entry.
pub const APP_MIGRATIONS: &[(i64, &str)] = &[
    (1, kv::MIGRATIONS[0].1),
    (2, settings::MIGRATIONS[0].1),
    (3, usage::MIGRATIONS[0].1),
    (5, histories::MIGRATIONS[0].1),
    (6, plugin::MIGRATIONS[0].1),
    (7, sessions::MIGRATIONS[0].1),
    (8, local_history::MIGRATIONS[0].1),
    (9, usage::MIGRATIONS[1].1),
    (10, memory::MIGRATIONS[0].1),
    (11, sessions::MIGRATIONS[1].1),
    (12, memory::MIGRATIONS[1].1),
    (
        13,
        "DROP INDEX IF EXISTS idx_memory_lineage_parent;\n\
         DROP INDEX IF EXISTS idx_memory_lineage_child;\n\
         DROP INDEX IF EXISTS idx_agent_memory_tier;\n\
         DROP INDEX IF EXISTS idx_agent_memory_updated;\n\
         DROP INDEX IF EXISTS idx_agent_memory_author;\n\
         DROP TABLE IF EXISTS memory_lineage;\n\
         DROP TABLE IF EXISTS memory_state;\n\
         DROP TABLE IF EXISTS agent_memory;\n",
    ),
    (14, sessions::MIGRATIONS[2].1),
];

/// The knowledge base's schema, oldest first.
pub const WIKI_MIGRATIONS: &[(i64, &str)] = wiki::MIGRATIONS;

/// The dedicated tiered shared memory database's schema, oldest first.
pub const MEMORY_MIGRATIONS: &[(i64, &str)] = memory::MIGRATIONS;

/// The app (or project) database file at `path`, shared by every caller in this process.
pub fn open_app(path: &Path) -> StoreResult<Store> {
    Store::open(path, APP_MIGRATIONS, false)
}

/// `<data>/wiki.duckdb`, with the shipped `fts` / `vss` extensions loaded.
pub fn open_wiki(data_dir: &Path) -> StoreResult<Store> {
    Store::open(&data_dir.join(WIKI_DB), WIKI_MIGRATIONS, true)
}

/// `<data>/agent-context.duckdb`, shared across all windows with `fts` / `vss` extensions loaded.
pub fn open_agent_context(data_dir: &Path) -> StoreResult<Store> {
    Store::open(&data_dir.join(AGENT_CONTEXT_DB), agent_context::MIGRATIONS, true)
}

/// `<data>/memory.duckdb`, dedicated tiered shared memory store with `fts` / `vss` extensions loaded.
pub fn open_memory(data_dir: &Path) -> StoreResult<Store> {
    Store::open(&data_dir.join(MEMORY_DB), MEMORY_MIGRATIONS, true)
}

/// An in-memory app database (tests, the fallback when the file cannot be opened).
pub fn memory_app() -> Store {
    Store::memory(APP_MIGRATIONS, false).expect("in-memory DuckDB")
}

/// An in-memory knowledge base.
pub fn memory_wiki() -> Store {
    Store::memory(WIKI_MIGRATIONS, true).expect("in-memory DuckDB")
}

/// An in-memory unified agent context store (tests and fallback).
pub fn memory_agent_context() -> Store {
    Store::memory(agent_context::MIGRATIONS, true).expect("in-memory DuckDB")
}

/// An in-memory tiered shared memory store (tests and fallback).
pub fn memory_shared() -> Store {
    Store::memory(MEMORY_MIGRATIONS, true).expect("in-memory DuckDB")
}
