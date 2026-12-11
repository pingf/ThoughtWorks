//! One Chrome per window: tabs, screencast and the agent tools.
use crate::cdp::{Cdp, Event};
use crate::chrome::{self, Process, VIEWPORT};
use crate::keys;
use crate::media::{self, Frame};
use crate::recorder::{ChoiceOption, RecordedStep};
use crate::snapshot;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chromiumoxide_cdp::cdp::browser_protocol::{accessibility, dom, input, page, target};
use chromiumoxide_cdp::cdp::js_protocol::runtime;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const NAVIGATION_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESULT: usize = 100_000;
const KEEP_SCREENSHOTS: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub enum BrowserEvent {
    Location(String),
    Frame(Frame),
    Cursor(Value),
    Closed,
}

#[derive(Debug, Clone)]
struct Tab {
    target_id: String,
    session_id: String,
    url: String,
    title: String,
}

#[derive(Debug, Clone)]
pub enum Target<'a> {
    /// Universal DOM locator supporting XPath (`xpath` / `//...` / `xpath=...`), CSS selectors,
    /// `text=...`, `role=...`, `id=...`, `name=...`, `testid=...`, `placeholder=...`, `aria=...`.
    /// When both `selector` and `xpath` are provided (e.g. during recording replay), tries the
    /// preferred locator first and falls back to the secondary automatically.
    Locator {
        selector: Option<&'a str>,
        xpath: Option<&'a str>,
        index: usize,
        prefer_xpath: bool,
    },
    Ref(&'a str),
}

impl<'a> Target<'a> {
    #[cfg(test)]
    pub fn selector(selector: &'a str, index: usize) -> Self {
        Self::Locator { selector: Some(selector), xpath: None, index, prefer_xpath: false }
    }

    #[cfg(test)]
    pub fn xpath(xpath: &'a str, index: usize) -> Self {
        Self::Locator { selector: None, xpath: Some(xpath), index, prefer_xpath: true }
    }

