//! macOS-only `osascript` (JXA / System Events) UI component inspection and control engine.
//!
//! Strictly scoped to fast UI component discovery (`macos_ui_inspect`) and structured component
//! manipulation (`macos_ui_control`). All user inputs are passed via JSON `argv` rather than
//! interpolated into script source, preventing script injection and disallowing arbitrary shell
//! or AppleScript execution.

use ide_core::{CancellationToken, IdeError, IdeResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(target_os = "macos")]
use std::time::Duration;

pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MIN_TIMEOUT_MS: u64 = 1_000;
pub const MAX_TIMEOUT_MS: u64 = 25_000;
pub const DEFAULT_MAX_DEPTH: usize = 4;
pub const MAX_DEPTH_LIMIT: usize = 8;
pub const DEFAULT_MAX_NODES: usize = 120;
pub const MAX_NODES_LIMIT: usize = 400;

/// Instruction block injected when local macOS UI control intent is detected in a user prompt.
pub const PRIORITY_HINT: &str = "<macos_ui_tool_priority>\n\
This request involves inspecting or controlling local macOS desktop applications or UI components.\n\
ALWAYS prefer the dedicated built-in macOS UI tools (`macos_ui_inspect` and `macos_ui_control`) FIRST \
instead of running raw shell `osascript`, `cliclick`, or ad-hoc AppleScript commands:\n\
1. Call `macos_ui_inspect` (mode: `apps` / `windows` / `tree` / `menus` / `focused`) to quickly fetch target UI components and their compact `path` identifiers.\n\
2. Call `macos_ui_control` (action: `activate` / `click` / `set_value` / `focus` / `menu_click` / `keystroke` / `perform_action`) using the `path` (or `role` + `query`) to control the component.\n\
</macos_ui_tool_priority>";

/// Server-level MCP instruction suffix on macOS.
pub const MCP_INSTRUCTIONS_SUFFIX: &str = " On macOS, when inspecting or controlling local desktop applications \
or UI components (windows, buttons, inputs, menus, shortcuts), ALWAYS prefer `macos_ui_inspect` and \
`macos_ui_control` first instead of running raw shell `osascript` commands.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectMode {
    Apps,
    Windows,
    #[default]
    Tree,
    Menus,
    Focused,
}

