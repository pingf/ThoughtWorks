//! The IDE backend without a UI toolkit: open projects per window, terminals,
//! processes, settings and the remote services. The desktop shell (`src-tauri`)
//! wraps one [`Host`] and adds windows and menus; `thoughtworks-server`
//! runs one on a remote machine and serves it over JSON-RPC ([`rpc`]).

pub mod agent_secrets;
pub mod automations;
pub mod catalogue;
pub mod clients;
pub(crate) mod clone;
#[cfg(unix)]
pub mod daemon;
pub mod data_dirs;
pub mod devcontainer;
pub mod diagnostics_store;
mod direnv;
pub mod environment;
mod formatter;
mod gateway;
pub mod github_auth;
mod host;
mod java_runtime;
mod kotlin_bridge;
pub mod mcp;
pub mod menu;
pub mod notebook;
pub mod ops;
#[cfg(unix)]
pub mod phones;
mod phpstan;
pub mod plugins;
mod project;
mod proxy;
mod python_move;
mod python_signature;
pub mod relay;
mod requests;
pub mod reverie;
pub use ide_reverie::tiers as reverie_tiers;
pub mod rpc;
pub mod settings_webdav;
pub mod shell_env;
mod shutdown;
pub(crate) mod singleflight;
pub mod storage_gc;
pub mod svn;
pub mod swarm_machines;
mod swiftlint;
pub mod trust;
mod ts_code_style;
mod tsc_watch;
mod views;
pub mod web_server;
mod xcode_env;

pub use host::{Host, HostConfig, McpHttpEndpointInfo, SinkFactory};
pub use project::{Project, RESTRICTED_MODE, history_retention};
pub use views::ProjectViews;
pub(crate) use shutdown::DetachedClose;

#[allow(unused_imports)]
pub(crate) use ide_core::{CancellationToken, IdeError, IdeResult, RequestId, SharedSink};

/// `projects` without the repeats of a project shown in several windows.
pub(crate) fn unique(projects: impl Iterator<Item = std::sync::Arc<Project>>) -> Vec<std::sync::Arc<Project>> {
    let mut out: Vec<std::sync::Arc<Project>> = Vec::new();
    for project in projects {
        if !out.iter().any(|p| std::sync::Arc::ptr_eq(p, &project)) {
            out.push(project);
        }
    }
    out
}

impl Host {
    /// The windows that have a project open.
    pub fn windows(&self) -> Vec<String> {
        self.projects.read().keys().cloned().collect()
    }
}