    pub fn dual(selector: Option<&'a str>, xpath: Option<&'a str>, index: usize, prefer_xpath: bool) -> Self {
        Self::Locator { selector, xpath, index, prefer_xpath }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Locator { selector, xpath, index, prefer_xpath } => {
                let primary = if *prefer_xpath {
                    xpath.or(*selector).unwrap_or("")
                } else {
                    selector.or(*xpath).unwrap_or("")
                };
                if *index == 0 { primary.to_owned() } else { format!("{primary}[{index}]") }
            }
            Self::Ref(r) => (*r).to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum ManualRecordEvent {
    Step(RecordedStep),
    Fill(RecordedStep),
    Scroll { dx: f64, dy: f64 },
}

#[derive(Debug, Clone)]
enum RefTarget {
    Dom { selector: String, xpath: String },
    BackendNode(i64),
}

#[derive(Default)]
struct State {
    tabs: Vec<Tab>,
    active: usize,
    known: HashSet<String>,
    /// `(session, ref → DOM target)` from the last snapshot.
    refs: Option<(String, HashMap<String, RefTarget>)>,
    /// Last virtual cursor coordinates in CSS pixels, used to synchronize glide duration.
    last_cursor: Option<(f64, f64)>,
    /// Last executed user/agent action for the recorder (with both CSS selector and XPath).
    last_step: Option<RecordedStep>,
    /// Element under cursor on `mousePressed` during manual recording (captured before navigation).
    pending_user_click: Option<LocatedTarget>,
    /// Frame pixels per CSS pixel of the streamed tab.
    scale: f64,
    streaming: Option<String>,
    want_stream: bool,
    seq: u32,
}

pub struct Browser {
    pub cdp: Arc<Cdp>,
    process: tokio::sync::Mutex<Option<Process>>,
    state: Mutex<State>,
    events: mpsc::UnboundedSender<BrowserEvent>,
    pub executable: PathBuf,
    screenshots: PathBuf,
}

fn build<T>(result: Result<T, String>) -> Result<T> {
    result.map_err(anyhow::Error::msg)
}

pub fn validate_url(url: &str) -> Result<&str> {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or_else(|| anyhow!("只支持 http:// 或 https:// 地址"))?;
    if rest.is_empty() || rest.starts_with('/') || url.chars().any(char::is_whitespace) {
        bail!("无效的地址: {url}");
    }
    Ok(url)
}

#[derive(Debug, Default, Clone)]
struct ElementHint {
    label: String,
    tag: String,
    selectable: bool,
    password: bool,
}

#[derive(Debug, Clone)]
struct LocatedTarget {
    center: (f64, f64),
    bounds: [f64; 4],
    hint: ElementHint,
    selector: String,
    xpath: String,
    control: String,
    checked: Option<bool>,
    selected_value: Option<String>,
    options: Vec<ChoiceOption>,
    group_label: Option<String>,
    backend: Option<i64>,
}

/// Shared in-page DOM locator, XPath 1.0 evaluator, and resilient CSS/XPath generator.
const LOCATOR_HELPERS_JS: &str = r###"
const esc = (v) => (window.CSS && CSS.escape)
  ? CSS.escape(v)
  : String(v).replace(/([ !"#$%&'()*+,./:;<=>?@[\\\]^`{|}~])/g, '\\$1');
const attrEsc = (v) => String(v).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
const clean = (s) => String(s || '').replace(/\s+/g, ' ').trim();

const unquote = (v) => {
  const t = String(v || '').trim();
  if (((t.startsWith('"') && t.endsWith('"')) || (t.startsWith("'") && t.endsWith("'"))) && t.length >= 2) {
    return t.slice(1, -1);
  }
  return t;
};

const isStableId = (id) => {
  if (!id || typeof id !== 'string') return false;
  const s = id.trim();
  if (!s || s.length > 64 || /\s/.test(s)) return false;
  if (s.startsWith(':')) return false;
  if (/^(?:radix|headlessui|react-aria|ember|mui|el-id|ant|select2|rc-tabs|downshift)[-_:]/.test(s)) return false;
  if (/^emb[0-9a-fA-F]{6,}$/.test(s)) return false;
  if (/^(?:id|el|node|uid|item)[_-]?[0-9a-f]{6,}$/i.test(s)) return false;
  if (/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-/.test(s)) return false;
  if (/^\d+$/.test(s)) return false;
  return true;
};

const xpathLit = (s) => {
  const str = String(s);
  if (!str.includes('"')) return `"${str}"`;
  if (!str.includes("'")) return `'${str}'`;
  const parts = str.split('"').map((p) => `"${p}"`);
  return `concat(${parts.join(', \'"\', ')})`;
};

const isVisible = (el) => {
  if (!el || el.nodeType !== 1) return false;
  const style = getComputedStyle(el);
  if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) return false;
  const r = el.getBoundingClientRect();
  return r.width > 0.5 && r.height > 0.5;
};

const inViewport = (el) => {
  const vw = window.innerWidth || 0;
  const vh = window.innerHeight || 0;
  const r = el.getBoundingClientRect();
  return r.bottom > 0 && r.right > 0 && r.top < vh && r.left < vw;
};

const roleOf = (el) => {
  const explicit = (el.getAttribute && el.getAttribute('role') || '').trim().toLowerCase();
  if (explicit) return explicit;
  const tag = (el.tagName || '').toLowerCase();
  if (tag === 'a' && el.hasAttribute('href')) return 'link';
  if (tag === 'button') return 'button';
  if (tag === 'textarea') return 'textbox';
  if (tag === 'select') return 'combobox';
  if (tag === 'img') return 'image';
  if (/^h[1-6]$/.test(tag)) return 'heading';
  if (tag === 'input') {
    const t = (el.type || 'text').toLowerCase();
    if (t === 'search') return 'searchbox';
    if (t === 'checkbox') return 'checkbox';
    if (t === 'radio') return 'radio';
    if (['button', 'submit', 'reset'].includes(t)) return 'button';
    return 'textbox';
  }
  if (el.isContentEditable) return 'textbox';
  return tag;
};

const isInteractive = (el) => {
  if (!el || el.nodeType !== 1) return false;
  const tag = el.tagName.toLowerCase();
  if (['button', 'input', 'textarea', 'select', 'summary'].includes(tag)) return true;
  if (tag === 'a' && el.hasAttribute('href')) return true;
  if (el.isContentEditable) return true;
  const role = (el.getAttribute('role') || '').toLowerCase();
  if (['button', 'link', 'textbox', 'searchbox', 'checkbox', 'radio', 'combobox', 'listbox', 'tab', 'menuitem', 'option', 'switch', 'menuitemcheckbox', 'menuitemradio'].includes(role)) return true;
  const tabIndex = el.getAttribute('tabindex');
  return tabIndex !== null && tabIndex !== '-1';
};

const nameOf = (el) => {
  if (!el || el.nodeType !== 1) return '';
  const tag = el.tagName.toLowerCase();
  const aria = clean(el.getAttribute('aria-label'));
  if (aria) return aria;
  const labelledBy = el.getAttribute('aria-labelledby');
  if (labelledBy) {
    const txt = clean(labelledBy.split(/\s+/).map((id) => document.getElementById(id)?.innerText || '').join(' '));
    if (txt) return txt;
  }
  if (tag === 'img') return clean(el.getAttribute('alt') || el.getAttribute('title'));
  if (tag === 'input' || tag === 'textarea' || tag === 'select') {
    if (el.id) {
      const lbl = document.querySelector(`label[for="${attrEsc(el.id)}"]`);
      if (lbl) {
        const txt = clean(lbl.innerText);
        if (txt) return txt;
      }
    }
    const wrap = el.closest && el.closest('label');
    if (wrap) {
      const txt = clean(wrap.innerText);
      if (txt) return txt;
    }
    const ph = clean(el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('name'));
    if (ph) return ph;
    if (tag === 'input' && ['button', 'submit', 'reset'].includes((el.type || '').toLowerCase())) {
      return clean(el.value);
    }
  }
  const txt = clean(el.innerText || el.textContent);
  if (txt) return txt.slice(0, 160);
  return clean(el.getAttribute('title') || el.getAttribute('alt'));
};

const extractSrc = (el) => {
  const tag = (el.tagName || '').toLowerCase();
  if (tag === 'img') {
    return el.currentSrc || el.getAttribute('src') || el.getAttribute('data-src') || '';
  }
  const mAttr = el.getAttribute && el.getAttribute('m');
  if (mAttr && mAttr.startsWith('{')) {
    try {
      const parsed = JSON.parse(mAttr);
      if (parsed && typeof parsed.murl === 'string') return parsed.murl;
    } catch {}
  }
  const childImg = el.querySelector && el.querySelector('img');
  if (childImg && tag === 'a') {
    return childImg.currentSrc || childImg.getAttribute('src') || childImg.getAttribute('data-src') || '';
  }
  return '';
};

const evalXPath = (expr, ctx = document) => {
  let snap;
  try {
    snap = document.evaluate(expr, ctx, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
  } catch (e) {
    throw new Error('无效的 XPath 表达式 "' + expr + '": ' + e.message);
  }
  const out = [];
  for (let i = 0; i < snap.snapshotLength; i++) {
    let node = snap.snapshotItem(i);
    if (node && node.nodeType === 3) node = node.parentElement;
    else if (node && node.nodeType === 2) node = node.ownerElement;
    if (node && node.nodeType === 1 && !out.includes(node)) out.push(node);
  }
  return out;
};

const uniqueCss = (sel, el) => {
  try {
    const list = document.querySelectorAll(sel);
    return list.length === 1 && list[0] === el;
  } catch {
    return false;
  }
};

const uniqueXPath = (xp, el) => {
  try {
    const snap = document.evaluate(xp, document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
    return snap.snapshotLength === 1 && snap.snapshotItem(0) === el;
  } catch {
    return false;
  }
};

const cssSelector = (el) => {
  if (!el || el.nodeType !== 1) return '';
  if (isStableId(el.id)) {
    const byId = '#' + esc(el.id);
    if (uniqueCss(byId, el)) return byId;
  }
  const tag = el.tagName.toLowerCase();
  if (tag === 'input' && el.name && el.value) {
    const byNv = `input[name="${attrEsc(el.name)}"][value="${attrEsc(el.value)}"]`;
    if (uniqueCss(byNv, el)) return byNv;
  }
  for (const attr of ['data-testid', 'data-test', 'data-cy', 'name', 'aria-label', 'placeholder']) {
    const val = el.getAttribute(attr);
    if (val && val.length <= 64 && !/[\r\n]/.test(val)) {
      const candidate = `${tag}[${attr}="${attrEsc(val)}"]`;
      if (uniqueCss(candidate, el)) return candidate;
    }
  }
  const parts = [];
  let cur = el;
  for (let depth = 0; cur && cur.nodeType === 1 && depth < 6; depth++) {
    const cTag = cur.tagName.toLowerCase();
    if (isStableId(cur.id)) {
      const byId = '#' + esc(cur.id);
      if (uniqueCss(byId, cur)) {
        parts.unshift(byId);
        break;
      }
    }
    let seg = cTag;
    const classes = Array.from(cur.classList || [])
      .filter((c) => c && c.length <= 32 && !/[:\[\]\/]/.test(c) && !/^[a-z]{1,2}\d{4,}$/i.test(c))
      .slice(0, 2);
    if (classes.length) seg += '.' + classes.map(esc).join('.');
    const parent = cur.parentElement;
    if (parent) {
      const same = Array.from(parent.children).filter((s) => s.tagName === cur.tagName);
      if (same.length > 1) {
        seg += `:nth-of-type(${same.indexOf(cur) + 1})`;
      }
    }
    parts.unshift(seg);
    const joined = parts.join(' > ');
    if (uniqueCss(joined, el)) return joined;
    if (cTag === 'body' || cTag === 'main' || cTag === 'form') break;
    cur = parent;
  }
  return parts.join(' > ') || tag;
};

const xpathOf = (el) => {
  if (!el || el.nodeType !== 1) return '';
  const tag = el.tagName.toLowerCase();
  if (isStableId(el.id)) {
    const xp = `//*[@id=${xpathLit(el.id)}]`;
    if (uniqueXPath(xp, el)) return xp;
  }
  if (tag === 'input' && el.name && el.value) {
    const xp = `//input[@name=${xpathLit(el.name)} and @value=${xpathLit(el.value)}]`;
    if (uniqueXPath(xp, el)) return xp;
  }
  for (const attr of ['data-testid', 'data-test', 'data-cy', 'name', 'aria-label', 'placeholder', 'title', 'alt']) {
    const val = el.getAttribute(attr);
    if (val && val.length <= 64 && !/[\r\n]/.test(val)) {
      const xp = `//${tag}[@${attr}=${xpathLit(val)}]`;
      if (uniqueXPath(xp, el)) return xp;
    }
  }
  const role = (el.getAttribute('role') || '').trim();
  const txt = clean(el.innerText || '');
  if (
    txt.length >= 1
    && txt.length <= 40
    && !/[\r\n]/.test(txt)
    && (['a', 'button', 'label', 'summary', 'option', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6'].includes(tag) || role)
  ) {
    const byText = `//${tag}[normalize-space()=${xpathLit(txt)}]`;
    if (uniqueXPath(byText, el)) return byText;
    if (role) {
      const byRoleText = `//${tag}[@role=${xpathLit(role)} and normalize-space()=${xpathLit(txt)}]`;
      if (uniqueXPath(byRoleText, el)) return byRoleText;
    }
  }
  const segments = [];
  let cur = el;
  while (cur && cur.nodeType === 1) {
    const cTag = cur.tagName.toLowerCase();
    if (cur !== el && isStableId(cur.id)) {
      const anchor = `//*[@id=${xpathLit(cur.id)}]`;
      const candidate = anchor + '/' + segments.join('/');
      if (uniqueXPath(candidate, el)) return candidate;
    }
    const parent = cur.parentElement;
    if (!parent) {
      segments.unshift(cTag);
      break;
    }
    const same = Array.from(parent.children).filter((s) => s.tagName === cur.tagName);
    const seg = same.length > 1 ? `${cTag}[${same.indexOf(cur) + 1}]` : cTag;
    segments.unshift(seg);
    cur = parent;
  }
  return '/' + segments.join('/');
};

const isXPathSyntax = (raw) => {
  const s = raw.trim();
  return s.startsWith('/')
    || s.startsWith('(/')
    || s.startsWith('./')
    || s.startsWith('..');
};

const splitHasText = (raw) => {
  const m = raw.match(/^(.*?):(has-text|text-is|text)\(\s*(.+?)\s*\)\s*$/i);
  if (!m) return null;
  return {
    base: m[1].trim() || '*',
    exact: m[2].toLowerCase() === 'text-is',
    needle: unquote(m[3]).toLowerCase(),
  };
};

const queryLocator = (raw, opts = {}) => {
  const visibleOnly = Boolean(opts.visibleOnly);
  const s = String(raw || '').trim();
  if (!s) return [];
  const lower = s.toLowerCase();
  let matches = [];
  if (lower.startsWith('xpath=')) {
    matches = evalXPath(s.slice(6).trim());
  } else if (isXPathSyntax(s)) {
    matches = evalXPath(s);
  } else if (lower.startsWith('css=')) {
    const expr = s.slice(4).trim();
    try {
      matches = Array.from(document.querySelectorAll(expr));
    } catch (e) {
      throw new Error('无效的 CSS 选择器 "' + expr + '": ' + e.message);
    }
  } else if (lower.startsWith('id=')) {
    const el = document.getElementById(unquote(s.slice(3)));
    matches = el ? [el] : [];
  } else if (lower.startsWith('name=')) {
    const val = attrEsc(unquote(s.slice(5)));
    matches = Array.from(document.querySelectorAll(`[name="${val}"]`));
  } else if (lower.startsWith('testid=') || lower.startsWith('test-id=')) {
    const val = attrEsc(unquote(s.slice(s.indexOf('=') + 1)));
    matches = Array.from(document.querySelectorAll(`[data-testid="${val}"],[data-test="${val}"],[data-cy="${val}"]`));
  } else if (lower.startsWith('placeholder=')) {
    const needle = unquote(s.slice(12)).toLowerCase();
    const inputs = Array.from(document.querySelectorAll('input[placeholder],textarea[placeholder]'));
    const exact = inputs.filter((el) => clean(el.getAttribute('placeholder')).toLowerCase() === needle);
    matches = exact.length ? exact : inputs.filter((el) => clean(el.getAttribute('placeholder')).toLowerCase().includes(needle));
  } else if (lower.startsWith('aria=') || lower.startsWith('label=')) {
    const needle = unquote(s.slice(s.indexOf('=') + 1)).toLowerCase();
    const all = Array.from(document.querySelectorAll('a,button,input,textarea,select,[aria-label],[role]'));
    const exact = all.filter((el) => nameOf(el).toLowerCase() === needle);
    matches = exact.length ? exact : all.filter((el) => nameOf(el).toLowerCase().includes(needle));
  } else if (lower.startsWith('role=')) {
    const spec = s.slice(5).trim();
    const m = spec.match(/^([a-z0-9_-]+)(?:\[\s*name\s*(\*?=)\s*(.+?)\s*\])?$/i);
    if (!m) {
      throw new Error('无效的 role 选择器 "' + s + '"，示例: role=button[name="登录"]');
    }
    const wantRole = m[1].toLowerCase();
    const op = m[2] || '';
    const wantName = m[3] ? unquote(m[3]).toLowerCase() : null;
    const pool = Array.from(document.querySelectorAll('a,button,input,textarea,select,img,h1,h2,h3,h4,h5,h6,[role],[contenteditable]'));
    const byRole = pool.filter((el) => roleOf(el) === wantRole);
    if (wantName !== null) {
      const exact = byRole.filter((el) => nameOf(el).toLowerCase() === wantName);
      const sub = byRole.filter((el) => nameOf(el).toLowerCase().includes(wantName));
      matches = op === '=' && exact.length ? exact : (exact.length ? exact.concat(sub.filter((e) => !exact.includes(e))) : sub);
    } else {
      matches = byRole;
    }
  } else if (lower.startsWith('text==') || lower.startsWith('text=')) {
    const exactFlag = lower.startsWith('text==') || /^text=\s*["']/.test(lower);
    const needle = unquote(s.slice(lower.startsWith('text==') ? 6 : 5)).toLowerCase();
    const root = document.body || document.documentElement;
    const pool = [];
    if (root) {
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, {
        acceptNode(node) {
          const t = node.tagName.toLowerCase();
          if (['script', 'style', 'noscript', 'template', 'svg'].includes(t)) return NodeFilter.FILTER_REJECT;
          return NodeFilter.FILTER_ACCEPT;
        },
      });
      let cur = walker.nextNode();
      while (cur) {
        if (!visibleOnly || isVisible(cur)) {
          const nm = nameOf(cur).toLowerCase();
          const hit = exactFlag ? nm === needle : nm.includes(needle);
          if (hit) pool.push(cur);
        }
        cur = walker.nextNode();
      }
    }
    // Prefer interactive and deepest matching nodes over outer wrapper containers.
    const leafish = pool.filter((el) => !pool.some((other) => other !== el && el.contains(other) && (isInteractive(other) || !isInteractive(el))));
    leafish.sort((a, b) => {
      const aExact = nameOf(a).toLowerCase() === needle ? 0 : 1;
      const bExact = nameOf(b).toLowerCase() === needle ? 0 : 1;
      if (aExact !== bExact) return aExact - bExact;
      const aInt = isInteractive(a) ? 0 : 1;
      const bInt = isInteractive(b) ? 0 : 1;
      return aInt - bInt;
    });
    matches = leafish;
  } else if (splitHasText(s)) {
    const ht = splitHasText(s);
    let baseList = [];
    try {
      baseList = Array.from(document.querySelectorAll(ht.base));
    } catch (e) {
      throw new Error('无效的选择器 "' + s + '": ' + e.message);
    }
    matches = baseList.filter((el) => {
      const nm = nameOf(el).toLowerCase();
      return ht.exact ? nm === ht.needle : nm.includes(ht.needle);
    });
  } else {
    try {
      matches = Array.from(document.querySelectorAll(s));
    } catch (e) {
      throw new Error('无效的选择器 "' + s + '": ' + e.message);
    }
  }
  return visibleOnly ? matches.filter(isVisible) : matches;
};

const inspectElement = (el, preferredSelector, preferredXpath) => {
  const tag = (el.tagName || '').toLowerCase();
  const type = (el.type || '').toLowerCase();
  const role = (el.getAttribute && el.getAttribute('role') || '').toLowerCase();
  const raw = nameOf(el) || tag;
  const selectableRoles = ['option','tab','radio','checkbox','menuitem','menuitemcheckbox','menuitemradio','treeitem','gridcell','listbox','combobox','switch'];
  const selectable = tag === 'select' || tag === 'option'
    || (tag === 'input' && (type === 'checkbox' || type === 'radio'))
    || selectableRoles.includes(role);
  let control = 'element';
  let checked = null;
  let selectedValue = null;
  let options = [];
  let groupLabel = null;
  if (tag === 'select') {
    control = el.multiple ? 'multiselect' : 'select';
    options = Array.from(el.options || []).slice(0, 60).map((o) => ({
      value: String(o.value ?? ''),
      label: clean(o.label || o.text || o.value || ''),
    }));
    const selectedValues = Array.from(el.selectedOptions || []).map((o) => String(o.value ?? ''));
    selectedValue = el.multiple ? null : (selectedValues[0] ?? String(el.value ?? ''));
  } else if ((tag === 'input' && type === 'checkbox') || role === 'checkbox' || role === 'switch' || role === 'menuitemcheckbox') {
    control = 'checkbox';
    checked = tag === 'input' ? Boolean(el.checked) : el.getAttribute('aria-checked') === 'true';
  } else if (tag === 'input' && type === 'radio') {
    control = 'radio';
    selectedValue = String(el.value || raw);
    const fs = el.closest && el.closest('fieldset');
    const leg = fs && fs.querySelector('legend');
    groupLabel = clean((leg && leg.innerText) || el.name || raw);
    const group = el.name
      ? Array.from(document.querySelectorAll(`input[type="radio"][name="${attrEsc(el.name)}"]`))
      : [el];
    options = group.slice(0, 40).map((item) => ({
      value: String(item.value || nameOf(item)),
      label: nameOf(item).slice(0, 64) || String(item.value || ''),
      selector: cssSelector(item),
      xpath: xpathOf(item),
    }));
  } else if (role === 'radio' || role === 'option' || role === 'tab' || role === 'menuitemradio') {
    control = role === 'radio' ? 'radio' : 'choice';
    selectedValue = clean(el.getAttribute('data-value') || el.getAttribute('value') || raw);
    const container = (el.closest && el.closest('[role="radiogroup"],[role="listbox"],[role="tablist"],[role="menu"]')) || el.parentElement;
    if (container) {
      groupLabel = clean(container.getAttribute('aria-label') || '') || null;
      const siblings = Array.from(container.querySelectorAll(`[role="${role}"]`)).slice(0, 40);
      if (siblings.length > 1) {
        options = siblings.map((item) => ({
          value: clean(item.getAttribute('data-value') || item.getAttribute('value') || nameOf(item)),
          label: nameOf(item).slice(0, 64),
          selector: cssSelector(item),
          xpath: xpathOf(item),
        }));
      }
    }
  } else if (tag === 'input' && type === 'password') {
    control = 'password';
  } else if (tag === 'input' || tag === 'textarea' || el.isContentEditable) {
    control = 'text';
  }
  const r = el.getBoundingClientRect();
  return {
    cx: r.left + r.width / 2,
    cy: r.top + r.height / 2,
    box: [r.left, r.top, r.width, r.height],
    label: raw.slice(0, 64),
    tag,
    selectable,
    password: tag === 'input' && type === 'password',
    selector: preferredSelector || cssSelector(el),
    xpath: preferredXpath || xpathOf(el),
    control,
    checked,
    selectedValue,
    options,
    groupLabel,
  };
};

return {
  esc, attrEsc, clean, unquote, isStableId, xpathLit, isVisible, inViewport,
  roleOf, isInteractive, nameOf, extractSrc, evalXPath, uniqueCss, uniqueXPath,
  cssSelector, xpathOf, isXPathSyntax, queryLocator, inspectElement,
};
"###;

fn compact_hint(raw: &str, max_chars: usize) -> String {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (idx, ch) in collapsed.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn host_of(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or(url).to_owned()
}

fn extract_xpath_expr(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("xpath=")) {
        let rest = trimmed[6..].trim();
        return (!rest.is_empty()).then_some(rest);
    }
    if trimmed.starts_with('/')
        || trimmed.starts_with("(/")
        || trimmed.starts_with("./")
        || trimmed.starts_with("..")
    {
        return Some(trimmed);
    }
    None
}

/// Resolves the dual `(selector, xpath, prefer_xpath, index)` pair to persist in a recorded step.
/// Always preserves BOTH an XPath locator and a CSS/universal selector fallback so replay remains
/// resilient even when classes or DOM wrappers change.
fn recorded_locators(target: &Target<'_>, located: &LocatedTarget) -> (String, Option<String>, bool, usize) {
    let fallback_sel = located.selector.clone();
    let fallback_xp = (!located.xpath.is_empty()).then(|| located.xpath.clone());
    match target {
        Target::Locator { selector, xpath, index, prefer_xpath } => {
            let explicit_xp = xpath.map(str::trim).filter(|s| !s.is_empty());
            let explicit_sel = selector.map(str::trim).filter(|s| !s.is_empty());
            if let Some(xp) = explicit_xp {
                let rec_sel = explicit_sel.map(str::to_owned).unwrap_or(fallback_sel);
                let pref = *prefer_xpath || explicit_sel.is_none();
                (rec_sel, Some(xp.to_owned()), pref, *index)
            } else if let Some(sel) = explicit_sel {
                if let Some(xp_expr) = extract_xpath_expr(sel) {
                    (fallback_sel, Some(xp_expr.to_owned()), true, *index)
                } else {
                    (sel.to_owned(), fallback_xp, *prefer_xpath, *index)
                }
            } else {
                let pref = fallback_xp.is_some();
                (fallback_sel, fallback_xp, pref, *index)
            }
        }
        Target::Ref(_) => {
            let pref = fallback_xp.is_some();
            (fallback_sel, fallback_xp, pref, 0)
        }
    }
}

fn truncate(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n…（结果已截断）");
    }
    text
}

impl Browser {
    pub async fn start(
        executable: PathBuf,
        profile: &Path,
        screenshots: PathBuf,
        events: mpsc::UnboundedSender<BrowserEvent>,
    ) -> Result<Arc<Self>> {
        let process = chrome::launch(&executable, profile).await?;
        let cdp = process.cdp.clone();
        let browser = Arc::new(Self {
            cdp: cdp.clone(),
            process: tokio::sync::Mutex::new(Some(process)),
            state: Mutex::new(State { scale: 1.0, ..State::default() }),
            events,
            executable,
            screenshots,
        });
        tokio::spawn(Self::event_loop(Arc::downgrade(&browser), cdp.subscribe(), cdp.closed()));

        let setup = async {
            browser.cdp.send(target::SetDiscoverTargetsParams::new(true), None).await?;
            let targets = browser.cdp.send(target::GetTargetsParams::default(), None).await?;
            for info in targets["targetInfos"].as_array().into_iter().flatten() {
                if info["type"] == "page" {
                    browser.attach(info).await?;
                }
            }
            if browser.state.lock().expect("state").tabs.is_empty() {
                browser.new_tab("about:blank").await?;
            }
            anyhow::Ok(())
        };
        match tokio::time::timeout(Duration::from_secs(30), setup).await {
            Ok(Ok(())) => Ok(browser),
            Ok(Err(error)) => {
                browser.shutdown().await;
                Err(error.context("Chrome did not accept the DevTools connection"))
            }
            Err(_) => {
                browser.shutdown().await;
                bail!("Chrome did not respond over the DevTools pipe")
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Some(process) = self.process.lock().await.take() {
            process.kill().await;
        }
    }

    async fn event_loop(
        browser: std::sync::Weak<Self>,
        mut events: tokio::sync::broadcast::Receiver<Arc<Event>>,
        mut closed: tokio::sync::watch::Receiver<bool>,
    ) {
        loop {
            let event = tokio::select! {
                event = events.recv() => match event {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                },
                _ = closed.wait_for(|closed| *closed) => break,
            };
            let Some(browser) = browser.upgrade() else { return };
            browser.on_event(&event);
        }
        if let Some(browser) = browser.upgrade() {
            let _ = browser.events.send(BrowserEvent::Closed);
        }
    }

    fn on_event(self: &Arc<Self>, event: &Event) {
        let params = &event.params;
        match event.method.as_str() {
            "Page.screencastFrame" => self.on_frame(event),
            "Target.targetCreated" if params["targetInfo"]["type"] == "page" => {
                let browser = self.clone();
                let info = params["targetInfo"].clone();
                tokio::spawn(async move {
                    if let Err(error) = browser.attach(&info).await {
                        eprintln!("browser: attach failed: {error:#}");
                    }
                });
            }
            "Page.frameStartedLoading" | "Page.navigatedWithinDocument" => {
                let is_active = {
                    let state = self.state.lock().expect("state");
                    state
                        .tabs
                        .get(state.active)
                        .is_some_and(|t| Some(t.session_id.as_str()) == event.session_id.as_deref())
                };
                if is_active {
                    self.emit_guide(json!({ "type": "guide", "clearBox": true }));
                    if event.method == "Page.navigatedWithinDocument"
                        && let Some(url) = params["url"].as_str().filter(|u| !u.is_empty())
                    {
                        let mut state = self.state.lock().expect("state");
                        let active = state.active;
                        if let Some(tab) = state.tabs.get_mut(active)
                            && tab.url != url
                        {
                            tab.url = url.to_owned();
                            let _ = self.events.send(BrowserEvent::Location(url.to_owned()));
                        }
                    }
                }
            }
            "Page.frameNavigated" if params["frame"]["parentId"].is_null() => {
                let is_active = {
                    let state = self.state.lock().expect("state");
                    state
                        .tabs
                        .get(state.active)
                        .is_some_and(|t| Some(t.session_id.as_str()) == event.session_id.as_deref())
                };
                if is_active {
                    self.emit_guide(json!({ "type": "guide", "clearBox": true }));
                }
            }
            "Target.targetInfoChanged" => {
                let info = &params["targetInfo"];
                let mut state = self.state.lock().expect("state");
                let active = state.active;
                let Some(index) = state.tabs.iter().position(|t| info["targetId"] == t.target_id.as_str()) else {
                    return;
                };
                let tab = &mut state.tabs[index];
                tab.title = info["title"].as_str().unwrap_or_default().to_owned();
                let url = info["url"].as_str().unwrap_or_default();
                if tab.url != url {
                    tab.url = url.to_owned();
                    if index == active {
                        let _ = self.events.send(BrowserEvent::Location(url.to_owned()));
                        let _ = self.events.send(BrowserEvent::Cursor(json!({ "type": "guide", "clearBox": true })));
                    }
                }
            }
            "Target.targetDestroyed" | "Target.detachedFromTarget" => {
                let id = params["targetId"].as_str().unwrap_or_default();
                let session = params["sessionId"].as_str().unwrap_or_default();
                self.remove_tab(|tab| tab.target_id == id || tab.session_id == session);
            }
            _ => {}
        }
    }

    fn on_frame(self: &Arc<Self>, event: &Event) {
        let params = &event.params;
        if let Some(id) = params["sessionId"].as_i64() {
            let cdp = self.cdp.clone();
            let session = event.session_id.clone();
            tokio::spawn(async move {
                let _ = cdp.send(page::ScreencastFrameAckParams::new(id), session.as_deref()).await;
            });
        }
        let Some(jpeg) = params["data"].as_str().and_then(|data| STANDARD.decode(data).ok()) else { return };
        let Some((width, height)) = media::jpeg_size(&jpeg) else { return };
        let mut state = self.state.lock().expect("state");
        if state.streaming.as_deref() != event.session_id.as_deref() {
            return;
        }
        if let Some(css) = params["metadata"]["deviceWidth"].as_f64().filter(|w| *w > 0.0) {
            state.scale = f64::from(width) / css;
        }
        state.seq = state.seq.wrapping_add(1);
        let frame = Frame { seq: state.seq, width, height, jpeg: jpeg.into() };
        let _ = self.events.send(BrowserEvent::Frame(frame));
    }

    async fn attach(&self, info: &Value) -> Result<String> {
        let target_id = info["targetId"].as_str().context("target without id")?.to_owned();
        if !self.state.lock().expect("state").known.insert(target_id.clone()) {
            // Another task is attaching it (targetCreated vs. startup); wait for its tab.
            for _ in 0..100 {
                let settled = {
                    let state = self.state.lock().expect("state");
                    state.tabs.iter().any(|t| t.target_id == target_id) || !state.known.contains(&target_id)
                };
                if settled {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            return Ok(target_id);
        }
        let attached = self
            .cdp
            .send(
                build(target::AttachToTargetParams::builder().target_id(target_id.clone()).flatten(true).build())?,
                None,
            )
            .await;
        let session_id = match attached {
            Ok(result) => result["sessionId"].as_str().context("attach without session")?.to_owned(),
            Err(error) => {
                self.state.lock().expect("state").known.remove(&target_id);
                return Err(error);
            }
        };
        let _ = self.cdp.send(page::EnableParams::default(), Some(&session_id)).await;
        let tab = Tab {
            target_id: target_id.clone(),
            session_id,
            url: info["url"].as_str().unwrap_or_default().to_owned(),
            title: info["title"].as_str().unwrap_or_default().to_owned(),
        };
        self.state.lock().expect("state").tabs.push(tab);
        Ok(target_id)
    }

    fn remove_tab(self: &Arc<Self>, matches: impl Fn(&Tab) -> bool) {
        let mut state = self.state.lock().expect("state");
        let Some(index) = state.tabs.iter().position(matches) else { return };
        let tab = state.tabs.remove(index);
        state.known.remove(&tab.target_id);
        let was_active = index == state.active;
        if index < state.active || state.active >= state.tabs.len() {
            state.active = state.active.saturating_sub(1);
        }
        if was_active {
            state.refs = None;
            let restream = state.streaming.take().is_some() && state.want_stream;
            if let Some(url) = state.tabs.get(state.active).map(|t| t.url.clone()) {
                let _ = self.events.send(BrowserEvent::Location(url));
            }
            drop(state);
            if restream {
                let browser = self.clone();
                tokio::spawn(async move { browser.set_streaming(true).await });
            }
        }
    }

    fn active(&self) -> Result<Tab> {
        let state = self.state.lock().expect("state");
        state.tabs.get(state.active).cloned().context("浏览器没有打开的标签页")
    }

    pub fn location(&self) -> Option<String> {
        self.active().ok().map(|tab| tab.url)
    }

    pub fn take_last_step(&self) -> Option<RecordedStep> {
        self.state.lock().expect("state").last_step.take()
    }

    fn record_step(&self, step: RecordedStep) {
        self.state.lock().expect("state").last_step = Some(step);
    }

    pub fn summary(&self) -> Value {
        let state = self.state.lock().expect("state");
        let tab = state.tabs.get(state.active);
        json!({
            "running": !self.cdp.is_closed(),
            "tabs": state.tabs.len(),
            "activeTab": state.active,
            "url": tab.map(|t| t.url.clone()),
            "title": tab.map(|t| t.title.clone()),
            "executable": self.executable,
        })
    }

    // ── screencast ────────────────────────────────────────────────────────

    pub async fn set_streaming(&self, on: bool) {
        let (current, wanted) = {
            let mut state = self.state.lock().expect("state");
            state.want_stream = on;
            let wanted = if on { state.tabs.get(state.active).map(|t| t.session_id.clone()) } else { None };
            (state.streaming.clone(), wanted)
        };
        if current == wanted {
            return;
        }
        if let Some(session) = &current {
            let _ = self.cdp.send(page::StopScreencastParams::default(), Some(session)).await;
        }
        self.state.lock().expect("state").streaming = wanted.clone();
        if let Some(session) = &wanted {
            let params = page::StartScreencastParams::builder()
                .format(page::StartScreencastFormat::Jpeg)
                .quality(70)
                .max_width(i64::from(VIEWPORT.0))
                .max_height(i64::from(VIEWPORT.1))
                .every_nth_frame(1)
                .build();
            if let Err(error) = self.cdp.send(params, Some(session)).await {
                eprintln!("browser: screencast failed: {error:#}");
                self.state.lock().expect("state").streaming = None;
            }
        }
    }

    // ── tools ─────────────────────────────────────────────────────────────

    async fn eval(&self, session: &str, expression: &str) -> Result<Value> {
        let params = build(
            runtime::EvaluateParams::builder()
                .expression(expression)
                .return_by_value(true)
                .await_promise(true)
                .user_gesture(true)
                .build(),
        )?;
        let result = self.cdp.send(params, Some(session)).await?;
        if let Some(details) = result.get("exceptionDetails") {
            let message =
                details["exception"]["description"].as_str().or(details["text"].as_str()).unwrap_or("JavaScript 异常");
            bail!("{message}");
        }
        Ok(result["result"].clone())
    }

    async fn wait_loaded(&self, session: &str, deadline: Instant) -> Result<()> {
        loop {
            if let Ok(state) = self.eval(session, "document.readyState").await
                && state["value"] != "loading"
            {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!("页面加载超时");
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    async fn page_info(&self, session: &str) -> (String, String) {
        let value = self
            .eval(session, "JSON.stringify([document.title, location.href])")
            .await
            .ok()
            .and_then(|v| v["value"].as_str().and_then(|s| serde_json::from_str::<(String, String)>(s).ok()));
        value.unwrap_or_default()
    }

    pub async fn navigate(&self, url: &str, wait: bool) -> Result<String> {
        let url = validate_url(url)?;
        let tab = self.active()?;
        let host = host_of(url);
        self.emit_guide(json!({
            "type": "guide",
            "action": "navigate",
            "phase": "active",
            "label": host,
            "clearBox": true,
        }));
        let result = self.cdp.send(page::NavigateParams::new(url), Some(&tab.session_id)).await?;
        if let Some(error) = result["errorText"].as_str().filter(|e| !e.is_empty()) {
            bail!("打开 {url} 失败: {error}");
        }
        self.state.lock().expect("state").refs = None;
        self.record_step(RecordedStep::Navigate {
            url: url.to_owned(),
            label: (!host.is_empty()).then_some(host),
        });
        if !wait {
            return Ok(String::new());
        }
        // Let the navigation commit before polling readyState of the new document.
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.wait_loaded(&tab.session_id, Instant::now() + NAVIGATION_TIMEOUT).await?;
        let (title, href) = self.page_info(&tab.session_id).await;
        Ok(format!(
            "已打开 {href}\n标题: {title}\n下一步可直接传 xpath 或 selector（支持 XPath //…、CSS、text=…、role=…）执行 click / fill / hover / wait_for，或调用 locate 精准查询目标元素（仅在需要了解整页结构时再调用 snapshot）。"
        ))
    }

    pub async fn stop_loading(&self) {
        if let Ok(tab) = self.active() {
            let _ = self.cdp.send(page::StopLoadingParams::default(), Some(&tab.session_id)).await;
        }
    }

    /// Lightweight precision DOM locator: queries by XPath, CSS, `text=`, `role=`, `id=`, `testid=`, etc.
    /// Returns compact matching nodes with ready-to-use `xpath` and `sel` (no full snapshot or screenshot).
    #[allow(clippy::too_many_arguments)]
    pub async fn locate(
        &self,
        xpath: Option<&str>,
        selector: Option<&str>,
        text: Option<&str>,
        role: Option<&str>,
        name: Option<&str>,
        visible_only: bool,
        limit: usize,
    ) -> Result<String> {
        let tab = self.active()?;
        let effective_expr = if let Some(xp) = xpath.map(str::trim).filter(|s| !s.is_empty()) {
            format!("xpath={xp}")
        } else if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
            sel.to_owned()
        } else if let Some(r) = role.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
                format!("role={r}[name={}]", serde_json::to_string(n)?)
            } else {
                format!("role={r}")
            }
        } else if let Some(txt) = text.map(str::trim).filter(|s| !s.is_empty()) {
            format!("text={txt}")
        } else {
            bail!("locate 需要提供 xpath、selector、role 或 text 之一");
        };
        self.emit_guide(json!({
            "type": "guide",
            "action": "locate",
            "phase": "active",
            "text": compact_hint(&effective_expr, 48),
            "clearBox": true,
        }));
        let max_items = limit.clamp(1, 100);
        let expr_arg = serde_json::to_string(&effective_expr)?;
        let helpers = LOCATOR_HELPERS_JS;
        let script = format!(
            r###"((__tw) => {{
                const expr = {expr_arg};
                const visibleOnly = {visible_only};
                const maxItems = {max_items};
                const vw = window.innerWidth || 0;
                const vh = window.innerHeight || 0;
                const matched = __tw.queryLocator(expr, {{ visibleOnly }});
                const total = matched.length;
                const items = matched.slice(0, maxItems).map((el, idx) => {{
                    const tag = el.tagName.toLowerCase();
                    const role = __tw.roleOf(el);
                    const flags = [];
                    if (document.activeElement === el) flags.push('focused');
                    if (el.disabled || el.getAttribute('aria-disabled') === 'true') flags.push('disabled');
                    if (el.checked || el.getAttribute('aria-checked') === 'true') flags.push('checked');
                    if (el.getAttribute('aria-selected') === 'true') flags.push('selected');
                    if (el.getAttribute('aria-expanded') === 'true') flags.push('expanded');
                    let value = '';
                    if ((tag === 'input' || tag === 'textarea' || tag === 'select') && (el.type || '').toLowerCase() !== 'password') {{
                        value = __tw.clean(el.value);
                    }}
                    const href = tag === 'a' ? (el.getAttribute('href') || '') : '';
                    const src = __tw.extractSrc(el);
                    const r = el.getBoundingClientRect();
                    return {{
                        index: idx,
                        tag,
                        role,
                        name: __tw.nameOf(el),
                        xpath: __tw.xpathOf(el),
                        selector: __tw.cssSelector(el),
                        value,
                        href: href.startsWith('javascript:') ? '' : href,
                        src: src.startsWith('data:') ? '' : src,
                        inViewport: __tw.inViewport(el),
                        visible: __tw.isVisible(el),
                        rect: [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)],
                        flags,
                    }};
                }});
                return JSON.stringify({{
                    url: location.href || '',
                    viewport: [vw, vh],
                    total,
                    items,
                }});
            }})((() => {{ {helpers} }})())"###
        );
        let value = self.eval(&tab.session_id, &script).await?;
        let raw = value["value"].as_str().context("定位查询失败")?;
        let parsed: Value = serde_json::from_str(raw).context("解析 locate 结果失败")?;
        let total = parsed["total"].as_u64().unwrap_or(0);
        let items = parsed["items"].as_array().cloned().unwrap_or_default();
        let vw = parsed["viewport"][0].as_i64().unwrap_or(0);
        let vh = parsed["viewport"][1].as_i64().unwrap_or(0);
        if items.is_empty() {
            return Ok(format!("未找到匹配定位器 {effective_expr:?} 的元素（视口 {vw}x{vh}）。"));
        }
        let mut out = format!(
            "定位器: {effective_expr}\n匹配元素: {}/{total}（视口 {vw}x{vh}）\n",
            items.len()
        );
        for item in &items {
            let idx = item["index"].as_u64().unwrap_or(0);
            let tag = item["tag"].as_str().unwrap_or("");
            let role = item["role"].as_str().unwrap_or(tag);
            let name = compact_hint(item["name"].as_str().unwrap_or(""), 120);
            let xp = item["xpath"].as_str().unwrap_or("");
            let sel = item["selector"].as_str().unwrap_or("");
            out.push_str(&format!("[{idx}] {role}"));
            if !name.is_empty() {
                out.push_str(&format!(" \"{}\"", name.replace('"', "\\\"")));
            }
            if !xp.is_empty() {
                out.push_str(&format!(" xpath=\"{}\"", xp.replace('"', "\\\"")));
            }
            if !sel.is_empty() {
                out.push_str(&format!(" sel=\"{}\"", sel.replace('"', "\\\"")));
            }
            if item["inViewport"].as_bool().unwrap_or(false) {
                out.push_str(" [viewport]");
            } else if !item["visible"].as_bool().unwrap_or(true) {
                out.push_str(" [hidden]");
            }
            if let Some(flags) = item["flags"].as_array() {
                for f in flags.iter().filter_map(Value::as_str) {
                    out.push_str(&format!(" [{f}]"));
                }
            }
            let val = compact_hint(item["value"].as_str().unwrap_or(""), 120);
            if !val.is_empty() && val != name {
                out.push_str(&format!(" value=\"{}\"", val.replace('"', "\\\"")));
            }
            let href = compact_hint(item["href"].as_str().unwrap_or(""), 160);
            if !href.is_empty() {
                out.push_str(&format!(" href=\"{}\"", href.replace('"', "\\\"")));
            }
            let src = compact_hint(item["src"].as_str().unwrap_or(""), 160);
            if !src.is_empty() {
                out.push_str(&format!(" src=\"{}\"", src.replace('"', "\\\"")));
            }
            out.push('\n');
        }
        if total as usize > items.len() {
            out.push_str("…（仅展示前部分匹配，可收紧 xpath/selector 或调大 limit）\n");
        }
        Ok(out)
    }

    pub async fn snapshot(
        &self,
        selector: Option<&str>,
        xpath: Option<&str>,
        interactive_only: bool,
        limit: usize,
        mode: &str,
    ) -> Result<String> {
        let tab = self.active()?;
        self.emit_guide(json!({
            "type": "guide",
            "action": "snapshot",
            "phase": "active",
            "clearBox": true,
        }));
        if mode == "ax" {
            let _ = self.cdp.send(accessibility::EnableParams::default(), Some(&tab.session_id)).await;
            let tree = self.cdp.send(accessibility::GetFullAxTreeParams::default(), Some(&tab.session_id)).await?;
            let nodes = tree["nodes"].as_array().cloned().unwrap_or_default();
            let (title, url) = self.page_info(&tab.session_id).await;
            let snapshot = snapshot::render(&nodes, &title, &url);
            let refs = snapshot.refs.into_iter().map(|(k, v)| (k, RefTarget::BackendNode(v))).collect();
            self.state.lock().expect("state").refs = Some((tab.session_id, refs));
            return Ok(snapshot.text);
        }

        let max_items = limit.clamp(10, 500);
        let scope_expr = xpath
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|xp| format!("xpath={xp}"))
            .or_else(|| selector.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned));
        let selector_arg = serde_json::to_string(&scope_expr)?;
        let helpers = LOCATOR_HELPERS_JS;
        let script = format!(
            r###"((__tw) => {{
                const scopeSel = {selector_arg};
                const interactiveOnly = {interactive_only};
                const maxItems = {max_items};
                const vw = window.innerWidth || 0;
                const vh = window.innerHeight || 0;
                const sx = Math.round(window.scrollX || 0);
                const sy = Math.round(window.scrollY || 0);
                const isMeaningful = (el) => {{
                    if (__tw.isInteractive(el)) return true;
                    if (interactiveOnly) return false;
                    const tag = el.tagName.toLowerCase();
                    if (/^h[1-6]$/.test(tag) || tag === 'img') return true;
                    const role = (el.getAttribute('role') || '').toLowerCase();
                    if (['heading', 'img', 'article', 'dialog', 'alert'].includes(role)) return true;
                    if (['p', 'li', 'td', 'th', 'label', 'figcaption'].includes(tag)) {{
                        const direct = __tw.clean(el.innerText);
                        if (direct.length >= 2 && el.querySelectorAll('a,button,input,textarea,select').length === 0) return true;
                    }}
                    return false;
                }};
                let candidates = [];
                if (scopeSel) {{
                    const matched = __tw.queryLocator(scopeSel, {{ visibleOnly: false }});
                    if (matched.length === 0) {{
                        throw new Error('未找到匹配定位器 "' + scopeSel + '" 的元素');
                    }}
                    if (matched.length === 1 && !__tw.isInteractive(matched[0]) && matched[0].tagName.toLowerCase() !== 'img') {{
                        const walker = document.createTreeWalker(matched[0], NodeFilter.SHOW_ELEMENT);
                        let cur = walker.currentNode;
                        while (cur) {{
                            if (__tw.isVisible(cur) && isMeaningful(cur)) candidates.push(cur);
                            cur = walker.nextNode();
                        }}
                        if (candidates.length === 0 && __tw.isVisible(matched[0])) candidates = matched;
                    }} else {{
                        candidates = matched.filter(__tw.isVisible);
                    }}
                }} else {{
                    const root = document.body || document.documentElement;
                    if (root) {{
                        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, {{
                            acceptNode(node) {{
                                const t = node.tagName.toLowerCase();
                                if (['script', 'style', 'noscript', 'template', 'svg'].includes(t)) return NodeFilter.FILTER_REJECT;
                                return NodeFilter.FILTER_ACCEPT;
                            }}
                        }});
                        let cur = walker.nextNode();
                        while (cur) {{
                            if (__tw.isVisible(cur) && isMeaningful(cur)) candidates.push(cur);
                            cur = walker.nextNode();
                        }}
                    }}
                }}
                const total = candidates.length;
                const refs = Object.create(null);
                const items = [];
                const limitCount = Math.min(total, maxItems);
                for (let i = 0; i < limitCount; i++) {{
                    const el = candidates[i];
                    const ref = 'e' + (i + 1);
                    refs[ref] = el;
                    const tag = el.tagName.toLowerCase();
                    const role = __tw.roleOf(el);
                    const flags = [];
                    if (document.activeElement === el) flags.push('focused');
                    if (el.disabled || el.getAttribute('aria-disabled') === 'true') flags.push('disabled');
                    if (el.checked || el.getAttribute('aria-checked') === 'true') flags.push('checked');
                    if (el.getAttribute('aria-selected') === 'true') flags.push('selected');
                    if (el.getAttribute('aria-expanded') === 'true') flags.push('expanded');
                    let value = '';
                    if ((tag === 'input' || tag === 'textarea' || tag === 'select') && (el.type || '').toLowerCase() !== 'password') {{
                        value = __tw.clean(el.value);
                    }}
                    const href = tag === 'a' ? (el.getAttribute('href') || '') : '';
                    const src = __tw.extractSrc(el);
                    let size = '';
                    if (tag === 'img' && el.naturalWidth && el.naturalHeight) {{
                        size = `${{el.naturalWidth}}x${{el.naturalHeight}}`;
                    }}
                    let level = null;
                    if (/^h([1-6])$/.test(tag)) level = Number(tag.slice(1));
                    items.push({{
                        ref,
                        role,
                        tag,
                        name: __tw.nameOf(el),
                        selector: __tw.cssSelector(el),
                        xpath: __tw.xpathOf(el),
                        level,
                        value,
                        href: href.startsWith('javascript:') ? '' : href,
                        src: src.startsWith('data:') ? '' : src,
                        size,
                        inViewport: __tw.inViewport(el),
                        flags,
                    }});
                }}
                window.__twRefs = refs;
                return JSON.stringify({{
                    title: document.title || '',
                    url: location.href || '',
                    viewport: [vw, vh],
                    scroll: [sx, sy],
                    total,
                    truncated: total > maxItems,
                    items,
                }});
            }})((() => {{ {helpers} }})())"###
        );
        let value = self.eval(&tab.session_id, &script).await?;
        let raw = value["value"].as_str().context("提取渲染 DOM 失败")?;
        let data: snapshot::DomSnapshotData = serde_json::from_str(raw).context("解析渲染 DOM 快照失败")?;
        let snap = snapshot::render_dom(&data);
        let refs = snap
            .selectors
            .into_iter()
            .map(|(k, sel)| {
                let xp = snap.xpaths.get(&k).cloned().unwrap_or_default();
                (k, RefTarget::Dom { selector: sel, xpath: xp })
            })
            .collect();
        self.state.lock().expect("state").refs = Some((tab.session_id, refs));
        Ok(snap.text)
    }

    fn resolve_ref_target(&self, reference: &str) -> Result<(String, RefTarget)> {
        let state = self.state.lock().expect("state");
        let active = state.tabs.get(state.active).map(|t| t.session_id.as_str());
        match &state.refs {
            Some((session, refs)) if Some(session.as_str()) == active => refs
                .get(reference.trim())
                .map(|target| (session.clone(), target.clone()))
                .ok_or_else(|| anyhow!("未知的 ref {reference}；请直接传 xpath / selector 或先调用 locate / snapshot")),
            _ => bail!("页面已变化，请直接传 xpath / selector 或调用 locate 定位元素"),
        }
    }

    fn parse_located_target(raw: &str) -> Result<LocatedTarget> {
        let parsed: Value = serde_json::from_str(raw).context("解析元素位置失败")?;
        let cx = parsed["cx"].as_f64().context("缺少元素 X 坐标")?;
        let cy = parsed["cy"].as_f64().context("缺少元素 Y 坐标")?;
        let b = parsed["box"].as_array().context("缺少元素边界")?;
        let bounds = [
            b.first().and_then(Value::as_f64).unwrap_or(cx),
            b.get(1).and_then(Value::as_f64).unwrap_or(cy),
            b.get(2).and_then(Value::as_f64).unwrap_or(0.0),
            b.get(3).and_then(Value::as_f64).unwrap_or(0.0),
        ];
        let options: Vec<ChoiceOption> =
            serde_json::from_value(parsed["options"].clone()).unwrap_or_default();
        Ok(LocatedTarget {
            center: (cx, cy),
            bounds,
            hint: ElementHint {
                label: compact_hint(parsed["label"].as_str().unwrap_or_default(), 36),
                tag: parsed["tag"].as_str().unwrap_or_default().to_owned(),
                selectable: parsed["selectable"].as_bool().unwrap_or(false),
                password: parsed["password"].as_bool().unwrap_or(false),
            },
            selector: parsed["selector"].as_str().unwrap_or_default().to_owned(),
            xpath: parsed["xpath"].as_str().unwrap_or_default().to_owned(),
            control: parsed["control"].as_str().unwrap_or("element").to_owned(),
            checked: parsed["checked"].as_bool(),
            selected_value: parsed["selectedValue"].as_str().map(str::to_owned),
            options,
            group_label: parsed["groupLabel"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
            backend: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn locate_via_dom_js(
        &self,
        session: &str,
        ref_key: Option<&str>,
        selector: Option<&str>,
        xpath: Option<&str>,
        prefer_xpath: bool,
        index: usize,
    ) -> Result<LocatedTarget> {
        let ref_arg = serde_json::to_string(&ref_key)?;
        let sel_arg = serde_json::to_string(&selector)?;
        let xpath_arg = serde_json::to_string(&xpath)?;
        let helpers = LOCATOR_HELPERS_JS;
        let script = format!(
            r###"((__tw) => {{
                const refKey = {ref_arg};
                const sel = {sel_arg};
                const xp = {xpath_arg};
                const preferXpath = {prefer_xpath};
                const idx = {index};
                let el = null;
                let lastErr = null;
                if (refKey && window.__twRefs && window.__twRefs[refKey] && window.__twRefs[refKey].isConnected) {{
                    el = window.__twRefs[refKey];
                }}
                if (!el) {{
                    const attempts = [];
                    if (preferXpath) {{
                        if (xp) attempts.push({{ expr: xp, isXpath: true, idx }});
                        if (sel) attempts.push({{ expr: sel, isXpath: false, idx }});
                    }} else {{
                        if (sel) attempts.push({{ expr: sel, isXpath: false, idx }});
                        if (xp) attempts.push({{ expr: xp, isXpath: true, idx: 0 }});
                    }}
                    for (const a of attempts) {{
                        let list = [];
                        try {{
                            list = a.isXpath ? __tw.evalXPath(a.expr) : __tw.queryLocator(a.expr, {{ visibleOnly: false }});
                        }} catch (e) {{
                            lastErr = e;
                            continue;
                        }}
                        if (list.length === 0) {{
                            lastErr = new Error('未找到匹配定位器 "' + a.expr + '" 的元素');
                            continue;
                        }}
                        let picked = null;
                        if (a.idx < list.length) {{
                            picked = list[a.idx];
                        }} else if (a.idx > 0 && list.length === 1) {{
                            picked = list[0];
                        }} else {{
                            lastErr = new Error('匹配定位器 "' + a.expr + '" 的元素共 ' + list.length + ' 个，index=' + a.idx + ' 越界');
                            continue;
                        }}
                        const pr = picked.getBoundingClientRect();
                        if (pr.width <= 0.5 || pr.height <= 0.5) {{
                            // If hidden, try visible subset or next fallback locator.
                            const vis = list.filter(__tw.isVisible);
                            if (vis.length > a.idx) {{
                                picked = vis[a.idx];
                            }} else if (attempts.length > 1) {{
                                lastErr = new Error('定位器 "' + a.expr + '" 匹配的元素不可见');
                                continue;
                            }}
                        }}
                        el = picked;
                        break;
                    }}
                }}
                if (!el) {{
                    if (lastErr) throw lastErr;
                    throw new Error('元素已失效，请传 xpath / selector 或调用 locate 重新定位');
                }}
                let r = el.getBoundingClientRect();
                const vh = window.innerHeight || 0;
                const vw = window.innerWidth || 0;
                if (r.top < 0 || r.bottom > vh || r.left < 0 || r.right > vw) {{
                    el.scrollIntoView({{ block: 'center', inline: 'nearest', behavior: 'instant' }});
                    r = el.getBoundingClientRect();
                }}
                if (r.width <= 0.5 || r.height <= 0.5) {{
                    throw new Error('元素不可见，无法操作');
                }}
                window.__twLastTarget = el;
                const info = __tw.inspectElement(el, null, null);
                return JSON.stringify(info);
            }})((() => {{ {helpers} }})())"###
        );
        let value = self.eval(session, &script).await?;
        let raw = value["value"].as_str().context("定位元素失败")?;
        Self::parse_located_target(raw)
    }

    async fn resolve_and_locate(&self, target: Target<'_>) -> Result<(String, LocatedTarget)> {
        match target {
            Target::Locator { selector, xpath, index, prefer_xpath } => {
                let tab = self.active()?;
                let located =
                    self.locate_via_dom_js(&tab.session_id, None, selector, xpath, prefer_xpath, index).await?;
                Ok((tab.session_id, located))
            }
            Target::Ref(reference) => {
                let (session, ref_target) = self.resolve_ref_target(reference)?;
                match ref_target {
                    RefTarget::Dom { selector, xpath } => {
                        let located = self
                            .locate_via_dom_js(
                                &session,
                                Some(reference.trim()),
                                (!selector.is_empty()).then_some(selector.as_str()),
                                (!xpath.is_empty()).then_some(xpath.as_str()),
                                true,
                                0,
                            )
                            .await?;
                        Ok((session, located))
                    }
                    RefTarget::BackendNode(backend) => {
                        let (center, bounds) = self.locate_backend(&session, backend).await?;
                        let hint = self.inspect_element(&session, backend).await;
                        Ok((
                            session,
                            LocatedTarget {
                                center,
                                bounds,
                                selector: hint.tag.clone(),
                                xpath: String::new(),
                                control: if hint.password { "password" } else { "element" }.into(),
                                checked: None,
                                selected_value: None,
                                options: Vec::new(),
                                group_label: None,
                                hint,
                                backend: Some(backend),
                            },
                        ))
                    }
                }
            }
        }
    }

    /// Scrolls the node into view and returns `(center, box)` in CSS pixels.
    async fn locate_backend(&self, session: &str, backend: i64) -> Result<((f64, f64), [f64; 4])> {
        let node = dom::BackendNodeId::new(backend);
        self.cdp
            .send(dom::ScrollIntoViewIfNeededParams::builder().backend_node_id(node).build(), Some(session))
            .await
            .context("元素已失效，请重新 snapshot")?;
        let quads =
            self.cdp.send(dom::GetContentQuadsParams::builder().backend_node_id(node).build(), Some(session)).await?;
        let quad: Vec<f64> =
            quads["quads"][0].as_array().context("元素不可见，无法操作")?.iter().filter_map(Value::as_f64).collect();
        if quad.len() != 8 {
            bail!("元素不可见，无法操作");
        }
        let xs = [quad[0], quad[2], quad[4], quad[6]];
        let ys = [quad[1], quad[3], quad[5], quad[7]];
        let (left, right) = (xs.iter().copied().fold(f64::MAX, f64::min), xs.iter().copied().fold(f64::MIN, f64::max));
        let (top, bottom) = (ys.iter().copied().fold(f64::MAX, f64::min), ys.iter().copied().fold(f64::MIN, f64::max));
        Ok((((left + right) / 2.0, (top + bottom) / 2.0), [left, top, right - left, bottom - top]))
    }

    fn emit_guide(&self, payload: Value) {
        let _ = self.events.send(BrowserEvent::Cursor(payload));
    }

    fn glide_duration_ms(&self, (tx, ty): (f64, f64)) -> u64 {
        let mut state = self.state.lock().expect("state");
        let (px, py) = state.last_cursor.unwrap_or((f64::from(VIEWPORT.0) * 0.52, f64::from(VIEWPORT.1) * 0.44));
        state.last_cursor = Some((tx, ty));
        let dist = (tx - px).hypot(ty - py);
        if dist < 8.0 {
            260
        } else {
            (920.0 + dist * 1.15).clamp(960.0, 1800.0).round() as u64
        }
    }

    fn cursor_ex(
        &self,
        action: &str,
        (x, y): (f64, f64),
        [bx, by, bw, bh]: [f64; 4],
        hint: &ElementHint,
        text: Option<&str>,
        selectable: bool,
        duration_ms: Option<u64>,
    ) {
        let s = self.state.lock().expect("state").scale;
        let mut payload = json!({
            "type": "cursor",
            "action": action,
            "phase": "active",
            "x": x * s,
            "y": y * s,
            "box": {"x": bx * s, "y": by * s, "width": bw * s, "height": bh * s},
            "selectable": selectable,
        });
        if let Some(ms) = duration_ms {
            payload["durationMs"] = json!(ms);
        }
        if !hint.label.is_empty() {
            payload["label"] = json!(hint.label);
        }
        if !hint.tag.is_empty() {
            payload["tag"] = json!(hint.tag);
        }
        if let Some(t) = text {
            payload["text"] = json!(t);
        }
        self.emit_guide(payload);
    }

    async fn inspect_element(&self, session: &str, backend: i64) -> ElementHint {
        let node = dom::BackendNodeId::new(backend);
        let Ok(resolved) =
            self.cdp.send(dom::ResolveNodeParams::builder().backend_node_id(node).build(), Some(session)).await
        else {
            return ElementHint::default();
        };
        let Some(object) = resolved["object"]["objectId"].as_str() else {
            return ElementHint::default();
        };
        const INSPECT: &str = r#"function () {
            const tag = (this.tagName || '').toLowerCase();
            const type = (this.type || '').toLowerCase();
            const role = (this.getAttribute && this.getAttribute('role') || '').toLowerCase();
            const raw = (this.getAttribute && (this.getAttribute('aria-label') || this.getAttribute('placeholder') || this.getAttribute('title')))
                || (typeof this.innerText === 'string' ? this.innerText : '')
                || (typeof this.value === 'string' && type !== 'password' ? this.value : '')
                || tag;
            const selectableRoles = ['option','tab','radio','checkbox','menuitem','menuitemcheckbox','menuitemradio','treeitem','gridcell','listbox','combobox','switch'];
            const selectable = tag === 'select' || tag === 'option'
                || (tag === 'input' && (type === 'checkbox' || type === 'radio'))
                || selectableRoles.includes(role);
            return JSON.stringify({
                label: String(raw || '').trim().slice(0, 64),
                tag,
                selectable,
                password: tag === 'input' && type === 'password'
            });
        }"#;
        let Ok(call) = build(
            runtime::CallFunctionOnParams::builder()
                .function_declaration(INSPECT)
                .object_id(runtime::RemoteObjectId::new(object.to_owned()))
                .return_by_value(true)
                .build(),
        ) else {
            return ElementHint::default();
        };
        let Ok(result) = self.cdp.send(call, Some(session)).await else {
            return ElementHint::default();
        };
        let Some(raw) = result["result"]["value"].as_str() else {
            return ElementHint::default();
        };
        let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
            return ElementHint::default();
        };
        ElementHint {
            label: compact_hint(parsed["label"].as_str().unwrap_or_default(), 36),
            tag: parsed["tag"].as_str().unwrap_or_default().to_owned(),
            selectable: parsed["selectable"].as_bool().unwrap_or(false),
            password: parsed["password"].as_bool().unwrap_or(false),
        }
    }