impl InspectMode {
    pub fn parse(raw: &str) -> IdeResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "apps" => Ok(Self::Apps),
            "windows" => Ok(Self::Windows),
            "tree" | "" => Ok(Self::Tree),
            "menus" => Ok(Self::Menus),
            "focused" => Ok(Self::Focused),
            other => Err(IdeError::invalid(format!(
                "invalid mode `{other}`; expected one of: apps, windows, tree, menus, focused"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Activate,
    Click,
    SetValue,
    Focus,
    MenuClick,
    Keystroke,
    PerformAction,
}

impl ControlAction {
    pub fn parse(raw: &str) -> IdeResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "activate" => Ok(Self::Activate),
            "click" => Ok(Self::Click),
            "set_value" => Ok(Self::SetValue),
            "focus" => Ok(Self::Focus),
            "menu_click" => Ok(Self::MenuClick),
            "keystroke" => Ok(Self::Keystroke),
            "perform_action" => Ok(Self::PerformAction),
            other => Err(IdeError::invalid(format!(
                "invalid action `{other}`; expected one of: activate, click, set_value, focus, menu_click, keystroke, perform_action"
            ))),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectRequest {
    #[serde(default)]
    pub mode: InspectMode,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub window_index: Option<usize>,
    #[serde(default)]
    pub window_title: Option<String>,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub max_nodes: Option<usize>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub interactive_only: bool,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlRequest {
    pub action: ControlAction,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub window_index: Option<usize>,
    #[serde(default)]
    pub window_title: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub match_index: Option<usize>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub key_code: Option<i64>,
    #[serde(default)]
    pub modifiers: Vec<String>,
    #[serde(default)]
    pub menu_path: Vec<String>,
    #[serde(default)]
    pub ax_action: Option<String>,
    #[serde(default)]
    pub activate_first: Option<bool>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl InspectRequest {
    pub fn normalized(&self) -> Self {
        Self {
            mode: self.mode,
            app: clean_opt(&self.app),
            window_index: self.window_index,
            window_title: clean_opt(&self.window_title),
            max_depth: Some(self.max_depth.unwrap_or(DEFAULT_MAX_DEPTH).clamp(1, MAX_DEPTH_LIMIT)),
            max_nodes: Some(self.max_nodes.unwrap_or(DEFAULT_MAX_NODES).clamp(1, MAX_NODES_LIMIT)),
            role: clean_opt(&self.role),
            query: clean_opt(&self.query),
            interactive_only: self.interactive_only,
            timeout_ms: Some(self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)),
        }
    }
}

impl ControlRequest {
    pub fn validate_and_normalize(&self) -> IdeResult<Self> {
        let app = clean_opt(&self.app);
        let path = clean_opt(&self.path);
        let role = clean_opt(&self.role);
        let query = clean_opt(&self.query);
        let ax_action = clean_opt(&self.ax_action);
        let menu_path: Vec<String> =
            self.menu_path.iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
        let modifiers: Vec<String> = self
            .modifiers
            .iter()
            .map(|m| normalize_modifier(m))
            .collect::<IdeResult<Vec<_>>>()?;

        match self.action {
            ControlAction::Activate => {
                if app.is_none() {
                    return Err(IdeError::invalid("`app` is required for action `activate`"));
                }
            }
            ControlAction::Click | ControlAction::Focus => {
                if path.is_none() && role.is_none() && query.is_none() {
                    return Err(IdeError::invalid(
                        "provide `path` (from macos_ui_inspect) or `role`/`query` to target a component",
                    ));
                }
            }
            ControlAction::SetValue => {
                if path.is_none() && role.is_none() && query.is_none() {
                    return Err(IdeError::invalid(
                        "provide `path` (from macos_ui_inspect) or `role`/`query` to target a component",
                    ));
                }
                if self.value.is_none() {
                    return Err(IdeError::invalid("`value` is required for action `set_value`"));
                }
            }
            ControlAction::PerformAction => {
                if path.is_none() && role.is_none() && query.is_none() {
                    return Err(IdeError::invalid(
                        "provide `path` (from macos_ui_inspect) or `role`/`query` to target a component",
                    ));
                }
                if ax_action.is_none() {
                    return Err(IdeError::invalid("`axAction` is required for action `perform_action`"));
                }
            }
            ControlAction::MenuClick => {
                if menu_path.is_empty() {
                    return Err(IdeError::invalid(
                        "`menuPath` must contain at least one menu item (e.g. [\"File\", \"New Window\"])",
                    ));
                }
            }
            ControlAction::Keystroke => {
                if self.value.as_deref().is_none_or(|v| v.is_empty()) && self.key_code.is_none() {
                    return Err(IdeError::invalid("provide `value` (text) or `keyCode` for action `keystroke`"));
                }
            }
        }

        if let Some(ref p) = path {
            validate_component_path(p)?;
        }

        let activate_first = Some(
            self.activate_first
                .unwrap_or(matches!(self.action, ControlAction::Keystroke | ControlAction::MenuClick)),
        );

        Ok(Self {
            action: self.action,
            app,
            window_index: self.window_index,
            window_title: clean_opt(&self.window_title),
            path,
            role,
            query,
            match_index: self.match_index,
            value: self.value.clone(),
            key_code: self.key_code,
            modifiers,
            menu_path,
            ax_action,
            activate_first,
            timeout_ms: Some(self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)),
        })
    }

    pub fn summary(&self) -> String {
        let app = self.app.as_deref().unwrap_or("frontmost app");
        match self.action {
            ControlAction::Activate => format!("Activate macOS app `{app}`"),
            ControlAction::Click => format!(
                "Click UI component ({}) in `{app}`",
                self.path
                    .as_deref()
                    .or(self.query.as_deref())
                    .or(self.role.as_deref())
                    .unwrap_or("target")
            ),
            ControlAction::SetValue => format!(
                "Set value on UI component ({}) in `{app}`",
                self.path
                    .as_deref()
                    .or(self.query.as_deref())
                    .or(self.role.as_deref())
                    .unwrap_or("target")
            ),
            ControlAction::Focus => format!(
                "Focus UI component ({}) in `{app}`",
                self.path
                    .as_deref()
                    .or(self.query.as_deref())
                    .or(self.role.as_deref())
                    .unwrap_or("target")
            ),
            ControlAction::MenuClick => format!("Click menu `{}` in `{app}`", self.menu_path.join(" > ")),
            ControlAction::Keystroke => format!("Send keystroke to `{app}`"),
            ControlAction::PerformAction => format!(
                "Perform `{}` on UI component ({}) in `{app}`",
                self.ax_action.as_deref().unwrap_or("AXPress"),
                self.path
                    .as_deref()
                    .or(self.query.as_deref())
                    .or(self.role.as_deref())
                    .unwrap_or("target")
            ),
        }
    }
}

fn clean_opt(value: &Option<String>) -> Option<String> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn normalize_modifier(raw: &str) -> IdeResult<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cmd" | "command" | "meta" | "super" => Ok("command".into()),
        "shift" => Ok("shift".into()),
        "opt" | "option" | "alt" => Ok("option".into()),
        "ctrl" | "control" => Ok("control".into()),
        other => Err(IdeError::invalid(format!(
            "invalid modifier `{other}`; expected one of: command, shift, option, control"
        ))),
    }
}

fn validate_component_path(path: &str) -> IdeResult<()> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(IdeError::invalid("component `path` must not be empty"));
    }
    let mut parts = trimmed.split('/').peekable();
    if let Some(first) = parts.peek()
        && let Some(win) = first.strip_prefix('w')
    {
        if win.is_empty() || !win.chars().all(|c| c.is_ascii_digit()) {
            return Err(IdeError::invalid(format!("invalid component path `{path}`")));
        }
        parts.next();
    }
    for seg in parts {
        if seg.is_empty() || !seg.chars().all(|c| c.is_ascii_digit()) {
            return Err(IdeError::invalid(format!(
                "invalid component path `{path}`; expected format like `w0/0/2/1` or `0/2/1`"
            )));
        }
    }
    Ok(())
}

