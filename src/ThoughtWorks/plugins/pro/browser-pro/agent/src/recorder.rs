//! Action recorder, parameterized Wry-executable `.wry.js` generator/parser, and local store.
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const SCRIPT_VERSION: u32 = 1;
pub const DEFAULT_PAUSE_MS: u64 = 900;
pub const MIN_PAUSE_MS: u64 = 100;
pub const MAX_PAUSE_MS: u64 = 10_000;

const MARKER_START: &str = "// @tw-wry-script:start";
const MARKER_END: &str = "// @tw-wry-script:end";

fn default_wait_ms() -> u64 {
    10_000
}

fn default_pause_ms() -> u64 {
    DEFAULT_PAUSE_MS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChoiceOption {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xpath: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StepParam {
    pub key: String,
    pub step_index: usize,
    pub label: String,
    /// `"text" | "password" | "checkbox" | "select" | "multiselect" | "radio" | "choice"`
    pub control: String,
    pub default_value: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ChoiceOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum RecordedStep {
    Navigate {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Click {
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        xpath: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "preferXpath")]
        prefer_xpath: bool,
        #[serde(default)]
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Hover {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        xpath: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "preferXpath")]
        prefer_xpath: bool,
        #[serde(default)]
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Fill {
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        xpath: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "preferXpath")]
        prefer_xpath: bool,
        #[serde(default)]
        index: usize,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "paramKey")]
        param_key: Option<String>,
    },
    Check {
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        xpath: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "preferXpath")]
        prefer_xpath: bool,
        #[serde(default)]
        index: usize,
        checked: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "paramKey")]
        param_key: Option<String>,
    },
    Select {
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        xpath: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "preferXpath")]
        prefer_xpath: bool,
        #[serde(default)]
        index: usize,
        /// `"select" | "multiselect" | "radio" | "choice"`
        control: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        values: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<ChoiceOption>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "paramKey")]
        param_key: Option<String>,
    },
    Press {
        key: String,
    },
    Scroll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        xpath: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not", rename = "preferXpath")]
        prefer_xpath: bool,
        #[serde(default)]
        index: usize,
        #[serde(default)]
        x: f64,
        #[serde(default)]
        y: f64,
    },
    WaitFor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        xpath: Option<String>,
        #[serde(default)]
        index: usize,
        #[serde(default = "default_wait_ms", rename = "timeoutMs")]
        timeout_ms: u64,
    },
    Tabs {
        #[serde(rename = "tabAction")]
        tab_action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
}