    async fn mouse(
        &self,
        session: &str,
        kind: input::DispatchMouseEventType,
        x: f64,
        y: f64,
        clicks: i64,
    ) -> Result<()> {
        let pressed = !matches!(kind, input::DispatchMouseEventType::MouseMoved);
        let mut params = input::DispatchMouseEventParams::new(kind, x, y);
        if pressed {
            params.button = Some(input::MouseButton::Left);
            params.click_count = Some(clicks);
            params.buttons = Some(1);
        }
        self.cdp.send(params, Some(session)).await.map(drop)
    }

    pub async fn click(&self, target: Target<'_>) -> Result<String> {
        let (session, located) = self.resolve_and_locate(target.clone()).await?;
        let action = if located.hint.selectable { "select" } else { "click" };
        // Stage 1: Play smooth cursor glide animation to the target element first.
        let glide_ms = self.glide_duration_ms(located.center);
        self.cursor_ex("move", located.center, located.bounds, &located.hint, None, false, Some(glide_ms));
        tokio::time::sleep(Duration::from_millis(glide_ms + 80)).await;
        use input::DispatchMouseEventType::*;
        self.mouse(&session, MouseMoved, located.center.0, located.center.1, 0).await?;

        // Stage 2: Play click press + ripple + 3s iridescent edge-glow animation on the target.
        self.cursor_ex(action, located.center, located.bounds, &located.hint, None, located.hint.selectable, Some(180));
        tokio::time::sleep(Duration::from_millis(440)).await;

        // Stage 3: Trigger the real click event on the page.
        let tabs_before = self.state.lock().expect("state").tabs.len();
        self.mouse(&session, MousePressed, located.center.0, located.center.1, 1).await?;
        self.mouse(&session, MouseReleased, located.center.0, located.center.1, 1).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = self.wait_loaded(&session, Instant::now() + Duration::from_secs(10)).await;
        let tabs_after = self.state.lock().expect("state").tabs.len();
        let (recorded_selector, recorded_xpath, prefer_xpath, recorded_index) = recorded_locators(&target, &located);
        if !recorded_selector.is_empty() || recorded_xpath.is_some() {
            let label = (!located.hint.label.is_empty()).then(|| located.hint.label.clone());
            if located.control == "checkbox" {
                let resulting_checked = self
                    .eval(
                        &session,
                        "(() => { const el = window.__twLastTarget; if (!el || !el.isConnected) return null; return el.tagName === 'INPUT' ? Boolean(el.checked) : el.getAttribute('aria-checked') === 'true'; })()",
                    )
                    .await
                    .ok()
                    .and_then(|v| v["value"].as_bool())
                    .unwrap_or_else(|| !located.checked.unwrap_or(false));
                self.record_step(RecordedStep::Check {
                    selector: recorded_selector,
                    xpath: recorded_xpath,
                    prefer_xpath,
                    index: recorded_index,
                    checked: resulting_checked,
                    label,
                    param_key: None,
                });
            } else if (located.control == "radio" || located.control == "choice") && !located.options.is_empty() {
                self.record_step(RecordedStep::Select {
                    selector: recorded_selector,
                    xpath: recorded_xpath,
                    prefer_xpath,
                    index: recorded_index,
                    control: located.control.clone(),
                    value: located.selected_value.clone().or_else(|| label.clone()),
                    values: Vec::new(),
                    options: located.options.clone(),
                    label: located.group_label.clone().or(label),
                    param_key: None,
                });
            } else {
                self.record_step(RecordedStep::Click {
                    selector: recorded_selector,
                    xpath: recorded_xpath,
                    prefer_xpath,
                    index: recorded_index,
                    label,
                });
            }
        }
        let target_label = target.describe();
        let mut text = format!("已点击 {target_label}。");
        if tabs_after > tabs_before {
            text.push_str(" 页面打开了新标签页，可用 tabs 查看并切换。");
        }
        Ok(text)
    }

