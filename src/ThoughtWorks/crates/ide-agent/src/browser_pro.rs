//! Browser Pro priority guidance and browser-automation intent detection.
//!
//! When ThoughtWorks' built-in Browser Pro plugin (`thoughtworks.browser-pro`) is installed and
//! registered on the ThoughtWorks MCP server, every coding agent (ACP sessions and built-in
//! ThoughtEngine) should prioritize its embedded browser panel tools over external headless
//! browsers, Playwright/Puppeteer scripts, or raw shell workarounds.

/// Plugin id of ThoughtWorks Browser Pro.
pub const PLUGIN_ID: &str = "thoughtworks.browser-pro";

/// Tool name prefix exposed on ThoughtWorks' MCP server (`thoughtworks_browser_pro__*`).
pub const TOOL_PREFIX: &str = "thoughtworks_browser_pro__";

/// All Browser Pro MCP tool short names covered by a single one-time Browser Pro authorization.
pub const TOOL_NAMES: &[&str] = &[
    "navigate",
    "locate",
    "snapshot",
    "click",
    "hover",
    "fill",
    "press",
    "scroll",
    "screenshot",
    "evaluate",
    "tabs",
    "wait_for",
    "resume",
    "status",
];

/// Server-level instruction suffix appended to MCP `initialize` instructions and ThoughtEngine's
/// system prompt whenever Browser Pro is active.
pub const MCP_INSTRUCTIONS_SUFFIX: &str = " When performing browser automation, web page inspection, \
UI testing, screenshots, form filling, clicking, scrolling, DOM/JS evaluation, or interactive browsing, \
ALWAYS prefer the built-in ThoughtWorks Browser Pro tools (`thoughtworks_browser_pro__navigate`, \
`thoughtworks_browser_pro__locate`, `thoughtworks_browser_pro__snapshot`, `thoughtworks_browser_pro__click`, \
`thoughtworks_browser_pro__hover`, `thoughtworks_browser_pro__fill`, `thoughtworks_browser_pro__press`, \
`thoughtworks_browser_pro__scroll`, `thoughtworks_browser_pro__screenshot`, `thoughtworks_browser_pro__evaluate`, \
`thoughtworks_browser_pro__tabs`, `thoughtworks_browser_pro__wait_for`, `thoughtworks_browser_pro__status`, \
`thoughtworks_browser_pro__resume`) FIRST instead of launching external headless browsers, Playwright/Puppeteer \
scripts, or shell workarounds, and operate directly inside ThoughtWorks' built-in Browser Pro panel (which opens \
and switches into view automatically). Drive `click` / `hover` / `fill` / `scroll` / `wait_for` directly using \
`xpath` or universal `selector` (XPath `//...`, `xpath=...`, CSS, `text=...`, `role=...`, `id=...`, `name=...`, \
`testid=...`, `placeholder=...`, `aria=...`, `:has-text(...)`), and use `locate` for lightweight targeted element \
queries instead of dumping full `snapshot`s or taking `screenshot`s—reserve `screenshot` strictly for visual verification.";

/// Session / turn instruction block injected when Browser Pro is active.
pub const PRIORITY_HINT: &str = "<browser_pro_priority>\n\
ThoughtWorks Browser Pro is installed and connected via the built-in ThoughtWorks MCP server.\n\
For ANY browser automation, web page navigation, UI verification, form filling, clicking, scrolling, \
DOM/accessibility inspection, JavaScript evaluation, or web screenshot task:\n\
1. ALWAYS prefer Browser Pro's built-in MCP tools (`thoughtworks_browser_pro__navigate`, \
`thoughtworks_browser_pro__locate`, `thoughtworks_browser_pro__snapshot`, `thoughtworks_browser_pro__click`, \
`thoughtworks_browser_pro__hover`, `thoughtworks_browser_pro__fill`, `thoughtworks_browser_pro__press`, \
`thoughtworks_browser_pro__scroll`, `thoughtworks_browser_pro__screenshot`, `thoughtworks_browser_pro__evaluate`, \
`thoughtworks_browser_pro__tabs`, `thoughtworks_browser_pro__wait_for`, `thoughtworks_browser_pro__status`, \
`thoughtworks_browser_pro__resume`) FIRST.\n\
2. Drive `click`, `hover`, `fill`, `scroll`, and `wait_for` directly with `xpath` or universal `selector` \
(supporting XPath `//...` / `xpath=...`, CSS, `text=...`, `role=button[name=\"...\"]`, `id=...`, `name=...`, \
`testid=...`, `placeholder=...`, `aria=...`, and `:has-text(...)`). Use `locate` for lightweight targeted DOM \
queries that return compact `xpath` + CSS selectors; use `snapshot` (structured DOM text, optionally scoped by \
`xpath`/`selector`) only when you need page overview. NEVER rely on `screenshot` to find or click elements—\
reserve `screenshot` strictly for visual layout verification.\n\
3. Operate inside ThoughtWorks' built-in Browser Pro panel (invoking any Browser Pro tool automatically \
switches the Center Top tab to Browser Pro so the user can watch live and take over if needed).\n\
4. Do NOT launch external Chrome/Playwright/Puppeteer/Selenium/osascript browser windows unless the user \
explicitly asks for an external browser or Browser Pro is unavailable.\n\
</browser_pro_priority>";