impl RecordedStep {
    pub fn summary(&self) -> String {
        match self {
            Self::Navigate { url, label } => {
                format!("打开 {}", label.as_deref().filter(|s| !s.is_empty()).unwrap_or(url))
            }
            Self::Click { selector, xpath, index, label, .. } => {
                let loc = if selector.is_empty() { xpath.as_deref().unwrap_or("") } else { selector.as_str() };
                if let Some(l) = label.as_deref().filter(|s| !s.is_empty()) {
                    format!("点击「{l}」")
                } else if *index > 0 {
                    format!("点击 {loc}[{index}]")
                } else {
                    format!("点击 {loc}")
                }
            }
            Self::Hover { selector, xpath, x, y, label, .. } => {
                if let Some(l) = label.as_deref().filter(|s| !s.is_empty()) {
                    format!("移动至「{l}」")
                } else if let Some(loc) = selector.as_deref().or(xpath.as_deref()) {
                    format!("移动至 {loc}")
                } else {
                    format!("移动至 [{:.0}, {:.0}]", x.unwrap_or(0.0), y.unwrap_or(0.0))
                }
            }
            Self::Fill { selector, xpath, text, label, control, .. } => {
                let fallback = if selector.is_empty() { xpath.as_deref().unwrap_or("") } else { selector.as_str() };
                let target = label.as_deref().filter(|s| !s.is_empty()).unwrap_or(fallback);
                let preview: String = if control.as_deref() == Some("password") {
                    "•".repeat(text.chars().count().min(8))
                } else {
                    text.chars().take(24).collect()
                };
                format!("填写「{target}」: {preview}")
            }
            Self::Check { selector, xpath, checked, label, .. } => {
                let fallback = if selector.is_empty() { xpath.as_deref().unwrap_or("") } else { selector.as_str() };
                let target = label.as_deref().filter(|s| !s.is_empty()).unwrap_or(fallback);
                format!("{}「{target}」", if *checked { "勾选" } else { "取消勾选" })
            }
            Self::Select { selector, xpath, control, value, values, options, label, .. } => {
                let fallback = if selector.is_empty() { xpath.as_deref().unwrap_or("") } else { selector.as_str() };
                let target = label.as_deref().filter(|s| !s.is_empty()).unwrap_or(fallback);
                let display_val = |v: &str| -> String {
                    options
                        .iter()
                        .find(|o| o.value == v || o.label == v)
                        .map(|o| o.label.clone())
                        .unwrap_or_else(|| v.to_owned())
                };
                if control == "multiselect" {
                    let chosen: Vec<String> = values.iter().map(|v| display_val(v)).collect();
                    format!("多选「{target}」: {}", if chosen.is_empty() { "(空)".into() } else { chosen.join(", ") })
                } else {
                    let chosen = value.as_deref().map(display_val).unwrap_or_default();
                    format!("选择「{target}」: {chosen}")
                }
            }
            Self::Press { key } => format!("按键 {key}"),
            Self::Scroll { selector, xpath, x, y, .. } => {
                if let Some(loc) = selector.as_deref().or(xpath.as_deref()) {
                    format!("滚动到 {loc}")
                } else {
                    format!("滚动 [{x:.0}, {y:.0}]")
                }
            }
            Self::WaitFor { text, selector, xpath, .. } => match (xpath.as_deref().or(selector.as_deref()), text.as_deref()) {
                (Some(loc), Some(t)) => format!("等待元素 {loc} 包含「{t}」"),
                (Some(loc), None) => format!("等待元素 {loc}"),
                (None, Some(t)) => format!("等待文本「{t}」"),
                (None, None) => "等待条件".into(),
            },
            Self::Tabs { tab_action, index, .. } => match (tab_action.as_str(), index) {
                ("switch", Some(i)) => format!("切换到标签页 #{i}"),
                ("new", _) => "新建标签页".into(),
                ("close", _) => "关闭标签页".into(),
                _ => format!("标签页 {tab_action}"),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecordingScript {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub created_at: String,
    #[serde(default = "default_pause_ms")]
    pub pause_ms: u64,
    pub steps: Vec<RecordedStep>,
}

impl RecordingScript {
    /// Extracts every user-editable input & choice parameter (text, password, checkbox, select,
    /// multiselect, radio, custom choice) so the replay UI and `.wry.js` runner can dynamically
    /// switch values at replay time.
    pub fn params(&self) -> Vec<StepParam> {
        extract_params(&self.steps)
    }

    /// Returns a concrete step list with dynamic user overrides applied by `paramKey`.
    pub fn apply_overrides(&self, overrides: &HashMap<String, Value>) -> Vec<RecordedStep> {
        if overrides.is_empty() {
            return self.steps.clone();
        }
        self.steps
            .iter()
            .enumerate()
            .map(|(idx, step)| {
                let key = step_param_key(idx, step);
                let Some(val) = key.as_deref().and_then(|k| overrides.get(k)) else {
                    return step.clone();
                };
                match step {
                    RecordedStep::Fill { selector, xpath, prefer_xpath, index, label, control, param_key, .. } => {
                        let next_text = match val {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        RecordedStep::Fill {
                            selector: selector.clone(),
                            xpath: xpath.clone(),
                            prefer_xpath: *prefer_xpath,
                            index: *index,
                            text: next_text,
                            label: label.clone(),
                            control: control.clone(),
                            param_key: param_key.clone().or(key),
                        }
                    }
                    RecordedStep::Check { selector, xpath, prefer_xpath, index, label, param_key, checked } => {
                        let next_checked = val.as_bool().unwrap_or(*checked);
                        RecordedStep::Check {
                            selector: selector.clone(),
                            xpath: xpath.clone(),
                            prefer_xpath: *prefer_xpath,
                            index: *index,
                            checked: next_checked,
                            label: label.clone(),
                            param_key: param_key.clone().or(key),
                        }
                    }
                    RecordedStep::Select {
                        selector,
                        xpath,
                        prefer_xpath,
                        index,
                        control,
                        value,
                        values,
                        options,
                        label,
                        param_key,
                    } => {
                        if control == "multiselect" {
                            let next_values: Vec<String> = match val {
                                Value::Array(arr) => arr
                                    .iter()
                                    .filter_map(|v| v.as_str().map(str::to_owned))
                                    .collect(),
                                Value::String(s) => s
                                    .split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned)
                                    .collect(),
                                _ => values.clone(),
                            };
                            RecordedStep::Select {
                                selector: selector.clone(),
                                xpath: xpath.clone(),
                                prefer_xpath: *prefer_xpath,
                                index: *index,
                                control: control.clone(),
                                value: None,
                                values: next_values,
                                options: options.clone(),
                                label: label.clone(),
                                param_key: param_key.clone().or(key),
                            }
                        } else {
                            let next_val = val.as_str().map(str::to_owned).or_else(|| value.clone());
                            // For radio / custom choice controls, dynamically switch both selector and xpath to the chosen option!
                            let matched_opt = next_val
                                .as_deref()
                                .and_then(|chosen| options.iter().find(|o| o.value == chosen || o.label == chosen));
                            let next_selector = matched_opt
                                .and_then(|o| o.selector.clone())
                                .unwrap_or_else(|| selector.clone());
                            let next_xpath = matched_opt
                                .and_then(|o| o.xpath.clone())
                                .or_else(|| xpath.clone());
                            RecordedStep::Select {
                                selector: next_selector,
                                xpath: next_xpath,
                                prefer_xpath: *prefer_xpath,
                                index: *index,
                                control: control.clone(),
                                value: next_val,
                                values: Vec::new(),
                                options: options.clone(),
                                label: label.clone(),
                                param_key: param_key.clone().or(key),
                            }
                        }
                    }
                    other => other.clone(),
                }
            })
            .collect()
    }
}

fn step_param_key(idx: usize, step: &RecordedStep) -> Option<String> {
    match step {
        RecordedStep::Fill { param_key, .. }
        | RecordedStep::Check { param_key, .. }
        | RecordedStep::Select { param_key, .. } => {
            Some(param_key.clone().filter(|k| !k.is_empty()).unwrap_or_else(|| format!("step_{}", idx + 1)))
        }
        _ => None,
    }
}

pub fn extract_params(steps: &[RecordedStep]) -> Vec<StepParam> {
    let mut out = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        let Some(key) = step_param_key(idx, step) else {
            continue;
        };
        match step {
            RecordedStep::Fill { selector, text, label, control, .. } => {
                out.push(StepParam {
                    key,
                    step_index: idx,
                    label: label.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| selector.clone()),
                    control: control.clone().unwrap_or_else(|| "text".into()),
                    default_value: json!(text),
                    options: Vec::new(),
                });
            }
            RecordedStep::Check { selector, checked, label, .. } => {
                out.push(StepParam {
                    key,
                    step_index: idx,
                    label: label.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| selector.clone()),
                    control: "checkbox".into(),
                    default_value: json!(checked),
                    options: Vec::new(),
                });
            }
            RecordedStep::Select { selector, control, value, values, options, label, .. } => {
                let default_value = if control == "multiselect" {
                    json!(values)
                } else {
                    json!(value.clone().unwrap_or_default())
                };
                out.push(StepParam {
                    key,
                    step_index: idx,
                    label: label.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| selector.clone()),
                    control: control.clone(),
                    default_value,
                    options: options.clone(),
                });
            }
            _ => {}
        }
    }
    out
}

