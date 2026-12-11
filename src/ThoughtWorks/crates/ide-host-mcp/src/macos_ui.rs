//! macOS-only IDE MCP tools for fast UI component inspection and control via `osascript`
//! (JXA / System Events). Exposed to all agents connected to the built-in IDE MCP server.

use crate::tool::{Output, Param, ParamType, Tool};
use ide_agent::macos_ui::{self, ControlAction, ControlRequest, InspectMode, InspectRequest};

pub fn tools() -> Vec<Tool> {
    vec![macos_ui_inspect(), macos_ui_control()]
}

fn macos_ui_inspect() -> Tool {
    Tool::new(
        "macos_ui_inspect",
        "PREFERRED macOS-only read-only tool to quickly inspect local desktop applications and UI components \
         via osascript (System Events / Accessibility). Use this FIRST whenever you need to inspect macOS \
         windows, buttons, inputs, text fields, menus, or focused controls instead of running raw shell \
         `osascript` commands. Returns structured JSON including compact `path` handles (e.g. `w0/0/2/1`) \
         that can be passed directly to `macos_ui_control`.",
        |call| async move {
            let mode = match call.opt_str("mode")? {
                Some(raw) => InspectMode::parse(&raw)?,
                None => InspectMode::Tree,
            };
            let req = InspectRequest {
                mode,
                app: call.opt_str("app")?,
                window_index: call.opt_i64("windowIndex")?.map(|v| v.max(0) as usize),
                window_title: call.opt_str("windowTitle")?,
                max_depth: call.opt_i64("maxDepth")?.map(|v| v.max(1) as usize),
                max_nodes: call.opt_i64("maxNodes")?.map(|v| v.max(1) as usize),
                role: call.opt_str("role")?,
                query: call.opt_str("query")?,
                interactive_only: call.flag("interactiveOnly", false)?,
                timeout_ms: call.opt_i64("timeoutMs")?.map(|v| v.max(1) as u64),
            };
            let value = macos_ui::inspect(req, call.cancel.clone()).await?;
            Output::json(value)
        },
    )
    .param(Param::optional(
        "mode",
        ParamType::String,
        "Inspection mode: `tree` (default, UI component hierarchy of a window), `apps` (running foreground apps), \
         `windows` (windows of an app), `menus` (menu bar items of an app), or `focused` (currently focused app/window/element).",
    ))
    .param(Param::optional(
        "app",
        ParamType::String,
        "Target macOS application name or bundle ID (e.g. `Safari`, `Finder`, `com.apple.Safari`). Defaults to the frontmost app.",
    ))
    .param(Param::optional(
        "windowIndex",
        ParamType::Integer,
        "0-based window index for `tree` mode (default 0).",
    ))
    .param(Param::optional(
        "windowTitle",
        ParamType::String,
        "Case-insensitive substring of the window title to inspect (overrides `windowIndex`).",
    ))
    .param(Param::optional(
        "maxDepth",
        ParamType::Integer,
        "Maximum UI tree traversal depth for `tree` mode (default 4, max 8).",
    ))
    .param(Param::optional(
        "maxNodes",
        ParamType::Integer,
        "Maximum number of UI nodes returned for `tree` mode (default 120, max 400).",
    ))
    .param(Param::optional(
        "role",
        ParamType::String,
        "Optional AXRole filter for `tree` mode (e.g. `AXButton`, `AXTextField`, `AXCheckBox`, `AXStaticText`).",
    ))
    .param(Param::optional(
        "query",
        ParamType::String,
        "Optional case-insensitive substring filter matching name, title, description, value, identifier, or help text.",
    ))
    .param(Param::optional(
        "interactiveOnly",
        ParamType::Boolean,
        "When true, only return interactive controls (buttons, inputs, menus, checkboxes, tabs, sliders, etc.).",
    ))
    .param(Param::optional(
        "timeoutMs",
        ParamType::Integer,
        "Execution timeout in milliseconds (default 10000, range 1000..25000).",
    ))
}

