//! Built-in IDE MCP tool implementations and [`Registry`] for ThoughtWorks.
//!
//! Call [`install`] once at startup (desktop shell or `thoughtworks-server`) to register this
//! crate's [`Registry`] and built-in tool metadata with `ide_host::mcp`.

mod agents;
mod automations;
mod check;
mod database;
mod database_readonly;
mod debug;
mod devcontainer;
mod edit;
mod editors;
mod files;
mod http;
#[cfg(target_os = "macos")]
mod macos_ui;
mod memory;
mod page;
mod plugins;
pub(crate) mod run;
mod search;
mod symbols;
pub(crate) mod tool;
mod util;
mod vcs;
mod wiki;

use ide_core::{CancellationToken, IdeError};
use ide_host::mcp::background;
use ide_host::mcp::{BackgroundProjects, McpRegistryProvider};
use ide_host::{Host, Project};
use ide_mcp::{ToolCallError, ToolRegistry};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Installs ThoughtWorks' built-in MCP tool registry provider into `ide_host::mcp`.
pub fn install() {
    ide_host::mcp::install_registry_provider(Arc::new(HostMcpProvider));
}

struct HostMcpProvider;

impl McpRegistryProvider for HostMcpProvider {
    fn registry(&self, host: Arc<Host>) -> Arc<dyn ToolRegistry> {
        Arc::new(Registry::new(host))
    }

    fn builtin_tool_metadata(&self) -> Vec<ide_mcp::Tool> {
        builtin_tool_metadata()
    }

    fn list_tools_for_window(&self, host: &Host, window: &str) -> Vec<ide_mcp::Tool> {
        list_tools_for_window(host, window)
    }

    fn list_grouped_tools_for_window(&self, host: &Host, window: &str) -> Vec<(&'static str, ide_mcp::Tool)> {
        list_grouped_tools_for_window(host, window)
    }
}

pub struct Registry(Arc<Host>);

impl Registry {
    pub fn new(host: Arc<Host>) -> Self {
        Self(host)
    }
}

/// The built-in tools by the group Settings › Exposed IDE Tools lists them under.
fn tool_groups(local_desktop: bool) -> Vec<(&'static str, Vec<tool::Tool>)> {
    let mut db_tools = database::tools();
    db_tools.extend(database_readonly::tools());
    let mut groups = vec![
        ("Files", files::tools()),
        ("Search", search::tools()),
        ("Editors", editors::tools()),
        (
            "Code Insight",
            vec![
                check::check_files(),
                symbols::get_symbol_info(),
                symbols::find_references(),
                symbols::get_call_hierarchy(),
            ],
        ),
        ("Code Editing", edit::tools()),
        ("Run", run::tools()),
        ("Debug", debug::tools()),
        ("Version Control", vcs::tools()),
        ("Wiki", wiki::tools()),
        ("HTTP Client", http::tools()),
        ("Database", db_tools),
    ];
    if local_desktop {
        groups.push(("Dev Containers", devcontainer::tools()));
    }
    groups.push(("Automations", automations::tools()));
    groups.push(("Agents", agents::tools()));
    groups.push(("Memory", memory::tools()));
    #[cfg(target_os = "macos")]
    groups.push(("macOS UI", macos_ui::tools()));
    groups.push(("Plugins", plugins::tools()));
    groups
}

fn tools(local_desktop: bool) -> Vec<tool::Tool> {
    tool_groups(local_desktop).into_iter().flat_map(|(_, tools)| tools).collect()
}

pub fn builtin_tool_metadata() -> Vec<ide_mcp::Tool> {
    tools(true).into_iter().map(|t| t.metadata).collect()
}

// What a project lists. A call checks the trust it has then (`call_from`), so a later
// trust change takes effect immediately.
fn allowed(tool: &ide_mcp::Tool, trusted: bool) -> bool {
    trusted || tool.read_only
}

/// Every tool `root` may list, by group, including the ones turned off in the settings.
fn tool_list(host: &Host, root: &Path, trusted: bool) -> Vec<(&'static str, ide_mcp::Tool)> {
    let mut all: Vec<_> = tool_groups(host.local_desktop)
        .into_iter()
        .flat_map(|(group, tools)| tools.into_iter().map(move |t| (group, t.metadata)))
        .collect();
    if let Some(plugins) = host.plugin_host() {
        all.extend(plugins.mcp_tools(root).into_iter().map(|(_, _, tool)| ("Plugins", with_project_path(tool))));
    }
    all.into_iter().filter(|(_, t)| allowed(t, trusted)).collect()
}