    pub async fn hover(&self, target: Option<Target<'_>>, point: Option<(f64, f64)>) -> Result<String> {
        if let Some(target) = target {
            let (session, located) = self.resolve_and_locate(target.clone()).await?;
            let glide_ms = self.glide_duration_ms(located.center);
            self.cursor_ex("hover", located.center, located.bounds, &located.hint, None, false, Some(glide_ms));
            tokio::time::sleep(Duration::from_millis(glide_ms + 80)).await;
            self.mouse(&session, input::DispatchMouseEventType::MouseMoved, located.center.0, located.center.1, 0)
                .await?;
            let (recorded_selector, recorded_xpath, prefer_xpath, recorded_index) = recorded_locators(&target, &located);
            self.record_step(RecordedStep::Hover {
                selector: (!recorded_selector.is_empty()).then_some(recorded_selector),
                xpath: recorded_xpath,
                prefer_xpath,
                index: recorded_index,
                x: None,
                y: None,
                label: (!located.hint.label.is_empty()).then(|| located.hint.label.clone()),
            });
            return Ok(format!(
                "已移动光标至 {}（xpath={} | sel={}），位置 [{:.0}, {:.0}]。",
                target.describe(),
                located.xpath,
                located.selector,
                located.center.0,
                located.center.1
            ));
        }
        let (x, y) = point.context("hover 需要提供 xpath、selector、ref 或坐标 x/y")?;
        let tab = self.active()?;
        let glide_ms = self.glide_duration_ms((x, y));
        let s = self.state.lock().expect("state").scale;
        self.emit_guide(json!({
            "type": "cursor",
            "action": "hover",
            "phase": "active",
            "x": x * s,
            "y": y * s,
            "durationMs": glide_ms,
        }));
        tokio::time::sleep(Duration::from_millis(glide_ms + 80)).await;
        self.mouse(&tab.session_id, input::DispatchMouseEventType::MouseMoved, x, y, 0).await?;
        self.record_step(RecordedStep::Hover {
            selector: None,
            xpath: None,
            prefer_xpath: false,
            index: 0,
            x: Some(x),
            y: Some(y),
            label: None,
        });
        Ok(format!("已移动光标至 [{x:.0}, {y:.0}]。"))
    }