fn macos_ui_control() -> Tool {
    Tool::new(
        "macos_ui_control",
        "PREFERRED macOS-only tool to control local desktop applications and UI components via osascript \
         (System Events / Accessibility). Strictly scoped to structured UI manipulation: `activate`, `click`, \
         `set_value`, `focus`, `menu_click`, `keystroke`, and `perform_action`. Use this FIRST instead of \
         running raw shell `osascript` commands. Target components using `path` from `macos_ui_inspect` \
         (fastest and most accurate) or `role` + `query`.",
        |call| async move {
            let action = ControlAction::parse(&call.str("action")?)?;
            let req = ControlRequest {
                action,
                app: call.opt_str("app")?,
                window_index: call.opt_i64("windowIndex")?.map(|v| v.max(0) as usize),
                window_title: call.opt_str("windowTitle")?,
                path: call.opt_str("path")?,
                role: call.opt_str("role")?,
                query: call.opt_str("query")?,
                match_index: call.opt_i64("matchIndex")?.map(|v| v.max(0) as usize),
                value: call.opt_str("value")?,
                key_code: call.opt_i64("keyCode")?,
                modifiers: call.str_list("modifiers")?,
                menu_path: call.str_list("menuPath")?,
                ax_action: call.opt_str("axAction")?,
                activate_first: call.args.get("activateFirst").and_then(|v| v.as_bool()),
                timeout_ms: call.opt_i64("timeoutMs")?.map(|v| v.max(1) as u64),
            };
            let normalized = req.validate_and_normalize()?;
            call.confirm(&normalized.summary(), None).await?;
            let value = macos_ui::control(normalized, call.cancel.clone()).await?;
            Output::json(value)
        },
    )
    .write()
    .param(Param::required(
        "action",
        ParamType::String,
        "Control action: `activate` (bring app/window to front), `click` (press/click a component), \
         `set_value` (set input/control value), `focus` (focus a component), `menu_click` (click a menu bar path), \
         `keystroke` (send text or keyCode with modifiers), or `perform_action` (perform an AXAction).",
    ))
    .param(Param::optional(
        "app",
        ParamType::String,
        "Target macOS application name or bundle ID. Required for `activate`; defaults to the frontmost app otherwise.",
    ))
    .param(Param::optional(
        "windowIndex",
        ParamType::Integer,
        "0-based window index (default 0).",
    ))
    .param(Param::optional(
        "windowTitle",
        ParamType::String,
        "Case-insensitive substring of the window title (overrides `windowIndex`).",
    ))
    .param(Param::optional(
        "path",
        ParamType::String,
        "Compact component path returned by `macos_ui_inspect` (e.g. `w0/0/2/1`). Preferred way to target a component.",
    ))
    .param(Param::optional(
        "role",
        ParamType::String,
        "Optional AXRole matcher when targeting without `path` (e.g. `AXButton`, `AXTextField`).",
    ))
    .param(Param::optional(
        "query",
        ParamType::String,
        "Optional case-insensitive text matcher (name/title/description/identifier) when targeting without `path`.",
    ))
    .param(Param::optional(
        "matchIndex",
        ParamType::Integer,
        "0-based match index when multiple components match `role`/`query` (default 0).",
    ))
    .param(Param::optional(
        "value",
        ParamType::String,
        "New value for `set_value`, or text string to type for `keystroke`.",
    ))
    .param(Param::optional(
        "keyCode",
        ParamType::Integer,
        "macOS virtual key code for `keystroke` (e.g. 36=Return, 53=Escape, 48=Tab, 51=Delete).",
    ))
    .param(Param::optional(
        "modifiers",
        ParamType::StringList,
        "Modifier keys for `keystroke`: any of `command`, `shift`, `option`, `control`.",
    ))
    .param(Param::optional(
        "menuPath",
        ParamType::StringList,
        "Menu bar path for `menu_click`, e.g. `[\"File\", \"New Window\"]`.",
    ))
    .param(Param::optional(
        "axAction",
        ParamType::String,
        "Accessibility action name for `perform_action` (e.g. `AXPress`, `AXConfirm`, `AXCancel`, `AXRaise`, `AXShowMenu`).",
    ))
    .param(Param::optional(
        "activateFirst",
        ParamType::Boolean,
        "Bring `app` to front before performing the action (defaults to true for `keystroke` and `menu_click`).",
    ))
    .param(Param::optional(
        "timeoutMs",
        ParamType::Integer,
        "Execution timeout in milliseconds (default 10000, range 1000..25000).",
    ))
}
