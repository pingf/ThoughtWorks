//! Shared by the integration tests (each declares `mod common;`).

use ide_host::HostConfig;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A host under `base`: `config`, `data` and `data` again for the machine-local directory,
/// built-in languages, no grammars, a sink that drops events, the window as its own owner, the
/// current tokio runtime and no project environment. Override fields with
/// `HostConfig { sink_for: .., ..common::host_config(base) }`. Call it inside a runtime.
#[allow(dead_code)]
pub fn host_config(base: &Path) -> HostConfig {
    HostConfig {
        config_dir: base.join("config"),
        data_dir: base.join("data"),
        local_data_dir: base.join("data"),
        languages: Arc::new(ide_language::LanguageRegistry::load(None).unwrap()),
        syntax: Arc::default(),
        sink_for: Box::new(|_| Arc::new(ide_core::NullSink)),
        owner: |w| w,
        runtime: tokio::runtime::Handle::current(),
        project_environment: false,
    }
}

/// Locates the `thoughtworks-server` binary built by `ide-server` in the workspace target dir.
#[allow(dead_code)]
pub fn server_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("CARGO_BIN_EXE_thoughtworks-server") {
        return PathBuf::from(bin);
    }
    let exe = std::env::current_exe().expect("current_exe");
    let target_dir = exe
        .parent()
        .and_then(|p| if p.ends_with("deps") { p.parent() } else { Some(p) })
        .expect("target dir");
    target_dir.join(format!("thoughtworks-server{}", std::env::consts::EXE_SUFFIX))
}

/// Held by a test for as long as it uses the process-wide editor plugin host.
#[allow(dead_code)]
pub struct EditorProvidersGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

/// `set_editor_providers` is process-wide: tests that set it must not overlap under `cargo test`,
/// which runs them as threads of one process (nextest gives each test its own process). The guard
/// is held across `.await`s on purpose: it is the whole point. Tests that only read the host (plugin
/// lookups in `ops/lsp.rs`, formatters, plugin diagnostics) do not take it; nothing depends on that
/// today.
#[allow(dead_code)]
pub fn editor_providers_guard() -> EditorProvidersGuard {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    EditorProvidersGuard(LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}
