//! Renders rendered DOM snapshots (with XPath + CSS selectors + `[ref=eN]`) and fallback AX trees.
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write;

pub const MAX_CHARS: usize = 200_000;
const MAX_TEXT: usize = 160;
const MAX_ATTR: usize = 180;

pub struct Snapshot {
    pub text: String,
    /// `eN` → backend DOM node id (for legacy AX mode).
    pub refs: HashMap<String, i64>,
}

pub struct DomSnapshot {
    pub text: String,
    /// `eN` → unique CSS selector in the rendered DOM.
    pub selectors: HashMap<String, String>,
    /// `eN` → unique XPath expression in the rendered DOM.
    pub xpaths: HashMap<String, String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomSnapshotData {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub viewport: [i64; 2],
    #[serde(default)]
    pub scroll: [i64; 2],
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub items: Vec<DomItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomItem {
    #[serde(default)]
    pub r#ref: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub selector: String,
    #[serde(default)]
    pub xpath: String,
    #[serde(default)]
    pub level: Option<u8>,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub href: String,
    #[serde(default)]
    pub src: String,
    #[serde(default)]
    pub size: String,
    #[serde(default)]
    pub in_viewport: bool,
    #[serde(default)]
    pub flags: Vec<String>,
}

fn compact(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max_chars {
        format!("{}…", collapsed.chars().take(max_chars).collect::<String>())
    } else {
        collapsed
    }
}

pub fn render_dom(data: &DomSnapshotData) -> DomSnapshot {
    let mut text = format!(
        "页面: {}\n地址: {}\n视口: {}x{} · 滚动: [{}, {}] · 渲染 DOM 节点: {}/{}\n提示: 优先直接传 xpath 或 selector（支持 XPath //…、CSS、text=…、role=…）给 click / fill / hover / wait_for，或用 locate 精准查询，无需重复 snapshot 或 screenshot。\n",
        data.title,
        data.url,
        data.viewport[0],
        data.viewport[1],
        data.scroll[0],
        data.scroll[1],
        data.items.len(),
        data.total.max(data.items.len()),
    );
    let mut selectors = HashMap::with_capacity(data.items.len());
    let mut xpaths = HashMap::with_capacity(data.items.len());
    let mut truncated = data.truncated;
    for item in &data.items {
        if text.len() > MAX_CHARS {
            truncated = true;
            break;
        }
        let role = if item.role.is_empty() { item.tag.as_str() } else { item.role.as_str() };
        let _ = write!(text, "- {role}");
        let name = compact(&item.name, MAX_TEXT);
        if !name.is_empty() {
            let _ = write!(text, " \"{}\"", name.replace('"', "\\\""));
        }
        if !item.r#ref.is_empty() {
            let _ = write!(text, " [ref={}]", item.r#ref);
            if !item.selector.is_empty() {
                selectors.insert(item.r#ref.clone(), item.selector.clone());
            }
            if !item.xpath.is_empty() {
                xpaths.insert(item.r#ref.clone(), item.xpath.clone());
            }
        }
        if !item.xpath.is_empty() {
            let _ = write!(text, " xpath=\"{}\"", item.xpath.replace('"', "\\\""));
        }
        if !item.selector.is_empty() {
            let _ = write!(text, " sel=\"{}\"", item.selector.replace('"', "\\\""));
        }
        if let Some(level) = item.level {
            let _ = write!(text, " [level={level}]");
        }
        if item.in_viewport {
            text.push_str(" [viewport]");
        }
        for flag in &item.flags {
            let _ = write!(text, " [{flag}]");
        }
        let value = compact(&item.value, MAX_TEXT);
        if !value.is_empty() && value != name {
            let _ = write!(text, " value=\"{}\"", value.replace('"', "\\\""));
        }
        let href = compact(&item.href, MAX_ATTR);
        if !href.is_empty() {
            let _ = write!(text, " href=\"{}\"", href.replace('"', "\\\""));
        }
        let src = compact(&item.src, MAX_ATTR);
        if !src.is_empty() {
            let _ = write!(text, " src=\"{}\"", src.replace('"', "\\\""));
        }
        if !item.size.is_empty() {
            let _ = write!(text, " size={}", item.size);
        }
        text.push('\n');
    }
    if truncated {
        text.push_str("…（节点已截断；可传 xpath / selector 缩小范围，或使用 locate 精准查询）\n");
    }
    DomSnapshot { text, selectors, xpaths }
}

/// Roles that only group content; unnamed ones are flattened into their parent.
const STRUCTURAL: &[&str] = &[
    "generic",
    "none",
    "presentation",
    "LineBreak",
    "InlineTextBox",
    "LayoutTable",
    "LayoutTableRow",
    "LayoutTableCell",
];
const FLAGS: &[&str] =
    &["focused", "disabled", "required", "readonly", "selected", "checked", "pressed", "expanded", "modal"];

pub fn render(nodes: &[Value], title: &str, url: &str) -> Snapshot {
    let by_id: HashMap<&str, &Value> = nodes.iter().filter_map(|n| n["nodeId"].as_str().map(|id| (id, n))).collect();
    let mut out = Snapshot { text: format!("页面: {title}\n地址: {url}\n"), refs: HashMap::new() };
    let mut truncated = false;
    let roots = nodes.iter().filter(|n| n["parentId"].as_str().is_none_or(|p| !by_id.contains_key(p)));
    for root in roots {
        walk(root, &by_id, 0, "", &mut out, &mut truncated);
    }
    if truncated {
        out.text.push_str("…（页面过大，快照已截断；可滚动后重新 snapshot）\n");
    }
    out
}

fn text(value: &Value) -> String {
    let raw = match &value["value"] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > MAX_TEXT {
        format!("{}…", collapsed.chars().take(MAX_TEXT).collect::<String>())
    } else {
        collapsed
    }
}

fn walk(
    node: &Value,
    by_id: &HashMap<&str, &Value>,
    depth: usize,
    parent_name: &str,
    out: &mut Snapshot,
    truncated: &mut bool,
) {
    if *truncated {
        return;
    }
    if out.text.len() > MAX_CHARS {
        *truncated = true;
        return;
    }
    let role = node["role"]["value"].as_str().unwrap_or("");
    let name = text(&node["name"]);
    let ignored = node["ignored"].as_bool().unwrap_or(false);
    let skip = ignored || role.is_empty() || (STRUCTURAL.contains(&role) && name.is_empty());
    // Static text repeats its parent's accessible name in most controls.
    let redundant = role == "StaticText" && (name.is_empty() || name == parent_name);

    let child_depth = if skip || redundant {
        depth
    } else {
        let indent = "  ".repeat(depth);
        let _ = write!(out.text, "{indent}- {}", if role == "StaticText" { "text" } else { role });
        if !name.is_empty() {
            let _ = write!(out.text, " \"{}\"", name.replace('"', "\\\""));
        }
        if role != "StaticText"
            && role != "RootWebArea"
            && let Some(backend) = node["backendDOMNodeId"].as_i64()
        {
            let id = format!("e{}", out.refs.len() + 1);
            let _ = write!(out.text, " [ref={id}]");
            out.refs.insert(id, backend);
        }
        for property in node["properties"].as_array().into_iter().flatten() {
            let key = property["name"].as_str().unwrap_or("");
            let value = &property["value"]["value"];
            if FLAGS.contains(&key) && (value == true || value == "true" || value == "mixed") {
                let _ = write!(out.text, " [{key}{}]", if value == "mixed" { "=mixed" } else { "" });
            } else if key == "level" && value.is_number() {
                let _ = write!(out.text, " [level={value}]");
            }
        }
        let value = text(&node["value"]);
        if !value.is_empty() && value != name {
            let _ = write!(out.text, " value=\"{}\"", value.replace('"', "\\\""));
        }
        out.text.push('\n');
        depth + 1
    };
    for child in node["childIds"].as_array().into_iter().flatten() {
        if let Some(child) = child.as_str().and_then(|id| by_id.get(id)) {
            let inherited = if skip || redundant { parent_name } else { name.as_str() };
            walk(child, by_id, child_depth, inherited, out, truncated);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(id: &str, parent: Option<&str>, role: &str, name: &str, children: &[&str], backend: i64) -> Value {
        json!({
            "nodeId": id, "parentId": parent, "ignored": false,
            "role": {"type": "role", "value": role},
            "name": {"type": "computedString", "value": name},
            "childIds": children, "backendDOMNodeId": backend,
        })
    }

    #[test]
    fn renders_an_outline_with_refs() {
        let mut checkbox = node("5", Some("2"), "checkbox", "Remember me", &[], 50);
        checkbox["properties"] = json!([{"name": "checked", "value": {"type": "tristate", "value": "true"}}]);
        let mut search = node("6", Some("2"), "textbox", "Search", &[], 60);
        search["value"] = json!({"type": "string", "value": "rust"});
        let nodes = vec![
            node("1", None, "RootWebArea", "Example", &["2"], 1),
            node("2", Some("1"), "generic", "", &["3", "4", "5", "6"], 2),
            node("3", Some("2"), "heading", "Welcome", &[], 30),
            node("4", Some("2"), "link", "More   info", &["7"], 40),
            node("7", Some("4"), "StaticText", "More info", &[], 70),
            checkbox,
            search,
        ];
        let snapshot = render(&nodes, "Example", "https://example.com/");
        let expected = concat!(
            "页面: Example\n地址: https://example.com/\n",
            "- RootWebArea \"Example\"\n",
            "  - heading \"Welcome\" [ref=e1]\n",
            "  - link \"More info\" [ref=e2]\n",
            "  - checkbox \"Remember me\" [ref=e3] [checked]\n",
            "  - textbox \"Search\" [ref=e4] value=\"rust\"\n",
        );
        assert_eq!(snapshot.text, expected);
        assert_eq!(snapshot.refs["e1"], 30);
        assert_eq!(snapshot.refs["e4"], 60);
        assert_eq!(snapshot.refs.len(), 4);
    }

    #[test]
    fn skips_ignored_nodes_but_keeps_their_children() {
        let mut hidden = node("2", Some("1"), "generic", "", &["3"], 2);
        hidden["ignored"] = json!(true);
        let nodes =
            vec![node("1", None, "RootWebArea", "", &["2"], 1), hidden, node("3", Some("2"), "button", "OK", &[], 3)];
        let snapshot = render(&nodes, "", "about:blank");
        assert!(snapshot.text.contains("  - button \"OK\" [ref=e1]\n"));
    }

    #[test]
    fn truncates_huge_pages() {
        let mut nodes = vec![node("root", None, "RootWebArea", "", &[], 1)];
        let children: Vec<String> = (0..6000).map(|i| format!("n{i}")).collect();
        nodes[0]["childIds"] = json!(children);
        for id in &children {
            nodes.push(node(id, Some("root"), "button", &"x".repeat(60), &[], 2));
        }
        let snapshot = render(&nodes, "", "");
        assert!(snapshot.text.len() < MAX_CHARS + 1000);
        assert!(snapshot.text.ends_with("重新 snapshot）\n"));
    }

    #[test]
    fn renders_dom_items_with_selectors_and_attributes() {
        let data = DomSnapshotData {
            title: "Search".into(),
            url: "https://example.com/".into(),
            viewport: [1280, 720],
            scroll: [0, 120],
            total: 2,
            truncated: false,
            items: vec![
                DomItem {
                    r#ref: "e1".into(),
                    role: "textbox".into(),
                    tag: "input".into(),
                    name: "Query".into(),
                    selector: "#q".into(),
                    xpath: "//*[@id=\"q\"]".into(),
                    value: "rust".into(),
                    in_viewport: true,
                    flags: vec!["focused".into()],
                    ..DomItem::default()
                },
                DomItem {
                    r#ref: "e2".into(),
                    role: "image".into(),
                    tag: "img".into(),
                    name: "Skyline".into(),
                    selector: "img.hero".into(),
                    xpath: "//img[@alt=\"Skyline\"]".into(),
                    src: "https://cdn.example.com/hero.jpg".into(),
                    size: "1280x720".into(),
                    in_viewport: true,
                    ..DomItem::default()
                },
            ],
        };
        let snap = render_dom(&data);
        assert!(snap.text.contains("- textbox \"Query\" [ref=e1] xpath=\"//*[@id=\\\"q\\\"]\" sel=\"#q\" [viewport] [focused] value=\"rust\"\n"));
        assert!(snap.text.contains("- image \"Skyline\" [ref=e2] xpath=\"//img[@alt=\\\"Skyline\\\"]\" sel=\"img.hero\" [viewport] src=\"https://cdn.example.com/hero.jpg\" size=1280x720\n"));
        assert_eq!(snap.selectors.get("e1").map(String::as_str), Some("#q"));
        assert_eq!(snap.selectors.get("e2").map(String::as_str), Some("img.hero"));
        assert_eq!(snap.xpaths.get("e1").map(String::as_str), Some("//*[@id=\"q\"]"));
        assert_eq!(snap.xpaths.get("e2").map(String::as_str), Some("//img[@alt=\"Skyline\"]"));
    }
}