fn tools_for(host: &Host, root: &Path, trusted: bool) -> Vec<ide_mcp::Tool> {
    let disabled = ide_host::mcp::disabled_tools(host);
    tool_list(host, root, trusted)
        .into_iter()
        .map(|(_, t)| t)
        .filter(|t| !disabled.contains(&t.name))
        .collect()
}

/// A plugin's tool as clients see it: it takes `projectPath` like every other tool, which the
/// plugin gets only if its own schema takes it (`PluginHost::call_mcp_tool`).
fn with_project_path(mut tool: ide_mcp::Tool) -> ide_mcp::Tool {
    if let Some(schema) = tool.input_schema.as_object_mut()
        && let Some(properties) = schema.entry("properties").or_insert_with(|| json!({})).as_object_mut()
    {
        properties.entry(tool::PROJECT_PATH).or_insert_with(tool::project_path);
    }
    tool
}

/// The tool a call runs: a plugin's or a built-in one.
enum Found {
    Plugin { plugins: Arc<ide_host::plugins::PluginHost>, plugin: String, tool: String, metadata: ide_mcp::Tool },
    Builtin(tool::Tool),
}

impl Found {
    fn writes(&self) -> bool {
        match self {
            Self::Plugin { metadata, .. } => !metadata.read_only,
            Self::Builtin(tool) => !tool.metadata.read_only,
        }
    }
}

/// Lists the built-in IDE and plugin-contributed MCP tools visible to `window`.
pub fn list_tools_for_window(host: &Host, window: &str) -> Vec<ide_mcp::Tool> {
    match host.project(window).ok().filter(|p| !p.light) {
        Some(project) => tools_for(host, &project.root, project.is_trusted()),
        None => tools_for(host, Path::new(""), true),
    }
}

/// Lists the built-in IDE and plugin-contributed MCP tools visible to `window`, by group,
/// including ones turned off in settings.
pub fn list_grouped_tools_for_window(host: &Host, window: &str) -> Vec<(&'static str, ide_mcp::Tool)> {
    match host.project(window).ok().filter(|p| !p.light) {
        Some(project) => tool_list(host, &project.root, project.is_trusted()),
        None => tool_list(host, Path::new(""), true),
    }
}

impl Registry {
    /// The window that answers for `root`: one with the root open, or one it is attached in.
    fn window(&self, root: &Path) -> Result<Option<(String, Arc<Project>)>, String> {
        if self.0.mcp_reports.remote_roots().iter().any(|p| p == root) {
            return Err("project is on a remote host; connect to the MCP server on that host".into());
        }
        let entries = self.0.project_entries();
        let open = || entries.iter().filter(|(w, p)| !p.light && !BackgroundProjects::is_key(w));
        let mut windows: Vec<_> = open().filter(|(_, p)| p.root == root).map(|(w, p)| (w.clone(), p.clone())).collect();
        if windows.is_empty() {
            // A project attached to an open one: the window it is attached in.
            windows = open()
                .filter(|(_, p)| ide_host::mcp::attached_projects(&p.root).iter().any(|a| a == root))
                .map(|(w, p)| (w.clone(), p.clone()))
                .collect();
        }
        let focused = self.0.mcp_reports.focused_window();
        windows.sort_by(|a, b| {
            (Some(&b.0) == focused.as_ref()).cmp(&(Some(&a.0) == focused.as_ref())).then(a.0.cmp(&b.0))
        });
        Ok(windows.into_iter().next())
    }

    /// The window and project a tool call for `root` runs in. Without a window the project
    /// is served in the background, under its key, and opened now if need be; the guard
    /// then keeps it loaded for as long as the caller holds it.
    fn target(&self, root: &Path) -> Result<background::Served, String> {
        match self.window(root)? {
            Some((window, project)) => Ok((window, project, None)),
            None => self.0.mcp_background.open(&self.0, root).map_err(|e| e.message),
        }
    }

    /// The tool `name` for `root`: a plugin's first. Loads nothing.
    fn find(&self, root: &Path, name: &str) -> Option<Found> {
        if let Some(plugins) = self.0.plugin_host()
            && let Some((plugin, tool, metadata)) = plugins.mcp_tools(root).into_iter().find(|(_, _, t)| t.name == name)
        {
            return Some(Found::Plugin { plugins, plugin, tool, metadata });
        }
        tools(self.0.local_desktop).into_iter().find(|t| t.metadata.name == name).map(Found::Builtin)
    }