    pub async fn fill(&self, target: Target<'_>, value: &str) -> Result<String> {
        let (session, located) = self.resolve_and_locate(target.clone()).await?;
        let display_value = if located.hint.password {
            "•".repeat(value.chars().count().min(12))
        } else {
            compact_hint(value, 64)
        };
        // Stage 1: Move cursor smoothly to the editable / selectable field first.
        let glide_ms = self.glide_duration_ms(located.center);
        self.cursor_ex("move", located.center, located.bounds, &located.hint, None, false, Some(glide_ms));
        tokio::time::sleep(Duration::from_millis(glide_ms + 80)).await;
        self.mouse(&session, input::DispatchMouseEventType::MouseMoved, located.center.0, located.center.1, 0).await?;

        // Stage 2: Focus / show typing or selection guide animation, then input text.
        let initial_action = if located.hint.selectable { "select" } else { "fill" };
        self.cursor_ex(
            initial_action,
            located.center,
            located.bounds,
            &located.hint,
            Some(&display_value),
            located.hint.selectable,
            Some(180),
        );
        tokio::time::sleep(Duration::from_millis(360)).await;

        const PREPARE: &str = r#"function (value) {
            if (this instanceof HTMLSelectElement) {
                if (this.multiple) {
                    const wanted = new Set(String(value || '').split(',').map(s => s.trim()).filter(Boolean));
                    let matched = 0;
                    for (const o of [...this.options]) {
                        const hit = wanted.has(o.value) || wanted.has(o.label) || wanted.has(o.text);
                        o.selected = hit;
                        if (hit) matched += 1;
                    }
                    if (wanted.size > 0 && matched === 0) throw new Error('多选框中没有匹配选项: ' + value);
                } else {
                    const option = [...this.options].find(o => o.value === value || o.label === value || o.text === value);
                    if (!option) throw new Error('下拉框中没有选项: ' + value);
                    this.value = option.value;
                }
                this.dispatchEvent(new Event('input', { bubbles: true }));
                this.dispatchEvent(new Event('change', { bubbles: true }));
                return 'selected';
            }
            const editable = this instanceof HTMLTextAreaElement || this.isContentEditable ||
                (this instanceof HTMLInputElement && !['checkbox','radio','button','submit','reset','file','image','range','color'].includes(this.type));
            if (!editable) throw new Error('该元素不可填写');
            if (this.disabled || this.readOnly) throw new Error('该元素已禁用或只读');
            this.focus();
            if (this.isContentEditable) {
                const range = document.createRange();
                range.selectNodeContents(this);
                const selection = getSelection();
                selection.removeAllRanges();
                selection.addRange(range);
            } else {
                this.select();
            }
            return 'text';
        }"#;