fn assign_param_keys(steps: &mut [RecordedStep]) {
    for (idx, step) in steps.iter_mut().enumerate() {
        let fallback = format!("step_{}", idx + 1);
        match step {
            RecordedStep::Fill { param_key, .. }
            | RecordedStep::Check { param_key, .. }
            | RecordedStep::Select { param_key, .. } => {
                if param_key.as_deref().is_none_or(|k| k.trim().is_empty()) {
                    *param_key = Some(fallback);
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSummary {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub path: String,
    pub step_count: usize,
    pub pause_ms: u64,
    pub created_at: String,
    #[serde(default)]
    pub params: Vec<StepParam>,
}

#[derive(Default)]
pub struct RecorderState {
    pub recording: bool,
    pub steps: Vec<RecordedStep>,
    pub pause_ms: u64,
}

impl RecorderState {
    pub fn new() -> Self {
        Self { recording: false, steps: Vec::new(), pause_ms: DEFAULT_PAUSE_MS }
    }

    pub fn push(&mut self, mut step: RecordedStep) -> bool {
        if !self.recording {
            return false;
        }
        let idx = self.steps.len();
        let fallback = format!("step_{}", idx + 1);
        match &mut step {
            RecordedStep::Fill { param_key, .. }
            | RecordedStep::Check { param_key, .. }
            | RecordedStep::Select { param_key, .. } => {
                if param_key.as_deref().is_none_or(|k| k.trim().is_empty()) {
                    *param_key = Some(fallback);
                }
            }
            _ => {}
        }
        self.steps.push(step);
        true
    }

    /// Coalesces consecutive manual typing into the same field into a single `Fill` step.
    /// Also replaces an immediately preceding focus `Click` on the exact same field.
    pub fn upsert_manual_fill(&mut self, step: RecordedStep) -> bool {
        if !self.recording {
            return false;
        }
        if let RecordedStep::Fill { selector, xpath, index, text, .. } = &step {
            if let Some(RecordedStep::Fill {
                selector: prev_sel,
                xpath: prev_xp,
                index: prev_idx,
                text: prev_text,
                ..
            }) = self.steps.last_mut()
                && prev_sel == selector
                && prev_xp == xpath
                && prev_idx == index
            {
                *prev_text = text.clone();
                return true;
            }
            if let Some(RecordedStep::Click {
                selector: prev_sel,
                xpath: prev_xp,
                index: prev_idx,
                ..
            }) = self.steps.last()
                && prev_sel == selector
                && prev_xp == xpath
                && prev_idx == index
            {
                self.steps.pop();
            }
        }
        self.push(step)
    }

    /// Coalesces consecutive manual wheel scrolls into one `Scroll` step.
    pub fn upsert_manual_scroll(&mut self, dx: f64, dy: f64) -> bool {
        if !self.recording {
            return false;
        }
        if let Some(RecordedStep::Scroll { selector: None, xpath: None, x, y, .. }) = self.steps.last_mut() {
            *x += dx;
            *y += dy;
            return true;
        }
        self.push(RecordedStep::Scroll {
            selector: None,
            xpath: None,
            prefer_xpath: false,
            index: 0,
            x: dx,
            y: dy,
        })
    }
}

pub fn clamp_pause_ms(ms: u64) -> u64 {
    ms.clamp(MIN_PAUSE_MS, MAX_PAUSE_MS)
}

pub fn recordings_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("recordings")
}

fn validate_id(id: &str) -> Result<&str> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("无效的脚本 ID: {id}");
    }
    Ok(trimmed)
}

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 28 {
            break;
        }
    }
    slug.trim_matches('-').to_owned()
}

fn make_id(name: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f");
    let slug = slugify(name);
    if slug.is_empty() { format!("rec-{stamp}-{seq}") } else { format!("rec-{stamp}-{seq}-{slug}") }
}