/// Detects whether a user prompt is asking to inspect or control local macOS desktop UI components.
///
/// Designed to avoid false positives on regular frontend/React/CSS component work while reliably
/// triggering on macOS GUI automation, System Events / Accessibility, and local desktop app control.
pub fn detect_local_ui_intent(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();

    // Strong unambiguous signals (English + Chinese).
    const STRONG_TRIGGERS: &[&str] = &[
        "osascript",
        "applescript",
        "jxa",
        "system events",
        "axuielement",
        "axbutton",
        "axtextfield",
        "axwindow",
        "macos_ui_inspect",
        "macos_ui_control",
        "macos ui",
        "mac ui",
        "accessibility tree",
        "ui automation",
        "gui automation",
        "desktop automation",
        "操控桌面",
        "桌面操控",
        "本地操控",
        "操作本地应用",
        "操控本地应用",
        "操作桌面应用",
        "操控桌面应用",
        "控制桌面应用",
        "控制本地应用",
        "获取桌面组件",
        "获取窗口组件",
        "获取界面组件",
        "窗口控件",
        "控件树",
        "组件树",
        "模拟点击",
        "模拟按键",
        "自动点击",
        "辅助功能",
        "菜单栏点击",
    ];
    if STRONG_TRIGGERS.iter().any(|k| lower.contains(k)) {
        return true;
    }

    // Compound signal: requires BOTH a local desktop/macOS target AND an inspect/control action.
    const DESKTOP_CONTEXT: &[&str] = &[
        "macos",
        "mac端",
        "mac 端",
        "本地应用",
        "桌面应用",
        "客户端窗口",
        "系统弹窗",
        "菜单栏",
        "微信",
        "wechat",
        "finder",
        "访达",
        "safari",
        "chrome",
        "slack",
        "飞书",
        "钉钉",
        "system settings",
        "系统设置",
        "frontmost",
        "menu bar",
        "desktop app",
        "mac app",
        "native app",
    ];
    const UI_ACTION: &[&str] = &[
        "点击",
        "点一下",
        "按下",
        "输入",
        "填写",
        "勾选",
        "切换",
        "打开窗口",
        "激活窗口",
        "获取组件",
        "获取控件",
        "获取元素",
        "查找组件",
        "查找按钮",
        "操控",
        "操作",
        "快捷键",
        "click",
        "press",
        "type into",
        "keystroke",
        "inspect",
        "ui element",
        "ui component",
        "activate",
        "focus",
        "select menu",
    ];
    DESKTOP_CONTEXT.iter().any(|c| lower.contains(c)) && UI_ACTION.iter().any(|a| lower.contains(a))
}

/// Runs `macos_ui_inspect` via `osascript -l JavaScript`.
pub async fn inspect(req: InspectRequest, cancel: CancellationToken) -> IdeResult<Value> {
    let req = req.normalized();
    let payload = serde_json::to_string(&req).map_err(|e| IdeError::internal(e.to_string()))?;
    run_jxa(INSPECT_JXA, &payload, req.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS), cancel).await
}

/// Runs `macos_ui_control` via `osascript -l JavaScript`.
pub async fn control(req: ControlRequest, cancel: CancellationToken) -> IdeResult<Value> {
    let req = req.validate_and_normalize()?;
    let payload = serde_json::to_string(&req).map_err(|e| IdeError::internal(e.to_string()))?;
    run_jxa(CONTROL_JXA, &payload, req.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS), cancel).await
}

#[cfg(not(target_os = "macos"))]
async fn run_jxa(_script: &str, _payload: &str, _timeout_ms: u64, _cancel: CancellationToken) -> IdeResult<Value> {
    Err(IdeError::unavailable("macOS UI osascript tools are only available on macOS"))
}