    /// Whether the tools listed for `root` include those that write and run. Opens nothing:
    /// a background project that is not loaded is judged as its open will judge it.
    fn lists_as_trusted(&self, root: &Path) -> Result<bool, String> {
        if let Some((_, project)) = self.window(root)? {
            return Ok(project.is_trusted());
        }
        if let Some(project) = self.0.mcp_background.project(&self.0, root) {
            return Ok(project.is_trusted());
        }
        if background::serving_root(&self.0, root, None).as_deref() == Some(root) {
            return Ok(self.0.trust.window_trusted(root).unwrap_or(false));
        }
        Err("project is no longer open".into())
    }

    #[allow(clippy::too_many_arguments)]
    fn call_plugin(
        &self,
        window: String,
        project: Arc<Project>,
        plugins: Arc<ide_host::plugins::PluginHost>,
        plugin: String,
        tool: String,
        metadata: ide_mcp::Tool,
        arguments: &str,
        cancel: CancellationToken,
        client: &str,
    ) -> Result<String, ToolCallError> {
        let run = || -> ide_core::IdeResult<String> {
            let args = serde_json::from_str(arguments).map_err(|e| IdeError::invalid(e.to_string()))?;
            let call = tool::Call {
                host: self.0.clone(),
                project: project.clone(),
                window: window.clone(),
                args,
                cancel: cancel.clone(),
                client: client.into(),
                caller_session: None,
                tool: metadata.name,
            };
            if cancel.is_cancelled() {
                return Err(IdeError::cancelled());
            }
            if metadata.destructive {
                // Safe: `ToolRegistry` calls enter on a `spawn_blocking` thread (via
                // `ide_mcp::server::respond` or ThoughtWorker's `PluginMcpBridge`), not a Tokio worker.
                self.0.runtime.block_on(call.confirm(&metadata.description, None))?;
            }
            if !metadata.read_only {
                project.require_trust()?;
            }
            let invocation = ide_plugin::Invocation {
                client: (!BackgroundProjects::is_key(&window)).then_some(window),
                workspace_root: Some(project.root.clone()),
                ..Default::default()
            };
            plugins.call_mcp_tool(&plugin, &tool, arguments, invocation, &cancel)
        };
        run().map_err(|e| ToolCallError::Failed(e.message))
    }
}

impl ToolRegistry for Registry {
    fn projects(&self) -> Vec<PathBuf> {
        // Window projects only: a background project is reached through `resolve`, so a
        // request that names no folder still means the only window.
        let mut open = Vec::new();
        for (_, project) in self
            .0
            .project_entries()
            .into_iter()
            .filter(|(w, p)| !p.light && !BackgroundProjects::is_key(w))
        {
            if !open.iter().any(|existing| Arc::ptr_eq(existing, &project)) {
                open.push(project);
            }
        }
        // Attached projects are listed too, so a `projectPath` inside one names it.
        let attached: Vec<_> = open.iter().flat_map(|p| ide_host::mcp::attached_projects(&p.root)).collect();
        open.into_iter().map(|p| p.root.clone()).chain(attached).chain(self.0.mcp_reports.remote_roots()).collect()
    }

    fn resolve(&self, path: &Path, within: Option<&Path>) -> Option<PathBuf> {
        // A remote window's project holds that host's folders, even where this computer has
        // folders at the same paths.
        if within.is_some_and(|root| self.0.mcp_reports.remote_roots().iter().any(|remote| remote == root)) {
            return None;
        }
        background::serving_root(&self.0, path, within)
    }

    fn tools(&self, root: &Path) -> Result<Vec<ide_mcp::Tool>, String> {
        let trusted = self.lists_as_trusted(root)?;
        Ok(tools_for(&self.0, root, trusted))
    }

    fn tools_without_project(&self) -> Vec<ide_mcp::Tool> {
        tools_for(&self.0, Path::new(""), true)
    }

    fn tools_for_session_nonce(&self, session_nonce: &str) -> Option<Vec<ide_mcp::Tool>> {
        let caller = self.0.automations.resolve_mcp_caller(&self.0, session_nonce)?;
        Some(if caller.is_automation_session {
            automations::standalone_task_tools()
        } else {
            self.tools_without_project()
        })
    }

