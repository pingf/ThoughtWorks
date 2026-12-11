//! Host-side MCP state, service lifecycle, background projects, and pluggable registry hook.
//!
//! The built-in MCP tool implementations themselves live in the standalone `ide-host-mcp` crate,
//! which registers its [`McpRegistryProvider`] via [`install_registry_provider`] at startup.

pub mod background;
pub mod reports;
pub mod requests;
pub mod run;
pub mod service;

pub use background::{BackgroundProjects, McpBackgroundHold, McpBackgroundProject};
pub use reports::{
    FileProblems, FocusedEditor, Reports, mcp_report_problems, mcp_set_focused_editor, mcp_set_open_editors,
};
pub use requests::Requests;
pub use run::agent::{AGENT_PARAM, AgentRun, AgentRuns, NAME_PREFIX, SHELL_PARAM, TARGET_PARAM};
pub use service::{McpServerStatus, McpService};

use crate::Host;
use ide_core::{CancellationToken, IdeError, IdeResult};
use ide_mcp::{ToolCallError, ToolRegistry};
use parking_lot::RwLock;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

/// The argument that names the project a call is for; the server routes the call by it.
pub const PROJECT_PATH: &str = "projectPath";

pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            p => out.push(p.as_os_str()),
        }
    }
    out
}

/// Resolve existing ancestors too, so symlinks cannot escape the project.
pub fn resolve_inside(root: &Path, raw: &str) -> IdeResult<PathBuf> {
    let path = if raw.starts_with("file://") {
        ide_lsp::uri_to_path(raw).ok_or_else(|| IdeError::invalid("invalid file URL"))?
    } else {
        PathBuf::from(raw)
    };
    let path = if path.is_absolute() { path } else { root.join(path) };
    if path.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(".git")) {
        return Err(IdeError::invalid("VCS metadata cannot be changed"));
    }
    let path = normalize(&path);
    let ancestor =
        path.ancestors().find(|p| p.exists()).ok_or_else(|| IdeError::invalid("path has no existing parent"))?;
    let mut real = dunce::canonicalize(ancestor)?;
    let suffix = path.strip_prefix(ancestor).map_err(|e| IdeError::invalid(e.to_string()))?;
    if !suffix.as_os_str().is_empty() {
        real.push(suffix);
    }
    let root = dunce::canonicalize(root)?;
    if !real.starts_with(&root) {
        return Err(IdeError::invalid(
            "path is outside the project: these tools change files inside it only; ask the user before touching anything outside it",
        ));
    }
    if real
        .strip_prefix(&root)
        .unwrap()
        .components()
        .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(".git"))
    {
        return Err(IdeError::invalid("VCS metadata cannot be changed"));
    }
    Ok(real)
}

pub fn ensure_inside(root: &Path, path: &Path) -> IdeResult<()> {
    resolve_inside(root, &path.to_string_lossy()).map(|_| ())
}

/// The tools turned off in Settings › Exposed IDE Tools (the IDE's own settings, never a project's).
pub fn disabled_tools(host: &Host) -> Vec<String> {
    host.global_settings.effective().mcp_server.disabled_tools
}

/// Factory installed by `ide-host-mcp` providing the live [`ToolRegistry`] and built-in tool metadata.
pub trait McpRegistryProvider: Send + Sync + 'static {
    fn registry(&self, host: Arc<Host>) -> Arc<dyn ToolRegistry>;
    fn builtin_tool_metadata(&self) -> Vec<ide_mcp::Tool>;
    fn list_tools_for_window(&self, host: &Host, window: &str) -> Vec<ide_mcp::Tool>;
    fn list_grouped_tools_for_window(&self, host: &Host, window: &str) -> Vec<(&'static str, ide_mcp::Tool)> {
        self.list_tools_for_window(host, window).into_iter().map(|t| ("IDE", t)).collect()
    }
}

static REGISTRY_PROVIDER: LazyLock<RwLock<Option<Arc<dyn McpRegistryProvider>>>> = LazyLock::new(RwLock::default);

/// Installs the [`McpRegistryProvider`] (called once by `ide_host_mcp::install()`).
pub fn install_registry_provider(provider: Arc<dyn McpRegistryProvider>) {
    *REGISTRY_PROVIDER.write() = Some(provider);
}

/// Builds a [`ToolRegistry`] for `host` using the installed provider, or an empty fallback when
/// running without `ide-host-mcp` (e.g. isolated `ide-host` unit tests).
pub fn build_registry(host: Arc<Host>) -> Arc<dyn ToolRegistry> {
    if let Some(provider) = REGISTRY_PROVIDER.read().as_ref() {
        return provider.registry(host);
    }
    Arc::new(EmptyRegistry)
}

/// Returns the metadata for all built-in IDE MCP tools exposed by the installed provider.
pub fn builtin_tool_metadata() -> Vec<ide_mcp::Tool> {
    REGISTRY_PROVIDER
        .read()
        .as_ref()
        .map(|provider| provider.builtin_tool_metadata())
        .unwrap_or_default()
}

/// Lists the built-in IDE and plugin-contributed MCP tools visible to `window`, by group, the
/// ones turned off in the settings included.
pub(crate) fn list_tools_for_window(host: &Host, window: &str) -> Vec<(&'static str, ide_mcp::Tool)> {
    REGISTRY_PROVIDER
        .read()
        .as_ref()
        .map(|provider| provider.list_grouped_tools_for_window(host, window))
        .unwrap_or_default()
}

struct EmptyRegistry;

impl ToolRegistry for EmptyRegistry {
    fn projects(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn tools(&self, _project: &Path) -> Result<Vec<ide_mcp::Tool>, String> {
        Ok(Vec::new())
    }
    fn call(
        &self,
        _project: &Path,
        name: &str,
        _arguments: &str,
        _cancel: CancellationToken,
    ) -> Result<String, ToolCallError> {
        Err(ToolCallError::UnknownTool(format!("unknown tool: {name}")))
    }
}

/// The projects attached to the one at `root` that the user trusts (each is trusted on its own).
pub fn trusted_attachments(trust: &crate::trust::TrustStore, root: &Path) -> Vec<PathBuf> {
    attached_projects(root).into_iter().filter(|p| trust.trusted(p).unwrap_or(false)).collect()
}

/// The projects attached to the one at `root` (its workspace members), `root` itself left out.
pub fn attached_projects(root: &Path) -> Vec<PathBuf> {
    ide_workspace::workspace::Workspace::load(root)
        .ok()
        .flatten()
        .map(|w| w.projects.into_iter().filter(|p| p != root).collect())
        .unwrap_or_default()
}