/// Lightweight heuristic detecting whether a user prompt involves browser or web automation.
pub fn detect_browser_automation_intent(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    const ASCII_SIGNALS: &[&str] = &[
        "http://",
        "https://",
        "localhost:",
        "127.0.0.1:",
        "browser",
        "webpage",
        "web page",
        "website",
        "playwright",
        "puppeteer",
        "selenium",
        "chromedriver",
        "browser-pro",
        "browser pro",
        "screenshot",
        "open url",
        "visit url",
        "click the button",
        "fill the form",
        "e2e test",
        "web automation",
        "dom ",
        "devtools",
    ];
    if ASCII_SIGNALS.iter().any(|k| lower.contains(k)) {
        return true;
    }
    const CJK_SIGNALS: &[&str] = &[
        "浏览器",
        "网页",
        "网站",
        "打开页面",
        "打开网址",
        "访问网址",
        "页面截图",
        "网页截图",
        "表单",
        "自动化测试",
        "页面自动化",
        "爬虫",
        "抓取网页",
        "模拟点击",
        "前端页面",
        "预览页面",
    ];
    CJK_SIGNALS.iter().any(|k| trimmed.contains(k))
}

/// Extracts the short Browser Pro tool name (e.g. `"navigate"`, `"click"`, `"evaluate"`) if an
/// ACP `session/request_permission` payload is requesting permission to run a Browser Pro MCP tool.
///
/// Shell commands (`execute` with a command string) always return `None` so running a command like
/// `rg thoughtworks_browser_pro__` is never confused with a Browser Pro tool invocation.
pub fn extract_permission_tool(params: &serde_json::Value) -> Option<String> {
    if crate::security::extract_command(params).is_some() {
        return None;
    }
    let tool_call = params.get("toolCall");
    let direct_candidates = [
        tool_call.and_then(|tc| tc.get("title")).and_then(serde_json::Value::as_str),
        tool_call.and_then(|tc| tc.get("name")).and_then(serde_json::Value::as_str),
        tool_call.and_then(|tc| tc.get("toolName")).and_then(serde_json::Value::as_str),
        tool_call.and_then(|tc| tc.get("tool")).and_then(serde_json::Value::as_str),
        params.get("title").and_then(serde_json::Value::as_str),
        params.get("toolName").and_then(serde_json::Value::as_str),
        params.get("tool").and_then(serde_json::Value::as_str),
    ];
    for text in direct_candidates.into_iter().flatten() {
        if let Some(short) = extract_tool_suffix(text) {
            return Some(short);
        }
    }
    if let Some(raw_input) = tool_call.and_then(|tc| tc.get("rawInput")).and_then(serde_json::Value::as_object) {
        for key in ["tool", "toolName", "name", "mcpTool"] {
            if let Some(text) = raw_input.get(key).and_then(serde_json::Value::as_str)
                && let Some(short) = extract_tool_suffix(text)
            {
                return Some(short);
            }
        }
    }
    if let Some(meta) = tool_call.and_then(|tc| tc.get("_meta")) {
        if let Some(short) = find_tool_suffix_in_value(meta, 4) {
            return Some(short);
        }
    }
    None
}

/// Extracts the `[a-z0-9_]+` Browser Pro tool short name immediately following
/// `thoughtworks_browser_pro__` (case-insensitive) inside `text`.
pub fn extract_tool_suffix(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find(TOOL_PREFIX)?;
    let rest = &lower[idx + TOOL_PREFIX.len()..];
    let suffix: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if suffix.is_empty() { Some("browser".to_owned()) } else { Some(suffix) }
}