/// Generates a self-contained Wry WebView / Browser executable `.wry.js` script
/// supporting dynamic runtime `overrides` for text inputs, checkboxes, selects, multi-selects, and radios.
pub fn to_wry_js(script: &RecordingScript) -> Result<String> {
    let payload = serde_json::to_string_pretty(script)?;
    let out = format!(
        r#"// ThoughtWorks Browser Pro — Wry Executable Automation Script (.wry.js)
// Name: {name}
// Created: {created}
// Steps: {count} | Default inter-step pause: {pause}ms
// Run via Wry `webview.evaluate_script(source)` or replay with dynamic overrides in Browser Pro:
//   window.__twWryScript.run({{ pauseMs: {pause}, overrides: {{ /* paramKey: newValue */ }} }})

{MARKER_START}
const TW_WRY_SCRIPT = {payload};
{MARKER_END}

(function initThoughtWorksWryRunner(globalObj) {{
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, Math.max(0, Number(ms) || 0)));

  const cleanText = (s) => String(s || '').replace(/\s+/g, ' ').trim();

  function isVisibleEl(el) {{
    if (!el || el.nodeType !== 1) return false;
    const style = getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) return false;
    const r = el.getBoundingClientRect();
    return r.width > 0.5 && r.height > 0.5;
  }}

  function evalXPath(expr) {{
    const snap = document.evaluate(expr, document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
    const out = [];
    for (let i = 0; i < snap.snapshotLength; i++) {{
      let node = snap.snapshotItem(i);
      if (node && node.nodeType === 3) node = node.parentElement;
      else if (node && node.nodeType === 2) node = node.ownerElement;
      if (node && node.nodeType === 1 && !out.includes(node)) out.push(node);
    }}
    return out;
  }}

  function queryByLocator(raw) {{
    if (!raw || typeof raw !== 'string') return [];
    const s = raw.trim();
    if (!s) return [];
    const lower = s.toLowerCase();
    const unquote = (v) => {{
      const t = v.trim();
      return ((t.startsWith('"') && t.endsWith('"')) || (t.startsWith("'") && t.endsWith("'"))) && t.length >= 2
        ? t.slice(1, -1)
        : t;
    }};
    if (lower.startsWith('xpath=')) return evalXPath(s.slice(6).trim());
    if (s.startsWith('/') || s.startsWith('(/') || s.startsWith('./') || s.startsWith('..')) {{
      return evalXPath(s);
    }}
    if (lower.startsWith('css=')) return Array.from(document.querySelectorAll(s.slice(4).trim()));
    if (lower.startsWith('id=')) {{
      const hit = document.getElementById(unquote(s.slice(3)));
      return hit ? [hit] : [];
    }}
    if (lower.startsWith('testid=') || lower.startsWith('test-id=')) {{
      const val = unquote(s.slice(s.indexOf('=') + 1)).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
      return Array.from(document.querySelectorAll(`[data-testid="${{val}}"],[data-test="${{val}}"],[data-cy="${{val}}"]`));
    }}
    if (lower.startsWith('name=')) {{
      const val = unquote(s.slice(5)).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
      return Array.from(document.querySelectorAll(`[name="${{val}}"]`));
    }}
    if (lower.startsWith('placeholder=')) {{
      const needle = unquote(s.slice(12)).toLowerCase();
      const inputs = Array.from(document.querySelectorAll('input[placeholder],textarea[placeholder]'));
      const exact = inputs.filter((el) => cleanText(el.getAttribute('placeholder')).toLowerCase() === needle);
      return exact.length ? exact : inputs.filter((el) => cleanText(el.getAttribute('placeholder')).toLowerCase().includes(needle));
    }}
    if (lower.startsWith('aria=') || lower.startsWith('label=')) {{
      const needle = unquote(s.slice(s.indexOf('=') + 1)).toLowerCase();
      const all = Array.from(document.querySelectorAll('a,button,input,textarea,select,[aria-label],[role]'));
      const matchName = (el) => cleanText(el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.innerText || el.value || '').toLowerCase();
      const exact = all.filter((el) => matchName(el) === needle);
      return exact.length ? exact : all.filter((el) => matchName(el).includes(needle));
    }}
    if (lower.startsWith('role=')) {{
      const m = s.slice(5).trim().match(/^([a-z0-9_-]+)(?:\[\s*name\s*(\*?=)\s*(.+?)\s*\])?$/i);
      if (!m) return [];
      const wantRole = m[1].toLowerCase();
      const op = m[2] || '';
      const wantName = m[3] ? unquote(m[3]).toLowerCase() : null;
      const roleOf = (el) => {{
        const ex = (el.getAttribute('role') || '').trim().toLowerCase();
        if (ex) return ex;
        const t = el.tagName.toLowerCase();
        if (t === 'a' && el.hasAttribute('href')) return 'link';
        if (t === 'button') return 'button';
        if (t === 'textarea') return 'textbox';
        if (t === 'select') return 'combobox';
        if (t === 'img') return 'image';
        if (/^h[1-6]$/.test(t)) return 'heading';
        if (t === 'input') {{
          const ty = (el.type || 'text').toLowerCase();
          if (ty === 'search') return 'searchbox';
          if (ty === 'checkbox') return 'checkbox';
          if (ty === 'radio') return 'radio';
          if (['button', 'submit', 'reset'].includes(ty)) return 'button';
          return 'textbox';
        }}
        return el.isContentEditable ? 'textbox' : t;
      }};
      const byRole = Array.from(document.querySelectorAll('a,button,input,textarea,select,img,h1,h2,h3,h4,h5,h6,[role],[contenteditable]')).filter((el) => roleOf(el) === wantRole);
      if (wantName === null) return byRole;
      const nm = (el) => cleanText(el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.innerText || el.value || '').toLowerCase();
      const exact = byRole.filter((el) => nm(el) === wantName);
      const sub = byRole.filter((el) => nm(el).includes(wantName));
      return op === '=' && exact.length ? exact : (exact.length ? exact.concat(sub.filter((e) => !exact.includes(e))) : sub);
    }}
    if (lower.startsWith('text==') || lower.startsWith('text=')) {{
      const exact = lower.startsWith('text==') || /^text=\s*["']/.test(lower);
      const needle = unquote(s.slice(lower.startsWith('text==') ? 6 : 5)).toLowerCase();
      const all = Array.from(document.querySelectorAll('a,button,input,textarea,select,label,[role],h1,h2,h3,h4,h5,h6,p,span,div,li,td,th'));
      return all.filter((el) => {{
        if (!isVisibleEl(el)) return false;
        const txt = cleanText(el.getAttribute('aria-label') || el.innerText || el.value || '').toLowerCase();
        return exact ? txt === needle : txt.includes(needle);
      }});
    }}
    const ht = s.match(/^(.*?):(has-text|text-is|text)\(\s*(.+?)\s*\)\s*$/i);
    if (ht) {{
      const base = ht[1].trim() || '*';
      const exact = ht[2].toLowerCase() === 'text-is';
      const needle = unquote(ht[3]).toLowerCase();
      return Array.from(document.querySelectorAll(base)).filter((el) => {{
        const txt = cleanText(el.getAttribute('aria-label') || el.innerText || el.value || '').toLowerCase();
        return exact ? txt === needle : txt.includes(needle);
      }});
    }}
    return Array.from(document.querySelectorAll(s));
  }}

  async function waitForElement(step, timeoutMs = 8000) {{
    const selector = typeof step === 'string' ? step : (step && step.selector) || '';
    const xpath = typeof step === 'object' && step ? (step.xpath || '') : '';
    const preferXpath = Boolean(typeof step === 'object' && step && step.preferXpath);
    const index = (typeof step === 'object' && step && Number.isInteger(step.index)) ? step.index : 0;
    const candidates = [];
    if (preferXpath) {{
      if (xpath) candidates.push({{ expr: xpath, isXpath: true, idx: index }});
      if (selector) candidates.push({{ expr: selector, isXpath: false, idx: index }});
    }} else {{
      if (selector) candidates.push({{ expr: selector, isXpath: false, idx: index }});
      if (xpath) candidates.push({{ expr: xpath, isXpath: true, idx: 0 }});
    }}
    const deadline = Date.now() + timeoutMs;
    let lastErr = null;
    while (Date.now() < deadline) {{
      for (const c of candidates) {{
        try {{
          const list = c.isXpath ? evalXPath(c.expr) : queryByLocator(c.expr);
          if (list.length > c.idx) return list[c.idx];
          if (c.idx > 0 && list.length === 1) return list[0];
        }} catch (err) {{
          lastErr = err;
        }}
      }}
      await sleep(120);
    }}
    const desc = xpath || selector || '(empty)';
    throw new Error('Element not found for locator "' + desc + '"[' + index + ']' + (lastErr ? ': ' + lastErr.message : ''));
  }}

  function setNativeValue(el, value) {{
    const proto = el instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : el instanceof HTMLSelectElement
        ? HTMLSelectElement.prototype
        : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    if (setter) setter.call(el, value);
    else el.value = value;
  }}

  function flashEdge(el) {{
    try {{
      const rect = el.getBoundingClientRect();
      const box = document.createElement('div');
      box.style.cssText = [
        'position:fixed',
        'pointer-events:none',
        'z-index:2147483647',
        'border-radius:7px',
        'border:2px solid #e879f9',
        'box-shadow:0 0 14px rgba(232,121,249,.75),0 0 26px rgba(56,189,248,.45)',
        'transition:opacity 1.2s ease',
        `left:${{rect.left}}px`,
        `top:${{rect.top}}px`,
        `width:${{rect.width}}px`,
        `height:${{rect.height}}px`,
      ].join(';');
      document.documentElement.appendChild(box);
      requestAnimationFrame(() => {{ box.style.opacity = '0'; }});
      setTimeout(() => box.remove(), 1250);
    }} catch {{}}
  }}

  function resolveStepWithOverride(step, idx, overrides) {{
    const key = step.paramKey || ('step_' + (idx + 1));
    if (!overrides || !(key in overrides)) return step;
    const ov = overrides[key];
    if (step.action === 'fill') {{
      return {{ ...step, text: String(ov ?? '') }};
    }}
    if (step.action === 'check') {{
      return {{ ...step, checked: Boolean(ov) }};
    }}
    if (step.action === 'select') {{
      if (step.control === 'multiselect') {{
        const vals = Array.isArray(ov) ? ov.map(String) : String(ov ?? '').split(',').map((s) => s.trim()).filter(Boolean);
        return {{ ...step, values: vals }};
      }}
      const nextVal = String(ov ?? '');
      const matched = Array.isArray(step.options)
        ? step.options.find((o) => o.value === nextVal || o.label === nextVal)
        : null;
      return {{
        ...step,
        value: nextVal,
        selector: (matched && matched.selector) || step.selector,
        xpath: (matched && matched.xpath) || step.xpath,
      }};
    }}
    return step;
  }}

  async function runStep(step) {{
    switch (step.action) {{
      case 'navigate': {{
        if (step.url && location.href !== step.url) {{
          location.href = step.url;
        }}
        return;
      }}
      case 'hover': {{
        if (step.selector || step.xpath) {{
          const el = await waitForElement(step);
          el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'smooth' }});
          flashEdge(el);
          el.dispatchEvent(new MouseEvent('mouseover', {{ bubbles: true, cancelable: true }}));
          el.dispatchEvent(new MouseEvent('mouseenter', {{ bubbles: false }}));
          el.dispatchEvent(new MouseEvent('mousemove', {{ bubbles: true }}));
        }}
        return;
      }}
      case 'click': {{
        const el = await waitForElement(step);
        el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'smooth' }});
        await sleep(220);
        flashEdge(el);
        el.dispatchEvent(new PointerEvent('pointerdown', {{ bubbles: true, cancelable: true }}));
        el.dispatchEvent(new MouseEvent('mousedown', {{ bubbles: true, cancelable: true }}));
        el.dispatchEvent(new MouseEvent('mouseup', {{ bubbles: true, cancelable: true }}));
        el.click();
        return;
      }}
      case 'check': {{
        const el = await waitForElement(step);
        el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'smooth' }});
        await sleep(200);
        flashEdge(el);
        const current = el instanceof HTMLInputElement
          ? el.checked
          : el.getAttribute('aria-checked') === 'true';
        if (Boolean(current) !== Boolean(step.checked)) {{
          el.click();
        }}
        return;
      }}
      case 'select': {{
        const el = await waitForElement(step);
        el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'smooth' }});
        await sleep(200);
        flashEdge(el);
        if (el instanceof HTMLSelectElement) {{
          el.focus();
          if (step.control === 'multiselect' || el.multiple) {{
            const wanted = new Set(Array.isArray(step.values) ? step.values : []);
            for (const opt of Array.from(el.options)) {{
              opt.selected = wanted.has(opt.value) || wanted.has(opt.label) || wanted.has(opt.text);
            }}
          }} else {{
            const opt = Array.from(el.options).find(
              (o) => o.value === step.value || o.label === step.value || o.text === step.value
            );
            if (opt) setNativeValue(el, opt.value);
          }}
          el.dispatchEvent(new Event('input', {{ bubbles: true }}));
          el.dispatchEvent(new Event('change', {{ bubbles: true }}));
        }} else {{
          el.click();
        }}
        return;
      }}
      case 'fill': {{
        const el = await waitForElement(step);
        el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'smooth' }});
        await sleep(180);
        flashEdge(el);
        el.focus();
        if (el instanceof HTMLSelectElement) {{
          const opt = Array.from(el.options).find(
            (o) => o.value === step.text || o.label === step.text || o.text === step.text
          );
          if (opt) setNativeValue(el, opt.value);
        }} else if (el.isContentEditable) {{
          el.textContent = step.text ?? '';
        }} else {{
          setNativeValue(el, step.text ?? '');
        }}
        el.dispatchEvent(new Event('input', {{ bubbles: true }}));
        el.dispatchEvent(new Event('change', {{ bubbles: true }}));
        return;
      }}
      case 'press': {{
        const target = document.activeElement || document.body;
        target.dispatchEvent(new KeyboardEvent('keydown', {{ key: step.key, bubbles: true, cancelable: true }}));
        if (step.key === 'Enter' && target && target.form) {{
          if (typeof target.form.requestSubmit === 'function') target.form.requestSubmit();
          else target.form.submit();
        }}
        target.dispatchEvent(new KeyboardEvent('keyup', {{ key: step.key, bubbles: true }}));
        return;
      }}
      case 'scroll': {{
        if (step.selector || step.xpath) {{
          const el = await waitForElement(step);
          el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'smooth' }});
        }}
        if (step.x || step.y) {{
          window.scrollBy({{ left: step.x || 0, top: step.y || 0, behavior: 'smooth' }});
        }}
        return;
      }}
      case 'waitFor': {{
        const deadline = Date.now() + (step.timeoutMs || 10000);
        const hasLocator = Boolean(step.xpath || step.selector);
        while (Date.now() < deadline) {{
          if (hasLocator) {{
            const list = step.xpath ? evalXPath(step.xpath) : queryByLocator(step.selector);
            const hit = list[step.index || 0];
            if (hit && isVisibleEl(hit)) {{
              if (!step.text || cleanText(hit.innerText || hit.textContent || hit.value || '').includes(step.text)) {{
                return;
              }}
            }}
          }} else if (step.text && document.body && document.body.innerText.includes(step.text)) {{
            return;
          }}
          await sleep(200);
        }}
        throw new Error('Timed out waiting for: ' + (step.xpath || step.selector || step.text || 'condition'));
      }}
      default:
        return;
    }}
  }}

  async function runWryScript(options = {{}}) {{
    const pauseMs = Number.isFinite(options.pauseMs) ? options.pauseMs : (TW_WRY_SCRIPT.pauseMs || {DEFAULT_PAUSE_MS});
    const overrides = options.overrides || globalObj.__TW_WRY_OVERRIDES || {{}};
    for (let i = 0; i < TW_WRY_SCRIPT.steps.length; i++) {{
      const step = resolveStepWithOverride(TW_WRY_SCRIPT.steps[i], i, overrides);
      if (typeof options.onStep === 'function') options.onStep(i, TW_WRY_SCRIPT.steps.length, step);
      await runStep(step);
      if (i + 1 < TW_WRY_SCRIPT.steps.length && pauseMs > 0) {{
        await sleep(pauseMs);
      }}
    }}
    return {{ ok: true, steps: TW_WRY_SCRIPT.steps.length }};
  }}

  globalObj.__twWryScript = {{
    meta: TW_WRY_SCRIPT,
    steps: TW_WRY_SCRIPT.steps,
    run: runWryScript,
  }};

  if (!globalObj.__TW_WRY_NO_AUTORUN && typeof document !== 'undefined') {{
    runWryScript().catch((err) => console.error('[TW Wry Script]', err));
  }}
}})(typeof window !== 'undefined' ? window : globalThis);
"#,
        name = script.name.replace('\n', " "),
        created = script.created_at,
        count = script.steps.len(),
        pause = script.pause_ms,
    );
    Ok(out)
}