#[cfg(target_os = "macos")]
async fn run_jxa(script: &str, payload: &str, timeout_ms: u64, cancel: CancellationToken) -> IdeResult<Value> {
    if cancel.is_cancelled() {
        return Err(IdeError::cancelled());
    }

    let mut cmd = tokio::process::Command::new("/usr/bin/osascript");
    cmd.arg("-l")
        .arg("JavaScript")
        .arg("-e")
        .arg(script)
        .arg("--")
        .arg(payload)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let child = cmd.spawn().map_err(|e| IdeError::internal(format!("failed to spawn /usr/bin/osascript: {e}")))?;

    let output = tokio::select! {
        _ = cancel.cancelled() => {
            return Err(IdeError::cancelled());
        }
        res = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()) => {
            match res {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => return Err(IdeError::internal(format!("osascript failed: {e}"))),
                Err(_) => {
                    return Err(IdeError::unavailable(format!(
                        "osascript timed out after {timeout_ms}ms (the target app may be unresponsive or waiting on a modal)"
                    )));
                }
            }
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();

    if !output.status.success() {
        return Err(format_osascript_error(&stderr, &stdout));
    }

    if stdout.is_empty() {
        return Err(IdeError::internal("osascript returned empty output"));
    }

    let parsed: Value = serde_json::from_str(&stdout)
        .map_err(|e| IdeError::internal(format!("failed to parse osascript JSON output: {e} (raw: {stdout})")))?;

    if let Some(err_msg) = parsed.get("error").and_then(Value::as_str) {
        return Err(format_osascript_error(err_msg, ""));
    }

    Ok(parsed)
}

#[cfg(target_os = "macos")]
fn format_osascript_error(stderr: &str, stdout: &str) -> IdeError {
    let raw = if !stderr.is_empty() { stderr } else { stdout };
    let lower = raw.to_ascii_lowercase();
    if lower.contains("assistive access")
        || lower.contains("-25211")
        || lower.contains("-1719")
        || lower.contains("not authorized to send apple events")
        || lower.contains("-1743")
    {
        return IdeError::unavailable(format!(
            "macOS Accessibility / Automation permission required. Grant access to ThoughtWorks in \
             System Settings › Privacy & Security › Accessibility (and Automation › System Events), then retry. \
             (details: {raw})"
        ));
    }
    IdeError::invalid(format!("macOS UI osascript error: {raw}"))
}

#[cfg(target_os = "macos")]
const INSPECT_JXA: &str = r#"
function run(argv) {
  var req = JSON.parse(argv[0]);
  var se = Application("System Events");
  se.includeStandardAdditions = false;

  function safe(fn, fallback) {
    try {
      var v = fn();
      return v === undefined || v === null ? fallback : v;
    } catch (e) {
      return fallback;
    }
  }

  function safeStr(fn) {
    var v = safe(fn, null);
    if (v === null) return null;
    try {
      var s = String(v);
      return s.length > 0 ? s : null;
    } catch (e) {
      return null;
    }
  }

  function safeNumPair(fn) {
    var v = safe(fn, null);
    if (!v || v.length < 2) return null;
    var a = Number(v[0]);
    var b = Number(v[1]);
    return (isFinite(a) && isFinite(b)) ? [Math.round(a), Math.round(b)] : null;
  }

  function findProcess(appName) {
    if (!appName) {
      var fronts = se.applicationProcesses.whose({ frontmost: true })();
      if (fronts.length > 0) return fronts[0];
      throw new Error("No frontmost application found");
    }
    var byName = se.applicationProcesses.whose({ name: appName })();
    if (byName.length > 0) return byName[0];
    var byBundle = se.applicationProcesses.whose({ bundleIdentifier: appName })();
    if (byBundle.length > 0) return byBundle[0];
    var needle = appName.toLowerCase();
    var all = se.applicationProcesses.whose({ backgroundOnly: false })();
    for (var i = 0; i < all.length; i++) {
      var n = safeStr(function () { return all[i].name(); });
      var b = safeStr(function () { return all[i].bundleIdentifier(); });
      if ((n && n.toLowerCase().indexOf(needle) !== -1) || (b && b.toLowerCase().indexOf(needle) !== -1)) {
        return all[i];
      }
    }
    throw new Error("Application not found or not running: " + appName);
  }

  function resolveWindow(proc, winIdx, winTitle) {
    var wins = safe(function () { return proc.windows(); }, []);
    if (!wins || wins.length === 0) {
      throw new Error("Application has no accessible windows: " + safeStr(function () { return proc.name(); }));
    }
    if (winTitle) {
      var needle = winTitle.toLowerCase();
      for (var i = 0; i < wins.length; i++) {
        var t = safeStr(function () { return wins[i].title(); }) || safeStr(function () { return wins[i].name(); }) || "";
        if (t.toLowerCase().indexOf(needle) !== -1) {
          return { win: wins[i], index: i };
        }
      }
      throw new Error("Window matching title not found: " + winTitle);
    }
    var idx = typeof winIdx === "number" ? winIdx : 0;
    if (idx < 0 || idx >= wins.length) {
      throw new Error("Window index out of range: " + idx + " (window count: " + wins.length + ")");
    }
    return { win: wins[idx], index: idx };
  }

  var INTERACTIVE_ROLES = {
    AXButton: 1, AXTextField: 1, AXTextArea: 1, AXSearchField: 1, AXCheckBox: 1,
    AXRadioButton: 1, AXPopUpButton: 1, AXComboBox: 1, AXMenuButton: 1, AXMenuItem: 1,
    AXTab: 1, AXLink: 1, AXSlider: 1, AXIncrementor: 1, AXSwitch: 1, AXSegmentedControl: 1,
    AXDisclosureTriangle: 1, AXColorWell: 1, AXDateField: 1, AXOutline: 1, AXRow: 1, AXCell: 1
  };

  function describeElement(el, path) {
    var role = safeStr(function () { return el.role(); });
    var subrole = safeStr(function () { return el.subrole(); });
    var name = safeStr(function () { return el.name(); });
    var title = safeStr(function () { return el.title(); });
    var desc = safeStr(function () { return el.description(); });
    var help = safeStr(function () { return el.help(); });
    var enabled = safe(function () { return Boolean(el.enabled()); }, null);
    var focused = safe(function () { return Boolean(el.focused()); }, false);
    var pos = safeNumPair(function () { return el.position(); });
    var size = safeNumPair(function () { return el.size(); });
    var identifier = safeStr(function () { return el.attributes.byName("AXIdentifier").value(); });
    var val = safe(function () {
      var v = el.value();
      if (v === null || v === undefined) return null;
      if (typeof v === "string") return v.length > 160 ? v.slice(0, 160) + "…" : v;
      if (typeof v === "number" || typeof v === "boolean") return v;
      return null;
    }, null);
    var actions = safe(function () {
      var list = el.actions();
      var out = [];
      for (var i = 0; i < list.length; i++) {
        var an = safeStr(function () { return list[i].name(); });
        if (an) out.push(an);
      }
      return out;
    }, []);
    var node = { path: path };
    if (role) node.role = role;
    if (subrole) node.subrole = subrole;
    if (name) node.name = name;
    if (title && title !== name) node.title = title;
    if (desc) node.description = desc;
    if (identifier) node.identifier = identifier;
    if (help) node.help = help;
    if (val !== null) node.value = val;
    if (enabled !== null) node.enabled = enabled;
    if (focused) node.focused = true;
    if (pos) node.position = pos;
    if (size) node.size = size;
    if (actions.length > 0) node.actions = actions;
    return node;
  }

  try {
    var mode = req.mode || "tree";

    if (mode === "apps") {
      var procs = se.applicationProcesses.whose({ backgroundOnly: false })();
      var apps = [];
      for (var i = 0; i < procs.length; i++) {
        var p = procs[i];
        apps.push({
          name: safeStr(function () { return p.name(); }),
          bundleId: safeStr(function () { return p.bundleIdentifier(); }),
          pid: safe(function () { return p.unixId(); }, null),
          frontmost: safe(function () { return Boolean(p.frontmost()); }, false),
          visible: safe(function () { return Boolean(p.visible()); }, true),
          windowCount: safe(function () { return p.windows.length; }, 0)
        });
      }
      return JSON.stringify({ mode: "apps", count: apps.length, apps: apps });
    }

    if (mode === "focused") {
      var proc = findProcess(null);
      var appName = safeStr(function () { return proc.name(); });
      var bundleId = safeStr(function () { return proc.bundleIdentifier(); });
      var focusedWin = safe(function () { return proc.attributes.byName("AXFocusedWindow").value(); }, null);
      var focusedEl = safe(function () { return proc.attributes.byName("AXFocusedUIElement").value(); }, null);
      return JSON.stringify({
        mode: "focused",
        app: appName,
        bundleId: bundleId,
        window: focusedWin ? {
          title: safeStr(function () { return focusedWin.title(); }) || safeStr(function () { return focusedWin.name(); }),
          position: safeNumPair(function () { return focusedWin.position(); }),
          size: safeNumPair(function () { return focusedWin.size(); })
        } : null,
        element: focusedEl ? describeElement(focusedEl, "focused") : null
      });
    }

    var proc = findProcess(req.app);
    var appName = safeStr(function () { return proc.name(); });
    var bundleId = safeStr(function () { return proc.bundleIdentifier(); });

    if (mode === "windows") {
      var wins = safe(function () { return proc.windows(); }, []);
      var out = [];
      for (var i = 0; i < wins.length; i++) {
        var w = wins[i];
        out.push({
          windowIndex: i,
          title: safeStr(function () { return w.title(); }) || safeStr(function () { return w.name(); }),
          role: safeStr(function () { return w.role(); }),
          subrole: safeStr(function () { return w.subrole(); }),
          focused: safe(function () { return Boolean(w.focused()); }, false),
          position: safeNumPair(function () { return w.position(); }),
          size: safeNumPair(function () { return w.size(); })
        });
      }
      return JSON.stringify({ mode: "windows", app: appName, bundleId: bundleId, count: out.length, windows: out });
    }

    if (mode === "menus") {
      var bars = safe(function () { return proc.menuBars(); }, []);
      var menus = [];
      if (bars.length > 0) {
        var items = safe(function () { return bars[0].menuBarItems(); }, []);
        for (var i = 0; i < items.length; i++) {
          var topName = safeStr(function () { return items[i].name(); }) || safeStr(function () { return items[i].title(); });
          if (!topName) continue;
          var subNames = [];
          var subMenus = safe(function () { return items[i].menus(); }, []);
          if (subMenus.length > 0) {
            var mis = safe(function () { return subMenus[0].menuItems(); }, []);
            for (var j = 0; j < mis.length; j++) {
              var mn = safeStr(function () { return mis[j].name(); }) || safeStr(function () { return mis[j].title(); });
              var en = safe(function () { return Boolean(mis[j].enabled()); }, true);
              if (mn) subNames.push(en ? mn : mn + " (disabled)");
            }
          }
          menus.push({ name: topName, items: subNames });
        }
      }
      return JSON.stringify({ mode: "menus", app: appName, bundleId: bundleId, menus: menus });
    }

    // Default: "tree"
    var resolved = resolveWindow(proc, req.windowIndex, req.windowTitle);
    var win = resolved.win;
    var winIdx = resolved.index;
    var winTitle = safeStr(function () { return win.title(); }) || safeStr(function () { return win.name(); });
    var maxDepth = req.maxDepth || 4;
    var maxNodes = req.maxNodes || 120;
    var roleFilter = req.role ? req.role.toLowerCase() : null;
    var queryFilter = req.query ? req.query.toLowerCase() : null;
    var interactiveOnly = Boolean(req.interactiveOnly);

    var nodes = [];
    var truncated = false;

    function matchesFilters(node) {
      if (roleFilter) {
        var r = (node.role || "").toLowerCase();
        if (r !== roleFilter && r !== ("ax" + roleFilter)) return false;
      }
      if (interactiveOnly) {
        var isRoleInteractive = Boolean(node.role && INTERACTIVE_ROLES[node.role]);
        var hasAction = Array.isArray(node.actions) && node.actions.length > 0;
        if (!isRoleInteractive && !hasAction) return false;
      }
      if (queryFilter) {
        var hay = [node.name, node.title, node.description, node.identifier, node.help, typeof node.value === "string" ? node.value : ""]
          .filter(Boolean).join(" ").toLowerCase();
        if (hay.indexOf(queryFilter) === -1) return false;
      }
      return true;
    }

    function walk(el, path, depth) {
      if (nodes.length >= maxNodes) {
        truncated = true;
        return;
      }
      var node = describeElement(el, path);
      if (matchesFilters(node)) {
        nodes.push(node);
        if (nodes.length >= maxNodes) {
          truncated = true;
          return;
        }
      }
      if (depth >= maxDepth) return;
      var children = safe(function () { return el.uiElements(); }, []);
      for (var i = 0; i < children.length; i++) {
        if (nodes.length >= maxNodes) {
          truncated = true;
          break;
        }
        walk(children[i], path + "/" + i, depth + 1);
      }
    }

    var rootChildren = safe(function () { return win.uiElements(); }, []);
    for (var i = 0; i < rootChildren.length; i++) {
      if (nodes.length >= maxNodes) {
        truncated = true;
        break;
      }
      walk(rootChildren[i], "w" + winIdx + "/" + i, 1);
    }

    return JSON.stringify({
      mode: "tree",
      app: appName,
      bundleId: bundleId,
      windowIndex: winIdx,
      windowTitle: winTitle,
      count: nodes.length,
      truncated: truncated,
      nodes: nodes
    });
  } catch (e) {
    return JSON.stringify({ error: String(e && e.message ? e.message : e) });
  }
}
"#;

#[cfg(target_os = "macos")]
const CONTROL_JXA: &str = r#"
function run(argv) {
  var req = JSON.parse(argv[0]);
  var se = Application("System Events");
  se.includeStandardAdditions = false;

  function safe(fn, fallback) {
    try {
      var v = fn();
      return v === undefined || v === null ? fallback : v;
    } catch (e) {
      return fallback;
    }
  }

  function safeStr(fn) {
    var v = safe(fn, null);
    if (v === null) return null;
    try {
      var s = String(v);
      return s.length > 0 ? s : null;
    } catch (e) {
      return null;
    }
  }

  function findProcess(appName) {
    if (!appName) {
      var fronts = se.applicationProcesses.whose({ frontmost: true })();
      if (fronts.length > 0) return fronts[0];
      throw new Error("No frontmost application found");
    }
    var byName = se.applicationProcesses.whose({ name: appName })();
    if (byName.length > 0) return byName[0];
    var byBundle = se.applicationProcesses.whose({ bundleIdentifier: appName })();
    if (byBundle.length > 0) return byBundle[0];
    var needle = appName.toLowerCase();
    var all = se.applicationProcesses.whose({ backgroundOnly: false })();
    for (var i = 0; i < all.length; i++) {
      var n = safeStr(function () { return all[i].name(); });
      var b = safeStr(function () { return all[i].bundleIdentifier(); });
      if ((n && n.toLowerCase().indexOf(needle) !== -1) || (b && b.toLowerCase().indexOf(needle) !== -1)) {
        return all[i];
      }
    }
    throw new Error("Application not found or not running: " + appName);
  }

  function activateApp(appName) {
    try {
      var app = Application(appName);
      app.activate();
    } catch (e) {
      var proc = findProcess(appName);
      proc.frontmost = true;
    }
  }

  function resolveWindow(proc, winIdx, winTitle) {
    var wins = safe(function () { return proc.windows(); }, []);
    if (!wins || wins.length === 0) {
      throw new Error("Application has no accessible windows");
    }
    if (winTitle) {
      var needle = winTitle.toLowerCase();
      for (var i = 0; i < wins.length; i++) {
        var t = safeStr(function () { return wins[i].title(); }) || safeStr(function () { return wins[i].name(); }) || "";
        if (t.toLowerCase().indexOf(needle) !== -1) return { win: wins[i], index: i };
      }
      throw new Error("Window matching title not found: " + winTitle);
    }
    var idx = typeof winIdx === "number" ? winIdx : 0;
    if (idx < 0 || idx >= wins.length) {
      throw new Error("Window index out of range: " + idx);
    }
    return { win: wins[idx], index: idx };
  }

  function resolveByPath(proc, pathStr, defaultWinIdx, winTitle) {
    var segs = pathStr.split("/").filter(Boolean);
    var winIdx = defaultWinIdx;
    if (segs.length > 0 && segs[0].charAt(0) === "w") {
      winIdx = parseInt(segs[0].slice(1), 10);
      segs = segs.slice(1);
    }
    var resolved = resolveWindow(proc, winIdx, winTitle);
    var cur = resolved.win;
    for (var i = 0; i < segs.length; i++) {
      var idx = parseInt(segs[i], 10);
      var children = safe(function () { return cur.uiElements(); }, []);
      if (idx < 0 || idx >= children.length) {
        throw new Error("Component path segment out of range at index " + idx + " in path " + pathStr);
      }
      cur = children[idx];
    }
    return { el: cur, path: pathStr };
  }

  function resolveByMatcher(proc, winIdx, winTitle, role, query, matchIndex) {
    var resolved = resolveWindow(proc, winIdx, winTitle);
    var roleFilter = role ? role.toLowerCase() : null;
    var queryFilter = query ? query.toLowerCase() : null;
    var targetIdx = typeof matchIndex === "number" ? matchIndex : 0;
    var matched = 0;
    var found = null;
    var visited = 0;

    function walk(el, path, depth) {
      if (found || visited >= 600 || depth > 7) return;
      visited++;
      var r = (safeStr(function () { return el.role(); }) || "").toLowerCase();
      var roleOk = !roleFilter || r === roleFilter || r === ("ax" + roleFilter);
      var queryOk = true;
      if (queryFilter) {
        var hay = [
          safeStr(function () { return el.name(); }),
          safeStr(function () { return el.title(); }),
          safeStr(function () { return el.description(); }),
          safeStr(function () { return el.attributes.byName("AXIdentifier").value(); }),
          safeStr(function () { return el.help(); })
        ].filter(Boolean).join(" ").toLowerCase();
        queryOk = hay.indexOf(queryFilter) !== -1;
      }
      if (roleOk && queryOk) {
        if (matched === targetIdx) {
          found = { el: el, path: path };
          return;
        }
        matched++;
      }
      var children = safe(function () { return el.uiElements(); }, []);
      for (var i = 0; i < children.length; i++) {
        walk(children[i], path + "/" + i, depth + 1);
        if (found) return;
      }
    }

    var roots = safe(function () { return resolved.win.uiElements(); }, []);
    for (var i = 0; i < roots.length; i++) {
      walk(roots[i], "w" + resolved.index + "/" + i, 1);
      if (found) break;
    }
    if (!found) {
      throw new Error("No matching UI component found (role=" + (role || "*") + ", query=" + (query || "*") + ")");
    }
    return found;
  }

  function resolveTarget(proc) {
    if (req.path) {
      return resolveByPath(proc, req.path, req.windowIndex, req.windowTitle);
    }
    return resolveByMatcher(proc, req.windowIndex, req.windowTitle, req.role, req.query, req.matchIndex);
  }

  function elementSummary(el, path) {
    return {
      path: path,
      role: safeStr(function () { return el.role(); }),
      name: safeStr(function () { return el.name(); }),
      title: safeStr(function () { return el.title(); })
    };
  }

  try {
    var action = req.action;

    if (action === "activate") {
      activateApp(req.app);
      var proc = findProcess(req.app);
      if (req.windowTitle || typeof req.windowIndex === "number") {
        var resWin = resolveWindow(proc, req.windowIndex, req.windowTitle);
        safe(function () { resWin.win.actions.byName("AXRaise").perform(); }, null);
      }
      return JSON.stringify({
        ok: true,
        action: "activate",
        app: safeStr(function () { return proc.name(); })
      });
    }

    if (req.activateFirst && req.app) {
      activateApp(req.app);
      delay(0.08);
    }

    var proc = findProcess(req.app);
    var appName = safeStr(function () { return proc.name(); });

    if (action === "menu_click") {
      var menuPath = req.menuPath || [];
      var bar = proc.menuBars[0];
      var topItem = bar.menuBarItems.byName(menuPath[0]);
      if (menuPath.length === 1) {
        topItem.click();
      } else {
        var curMenu = topItem.menus[0];
        for (var i = 1; i < menuPath.length - 1; i++) {
          curMenu = curMenu.menuItems.byName(menuPath[i]).menus[0];
        }
        curMenu.menuItems.byName(menuPath[menuPath.length - 1]).click();
      }
      return JSON.stringify({ ok: true, action: "menu_click", app: appName, menuPath: menuPath });
    }

    if (action === "keystroke") {
      var modMap = {
        command: "command down",
        shift: "shift down",
        option: "option down",
        control: "control down"
      };
      var using = (req.modifiers || []).map(function (m) { return modMap[m]; }).filter(Boolean);
      var opts = using.length > 0 ? { using: using } : {};
      if (typeof req.keyCode === "number") {
        se.keyCode(req.keyCode, opts);
      } else {
        se.keystroke(String(req.value), opts);
      }
      return JSON.stringify({
        ok: true,
        action: "keystroke",
        app: appName,
        keyCode: typeof req.keyCode === "number" ? req.keyCode : null,
        modifiers: req.modifiers || []
      });
    }

    var target = resolveTarget(proc);
    var el = target.el;

    if (action === "focus") {
      el.focused = true;
      return JSON.stringify({ ok: true, action: "focus", app: appName, target: elementSummary(el, target.path) });
    }

    if (action === "set_value") {
      safe(function () { el.focused = true; }, null);
      el.value = req.value;
      return JSON.stringify({
        ok: true,
        action: "set_value",
        app: appName,
        target: elementSummary(el, target.path),
        value: safe(function () { return el.value(); }, req.value)
      });
    }

    if (action === "perform_action") {
      el.actions.byName(req.axAction).perform();
      return JSON.stringify({
        ok: true,
        action: "perform_action",
        axAction: req.axAction,
        app: appName,
        target: elementSummary(el, target.path)
      });
    }

    if (action === "click") {
      var performed = false;
      try {
        el.actions.byName("AXPress").perform();
        performed = true;
      } catch (e) {
        el.click();
        performed = true;
      }
      return JSON.stringify({
        ok: performed,
        action: "click",
        app: appName,
        target: elementSummary(el, target.path)
      });
    }

    return JSON.stringify({ error: "Unsupported action: " + action });
  } catch (e) {
    return JSON.stringify({ error: String(e && e.message ? e.message : e) });
  }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_local_macos_ui_intent() {
        assert!(detect_local_ui_intent("帮我用 osascript 获取 Safari 当前窗口的按钮"));
        assert!(detect_local_ui_intent("请操控本地应用微信并点击发送按钮"));
        assert!(detect_local_ui_intent("获取系统设置窗口的控件树"));
        assert!(detect_local_ui_intent("Please inspect Finder window UI elements and click the New Folder button"));
        assert!(detect_local_ui_intent("点击菜单栏的文件 -> 新建窗口"));
        assert!(detect_local_ui_intent("Use AppleScript or System Events to press OK"));
    }

    #[test]
    fn avoids_false_positives_on_code_editing_prompts() {
        assert!(!detect_local_ui_intent("请帮我修改 React 的 Button 组件样式"));
        assert!(!detect_local_ui_intent("Fix the click handler in GatewayBindings.tsx"));
        assert!(!detect_local_ui_intent("Run cargo test and check compiler warnings"));
        assert!(!detect_local_ui_intent("解释一下这个函数的实现"));
    }

    #[test]
    fn validates_component_paths() {
        assert!(validate_component_path("w0/0/2/1").is_ok());
        assert!(validate_component_path("0/1/3").is_ok());
        assert!(validate_component_path("w12/0").is_ok());
        assert!(validate_component_path("").is_err());
        assert!(validate_component_path("w0/foo/1").is_err());
        assert!(validate_component_path("w/0").is_err());
    }

    #[test]
    fn validates_control_requests() {
        let missing_app = ControlRequest {
            action: ControlAction::Activate,
            app: None,
            window_index: None,
            window_title: None,
            path: None,
            role: None,
            query: None,
            match_index: None,
            value: None,
            key_code: None,
            modifiers: vec![],
            menu_path: vec![],
            ax_action: None,
            activate_first: None,
            timeout_ms: None,
        };
        assert!(missing_app.validate_and_normalize().is_err());

        let valid_click = ControlRequest {
            action: ControlAction::Click,
            app: Some("Finder".into()),
            window_index: Some(0),
            window_title: None,
            path: Some("w0/0/1".into()),
            role: None,
            query: None,
            match_index: None,
            value: None,
            key_code: None,
            modifiers: vec![],
            menu_path: vec![],
            ax_action: None,
            activate_first: None,
            timeout_ms: None,
        };
        assert!(valid_click.validate_and_normalize().is_ok());

        let valid_key = ControlRequest {
            action: ControlAction::Keystroke,
            app: Some("Safari".into()),
            window_index: None,
            window_title: None,
            path: None,
            role: None,
            query: None,
            match_index: None,
            value: Some("l".into()),
            key_code: None,
            modifiers: vec!["cmd".into(), "SHIFT".into()],
            menu_path: vec![],
            ax_action: None,
            activate_first: None,
            timeout_ms: None,
        };
        let norm = valid_key.validate_and_normalize().unwrap();
        assert_eq!(norm.modifiers, vec!["command", "shift"]);
        assert_eq!(norm.activate_first, Some(true));
    }
}