    fn call_for_session_nonce(
        &self,
        session_nonce: &str,
        name: &str,
        arguments: &str,
        cancel: CancellationToken,
        _client: &str,
    ) -> Option<Result<String, ToolCallError>> {
        let Some(caller) = self.0.automations.resolve_mcp_caller(&self.0, session_nonce) else {
            return Some(Err(ToolCallError::Failed("invalid or expired MCP session nonce".into())));
        };
        match name {
            "schedule_next_run" => {
                if cancel.is_cancelled() {
                    return Some(Err(ToolCallError::Failed(IdeError::cancelled().message)));
                }
                let args: serde_json::Value = match serde_json::from_str(arguments) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(ToolCallError::Failed(e.to_string()))),
                };
                Some(
                    automations::run_schedule_next_run_sync(&self.0, Some(&caller), &args)
                        .map(|o| o.0)
                        .map_err(|e| ToolCallError::Failed(e.message)),
                )
            }
            "preview_automation_schedule" if caller.active_automation_id.is_some() => {
                if cancel.is_cancelled() {
                    return Some(Err(ToolCallError::Failed(IdeError::cancelled().message)));
                }
                let args: serde_json::Value = match serde_json::from_str(arguments) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(ToolCallError::Failed(e.to_string()))),
                };
                Some(
                    automations::run_preview_schedule_sync(&self.0, &args)
                        .map(|o| o.0)
                        .map_err(|e| ToolCallError::Failed(e.message)),
                )
            }
            "save_automation" | "control_automation" if caller.in_scheduled_turn => {
                Some(Err(ToolCallError::Failed(
                    "Unattended scheduled runs cannot create, modify, enable, delete, or trigger automations; use schedule_next_run if self-scheduling is enabled on this automation"
                        .into(),
                )))
            }
            _ => None,
        }
    }

    fn call(
        &self,
        root: &Path,
        name: &str,
        arguments: &str,
        cancel: CancellationToken,
    ) -> Result<String, ToolCallError> {
        self.call_from(root, name, arguments, cancel, "MCP client", None)
    }

    fn call_with_client(
        &self,
        root: &Path,
        name: &str,
        arguments: &str,
        cancel: CancellationToken,
        client: &str,
    ) -> Result<String, ToolCallError> {
        self.call_from(root, name, arguments, cancel, client, None)
    }

    fn call_from(
        &self,
        root: &Path,
        name: &str,
        arguments: &str,
        cancel: CancellationToken,
        client: &str,
        session_nonce: Option<&str>,
    ) -> Result<String, ToolCallError> {
        let caller_session = match session_nonce {
            Some(nonce) => Some(
                self.0
                    .automations
                    .resolve_mcp_caller(&self.0, nonce)
                    .ok_or_else(|| ToolCallError::Failed("invalid or expired MCP session nonce".into()))?,
            ),
            None => None,
        };
        let unknown = || ToolCallError::UnknownTool(format!("unknown tool: {name}"));
        if ide_host::mcp::disabled_tools(&self.0).iter().any(|t| t == name) {
            return Err(ToolCallError::Failed(format!(
                "{name} is turned off in the IDE's Settings › Agents › MCP › IDE Server › Exposed IDE Tools"
            )));
        }
        // Before the project loads, so the refusal neither loads a background project nor
        // unloads an idle one at the limit to make room.
        if self.find(root, name).ok_or_else(unknown)?.writes() && self.lists_as_trusted(root) == Ok(false) {
            return Err(ToolCallError::Failed(ide_host::RESTRICTED_MODE.into()));
        }
        // The guard lives until the call ends, whichever way it leaves: neither the idle
        // sweep nor the limit unloads a background project a call runs in.
        let (window, project, _activity) = self.target(root).map_err(ToolCallError::Failed)?;
        // Found again: a plugin can change while a background project opens, and the call
        // runs the tool as it is now.
        let found = self.find(root, name).ok_or_else(unknown)?;
        if found.writes() {
            project.require_trust().map_err(|e| ToolCallError::Failed(e.message))?;
        }
        let tool = match found {
            Found::Plugin { plugins, plugin, tool, metadata } => {
                return self.call_plugin(window, project, plugins, plugin, tool, metadata, arguments, cancel, client);
            }
            Found::Builtin(tool) => tool,
        };
        let args = serde_json::from_str(arguments).map_err(|e| ToolCallError::Failed(e.to_string()))?;
        let call = tool::Call {
            host: self.0.clone(),
            project,
            window,
            args,
            cancel: cancel.clone(),
            client: client.to_owned(),
            caller_session,
            tool: name.to_owned(),
        };
        if cancel.is_cancelled() {
            return Err(ToolCallError::Failed(IdeError::cancelled().message));
        }
        // Safe: `ToolRegistry::call_from` is invoked from a `spawn_blocking` thread (via
        // `ide_mcp::server::respond` or ThoughtWorker's `PluginMcpBridge`), never a Tokio worker.
        let result = self.0.runtime.block_on((tool.handler)(call));
        if cancel.is_cancelled() {
            return Err(ToolCallError::Failed(IdeError::cancelled().message));
        }
        result.map(|out| out.0).map_err(|e| ToolCallError::Failed(e.message))
    }
}