        let prepared_mode = if let Some(backend) = located.backend {
            let node = dom::BackendNodeId::new(backend);
            let resolved =
                self.cdp.send(dom::ResolveNodeParams::builder().backend_node_id(node).build(), Some(&session)).await?;
            let object = resolved["object"]["objectId"].as_str().context("元素已失效，请重新 snapshot")?.to_owned();
            let call = build(
                runtime::CallFunctionOnParams::builder()
                    .function_declaration(PREPARE)
                    .object_id(runtime::RemoteObjectId::new(object))
                    .argument(runtime::CallArgument::builder().value(json!(value)).build())
                    .return_by_value(true)
                    .build(),
            )?;
            let result = self.cdp.send(call, Some(&session)).await?;
            if let Some(details) = result.get("exceptionDetails") {
                let message = details["exception"]["description"].as_str().unwrap_or("无法填写该元素");
                bail!("{}", message.lines().next().unwrap_or(message).trim_start_matches("Error: "));
            }
            result["result"]["value"].as_str().unwrap_or_default().to_owned()
        } else {
            let value_arg = serde_json::to_string(value)?;
            let script = format!("(({PREPARE}).call(window.__twLastTarget, {value_arg}))");
            let result = self.eval(&session, &script).await?;
            result["value"].as_str().unwrap_or_default().to_owned()
        };

