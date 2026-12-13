//! Coding agents (Claude Code, Codex, Gemini CLI…) driven over the Agent Client Protocol.
//!
//! A task is one agent conversation, working in its own git worktree or in the project
//! checkout. Each task runs its agent's ACP server as a child process (newline-delimited
//! JSON-RPC over stdio), folds `session/update` notifications into a timeline, and streams
//! timeline and status changes to the subscribed window. Tasks and their ordered session
//! entries are saved in the app database and survive restarts; the agent session is
//! reloaded on the next prompt when the agent supports `session/load`.

mod acp;
mod async_questions;
mod attribution;
pub mod automation;
pub mod browser_pro;
mod catalogs;
mod checkpoint_retention;
mod cli_update;
mod client;
mod config;
mod context_store;
mod conversation;
pub mod dispatcher;
mod elicitation;
mod external;
mod frontmatter;
mod gateway;
mod handoff;
pub mod hermes;
mod history_compact;
mod images;
mod keep_awake;
pub mod machines;
pub mod macos_ui;
mod manager;
pub mod mcp;
pub mod mcp_registry;
pub mod memory;
mod model;
mod native;
mod node_runtime;
pub mod plugins;
mod provider;
mod proxy;
pub mod registry;
mod security;
mod shared;
mod shell;
pub mod skill_installer;
pub mod skills;
mod storage;
pub mod swarm;
mod swarm_mcp;
mod task;
mod thought_agent;
mod timeline;
pub mod workflow;
mod worktree;

pub use automation::*;
pub use catalogs::AgentCatalogs;
pub use cli_update::{AgentCliInstallResult, AgentCliOffer, AgentCliUpdateResult};
pub use config::bypass_approval_choices;
pub use dispatcher::{
    AgentDispatcher, DispatchAction, DispatchLogEntry, DispatchedTask, DispatchedWindow, GatewayCheckHook,
    WaitTaskResult, status_is_busy, wait_poll_interval,
};
pub use external::ExternalSession;
pub use gateway::{AgentGatewayBinding, PreparedGatewayBindings};
pub use manager::AgentManager;
pub use mcp_registry::{
    DEFAULT_MCP_REGISTRY_URL, McpRegistryInputField, McpRegistryInputKind, McpRegistryInstallOption, McpRegistryPage,
    McpRegistryServer, OFFICIAL_MCP_REGISTRY_URL,
};
pub use memory::{
    MemoryLineageRef, MemoryOrigin, MemoryQueryIntent, MemorySaveMeta, MemorySourceRef, MemoryTier, MemoryTierStats,
    ThoughtMemoryItem, WeightedMemorySearchResult, delete_for_workspace as thought_agent_memory_delete,
    list_for_workspace as thought_agent_memory_list, save_for_workspace as thought_agent_memory_save,
    search_for_workspace as thought_agent_memory_search,
};
pub use model::*;
pub use native::nova::NovaServerStatus;
pub use native::thought_agent::builtin_tool_definitions as thought_agent_builtin_tools;
pub use provider::{LoginLaunch, gh_authenticated_accounts, gh_login_launch};
pub use proxy::{
    AGENT_DISABLED_MCPS_ENV, AGENT_DISABLED_SKILLS_ENV, AGENT_DISABLED_TOOLS_ENV, AGENT_MAX_SESSIONS_ENV,
    DEFAULT_MAX_SESSIONS_PER_AGENT, MAX_MAX_SESSIONS_PER_AGENT, MIN_MAX_SESSIONS_PER_AGENT, max_sessions_for_env,
    parse_disabled_list,
};
pub use shared::{
    AgentPaths, AgentSink, BuiltinMcpHttpEndpoint, DispatchTrustHook, EnvSecrets, GitEnabledHook, GitExecutableHook,
    McpCallerSession, McpExecutableFn, McpHttpEndpointFn, McpServersFn, MemoryPolicyFn, NewTaskApprovalsHook,
    PluginAgentSpec, PluginAgentsFn, PluginMcpBridge, PluginMcpToolDef, PluginsPolicyFn, RecoverySettingsHook,
    RepoTrustHook, ScheduledBlockedHook, SecurityHook, SkillsPolicy, SkillsPolicyFn, WorkspaceRootsHook,
    copilot_auth_status_with, login_launch_without_project,
};
pub use skill_installer::{
    InstallRemoteSkillRequest, RemoteSkillBrowseResult, RemoteSkillCandidate, RemoteSkillFile, RemoteSkillPreview,
    SkillScanWarning, SkillScanWarningKind,
};
pub use workflow::{
    AgentReturnContract, DispatchableAgentRule, EdgeCondition, EdgeFlowState, FeedbackKind, FeedbackSource,
    NodeFeedback, ReturnFormat, ReturnValidationResult, ThoughtDispatchPolicy, WaitCondition, WorkflowControlAction,
    WorkflowEdge, WorkflowEdgeSpec, WorkflowGraph, WorkflowGraphStatus, WorkflowManager, WorkflowNode,
    WorkflowNodeKind, WorkflowNodeSpec, WorkflowNodeStatus, WorkflowPlanSpec, WorkflowTransitionEvent,
    apply_node_feedback, build_and_validate_graph, evaluate_graph_transitions, reset_node_and_downstream,
    resolve_node_dataflow,
};
pub use worktree::canonical_repo_root;