/// Parses a `.wry.js` file (or raw JSON recording) back into a [`RecordingScript`].
pub fn from_wry_js(source: &str) -> Result<RecordingScript> {
    let trimmed = source.trim();
    if trimmed.starts_with('{') {
        let parsed: RecordingScript = serde_json::from_str(trimmed).context("解析 JSON 录制脚本失败")?;
        return validate_script(parsed);
    }
    let start = source.find(MARKER_START).context("脚本缺少 @tw-wry-script:start 标记")? + MARKER_START.len();
    let end = source[start..].find(MARKER_END).context("脚本缺少 @tw-wry-script:end 标记")? + start;
    let block = source[start..end].trim();
    let json_start = block.find('{').context("脚本数据块格式无效")?;
    let json_end = block.rfind('}').context("脚本数据块格式无效")?;
    let parsed: RecordingScript =
        serde_json::from_str(&block[json_start..=json_end]).context("解析 .wry.js 脚本数据失败")?;
    validate_script(parsed)
}

fn validate_script(mut script: RecordingScript) -> Result<RecordingScript> {
    if script.version == 0 {
        script.version = SCRIPT_VERSION;
    }
    if script.name.trim().is_empty() {
        script.name = "Untitled Script".into();
    }
    script.pause_ms = clamp_pause_ms(script.pause_ms);
    assign_param_keys(&mut script.steps);
    Ok(script)
}