        if prepared_mode == "selected" {
            self.cursor_ex("select", located.center, located.bounds, &located.hint, Some(&display_value), true, Some(180));
            tokio::time::sleep(Duration::from_millis(360)).await;
        } else if prepared_mode == "text" {
            if value.is_empty() {
                self.eval(&session, "document.execCommand('delete')").await?;
            } else {
                self.cdp.send(input::InsertTextParams::new(value), Some(&session)).await?;
            }
            let settle_ms = ((value.chars().count() as u64) * 55).clamp(280, 900);
            tokio::time::sleep(Duration::from_millis(settle_ms)).await;
        }
        let (recorded_selector, recorded_xpath, prefer_xpath, recorded_index) = recorded_locators(&target, &located);
        if !recorded_selector.is_empty() || recorded_xpath.is_some() {
            let label = (!located.hint.label.is_empty()).then(|| located.hint.label.clone());
            if prepared_mode == "selected" {
                let is_multi = located.control == "multiselect";
                let values = if is_multi {
                    value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
                } else {
                    Vec::new()
                };
                self.record_step(RecordedStep::Select {
                    selector: recorded_selector,
                    xpath: recorded_xpath,
                    prefer_xpath,
                    index: recorded_index,
                    control: if is_multi { "multiselect".into() } else { "select".into() },
                    value: (!is_multi).then(|| value.to_owned()),
                    values,
                    options: located.options.clone(),
                    label,
                    param_key: None,
                });
            } else {
                self.record_step(RecordedStep::Fill {
                    selector: recorded_selector,
                    xpath: recorded_xpath,
                    prefer_xpath,
                    index: recorded_index,
                    text: value.to_owned(),
                    label,
                    control: Some(if located.hint.password { "password" } else { "text" }.into()),
                    param_key: None,
                });
            }
        }
        Ok(format!("已在 {} 填写 {} 个字符。", target.describe(), value.chars().count()))
    }

    /// Sets a checkbox or switch to the desired boolean state during script replay (idempotent).
    pub async fn set_checked(&self, target: Target<'_>, desired: bool) -> Result<String> {
        let (session, located) = self.resolve_and_locate(target.clone()).await?;
        let glide_ms = self.glide_duration_ms(located.center);
        self.cursor_ex("move", located.center, located.bounds, &located.hint, None, false, Some(glide_ms));
        tokio::time::sleep(Duration::from_millis(glide_ms + 80)).await;
        use input::DispatchMouseEventType::*;
        self.mouse(&session, MouseMoved, located.center.0, located.center.1, 0).await?;

        let state_text = if desired { "已勾选" } else { "未勾选" };
        self.cursor_ex("select", located.center, located.bounds, &located.hint, Some(state_text), true, Some(180));
        tokio::time::sleep(Duration::from_millis(400)).await;

        if located.checked != Some(desired) {
            self.mouse(&session, MousePressed, located.center.0, located.center.1, 1).await?;
            self.mouse(&session, MouseReleased, located.center.0, located.center.1, 1).await?;
            tokio::time::sleep(Duration::from_millis(240)).await;
        }
        Ok(format!("已将 {} 设置为 {state_text}。", target.describe()))
    }

    /// Applies a single-select, multi-select, radio, or custom choice step during script replay.
    pub async fn set_select(
        &self,
        target: Target<'_>,
        control: &str,
        value: Option<&str>,
        values: &[String],
    ) -> Result<String> {
        if control == "multiselect" {
            let (session, located) = self.resolve_and_locate(target.clone()).await?;
            let glide_ms = self.glide_duration_ms(located.center);
            self.cursor_ex("move", located.center, located.bounds, &located.hint, None, false, Some(glide_ms));
            tokio::time::sleep(Duration::from_millis(glide_ms + 80)).await;
            let preview = if values.is_empty() { "(空)".to_owned() } else { values.join(", ") };
            self.cursor_ex("select", located.center, located.bounds, &located.hint, Some(&preview), true, Some(180));
            tokio::time::sleep(Duration::from_millis(360)).await;
            let vals_arg = serde_json::to_string(values)?;
            let script = format!(
                r#"(() => {{
                    const el = window.__twLastTarget;
                    if (!(el instanceof HTMLSelectElement)) throw new Error('目标不是下拉多选框');
                    const wanted = new Set({vals_arg});
                    for (const opt of Array.from(el.options)) {{
                        opt.selected = wanted.has(opt.value) || wanted.has(opt.label) || wanted.has(opt.text);
                    }}
                    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                    return 'ok';
                }})()"#
            );
            self.eval(&session, &script).await?;
            return Ok(format!("已在 {} 多选: {preview}。", target.describe()));
        }
        if control == "select" {
            let val = value.unwrap_or_default();
            return self.fill(target, val).await;
        }
        // Radio or custom ARIA choice: selector has already been resolved to the chosen option.
        self.click(target).await
    }

    pub async fn press(&self, spec: &str) -> Result<String> {
        let key = keys::parse(spec)?;
        let tab = self.active()?;
        self.emit_guide(json!({
            "type": "guide",
            "action": "press",
            "phase": "active",
            "text": spec,
            "clearBox": true,
        }));
        let down = if key.text.is_some() {
            input::DispatchKeyEventType::KeyDown
        } else {
            input::DispatchKeyEventType::RawKeyDown
        };
        for kind in [down, input::DispatchKeyEventType::KeyUp] {
            let is_down = !matches!(kind, input::DispatchKeyEventType::KeyUp);
            let mut params = input::DispatchKeyEventParams::new(kind);
            params.key = Some(key.key.clone());
            params.code = Some(key.code.clone()).filter(|c| !c.is_empty());
            params.windows_virtual_key_code = Some(key.key_code).filter(|c| *c != 0);
            params.modifiers = Some(key.modifiers);
            if is_down {
                params.text = key.text.clone();
                params.unmodified_text = key.text.clone();
            }
            self.cdp.send(params, Some(&tab.session_id)).await?;
        }
        self.record_step(RecordedStep::Press { key: spec.to_owned() });
        Ok(format!("已按下 {spec}。"))
    }

    pub async fn scroll(&self, dx: f64, dy: f64, target: Option<Target<'_>>) -> Result<String> {
        let mut recorded_loc: Option<(String, Option<String>, bool, usize)> = None;
        let (session, x, y) = if let Some(target) = target {
            let (session, located) = self.resolve_and_locate(target.clone()).await?;
            let (sel, xp, pref, idx) = recorded_locators(&target, &located);
            if !sel.is_empty() || xp.is_some() {
                recorded_loc = Some((sel, xp, pref, idx));
            }
            let glide_ms = self.glide_duration_ms(located.center);
            self.cursor_ex("hover", located.center, located.bounds, &located.hint, None, false, Some(glide_ms));
            tokio::time::sleep(Duration::from_millis(glide_ms + 80)).await;
            if dx == 0.0 && dy == 0.0 {
                let position = self.eval(&session, "JSON.stringify([scrollX, scrollY])").await?;
                self.record_step(RecordedStep::Scroll {
                    selector: recorded_loc.as_ref().and_then(|(s, _, _, _)| (!s.is_empty()).then(|| s.clone())),
                    xpath: recorded_loc.as_ref().and_then(|(_, xp, _, _)| xp.clone()),
                    prefer_xpath: recorded_loc.as_ref().is_some_and(|(_, _, p, _)| *p),
                    index: recorded_loc.as_ref().map(|(_, _, _, i)| *i).unwrap_or(0),
                    x: 0.0,
                    y: 0.0,
                });
                return Ok(format!(
                    "已将元素滚动至视野内，当前位置 [x, y] = {}。",
                    position["value"].as_str().unwrap_or("?")
                ));
            }
            (session, located.center.0, located.center.1)
        } else {
            let tab = self.active()?;
            (tab.session_id, f64::from(VIEWPORT.0) / 2.0, f64::from(VIEWPORT.1) / 2.0)
        };
        self.emit_guide(json!({
            "type": "guide",
            "action": "scroll",
            "phase": "active",
            "dx": dx,
            "dy": dy,
            "clearBox": true,
        }));
        let mut params = input::DispatchMouseEventParams::new(input::DispatchMouseEventType::MouseWheel, x, y);
        params.delta_x = Some(dx);
        params.delta_y = Some(dy);
        self.cdp.send(params, Some(&session)).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let position = self.eval(&session, "JSON.stringify([scrollX, scrollY])").await?;
        self.record_step(RecordedStep::Scroll {
            selector: recorded_loc.as_ref().and_then(|(s, _, _, _)| (!s.is_empty()).then(|| s.clone())),
            xpath: recorded_loc.as_ref().and_then(|(_, xp, _, _)| xp.clone()),
            prefer_xpath: recorded_loc.as_ref().is_some_and(|(_, _, p, _)| *p),
            index: recorded_loc.as_ref().map(|(_, _, _, i)| *i).unwrap_or(0),
            x: dx,
            y: dy,
        });
        Ok(format!("已滚动，当前位置 [x, y] = {}。", position["value"].as_str().unwrap_or("?")))
    }

    pub async fn screenshot(&self) -> Result<String> {
        let tab = self.active()?;
        self.emit_guide(json!({
            "type": "guide",
            "action": "screenshot",
            "phase": "active",
        }));
        let params =
            page::CaptureScreenshotParams::builder().format(page::CaptureScreenshotFormat::Jpeg).quality(80).build();
        let result = self.cdp.send(params, Some(&tab.session_id)).await?;
        let jpeg = STANDARD.decode(result["data"].as_str().context("截图失败")?)?;
        let (width, height) = media::jpeg_size(&jpeg).unwrap_or((0, 0));
        std::fs::create_dir_all(&self.screenshots)?;
        let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
        let path = self.screenshots.join(format!("shot-{millis}.jpg"));
        std::fs::write(&path, &jpeg)?;
        prune(&self.screenshots, KEEP_SCREENSHOTS);
        Ok(format!(
            "截图已保存: {}\n尺寸 {width}x{height}，{} KB（JPEG）。需要页面结构时请使用 snapshot。",
            path.display(),
            jpeg.len() / 1024
        ))
    }

    pub async fn evaluate(&self, expression: &str) -> Result<String> {
        let tab = self.active()?;
        self.emit_guide(json!({
            "type": "guide",
            "action": "evaluate",
            "phase": "active",
        }));
        let value = self.eval(&tab.session_id, expression).await?;
        let text = match (value["type"].as_str(), value.get("value")) {
            (Some("undefined"), _) => "undefined".to_owned(),
            (_, Some(Value::String(s))) => s.clone(),
            (_, Some(v)) => serde_json::to_string_pretty(v)?,
            _ => value["description"].as_str().unwrap_or("undefined").to_owned(),
        };
        Ok(truncate(text, MAX_RESULT))
    }

    pub async fn wait_for(
        &self,
        text: Option<&str>,
        target: Option<Target<'_>>,
        timeout: Duration,
    ) -> Result<String> {
        let text = text.map(str::trim).filter(|s| !s.is_empty());
        if text.is_none() && target.is_none() {
            bail!("wait_for 需要提供 xpath、selector 或 text 之一");
        }
        let tab = self.active()?;
        let label_preview = target
            .as_ref()
            .map(Target::describe)
            .or_else(|| text.map(str::to_owned))
            .unwrap_or_default();
        self.emit_guide(json!({
            "type": "guide",
            "action": "wait_for",
            "phase": "active",
            "text": compact_hint(&label_preview, 40),
        }));
        let deadline = Instant::now() + timeout;
        let timeout_ms = timeout.as_millis().min(u128::from(u64::MAX)) as u64;

        if let Some(target) = target {
            let (sel_opt, xp_opt, prefer_xpath, idx) = match &target {
                Target::Locator { selector, xpath, index, prefer_xpath } => {
                    (*selector, *xpath, *prefer_xpath, *index)
                }
                Target::Ref(reference) => {
                    let (_, ref_target) = self.resolve_ref_target(reference)?;
                    match ref_target {
                        RefTarget::Dom { selector, xpath } => {
                            let s_leaked = (!selector.is_empty()).then_some(selector);
                            let x_leaked = (!xpath.is_empty()).then_some(xpath);
                            let wait_sel = s_leaked.clone();
                            let wait_xp = x_leaked.clone();
                            let sel_arg = serde_json::to_string(&wait_sel)?;
                            let xp_arg = serde_json::to_string(&wait_xp)?;
                            let txt_arg = serde_json::to_string(&text)?;
                            let helpers = LOCATOR_HELPERS_JS;
                            let check_script = format!(
                                r###"((__tw) => {{
                                    const sel = {sel_arg};
                                    const xp = {xp_arg};
                                    const needText = {txt_arg};
                                    let el = null;
                                    if (xp) {{
                                        const list = __tw.evalXPath(xp);
                                        if (list.length > 0) el = list[0];
                                    }}
                                    if (!el && sel) {{
                                        const list = __tw.queryLocator(sel, {{ visibleOnly: false }});
                                        if (list.length > 0) el = list[0];
                                    }}
                                    if (!el || !__tw.isVisible(el)) return null;
                                    if (needText) {{
                                        const hay = __tw.clean(el.innerText || el.textContent || el.value || __tw.nameOf(el));
                                        if (!hay.includes(needText)) return null;
                                    }}
                                    return JSON.stringify({{ xpath: __tw.xpathOf(el), selector: __tw.cssSelector(el) }});
                                }})((() => {{ {helpers} }})())"###
                            );
                            loop {
                                if let Ok(v) = self.eval(&tab.session_id, &check_script).await
                                    && let Some(raw) = v["value"].as_str()
                                    && let Ok(parsed) = serde_json::from_str::<Value>(raw)
                                {
                                    let resolved_xp = parsed["xpath"].as_str().unwrap_or_default().to_owned();
                                    let resolved_sel = parsed["selector"].as_str().unwrap_or_default().to_owned();
                                    self.record_step(RecordedStep::WaitFor {
                                        text: text.map(str::to_owned),
                                        selector: (!resolved_sel.is_empty()).then_some(resolved_sel.clone()),
                                        xpath: (!resolved_xp.is_empty()).then_some(resolved_xp.clone()),
                                        index: 0,
                                        timeout_ms,
                                    });
                                    return Ok(format!(
                                        "目标元素已就绪（xpath=\"{resolved_xp}\" sel=\"{resolved_sel}\"）。"
                                    ));
                                }
                                if Instant::now() >= deadline {
                                    bail!("等待 {} ms 后元素 {label_preview:?} 仍未就绪", timeout.as_millis());
                                }
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                        }
                        RefTarget::BackendNode(_) => bail!("wait_for 请直接传 xpath、selector 或 text"),
                    }
                }
            };
            let sel_arg = serde_json::to_string(&sel_opt)?;
            let xp_arg = serde_json::to_string(&xp_opt)?;
            let txt_arg = serde_json::to_string(&text)?;
            let helpers = LOCATOR_HELPERS_JS;
            let check_script = format!(
                r###"((__tw) => {{
                    const sel = {sel_arg};
                    const xp = {xp_arg};
                    const preferXpath = {prefer_xpath};
                    const idx = {idx};
                    const needText = {txt_arg};
                    const attempts = [];
                    if (preferXpath) {{
                        if (xp) attempts.push({{ expr: xp, isXpath: true, idx }});
                        if (sel) attempts.push({{ expr: sel, isXpath: false, idx }});
                    }} else {{
                        if (sel) attempts.push({{ expr: sel, isXpath: false, idx }});
                        if (xp) attempts.push({{ expr: xp, isXpath: true, idx: 0 }});
                    }}
                    let el = null;
                    for (const a of attempts) {{
                        let list = [];
                        try {{
                            list = a.isXpath ? __tw.evalXPath(a.expr) : __tw.queryLocator(a.expr, {{ visibleOnly: false }});
                        }} catch {{
                            continue;
                        }}
                        const hit = a.idx < list.length ? list[a.idx] : (a.idx > 0 && list.length === 1 ? list[0] : null);
                        if (hit && __tw.isVisible(hit)) {{
                            el = hit;
                            break;
                        }}
                    }}
                    if (!el) return null;
                    if (needText) {{
                        const hay = __tw.clean(el.innerText || el.textContent || el.value || __tw.nameOf(el));
                        if (!hay.includes(needText)) return null;
                    }}
                    return JSON.stringify({{ xpath: __tw.xpathOf(el), selector: __tw.cssSelector(el) }});
                }})((() => {{ {helpers} }})())"###
            );
            loop {
                if let Ok(v) = self.eval(&tab.session_id, &check_script).await
                    && let Some(raw) = v["value"].as_str()
                    && let Ok(parsed) = serde_json::from_str::<Value>(raw)
                {
                    let resolved_xp = parsed["xpath"].as_str().unwrap_or_default().to_owned();
                    let resolved_sel = parsed["selector"].as_str().unwrap_or_default().to_owned();
                    let rec_xp = xp_opt
                        .map(str::to_owned)
                        .or_else(|| sel_opt.and_then(extract_xpath_expr).map(str::to_owned))
                        .or_else(|| (!resolved_xp.is_empty()).then_some(resolved_xp.clone()));
                    let rec_sel = sel_opt
                        .filter(|s| extract_xpath_expr(s).is_none())
                        .map(str::to_owned)
                        .or_else(|| (!resolved_sel.is_empty()).then_some(resolved_sel.clone()));
                    self.record_step(RecordedStep::WaitFor {
                        text: text.map(str::to_owned),
                        selector: rec_sel,
                        xpath: rec_xp,
                        index: idx,
                        timeout_ms,
                    });
                    return Ok(match text {
                        Some(t) => format!(
                            "元素 {label_preview} 已出现且包含文本 {t:?}（xpath=\"{resolved_xp}\" sel=\"{resolved_sel}\"）。"
                        ),
                        None => format!(
                            "元素 {label_preview} 已出现（xpath=\"{resolved_xp}\" sel=\"{resolved_sel}\"）。"
                        ),
                    });
                }
                if Instant::now() >= deadline {
                    bail!(
                        "等待 {} ms 后条件 {} 仍未满足",
                        timeout.as_millis(),
                        match text {
                            Some(t) => format!("{label_preview} 包含 {t:?}"),
                            None => label_preview,
                        }
                    );
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }

        let needle = text.expect("checked non-empty");
        let expression =
            format!("!!(document.body && document.body.innerText.includes({}))", serde_json::to_string(needle)?);
        loop {
            if self.eval(&tab.session_id, &expression).await.is_ok_and(|v| v["value"] == true) {
                self.record_step(RecordedStep::WaitFor {
                    text: Some(needle.to_owned()),
                    selector: None,
                    xpath: None,
                    index: 0,
                    timeout_ms,
                });
                return Ok(format!("页面已出现文本 {needle:?}。"));
            }
            if Instant::now() >= deadline {
                bail!("等待 {} ms 后页面仍未出现文本 {needle:?}", timeout.as_millis());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn new_tab(&self, url: &str) -> Result<usize> {
        let created = self.cdp.send(target::CreateTargetParams::new(url), None).await?;
        let id = created["targetId"].as_str().context("Chrome did not create a tab")?;
        let info = json!({"targetId": id, "type": "page", "url": url, "title": ""});
        self.attach(&info).await?;
        let state = self.state.lock().expect("state");
        state.tabs.iter().position(|t| t.target_id == id).context("the new tab closed")
    }

    async fn activate(&self, index: usize) -> Result<()> {
        let (tab, restream) = {
            let mut state = self.state.lock().expect("state");
            let tab = state.tabs.get(index).cloned().with_context(|| format!("没有序号为 {index} 的标签页"))?;
            state.active = index;
            state.refs = None;
            (tab, state.want_stream)
        };
        let _ = self.cdp.send(target::ActivateTargetParams::new(tab.target_id.clone()), None).await;
        let _ = self.events.send(BrowserEvent::Location(tab.url.clone()));
        self.emit_guide(json!({ "type": "guide", "clearBox": true }));
        if restream {
            self.set_streaming(true).await;
        }
        Ok(())
    }

    pub async fn tabs(&self, action: &str, index: Option<usize>, url: Option<&str>) -> Result<String> {
        match action {
            "list" => {}
            "new" => {
                let url = url.map(validate_url).transpose()?.unwrap_or("about:blank");
                let index = self.new_tab(url).await?;
                self.activate(index).await?;
                if url != "about:blank" {
                    let tab = self.active()?;
                    let _ = self.wait_loaded(&tab.session_id, Instant::now() + NAVIGATION_TIMEOUT).await;
                }
            }
            "switch" => self.activate(index.context("switch 需要 index")?).await?,
            "close" => {
                let (target, count) = {
                    let state = self.state.lock().expect("state");
                    let index = index.unwrap_or(state.active);
                    let tab = state.tabs.get(index).with_context(|| format!("没有序号为 {index} 的标签页"))?;
                    (tab.target_id.clone(), state.tabs.len())
                };
                if count == 1 {
                    let index = self.new_tab("about:blank").await?;
                    self.activate(index).await?;
                }
                self.cdp.send(target::CloseTargetParams::new(target.clone()), None).await?;
                // Don't wait for targetDestroyed before listing.
                let mut state = self.state.lock().expect("state");
                if let Some(index) = state.tabs.iter().position(|t| t.target_id == target) {
                    state.tabs.remove(index);
                    state.known.remove(&target);
                    if index < state.active || state.active >= state.tabs.len() {
                        state.active = state.active.saturating_sub(1);
                    }
                }
            }
            other => bail!("未知的 tabs action: {other}"),
        }
        if action != "list" {
            self.record_step(RecordedStep::Tabs {
                tab_action: action.to_owned(),
                index,
                url: url.map(str::to_owned),
            });
        }
        let state = self.state.lock().expect("state");
        let mut text = format!("共 {} 个标签页（* 为当前）:\n", state.tabs.len());
        for (i, tab) in state.tabs.iter().enumerate() {
            let marker = if i == state.active { "*" } else { " " };
            let title = if tab.title.is_empty() { "(无标题)" } else { &tab.title };
            text.push_str(&format!("{marker}[{i}] {title} — {}\n", tab.url));
        }
        Ok(text)
    }

    // ── panel input & manual recording ────────────────────────────────────

    async fn inspect_at_point(&self, session: &str, x: f64, y: f64) -> Option<LocatedTarget> {
        let helpers = LOCATOR_HELPERS_JS;
        let script = format!(
            r###"((__tw) => {{
                let hit = document.elementFromPoint({x}, {y});
                if (!hit || hit.nodeType !== 1) return null;
                const interactive = hit.closest && hit.closest(
                    'button, a[href], input, textarea, select, summary, label, ' +
                    '[role="button"], [role="link"], [role="tab"], [role="option"], ' +
                    '[role="menuitem"], [role="checkbox"], [role="radio"], [role="switch"], ' +
                    '[role="combobox"], [role="menuitemcheckbox"], [role="menuitemradio"]'
                );
                let el = interactive || hit;
                if (el.tagName && el.tagName.toLowerCase() === 'label' && el.control) {{
                    el = el.control;
                }}
                window.__twLastManualTarget = el;
                return JSON.stringify(__tw.inspectElement(el, null, null));
            }})((() => {{ {helpers} }})())"###
        );
        let value = self.eval(session, &script).await.ok()?;
        let raw = value["value"].as_str()?;
        Self::parse_located_target(raw).ok()
    }

    async fn inspect_active_editable(&self, session: &str) -> Option<(LocatedTarget, String, Vec<String>)> {
        let helpers = LOCATOR_HELPERS_JS;
        let script = format!(
            r###"((__tw) => {{
                const el = document.activeElement;
                if (!el || el.nodeType !== 1 || el === document.body || el === document.documentElement) return null;
                const tag = el.tagName.toLowerCase();
                const type = (el.type || '').toLowerCase();
                if (tag === 'select') {{
                    const info = __tw.inspectElement(el, null, null);
                    const vals = Array.from(el.selectedOptions || []).map((o) => String(o.value ?? ''));
                    return JSON.stringify({{ info, value: String(el.value ?? ''), values: vals }});
                }}
                const editable = tag === 'textarea' || el.isContentEditable ||
                    (tag === 'input' && !['checkbox','radio','button','submit','reset','file','image','range','color'].includes(type));
                if (!editable) return null;
                const info = __tw.inspectElement(el, null, null);
                const val = el.isContentEditable ? String(el.innerText ?? el.textContent ?? '') : String(el.value ?? '');
                return JSON.stringify({{ info, value: val, values: [] }});
            }})((() => {{ {helpers} }})())"###
        );
        let value = self.eval(session, &script).await.ok()?;
        let raw = value["value"].as_str()?;
        let parsed: Value = serde_json::from_str(raw).ok()?;
        let info_str = serde_json::to_string(&parsed["info"]).ok()?;
        let located = Self::parse_located_target(&info_str).ok()?;
        let text = parsed["value"].as_str().unwrap_or_default().to_owned();
        let values: Vec<String> = parsed["values"]
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        Some((located, text, values))
    }

    /// Replays a panel input event (frame pixel coordinates) on the active tab.
    /// When `recording` is true, inspects the DOM element under the pointer / active focus
    /// and returns a precision locator [`ManualRecordEvent`] carrying BOTH XPath and CSS selector.
    pub async fn user_input(&self, event: &Value, recording: bool) -> Result<Option<ManualRecordEvent>> {
        let tab = self.active()?;
        let scale = self.state.lock().expect("state").scale.max(0.01);
        let kind = event["type"].as_str().unwrap_or_default();
        let number = |key: &str| event[key].as_f64().unwrap_or(0.0);
        match kind {
            "mousePressed" | "mouseReleased" | "mouseMoved" | "mouseWheel" => {
                let css_x = number("x") / scale;
                let css_y = number("y") / scale;
                let mut params = json!({
                    "type": kind,
                    "x": css_x,
                    "y": css_y,
                    "modifiers": event["modifiers"].as_i64().unwrap_or(0),
                });
                let button = event["button"].as_str().unwrap_or("none");
                if kind == "mouseWheel" {
                    let dx = number("deltaX") / scale;
                    let dy = number("deltaY") / scale;
                    params["deltaX"] = json!(dx);
                    params["deltaY"] = json!(dy);
                    self.cdp
                        .call("Input.dispatchMouseEvent", params, Some(&tab.session_id), crate::cdp::DEFAULT_TIMEOUT)
                        .await?;
                    if recording && (dx.abs() > 0.5 || dy.abs() > 0.5) {
                        return Ok(Some(ManualRecordEvent::Scroll { dx, dy }));
                    }
                    return Ok(None);
                }
                if !["none", "left", "middle", "right", "back", "forward"].contains(&button) {
                    bail!("invalid mouse button");
                }
                if recording && kind == "mousePressed" && button == "left" {
                    let inspected = self.inspect_at_point(&tab.session_id, css_x, css_y).await;
                    self.state.lock().expect("state").pending_user_click = inspected;
                }
                params["button"] = json!(button);
                params["buttons"] = json!(event["buttons"].as_i64().unwrap_or(0));
                params["clickCount"] = json!(event["clickCount"].as_i64().unwrap_or(0).clamp(0, 3));
                self.cdp
                    .call("Input.dispatchMouseEvent", params, Some(&tab.session_id), crate::cdp::DEFAULT_TIMEOUT)
                    .await?;
                if recording && kind == "mouseReleased" && button == "left" {
                    let pending = self.state.lock().expect("state").pending_user_click.take();
                    if let Some(located) = pending
                        && (!located.selector.is_empty() || !located.xpath.is_empty())
                    {
                        let xpath = (!located.xpath.is_empty()).then(|| located.xpath.clone());
                        let prefer_xpath = xpath.is_some();
                        let label = (!located.hint.label.is_empty()).then(|| located.hint.label.clone());
                        if located.control == "checkbox" {
                            tokio::time::sleep(Duration::from_millis(35)).await;
                            let resulting_checked = self
                                .eval(
                                    &tab.session_id,
                                    "(() => { const el = window.__twLastManualTarget; if (!el || !el.isConnected) return null; return el.tagName === 'INPUT' ? Boolean(el.checked) : el.getAttribute('aria-checked') === 'true'; })()",
                                )
                                .await
                                .ok()
                                .and_then(|v| v["value"].as_bool())
                                .unwrap_or_else(|| !located.checked.unwrap_or(false));
                            return Ok(Some(ManualRecordEvent::Step(RecordedStep::Check {
                                selector: located.selector,
                                xpath,
                                prefer_xpath,
                                index: 0,
                                checked: resulting_checked,
                                label,
                                param_key: None,
                            })));
                        }
                        if (located.control == "radio" || located.control == "choice") && !located.options.is_empty() {
                            return Ok(Some(ManualRecordEvent::Step(RecordedStep::Select {
                                selector: located.selector,
                                xpath,
                                prefer_xpath,
                                index: 0,
                                control: located.control,
                                value: located.selected_value.or_else(|| label.clone()),
                                values: Vec::new(),
                                options: located.options,
                                label: located.group_label.or(label),
                                param_key: None,
                            })));
                        }
                        return Ok(Some(ManualRecordEvent::Step(RecordedStep::Click {
                            selector: located.selector,
                            xpath,
                            prefer_xpath,
                            index: 0,
                            label,
                        })));
                    }
                }
                Ok(None)
            }
            "keyDown" | "keyUp" => {
                let raw_key = event["key"].as_str().unwrap_or_default();
                let text = event["text"].as_str().filter(|t| t.chars().count() <= 4);
                let cdp_kind = match (kind, text) {
                    ("keyUp", _) => "keyUp",
                    (_, Some(_)) => "keyDown",
                    _ => "rawKeyDown",
                };
                let mut params = json!({
                    "type": cdp_kind,
                    "key": raw_key,
                    "code": event["code"].as_str().unwrap_or_default(),
                    "windowsVirtualKeyCode": event["windowsVirtualKeyCode"].as_i64().unwrap_or(0),
                    "modifiers": event["modifiers"].as_i64().unwrap_or(0),
                    "autoRepeat": event["autoRepeat"].as_bool().unwrap_or(false),
                });
                if let Some(text) = text.filter(|_| cdp_kind == "keyDown") {
                    params["text"] = json!(text);
                    params["unmodifiedText"] = json!(text);
                }
                self.cdp
                    .call("Input.dispatchKeyEvent", params, Some(&tab.session_id), crate::cdp::DEFAULT_TIMEOUT)
                    .await?;
                if recording && kind == "keyUp" {
                    if matches!(raw_key, "Enter" | "Tab" | "Escape") {
                        return Ok(Some(ManualRecordEvent::Step(RecordedStep::Press {
                            key: raw_key.to_owned(),
                        })));
                    }
                    if !matches!(
                        raw_key,
                        "Shift" | "Control" | "Alt" | "Meta" | "CapsLock" | "Dead" | ""
                    ) && let Some((located, cur_text, cur_values)) =
                        self.inspect_active_editable(&tab.session_id).await
                    {
                        let xpath = (!located.xpath.is_empty()).then(|| located.xpath.clone());
                        let prefer_xpath = xpath.is_some();
                        let label = (!located.hint.label.is_empty()).then(|| located.hint.label.clone());
                        if located.control == "select" || located.control == "multiselect" {
                            let is_multi = located.control == "multiselect";
                            return Ok(Some(ManualRecordEvent::Step(RecordedStep::Select {
                                selector: located.selector,
                                xpath,
                                prefer_xpath,
                                index: 0,
                                control: located.control,
                                value: (!is_multi).then_some(cur_text),
                                values: if is_multi { cur_values } else { Vec::new() },
                                options: located.options,
                                label,
                                param_key: None,
                            })));
                        }
                        if !located.selector.is_empty() || xpath.is_some() {
                            return Ok(Some(ManualRecordEvent::Fill(RecordedStep::Fill {
                                selector: located.selector,
                                xpath,
                                prefer_xpath,
                                index: 0,
                                text: cur_text,
                                label,
                                control: Some(if located.hint.password { "password" } else { "text" }.into()),
                                param_key: None,
                            })));
                        }
                    }
                }
                Ok(None)
            }
            other => bail!("unsupported input event {other:?}"),
        }
    }
}

fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut shots: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "jpg")).collect();
    shots.sort();
    let excess = shots.len().saturating_sub(keep);
    for path in &shots[..excess] {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_navigation_urls() {
        assert_eq!(validate_url(" https://example.com/a ").unwrap(), "https://example.com/a");
        assert!(validate_url("http://localhost:3000").is_ok());
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "https://", "https:///x", "example.com", "https://a b"]
        {
            assert!(validate_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn truncates_on_char_boundaries() {
        let text = truncate("你好世界".into(), 7);
        assert!(text.starts_with("你好"));
        assert!(text.ends_with("（结果已截断）"));
        assert_eq!(truncate("ok".into(), 7), "ok");
    }

    #[test]
    fn extracts_xpath_and_builds_dual_recorded_locators() {
        assert_eq!(extract_xpath_expr("//button[text()='OK']"), Some("//button[text()='OK']"));
        assert_eq!(extract_xpath_expr("xpath=//input[@id='q']"), Some("//input[@id='q']"));
        assert_eq!(extract_xpath_expr("XPATH= //a"), Some("//a"));
        assert_eq!(extract_xpath_expr("(/html/body/div)[1]"), Some("(/html/body/div)[1]"));
        assert_eq!(extract_xpath_expr("./span"), Some("./span"));
        assert_eq!(extract_xpath_expr("#q"), None);
        assert_eq!(extract_xpath_expr("text=登录"), None);

        let located = LocatedTarget {
            center: (10.0, 20.0),
            bounds: [0.0, 0.0, 20.0, 40.0],
            hint: ElementHint::default(),
            selector: "#submit".into(),
            xpath: "//*[@id=\"submit\"]".into(),
            control: "element".into(),
            checked: None,
            selected_value: None,
            options: Vec::new(),
            group_label: None,
            backend: None,
        };
        // Passing XPath in `selector` splits into xpath primary + CSS fallback.
        let (sel, xp, pref, idx) = recorded_locators(&Target::selector("//button[normalize-space()='Go']", 1), &located);
        assert_eq!(sel, "#submit");
        assert_eq!(xp.as_deref(), Some("//button[normalize-space()='Go']"));
        assert!(pref);
        assert_eq!(idx, 1);

        // Passing CSS in `selector` keeps CSS primary + generated XPath fallback.
        let (sel, xp, pref, idx) = recorded_locators(&Target::selector("button.primary", 0), &located);
        assert_eq!(sel, "button.primary");
        assert_eq!(xp.as_deref(), Some("//*[@id=\"submit\"]"));
        assert!(!pref);
        assert_eq!(idx, 0);

        // Passing explicit `xpath` sets prefer_xpath=true + generated CSS fallback.
        let (sel, xp, pref, idx) = recorded_locators(&Target::xpath("//button[@type='submit']", 0), &located);
        assert_eq!(sel, "#submit");
        assert_eq!(xp.as_deref(), Some("//button[@type='submit']"));
        assert!(pref);
        assert_eq!(idx, 0);
    }

    #[test]
    fn prunes_old_screenshots() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("shot-{i}.jpg")), b"x").unwrap();
        }
        prune(dir.path(), 2);
        let mut left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        left.sort();
        assert_eq!(left, ["shot-3.jpg", "shot-4.jpg"]);
    }
}