/// A native agent's own update: an autonomous turn — one it started itself after a turn
/// ended, such as when a background task woke it — began or ended.
pub(crate) const SESSION_STATE_UPDATE: &str = "openidea_session_state";

#[allow(unused_imports)]
pub(crate) use client::*;
#[allow(unused_imports)]
pub(crate) use proxy::{
    AGENT_NO_PROXY_ENV, AGENT_PROXY_ENV, agent_proxy_fingerprint, apply_agent_proxy_command, apply_agent_proxy_env,
    apply_strict_agent_proxy_command_with, build_agent_http_client, redact_proxy_url, resolve_strict_agent_proxy_with,
};
#[allow(unused_imports)]
pub(crate) use shared::{
    AUTO_RESUME_SLIDING_WINDOW_MS, BACKGROUND_TASKS_UPDATE, CONTEXT_SYNC_DELAY, CURSOR_RETRIABLE_ERROR,
    CURSOR_RETRY_DELAYS, Connector, CopilotBinaryKey, EXIT_WAIT, FLUSH_DELAY, IDLE_RELEASE, Known, LIMITS_UPDATE,
    MAX_AUTO_RESUMES_PER_WINDOW, MAX_BATCH_TARGETS, MAX_CHANGE_READS, MAX_CONCURRENT_AUTO_RESUMES, MAX_EMBED,
    MAX_NETWORK_RESUMES_PER_TURN, McpNonceOwner, McpSessionNonceGuard, NETWORK_PROBE_INITIAL_MS, NETWORK_PROBE_MAX_MS,
    PERSIST_DELAY, PERSIST_MESSAGES, PROBE_TIMEOUT, ProvidersFlight, RECORDED_SESSION_AGENTS, REPLAY_GRACE,
    RETRY_UPDATE, ReadFlights, SESSION_LIST_PAGES, SESSION_LIST_TIMEOUT, SESSION_STATE, STDERR_LINES, Shared,
    TURN_GRACE, TaskRegistry, WARMUP_DELAY, WARMUP_MAX_DELAY, WARMUP_WINDOW, WARNING_NOTIFICATION, app_state_dir,
    copilot_auth_status_for, model_state,
};
#[allow(unused_imports)]
pub(crate) use storage::*;
#[allow(unused_imports)]
pub(crate) use task::*;

#[cfg(test)]
#[allow(unused_imports)]
use conversation::{Conversation, SavedSubagent, Session};
#[cfg(test)]
#[allow(unused_imports)]
use ide_core::{IdeError, IdeResult, IpcPath, error::ErrorKind};
#[cfg(test)]
#[allow(unused_imports)]
use ide_jsonrpc::{Framing, Handler, Peer, RpcError, codes};
#[cfg(test)]
#[allow(unused_imports)]
use parking_lot::{Mutex, RwLock};
#[cfg(test)]
#[allow(unused_imports)]
use serde_json::{Value, json};
#[cfg(test)]
#[allow(unused_imports)]
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
#[cfg(test)]
#[allow(unused_imports)]
use std::path::{Path, PathBuf};
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::{Arc, Weak};
#[cfg(test)]
#[allow(unused_imports)]
use std::time::Duration;

/// The built-in agent `id` is an instance of, or `id` itself, outside a project.
pub fn base_provider_id_without_project(custom_agents_dir: Option<&std::path::Path>, id: &str) -> String {
    let specs = provider::load(custom_agents_dir, None);
    specs.iter().find(|p| p.id == id).map_or(id, |p| p.base_id()).to_owned()
}

/// Shuts down process-wide shared native agent daemons (such as Envision Nova) on app exit.
pub fn shutdown_shared_servers() {
    let _ = native::nova::shutdown_shared_server();
}

#[cfg(test)]
mod persistence_tests;
#[cfg(test)]
mod replay;
#[cfg(test)]
mod replay_tests;
#[cfg(test)]
mod tests;