fn summary_of(script: &RecordingScript, path: &Path) -> RecordingSummary {
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    RecordingSummary {
        id: script.id.clone(),
        name: script.name.clone(),
        file_name,
        path: path.display().to_string(),
        step_count: script.steps.len(),
        pause_ms: script.pause_ms,
        created_at: script.created_at.clone(),
        params: script.params(),
    }
}

pub fn save(
    data_dir: &Path,
    name: &str,
    pause_ms: u64,
    mut steps: Vec<RecordedStep>,
) -> Result<(RecordingSummary, String)> {
    if steps.is_empty() {
        bail!("当前没有可保存的录制步骤");
    }
    assign_param_keys(&mut steps);
    let clean_name = name.trim();
    let final_name = if clean_name.is_empty() {
        format!("录制脚本 {}", Utc::now().format("%m-%d %H:%M"))
    } else {
        clean_name.chars().take(80).collect()
    };
    let id = make_id(&final_name);
    let script = RecordingScript {
        version: SCRIPT_VERSION,
        id: id.clone(),
        name: final_name,
        created_at: Utc::now().to_rfc3339(),
        pause_ms: clamp_pause_ms(pause_ms),
        steps,
    };
    let source = to_wry_js(&script)?;
    let dir = recordings_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{id}.wry.js"));
    std::fs::write(&path, &source)?;
    Ok((summary_of(&script, &path), source))
}