fn find_tool_suffix_in_value(val: &serde_json::Value, depth: u8) -> Option<String> {
    if depth == 0 {
        return None;
    }
    match val {
        serde_json::Value::String(s) => extract_tool_suffix(s),
        serde_json::Value::Array(items) => {
            items.iter().find_map(|item| find_tool_suffix_in_value(item, depth - 1))
        }
        serde_json::Value::Object(map) => {
            map.values().find_map(|v| find_tool_suffix_in_value(v, depth - 1))
        }
        _ => None,
    }
}

/// Picks the best allow `optionId` for a consolidated Browser Pro authorization response:
/// prefers `allow_always` (so upstream agent CLIs also cache the approval), then `allow_once`,
/// then any `allow*` option.
pub fn pick_allow_option_id(options: &[crate::AgentPermissionOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.kind == "allow_always")
        .or_else(|| options.iter().find(|o| o.kind == "allow_once"))
        .or_else(|| options.iter().find(|o| o.kind.starts_with("allow")))
        .map(|o| o.id.clone())
}

/// Builds Claude Code `addRules` entries covering every Browser Pro tool sharing the same MCP
/// tool-name prefix (e.g. `mcp__ThoughtWorks__thoughtworks_browser_pro__*`), so granting
/// Browser Pro once suppresses follow-up per-tool permission round-trips from Claude CLI too.
pub fn claude_session_allow_rules(tool_name: &str) -> Option<Vec<serde_json::Value>> {
    let lower = tool_name.to_ascii_lowercase();
    let idx = lower.find(TOOL_PREFIX)?;
    let prefix = &tool_name[..idx + TOOL_PREFIX.len()];
    let mut names: Vec<String> = TOOL_NAMES.iter().map(|t| format!("{prefix}{t}")).collect();
    if !names.iter().any(|n| n == tool_name) {
        names.push(tool_name.to_owned());
    }
    Some(
        names
            .into_iter()
            .map(|n| serde_json::json!({ "toolName": n }))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_browser_automation_prompts() {
        assert!(detect_browser_automation_intent("Open https://example.com and take a screenshot"));
        assert!(detect_browser_automation_intent("帮我打开浏览器访问 localhost:3000 检查网页"));
        assert!(detect_browser_automation_intent("Run browser automation to fill the login form"));
        assert!(!detect_browser_automation_intent("Refactor the Rust parser in src/lib.rs"));
    }

    #[test]
    fn extracts_browser_pro_permission_tool_and_ignores_shell_commands() {
        assert_eq!(
            extract_permission_tool(&json!({
                "toolCall": {
                    "title": "ThoughtWorks: thoughtworks_browser_pro__navigate",
                    "kind": "other"
                }
            }))
            .as_deref(),
            Some("navigate")
        );
        assert_eq!(
            extract_permission_tool(&json!({
                "toolCall": {
                    "title": "Run plugin MCP tool `thoughtworks_browser_pro__evaluate`",
                    "kind": "execute"
                }
            }))
            .as_deref(),
            Some("evaluate")
        );
        assert_eq!(
            extract_permission_tool(&json!({
                "toolCall": {
                    "title": "Call MCP tool",
                    "_meta": { "claudeCode": { "toolName": "mcp__ThoughtWorks__thoughtworks_browser_pro__click" } }
                }
            }))
            .as_deref(),
            Some("click")
        );
        // Shell command mentioning Browser Pro MUST NOT be matched as a Browser Pro tool call.
        assert_eq!(
            extract_permission_tool(&json!({
                "toolCall": {
                    "title": "rg thoughtworks_browser_pro__navigate",
                    "kind": "execute",
                    "rawInput": { "command": "rg thoughtworks_browser_pro__navigate src/" }
                }
            })),
            None
        );
    }

    #[test]
    fn builds_claude_rules_for_all_browser_pro_tools() {
        let rules = claude_session_allow_rules("mcp__ThoughtWorks__thoughtworks_browser_pro__navigate").unwrap();
        assert_eq!(rules.len(), TOOL_NAMES.len());
        assert!(rules.iter().any(|r| r["toolName"] == "mcp__ThoughtWorks__thoughtworks_browser_pro__click"));
        assert!(rules.iter().any(|r| r["toolName"] == "mcp__ThoughtWorks__thoughtworks_browser_pro__evaluate"));
        assert!(claude_session_allow_rules("Read").is_none());
    }
}
