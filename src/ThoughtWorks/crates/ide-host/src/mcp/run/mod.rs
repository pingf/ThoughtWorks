//! Host-side state for MCP run tools (agent tabs, run output collectors, and Run tool window
//! launch coordination). The MCP tool handlers themselves live in `ide-host-mcp`.

pub mod agent;
pub mod config_launch;
pub mod output;
pub mod process;