pub fn list(data_dir: &Path) -> Vec<RecordingSummary> {
    let dir = recordings_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".wry.js")) {
            continue;
        }
        if let Ok(source) = std::fs::read_to_string(&path)
            && let Ok(script) = from_wry_js(&source)
        {
            items.push(summary_of(&script, &path));
        }
    }
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    items
}

pub fn load(data_dir: &Path, id: &str) -> Result<(RecordingScript, String)> {
    let id = validate_id(id)?;
    let path = recordings_dir(data_dir).join(format!("{id}.wry.js"));
    let source = std::fs::read_to_string(&path).with_context(|| format!("找不到录制脚本: {id}"))?;
    let script = from_wry_js(&source)?;
    Ok((script, source))
}

pub fn delete(data_dir: &Path, id: &str) -> Result<()> {
    let id = validate_id(id)?;
    let path = recordings_dir(data_dir).join(format!("{id}.wry.js"));
    if !path.exists() {
        return Err(anyhow!("找不到录制脚本: {id}"));
    }
    std::fs::remove_file(&path)?;
    Ok(())
}

pub fn import(data_dir: &Path, name_override: Option<&str>, content: &str) -> Result<(RecordingSummary, String)> {
    let parsed = from_wry_js(content)?;
    let name = name_override.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&parsed.name);
    save(data_dir, name, parsed.pause_ms, parsed.steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_steps() -> Vec<RecordedStep> {
        vec![
            RecordedStep::Navigate { url: "https://example.com/form".into(), label: Some("example.com".into()) },
            RecordedStep::Fill {
                selector: "#q".into(),
                xpath: Some("//*[@id=\"q\"]".into()),
                prefer_xpath: false,
                index: 0,
                text: "滴水湖".into(),
                label: Some("关键词".into()),
                control: Some("text".into()),
                param_key: Some("step_2".into()),
            },
            RecordedStep::Check {
                selector: "#agree".into(),
                xpath: Some("//*[@id=\"agree\"]".into()),
                prefer_xpath: false,
                index: 0,
                checked: true,
                label: Some("记住选择".into()),
                param_key: Some("step_3".into()),
            },
            RecordedStep::Select {
                selector: "input[name=\"plan\"][value=\"pro\"]".into(),
                xpath: Some("//input[@name=\"plan\" and @value=\"pro\"]".into()),
                prefer_xpath: true,
                index: 0,
                control: "radio".into(),
                value: Some("pro".into()),
                values: Vec::new(),
                options: vec![
                    ChoiceOption {
                        value: "free".into(),
                        label: "Free".into(),
                        selector: Some("input[name=\"plan\"][value=\"free\"]".into()),
                        xpath: Some("//input[@name=\"plan\" and @value=\"free\"]".into()),
                    },
                    ChoiceOption {
                        value: "pro".into(),
                        label: "Pro".into(),
                        selector: Some("input[name=\"plan\"][value=\"pro\"]".into()),
                        xpath: Some("//input[@name=\"plan\" and @value=\"pro\"]".into()),
                    },
                ],
                label: Some("套餐".into()),
                param_key: Some("step_4".into()),
            },
            RecordedStep::Select {
                selector: "#tags".into(),
                xpath: Some("//*[@id=\"tags\"]".into()),
                prefer_xpath: false,
                index: 0,
                control: "multiselect".into(),
                value: None,
                values: vec!["rust".into()],
                options: vec![
                    ChoiceOption { value: "rust".into(), label: "Rust".into(), selector: None, xpath: None },
                    ChoiceOption { value: "ts".into(), label: "TypeScript".into(), selector: None, xpath: None },
                ],
                label: Some("标签".into()),
                param_key: Some("step_5".into()),
            },
        ]
    }

    #[test]
    fn generates_and_parses_wry_js_with_dynamic_params_and_overrides() {
        let script = RecordingScript {
            version: SCRIPT_VERSION,
            id: "rec-test-1".into(),
            name: "动态表单".into(),
            created_at: "2026-12-03T15:00:00Z".into(),
            pause_ms: 900,
            steps: sample_steps(),
        };
        let js = to_wry_js(&script).unwrap();
        assert!(js.contains("const TW_WRY_SCRIPT ="));
        assert!(js.contains("resolveStepWithOverride"));
        assert!(js.contains("XPathResult.ORDERED_NODE_SNAPSHOT_TYPE"));
        let parsed = from_wry_js(&js).unwrap();
        assert_eq!(parsed, script);

        let params = parsed.params();
        assert_eq!(params.len(), 4);
        assert_eq!(params[0].control, "text");
        assert_eq!(params[1].control, "checkbox");
        assert_eq!(params[2].control, "radio");
        assert_eq!(params[2].options.len(), 2);
        assert_eq!(params[3].control, "multiselect");

        let mut overrides = HashMap::new();
        overrides.insert("step_2".into(), json!("陆家嘴"));
        overrides.insert("step_3".into(), json!(false));
        overrides.insert("step_4".into(), json!("free"));
        overrides.insert("step_5".into(), json!(["rust", "ts"]));
        let applied = parsed.apply_overrides(&overrides);
        assert!(matches!(&applied[1], RecordedStep::Fill { text, .. } if text == "陆家嘴"));
        assert!(matches!(&applied[2], RecordedStep::Check { checked: false, .. }));
        assert!(matches!(
            &applied[3],
            RecordedStep::Select { selector, xpath: Some(xp), value: Some(v), .. }
                if v == "free"
                    && selector == "input[name=\"plan\"][value=\"free\"]"
                    && xp == "//input[@name=\"plan\" and @value=\"free\"]"
        ));
        assert!(matches!(
            &applied[4],
            RecordedStep::Select { values, .. } if values == &vec!["rust".to_owned(), "ts".to_owned()]
        ));
    }

    #[test]
    fn legacy_scripts_without_xpath_still_deserialize_and_coalesce_manual_fills() {
        let legacy = r##"{
            "version": 1,
            "id": "rec-legacy",
            "name": "Legacy",
            "createdAt": "2026-12-03T10:00:00Z",
            "pauseMs": 800,
            "steps": [
                { "action": "click", "selector": "#go", "index": 0 },
                { "action": "waitFor", "text": "Done", "timeoutMs": 3000 }
            ]
        }"##;
        let parsed = from_wry_js(legacy).unwrap();
        assert_eq!(parsed.steps.len(), 2);
        assert!(matches!(&parsed.steps[0], RecordedStep::Click { selector, xpath: None, .. } if selector == "#go"));
        assert!(matches!(
            &parsed.steps[1],
            RecordedStep::WaitFor { text: Some(t), selector: None, xpath: None, timeout_ms: 3000, .. } if t == "Done"
        ));

        let mut rec = RecorderState::new();
        rec.recording = true;
        rec.upsert_manual_fill(RecordedStep::Fill {
            selector: "#q".into(),
            xpath: Some("//*[@id=\"q\"]".into()),
            prefer_xpath: true,
            index: 0,
            text: "外".into(),
            label: Some("搜索".into()),
            control: Some("text".into()),
            param_key: None,
        });
        rec.upsert_manual_fill(RecordedStep::Fill {
            selector: "#q".into(),
            xpath: Some("//*[@id=\"q\"]".into()),
            prefer_xpath: true,
            index: 0,
            text: "外滩".into(),
            label: Some("搜索".into()),
            control: Some("text".into()),
            param_key: None,
        });
        assert_eq!(rec.steps.len(), 1);
        assert!(matches!(&rec.steps[0], RecordedStep::Fill { text, .. } if text == "外滩"));
    }

    #[test]
    fn saves_lists_loads_imports_and_deletes_recordings() {
        let dir = tempfile::tempdir().unwrap();
        let (saved, source) = save(dir.path(), "表单流", 850, sample_steps()).unwrap();
        assert_eq!(saved.step_count, 5);
        assert_eq!(saved.params.len(), 4);
        assert!(saved.file_name.ends_with(".wry.js"));

        let listed = list(dir.path());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].params.len(), 4);

        let (loaded, loaded_source) = load(dir.path(), &saved.id).unwrap();
        assert_eq!(loaded.steps.len(), 5);
        assert_eq!(loaded_source, source);

        let (imported, _) = import(dir.path(), Some("导入副本"), &source).unwrap();
        assert_eq!(imported.name, "导入副本");
        assert_eq!(list(dir.path()).len(), 2);

        delete(dir.path(), &saved.id).unwrap();
        assert_eq!(list(dir.path()).len(), 1);
        assert!(load(dir.path(), "../escape").is_err());
    }
}
