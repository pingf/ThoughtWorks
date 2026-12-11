//! External configuration file parser for Independent Thought Agent:
//! discovers and parses `SOUL.md` / `soul.md` (persona, values, tone) and
//! `AGENTS.md` / `agent.md` (workspace rules, architecture notes, instructions),
//! including optional YAML-like `---` frontmatter.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_FILE_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedDoc {
    pub path: PathBuf,
    pub frontmatter: BTreeMap<String, String>,
    pub body: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ExternalConfig {
    pub soul: Option<ParsedDoc>,
    pub agent: Option<ParsedDoc>,
}

impl ExternalConfig {
    /// Loads `soul.md` and `agent.md` / `AGENTS.md` from the workspace (and `.thoughtworks/`).
    pub(crate) fn load(cwd: &Path) -> Self {
        let soul = find_first(
            cwd,
            &[
                ".thoughtworks/SOUL.md",
                ".thoughtworks/soul.md",
                "SOUL.md",
                "soul.md",
            ],
        )
        .and_then(|p| read_doc(&p));

        let agent = find_first(
            cwd,
            &[
                ".thoughtworks/AGENTS.md",
                ".thoughtworks/agent.md",
                ".thoughtworks/AGENT.md",
                "AGENTS.md",
                "AGENT.md",
                "agent.md",
            ],
        )
        .and_then(|p| read_doc(&p));

        Self { soul, agent }
    }

    /// Reads an optional frontmatter key from `agent.md` first, then `soul.md`.
    pub(crate) fn meta(&self, key: &str) -> Option<&str> {
        self.agent
            .as_ref()
            .and_then(|d| d.frontmatter.get(key))
            .or_else(|| self.soul.as_ref().and_then(|d| d.frontmatter.get(key)))
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
    }

    /// Formats loaded external config files into tagged prompt sections.
    pub(crate) fn render_prompt_sections(&self) -> String {
        let mut out = String::new();
        if let Some(soul) = &self.soul
            && !soul.body.trim().is_empty()
        {
            out.push_str("\n\n<soul source=\"");
            out.push_str(&soul.path.display().to_string());
            out.push_str("\">\n");
            out.push_str(soul.body.trim());
            out.push_str("\n</soul>");
        }
        if let Some(agent) = &self.agent
            && !agent.body.trim().is_empty()
        {
            out.push_str("\n\n<agent_instructions source=\"");
            out.push_str(&agent.path.display().to_string());
            out.push_str("\">\n");
            out.push_str(agent.body.trim());
            out.push_str("\n</agent_instructions>");
        }
        out
    }
}

fn find_first(cwd: &Path, candidates: &[&str]) -> Option<PathBuf> {
    for rel in candidates {
        let p = cwd.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(home) = dirs::home_dir() {
        for rel in candidates {
            let file_name = Path::new(rel).file_name()?;
            let p = home.join(".thoughtworks").join(file_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn read_doc(path: &Path) -> Option<ParsedDoc> {
    let raw = std::fs::read(path).ok()?;
    let slice = if raw.len() > MAX_FILE_BYTES { &raw[..MAX_FILE_BYTES] } else { &raw };
    let text = String::from_utf8_lossy(slice).into_owned();
    let (frontmatter, body) = parse_frontmatter(&text);
    Some(ParsedDoc { path: path.to_path_buf(), frontmatter, body })
}

/// Parses optional leading `---` YAML-style `key: value` frontmatter.
pub(crate) fn parse_frontmatter(text: &str) -> (BTreeMap<String, String>, String) {
    let mut map = BTreeMap::new();
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = normalized.strip_prefix("---\n").or_else(|| normalized.strip_prefix("---\r\n")) else {
        return (map, normalized.to_owned());
    };
    let mut consumed = 0usize;
    let mut closed = false;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim();
        consumed += line.len();
        if trimmed == "---" || trimmed == "..." {
            closed = true;
            break;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches(|c| c == '"' || c == '\'').to_owned();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key, val);
            }
        }
    }
    if !closed {
        return (BTreeMap::new(), normalized.to_owned());
    }
    (map, rest[consumed..].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_body() {
        let raw = "---\nmodel: gpt-4.1\ntemperature: 0.2\n---\n# Soul\nBe clear and rigorous.\n";
        let (fm, body) = parse_frontmatter(raw);
        assert_eq!(fm.get("model").map(String::as_str), Some("gpt-4.1"));
        assert_eq!(fm.get("temperature").map(String::as_str), Some("0.2"));
        assert_eq!(body.trim(), "# Soul\nBe clear and rigorous.");
    }

    #[test]
    fn loads_soul_and_agent_md_from_workspace() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("soul.md"), "---\ntone: calm\n---\nAlways think step by step.").unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "Use Rust and DishUI.").unwrap();

        let cfg = ExternalConfig::load(dir.path());
        assert_eq!(cfg.meta("tone"), Some("calm"));
        let rendered = cfg.render_prompt_sections();
        assert!(rendered.contains("<soul"));
        assert!(rendered.contains("Always think step by step."));
        assert!(rendered.contains("<agent_instructions"));
        assert!(rendered.contains("Use Rust and DishUI."));
    }
}