#[cfg(test)]
pub(crate) fn test_host_config(base: &Path) -> ide_host::HostConfig {
    ide_host::HostConfig {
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

#[cfg(test)]
mod tests {
    #[test]
    fn restricted_mode_excludes_execution_tools() {
        let mut tool = super::tools(false).remove(0).metadata;
        assert!(super::allowed(&tool, false));
        tool.read_only = false;
        assert!(!super::allowed(&tool, false));
        assert!(super::allowed(&tool, true));
    }

    #[test]
    fn dev_container_tools_that_start_run_or_stop_are_not_read_only() {
        let tools = super::devcontainer::tools();
        let read_only = |name: &str| tools.iter().find(|t| t.metadata.name == name).unwrap().metadata.read_only;
        assert!(read_only("devcontainer_status") && read_only("devcontainer_logs"));
        for name in ["devcontainer_up", "devcontainer_exec", "devcontainer_stop"] {
            assert!(!read_only(name), "{name}");
        }
        assert_eq!(tools.len(), 5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn thought_worker_bridges_all_builtin_ide_mcp_tools_and_is_superset() {
        super::install();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let host = std::sync::Arc::new(
            ide_host::Host::new(super::test_host_config(dir.path())).with_local_desktop(),
        );
        host.register_self();
        host.trust.decide(&root, true, false).unwrap();
        let project = host.open_project("main", &root).unwrap();

        // 1. Live in-process bridge exposes all built-in IDE MCP tools and executes them.
        let bridge = project.agents.plugin_mcp_bridge().expect("ThoughtWorker MCP bridge installed");
        let bridged = bridge.list_tools();
        for expected in [
            "get_workspace_roots",
            "xdebug_get_debugger_status",
            "db_list_sources",
            "http_list_requests",
            "git_diff",
            "get_symbol_info",
            "devcontainer_status",
            "list_automations",
        ] {
            assert!(
                bridged.iter().any(|t| t.name == expected),
                "ThoughtWorker bridge missing built-in IDE MCP tool `{expected}`"
            );
        }
        let bridge_for_call = bridge.clone();
        let output = tokio::task::spawn_blocking(move || {
            bridge_for_call.call_tool("get_workspace_roots", "{}", &ide_core::CancellationToken::new())
        })
        .await
        .unwrap()
        .expect("get_workspace_roots should execute via ThoughtWorker bridge");
        assert!(output.contains("proj"), "unexpected get_workspace_roots output: {output}");

        // 2. agent_access_inventory for ThoughtWorker is a strict superset of Antigravity/Claude.
        let tw = ide_host::ops::agent::agent_access_inventory(
            &host,
            "main",
            "thought-agent".into(),
            Some("thought-agent".into()),
            None,
        )
        .await
        .unwrap();
        let ag = ide_host::ops::agent::agent_access_inventory(
            &host,
            "main",
            "antigravity".into(),
            Some("antigravity".into()),
            None,
        )
        .await
        .unwrap();
        let tw_ids: std::collections::HashSet<&str> = tw.tools.iter().map(|t| t.id.as_str()).collect();
        let ag_ids: std::collections::HashSet<&str> = ag.tools.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(tw_ids.len(), tw.tools.len(), "ThoughtWorker tool list must not have duplicate IDs");
        for id in &ag_ids {
            assert!(tw_ids.contains(id), "ThoughtWorker missing tool `{id}` present in Antigravity");
        }
        assert!(
            tw.tools.len() >= ag.tools.len() && tw.tools.len() > 80,
            "ThoughtWorker ({}) should have at least as many tools as Antigravity ({})",
            tw.tools.len(),
            ag.tools.len()
        );
        // Verify new category groups are assigned properly.
        assert_eq!(
            tw.tools.iter().find(|t| t.id == "xdebug_get_debugger_status").unwrap().group,
            "debug"
        );
        assert_eq!(
            tw.tools.iter().find(|t| t.id == "devcontainer_status").unwrap().group,
            "devcontainer"
        );
        assert_eq!(
            tw.tools.iter().find(|t| t.id == "list_automations").unwrap().group,
            "automations"
        );
    }
}
